//! Held-out scoring: agy can ask "how good is my checkout on data I must not see?" and gets one number back.
//!
//! * A **scorer** is registered by the human (CLI only): a command plus a data directory (labels, harness) under
//!   `<home>/scorers/<name>/{cmd,data/}`. MCP callers can only pick a registered name.
//! * agy's box never mounts the data. Inside the box there is one script, `/tmp/agy-score` (it lives in the run's
//!   `scratch/`), which drops a request file and waits for the answer file. The worker (outside the box) watches that
//!   directory, runs the scorer in a second box (no network, checkout and data read-only, throwaway `/tmp`) and writes back
//!   exactly one line, `score=<number>`. Never stdout, stderr or an error text: those could carry labels.
//! * The number of calls per run is capped, and the host scores the final tree once more itself.
//!
//! What this does not stop: a number is still information. Many calls on a flexible solution can fit the hidden data, which
//! is why the call count is capped and why the score is rounded to four decimals.

use crate::sandbox::{self, BoxCfg};
use crate::store::Store;
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_CALLS: u64 = 20;
pub const SCORER_TIMEOUT: Duration = Duration::from_secs(300);
/// Directory (inside agy's `/tmp`) where request and answer files are exchanged.
pub const EXCHANGE: &str = ".agy-score";
pub const CLIENT_NAME: &str = "agy-score";

/// The script agy runs in the box. `AGY_SCORE_DIR` exists only so tests can run it outside a box.
pub const CLIENT: &str = "#!/bin/sh\n\
# Asks the host for the held-out score of the current checkout and prints one line: score=<number>.\n\
d=\"${AGY_SCORE_DIR:-/tmp/.agy-score}\"\n\
mkdir -p \"$d\" || exit 1\n\
id=\"$$-$(date +%s%N)\"\n\
: > \"$d/req.$id\" || exit 1\n\
n=0\n\
while [ ! -f \"$d/res.$id\" ]; do\n\
  sleep 0.3\n\
  n=$((n+1))\n\
  if [ \"$n\" -gt 2400 ]; then echo \"no answer from the host\"; exit 1; fi\n\
done\n\
cat \"$d/res.$id\"\n";

#[derive(Debug, Clone)]
pub struct Scorer {
    pub name: String,
    pub cmd: String,
    pub data: PathBuf,
}

pub fn scorers_dir(home: &Path) -> PathBuf {
    home.join("scorers")
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn load(home: &Path, name: &str) -> Result<Scorer, String> {
    if !valid_name(name) {
        return Err(format!("{:?} is not a valid scorer name (letters, digits, . _ -)", name));
    }
    let dir = scorers_dir(home).join(name);
    let cmd = fs::read_to_string(dir.join("cmd")).map_err(|_| {
        let known: Vec<String> = list(home).into_iter().map(|s| s.name).collect();
        format!("no scorer named {:?} (the human registers them with `agy-bridge scorers add`); registered: {}", name, if known.is_empty() { "none".to_string() } else { known.join(", ") })
    })?;
    let cmd = cmd.trim().to_string();
    if cmd.is_empty() || cmd.contains('\n') {
        return Err(format!("scorer {:?} has an empty or multi-line command", name));
    }
    let data = dir.join("data");
    if !data.is_dir() {
        return Err(format!("scorer {:?} has no data directory", name));
    }
    Ok(Scorer { name: name.to_string(), cmd, data })
}

pub fn list(home: &Path) -> Vec<Scorer> {
    let mut v: Vec<Scorer> = fs::read_dir(scorers_dir(home)).map(|rd| rd.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| load(home, n).ok())).collect()).unwrap_or_default();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Register a scorer: copy `data_src` (no symlinks, so nothing outside it can be pulled in) and store the command.
pub fn add(home: &Path, name: &str, cmd: &str, data_src: &Path) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("{:?} is not a valid scorer name (letters, digits, . _ -)", name));
    }
    let cmd = cmd.trim();
    if cmd.is_empty() || cmd.contains('\n') {
        return Err("the scorer command must be one non-empty line".into());
    }
    if !data_src.is_dir() {
        return Err(format!("{} is not a directory", data_src.display()));
    }
    let dir = scorers_dir(home).join(name);
    if dir.exists() {
        return Err(format!("scorer {:?} already exists ({}): remove it by hand first", name, dir.display()));
    }
    fn copy(from: &Path, to: &Path, depth: u32) -> Result<(), String> {
        if depth > 16 {
            return Err("data directory is nested too deeply".into());
        }
        fs::create_dir_all(to).map_err(|e| e.to_string())?;
        for e in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
            let ft = e.file_type().map_err(|e| e.to_string())?;
            let dst = to.join(e.file_name());
            if ft.is_symlink() {
                return Err(format!("{} is a symlink: scorer data must be plain files", e.path().display()));
            } else if ft.is_dir() {
                copy(&e.path(), &dst, depth + 1)?;
            } else {
                fs::copy(e.path(), &dst).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    let r = copy(data_src, &dir.join("data"), 0).and_then(|_| fs::write(dir.join("cmd"), format!("{}\n", cmd)).map_err(|e| e.to_string()));
    if r.is_err() {
        let _ = fs::remove_dir_all(&dir); // our own half-made directory, never anything of the user's
    }
    r
}

/// The line agy sees for a score: four decimals, nothing else.
pub fn format_score(v: f64) -> String {
    format!("score={:.4}", v)
}

/// The scorer's answer is the LAST stdout line that starts with `score=` and holds a finite number.
pub fn parse_score(stdout: &str) -> Option<f64> {
    let line = stdout.lines().rev().find(|l| l.trim_start().starts_with("score="))?;
    let v: f64 = line.trim_start().trim_start_matches("score=").trim().parse().ok()?;
    v.is_finite().then_some(v)
}

#[derive(Debug, Clone, Default)]
pub struct ScoreResult {
    pub score: Option<f64>,
    pub exit: Option<i32>,
    pub timed_out: bool,
    /// Stopped because the run ended while the scorer was still working.
    pub aborted: bool,
    /// What the scorer printed (kept on the host in score.log, NEVER sent to agy).
    pub log: String,
}

fn read_capped<R: Read + Send + 'static>(mut r: R) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len() < 64 * 1024 {
                buf.extend_from_slice(&chunk[..n.min(64 * 1024 - buf.len())]);
            }
        }
        buf
    })
}

/// Run the scorer once on `checkout`.
pub fn run_scorer(cfg: &BoxCfg, sc: &Scorer, checkout: &Path, timeout: Duration) -> ScoreResult {
    run_scorer_until(cfg, sc, checkout, timeout, None)
}

/// Like `run_scorer`, but gives up (and kills the scorer box) as soon as `abort` is set: a run that ended must not wait for a slow scorer.
pub fn run_scorer_until(cfg: &BoxCfg, sc: &Scorer, checkout: &Path, timeout: Duration, abort: Option<&AtomicBool>) -> ScoreResult {
    let mut res = ScoreResult::default();
    let mut c = Command::new(&cfg.bwrap);
    c.args(sandbox::score_args(cfg, &sc.data, checkout)).args(["sh", "-c", &sc.cmd]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            res.log = format!("cannot start the scorer box: {}", e);
            return res;
        }
    };
    let out = child.stdout.take().map(read_capped);
    let err = child.stderr.take().map(read_capped);
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                res.exit = st.code();
                break;
            }
            Ok(None) if abort.map(|a| a.load(Ordering::Relaxed)).unwrap_or(false) => {
                res.aborted = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) if t0.elapsed() > timeout => {
                res.timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    let o = out.and_then(|h| h.join().ok()).unwrap_or_default();
    let e = err.and_then(|h| h.join().ok()).unwrap_or_default();
    let (o, e) = (String::from_utf8_lossy(&o).into_owned(), String::from_utf8_lossy(&e).into_owned());
    if !res.timed_out && res.exit == Some(0) {
        res.score = parse_score(&o);
    }
    res.log = format!("exit={:?} timed_out={}\n--- stdout\n{}\n--- stderr\n{}", res.exit, res.timed_out, o, e);
    res
}

/// Write the client script into the run's scratch directory (agy's `/tmp`).
pub fn install_client(scratch: &Path) -> Result<(), String> {
    fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let p = scratch.join(CLIENT_NAME);
    fs::write(&p, CLIENT).map_err(|e| e.to_string())?;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())
}

/// The id part of `req.<id>`: file names agy controls must not be able to point anywhere else.
fn request_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix("req.")?;
    (!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))).then_some(id)
}

/// Write the answer without ever following a link agy may have planted: a fresh file (`create_new`), then a rename.
fn answer(dir: &Path, id: &str, text: &str) {
    use std::io::Write;
    let is_real_dir = fs::symlink_metadata(dir).map(|m| m.file_type().is_dir()).unwrap_or(false);
    if !is_real_dir {
        return;
    }
    let tmp = dir.join(format!("res.{}.tmp", id));
    let _ = fs::remove_file(&tmp); // a file of ours (or a planted link: unlinking never follows it)
    if let Ok(mut f) = fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
        if f.write_all(format!("{}\n", text).as_bytes()).is_ok() {
            drop(f);
            let _ = fs::rename(&tmp, dir.join(format!("res.{}", id)));
        }
    }
}

pub struct Watcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Watcher {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Answer agy's score requests until stopped. Every call is recorded in meta (`score_calls`, `scores`, `score_last`)
/// and in `<run>/score.log`.
pub fn start_watcher(store: &Store, run_id: &str, sc: Scorer, checkout: PathBuf, max_calls: u64) -> Result<Watcher, String> {
    let run_dir = store.run_dir(run_id)?;
    let exchange = run_dir.join("scratch").join(EXCHANGE);
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let store = store.clone();
    let run_id = run_id.to_string();
    let cfg = store.cfg.box_cfg(None);
    let handle = thread::spawn(move || {
        let mut seen: HashSet<String> = HashSet::new();
        let mut calls = 0u64;
        while !stop2.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
            let is_real_dir = fs::symlink_metadata(&exchange).map(|m| m.file_type().is_dir()).unwrap_or(false);
            if !is_real_dir {
                continue;
            }
            let Ok(rd) = fs::read_dir(&exchange) else { continue };
            let mut ids: Vec<String> = rd.flatten().filter_map(|e| e.file_name().to_str().and_then(|n| request_id(n).map(|s| s.to_string()))).collect();
            ids.sort();
            for id in ids {
                if !seen.insert(id.clone()) || stop2.load(Ordering::Relaxed) {
                    continue;
                }
                calls += 1;
                let (text, score, log) = if calls > max_calls {
                    (format!("refused: all {} score calls of this run are used", max_calls), None, "refused (call cap)".to_string())
                } else {
                    let r = run_scorer_until(&cfg, &sc, &checkout, SCORER_TIMEOUT, Some(&stop2));
                    if r.aborted {
                        break;
                    }
                    match r.score {
                        Some(v) => (format!("{}  (call {} of {})", format_score(v), calls, max_calls), Some(v), r.log),
                        None => (
                            format!("no score: the scorer failed ({}); make your solution run end to end; no details are shown", if r.timed_out { "timed out".to_string() } else { format!("exit {}", r.exit.map(|e| e.to_string()).unwrap_or_else(|| "?".into())) }),
                            None,
                            r.log,
                        ),
                    }
                };
                answer(&exchange, &id, &text);
                let at = crate::util::now_secs();
                let _ = fs::OpenOptions::new().create(true).append(true).open(run_dir.join("score.log")).and_then(|mut f| {
                    use std::io::Write;
                    writeln!(f, "== call {} at {} -> {}\n{}", calls, crate::util::iso(at), text, log)
                });
                let _ = store.update_meta(&run_id, |m| {
                    use crate::json::Value;
                    m.set("score_calls", calls.min(max_calls));
                    m.set("score_refused", calls.saturating_sub(max_calls));
                    let mut list: Vec<Value> = m.get("scores").and_then(|a| a.as_arr()).cloned().unwrap_or_default();
                    if list.len() < 100 {
                        list.push(Value::obj().with("call", calls).with("score", score).with("at", crate::util::iso(at)));
                    }
                    m.set("scores", Value::Arr(list));
                    if let Some(v) = score {
                        m.set("score_last", v);
                    }
                });
            }
        }
    });
    Ok(Watcher { stop, handle: Some(handle) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agy_score_{}_{}", tag, util::random_hex(4)));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_a_plain_score_line_counts() {
        assert_eq!(parse_score("noise\nscore=0.5\n"), Some(0.5));
        assert_eq!(parse_score("score=0.1\nscore=0.9\n"), Some(0.9), "the last line wins");
        assert_eq!(parse_score("labels: 1 0 1\n"), None);
        assert_eq!(parse_score("score=abc\n"), None);
        assert_eq!(parse_score("score=NaN\n"), None);
        assert_eq!(parse_score("score=inf\n"), None);
        assert_eq!(format_score(0.123456), "score=0.1235");
    }

    #[test]
    fn request_ids_cannot_point_elsewhere() {
        assert_eq!(request_id("req.123-abc_9"), Some("123-abc_9"));
        for bad in ["req.", "req.../x", "req.a/b", "req.a b", "res.1", "req.a.tmp", "x"] {
            assert_eq!(request_id(bad), None, "{}", bad);
        }
    }

    #[test]
    fn registering_a_scorer_copies_the_data_and_refuses_links() {
        let home = tmp("home");
        let src = tmp("src");
        fs::write(src.join("labels.txt"), "1 0 1\n").unwrap();
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/score.py"), "print('score=1')\n").unwrap();
        add(&home, "demo", "python3 sub/score.py", &src).unwrap();
        let s = load(&home, "demo").unwrap();
        assert_eq!(s.cmd, "python3 sub/score.py");
        assert!(s.data.join("sub/score.py").exists() && s.data.join("labels.txt").exists());
        assert!(add(&home, "demo", "x", &src).unwrap_err().contains("already exists"));
        assert_eq!(list(&home).len(), 1);
        // a link in the data would pull in files from outside
        std::os::unix::fs::symlink("/etc/passwd", src.join("link")).unwrap();
        assert!(add(&home, "linky", "x", &src).unwrap_err().contains("symlink"));
        assert!(load(&home, "linky").is_err(), "a failed registration leaves nothing behind");
        for bad in ["../x", "a/b", ".hidden", "", "a b"] {
            assert!(load(&home, bad).is_err(), "{}", bad);
            assert!(add(&home, bad, "x", &src).is_err(), "{}", bad);
        }
        assert!(load(&home, "nope").unwrap_err().contains("registered: demo"));
    }

    #[test]
    fn the_client_prints_the_answer_file() {
        let d = tmp("client");
        install_client(&d).unwrap();
        let ex = d.join(EXCHANGE);
        let script = d.join(CLIENT_NAME);
        let child = Command::new("sh").arg(&script).env("AGY_SCORE_DIR", &ex).stdout(Stdio::piped()).spawn().unwrap();
        // play the host: find the request, answer it
        let t0 = Instant::now();
        loop {
            let id = fs::read_dir(&ex).ok().and_then(|rd| rd.flatten().find_map(|e| e.file_name().to_str().and_then(|n| request_id(n).map(|s| s.to_string()))));
            if let Some(id) = id {
                answer(&ex, &id, "score=0.2500");
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(10), "client never wrote a request");
            thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "score=0.2500");
    }

    /// The whole round trip with real bubblewrap: the client runs INSIDE agy's box (its /tmp is the run's scratch directory),
    /// the "host" answers from outside.
    #[test]
    fn real_bwrap_client_round_trip() {
        let Some(bwrap) = sandbox::which("bwrap") else {
            eprintln!("SKIPPED real_bwrap_client_round_trip: bwrap not installed");
            return;
        };
        let d = tmp("rt");
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()));
        let c = BoxCfg { bwrap: bwrap.clone(), agy: "/usr/bin/true".into(), home, login_home: d.join("login"), ro: vec![], skills: None };
        sandbox::ensure_login_dirs(&c.login_home).unwrap();
        let (wt, scratch) = (d.join("wt"), d.join("scratch"));
        fs::create_dir_all(&wt).unwrap();
        install_client(&scratch).unwrap();
        let args = sandbox::bwrap_args(&c, &sandbox::Extra { worktree: Some(wt), rw_files: vec![], tmp: Some(scratch.clone()) });
        let child = Command::new(&bwrap).args(&args).args(["sh", "-c", "/tmp/agy-score"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let ex = scratch.join(EXCHANGE);
        let t0 = Instant::now();
        loop {
            let id = fs::read_dir(&ex).ok().and_then(|rd| rd.flatten().find_map(|e| e.file_name().to_str().and_then(|n| request_id(n).map(|s| s.to_string()))));
            if let Some(id) = id {
                answer(&ex, &id, "score=0.6000  (call 1 of 20)");
                break;
            }
            if t0.elapsed() > Duration::from_secs(15) {
                let out = child.wait_with_output().ok();
                if String::from_utf8_lossy(&out.as_ref().map(|o| o.stderr.clone()).unwrap_or_default()).contains("namespace") {
                    eprintln!("SKIPPED real_bwrap_client_round_trip: user namespaces unavailable");
                    return;
                }
                panic!("no request from inside the box: {:?}", out.map(|o| String::from_utf8_lossy(&o.stderr).to_string()));
            }
            thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "score=0.6000  (call 1 of 20)", "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// A run that ended must not wait for a slow scorer: raising `abort` kills the scorer box at once.
    #[test]
    fn a_slow_scorer_is_stopped_when_the_run_ends() {
        let Some(bwrap) = sandbox::which("bwrap") else {
            eprintln!("SKIPPED a_slow_scorer_is_stopped_when_the_run_ends: bwrap not installed");
            return;
        };
        let d = tmp("abort");
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()));
        let c = BoxCfg { bwrap, agy: "/usr/bin/true".into(), home, login_home: d.join("login"), ro: vec![], skills: None };
        let (data, checkout) = (d.join("data"), d.join("checkout"));
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&checkout).unwrap();
        let sc = Scorer { name: "slow".into(), cmd: "sleep 60".into(), data };
        let abort = Arc::new(AtomicBool::new(false));
        let a2 = abort.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            a2.store(true, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        let r = run_scorer_until(&c, &sc, &checkout, Duration::from_secs(120), Some(&abort));
        if r.log.contains("namespace") {
            eprintln!("SKIPPED a_slow_scorer_is_stopped_when_the_run_ends: user namespaces unavailable");
            return;
        }
        assert!(r.aborted && r.score.is_none(), "{:?}", r.log);
        assert!(t0.elapsed() < Duration::from_secs(10), "took {:?}", t0.elapsed());
    }

    #[test]
    fn a_planted_link_is_not_followed_when_answering() {
        let d = tmp("link");
        let ex = d.join("ex");
        fs::create_dir_all(&ex).unwrap();
        let victim = d.join("victim.txt");
        fs::write(&victim, "keep me").unwrap();
        std::os::unix::fs::symlink(&victim, ex.join("res.7.tmp")).unwrap();
        answer(&ex, "7", "score=1.0000");
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me", "the planted link was followed");
        assert_eq!(fs::read_to_string(ex.join("res.7")).unwrap().trim(), "score=1.0000");
        // an exchange directory replaced by a link is not written to either
        let other = d.join("other");
        fs::create_dir_all(&other).unwrap();
        let linked = d.join("linked");
        std::os::unix::fs::symlink(&other, &linked).unwrap();
        answer(&linked, "8", "score=1.0000");
        assert!(!other.join("res.8").exists());
    }
}

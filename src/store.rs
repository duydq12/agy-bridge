//! Run store: one directory per run under `<home>/runs/<run_id>/`.
//!
//! ```text
//! request.json   what the worker must do          meta.json    state, tokens, status, check result
//! prompt.md      the exact prompt sent to agy     log.ndjson   permission decisions and tool/usage events
//! out.md         copy of the report agy wrote     reply.md     agy's chat reply (fallback report)
//! wt/            throwaway export of HEAD         cancel       flag file: worker cancels when it appears
//! patch.diff     what agy changed (made by us)    receipt.json files, commands run, tree ids
//! commands.log   every command agy ran + exit     box.sh       how agy was started (mounts)
//! base.git/      private snapshot repository      agy.log      agy's own log (bound writable into the box)
//! ```

use crate::json::Value;
use crate::quota;
use crate::sandbox;
use crate::util;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    /// The real agy binary (absolute path or a name on PATH). Never run directly: always through the box.
    pub agy_bin: String,
    /// `bwrap` (bubblewrap): `AGY_BRIDGE_BWRAP`, else the first one on PATH.
    pub bwrap: String,
    /// Login home of the box (agy's own sign-in and sessions, separate from the user's keyring).
    pub box_home: Option<PathBuf>,
    /// Read-only toolchain mounts. None = `~/.cargo/bin` and `~/.rustup` when they exist.
    pub box_ro: Option<Vec<PathBuf>>,
    /// Account tier = per-run quota limit. Default `pro`.
    pub plan: quota::Plan,
    /// Binary used to spawn the detached worker (defaults to the current executable).
    pub worker_exe: PathBuf,
    /// Quota thresholds below which no run starts (set by the human).
    pub guard: quota::Guard,
}

impl Config {
    pub fn from_env() -> Config {
        let home_dir = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let home = std::env::var("AGY_BRIDGE_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(&home_dir).join(".agy-bridge"));
        let default_agy = PathBuf::from(&home_dir).join(".gemini/bin/agy");
        let agy_bin = std::env::var("AGY_BRIDGE_BIN").unwrap_or_else(|_| if default_agy.exists() { default_agy.to_string_lossy().into_owned() } else { "agy".into() });
        let agy_bin = sandbox::which(&agy_bin).unwrap_or(agy_bin);
        let bwrap = std::env::var("AGY_BRIDGE_BWRAP").ok().filter(|s| !s.is_empty()).or_else(|| sandbox::which("bwrap")).unwrap_or_else(|| "bwrap".into());
        let worker_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("agy-bridge"));
        let box_home = std::env::var("AGY_BRIDGE_BOX_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        let box_ro = std::env::var("AGY_BRIDGE_BOX_RO").ok().map(|v| v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect());
        // The CLI validates AGY_BRIDGE_PLAN / --plan and refuses to start on a wrong value; here a missing or bad one is `pro`.
        let plan = std::env::var("AGY_BRIDGE_PLAN").ok().and_then(|s| quota::Plan::parse(&s).ok()).unwrap_or(quota::Plan::Pro);
        // a bad value is reported by the CLI at start-up; here it falls back to the defaults
        let guard = quota::Guard::from_env().unwrap_or_default();
        Config { home, agy_bin, bwrap, box_home, box_ro, plan, worker_exe, guard }
    }

    pub fn box_home(&self) -> PathBuf {
        self.box_home.clone().unwrap_or_else(|| self.home.join("box-home"))
    }

    fn box_ro(&self) -> Vec<PathBuf> {
        if let Some(v) = &self.box_ro {
            return v.clone();
        }
        let h = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        [h.join(".cargo/bin"), h.join(".rustup")].into_iter().filter(|p| p.exists()).collect()
    }

    /// Directory where agy keeps conversations / brain / logs / sign-in for the sessions we create (inside the box login home).
    pub fn agy_data_dir(&self) -> PathBuf {
        sandbox::data_dir(&self.box_home())
    }

    pub fn box_cfg(&self, skills: Option<PathBuf>) -> sandbox::BoxCfg {
        sandbox::BoxCfg {
            bwrap: self.bwrap.clone(),
            agy: self.agy_bin.clone(),
            home: PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())),
            login_home: self.box_home(),
            ro: self.box_ro(),
            skills,
        }
    }

    /// The script that runs agy in the box without a checkout (usage, login, conversations). Verifies the skills pin.
    pub fn generic_script(&self) -> Result<PathBuf, String> {
        sandbox::ensure_login_dirs(&self.box_home())?;
        let skills = sandbox::skills_dir(&self.home)?;
        let path = self.home.join("box").join("agy-box.sh");
        sandbox::write_script(&path, &self.box_cfg(skills), &sandbox::Extra::default())?;
        Ok(path)
    }

    /// The script for one run: the generic mounts plus the run's checkout and agy log.
    pub fn run_script(&self, run_dir: &Path, worktree: &Path) -> Result<PathBuf, String> {
        sandbox::ensure_login_dirs(&self.box_home())?;
        let skills = sandbox::skills_dir(&self.home)?;
        let log = run_dir.join("agy.log");
        if !log.exists() {
            fs::write(&log, "").map_err(|e| e.to_string())?;
        }
        // agy's /tmp: a directory of the run, so the scripts and results it leaves there are still readable after the run
        let scratch = run_dir.join("scratch");
        fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
        let path = run_dir.join("box.sh");
        sandbox::write_script(&path, &self.box_cfg(skills), &sandbox::Extra { worktree: Some(worktree.to_path_buf()), rw_files: vec![log], tmp: Some(scratch) })?;
        Ok(path)
    }
}

pub const TERMINAL: [&str; 9] = ["done", "failed", "cancelled", "timeout", "over_tokens", "over_budget", "over_disk", "violation", "too_many_rejections"];

pub fn is_terminal(status: &str) -> bool {
    TERMINAL.contains(&status)
}

/// Create `DONE` atomically and only once: the content is written to a temp file, which is then hard-linked
/// to the final name (fails when DONE already exists), so a reader never sees an empty or half-written file.
fn write_done(dir: &Path, id: &str, status: &str) -> std::io::Result<()> {
    let done = dir.join("DONE");
    if done.exists() {
        return Ok(());
    }
    let tmp = dir.join(format!(".DONE.{}", util::random_hex(4)));
    fs::write(&tmp, format!("{} {}\n", status, id))?;
    let r = fs::hard_link(&tmp, &done);
    let _ = fs::remove_file(&tmp);
    match r {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 48 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !id.starts_with('-')
}

#[derive(Clone)]
pub struct Store {
    pub cfg: Config,
}

impl Store {
    pub fn new(cfg: Config) -> Store {
        Store { cfg }
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.cfg.home.join("runs")
    }
    pub fn councils_dir(&self) -> PathBuf {
        self.cfg.home.join("councils")
    }
    pub fn checks_dir(&self) -> PathBuf {
        self.cfg.home.join("checks")
    }
    pub fn denylist_path(&self) -> PathBuf {
        self.cfg.home.join("denylist.txt")
    }
    pub fn run_dir(&self, id: &str) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err(format!("invalid run id {:?}", id));
        }
        Ok(self.runs_dir().join(id))
    }

    pub fn new_run_id(&self) -> Result<String, String> {
        fs::create_dir_all(self.runs_dir()).map_err(|e| format!("cannot create store: {}", e))?;
        for _ in 0..8 {
            let id = format!("{}-{}", util::stamp(util::now_secs()), util::random_hex(2));
            let dir = self.runs_dir().join(&id);
            if fs::create_dir(&dir).is_ok() {
                return Ok(id);
            }
        }
        Err("cannot allocate a run id".into())
    }

    pub fn read_meta(&self, id: &str) -> Result<Value, String> {
        let p = self.run_dir(id)?.join("meta.json");
        let text = fs::read_to_string(&p).map_err(|_| format!("run {} not found", id))?;
        Value::parse(&text).map_err(|e| format!("corrupt meta.json of {}: {}", id, e))
    }

    pub fn write_meta(&self, id: &str, meta: &Value) -> Result<(), String> {
        let p = self.run_dir(id)?.join("meta.json");
        util::write_atomic(&p, meta.pretty().as_bytes()).map_err(|e| format!("cannot write meta.json: {}", e))
    }

    /// Read-modify-write under an exclusive file lock: the worker, the launcher, `cancel` and the
    /// reconciler all update meta.json, and a lost update would resurrect a stale status.
    pub fn update_meta(&self, id: &str, f: impl FnOnce(&mut Value)) -> Result<Value, String> {
        let dir = self.run_dir(id)?;
        let lock = fs::OpenOptions::new().create(true).write(true).truncate(false).open(dir.join("meta.lock")).map_err(|e| format!("cannot open meta.lock: {}", e))?;
        lock.lock().map_err(|e| format!("cannot lock meta.json: {}", e))?;
        let mut m = self.read_meta(id)?;
        f(&mut m);
        self.write_meta(id, &m)?;
        // The completion marker comes last, after meta.json (and, in the worker, after patch.diff, receipt.json
        // and the report, which are written before the final meta update). Every terminal transition goes
        // through here, so a run gets exactly one DONE whoever ended it (worker, cancel, reconciler).
        let status = m.str_of("status").unwrap_or("");
        if is_terminal(status) {
            let _ = write_done(&dir, id, status);
        }
        drop(lock); // releases the lock
        Ok(m)
    }

    /// `<run dir>/DONE`: exists once the run is over, whatever the status. One line: "<status> <run_id>".
    pub fn done_path(&self, id: &str) -> Result<PathBuf, String> {
        Ok(self.run_dir(id)?.join("DONE"))
    }

    pub fn read_request(&self, id: &str) -> Result<Value, String> {
        let p = self.run_dir(id)?.join("request.json");
        Value::parse(&fs::read_to_string(&p).map_err(|e| format!("cannot read request.json: {}", e))?)
    }

    /// All runs, newest first. Dead workers are reconciled on the way.
    pub fn list(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(self.runs_dir()) else {
            return out;
        };
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            if let Ok(m) = self.read_meta(&id) {
                out.push(self.reconcile(m));
            }
        }
        out.sort_by(|a, b| {
            let ta = a.get("created_ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let tb = b.get("created_ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
            tb.partial_cmp(&ta).unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    /// A run that claims to be running but whose worker is gone is marked failed.
    pub fn reconcile(&self, meta: Value) -> Value {
        let status = meta.str_of("status").unwrap_or("").to_string();
        if is_terminal(&status) {
            return meta;
        }
        let pid = meta.i64_of("worker_pid").unwrap_or(0);
        let id = meta.str_of("run_id").unwrap_or("").to_string();
        let age = util::now_secs() - meta.get("created_ts").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let dead = if pid > 0 { util::worker_is_dead(pid, &id, age) } else { age > 30.0 };
        if dead && valid_id(&id) {
            if let Ok(m) = self.update_meta(&id, |m| {
                // Re-check under the fresh copy: the worker may have finished in the meantime.
                if !is_terminal(m.str_of("status").unwrap_or("")) {
                    m.set("status", "failed");
                    m.set("error", "worker process died");
                    m.set("finished", util::iso(util::now_secs()));
                }
            }) {
                return m;
            }
        }
        meta
    }

    pub fn load_denylist(&self) -> Vec<String> {
        crate::scan::parse_denylist(&util::read_to_string_lossy(&self.denylist_path()))
    }
}

pub fn remove_dir_quiet(p: &Path) {
    let _ = fs::remove_dir_all(p);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let home = std::env::temp_dir().join(format!("agy_store_{}", util::random_hex(4)));
        Store::new(Config { home, agy_bin: "agy".into(), bwrap: "bwrap".into(), box_home: None, box_ro: Some(Vec::new()), plan: quota::Plan::Pro, worker_exe: "x".into(), guard: quota::Guard::default() })
    }

    #[test]
    fn ids_are_validated() {
        assert!(valid_id("20261216-153000-ab12"));
        for bad in ["", "../x", "a/b", "-rf", "a b", &"x".repeat(60)] {
            assert!(!valid_id(bad), "{}", bad);
        }
        assert!(store().run_dir("../etc").is_err());
    }

    #[test]
    fn create_write_read_update_list() {
        let s = store();
        let id = s.new_run_id().unwrap();
        assert!(s.read_meta(&id).is_err());
        let m = Value::obj().with("run_id", id.as_str()).with("status", "done").with("created_ts", 5.0);
        s.write_meta(&id, &m).unwrap();
        s.update_meta(&id, |m| m.set("task_id", "T-1")).unwrap();
        let back = s.read_meta(&id).unwrap();
        assert_eq!(back.str_of("task_id"), Some("T-1"));
        let id2 = s.new_run_id().unwrap();
        s.write_meta(&id2, &Value::obj().with("run_id", id2.as_str()).with("status", "done").with("created_ts", 9.0)).unwrap();
        let l = s.list();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].str_of("run_id"), Some(id2.as_str()));
        remove_dir_quiet(&s.cfg.home);
    }

    #[test]
    fn dead_worker_is_reconciled() {
        let s = store();
        let id = s.new_run_id().unwrap();
        let m = Value::obj().with("run_id", id.as_str()).with("status", "running").with("created_ts", util::now_secs()).with("worker_pid", 999_999_999i64);
        s.write_meta(&id, &m).unwrap();
        let l = s.list();
        assert_eq!(l[0].str_of("status"), Some("failed"));
        assert_eq!(l[0].str_of("error"), Some("worker process died"));
        // terminal runs are left alone
        assert_eq!(s.reconcile(l[0].clone()).str_of("status"), Some("failed"));
        remove_dir_quiet(&s.cfg.home);
    }
}

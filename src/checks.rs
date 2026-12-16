//! The `--check` hook: a caller-supplied script verifies the output, and the result lands in meta.json.
//!
//! Built-in check `builtin:cited-lines`: every `path:line`, `path:start-end` or `path#Lnn` citation in the
//! output must point to an existing file inside the exported worktree and an existing line.

use crate::json::Value;
use crate::util;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const BUILTIN_CITED: &str = "builtin:cited-lines";

#[derive(Debug, Clone, PartialEq)]
pub struct Citation {
    pub path: String,
    pub start: usize,
    pub end: usize,
}

impl Citation {
    pub fn key(&self) -> String {
        if self.start == self.end {
            format!("{}:{}", self.path, self.start)
        } else {
            format!("{}:{}-{}", self.path, self.start, self.end)
        }
    }
}

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '+' | '@')
}

const DOMAIN_TLDS: [&str; 9] = ["com", "org", "net", "io", "dev", "ai", "app", "co", "gov"];

fn plausible_path(p: &str) -> bool {
    if p.is_empty() || p.starts_with("http") || p.starts_with("//") {
        return false;
    }
    let has_slash = p.contains('/');
    let ext = p.rsplit('.').next().filter(|_| p.contains('.'));
    match ext {
        Some(e) if !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()) => {
            // bare "example.com:443" is a host, not a file
            !(DOMAIN_TLDS.contains(&e) && !has_slash)
        }
        _ => has_slash && p.chars().any(|c| c.is_ascii_alphabetic()) && !p.ends_with('/'),
    }
}

/// Extract `path:line[-line]` and `path#Lline[-Lline]` citations.
pub fn extract_citations(text: &str) -> Vec<Citation> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Citation> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let sep = chars[i];
        if (sep == ':' || sep == '#') && i + 1 < chars.len() {
            let mut j = i + 1;
            if sep == '#' {
                if chars[j] != 'L' {
                    i += 1;
                    continue;
                }
                j += 1;
            }
            let ds = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > ds && j - ds <= 7 {
                let start: usize = chars[ds..j].iter().collect::<String>().parse().unwrap_or(0);
                let mut end = start;
                if j + 1 < chars.len() && chars[j] == '-' {
                    let mut k = j + 1;
                    if sep == '#' && k < chars.len() && chars[k] == 'L' {
                        k += 1;
                    }
                    let es = k;
                    while k < chars.len() && chars[k].is_ascii_digit() {
                        k += 1;
                    }
                    if k > es && k - es <= 7 {
                        end = chars[es..k].iter().collect::<String>().parse().unwrap_or(start);
                    }
                }
                // walk back over path characters
                let mut s = i;
                while s > 0 && is_path_char(chars[s - 1]) {
                    s -= 1;
                }
                let path: String = chars[s..i].iter().collect();
                let path = path.trim_start_matches("./").to_string();
                if plausible_path(&path) {
                    let c = Citation { path, start, end };
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[derive(Debug, Clone)]
pub struct CitedReport {
    pub total: usize,
    pub valid: usize,
    pub invalid: Vec<String>,
}

impl CitedReport {
    pub fn passed(&self) -> bool {
        self.total > 0 && self.invalid.is_empty()
    }
    pub fn to_text(&self) -> String {
        let mut s = format!("cited-lines: {} citations, {} valid, {} invalid", self.total, self.valid, self.invalid.len());
        if self.total == 0 {
            s.push_str(" (no citation found: output must cite path:line evidence)");
        }
        for b in self.invalid.iter().take(20) {
            s.push_str(&format!("\n  INVALID {}", b));
        }
        s
    }
}

fn line_count(p: &Path) -> Option<usize> {
    let bytes = fs::read(p).ok()?;
    if bytes.is_empty() {
        return Some(0);
    }
    let n = bytes.iter().filter(|b| **b == b'\n').count();
    Some(if bytes.ends_with(b"\n") { n } else { n + 1 })
}

pub fn check_cited_lines(output: &str, root: &Path) -> CitedReport {
    let root = util::resolve(root);
    let cites = extract_citations(output);
    let mut rep = CitedReport { total: cites.len(), valid: 0, invalid: Vec::new() };
    for c in &cites {
        let mut candidates = vec![c.path.clone()];
        for pre in ["a/", "b/"] {
            if let Some(rest) = c.path.strip_prefix(pre) {
                candidates.push(rest.to_string());
            }
        }
        let mut verdict: Option<String> = Some("file not found".into());
        for cand in &candidates {
            if cand.starts_with('/') || cand.split('/').any(|x| x == "..") {
                verdict = Some("path outside the worktree".into());
                continue;
            }
            let p = util::resolve(&root.join(cand));
            if !util::is_inside(&p, &root) || !p.is_file() {
                continue;
            }
            let n = line_count(&p).unwrap_or(0);
            verdict = if c.start == 0 || c.end < c.start {
                Some("bad line range".into())
            } else if c.end > n {
                Some(format!("line {} beyond end of file ({} lines)", c.end, n))
            } else {
                None
            };
            break;
        }
        match verdict {
            None => rep.valid += 1,
            Some(why) => rep.invalid.push(format!("{} ({})", c.key(), why)),
        }
    }
    rep
}

pub fn citation_set(text: &str) -> BTreeSet<String> {
    extract_citations(text).iter().map(|c| c.key()).collect()
}

/// What `run_check` needs to know about the finished run.
pub struct CheckEnv<'a> {
    pub run_id: &'a str,
    pub run_dir: &'a Path,
    pub worktree: &'a Path,
    pub out_file: &'a Path,
    pub repo: &'a str,
}

pub fn run_check(cmd: &str, env: &CheckEnv) -> Value {
    let (exit, output) = if cmd == BUILTIN_CITED {
        let text = util::read_to_string_lossy(env.out_file);
        let rep = check_cited_lines(&text, env.worktree);
        (if rep.passed() { 0 } else { 1 }, rep.to_text())
    } else {
        run_shell_check(cmd, env)
    };
    Value::obj()
        .with("cmd", cmd)
        .with("exit", exit as i64)
        .with("passed", exit == 0)
        .with("output", util::truncate_chars(&output, 4000))
}

fn run_shell_check(cmd: &str, env: &CheckEnv) -> (i32, String) {
    let out_path = env.run_dir.join("check.out");
    let Ok(f) = fs::File::create(&out_path) else {
        return (127, "cannot create check.out".into());
    };
    let Ok(f2) = f.try_clone() else {
        return (127, "cannot clone check.out".into());
    };
    let child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(env.worktree)
        .env("AGY_OUT", env.out_file)
        .env("AGY_RUN_ID", env.run_id)
        .env("AGY_RUN_DIR", env.run_dir)
        .env("AGY_WORKTREE", env.worktree)
        .env("AGY_REPO", env.repo)
        .stdin(Stdio::null())
        .stdout(Stdio::from(f))
        .stderr(Stdio::from(f2))
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (127, format!("cannot start check: {}", e)),
    };
    let t0 = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(128),
            Ok(None) if t0.elapsed() > Duration::from_secs(120) => {
                let _ = child.kill();
                let _ = child.wait();
                break 124;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break 127,
        }
    };
    let mut output = util::read_to_string_lossy(&out_path);
    if code == 124 {
        output.push_str("\n(check timed out after 120 s)");
    }
    (code, output)
}

/// MCP callers may only name the built-in check or an executable file in `<home>/checks/`.
pub fn resolve_restricted(checks_dir: &Path, spec: &str) -> Result<String, String> {
    if spec == BUILTIN_CITED {
        return Ok(spec.to_string());
    }
    let ok_name = !spec.is_empty() && spec.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')) && !spec.starts_with('.');
    if ok_name {
        let p = checks_dir.join(spec);
        if p.is_file() {
            return Ok(p.to_string_lossy().into_owned());
        }
    }
    Err(format!("check {:?} not allowed over MCP: use {:?} or the name of an executable in {}", spec, BUILTIN_CITED, checks_dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("agy_chk_{}", util::random_hex(4)));
        fs::create_dir_all(d.join("src")).unwrap();
        fs::write(d.join("src/a.rs"), "l1\nl2\nl3\n").unwrap();
        d
    }

    #[test]
    fn extracts_various_forms() {
        let t = "See `src/a.rs:2` and src/a.rs:1-3, also (b/src/a.rs#L2-L3). Host example.com:443 and http://x.io:80 and 12:30 are not files. `./src/a.rs:3`";
        let keys: Vec<String> = extract_citations(t).iter().map(|c| c.key()).collect();
        assert_eq!(keys, vec!["src/a.rs:2", "src/a.rs:1-3", "b/src/a.rs:2-3", "src/a.rs:3"]);
    }

    #[test]
    fn valid_and_invalid_citations() {
        let d = tree();
        let ok = check_cited_lines("bug at src/a.rs:3 and src/a.rs:1-2 and b/src/a.rs:1", &d);
        assert!(ok.passed(), "{}", ok.to_text());
        assert_eq!(ok.valid, 3);
        let bad = check_cited_lines("src/a.rs:4 src/nope.rs:1 /etc/passwd:1 ../x.rs:1 src/a.rs:0", &d);
        assert!(!bad.passed());
        assert_eq!(bad.invalid.len(), 5, "{}", bad.to_text());
        assert!(bad.to_text().contains("beyond end of file (3 lines)"));
    }

    #[test]
    fn no_citation_fails() {
        let d = tree();
        let r = check_cited_lines("looks fine to me", &d);
        assert!(!r.passed());
        assert!(r.to_text().contains("no citation"));
    }

    #[test]
    fn shell_check_runs_in_worktree_with_env() {
        let d = tree();
        fs::write(d.join("out.md"), "hello\n").unwrap();
        let env = CheckEnv { run_id: "r1", run_dir: &d, worktree: &d, out_file: &d.join("out.md"), repo: "/r" };
        let v = run_check("test -f src/a.rs && grep -q hello \"$AGY_OUT\" && echo ok-$AGY_RUN_ID", &env);
        assert_eq!(v.bool_of("passed"), Some(true), "{}", v.to_json());
        assert!(v.str_of("output").unwrap().contains("ok-r1"));
        let v = run_check("echo nope; exit 3", &env);
        assert_eq!(v.i64_of("exit"), Some(3));
        assert_eq!(v.bool_of("passed"), Some(false));
    }

    #[test]
    fn restricted_checks() {
        let d = tree();
        assert!(resolve_restricted(&d, BUILTIN_CITED).is_ok());
        assert!(resolve_restricted(&d, "rm -rf /").is_err());
        assert!(resolve_restricted(&d, "../x").is_err());
        assert!(resolve_restricted(&d, "missing.sh").is_err());
        assert!(resolve_restricted(&d, "src").is_err(), "directories are not checks");
        fs::write(d.join("mycheck.sh"), "#!/bin/sh\nexit 0\n").unwrap();
        assert!(resolve_restricted(&d, "mycheck.sh").is_ok());
    }
}

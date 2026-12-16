//! Run store: one directory per run under `<home>/runs/<run_id>/`.
//!
//! ```text
//! request.json   what the worker must do          meta.json    state, tokens, status, check result
//! prompt.md      the exact prompt sent to agy     log.ndjson   permission decisions and tool/usage events
//! out.md         copy of the output file          reply.md     agy's chat reply (fallback output)
//! wt/            throwaway export of HEAD         cancel       flag file: worker cancels when it appears
//! ```

use crate::json::Value;
use crate::util;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub agy_bin: String,
    /// agy data directory name under the gemini dir (`agy acp --app-data-dir`). None = agy's default (`antigravity-cli`).
    /// Set it to `antigravity` to make the sessions visible in the Antigravity IDE / VS Code extension.
    pub agy_app_dir: Option<String>,
    /// agy's gemini dir (`--gemini-dir`). None = agy's default (`~/.gemini`).
    pub agy_gemini_dir: Option<PathBuf>,
    /// Binary used to spawn the detached worker (defaults to the current executable).
    pub worker_exe: PathBuf,
}

impl Config {
    pub fn from_env() -> Config {
        let home_dir = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        let home = std::env::var("CLAUDE_AGY_HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(&home_dir).join(".claude-agy"));
        let default_agy = PathBuf::from(&home_dir).join(".gemini/bin/agy");
        let agy_bin = std::env::var("CLAUDE_AGY_BIN").unwrap_or_else(|_| if default_agy.exists() { default_agy.to_string_lossy().into_owned() } else { "agy".into() });
        let worker_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("claude-agy"));
        let agy_app_dir = std::env::var("CLAUDE_AGY_APP_DIR").ok().filter(|s| !s.is_empty());
        let agy_gemini_dir = std::env::var("CLAUDE_AGY_GEMINI_DIR").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        Config { home, agy_bin, agy_app_dir, agy_gemini_dir, worker_exe }
    }

    pub fn gemini_dir(&self) -> PathBuf {
        self.agy_gemini_dir.clone().unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())).join(".gemini"))
    }

    /// Directory where agy keeps conversations / brain / logs for the sessions we create.
    pub fn agy_data_dir(&self) -> PathBuf {
        self.gemini_dir().join(self.agy_app_dir.as_deref().unwrap_or("antigravity-cli"))
    }

    /// Extra arguments for `agy acp` that follow the configuration (not the per-run log file).
    pub fn agy_acp_args(&self) -> Vec<String> {
        let mut a = Vec::new();
        if let Some(d) = &self.agy_app_dir {
            a.push("--app-data-dir".into());
            a.push(d.clone());
        }
        if let Some(g) = &self.agy_gemini_dir {
            a.push("--gemini-dir".into());
            a.push(g.to_string_lossy().into_owned());
        }
        a
    }
}

pub const TERMINAL: [&str; 6] = ["done", "failed", "cancelled", "timeout", "over_tokens", "over_budget"];

pub fn is_terminal(status: &str) -> bool {
    TERMINAL.contains(&status)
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
        drop(lock); // releases the lock
        Ok(m)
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
        Store::new(Config { home, agy_bin: "agy".into(), agy_app_dir: None, agy_gemini_dir: None, worker_exe: "x".into() })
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

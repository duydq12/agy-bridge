#![allow(dead_code)]
//! Shared fixture: a temp git repo, a fake agy shim with its own state dir, and a store.

use agy_bridge::core::RunOptions;
use agy_bridge::json::Value;
use agy_bridge::store::{Config, Store};
use agy_bridge::util;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Env {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub state: PathBuf,
    pub shim: PathBuf,
    pub store: Store,
}

pub fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(o.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&o.stderr));
}

impl Env {
    pub fn new() -> Env {
        let root = std::env::temp_dir().join(format!("agy_e2e_{}", util::random_hex(5)));
        let repo = root.join("repo");
        let state = root.join("state");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(&state).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "tester"]);
        git(&repo, &["config", "user.email", "tester@example.com"]);
        fs::write(repo.join("src/a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        fs::write(repo.join("src/b.rs"), "// second file\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let shim = root.join("agy");
        let box_home = root.join("boxhome");
        fs::write(&shim, format!("#!/bin/sh\nFAKE_GEMINI_DIR=\"{}\" exec \"{}\" --state \"{}\" \"$@\"\n", box_home.join(".gemini").display(), env!("CARGO_BIN_EXE_fake_agy"), state.display())).unwrap();
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = Config {
            home: root.join("home"),
            agy_bin: shim.to_string_lossy().into_owned(),
            bwrap: env!("CARGO_BIN_EXE_fake_bwrap").to_string(),
            box_home: Some(box_home),
            box_ro: Some(Vec::new()),
            plan: agy_bridge::quota::Plan::Pro,
            worker_exe: PathBuf::from(env!("CARGO_BIN_EXE_agy-bridge")),
            guard: agy_bridge::quota::Guard::default(),
        };
        Env { root, repo, state, shim, store: Store::new(cfg) }
    }

    pub fn opts(&self, prompt: &str) -> RunOptions {
        RunOptions { repo: self.repo.clone(), prompt: prompt.to_string(), model: "hydrogen-high".into(), poll_s: 0, grace_s: 5, timeout_s: 60, ..Default::default() }
    }

    pub fn set_usage(&self, weekly: u32, five: u32) {
        fs::write(self.state.join("usage.txt"), format!("gemini_weekly={}\ngemini_five={}\n", weekly, five)).unwrap();
    }

    pub fn decisions(&self) -> Vec<String> {
        fs::read_to_string(self.state.join("decisions.log")).unwrap_or_default().lines().map(|s| s.to_string()).collect()
    }

    pub fn run_to_end(&self, o: &RunOptions) -> Value {
        let l = agy_bridge::core::start_run(&self.store, o).expect("start_run");
        agy_bridge::core::wait_run(&self.store, &l.run_id, std::time::Duration::from_secs(60)).unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if std::env::var("AGY_TEST_KEEP").is_err() || !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

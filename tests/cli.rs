//! CLI tests: the real binary against the fake agy.

mod common;
use common::Env;
use std::process::{Command, Output};

fn cli(e: &Env, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agy-bridge"))
        .args(args)
        .arg("--home")
        .arg(&e.store.cfg.home)
        .arg("--agy")
        .arg(&e.shim)
        .env("AGY_BRIDGE_BWRAP", env!("CARGO_BIN_EXE_fake_bwrap"))
        .env("AGY_BRIDGE_BOX_HOME", e.store.cfg.box_home())
        .env("AGY_BRIDGE_BOX_RO", "")
        .current_dir(&e.repo)
        .output()
        .unwrap()
}
fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn help_and_unknown_command() {
    let e = Env::new();
    let o = Command::new(env!("CARGO_BIN_EXE_agy-bridge")).arg("help").output().unwrap();
    assert!(out(&o).contains("USAGE") && o.status.success());
    let o = cli(&e, &["frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("unknown command"));
}

#[test]
fn run_list_show_cycle_with_exit_codes() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "Review\nFAKE: cite=src/a.rs:1", "--task", "T-7", "--check", "builtin:cited-lines", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", out(&o), err(&o));
    assert!(out(&o).contains("[done]") && out(&o).contains("verified=yes") && out(&o).contains("task=T-7"));

    let o = cli(&e, &["list", "--task", "T-7"]);
    assert!(out(&o).contains("[done]"));
    let id = out(&o).split_whitespace().next().unwrap().to_string();
    let o = cli(&e, &["show", &id, "--out"]);
    assert!(out(&o).contains("# Report") && out(&o).contains("src/a.rs:1"));
    let o = cli(&e, &["show", &id, "--json"]);
    let v = agy_bridge::json::Value::parse(&out(&o)).unwrap();
    assert_eq!(v.str_of("task_id"), Some("T-7"));
    assert_eq!(v.path(&["check", "passed"]).and_then(|c| c.as_bool()), Some(true));

    // a failing check gives exit status 3
    let o = cli(&e, &["run", "--prompt", "x\nFAKE: cite=src/a.rs:50", "--check", "builtin:cited-lines", "--quiet"]);
    assert_eq!(o.status.code(), Some(3), "{}", out(&o));
    assert!(out(&o).contains("verified=NO") && out(&o).contains("FAILED"));

    // a refused job gives exit status 2 and a message
    e.set_usage(3, 3);
    let o = cli(&e, &["run", "--prompt", "x", "--quiet"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("refusing to start"));
}

#[test]
fn no_wait_prints_the_id_then_wait_and_follow() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "hello", "--no-wait"]);
    let id = out(&o).trim().to_string();
    assert!(id.len() > 10, "{}", err(&o));
    let o = cli(&e, &["wait", &id]);
    assert!(out(&o).contains("[done]"));
    let o = cli(&e, &["follow", &id, "--prompt", "more", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", out(&o), err(&o));
    let o = cli(&e, &["list", "--json"]);
    let v = agy_bridge::json::Value::parse(&out(&o)).unwrap();
    assert_eq!(v.as_arr().unwrap().len(), 2);
}

#[test]
fn usage_prompt_file_and_budget_flags() {
    let e = Env::new();
    let o = cli(&e, &["usage"]);
    assert!(out(&o).contains("Gemini Models") && out(&o).contains("35%"));
    let o = cli(&e, &["usage", "--json"]);
    assert!(agy_bridge::json::Value::parse(&out(&o)).is_ok());
    std::fs::write(e.root.join("p.txt"), "from a file").unwrap();
    let o = cli(&e, &["run", "--prompt-file", e.root.join("p.txt").to_str().unwrap(), "--quiet"]);
    assert_eq!(o.status.code(), Some(0));
    // expensive job: refused for a model, allowed with the human flag
    let o = cli(&e, &["run", "--prompt", "x", "--model", "hydrogen-xhigh", "--budget", "3", "--quiet"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("--allow-spend"));
    let o = cli(&e, &["run", "--prompt", "x", "--model", "hydrogen-xhigh", "--budget", "3", "--allow-spend", "--quiet"]);
    assert_eq!(o.status.code(), Some(0));
    let o = cli(&e, &["run", "--prompt", "x", "--max-tokens", "abc"]);
    assert!(err(&o).contains("not a number"));
}

#[test]
fn council_and_gc_and_cancel() {
    let e = Env::new();
    let o = cli(&e, &["council", "--models", "hydrogen-high,neon-high", "--prompt", "compare\nFAKE: cite=src/a.rs:1", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{} {}", out(&o), err(&o));
    assert!(out(&o).contains("side-by-side:") && out(&o).matches("[done]").count() == 2);
    let o = cli(&e, &["gc"]);
    assert!(out(&o).contains("removed 2 worktrees"), "{}", out(&o));
    let o = cli(&e, &["gc", "--runs"]);
    assert!(out(&o).contains("removed 2 runs"), "{}", out(&o));
    let o = cli(&e, &["cancel", "20260101-000000-zzzz"]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn check_subcommand_verifies_citations() {
    let e = Env::new();
    std::fs::write(e.root.join("o.md"), "see src/a.rs:2 and src/b.rs:1").unwrap();
    let o = cli(&e, &["check", "cited-lines", "--file", e.root.join("o.md").to_str().unwrap(), "--root", e.repo.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(0), "{}", out(&o));
    std::fs::write(e.root.join("o.md"), "see src/a.rs:9").unwrap();
    let o = cli(&e, &["check", "cited-lines", "--file", e.root.join("o.md").to_str().unwrap(), "--root", e.repo.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("INVALID"));
}

#[test]
fn gc_agy_sessions_is_a_dry_run_until_yes() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "hello", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let o = cli(&e, &["show", out(&cli(&e, &["list"])).split_whitespace().next().unwrap()]);
    assert!(out(&o).contains("agy: session fake-") && out(&o).contains("in `antigravity-cli`"), "{}", out(&o));
    let o = cli(&e, &["gc", "--agy-sessions"]);
    assert!(out(&o).contains("would clean") && out(&o).contains("dry run: add --yes"), "{}", out(&o));
    let o = cli(&e, &["gc", "--agy-sessions", "--yes"]);
    assert!(out(&o).contains("cleaned"), "{}", out(&o));
    let o = cli(&e, &["gc", "--agy-sessions", "--yes"]);
    assert!(out(&o).contains("no agy conversations of ours to clean"), "{}", out(&o));
    let o = cli(&e, &["show", out(&cli(&e, &["list"])).split_whitespace().next().unwrap()]);
    assert!(out(&o).contains("(cleaned)"), "{}", out(&o));
}

#[test]
fn logs_command_sources_filters_and_errors() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "hello\nFAKE: cite=src/a.rs:1", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let id = out(&cli(&e, &["list"])).split_whitespace().next().unwrap().to_string();
    // add glog-style content to agy.log: noise, a warning, an email
    let log = e.store.run_dir(&id).unwrap().join("agy.log");
    let mut text = std::fs::read_to_string(&log).unwrap();
    text.push_str("E1216 17:10:28.1 5 file_watcher.go:9] skipping empty or temp file: \nW1216 17:10:28.2 5 cache.go:1] refresh failed for jane.doe@corp.io\nI1216 17:10:28.3 5 a.go:1] home is ");
    text.push_str(&std::env::var("HOME").unwrap_or_default());
    text.push('\n');
    std::fs::write(&log, text).unwrap();

    let o = cli(&e, &["logs", &id]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(out(&o).contains("fake agy log, session fake-") && out(&o).contains("jane.doe@corp.io"), "local view is raw");
    assert!(!out(&o).contains("file_watcher") && err(&o).contains("1 file_watcher noise lines hidden"), "{} / {}", out(&o), err(&o));
    let o = cli(&e, &["logs", &id, "--all"]);
    assert!(out(&o).contains("file_watcher"));
    let o = cli(&e, &["logs", &id, "--level", "warn"]);
    assert!(out(&o).contains("refresh failed") && !out(&o).contains("fake agy log"), "{}", out(&o));
    let o = cli(&e, &["logs", &id, "--redact", "--tail", "5"]);
    assert!(out(&o).contains("[email]") && !out(&o).contains("jane.doe"), "{}", out(&o));
    assert!(err(&o).contains("redactions"));
    let o = cli(&e, &["logs", &id, "--tail", "1"]);
    assert_eq!(out(&o).trim().lines().count(), 1);

    let o = cli(&e, &["logs", &id, "--source", "events"]);
    assert!(out(&o).contains("ALLOW execute [command allowed]") && out(&o).contains("context 1234 tokens") && out(&o).contains("stop end_turn"), "{}", out(&o));
    let o = cli(&e, &["logs", &id, "--source", "stderr"]);
    assert_eq!(o.status.code(), Some(0));
    let o = cli(&e, &["logs", &id, "--source", "nope"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("unknown log source"));
    let o = cli(&e, &["logs", &id, "--level", "loud"]);
    assert!(err(&o).contains("unknown level"));
    let o = cli(&e, &["logs", "20260101-000000-zzzz"]);
    assert!(err(&o).contains("not found"));
    // a run recorded before --log-file existed has no agy.log: say why
    std::fs::remove_file(&log).unwrap();
    let o = cli(&e, &["logs", &id]);
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("has no agy.log") && err(&o).contains("--log-file"), "{}", err(&o));
}

#[test]
fn logs_follow_streams_a_running_run_and_stops_when_it_ends() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "wait\nFAKE: sleep=4", "--no-wait"]);
    let id = out(&o).trim().to_string();
    let t0 = std::time::Instant::now();
    let o = cli(&e, &["logs", &id, "--source", "events", "--follow"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("stop end_turn"), "follow must have printed the events written after it started:\n{}", text);
    assert!(text.contains("ALLOW execute"), "{}", text);
    assert!(t0.elapsed() < std::time::Duration::from_secs(30), "follow must end with the run");
    // following a finished run returns at once
    let t1 = std::time::Instant::now();
    let o = cli(&e, &["logs", &id, "--follow"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(t1.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn an_unknown_plan_is_refused_not_guessed() {
    let e = Env::new();
    let o = cli(&e, &["list", "--plan", "ultra"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("starter, pro or max"), "{}", String::from_utf8_lossy(&o.stderr));
    let o = Command::new(env!("CARGO_BIN_EXE_agy-bridge")).args(["--home"]).arg(&e.store.cfg.home).arg("list").env("AGY_BRIDGE_PLAN", "gold").output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("AGY_BRIDGE_PLAN"), "{}", String::from_utf8_lossy(&o.stderr));
}

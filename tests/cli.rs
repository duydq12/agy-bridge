//! CLI tests: the real binary against the fake agy.

mod common;
use common::Env;
use std::process::{Command, Output};

fn cli(e: &Env, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_claude-agy")).args(args).arg("--home").arg(&e.store.cfg.home).arg("--agy").arg(&e.shim).current_dir(&e.repo).output().unwrap()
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
    let o = Command::new(env!("CARGO_BIN_EXE_claude-agy")).arg("help").output().unwrap();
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
    assert!(out(&o).contains("# Review") && out(&o).contains("src/a.rs:1"));
    let o = cli(&e, &["show", &id, "--json"]);
    let v = claude_agy::json::Value::parse(&out(&o)).unwrap();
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
    let v = claude_agy::json::Value::parse(&out(&o)).unwrap();
    assert_eq!(v.as_arr().unwrap().len(), 2);
}

#[test]
fn usage_prompt_file_and_budget_flags() {
    let e = Env::new();
    let o = cli(&e, &["usage"]);
    assert!(out(&o).contains("Gemini Models") && out(&o).contains("35%"));
    let o = cli(&e, &["usage", "--json"]);
    assert!(claude_agy::json::Value::parse(&out(&o)).is_ok());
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
fn app_dir_flag_reaches_agy() {
    let e = Env::new();
    let o = cli(&e, &["run", "--prompt", "hello", "--app-dir", "antigravity", "--quiet"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let args = std::fs::read_to_string(e.state.join("args.log")).unwrap();
    assert!(args.contains("--app-data-dir antigravity"), "{}", args);
}

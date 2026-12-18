//! Command-line interface (hand-rolled argument parsing, std only).

use crate::checks;
use crate::core::{self, RunOptions, DEFAULT_MODEL};
use crate::json::Value;
use crate::logs;
use crate::mcp;
use crate::quota;
use crate::sandbox;
use crate::store::{self, Config, Store};
use crate::util;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

const BOOL_FLAGS: [&str; 17] = ["orphans", "scratch", "no-wait", "json", "allow-spend", "allow-hits", "runs", "out", "help", "quiet", "keep", "full", "agy-sessions", "yes", "follow", "all", "redact"];

const HELP: &str = "agy-bridge: delegate coding tasks from Claude Code to Antigravity (agy) inside a box

USAGE
  agy-bridge run     (--prompt TEXT | --prompt-file FILE|-) [--repo DIR] [--model M] [--task ID] [--diff RANGE]
                     [--input FILE]... [--path P]... [--out-name NAME] [--check CMD] [--max-tokens N] [--timeout S]
                     [--budget PCT (default: the plan limit)] [--min-weekly PCT] [--max-input-kb KB] [--max-rejects N]
                     [--wrapup SEC (a last turn to write the report after a limit stop; default 120, 0 = none)] [--max-continues N (send agy back after a refused call; default 3)]
                     [--max-disk-mb MB (cap on the growth of the checkout plus its /tmp; default 1000, 0 = none)]
                     [--score NAME (let agy ask for the held-out score of a registered scorer)] [--score-calls N (default 20)]
                     [--allow-spend] [--allow-hits]
                     [--no-wait] [--json]
  agy-bridge verify  RUN_ID [--repo DIR]           (does the patch apply? which tests did agy already prove? read-only)
  agy-bridge list    [--task ID] [--limit N] [--json]
  agy-bridge show    RUN_ID [--out] [--full] [--json]
  agy-bridge wait    ID [--timeout S]               (run id or council id)
  agy-bridge cancel  RUN_ID
  agy-bridge logs    RUN_ID [--source agy|events|stderr|worker] [--tail N] [--level info|warn|error] [--all] [--redact] [--follow]
  agy-bridge follow  RUN_ID (--prompt TEXT | --prompt-file FILE) [--task ID] [--check CMD] [--max-new-tokens N (cap the context growth of this follow-up)] [--no-wait]
  agy-bridge council --models a,b[,c] (same options as run)
  agy-bridge usage   [--json]
  agy-bridge box login      (sign agy in INSIDE the box, once: separate from your keyring)
  agy-bridge box check|show (is the box ready? print exactly how agy is started)
  agy-bridge scorers list | add NAME --cmd COMMAND --data DIR   (held-out scorers: labels agy never sees; see README)
  agy-bridge skills list|pin (the hash-pinned skills allowlist: by default agy sees none of your skills or plugins)
  agy-bridge gc      [--older-than DAYS] [--runs | --scratch]   (remove checkouts; with --scratch also agy's /tmp; --runs removes whole runs)
  agy-bridge gc --agy-sessions [--older-than DAYS] [--yes]   (clean the agy conversations WE created; dry run without --yes)
  agy-bridge gc --agy-sessions --orphans [--older-than DAYS] [--yes]   (conversations in the box that no run knows any more; dry run without --yes)
  agy-bridge mcp                                    (MCP server on stdio)
  agy-bridge check cited-lines [--file OUT] [--root DIR]
  agy-bridge help

GLOBAL  --plan starter|pro|max (account tier = quota points one run may use: 50 / 20 / 10; default pro)   --home DIR (store, default ~/.agy-bridge)   --agy PATH (agy binary)   --box-home DIR (agy sign-in and sessions)
ENV     AGY_BRIDGE_PLAN, AGY_BRIDGE_MIN_WEEKLY, AGY_BRIDGE_MIN_FIVE_HOUR (quota guard, default 15 and 10), AGY_BRIDGE_HOME, AGY_BRIDGE_BIN, AGY_BRIDGE_BWRAP, AGY_BRIDGE_BOX_HOME, AGY_BRIDGE_BOX_RO (read-only toolchain
        mounts, colon separated; default ~/.cargo/bin and ~/.rustup)

agy runs in a throwaway checkout of HEAD inside a bubblewrap box (empty $HOME, cleared environment, only the checkout
writable, network open). It may edit, run commands and tests. It may never delete, move or touch anything outside the
checkout; a deleted tracked file voids the run. The result is patch.diff + receipt.json + commands.log + a report.
--check runs in the run's checkout with AGY_OUT, AGY_RUN_ID, AGY_RUN_DIR, AGY_WORKTREE, AGY_REPO set.
  `builtin:cited-lines` verifies that every cited path:line exists.
Exit status of run/follow: 0 done (and check passed), 3 done but check failed, 1 anything else (incl. violation).
";

struct Args {
    pos: Vec<String>,
    opts: HashMap<String, Vec<String>>,
}

impl Args {
    fn parse(raw: &[String]) -> Result<Args, String> {
        let mut a = Args { pos: Vec::new(), opts: HashMap::new() };
        let mut i = 0;
        while i < raw.len() {
            let t = &raw[i];
            if let Some(name) = t.strip_prefix("--") {
                if let Some((k, v)) = name.split_once('=') {
                    a.opts.entry(k.to_string()).or_default().push(v.to_string());
                } else if BOOL_FLAGS.contains(&name) {
                    a.opts.entry(name.to_string()).or_default().push("true".into());
                } else {
                    i += 1;
                    let v = raw.get(i).ok_or(format!("--{} needs a value", name))?;
                    a.opts.entry(name.to_string()).or_default().push(v.clone());
                }
            } else {
                a.pos.push(t.clone());
            }
            i += 1;
        }
        Ok(a)
    }
    fn get(&self, k: &str) -> Option<&String> {
        self.opts.get(k).and_then(|v| v.last())
    }
    fn all(&self, k: &str) -> Vec<String> {
        self.opts.get(k).cloned().unwrap_or_default()
    }
    fn flag(&self, k: &str) -> bool {
        self.opts.contains_key(k)
    }
    fn num<T: std::str::FromStr>(&self, k: &str) -> Result<Option<T>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.parse::<T>().map(Some).map_err(|_| format!("--{}: {:?} is not a number", k, v)),
        }
    }
}

fn read_prompt(a: &Args) -> Result<String, String> {
    if let Some(p) = a.get("prompt") {
        return Ok(p.clone());
    }
    match a.get("prompt-file") {
        Some(f) if f == "-" => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
            Ok(s)
        }
        Some(f) => std::fs::read_to_string(f).map_err(|e| format!("cannot read {}: {}", f, e)),
        None => Err("give --prompt or --prompt-file".into()),
    }
}

fn run_options(a: &Args, need_prompt: bool) -> Result<RunOptions, String> {
    let mut o = RunOptions::default();
    if need_prompt {
        o.prompt = read_prompt(a)?;
    } else if a.get("prompt").is_some() || a.get("prompt-file").is_some() {
        o.prompt = read_prompt(a)?;
    }
    if let Some(r) = a.get("repo") {
        o.repo = PathBuf::from(r);
    }
    if let Some(m) = a.get("model") {
        o.model = m.clone();
    }
    o.task_id = a.get("task").cloned().unwrap_or_default();
    o.diff = a.get("diff").cloned();
    o.inputs = a.all("input").into_iter().map(PathBuf::from).collect();
    o.export_paths = a.all("path");
    o.out_name = a.get("out-name").cloned();
    o.check = a.get("check").cloned();
    if let Some(n) = a.num::<u64>("max-tokens")? {
        o.max_tokens = n;
    }
    if let Some(n) = a.num::<u64>("timeout")? {
        o.timeout_s = n;
    }
    if let Some(n) = a.num::<f64>("budget")? {
        o.budget_pct = n;
    }
    if let Some(n) = a.num::<u32>("min-weekly")? {
        o.min_weekly = Some(n);
    }
    if let Some(n) = a.num::<u32>("min-five-hour")? {
        o.min_five_hour = Some(n);
    }
    if let Some(n) = a.num::<u64>("max-input-kb")? {
        o.max_input_kb = n;
    }
    if let Some(n) = a.num::<u64>("max-rejects")? {
        o.max_rejects = n;
    }
    o.score = a.get("score").cloned();
    if let Some(n) = a.num::<u64>("score-calls")? {
        o.score_calls = n;
    }
    if let Some(n) = a.num::<u64>("max-disk-mb")? {
        o.max_disk_mb = n;
    }
    if let Some(n) = a.num::<u64>("max-new-tokens")? {
        o.max_new_tokens = n;
    }
    if let Some(n) = a.num::<u64>("wrapup")? {
        o.wrapup_s = n;
    }
    if let Some(n) = a.num::<u32>("max-continues")? {
        o.max_continues = n;
    }
    if let Some(n) = a.num::<u64>("poll")? {
        o.poll_s = n;
    }
    o.allow_spend = a.flag("allow-spend");
    o.allow_hits = a.flag("allow-hits");
    Ok(o)
}

/// Wait for a run, printing a progress line to stderr every 15 s.
fn wait_with_progress(store: &Store, id: &str, quiet: bool) -> Result<Value, String> {
    loop {
        let m = core::wait_run(store, id, Duration::from_secs(15))?;
        if store::is_terminal(m.str_of("status").unwrap_or("")) {
            return Ok(m);
        }
        if !quiet {
            eprintln!(
                "  ... {} {} ctx={}k tools={} elapsed={}s",
                id,
                m.str_of("status").unwrap_or("?"),
                m.path(&["tokens", "context_max"]).and_then(|v| v.as_i64()).unwrap_or(0) / 1000,
                m.i64_of("tool_calls").unwrap_or(0),
                m.get("elapsed_s").and_then(|v| v.as_f64()).unwrap_or(0.0) as i64
            );
        }
    }
}

fn exit_for(m: &Value) -> i32 {
    match (m.str_of("status"), m.bool_of("verified")) {
        (Some("done"), Some(false)) => 3,
        (Some("done"), _) => 0,
        _ => 1,
    }
}

fn print_meta(m: &Value, json: bool) {
    if json {
        print!("{}", m.pretty());
    } else {
        println!("{}", core::summary(m));
        if let Some(c) = m.get("check") {
            println!("check {}: {} {}", c.str_of("cmd").unwrap_or("?"), if c.bool_of("passed") == Some(true) { "passed" } else { "FAILED" }, util::truncate_chars(c.str_of("output").unwrap_or(""), 400));
        }
        if let Some(w) = m.get("warnings").and_then(|w| w.as_arr()) {
            for x in w {
                println!("warning: {}", x.as_str().unwrap_or(""));
            }
        }
        if let Some(v) = m.get("violations").and_then(|v| v.as_arr()) {
            for x in v {
                println!("VIOLATION: {}", x.as_str().unwrap_or(""));
            }
        }
        if let Some(d) = m.get("agy_data") {
            println!(
                "agy: session {} in `{}`{}, {} KB, log {}",
                m.str_of("session_id").unwrap_or("?"),
                d.str_of("app_dir").unwrap_or("?"),
                if d.bool_of("deleted") == Some(true) { " (cleaned)" } else { "" },
                d.i64_of("bytes").unwrap_or(0) / 1024,
                d.str_of("log").unwrap_or("?")
            );
        }
    }
}

pub fn main_with(args: Vec<String>) -> i32 {
    match real_main(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {}", e);
            2
        }
    }
}

fn real_main(raw: Vec<String>) -> Result<i32, String> {
    let Some(cmd) = raw.first().cloned() else {
        print!("{}", HELP);
        return Ok(0);
    };
    let a = Args::parse(&raw[1..])?;
    let mut cfg = Config::from_env();
    if let Some(h) = a.get("home") {
        cfg.home = PathBuf::from(h);
    }
    if let Some(p) = a.get("plan") {
        cfg.plan = quota::Plan::parse(p)?;
    } else if let Some(v) = std::env::var("AGY_BRIDGE_PLAN").ok().filter(|v| !v.trim().is_empty()) {
        cfg.plan = quota::Plan::parse(&v).map_err(|e| format!("AGY_BRIDGE_PLAN: {}", e))?;
    }
    cfg.guard = quota::Guard::from_env()?;
    if let Some(b) = a.get("agy") {
        cfg.agy_bin = b.clone();
    }
    if let Some(d) = a.get("box-home") {
        cfg.box_home = Some(PathBuf::from(d));
    }
    let store = Store::new(cfg);
    let json = a.flag("json");
    match cmd.as_str() {
        "help" | "--help" | "-h" => {
            print!("{}", HELP);
            Ok(0)
        }
        "run" => {
            let o = run_options(&a, true)?;
            let l = core::start_run(&store, &o)?;
            finish_start(&store, &l.run_id, &a, json)
        }
        "follow" => {
            let id = a.pos.first().ok_or("follow needs a run id")?;
            let o = run_options(&a, true)?;
            let base = RunOptions { model: DEFAULT_MODEL.into(), ..o.clone() };
            let l = core::start_follow(&store, id, &o.prompt, &base)?;
            finish_start(&store, &l.run_id, &a, json)
        }
        "council" => {
            let o = run_options(&a, true)?;
            let models: Vec<String> = a.get("models").ok_or("council needs --models a,b[,c]")?.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            let cid = core::start_council(&store, &o, &models)?;
            eprintln!("council {} started", cid);
            if a.flag("no-wait") {
                println!("{}", cid);
                return Ok(0);
            }
            let runs = loop {
                let r = core::wait_council(&store, &cid, Duration::from_secs(15))?;
                if r.iter().all(|m| store::is_terminal(m.str_of("status").unwrap_or(""))) {
                    break r;
                }
                if !a.flag("quiet") {
                    eprintln!("  ... {}", r.iter().map(|m| format!("{}={}", m.str_of("model").unwrap_or("?"), m.str_of("status").unwrap_or("?"))).collect::<Vec<_>>().join(" "));
                }
            };
            let (_, path) = core::render_council(&store, &cid)?;
            for m in &runs {
                println!("{}", core::summary(m));
            }
            println!("side-by-side: {}", path.display());
            Ok(if runs.iter().all(|m| exit_for(m) == 0) { 0 } else { 1 })
        }
        "wait" => {
            let id = a.pos.first().ok_or("wait needs an id")?;
            if id.starts_with("c-") {
                let runs = core::wait_council(&store, id, Duration::from_secs(a.num::<u64>("timeout")?.unwrap_or(3600)))?;
                for m in &runs {
                    println!("{}", core::summary(m));
                }
                return Ok(0);
            }
            let m = core::wait_run(&store, id, Duration::from_secs(a.num::<u64>("timeout")?.unwrap_or(3600)))?;
            print_meta(&m, json);
            Ok(exit_for(&m))
        }
        "list" => {
            let limit = a.num::<usize>("limit")?.unwrap_or(20);
            let runs = core::list_runs(&store, a.get("task").map(|s| s.as_str()), limit);
            if json {
                println!("{}", Value::Arr(runs).to_json());
            } else if runs.is_empty() {
                println!("no runs in {}", store.runs_dir().display());
            } else {
                for m in &runs {
                    println!("{}", core::summary(m));
                }
            }
            Ok(0)
        }
        "show" => {
            let id = a.pos.first().ok_or("show needs a run id")?;
            let m = core::get_run(&store, id)?;
            print_meta(&m, json);
            if a.flag("out") || a.flag("full") {
                if let Some(p) = m.str_of("out_path") {
                    println!("\n----- {} -----\n{}", p, util::read_to_string_lossy(std::path::Path::new(p)));
                }
            }
            Ok(0)
        }
        "cancel" => {
            let id = a.pos.first().ok_or("cancel needs a run id")?;
            println!("{}", core::cancel_run(&store, id)?);
            Ok(0)
        }
        "logs" => {
            let id = a.pos.first().ok_or("logs needs a run id")?;
            let src = logs::Source::parse(a.get("source").map(|s| s.as_str()).unwrap_or("agy"))?;
            let mut o = logs::Opts::default();
            if let Some(n) = a.num::<usize>("tail")? {
                o.tail = n;
            }
            if let Some(l) = a.get("level") {
                o.min_level = logs::Level::parse(l)?;
            }
            o.all = a.flag("all");
            o.redact = a.flag("redact");
            if a.flag("follow") {
                // a run that was just started has no log yet: wait for the file while the run is alive
                let path = logs::path_for(&store, id, src)?;
                let t0 = std::time::Instant::now();
                while !path.exists() && t0.elapsed() < Duration::from_secs(120) {
                    if store::is_terminal(core::get_run(&store, id)?.str_of("status").unwrap_or("")) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
            let (path, v) = logs::for_run(&store, id, src, &o)?;
            eprintln!(
                "# {} ({} lines, showing {}{}{})",
                path.display(),
                v.total_lines,
                v.shown_lines,
                if v.noise_hidden > 0 { format!(", {} file_watcher noise lines hidden: --all", v.noise_hidden) } else { String::new() },
                if o.redact { format!(", {} redactions", v.redactions) } else { String::new() }
            );
            if !v.text.is_empty() {
                println!("{}", v.text);
            }
            if a.flag("follow") {
                follow_log(&store, id, src, &o, &path)?;
            }
            Ok(0)
        }
        "usage" => {
            let u = quota::read_usage(&store.cfg.generic_script()?.to_string_lossy())?;
            if json {
                println!("{}", u.to_value().pretty());
            } else {
                println!("{}", core::plan_line(&store));
                println!("{}", core::guard_line(&store));
                for g in &u.groups {
                    println!(
                        "{:<24} weekly {:>3}% left (resets {})   five-hour {:>3}% left (resets {})",
                        g.name,
                        g.weekly.map(|n| n.to_string()).unwrap_or("?".into()),
                        g.weekly_reset,
                        g.five_hour.map(|n| n.to_string()).unwrap_or("?".into()),
                        g.five_hour_reset
                    );
                }
            }
            Ok(0)
        }
        "gc" if a.flag("agy-sessions") && a.flag("orphans") => {
            let days = a.num::<f64>("older-than")?.unwrap_or(0.0);
            let execute = a.flag("yes");
            let lines = core::gc_orphan_conversations(&store, days, execute)?;
            for l in &lines {
                println!("{}", l);
            }
            if lines.is_empty() {
                println!("no orphan conversations");
            } else if !execute {
                println!("dry run: add --yes to clean");
            }
            Ok(0)
        }
        "gc" if a.flag("agy-sessions") => {
            let days = a.num::<f64>("older-than")?.unwrap_or(0.0);
            let execute = a.flag("yes");
            let lines = core::gc_agy_sessions(&store, days, execute)?;
            for l in &lines {
                println!("{}", l);
            }
            if lines.is_empty() {
                println!("no agy conversations of ours to clean");
            } else if !execute {
                println!("dry run: add --yes to clean");
            }
            Ok(0)
        }
        "gc" => {
            let days = a.num::<f64>("older-than")?.unwrap_or(0.0);
            let (n, bytes) = core::gc(&store, days, a.flag("runs"), a.flag("scratch"))?;
            println!("removed {} {} ({} KB)", n, if a.flag("runs") { "runs" } else if a.flag("scratch") { "worktrees and scratch dirs" } else { "worktrees" }, bytes / 1024);
            Ok(0)
        }
        "verify" => {
            let id = a.pos.first().ok_or("verify needs a run id")?;
            let repo = a.get("repo").map(PathBuf::from);
            let v = core::verify_run(&store, id, repo.as_deref())?;
            print!("{}", v.text);
            Ok(if v.ok { 0 } else { 1 })
        }
        "box" => match a.pos.first().map(|s| s.as_str()) {
            Some("login") => {
                let script = store.cfg.generic_script()?;
                eprintln!("Signing agy in INSIDE the box. This sign-in is separate from the one in your keyring; its token is stored in\n{}\nOpen the URL, sign in, paste the code.", store.cfg.agy_data_dir().display());
                let st = std::process::Command::new(&script).args(["login", "--no-browser"]).status().map_err(|e| format!("cannot start the box: {}", e))?;
                Ok(st.code().unwrap_or(1))
            }
            Some("check") => {
                let script = store.cfg.generic_script()?;
                println!("box ok: {} ({})", sandbox::preflight(&script)?, script.display());
                Ok(0)
            }
            Some("show") => {
                let script = store.cfg.generic_script()?;
                println!("# {}\n{}", script.display(), std::fs::read_to_string(&script).unwrap_or_default().replace(" '--", "\n  '--"));
                Ok(0)
            }
            _ => Err("usage: agy-bridge box login|check|show".into()),
        },
        "skills" => match a.pos.first().map(|s| s.as_str()) {
            Some("list") => {
                let (dir, manifest) = sandbox::skills_paths(&store.cfg.home);
                println!("allowlist: {}\npin:       {}", dir.display(), manifest.display());
                match sandbox::skills_dir(&store.cfg.home) {
                    Ok(Some(_)) => print!("status: pinned and verified, mounted read-only in the box\n{}", sandbox::skills_manifest_text(&dir)?),
                    Ok(None) => println!("status: empty: agy sees none of your skills or plugins (the default)"),
                    Err(e) => println!("status: NOT USABLE: {}", e),
                }
                Ok(0)
            }
            Some("pin") => {
                let text = sandbox::skills_pin(&store.cfg.home)?;
                print!("pinned:\n{}", text);
                println!("Review these files first: a pinned skill is read by agy as trusted instructions.");
                Ok(0)
            }
            _ => Err("usage: agy-bridge skills list|pin".into()),
        },
        "scorers" => match a.pos.first().map(|s| s.as_str()) {
            Some("list") => {
                let v = crate::score::list(&store.cfg.home);
                println!("registered in {}", crate::score::scorers_dir(&store.cfg.home).display());
                for s in &v {
                    println!("{}  cmd: {}  data: {} ({} KB)", s.name, s.cmd, s.data.display(), crate::export::dir_size(&s.data) / 1024);
                }
                if v.is_empty() {
                    println!("(none) register one: agy-bridge scorers add NAME --cmd 'python3 score.py' --data DIR");
                }
                Ok(0)
            }
            Some("add") => {
                let name = a.pos.get(1).ok_or("usage: agy-bridge scorers add NAME --cmd COMMAND --data DIR")?;
                let cmd = a.get("cmd").ok_or("give --cmd COMMAND (it runs in the data directory; it must print a last line `score=<number>`)")?;
                let data = a.get("data").ok_or("give --data DIR (labels and the scoring harness: agy never sees it)")?;
                crate::score::add(&store.cfg.home, name, cmd, std::path::Path::new(data))?;
                println!("registered scorer {}. Use it with: agy-bridge run --score {} ...\nThe command runs in a box without network, with the data and the checkout read-only ($SCORE_DATA, $AGY_CHECKOUT); agy only ever sees the line `score=<number>`.", name, name);
                Ok(0)
            }
            _ => Err("usage: agy-bridge scorers list | scorers add NAME --cmd COMMAND --data DIR".into()),
        },
        "mcp" => {
            mcp::serve(store);
            Ok(0)
        }
        "check" => {
            if a.pos.first().map(|s| s.as_str()) != Some("cited-lines") {
                return Err("usage: agy-bridge check cited-lines [--file OUT] [--root DIR]".into());
            }
            let file = a.get("file").cloned().or_else(|| std::env::var("AGY_OUT").ok()).ok_or("give --file or set AGY_OUT")?;
            let root = a.get("root").cloned().or_else(|| std::env::var("AGY_WORKTREE").ok()).unwrap_or_else(|| ".".into());
            let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {}", file, e))?;
            let rep = checks::check_cited_lines(&text, std::path::Path::new(&root));
            println!("{}", rep.to_text());
            Ok(if rep.passed() { 0 } else { 1 })
        }
        "worker" => {
            let id = a.pos.first().ok_or("worker needs a run id")?;
            match core::worker_main(&store, id) {
                Ok(()) => Ok(0),
                Err(e) => {
                    eprintln!("worker error: {}", e);
                    let _ = store.update_meta(id, |m| {
                        m.set("status", "failed");
                        m.set("error", format!("worker error: {}", e));
                        m.set("finished", util::iso(util::now_secs()));
                    });
                    Ok(1)
                }
            }
        }
        other => Err(format!("unknown command {:?}; try `agy-bridge help`", other)),
    }
}

fn finish_start(store: &Store, id: &str, a: &Args, json: bool) -> Result<i32, String> {
    if a.flag("no-wait") {
        println!("{}", id);
        return Ok(0);
    }
    eprintln!("run {} started", id);
    let m = wait_with_progress(store, id, a.flag("quiet"))?;
    print_meta(&m, json);
    Ok(exit_for(&m))
}

/// Print what is appended to a log until the run is finished and the file stops growing.
fn follow_log(store: &Store, id: &str, src: logs::Source, o: &logs::Opts, path: &std::path::Path) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut offset = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut pending = String::new();
    let home = std::env::var("HOME").unwrap_or_default();
    loop {
        let finished = store::is_terminal(core::get_run(store, id)?.str_of("status").unwrap_or(""));
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len > offset {
            let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
            f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            offset += buf.len() as u64;
            pending.push_str(&String::from_utf8_lossy(&buf));
            if let Some(i) = pending.rfind('\n') {
                let complete: String = pending.drain(..=i).collect();
                let v = logs::render(&complete, src, &logs::Opts { tail: usize::MAX, ..o.clone() }, &home);
                if !v.text.is_empty() {
                    println!("{}", v.text);
                }
            }
        } else if finished {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

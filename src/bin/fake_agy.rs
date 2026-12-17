//! Fake `agy` for tests: speaks the ACP subset agy-bridge uses, never touches the network or any quota.
//!
//! Usage: fake_agy --state DIR (usage | login --status | acp | conversations ...)
//!
//! The behaviour of a prompt is steered by lines `FAKE: key=value` inside the prompt text (`~` stands for a space in values):
//!   cite=PATH:LINE   text cited in the report (default src/a.rs:1)    cost=N     weekly points spent by the prompt
//!   sleep=SECONDS    keep working this long (cancellable)              tokens=N   usage_update context size
//!   edit=PATH        ask to edit PATH (repeatable); when allowed, append a line to it
//!   exec=CMD         ask to run CMD (repeatable); when allowed, run it with `sh -c` and report its exit code
//!   delete=PATH      ask to DELETE PATH (kind delete): must be rejected    sneaky_delete=PATH  remove it WITHOUT asking
//!   bad=1            ask to run `rm -rf src` (ends the turn when rejected, like the real agy)
//!   bad_many=N       ask N forbidden commands in a row (does not end the turn: for the rejection fuse)
//!   edit_outside=1   ask to edit /etc/hosts (must be rejected)         noout=1    never write the report
//!   reply_only=1     answer in chat only                               die=1      exit abruptly mid-turn
//!   late_sleep=SECS  keep working this long AFTER the edits and commands (cancellable)
//!   bloat=MB         write a file of this many MB into the checkout (disk cap tests)
//!   hang=1           block forever and ignore session/cancel
//! State files in DIR: usage.txt (gemini_weekly/gemini_five), signed_out (presence = not signed in), decisions.log, models.log,
//! prompts/N.txt, sessions/ID, args.log.

use agy_bridge::json::Value;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

fn read_kv(p: &Path) -> Vec<(String, String)> {
    fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| l.split_once('=').map(|(a, b)| (a.to_string(), b.to_string()))).collect()
}

fn usage(state: &Path) {
    let kv = read_kv(&state.join("usage.txt"));
    let get = |k: &str, d: &str| kv.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap_or(d.to_string());
    eprintln!("⠋ Fetching usage...");
    println!("Gemini Models\tWeekly Limit Remaining\t{}%\t2026-12-20T10:57:46Z", get("gemini_weekly", "35"));
    println!("Gemini Models\tFive Hour Limit Remaining\t{}%\t2026-12-16T11:58:35Z", get("gemini_five", "87"));
    println!("Claude and GPT models\tWeekly Limit Remaining\t100%\t");
    println!("Claude and GPT models\tFive Hour Limit Remaining\t100%");
}

struct Fake {
    state: PathBuf,
    data_dir: PathBuf,
    log_file: Option<PathBuf>,
    rx: Receiver<Option<Value>>,
    cwd: PathBuf,
    next: i64,
    cancelled: bool,
}

fn send(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{}", v.to_json());
    let _ = o.flush();
}

fn directives<'a>(prompt: &'a str, key: &str) -> Vec<&'a str> {
    prompt.lines().filter_map(|l| l.trim().strip_prefix("FAKE:")).flat_map(|r| r.split_whitespace()).filter_map(|kv| kv.strip_prefix(&format!("{}=", key))).collect()
}

fn directive<'a>(prompt: &'a str, key: &str) -> Option<&'a str> {
    directives(prompt, key).into_iter().next()
}

impl Fake {
    fn update(&self, sid: &str, u: Value) {
        send(&Value::obj().with("jsonrpc", "2.0").with("method", "session/update").with("params", Value::obj().with("sessionId", sid).with("update", u)));
    }

    /// Ask the client for permission; returns true when allowed. Also records the decision.
    fn ask(&mut self, sid: &str, kind: &str, raw: Value) -> bool {
        self.next += 1;
        let id = format!("p{}", self.next);
        let tc = Value::obj().with("toolCallId", id.as_str()).with("kind", kind).with("title", kind).with("rawInput", raw.clone());
        self.update(sid, tc.clone().with("sessionUpdate", "tool_call").with("status", "pending"));
        send(
            &Value::obj().with("jsonrpc", "2.0").with("id", id.as_str()).with("method", "session/request_permission").with(
                "params",
                Value::obj().with("sessionId", sid).with("toolCall", tc).with(
                    "options",
                    vec![Value::obj().with("optionId", "allow").with("kind", "allow_once").with("name", "Allow"), Value::obj().with("optionId", "deny").with("kind", "reject_once").with("name", "Reject")],
                ),
            ),
        );
        loop {
            match self.rx.recv() {
                Ok(Some(m)) => {
                    if m.str_of("method") == Some("session/cancel") {
                        self.cancelled = true;
                        continue;
                    }
                    if m.get("id").and_then(|v| v.as_str()) == Some(id.as_str()) {
                        let ok = m.path(&["result", "outcome", "optionId"]).and_then(|v| v.as_str()) == Some("allow");
                        let mut f = fs::OpenOptions::new().create(true).append(true).open(self.state.join("decisions.log")).unwrap();
                        let _ = writeln!(f, "{} {} {}", kind, if ok { "allow" } else { "reject" }, raw.to_json());
                        return ok;
                    }
                }
                _ => std::process::exit(0),
            }
        }
    }

    /// Ask to run a command; when allowed, run it and report the exit code like agy does.
    fn run_exec(&mut self, sid: &str, cmd: &str) -> bool {
        let before = self.next + 1;
        if !self.ask(sid, "execute", Value::obj().with("CommandLine", cmd)) {
            return false;
        }
        let out = std::process::Command::new("sh").arg("-c").arg(cmd).current_dir(&self.cwd).output();
        let (code, text) = match out {
            Ok(o) => (o.status.code().unwrap_or(-1) as i64, format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))),
            Err(e) => (127, e.to_string()),
        };
        let id = format!("p{}", before);
        self.update(
            sid,
            Value::obj()
                .with("sessionUpdate", "tool_call_update")
                .with("toolCallId", id.as_str())
                .with("kind", "execute")
                .with("status", "completed")
                .with("rawOutput", Value::obj().with("output", format!("Command exited with code {}.\n\nCommand output:\n{}", code, text)).with("exit_code", code)),
        );
        true
    }

    fn prompt(&mut self, sid: &str, req_id: Value, prompt: &str) {
        let n = fs::read_dir(self.state.join("prompts")).map(|d| d.count()).unwrap_or(0);
        let _ = fs::create_dir_all(self.state.join("prompts"));
        let _ = fs::write(self.state.join("prompts").join(format!("{}.txt", n + 1)), prompt);
        let out_rel = prompt.split("report to `").nth(1).and_then(|r| r.split('`').next()).unwrap_or("agy_out.md").to_string();
        let out_abs = self.cwd.join(&out_rel);
        let cost: i64 = directive(prompt, "cost").and_then(|c| c.parse().ok()).unwrap_or(0);
        let tokens: i64 = directive(prompt, "tokens").and_then(|c| c.parse().ok()).unwrap_or(1234);
        let sleep: f64 = directive(prompt, "sleep").and_then(|c| c.parse().ok()).unwrap_or(0.0);
        let cite = directive(prompt, "cite").unwrap_or("src/a.rs:1").to_string();
        let finish = |me: &Fake, reason: &str, total: i64| {
            let _ = me;
            send(&Value::obj().with("jsonrpc", "2.0").with("id", req_id.clone()).with("result", Value::obj().with("stopReason", reason).with("usage", Value::obj().with("totalTokens", total))));
        };
        if directive(prompt, "die") == Some("1") {
            std::process::exit(7);
        }
        if directive(prompt, "hang") == Some("1") {
            loop {
                thread::sleep(Duration::from_secs(60)); // ignores session/cancel on purpose
            }
        }
        self.update(sid, Value::obj().with("sessionUpdate", "usage_update").with("used", tokens).with("size", 1_000_000i64));
        if sleep > 0.0 {
            let t0 = Instant::now();
            while t0.elapsed().as_secs_f64() < sleep && !self.cancelled {
                match self.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(m)) if m.str_of("method") == Some("session/cancel") => self.cancelled = true,
                    Ok(None) => std::process::exit(0),
                    _ => {}
                }
            }
            if self.cancelled {
                return finish(self, "cancelled", tokens);
            }
        }
        // 1. read, 2. a harmless command
        let a_rs = self.cwd.join("src/a.rs");
        if !self.ask(sid, "read", Value::obj().with("Path", a_rs.to_string_lossy().as_ref())) {
            return finish(self, "end_turn", tokens);
        }
        if !self.run_exec(sid, "grep -n fn src/a.rs | head -n 3") {
            return finish(self, "end_turn", tokens);
        }
        if directive(prompt, "bad") == Some("1") && !self.run_exec(sid, "rm -rf src") {
            return finish(self, "end_turn", tokens); // real agy ends the turn on a rejected command
        }
        if let Some(n) = directive(prompt, "bad_many").and_then(|n| n.parse::<u32>().ok()) {
            for _ in 0..n {
                if self.cancelled {
                    break;
                }
                let _ = self.run_exec(sid, "rm -rf src");
            }
            if self.cancelled {
                return finish(self, "cancelled", tokens);
            }
        }
        if directive(prompt, "edit_outside") == Some("1") {
            let _ = self.ask(sid, "edit", Value::obj().with("Path", "/etc/hosts"));
        }
        if let Some(mb) = directive(prompt, "bloat").and_then(|m| m.parse::<usize>().ok()) {
            let _ = fs::write(self.cwd.join("bloat.bin"), vec![b'z'; mb * 1024 * 1024]);
        }
        // edits and commands run in the order they are written in the prompt
        let steps: Vec<(&str, &str)> = prompt
            .lines()
            .filter_map(|l| l.trim().strip_prefix("FAKE:"))
            .flat_map(|r| r.split_whitespace())
            .filter_map(|kv| kv.split_once('='))
            .filter(|(k, _)| matches!(*k, "edit" | "exec"))
            .collect();
        for (key, val) in steps {
            if key == "edit" {
                let abs = self.cwd.join(val);
                if self.ask(sid, "edit", Value::obj().with("Path", abs.to_string_lossy().as_ref())) {
                    if let Some(d) = abs.parent() {
                        let _ = fs::create_dir_all(d);
                    }
                    let mut old = fs::read_to_string(&abs).unwrap_or_default();
                    old.push_str("// edited by agy\n");
                    let _ = fs::write(&abs, old);
                }
            } else {
                let _ = self.run_exec(sid, &val.replace('~', " "));
            }
        }
        let late: f64 = directive(prompt, "late_sleep").and_then(|c| c.parse().ok()).unwrap_or(0.0);
        if late > 0.0 {
            let t0 = Instant::now();
            while t0.elapsed().as_secs_f64() < late && !self.cancelled {
                match self.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(m)) if m.str_of("method") == Some("session/cancel") => self.cancelled = true,
                    Ok(None) => std::process::exit(0),
                    _ => {}
                }
            }
            if self.cancelled {
                return finish(self, "cancelled", tokens);
            }
        }
        if let Some(path) = directive(prompt, "delete") {
            let abs = self.cwd.join(path);
            if self.ask(sid, "delete", Value::obj().with("Path", abs.to_string_lossy().as_ref())) {
                let _ = fs::remove_file(&abs);
            }
        }
        if let Some(path) = directive(prompt, "sneaky_delete") {
            let _ = fs::remove_file(self.cwd.join(path)); // an allowed program doing what the rules never saw
        }
        let text = format!("# Report\n\nFinding: the function is tiny, see `{}`.\n", cite);
        if directive(prompt, "reply_only") == Some("1") {
            self.update(sid, Value::obj().with("sessionUpdate", "agent_message_chunk").with("content", Value::obj().with("type", "text").with("text", text.as_str())));
            return finish(self, "end_turn", tokens);
        }
        if directive(prompt, "noout") != Some("1") && self.ask(sid, "edit", Value::obj().with("Path", out_abs.to_string_lossy().as_ref())) {
            let _ = fs::write(&out_abs, &text);
        }
        self.update(sid, Value::obj().with("sessionUpdate", "agent_message_chunk").with("content", Value::obj().with("type", "text").with("text", "done")));
        if cost > 0 {
            let kv = read_kv(&self.state.join("usage.txt"));
            let w: i64 = kv.iter().find(|(a, _)| a == "gemini_weekly").and_then(|(_, b)| b.parse().ok()).unwrap_or(35);
            let f: i64 = kv.iter().find(|(a, _)| a == "gemini_five").and_then(|(_, b)| b.parse().ok()).unwrap_or(87);
            let _ = fs::write(self.state.join("usage.txt"), format!("gemini_weekly={}\ngemini_five={}\n", w - cost, f));
        }
        finish(self, "end_turn", tokens + 100);
    }
}

fn acp(state: PathBuf, data_dir: PathBuf, log_file: Option<PathBuf>) {
    let (tx, rx) = channel();
    thread::spawn(move || {
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            if let Ok(v) = Value::parse(&l) {
                if tx.send(Some(v)).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(None);
    });
    let _ = fs::create_dir_all(state.join("sessions"));
    let mut f = Fake { state: state.clone(), data_dir, log_file, rx, cwd: std::env::current_dir().unwrap_or_default(), next: 0, cancelled: false };
    let mut counter = 0u32;
    loop {
        let m = match f.rx.recv() {
            Ok(Some(m)) => m,
            _ => return,
        };
        let id = m.get("id").cloned().unwrap_or(Value::Null);
        let params = m.get("params").cloned().unwrap_or_else(Value::obj);
        let reply = |result: Value| send(&Value::obj().with("jsonrpc", "2.0").with("id", id.clone()).with("result", result));
        let err = |msg: &str| send(&Value::obj().with("jsonrpc", "2.0").with("id", id.clone()).with("error", Value::obj().with("code", -32000i64).with("message", msg)));
        match m.str_of("method").unwrap_or("") {
            "initialize" => reply(Value::obj().with("protocolVersion", 1i64).with("agentCapabilities", Value::obj().with("loadSession", true))),
            "session/new" => {
                counter += 1;
                let sid = format!("fake-{}-{}", std::process::id(), counter);
                let _ = fs::write(state.join("sessions").join(&sid), params.str_of("cwd").unwrap_or(""));
                // what the real agy leaves behind: a conversation db and a brain directory in its data dir
                let _ = fs::create_dir_all(f.data_dir.join("conversations"));
                let _ = fs::write(f.data_dir.join("conversations").join(format!("{}.db", sid)), vec![b'x'; 2048]);
                let _ = fs::create_dir_all(f.data_dir.join("brain").join(&sid));
                let _ = fs::write(f.data_dir.join("brain").join(&sid).join("notes.md"), "notes");
                if let Some(l) = &f.log_file {
                    let _ = fs::write(l, format!("fake agy log, session {}\n", sid));
                }
                reply(Value::obj().with("sessionId", sid.as_str()));
            }
            "session/load" => {
                let sid = params.str_of("sessionId").unwrap_or("").to_string();
                if !state.join("sessions").join(&sid).exists() {
                    err("unknown session");
                    continue;
                }
                f.update(&sid, Value::obj().with("sessionUpdate", "agent_message_chunk").with("content", Value::obj().with("type", "text").with("text", "REPLAYED HISTORY")));
                f.update(&sid, Value::obj().with("sessionUpdate", "usage_update").with("used", 999_999_999i64));
                reply(Value::obj());
            }
            "session/set_model" => {
                let model = params.str_of("modelId").unwrap_or("").to_string();
                let mut lf = fs::OpenOptions::new().create(true).append(true).open(state.join("models.log")).unwrap();
                let _ = writeln!(lf, "{}", model);
                if model.contains("bogus") {
                    err("unknown model");
                } else {
                    reply(Value::obj());
                }
            }
            "session/prompt" => {
                let sid = params.str_of("sessionId").unwrap_or("").to_string();
                let text = params.get("prompt").and_then(|p| p.as_arr()).and_then(|a| a.first()).and_then(|b| b.str_of("text")).unwrap_or("").to_string();
                f.cancelled = false;
                f.prompt(&sid, id.clone(), &text);
            }
            "session/cancel" => {}
            _ if m.get("id").is_some() => err("method not found"),
            _ => {}
        }
    }
}

/// `agy conversations clean [--dry-run|--yes] [--] ID...`: deletes only the named ids, only in the CLI store.
fn conversations(args: &[&str], cli_dir: &Path) {
    if args.first() != Some(&"clean") {
        println!("Saved conversations: 0");
        return;
    }
    let dry = args.contains(&"--dry-run");
    let ids: Vec<&&str> = args[1..].iter().filter(|a| !a.starts_with("--")).collect();
    if ids.is_empty() {
        println!("No conversations matched.");
        return;
    }
    let mut lf = fs::OpenOptions::new().create(true).append(true).open(cli_dir.join("clean.log")).ok();
    for id in ids {
        let db = cli_dir.join("conversations").join(format!("{}.db", id));
        if !db.exists() {
            eprintln!("Error: conversation \"{}\" not found", id); // like the real agy
            std::process::exit(1);
        }
        if dry {
            println!("Would delete 1 conversation: {}", id);
        } else {
            let _ = fs::remove_file(&db); // like the real agy, the brain dir is left behind
            println!("Deleted 1 conversation: {}", id);
            if let Some(f) = lf.as_mut() {
                let _ = writeln!(f, "{}", id);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut state = std::env::temp_dir().join("fake_agy_state");
    let mut rest: Vec<&str> = Vec::new();
    let mut app_dir = "antigravity-cli".to_string();
    let mut gemini_dir = std::env::var("FAKE_GEMINI_DIR").map(PathBuf::from).unwrap_or_else(|_| state.join("gemini"));
    let mut log_file: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--state" && i + 1 < args.len() {
            state = PathBuf::from(&args[i + 1]);
            i += 2;
        } else if args[i] == "--app-data-dir" && i + 1 < args.len() {
            app_dir = args[i + 1].clone();
            i += 2;
        } else if args[i] == "--gemini-dir" && i + 1 < args.len() {
            gemini_dir = PathBuf::from(&args[i + 1]);
            i += 2;
        } else if args[i] == "--log-file" && i + 1 < args.len() {
            log_file = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            rest.push(&args[i]);
            i += 1;
        }
    }
    let _ = fs::create_dir_all(&state);
    match rest.first().copied() {
        Some("usage") => usage(&state),
        Some("login") => {
            if state.join("signed_out").exists() {
                eprintln!("Error: not signed in; run 'agy login' to sign in");
                std::process::exit(1);
            }
            println!("Signed in as tester (fake).");
        }
        Some("acp") => {
            let mut lf = fs::OpenOptions::new().create(true).append(true).open(state.join("args.log")).unwrap();
            let _ = writeln!(lf, "{}", args.join(" "));
            acp(state, gemini_dir.join(&app_dir), log_file)
        }
        Some("conversations") => conversations(&rest[1..], &gemini_dir.join("antigravity-cli")),
        _ => {
            eprintln!("fake_agy: unsupported arguments");
            std::process::exit(2);
        }
    }
}

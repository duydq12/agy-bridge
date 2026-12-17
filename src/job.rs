//! One ACP job: start `agy acp` (through the box script), open (or load) a session, pick the model, send the prompt, answer
//! every permission request by rule, record every command agy ran with its exit code and the checkout state right after it,
//! and enforce wall time / token cap / quota budget / rejection fuse / cancellation.

use crate::acp::{AcpProc, Recv};
use crate::json::Value;
use crate::perms::{self, Policy};
use crate::quota;
use crate::snap::Snap;
use crate::util;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub struct JobSpec {
    pub agy_bin: String,
    /// Extra flags for `agy acp` (log file, data dir).
    pub agy_args: Vec<String>,
    pub worktree: PathBuf,
    pub out_rel: String,
    pub model: String,
    pub prompt: String,
    /// Resume this agy session (`session/load`) instead of creating a new one.
    pub load_session: Option<String>,
    pub log_path: PathBuf,
    pub stderr_path: PathBuf,
    pub timeout: Duration,
    /// Cancel when the context size reported by agy exceeds this (0 = no cap).
    pub max_tokens: u64,
    /// Cancel when the weekly quota of the model group dropped by this many points since `baseline_weekly`.
    pub budget_pct: f64,
    pub baseline_weekly: Option<u32>,
    pub poll: Duration,
    /// How long agy gets to wind down after session/cancel before it is killed.
    pub grace: Duration,
    pub cancel_flag: PathBuf,
    /// Cancel after this many rejected tool calls (0 = never).
    pub max_rejects: u64,
    /// Snapshots of the checkout (a tree id after every command agy ran).
    pub snap: Option<Snap>,
    /// After a stop by timeout / token cap / budget: one last short turn so agy can write its report (zero = none).
    pub wrapup: Duration,
    /// When a rejected tool call ended the turn, send agy back to continue this many times (zero = never).
    pub max_continues: u32,
    /// Directories (the checkout and the run's scratch /tmp) whose total growth is capped, and the cap in MB (0 = none).
    pub disk_dirs: Vec<PathBuf>,
    pub max_disk_mb: u64,
}

/// One command agy ran: the exit code it reported and the checkout tree right after it.
#[derive(Debug, Clone)]
pub struct CmdRec {
    pub cmd: String,
    pub exit: Option<i64>,
    pub tree: Option<String>,
    pub at: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub elapsed: f64,
    pub context: u64,
    pub tool_calls: u64,
    pub allowed: u64,
    pub rejected: u64,
    pub session_id: Option<String>,
    /// Commands agy has finished, the last one with its exit code and the last line of its output.
    pub commands: u64,
    pub last_command: String,
    pub last_exit: Option<i64>,
    pub last_out: String,
    /// Weekly quota points spent since the run started, as of the latest poll.
    pub weekly_spent: Option<i64>,
}

/// A tool call the permission rules refused (kept for commands.log: a refusal is part of the story of the run).
#[derive(Debug, Clone)]
pub struct Rejection {
    pub what: String,
    pub reason: String,
    pub at: f64,
}

#[derive(Debug, Clone, Default)]
pub struct JobOutcome {
    pub session_id: Option<String>,
    pub stop_reason: String,
    pub cancel_reason: Option<String>,
    pub error: Option<String>,
    pub tokens_total: u64,
    pub context_max: u64,
    pub tool_calls: u64,
    pub allowed: u64,
    pub rejected: u64,
    pub reply: String,
    pub seconds: f64,
    pub commands: Vec<CmdRec>,
    pub rejections: Vec<Rejection>,
    /// Which limit stopped the run, with the numbers (None when nothing stopped it).
    pub cause: Option<Value>,
    /// agy got a last short turn to write its report after the stop.
    pub wrapped_up: bool,
    /// How many times agy was sent back to continue after a rejected tool call ended its turn.
    pub continues: u32,
}

enum Stop {
    Died(String),
    Aborted,
}

struct Runner<'a> {
    spec: &'a JobSpec,
    agy: AcpProc,
    policy: Policy,
    log: File,
    t0: Instant,
    session: Option<String>,
    replaying: bool,
    seen_calls: Vec<String>,
    p: Progress,
    reply: String,
    cancel_reason: Option<String>,
    cancel_sent: Option<Instant>,
    poll_rx: Option<Receiver<u32>>,
    poll_stop: Arc<AtomicBool>,
    /// Quota readings in a row that were at or past the budget.
    over_reads: u32,
    weekly_now: Option<u32>,
    last_progress: Instant,
    exec_cmds: HashMap<String, String>,
    done_cmds: HashSet<String>,
    commands: Vec<CmdRec>,
    rejections: Vec<Rejection>,
    cause: Option<Value>,
    wrapup_deadline: Option<Instant>,
    /// The last permission decision of the current turn was a rejection (what, why): the turn probably ended because of it.
    last_reject: Option<(String, String)>,
    wrapped_up: bool,
    continues: u32,
    disk_base: u64,
    disk_checked: Instant,
}

const REPLY_CAP: usize = 2_000_000;
/// The weekly quota is read as a whole-number percentage of the whole account, so the budget only stops a run after this many readings in a row at or past it.
const BUDGET_CONFIRMATIONS: u32 = 2;

impl<'a> Runner<'a> {
    fn log(&mut self, v: Value) {
        let v = v.with("t", (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0);
        let _ = writeln!(self.log, "{}", v.to_json());
    }

    fn request_cancel(&mut self, reason: &str) {
        if self.cancel_reason.is_some() {
            return;
        }
        self.cause = Some(self.describe_cause(reason));
        self.cancel_reason = Some(reason.to_string());
        self.cancel_sent = Some(Instant::now());
        let sid = self.session.clone().unwrap_or_default();
        let _ = self.agy.notify("session/cancel", Value::obj().with("sessionId", sid));
        self.log(Value::obj().with("cancel", reason));
    }

    /// Which limit was hit, in numbers a person (or the calling model) can act on.
    fn describe_cause(&self, reason: &str) -> Value {
        let elapsed = self.t0.elapsed().as_secs_f64().round() as i64;
        let c = Value::obj().with("reason", reason);
        match reason {
            "timeout" => {
                let lim = self.spec.timeout.as_secs() as i64;
                c.with("limit", "timeout_s").with("limit_value", lim).with("observed", elapsed).with("text", format!("wall time: the run had worked {} s, past timeout_s={} s", elapsed, lim))
            }
            "over_tokens" => {
                let lim = self.spec.max_tokens as i64;
                let obs = self.p.context as i64;
                c.with("limit", "max_tokens").with("limit_value", lim).with("observed", obs).with(
                    "text",
                    format!("context: agy's context reached {} tokens, past max_tokens={} (a follow-up starts with the whole earlier conversation in its context)", obs, lim),
                )
            }
            "over_budget" => {
                let lim = self.spec.budget_pct;
                let base = self.spec.baseline_weekly.map(|b| b as i64);
                let now = self.weekly_now.map(|w| w as i64);
                let dropped = match (base, now) {
                    (Some(b), Some(n)) => b - n,
                    _ => 0,
                };
                c.with("limit", "budget_pct").with("limit_value", lim).with("observed", dropped).with("weekly_at_start", base).with("weekly_now", now).with("run_context_tokens", self.p.context as i64).with(
                    "text",
                    format!(
                        "budget: the weekly quota of {} fell from {}% to {}% left ({} points) since the run started, reaching this run's budget of {:.0} points, and two readings in a row agreed. The account is not out of quota; the drop is measured on the whole account, so other agy use at the same time counts too (this run's own context is only {}k tokens: when that is small, most of the drop is probably not this run's)",
                        quota::group_for_model(&self.spec.model),
                        base.map(|b| b.to_string()).unwrap_or_else(|| "?".into()),
                        now.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                        dropped,
                        lim,
                        self.p.context / 1000
                    ),
                )
            }
            "over_disk" => {
                let lim = self.spec.max_disk_mb as i64;
                let grown = (disk_total(self.spec).saturating_sub(self.disk_base) / (1024 * 1024)) as i64;
                c.with("limit", "max_disk_mb").with("limit_value", lim).with("observed", grown).with("text", format!("disk: the checkout and its scratch /tmp grew by {} MB, past max_disk_mb={} MB", grown, lim))
            }
            "too_many_rejections" => c.with("limit", "max_rejects").with("limit_value", self.spec.max_rejects as i64).with("observed", self.p.rejected as i64).with(
                "text",
                format!("rejections: {} tool calls were refused by the permission rules (max_rejects={})", self.p.rejected, self.spec.max_rejects),
            ),
            _ => c.with("limit", "cancel").with("text", "cancelled by the user"),
        }
    }

    fn tick(&mut self, on_progress: &mut dyn FnMut(&Progress)) -> Result<(), Stop> {
        self.p.elapsed = self.t0.elapsed().as_secs_f64();
        if let Some(rx) = &self.poll_rx {
            while let Ok(w) = rx.try_recv() {
                self.weekly_now = Some(w);
                // the quota is an integer percentage of a whole account, so one reading is noisy: count readings in a row
                match self.spec.baseline_weekly {
                    Some(base) if self.spec.budget_pct > 0.0 && (base as f64 - w as f64) >= self.spec.budget_pct => self.over_reads += 1,
                    _ => self.over_reads = 0,
                }
            }
        }
        if let (Some(base), Some(now)) = (self.spec.baseline_weekly, self.weekly_now) {
            self.p.weekly_spent = Some(base as i64 - now as i64);
        }
        if let Some(deadline) = self.wrapup_deadline {
            // the last short turn: stop it when its time is up or the human cancels
            if self.cancel_sent.is_none() && (Instant::now() > deadline || self.spec.cancel_flag.exists()) {
                self.cancel_sent = Some(Instant::now());
                let sid = self.session.clone().unwrap_or_default();
                let _ = self.agy.notify("session/cancel", Value::obj().with("sessionId", sid));
                self.log(Value::obj().with("wrapup", "time is up"));
            }
        }
        if self.cancel_reason.is_none() && self.spec.max_disk_mb > 0 && self.disk_checked.elapsed() > Duration::from_secs(3) {
            self.disk_checked = Instant::now();
            if disk_total(self.spec).saturating_sub(self.disk_base) > self.spec.max_disk_mb * 1024 * 1024 {
                self.request_cancel("over_disk");
            }
        }
        if self.cancel_reason.is_none() {
            if self.spec.cancel_flag.exists() {
                self.request_cancel("cancelled");
            } else if self.t0.elapsed() > self.spec.timeout {
                self.request_cancel("timeout");
            } else if self.spec.max_tokens > 0 && self.p.context > self.spec.max_tokens {
                self.request_cancel("over_tokens");
            } else if self.over_reads >= BUDGET_CONFIRMATIONS {
                self.request_cancel("over_budget");
            }
        }
        if let Some(sent) = self.cancel_sent {
            if sent.elapsed() > self.spec.grace {
                return Err(Stop::Aborted);
            }
        }
        if self.last_progress.elapsed() > Duration::from_secs(3) {
            self.last_progress = Instant::now();
            on_progress(&self.p);
        }
        Ok(())
    }

    /// Wait for the response to request `want`, serving agent requests and notifications meanwhile.
    fn wait(&mut self, want: i64, on_progress: &mut dyn FnMut(&Progress)) -> Result<Value, Stop> {
        loop {
            self.tick(on_progress)?;
            match self.agy.recv(Duration::from_millis(200)) {
                Recv::Timeout => continue,
                Recv::Eof => return Err(Stop::Died("agy exited unexpectedly".into())),
                Recv::Msg(m) => {
                    let is_response = m.get("method").is_none() && m.get("id").and_then(|v| v.as_i64()) == Some(want);
                    if is_response {
                        return Ok(m);
                    }
                    self.handle(m);
                }
            }
        }
    }

    fn handle(&mut self, m: Value) {
        let method = m.str_of("method").unwrap_or("").to_string();
        let id = m.get("id").cloned();
        match (method.as_str(), id) {
            ("session/request_permission", Some(id)) => self.handle_permission(&m, id),
            (_, Some(id)) if !method.is_empty() => {
                // Unknown agent-to-client request: answer with an empty result like the tested driver did.
                let _ = self.agy.respond(id, Value::obj());
            }
            ("session/update", None) => self.handle_update(&m),
            _ => {}
        }
    }

    fn handle_permission(&mut self, m: &Value, id: Value) {
        let empty = Value::obj();
        let params = m.get("params").unwrap_or(&empty);
        let tool = params.get("toolCall").unwrap_or(&empty);
        let kind = tool.str_of("kind").unwrap_or("").to_string();
        let raw = tool.get("rawInput").cloned().unwrap_or_else(Value::obj);
        let d = perms::decide(&self.policy, &kind, &raw);
        let want = if d.allow { "allow_once" } else { "reject" };
        let opt = params
            .get("options")
            .and_then(|o| o.as_arr())
            .and_then(|opts| opts.iter().find(|o| o.str_of("kind").map(|k| k.starts_with(want)).unwrap_or(false)))
            .and_then(|o| o.str_of("optionId").map(|s| s.to_string()));
        let result = match opt {
            Some(oid) => Value::obj().with("outcome", Value::obj().with("outcome", "selected").with("optionId", oid)),
            None => Value::obj().with("outcome", Value::obj().with("outcome", "cancelled")),
        };
        let _ = self.agy.respond(id, result);
        if d.allow {
            self.p.allowed += 1;
            self.last_reject = None;
            if kind == "execute" {
                let cid = tool.str_of("toolCallId").unwrap_or("").to_string();
                let cmd = ["CommandLine", "commandLine", "command", "cmd"].iter().find_map(|k| raw.str_of(k)).unwrap_or("").to_string();
                if !cid.is_empty() {
                    self.exec_cmds.insert(cid, cmd);
                }
            }
        } else {
            self.p.rejected += 1;
            let cmd = ["CommandLine", "commandLine", "command", "cmd"].iter().find_map(|k| raw.str_of(k)).map(|c| c.to_string());
            let what = match cmd {
                Some(c) if kind == "execute" => format!("run: {}", util::truncate_chars(&c.replace('\n', "\\n"), 500)),
                _ => format!("{}: {}", kind, util::truncate_chars(&raw.to_json(), 300)),
            };
            if self.rejections.len() < 200 {
                self.rejections.push(Rejection { what: what.clone(), reason: d.reason.clone(), at: (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0 });
            }
            self.last_reject = Some((what, d.reason.clone()));
        }
        let shown = util::truncate_chars(&raw.to_json(), 600);
        self.log(Value::obj().with("decision", if d.allow { "allow" } else { "reject" }).with("why", d.reason).with("kind", kind).with("input", shown));
        if !d.allow && self.spec.max_rejects > 0 && self.p.rejected >= self.spec.max_rejects {
            self.request_cancel("too_many_rejections");
        }
    }

    /// A command agy was allowed to run has finished: note its exit code and snapshot the checkout.
    fn record_command(&mut self, u: &Value) {
        let cid = u.str_of("toolCallId").unwrap_or("").to_string();
        if self.done_cmds.contains(&cid) {
            return;
        }
        let Some(cmd) = self.exec_cmds.get(&cid).cloned() else { return };
        self.done_cmds.insert(cid);
        let exit = u.path(&["rawOutput", "exit_code"]).and_then(|v| v.as_i64()).or_else(|| {
            let out = u.path(&["rawOutput", "output"]).and_then(|v| v.as_str())?;
            let rest = out.split("exited with code ").nth(1)?;
            rest.split(|c: char| !(c.is_ascii_digit() || c == '-')).next()?.parse().ok()
        });
        let tree = self.spec.snap.as_ref().and_then(|s| s.tree().ok());
        self.p.commands += 1;
        self.p.last_command = util::truncate_chars(&cmd.replace('\n', " "), 160);
        self.p.last_exit = exit;
        self.p.last_out = u
            .path(&["rawOutput", "output"])
            .and_then(|v| v.as_str())
            .and_then(|o| o.lines().rev().map(|l| l.trim()).find(|l| !l.is_empty()))
            .map(|l| util::truncate_chars(l, 160))
            .unwrap_or_default();
        if self.commands.len() < 500 {
            self.commands.push(CmdRec { cmd: util::truncate_chars(&cmd, 2000), exit, tree, at: (self.t0.elapsed().as_secs_f64() * 10.0).round() / 10.0 });
        }
    }

    fn handle_update(&mut self, m: &Value) {
        if self.replaying {
            return;
        }
        let Some(u) = m.path(&["params", "update"]) else { return };
        match u.str_of("sessionUpdate").unwrap_or("") {
            k @ ("tool_call" | "tool_call_update") => {
                let cid = u.str_of("toolCallId").unwrap_or("").to_string();
                let status = u.str_of("status").unwrap_or("").to_string();
                let key = format!("{}/{}", cid, status);
                if !self.seen_calls.contains(&key) {
                    self.seen_calls.push(key);
                    if k == "tool_call" {
                        self.p.tool_calls += 1;
                    }
                    if k == "tool_call_update" && matches!(status.as_str(), "completed" | "failed") {
                        self.record_command(u);
                    }
                    let title = util::truncate_chars(u.str_of("title").unwrap_or(""), 160);
                    self.log(Value::obj().with("tool", u.str_of("kind").unwrap_or("")).with("status", status).with("title", title));
                }
            }
            "usage_update" => {
                let used = u.i64_of("used").unwrap_or(0).max(0) as u64;
                self.p.context = self.p.context.max(used);
                self.log(Value::obj().with("used", used));
            }
            "agent_message_chunk" => {
                if let Some(t) = u.path(&["content", "text"]).and_then(|t| t.as_str()) {
                    if self.reply.len() < REPLY_CAP {
                        self.reply.push_str(t);
                    }
                }
            }
            _ => {}
        }
    }

    fn start_poller(&mut self) {
        if self.spec.baseline_weekly.is_none() || self.spec.poll.is_zero() || self.spec.budget_pct <= 0.0 {
            return;
        }
        let (tx, rx) = channel();
        self.poll_rx = Some(rx);
        let stop = self.poll_stop.clone();
        let bin = self.spec.agy_bin.clone();
        let group = quota::group_for_model(&self.spec.model).to_string();
        let poll = self.spec.poll;
        thread::spawn(move || {
            let mut waited = Duration::ZERO;
            while !stop.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
                waited += Duration::from_millis(100);
                if waited < poll {
                    continue;
                }
                waited = Duration::ZERO;
                if let Ok(u) = quota::read_usage(&bin) {
                    if let Some(w) = u.group(&group).and_then(|g| g.weekly) {
                        let _ = tx.send(w);
                    }
                }
            }
        });
    }
}

/// Bytes in the directories whose growth is capped.
fn disk_total(spec: &JobSpec) -> u64 {
    spec.disk_dirs.iter().map(|d| crate::export::dir_size(d)).sum()
}

fn err_str(v: &Value) -> String {
    v.get("error").map(|e| e.to_json()).unwrap_or_else(|| "unknown error".into())
}

pub fn run_job(spec: &JobSpec, on_progress: &mut dyn FnMut(&Progress)) -> JobOutcome {
    let t0 = Instant::now();
    let mut out = JobOutcome::default();
    let finish = |mut o: JobOutcome| {
        o.seconds = t0.elapsed().as_secs_f64();
        o
    };
    let log = match OpenOptions::new().create(true).append(true).open(&spec.log_path) {
        Ok(f) => f,
        Err(e) => {
            out.error = Some(format!("cannot open log: {}", e));
            return finish(out);
        }
    };
    let agy = match AcpProc::spawn(&spec.agy_bin, &spec.agy_args, &spec.worktree, &spec.stderr_path) {
        Ok(a) => a,
        Err(e) => {
            out.error = Some(e);
            return finish(out);
        }
    };
    let mut r = Runner {
        spec,
        agy,
        policy: Policy::new(&spec.worktree, &spec.out_rel),
        log,
        t0,
        session: spec.load_session.clone(),
        replaying: false,
        seen_calls: Vec::new(),
        p: Progress::default(),
        reply: String::new(),
        cancel_reason: None,
        cancel_sent: None,
        poll_rx: None,
        poll_stop: Arc::new(AtomicBool::new(false)),
        over_reads: 0,
        weekly_now: None,
        last_progress: Instant::now(),
        exec_cmds: HashMap::new(),
        done_cmds: HashSet::new(),
        commands: Vec::new(),
        rejections: Vec::new(),
        cause: None,
        wrapup_deadline: None,
        last_reject: None,
        wrapped_up: false,
        continues: 0,
        disk_base: if spec.max_disk_mb > 0 { disk_total(spec) } else { 0 },
        disk_checked: Instant::now(),
    };
    r.start_poller();
    let res = drive(&mut r, on_progress);
    r.poll_stop.store(true, Ordering::Relaxed);
    r.agy.close();
    out.session_id = r.session.clone();
    out.cancel_reason = r.cancel_reason.clone();
    out.context_max = r.p.context;
    out.tool_calls = r.p.tool_calls;
    out.allowed = r.p.allowed;
    out.rejected = r.p.rejected;
    out.reply = std::mem::take(&mut r.reply);
    out.commands = std::mem::take(&mut r.commands);
    out.rejections = std::mem::take(&mut r.rejections);
    out.cause = r.cause.take();
    out.wrapped_up = r.wrapped_up;
    out.continues = r.continues;
    match res {
        Ok((stop, total)) => {
            out.stop_reason = stop;
            out.tokens_total = total;
        }
        Err(Stop::Aborted) => out.stop_reason = "aborted".into(),
        Err(Stop::Died(e)) => {
            out.stop_reason = "died".into();
            if r.cancel_reason.is_none() {
                out.error = Some(e);
            }
        }
    }
    finish(out)
}

fn drive(r: &mut Runner, on_progress: &mut dyn FnMut(&Progress)) -> Result<(String, u64), Stop> {
    let to_stop = |e: String| Stop::Died(e);
    let id = r.agy.request("initialize", Value::obj().with("protocolVersion", 1i64).with("clientCapabilities", Value::obj())).map_err(to_stop)?;
    let m = r.wait(id, on_progress)?;
    if m.get("error").is_some() {
        return Err(Stop::Died(format!("initialize failed: {}", err_str(&m))));
    }
    let cwd = r.spec.worktree.to_string_lossy().into_owned();
    if let Some(sid) = r.spec.load_session.clone() {
        r.replaying = true;
        let params = Value::obj().with("sessionId", sid.as_str()).with("cwd", cwd.as_str()).with("mcpServers", Vec::<Value>::new());
        let id = r.agy.request("session/load", params).map_err(to_stop)?;
        let m = r.wait(id, on_progress)?;
        r.replaying = false;
        if m.get("error").is_some() {
            return Err(Stop::Died(format!("session/load failed: {}", err_str(&m))));
        }
        r.session = Some(sid);
    } else {
        let params = Value::obj().with("cwd", cwd.as_str()).with("mcpServers", Vec::<Value>::new());
        let id = r.agy.request("session/new", params).map_err(to_stop)?;
        let m = r.wait(id, on_progress)?;
        let sid = m.path(&["result", "sessionId"]).and_then(|s| s.as_str()).map(|s| s.to_string());
        match sid {
            Some(s) => r.session = Some(s),
            None => return Err(Stop::Died(format!("session/new failed: {}", err_str(&m)))),
        }
    }
    r.p.session_id = r.session.clone();
    let sid = r.session.clone().unwrap_or_default();
    // A model that cannot be set must fail the run, never silently fall back to the default model.
    let id = r.agy.request("session/set_model", Value::obj().with("sessionId", sid.as_str()).with("modelId", r.spec.model.as_str())).map_err(to_stop)?;
    let m = r.wait(id, on_progress)?;
    r.log(Value::obj().with("set_model", r.spec.model.as_str()).with("ok", m.get("error").is_none()));
    if m.get("error").is_some() {
        return Err(Stop::Died(format!("set_model {} failed: {}", r.spec.model, err_str(&m))));
    }
    let mut text = r.spec.prompt.clone();
    let mut total = 0u64;
    let mut stop;
    loop {
        r.last_reject = None;
        let (s, t) = prompt_once(r, &sid, &text, on_progress)?;
        stop = s;
        total += t;
        // A refused tool call ends agy's turn, but not the task: tell agy what was refused and let it carry on.
        let again = r.cancel_reason.is_none() && stop == "end_turn" && r.continues < r.spec.max_continues;
        match (again, r.last_reject.clone()) {
            (true, Some((what, why))) => {
                r.continues += 1;
                r.log(Value::obj().with("continue", r.continues as i64).with("after", util::truncate_chars(&what, 300)));
                text = continue_prompt(&what, &why);
            }
            _ => break,
        }
    }
    // Stopped by a limit: give agy one short last turn to write what it did (best effort, never fails the run).
    let limit_stop = matches!(r.cancel_reason.as_deref(), Some("timeout" | "over_tokens" | "over_budget" | "over_disk"));
    if limit_stop && !r.spec.wrapup.is_zero() && !r.spec.cancel_flag.exists() {
        let cause = r.cause.as_ref().and_then(|c| c.str_of("text")).unwrap_or("a limit was reached").to_string();
        r.cancel_sent = None;
        r.wrapup_deadline = Some(Instant::now() + r.spec.wrapup);
        r.wrapped_up = true;
        r.log(Value::obj().with("wrapup", "start"));
        let wtext = wrapup_prompt(&r.spec.out_rel, &cause);
        if let Ok((_, t)) = prompt_once(r, &sid, &wtext, on_progress) {
            total += t;
        }
        r.log(Value::obj().with("wrapup", "end"));
    }
    r.log(Value::obj().with("stop", stop.as_str()).with("total_tokens", total));
    Ok((stop, total))
}

fn prompt_once(r: &mut Runner, sid: &str, text: &str, on_progress: &mut dyn FnMut(&Progress)) -> Result<(String, u64), Stop> {
    let content = Value::Arr(vec![Value::obj().with("type", "text").with("text", text)]);
    let id = r.agy.request("session/prompt", Value::obj().with("sessionId", sid).with("prompt", content)).map_err(Stop::Died)?;
    let m = r.wait(id, on_progress)?;
    if m.get("error").is_some() {
        return Err(Stop::Died(format!("prompt failed: {}", err_str(&m))));
    }
    let stop = m.path(&["result", "stopReason"]).and_then(|s| s.as_str()).unwrap_or("unknown").to_string();
    let total = m.path(&["result", "usage", "totalTokens"]).and_then(|t| t.as_i64()).unwrap_or(0).max(0) as u64;
    Ok((stop, total))
}

fn continue_prompt(what: &str, why: &str) -> String {
    format!(
        "The host refused your last tool call, so it was NOT run: {}\nReason: {}\n\
         This is not the end of the task. Choose another way that follows the hard rules (to change code, edit the file; never delete, move or rename; stay inside the current directory; no absolute paths) and carry on from where you were. Do not repeat the refused call. When you are finished, write the report.\n",
        what, why
    )
}

fn wrapup_prompt(out_rel: &str, cause: &str) -> String {
    format!(
        "The host stopped this run: {}.\n\
         Do not start new work and do not run long commands. Leave the checkout exactly as it is now (everything you changed is kept and collected as a patch). \
         In the next minute or two, write your report to `{}`: what you did, what works, what is unfinished or unverified, the last results you saw (scores, test output), and what you would do next. Keep it short.\n",
        cause, out_rel
    )
}

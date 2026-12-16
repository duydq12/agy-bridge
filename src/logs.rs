//! Viewing the logs of a run: agy's own log (`agy.log`, from `agy acp --log-file`), our event log
//! (`log.ndjson`), agy's stderr and the worker's log. Filters noise and severity, and can redact for a model.

use crate::json::Value;
use crate::scan;
use crate::store::Store;
use crate::util;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Agy,
    Events,
    Stderr,
    Worker,
}

impl Source {
    pub fn parse(s: &str) -> Result<Source, String> {
        match s {
            "agy" => Ok(Source::Agy),
            "events" => Ok(Source::Events),
            "stderr" => Ok(Source::Stderr),
            "worker" => Ok(Source::Worker),
            other => Err(format!("unknown log source {:?} (agy, events, stderr, worker)", other)),
        }
    }
    pub fn file(self) -> &'static str {
        match self {
            Source::Agy => "agy.log",
            Source::Events => "log.ndjson",
            Source::Stderr => "agy.stderr",
            Source::Worker => "worker.log",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Source::Agy => "agy",
            Source::Events => "events",
            Source::Stderr => "stderr",
            Source::Worker => "worker",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn parse(s: &str) -> Result<Level, String> {
        match s {
            "info" | "all" => Ok(Level::Info),
            "warn" | "warning" => Ok(Level::Warn),
            "error" => Ok(Level::Error),
            other => Err(format!("unknown level {:?} (info, warn, error)", other)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub tail: usize,
    pub min_level: Level,
    /// Show the known noise too (agy's file watcher logs one error per temp file).
    pub all: bool,
    pub redact: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { tail: 100, min_level: Level::Info, all: false, redact: false }
    }
}

#[derive(Debug, Clone, Default)]
pub struct View {
    pub total_lines: usize,
    pub shown_lines: usize,
    pub noise_hidden: usize,
    pub redactions: usize,
    pub text: String,
}

const NOISE: [&str; 1] = ["file_watcher.go"];

/// glog-style line start: `I1216 17:10:28.489985 ...` (level letter followed by the month digits).
fn record_level(line: &str) -> Option<Level> {
    let mut it = line.chars();
    let c = it.next()?;
    if !it.next()?.is_ascii_digit() {
        return None;
    }
    match c {
        'I' => Some(Level::Info),
        'W' => Some(Level::Warn),
        'E' | 'F' => Some(Level::Error),
        _ => None,
    }
}

pub fn format_event(line: &str) -> String {
    let Ok(v) = Value::parse(line) else { return line.to_string() };
    let t = v.get("t").and_then(|t| t.as_f64()).unwrap_or(0.0);
    let s = |k: &str| v.str_of(k).unwrap_or("").to_string();
    if let Some(d) = v.str_of("decision") {
        return format!("{:>7.1}s {} {} [{}] {}", t, d.to_uppercase(), s("kind"), s("why"), util::truncate_chars(&s("input"), 160));
    }
    if v.get("tool").is_some() {
        return format!("{:>7.1}s tool {} {} {}", t, s("tool"), s("status"), s("title"));
    }
    if let Some(u) = v.i64_of("used") {
        return format!("{:>7.1}s context {} tokens", t, u);
    }
    if v.get("set_model").is_some() {
        return format!("{:>7.1}s set_model {} ok={}", t, s("set_model"), v.bool_of("ok").unwrap_or(false));
    }
    if let Some(c) = v.str_of("cancel") {
        return format!("{:>7.1}s CANCEL {}", t, c);
    }
    if let Some(st) = v.str_of("stop") {
        return format!("{:>7.1}s stop {} total_tokens={}", t, st, v.i64_of("total_tokens").unwrap_or(0));
    }
    line.to_string()
}

/// Apply source formatting, level and noise filters, tail and redaction to the raw text of a log.
pub fn render(raw: &str, src: Source, o: &Opts, home: &str) -> View {
    let mut v = View::default();
    let mut kept: Vec<String> = Vec::new();
    match src {
        Source::Events => {
            for l in raw.lines().filter(|l| !l.trim().is_empty()) {
                v.total_lines += 1;
                kept.push(format_event(l));
            }
        }
        _ => {
            // a record is a level-tagged line plus its continuation lines
            let mut keep_current = o.min_level == Level::Info; // untagged lines before the first record count as info
            for l in raw.lines() {
                v.total_lines += 1;
                if let Some(lv) = record_level(l) {
                    let noisy = !o.all && NOISE.iter().any(|n| l.contains(n));
                    keep_current = lv >= o.min_level && !noisy;
                    if noisy {
                        v.noise_hidden += 1;
                    }
                } else if src != Source::Agy {
                    keep_current = true;
                }
                if keep_current {
                    kept.push(l.to_string());
                }
            }
        }
    }
    let skip = kept.len().saturating_sub(o.tail);
    let shown = &kept[skip..];
    v.shown_lines = shown.len();
    let text = shown.join("\n");
    if o.redact {
        let (t, n) = scan::redact(&text, home);
        v.text = t;
        v.redactions = n;
    } else {
        v.text = text;
    }
    v
}

/// Read at most the last `max` bytes of a file, dropping a partial first line.
pub fn read_tail_bytes(path: &std::path::Path, max: u64) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        if let Some(i) = text.find('\n') {
            text = text[i + 1..].to_string();
        }
    }
    Ok(text)
}

pub fn path_for(store: &Store, id: &str, src: Source) -> Result<PathBuf, String> {
    Ok(store.run_dir(id)?.join(src.file()))
}

/// Load and render one log of one run.
pub fn for_run(store: &Store, id: &str, src: Source, o: &Opts) -> Result<(PathBuf, View), String> {
    store.read_meta(id)?; // not found / invalid id
    let path = path_for(store, id, src)?;
    if !path.exists() {
        let why = match src {
            Source::Agy => "it ran before --log-file was passed to agy, or agy never started",
            _ => "the run has not produced it",
        };
        return Err(format!("run {} has no {} ({})", id, src.file(), why));
    }
    let raw = read_tail_bytes(&path, 8 * 1024 * 1024)?;
    let home = std::env::var("HOME").unwrap_or_default();
    Ok((path, render(&raw, src, o, &home)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "I1216 17:10:28.1 1 serve.go:30] Starting ACP server\nW1216 17:10:28.2 5 cache.go:1] token refresh failed\n  continuation of warn\nE1216 17:10:28.3 5 file_watcher.go:9] skipping empty or temp file: \nE1216 17:10:28.4 5 file_watcher.go:9] skipping empty or temp file: \nE1216 17:10:28.5 6 errorreport.go:2] real error\n  at frame 1\nI1216 17:10:28.6 6 server.go:1] done";

    #[test]
    fn hides_noise_and_counts_it() {
        let v = render(LOG, Source::Agy, &Opts::default(), "");
        assert_eq!(v.noise_hidden, 2);
        assert!(!v.text.contains("file_watcher"));
        assert!(v.text.contains("real error") && v.text.contains("at frame 1") && v.text.contains("continuation of warn"));
        assert_eq!(v.total_lines, 8);
        let all = render(LOG, Source::Agy, &Opts { all: true, ..Default::default() }, "");
        assert_eq!(all.noise_hidden, 0);
        assert!(all.text.contains("file_watcher"));
    }

    #[test]
    fn level_filter_keeps_continuations_with_their_record() {
        let w = render(LOG, Source::Agy, &Opts { min_level: Level::Warn, ..Default::default() }, "");
        assert!(w.text.contains("token refresh failed") && w.text.contains("continuation of warn") && w.text.contains("real error"));
        assert!(!w.text.contains("Starting ACP") && !w.text.contains("done"));
        let e = render(LOG, Source::Agy, &Opts { min_level: Level::Error, ..Default::default() }, "");
        assert!(e.text.contains("real error") && e.text.contains("at frame 1") && !e.text.contains("token refresh"));
        assert!(!e.text.contains("continuation of warn"), "a continuation belongs to the record before it");
    }

    #[test]
    fn tail_counts_kept_lines() {
        let v = render(LOG, Source::Agy, &Opts { tail: 2, ..Default::default() }, "");
        assert_eq!(v.shown_lines, 2);
        assert!(v.text.contains("done") && v.text.contains("at frame 1") && !v.text.contains("Starting"));
    }

    #[test]
    fn events_are_formatted() {
        let raw = r#"{"decision":"allow","why":"read-only pipeline","kind":"execute","input":"{\"CommandLine\":\"ls\"}","t":7.1}
{"tool":"read","status":"pending","title":"read","t":0.5}
{"used":4321,"t":3.0}
{"set_model":"gemini-4-neon-low","ok":true,"t":0.2}
{"cancel":"timeout","t":60.0}
{"stop":"end_turn","total_tokens":99,"t":61.0}
not json"#;
        let v = render(raw, Source::Events, &Opts::default(), "");
        let lines: Vec<&str> = v.text.lines().collect();
        assert_eq!(lines.len(), 7);
        assert!(lines[0].contains("ALLOW execute [read-only pipeline]") && lines[0].contains("CommandLine"));
        assert!(lines[1].contains("tool read pending"));
        assert!(lines[2].contains("context 4321 tokens"));
        assert!(lines[3].contains("set_model gemini-4-neon-low ok=true"));
        assert!(lines[4].contains("CANCEL timeout") && lines[5].contains("total_tokens=99"));
        assert_eq!(lines[6], "not json");
    }

    #[test]
    fn redaction_is_applied_on_request_only() {
        let raw = "I1216 17:10:28.1 1 a.go:1] user jane.doe@corp.io home /home/alice/x\n";
        let plain = render(raw, Source::Agy, &Opts::default(), "/home/alice");
        assert!(plain.text.contains("jane.doe@corp.io") && plain.redactions == 0);
        let red = render(raw, Source::Agy, &Opts { redact: true, ..Default::default() }, "/home/alice");
        assert!(!red.text.contains("jane") && !red.text.contains("alice") && red.text.contains("[email]") && red.text.contains("~/x"));
        assert_eq!(red.redactions, 2);
    }

    #[test]
    fn stderr_and_worker_logs_are_shown_whole() {
        let v = render("plain line\nE not a record\nanother", Source::Stderr, &Opts::default(), "");
        assert_eq!(v.shown_lines, 3);
    }

    #[test]
    fn tail_bytes_drops_the_partial_line() {
        let p = std::env::temp_dir().join(format!("agy_logs_{}", util::random_hex(4)));
        fs::write(&p, "first line\nsecond line\nthird line\n").unwrap();
        assert_eq!(read_tail_bytes(&p, 1000).unwrap(), "first line\nsecond line\nthird line\n");
        assert_eq!(read_tail_bytes(&p, 15).unwrap(), "third line\n");
        let _ = fs::remove_file(&p);
    }
}

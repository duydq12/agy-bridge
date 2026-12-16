//! Small std-only helpers: time, randomness, atomic file writes, path resolution.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Days since epoch -> (year, month, day), proleptic Gregorian (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// ISO-8601 UTC timestamp for a unix time in seconds.
pub fn iso(ts: f64) -> String {
    let secs = ts.floor() as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, sod / 3600, (sod % 3600) / 60, sod % 60)
}

/// Compact UTC stamp for ids: YYYYMMDD-HHMMSS.
pub fn stamp(ts: f64) -> String {
    let s = iso(ts);
    format!("{}{}{}-{}{}{}", &s[0..4], &s[5..7], &s[8..10], &s[11..13], &s[14..16], &s[17..19])
}

/// n random bytes as hex, from the OS (falls back to time-based mixing if /dev/urandom is unreadable).
pub fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    let ok = fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_ok();
    if !ok {
        let mut x = (now_secs() * 1e6) as u64 ^ (std::process::id() as u64) << 32;
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xff) as u8;
        }
    }
    buf.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Write a file atomically (tmp + rename).
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", random_hex(3)));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
    }
    fs::rename(&tmp, path)
}

/// Lexically normalise a path ('.' and '..' removed) without touching the filesystem.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve symlinks of the longest existing ancestor and append the (lexically normalised) rest.
/// Works for paths that do not exist yet (for example the --out file).
pub fn resolve(p: &Path) -> PathBuf {
    let norm = normalize(p);
    let mut existing = norm.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = fs::canonicalize(&existing) {
            let mut out = real;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
        match (existing.file_name().map(|s| s.to_os_string()), existing.parent().map(|p| p.to_path_buf())) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return norm,
        }
    }
}

pub fn is_inside(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

pub fn read_to_string_lossy(path: &Path) -> String {
    fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let t: String = s.chars().take(max).collect();
        format!("{}…", t)
    }
}

/// Process state letter from /proc/<pid>/stat (R, S, D, T, Z, X ...), or None when the process does not exist.
pub fn pid_state(pid: i64) -> Option<char> {
    if pid <= 0 {
        return None;
    }
    let stat = fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    // "pid (comm) S ...": comm may contain spaces and parentheses, so look after the LAST ')'.
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

/// Alive = exists and is not a zombie / dead process.
pub fn pid_alive(pid: i64) -> bool {
    matches!(pid_state(pid), Some(c) if c != 'Z' && c != 'X')
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Cmdline {
    /// /proc/<pid>/cmdline is unreadable (the process is gone).
    Gone,
    /// Empty: a process inside execve, a zombie or a kernel thread.
    Empty,
    Match,
    Mismatch,
}

pub fn cmdline_of(pid: i64, needle: &str) -> Cmdline {
    match fs::read(format!("/proc/{}/cmdline", pid)) {
        Err(_) => Cmdline::Gone,
        Ok(b) if b.is_empty() => Cmdline::Empty,
        Ok(b) => {
            if String::from_utf8_lossy(&b).contains(needle) {
                Cmdline::Match
            } else {
                Cmdline::Mismatch
            }
        }
    }
}

/// Is the worker `pid` of run `id` (started `age` seconds ago) gone? Fails towards "dead" except during the
/// first seconds of a process, when /proc/<pid>/cmdline can still be empty inside execve.
pub fn worker_is_dead(pid: i64, id: &str, age: f64) -> bool {
    if !pid_alive(pid) {
        return true;
    }
    match cmdline_of(pid, id) {
        Cmdline::Gone | Cmdline::Mismatch => true,
        Cmdline::Match => false,
        Cmdline::Empty => age > 10.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_known_values() {
        assert_eq!(iso(0.0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_766_000_000.0), "2025-12-17T19:33:20Z");
        assert_eq!(iso(951_782_400.0), "2000-02-29T00:00:00Z");
        assert_eq!(stamp(0.0), "19700101-000000");
    }

    #[test]
    fn normalize_dotdot() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
    }

    #[test]
    fn resolve_nonexistent_tail() {
        let r = resolve(Path::new("/tmp/definitely_not_here_xyz/a/b"));
        assert!(r.ends_with("definitely_not_here_xyz/a/b"));
    }

    #[test]
    fn pid_state_and_liveness() {
        let me = std::process::id() as i64;
        assert!(matches!(pid_state(me), Some('R') | Some('S')));
        assert!(pid_alive(me));
        assert_eq!(pid_state(999_999_999), None);
        assert!(!pid_alive(999_999_999) && !pid_alive(0) && !pid_alive(-1));
    }

    #[test]
    fn zombie_is_not_alive() {
        // a child that exited but was not waited for stays a zombie: /proc/<pid> exists, cmdline is empty
        let child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id() as i64;
        let t0 = std::time::Instant::now();
        while pid_state(pid) != Some('Z') && t0.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(pid_state(pid), Some('Z'));
        assert!(!pid_alive(pid));
        assert!(worker_is_dead(pid, "whatever", 0.0), "a zombie is dead even in the first seconds");
        let mut child = child;
        child.wait().unwrap();
        assert_eq!(pid_state(pid), None);
        assert_eq!(cmdline_of(pid, "x"), Cmdline::Gone);
    }

    #[test]
    fn worker_liveness_decisions() {
        let me = std::process::id() as i64;
        let exe = std::env::args().next().unwrap();
        let name = exe.rsplit('/').next().unwrap().to_string();
        assert_eq!(cmdline_of(me, &name), Cmdline::Match);
        assert!(!worker_is_dead(me, &name, 1000.0));
        // the pid now belongs to another program
        assert_eq!(cmdline_of(me, "definitely-not-in-my-cmdline-zz9"), Cmdline::Mismatch);
        assert!(worker_is_dead(me, "definitely-not-in-my-cmdline-zz9", 0.0));
        assert!(worker_is_dead(999_999_999, "x", 0.0));
        // pid 2 (kthreadd) is a live kernel thread with an empty cmdline: tolerated only while the run is fresh
        if pid_alive(2) && cmdline_of(2, "x") == Cmdline::Empty {
            assert!(!worker_is_dead(2, "x", 1.0));
            assert!(worker_is_dead(2, "x", 60.0), "a reused pid with an empty cmdline must not keep a run alive");
        }
    }

    #[test]
    fn random_hex_len() {
        assert_eq!(random_hex(8).len(), 16);
        assert_ne!(random_hex(8), random_hex(8));
    }
}

/// `Command::output`, retried when the kernel answers ETXTBSY ("text file busy"): a script that was written a moment ago
/// can still be open for writing in a forked child of another thread, and executing it fails until that child execs.
pub fn output_retry(cmd: &mut std::process::Command) -> std::io::Result<std::process::Output> {
    for i in 0..10u64 {
        match cmd.output() {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(20 * (i + 1))),
            r => return r,
        }
    }
    cmd.output()
}

/// `Command::spawn` with the same retry.
pub fn spawn_retry(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    for i in 0..10u64 {
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(20 * (i + 1))),
            r => return r,
        }
    }
    cmd.spawn()
}

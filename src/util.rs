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

pub fn pid_alive(pid: i64) -> bool {
    pid > 0 && Path::new(&format!("/proc/{}", pid)).exists()
}

/// True when /proc/<pid>/cmdline is readable, non-empty and does NOT mention `needle`: the pid now belongs
/// to another program. An empty cmdline (a process still inside execve, or a zombie) proves nothing.
pub fn pid_cmdline_mismatch(pid: i64, needle: &str) -> bool {
    match fs::read(format!("/proc/{}/cmdline", pid)) {
        Ok(b) if !b.is_empty() => !String::from_utf8_lossy(&b).contains(needle),
        _ => false,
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
    fn cmdline_mismatch_semantics() {
        let me = std::process::id() as i64;
        assert!(pid_alive(me));
        assert!(pid_cmdline_mismatch(me, "definitely-not-in-my-cmdline-zz9"));
        let exe = std::env::args().next().unwrap();
        assert!(!pid_cmdline_mismatch(me, exe.rsplit('/').next().unwrap()));
        // a pid that does not exist proves nothing here (liveness is checked separately)
        assert!(!pid_cmdline_mismatch(999_999_999, "x"));
        assert!(!pid_alive(999_999_999));
    }

    #[test]
    fn random_hex_len() {
        assert_eq!(random_hex(8).len(), 16);
        assert_ne!(random_hex(8), random_hex(8));
    }
}

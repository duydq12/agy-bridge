//! Prompt scanner: refuse to send secrets, e-mail addresses, GPS coordinates or denylisted words to agy.
//! Hits are reported as (kind, line number) only; the matched text is never echoed.

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub kind: &'static str,
    pub line: usize,
    pub source: String,
}

const SAFE_EMAIL_DOMAINS: [&str; 5] = ["example.com", "example.org", "example.net", "localhost", "test"];

fn is_email_local(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}
fn is_domain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-')
}

fn has_email(line: &str) -> bool {
    let chars: Vec<char> = line.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c != '@' {
            continue;
        }
        let mut s = i;
        while s > 0 && is_email_local(chars[s - 1]) {
            s -= 1;
        }
        let mut e = i + 1;
        while e < chars.len() && is_domain(chars[e]) {
            e += 1;
        }
        let local: String = chars[s..i].iter().collect();
        let domain: String = chars[i + 1..e].iter().collect::<String>().trim_end_matches('.').to_lowercase();
        if local.is_empty() || !domain.contains('.') {
            continue;
        }
        let tld = domain.rsplit('.').next().unwrap_or("");
        if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        if SAFE_EMAIL_DOMAINS.iter().any(|d| domain == *d || domain.ends_with(&format!(".{}", d))) {
            continue;
        }
        let l = local.to_lowercase();
        if (l == "git" && domain == "github.com") || (l == "noreply" && domain == "anthropic.com") {
            continue;
        }
        return true;
    }
    false
}

/// Find a token starting with `prefix` followed by at least `min` chars of `ok`.
fn has_prefixed(line: &str, prefix: &str, min: usize, ok: fn(char) -> bool) -> bool {
    let mut from = 0;
    while let Some(p) = line[from..].find(prefix) {
        let start = from + p + prefix.len();
        let n = line[start..].chars().take_while(|c| ok(*c)).count();
        if n >= min {
            return true;
        }
        from = start;
    }
    false
}

fn alnum_dash(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn has_secret_assignment(line: &str) -> bool {
    let low = line.to_lowercase();
    for kw in ["api_key", "apikey", "api-key", "secret", "password", "passwd", "access_token", "auth_token", "token"] {
        let mut from = 0;
        while let Some(p) = low[from..].find(kw) {
            let after = &line[from + p + kw.len()..];
            from += p + kw.len();
            let rest = after.trim_start_matches(|c: char| c == '"' || c == '\'' || c == ' ' || c == '\t');
            if !(rest.starts_with(':') || rest.starts_with('=')) {
                continue;
            }
            let val = rest[1..].trim_start_matches(|c: char| c == ' ' || c == '\t' || c == '"' || c == '\'');
            let v: String = val.chars().take_while(|c| c.is_ascii_alphanumeric() || "/+_=.-".contains(*c)).collect();
            let lv = v.to_lowercase();
            let placeholder = ["xxx", "example", "your", "changeme", "placeholder", "redacted", "none", "null"].iter().any(|p| lv.contains(p));
            if v.len() >= 12 && !placeholder && v.chars().any(|c| c.is_ascii_digit()) && v.chars().any(|c| c.is_ascii_alphabetic()) {
                return true;
            }
        }
    }
    false
}

/// Decimal numbers with >= 4 fractional digits, as (value, end byte index).
fn decimals(line: &str) -> Vec<(f64, usize, usize)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let mut j = i;
        if b[j] == b'-' {
            j += 1;
        }
        let ds = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let int_digits = j - ds;
        if int_digits >= 1 && int_digits <= 3 && j < b.len() && b[j] == b'.' {
            let fs = j + 1;
            let mut k = fs;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            let prev_ok = start == 0 || !(b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'.');
            if k - fs >= 4 && prev_ok && !(k < b.len() && b[k] == b'.') {
                if let Ok(v) = line[start..k].parse::<f64>() {
                    out.push((v, start, k));
                }
                i = k;
                continue;
            }
            i = k.max(i + 1);
            continue;
        }
        i = if j > i { j } else { i + 1 };
    }
    out
}

fn has_gps(line: &str) -> bool {
    let low = line.to_lowercase();
    if ["gpslatitude", "gpslongitude", "gps_lat", "gps_lon", "exif.gps", "gpsinfo"].iter().any(|k| low.contains(k)) {
        return true;
    }
    let nums = decimals(line);
    for w in nums.windows(2) {
        let (lat, _, e1) = w[0];
        let (lon, s2, _) = w[1];
        let sep = &line[e1..s2];
        if sep.len() <= 4 && sep.chars().all(|c| matches!(c, ',' | ';' | ' ' | '\t' | '/')) && !sep.is_empty() && lat.abs() <= 90.0 && lon.abs() <= 180.0 {
            return true;
        }
    }
    false
}

/// Scan `text`. `denylist` entries are matched case-insensitively as substrings.
pub fn scan_text(text: &str, source: &str, denylist: &[String]) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut in_key_block = false;
    for (n, line) in text.lines().enumerate() {
        let ln = n + 1;
        let mut add = |kind: &'static str| hits.push(Hit { kind, line: ln, source: source.to_string() });
        if line.contains("-----BEGIN") && line.contains("PRIVATE KEY") {
            add("private-key");
            in_key_block = true;
            continue;
        }
        if in_key_block {
            if line.contains("-----END") {
                in_key_block = false;
            }
            continue;
        }
        if has_prefixed(line, "AKIA", 16, |c| c.is_ascii_uppercase() || c.is_ascii_digit())
            || has_prefixed(line, "AIza", 35, alnum_dash)
            || ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"].iter().any(|p| has_prefixed(line, p, 30, alnum_dash))
            || has_prefixed(line, "sk-", 20, alnum_dash)
            || has_prefixed(line, "xoxb-", 20, alnum_dash)
            || has_prefixed(line, "xoxp-", 20, alnum_dash)
            || (has_prefixed(line, "eyJ", 10, alnum_dash) && line.contains(".eyJ"))
        {
            add("api-token");
        } else if has_secret_assignment(line) {
            add("secret-assignment");
        }
        if has_email(line) {
            add("email");
        }
        if has_gps(line) {
            add("gps");
        }
        let low = line.to_lowercase();
        if denylist.iter().any(|d| !d.is_empty() && low.contains(&d.to_lowercase())) {
            add("denylist");
        }
    }
    hits
}

/// Parse a denylist file: one word or phrase per line, `#` starts a comment.
pub fn parse_denylist(text: &str) -> Vec<String> {
    text.lines().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.to_string()).collect()
}

pub fn describe(hits: &[Hit]) -> String {
    let mut parts: Vec<String> = hits.iter().take(12).map(|h| format!("{} at {}:{}", h.kind, h.source, h.line)).collect();
    if hits.len() > 12 {
        parts.push(format!("... and {} more", hits.len() - 12));
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(t: &str) -> Vec<&'static str> {
        scan_text(t, "p", &[]).into_iter().map(|h| h.kind).collect()
    }

    #[test]
    fn clean_text_passes() {
        assert!(kinds("fn main() {\n    let x = 3.14;\n    println!(\"hello\");\n}\n").is_empty());
        assert!(kinds("version 1.2.3 and ratio 0.5, 0.25").is_empty());
        assert!(kinds("git clone git@github.com:org/repo.git").is_empty());
        assert!(kinds("contact: dev@example.com, noreply@anthropic.com").is_empty());
        assert!(kinds("let token = next_token();").is_empty());
        assert!(kinds("password = \"changeme-please-1234\"").is_empty());
    }

    #[test]
    fn detects_email() {
        assert_eq!(kinds("write to jane.doe@corp.io please"), vec!["email"]);
    }

    #[test]
    fn detects_tokens() {
        assert_eq!(kinds("key AKIAABCDEFGHIJKLMNOP end"), vec!["api-token"]);
        assert_eq!(kinds("ghp_abcdefghijklmnopqrstuvwxyz0123456789"), vec!["api-token"]);
        assert_eq!(kinds("Authorization: sk-abcdefghijklmnopqrstuvwxyz"), vec!["api-token"]);
        assert_eq!(kinds("api_key = \"a1b2c3d4e5f6g7h8\""), vec!["secret-assignment"]);
    }

    #[test]
    fn detects_private_key_block_once() {
        let t = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234\n-----END RSA PRIVATE KEY-----\n";
        assert_eq!(kinds(t), vec!["private-key"]);
    }

    #[test]
    fn detects_gps() {
        assert_eq!(kinds("photo at 10.762622, 106.660172 taken"), vec!["gps"]);
        assert_eq!(kinds("lat=-33.8688;151.2093"), vec!["gps"]);
        assert_eq!(kinds("GPSLatitude: 10 deg"), vec!["gps"]);
        // out of range / not coordinates
        assert!(kinds("values 123.4567, 999.1234").is_empty());
        assert!(kinds("1.2.3.4567").is_empty());
    }

    #[test]
    fn denylist_matches_case_insensitive_and_reports_line() {
        let deny = parse_denylist("# names\nNguyen Van A\n\n");
        let h = scan_text("ok\nthe user nguyen van a here\n", "prompt", &deny);
        assert_eq!(h, vec![Hit { kind: "denylist", line: 2, source: "prompt".into() }]);
        assert!(!describe(&h).contains("nguyen"));
    }
}

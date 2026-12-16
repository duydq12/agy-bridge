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

/// Char-index spans (start, end) of e-mail addresses that are not on the safe list.
fn email_spans(line: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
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
        let raw_domain: String = chars[i + 1..e].iter().collect();
        let domain = raw_domain.trim_end_matches('.').to_lowercase();
        let e = e - (raw_domain.len() - raw_domain.trim_end_matches('.').len());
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
        out.push((s, e));
    }
    out
}

fn has_email(line: &str) -> bool {
    !email_spans(line).is_empty()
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

// ---------------------------------------------------------------------------------------------
// Redaction (for logs shown to a model): same detectors as the scanner, but replacing instead of refusing
// ---------------------------------------------------------------------------------------------

const TOKEN_PREFIXES: [(&str, usize); 11] = [
    ("AKIA", 16),
    ("AIza", 35),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghu_", 30),
    ("ghs_", 30),
    ("github_pat_", 30),
    ("sk-", 20),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("ya29.", 20),
];

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn looks_like_token(w: &str) -> bool {
    TOKEN_PREFIXES.iter().any(|(p, min)| w.starts_with(p) && w.len() >= p.len() + min) || (w.starts_with("eyJ") && w.len() > 20 && w.contains(".eyJ"))
}

/// Replace e-mail addresses, API tokens / JWTs / bearer values and the home directory. Returns the text and the number of replacements.
pub fn redact(text: &str, home: &str) -> (String, usize) {
    let mut n = 0usize;
    let mut out = String::with_capacity(text.len());
    let home = home.trim_end_matches('/');
    for (i, raw_line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut line = raw_line.to_string();
        if home.len() > 1 && line.contains(home) {
            n += line.matches(home).count();
            line = line.replace(home, "~");
        }
        // e-mail addresses: replace the spans found by the scanner's detector, right to left
        let mut spans = email_spans(&line);
        if !spans.is_empty() {
            let chars: Vec<char> = line.chars().collect();
            spans.sort();
            let mut res = String::new();
            let mut at = 0;
            for (s, e) in spans {
                if s < at {
                    continue;
                }
                res.extend(&chars[at..s]);
                res.push_str("[email]");
                n += 1;
                at = e;
            }
            res.extend(&chars[at..]);
            line = res;
        }
        // tokens, word by word
        let chars: Vec<char> = line.chars().collect();
        let mut res = String::new();
        let mut j = 0;
        let mut after_bearer = false;
        while j < chars.len() {
            if is_word_char(chars[j]) {
                let s = j;
                while j < chars.len() && is_word_char(chars[j]) {
                    j += 1;
                }
                let w: String = chars[s..j].iter().collect();
                if looks_like_token(&w) || (after_bearer && w.len() >= 16) {
                    res.push_str("[token]");
                    n += 1;
                } else {
                    res.push_str(&w);
                }
                after_bearer = w.eq_ignore_ascii_case("bearer");
            } else {
                res.push(chars[j]);
                if !chars[j].is_whitespace() {
                    after_bearer = false;
                }
                j += 1;
            }
        }
        out.push_str(&res);
    }
    (out, n)
}

#[cfg(test)]
mod redact_tests {
    use super::*;

    #[test]
    fn replaces_email_token_home_and_bearer() {
        let t = "user jane.doe@corp.io at /home/duydq/x with ghp_abcdefghijklmnopqrstuvwxyz0123456789 and Authorization: Bearer abcdefghijklmnop1234 and key AKIAABCDEFGHIJKLMNOP";
        let (r, n) = redact(t, "/home/duydq");
        assert_eq!(r, "user [email] at ~/x with [token] and Authorization: Bearer [token] and key [token]");
        assert_eq!(n, 5);
    }

    #[test]
    fn clean_text_is_unchanged() {
        let t = "I1216 17:10:28.489985 1 serve.go:30] Starting ACP server (pid 789018)\n    indented { \"a\": 1 }\n\n";
        assert_eq!(redact(t, "/home/duydq"), (t.to_string(), 0));
        // a short home like "/" must not mangle every slash
        assert_eq!(redact("a/b/c", "/").0, "a/b/c");
        assert_eq!(redact("noreply@anthropic.com", "").1, 0, "safe addresses are kept");
    }

    #[test]
    fn jwt_and_ya29() {
        let (r, n) = redact("t=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc and ya29.a0AfH6SMBxxxxxxxxxxxxxxxxxxxxxxxx", "");
        assert_eq!(r, "t=[token] and [token]");
        assert_eq!(n, 2);
    }
}

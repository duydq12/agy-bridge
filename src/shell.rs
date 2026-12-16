//! A tiny POSIX-like shell tokenizer, only precise enough to *reject* what we do not understand.
//!
//! It distinguishes unquoted operator tokens (`|`, `&&`, `;`, `>`, ...) from quoted words that merely
//! contain those characters, which the old shlex-based driver could not do.

#[derive(Debug, Clone, PartialEq)]
pub struct Tok {
    pub text: String,
    /// True for an unquoted run of shell operator characters.
    pub op: bool,
}

const OPCHARS: &str = ";()<>|&";

pub fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = s.chars().collect();
    let mut toks: Vec<Tok> = Vec::new();
    let mut cur = String::new();
    let mut have = false; // a word (possibly empty, e.g. '') is in progress
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            have = true;
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err("unterminated single quote".into()),
                    Some('\'') => break,
                    Some(ch) => cur.push(*ch),
                }
                i += 1;
            }
            i += 1;
        } else if c == '"' {
            have = true;
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err("unterminated double quote".into()),
                    Some('"') => break,
                    Some('\\') => {
                        match chars.get(i + 1) {
                            Some(n) if matches!(n, '"' | '\\' | '$' | '`') => {
                                cur.push(*n);
                                i += 1;
                            }
                            Some(_) => cur.push('\\'),
                            None => return Err("dangling backslash".into()),
                        }
                    }
                    Some(ch) => cur.push(*ch),
                }
                i += 1;
            }
            i += 1;
        } else if c == '\\' {
            have = true;
            match chars.get(i + 1) {
                Some(n) => cur.push(*n),
                None => return Err("dangling backslash".into()),
            }
            i += 2;
        } else if c.is_whitespace() {
            if have {
                toks.push(Tok { text: std::mem::take(&mut cur), op: false });
                have = false;
            }
            if c == '\n' {
                // an unquoted newline ends a command, exactly like `;`
                toks.push(Tok { text: ";".into(), op: true });
            }
            i += 1;
        } else if OPCHARS.contains(c) {
            if have {
                toks.push(Tok { text: std::mem::take(&mut cur), op: false });
                have = false;
            }
            let mut op = String::new();
            while i < chars.len() && OPCHARS.contains(chars[i]) {
                op.push(chars[i]);
                i += 1;
            }
            toks.push(Tok { text: op, op: true });
        } else {
            have = true;
            cur.push(c);
            i += 1;
        }
    }
    if have {
        toks.push(Tok { text: cur, op: false });
    }
    Ok(toks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Vec<(String, bool)> {
        tokenize(s).unwrap().into_iter().map(|t| (t.text, t.op)).collect()
    }

    #[test]
    fn splits_and_quotes() {
        assert_eq!(
            texts("grep -n 'a b' f | wc -l"),
            vec![("grep".into(), false), ("-n".into(), false), ("a b".into(), false), ("f".into(), false), ("|".into(), true), ("wc".into(), false), ("-l".into(), false)]
        );
    }

    #[test]
    fn quoted_operator_is_a_word() {
        assert_eq!(texts("grep \">\" f"), vec![("grep".into(), false), (">".into(), false), ("f".into(), false)]);
        assert_eq!(texts("echo a\\;b"), vec![("echo".into(), false), ("a;b".into(), false)]);
    }

    #[test]
    fn operator_runs() {
        assert_eq!(texts("a&&b;c"), vec![("a".into(), false), ("&&".into(), true), ("b".into(), false), (";".into(), true), ("c".into(), false)]);
        assert_eq!(texts("a 2>&1"), vec![("a".into(), false), ("2".into(), false), (">&".into(), true), ("1".into(), false)]);
    }

    #[test]
    fn newline_separates_commands_unless_quoted() {
        assert_eq!(texts("ls\nrm x"), vec![("ls".into(), false), (";".into(), true), ("rm".into(), false), ("x".into(), false)]);
        assert_eq!(texts("echo 'a\nb'"), vec![("echo".into(), false), ("a\nb".into(), false)]);
    }

    #[test]
    fn errors() {
        assert!(tokenize("echo 'x").is_err());
        assert!(tokenize("echo \"x").is_err());
        assert!(tokenize("echo x\\").is_err());
    }
}

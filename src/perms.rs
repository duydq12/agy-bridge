//! Permission rules: every tool call of agy arrives as `session/request_permission` and is answered here.
//!
//! * execute: only read-only pipelines of `wc ls cat head tail grep test diff sort uniq cut echo nl tr`,
//!   joined by `| && || ;`, no `$`/backtick, no redirects, no path outside the worktree, no `..`.
//! * edit: only the single output file.
//! * read/search: only inside the worktree.
//! * everything else: rejected.
//!
//! The rules fail closed: anything that cannot be understood is rejected.

use crate::json::Value;
use crate::shell::{self, Tok};
use crate::util;
use std::path::{Path, PathBuf};

pub const SAFE_COMMANDS: [&str; 14] =
    ["wc", "ls", "cat", "head", "tail", "grep", "test", "diff", "sort", "uniq", "cut", "echo", "nl", "tr"];

#[derive(Debug, Clone)]
pub struct Policy {
    /// Resolved (symlink-free) worktree root.
    pub root: PathBuf,
    /// Resolved path of the one writable file.
    pub out_abs: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub allow: bool,
    pub reason: String,
}

fn yes(r: &str) -> Decision {
    Decision { allow: true, reason: r.to_string() }
}
fn no(r: impl Into<String>) -> Decision {
    Decision { allow: false, reason: r.into() }
}

impl Policy {
    pub fn new(worktree: &Path, out_rel: &str) -> Policy {
        let root = util::resolve(worktree);
        let out_abs = util::resolve(&root.join(out_rel));
        Policy { root, out_abs }
    }
}

fn first_str<'a>(raw: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| raw.str_of(k)).filter(|s| !s.is_empty())
}

pub fn decide(policy: &Policy, kind: &str, raw: &Value) -> Decision {
    match kind {
        "execute" => decide_execute(policy, raw),
        "edit" => {
            let Some(p) = first_str(raw, &["Path", "TargetFile", "AbsolutePath", "FilePath", "path", "file_path"]) else {
                return no("edit without a path");
            };
            let abs = abs_path(policy, p);
            if util::resolve(&abs) != policy.out_abs {
                return no("edit of another file");
            }
            if let Ok(md) = std::fs::symlink_metadata(&abs) {
                if md.file_type().is_symlink() {
                    return no("output file is a symlink");
                }
            }
            yes("output file")
        }
        "read" | "search" => {
            let p = first_str(raw, &["Path", "AbsolutePath", "SearchPath", "DirectoryPath", "path"]);
            let target = match p {
                Some(p) => util::resolve(&abs_path(policy, p)),
                None => policy.root.clone(),
            };
            if util::is_inside(&target, &policy.root) {
                yes("read inside the worktree")
            } else {
                no("read outside the worktree")
            }
        }
        other => no(format!("kind {} not allowed", other)),
    }
}

fn abs_path(policy: &Policy, p: &str) -> PathBuf {
    let pb = PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        policy.root.join(pb)
    }
}

fn decide_execute(policy: &Policy, raw: &Value) -> Decision {
    let Some(cmd) = first_str(raw, &["CommandLine", "commandLine", "command", "cmd"]) else {
        return no("execute without a command line");
    };
    if let Some(cwd) = first_str(raw, &["Cwd", "cwd", "WorkingDirectory", "workingDirectory"]) {
        if !util::is_inside(&util::resolve(&abs_path(policy, cwd)), &policy.root) {
            return no("working directory outside the worktree");
        }
    }
    if cmd.len() > 4000 {
        return no("command too long");
    }
    if cmd.contains('$') || cmd.contains('`') {
        return no("substitution characters");
    }
    if cmd.chars().any(|c| (c < ' ' && c != '\t') || c == '\x7f') {
        return no("control characters (newline) in command");
    }
    let toks = match shell::tokenize(cmd) {
        Ok(t) => t,
        Err(e) => return no(format!("unparsable command: {}", e)),
    };
    let mut segs: Vec<Vec<&Tok>> = vec![Vec::new()];
    for t in &toks {
        if t.op {
            if matches!(t.text.as_str(), "|" | "&&" | "||" | ";") {
                segs.push(Vec::new());
            } else {
                return no(format!("shell operator {}", t.text));
            }
        } else {
            segs.last_mut().unwrap().push(t);
        }
    }
    for seg in &segs {
        let Some(head) = seg.first() else {
            return no("empty command segment");
        };
        if !SAFE_COMMANDS.contains(&head.text.as_str()) {
            return no("command not in the read-only list");
        }
        let args: Vec<&str> = seg[1..].iter().map(|t| t.text.as_str()).collect();
        if let Err(e) = check_args(policy, &head.text, &args) {
            return no(e);
        }
    }
    yes("read-only pipeline")
}

fn path_ok(policy: &Policy, tok: &str) -> Result<(), String> {
    if tok.starts_with('~') {
        return Err("path starting with ~".into());
    }
    if tok.contains('{') {
        return Err("brace expansion in path".into());
    }
    if tok.split('/').any(|c| c == "..") {
        return Err("path with ..".into());
    }
    let r = util::resolve(&abs_path(policy, tok));
    if !util::is_inside(&r, &policy.root) {
        return Err("path outside the worktree".into());
    }
    Ok(())
}

fn option_value_ok(policy: &Policy, tok: &str) -> Result<(), String> {
    // `--opt=value`: check the value only when it looks like a path.
    if let Some((_, v)) = tok.split_once('=') {
        if v.starts_with('/') || v.starts_with('~') || v.contains("..") {
            path_ok(policy, v)?;
        }
    }
    Ok(())
}

fn check_args(policy: &Policy, cmd: &str, args: &[&str]) -> Result<(), String> {
    // Commands whose arguments are data, never paths.
    if cmd == "echo" || cmd == "tr" {
        return Ok(());
    }
    let takes_arg: &[&str] = match cmd {
        "cut" => &["-d", "-f", "-c", "-b"],
        "sort" => &["-t", "-k", "-S"],
        "head" | "tail" => &["-n", "-c"],
        "uniq" => &["-f", "-s", "-w"],
        "grep" => &["-m", "-A", "-B", "-C", "-e", "--regexp", "--max-count", "--after-context", "--before-context", "--context"],
        _ => &[],
    };
    let mut positional = 0usize;
    let mut pattern_given = cmd != "grep"; // for grep the first positional is the pattern unless -e/-f is used
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            i += 1;
            while i < args.len() {
                positional += 1;
                if !(cmd == "grep" && !pattern_given) {
                    path_ok(policy, args[i])?;
                } else {
                    pattern_given = true;
                }
                i += 1;
            }
            break;
        }
        if a.starts_with("--") {
            match (cmd, a) {
                ("tail", x) if x.starts_with("--follow") || x.starts_with("--retry") => return Err("tail --follow".into()),
                ("sort", x) if x.starts_with("--output") || x.starts_with("--compress-program") || x.starts_with("--temporary-directory") => {
                    return Err("sort option that writes or executes".into())
                }
                _ => {}
            }
            if a == "--regexp" {
                pattern_given = true;
            }
            if takes_arg.contains(&a) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if a.starts_with("--regexp=") {
                pattern_given = true;
            }
            option_value_ok(policy, a)?;
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            let flags = &a[1..];
            match cmd {
                "tail" if flags.contains('f') || flags.contains('F') => return Err("tail -f".into()),
                "sort" if flags.contains('o') || flags.contains('T') => return Err("sort option that writes".into()),
                _ => {}
            }
            if cmd == "grep" && flags.starts_with('e') {
                pattern_given = true;
                if flags.len() == 1 && i + 1 < args.len() {
                    i += 2;
                    continue;
                }
            }
            if cmd == "grep" && flags == "f" {
                // -f FILE: a path
                if let Some(f) = args.get(i + 1) {
                    path_ok(policy, f)?;
                    pattern_given = true;
                    i += 2;
                    continue;
                }
            }
            // `-n 5` style: the option consumes the next token (a number, delimiter or field list).
            if takes_arg.contains(&a) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        // positional token
        if cmd == "grep" && !pattern_given {
            pattern_given = true; // the pattern: data, not a path
            i += 1;
            continue;
        }
        positional += 1;
        path_ok(policy, a)?;
        i += 1;
    }
    if cmd == "uniq" && positional > 1 {
        return Err("uniq with an output file".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup() -> (PathBuf, Policy) {
        let dir = std::env::temp_dir().join(format!("agy_perm_{}", util::random_hex(4)));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/a.rs"), "fn main() {}\n").unwrap();
        let p = Policy::new(&dir, "out.md");
        (dir, p)
    }

    fn exec(p: &Policy, cmd: &str) -> Decision {
        decide(p, "execute", &Value::obj().with("CommandLine", cmd))
    }

    #[test]
    fn allowed_read_only_commands() {
        let (_d, p) = setup();
        for c in [
            "wc -l src/a.rs",
            "ls -la src",
            "cat src/a.rs | head -n 5",
            "grep -n 'fn main' src/a.rs | wc -l",
            "grep -rn \"/api/v1\" src",
            "head -n 3 src/a.rs && tail -n 2 src/a.rs",
            "test -f src/a.rs; echo ok",
            "diff src/a.rs src/a.rs || echo different",
            "sort src/a.rs | uniq | cut -d '/' -f 1",
            "nl src/a.rs | tr a-z A-Z",
            "grep \">\" src/a.rs",
            "cat src/*.rs",
        ] {
            let d = exec(&p, c);
            assert!(d.allow, "should allow {:?}: {}", c, d.reason);
        }
        let abs = format!("cat {}/src/a.rs", p.root.display());
        assert!(exec(&p, &abs).allow);
    }

    #[test]
    fn rejected_execute_cases() {
        let (_d, p) = setup();
        let cases = [
            ("cat $(ls)", "substitution"),
            ("echo `id`", "substitution"),
            ("echo $HOME", "substitution"),
            ("cat src/a.rs > out.md", "operator"),
            ("cat < src/a.rs", "operator"),
            ("ls &", "operator"),
            ("cat src/a.rs 2>&1", "operator"),
            ("cat <(ls)", "operator"),
            ("rm -rf src", "not in the read-only list"),
            ("python3 -c 1", "not in the read-only list"),
            ("find . -delete", "not in the read-only list"),
            ("sed -i s/a/b/ src/a.rs", "not in the read-only list"),
            ("git log", "not in the read-only list"),
            ("ls; rm x", "not in the read-only list"),
            ("cat /etc/passwd", "outside"),
            ("cat ../x", ".."),
            ("ls -R ..", ".."),
            ("cat src/../../x", ".."),
            ("cat ~/.ssh/id_rsa", "~"),
            ("cat {a,b}", "brace"),
            ("cat src/a.rs\nrm x", "control"),
            ("ls | ", "empty"),
            ("| ls", "empty"),
            ("cat 'unterminated", "unparsable"),
            ("tail -f src/a.rs", "tail"),
            ("tail --follow=name src/a.rs", "tail"),
            ("sort -o src/a.rs src/a.rs", "sort"),
            ("sort --output=x src/a.rs", "sort"),
            ("sort --compress-program=sh src/a.rs", "sort"),
            ("uniq src/a.rs out.md", "uniq"),
            ("head -c 1G /dev/zero", "outside"),
            ("grep -f /etc/passwd src/a.rs", "outside"),
            ("diff --to-file=/etc/passwd src/a.rs", "outside"),
        ];
        for (c, why) in cases {
            let d = exec(&p, c);
            assert!(!d.allow, "should reject {:?}", c);
            assert!(d.reason.to_lowercase().contains(why) || why.is_empty(), "{:?}: reason {:?} lacks {:?}", c, d.reason, why);
        }
    }

    #[test]
    fn prefix_sibling_directory_is_outside() {
        let (d, p) = setup();
        let sibling = format!("{}2/x", d.display());
        let r = exec(&p, &format!("cat {}", sibling));
        assert!(!r.allow, "{}", r.reason);
    }

    #[test]
    fn symlink_escape_is_outside() {
        let (d, p) = setup();
        std::os::unix::fs::symlink("/etc", d.join("link")).unwrap();
        let r = exec(&p, "cat link/passwd");
        assert!(!r.allow, "{}", r.reason);
        let r = decide(&p, "read", &Value::obj().with("Path", d.join("link/passwd").to_string_lossy().to_string()));
        assert!(!r.allow);
    }

    #[test]
    fn edit_only_the_out_file() {
        let (d, p) = setup();
        let ok = |path: &str| decide(&p, "edit", &Value::obj().with("Path", path)).allow;
        assert!(ok(&d.join("out.md").to_string_lossy()));
        assert!(ok("out.md"));
        assert!(!ok(&d.join("src/a.rs").to_string_lossy()));
        assert!(!ok("src/a.rs"));
        assert!(!ok("../out.md"));
        assert!(!ok("/tmp/out.md"));
        assert!(!decide(&p, "edit", &Value::obj()).allow);
        // a symlink at the out path is refused
        std::os::unix::fs::symlink("/etc/hostname", d.join("out.md")).unwrap();
        assert!(!ok("out.md"));
    }

    #[test]
    fn read_and_search_inside_only() {
        let (d, p) = setup();
        let r = |k: &str, path: &str| decide(&p, k, &Value::obj().with("Path", path)).allow;
        assert!(r("read", &d.join("src/a.rs").to_string_lossy()));
        assert!(r("search", "src"));
        assert!(decide(&p, "search", &Value::obj()).allow);
        assert!(!r("read", "/etc/passwd"));
        assert!(!r("read", "../../etc/passwd"));
        assert!(!r("search", "/"));
    }

    #[test]
    fn other_kinds_rejected() {
        let (_d, p) = setup();
        for k in ["fetch", "delete", "move", "think", "other", "", "browser"] {
            assert!(!decide(&p, k, &Value::obj()).allow, "{}", k);
        }
    }

    #[test]
    fn cwd_outside_rejected() {
        let (_d, p) = setup();
        let raw = Value::obj().with("CommandLine", "ls").with("Cwd", "/");
        assert!(!decide(&p, "execute", &raw).allow);
    }
}

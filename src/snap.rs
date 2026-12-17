//! Snapshots of the checkout, taken by US with a private git directory that lives outside the checkout (agy cannot see or
//! change it). `tree()` records the whole working tree as a git tree id; two tree ids give the patch, the list of changed
//! files, and the deletions. Nothing here trusts what agy says it did.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Paths left out of every snapshot, so they can neither show up in the patch nor count as changes.
pub const NOISE: [&str; 7] = ["**/__pycache__/**", "**/*.pyc", "**/.pytest_cache/**", "**/.mypy_cache/**", "**/.ruff_cache/**", "**/node_modules/**", "**/.DS_Store"];

#[derive(Debug, Clone)]
pub struct Snap {
    pub git_dir: PathBuf,
    pub worktree: PathBuf,
    /// Repo-relative paths that never count as work product (agy's report, the inputs we copied in).
    pub excludes: Vec<String>,
    /// Persistent index: later snapshots only re-hash what changed.
    pub index: PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// A added, M modified, D deleted, T type change.
    pub status: char,
    pub old_mode: String,
    pub new_mode: String,
    pub path: String,
}

impl Change {
    /// Things a human must look at before applying a patch.
    pub fn flags(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        if self.status == 'D' {
            f.push("deleted");
        }
        if self.new_mode == "120000" {
            f.push("symlink");
        }
        if self.new_mode == "160000" {
            f.push("nested-repo");
        }
        if self.new_mode == "100755" && self.old_mode != "100755" {
            f.push("exec-bit");
        }
        if self.path.split('/').any(|c| c == ".git") {
            f.push("git-metadata");
        }
        f
    }
}

impl Snap {
    fn cmd(&self, index: &Path) -> Command {
        let mut c = Command::new("git");
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &self.git_dir)
            .env("LANG", "C")
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.worktree)
            .env("GIT_INDEX_FILE", index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false", "-c", "core.quotepath=off", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "safe.directory=*"])
            .current_dir(&self.worktree)
            .stdin(Stdio::null());
        c
    }

    fn run(&self, index: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let out = self.cmd(index).args(args).output().map_err(|e| format!("cannot run git: {}", e))?;
        if !out.status.success() {
            return Err(format!("git {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(out.stdout)
    }

    fn pathspec(&self) -> Vec<String> {
        let mut v = vec![".".to_string()];
        // Build and cache noise never belongs in a patch (binary .pyc files, test caches, installed dependencies).
        for g in NOISE {
            v.push(format!(":(exclude,glob){}", g));
        }
        for e in &self.excludes {
            v.push(format!(":(exclude){}", e));
        }
        v
    }

    /// Initialise the private git directory and record the starting tree.
    pub fn init(git_dir: &Path, worktree: &Path, excludes: &[String]) -> Result<(Snap, String), String> {
        fs::create_dir_all(git_dir).map_err(|e| e.to_string())?;
        let out = Command::new("git").args(["init", "--bare", "-q"]).arg(git_dir).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").stdin(Stdio::null()).output().map_err(|e| format!("cannot run git: {}", e))?;
        if !out.status.success() {
            return Err(format!("git init failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let s = Snap { git_dir: git_dir.to_path_buf(), worktree: worktree.to_path_buf(), excludes: excludes.to_vec(), index: git_dir.join("index-run") };
        let base = s.tree()?;
        Ok((s, base))
    }

    /// Re-open the snapshot repository of a run (a follow-up continues in the same checkout).
    pub fn open(git_dir: &Path, worktree: &Path, excludes: &[String]) -> Snap {
        Snap { git_dir: git_dir.to_path_buf(), worktree: worktree.to_path_buf(), excludes: excludes.to_vec(), index: git_dir.join("index-run") }
    }

    /// Tree id of the working tree right now.
    pub fn tree(&self) -> Result<String, String> {
        let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into()];
        args.extend(self.pathspec());
        let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        self.run(&self.index, &a)?;
        let t = self.run(&self.index, &["write-tree"])?;
        Ok(String::from_utf8_lossy(&t).trim().to_string())
    }

    pub fn changes(&self, base: &str, fin: &str) -> Result<Vec<Change>, String> {
        let raw = self.run(&self.index, &["diff-tree", "-r", "--raw", "-z", "--no-renames", "--no-ext-diff", base, fin])?;
        let text = String::from_utf8_lossy(&raw).to_string();
        let mut parts = text.split('\0').filter(|s| !s.is_empty());
        let mut out = Vec::new();
        while let Some(meta) = parts.next() {
            let Some(path) = parts.next() else { break };
            let f: Vec<&str> = meta.trim_start_matches(':').split_whitespace().collect();
            if f.len() < 5 {
                continue;
            }
            out.push(Change { status: f[4].chars().next().unwrap_or('M'), old_mode: f[0].to_string(), new_mode: f[1].to_string(), path: path.to_string() });
        }
        Ok(out)
    }

    pub fn patch(&self, base: &str, fin: &str) -> Result<Vec<u8>, String> {
        self.run(&self.index, &["diff-tree", "-p", "-r", "--binary", "--full-index", "--no-renames", "--no-ext-diff", "--no-textconv", base, fin])
    }

    /// (added lines, removed lines, binary files)
    pub fn stats(&self, base: &str, fin: &str) -> Result<(u64, u64, u64), String> {
        let raw = self.run(&self.index, &["diff-tree", "-r", "--numstat", "--no-renames", base, fin])?;
        let (mut a, mut d, mut b) = (0u64, 0u64, 0u64);
        for l in String::from_utf8_lossy(&raw).lines() {
            let mut it = l.split('\t');
            match (it.next(), it.next()) {
                (Some("-"), Some("-")) => b += 1,
                (Some(x), Some(y)) => {
                    a += x.parse::<u64>().unwrap_or(0);
                    d += y.parse::<u64>().unwrap_or(0);
                }
                _ => {}
            }
        }
        Ok((a, d, b))
    }
}

/// `git apply --check` of a patch against a repository (read-only). Ok(()) when it would apply.
pub fn apply_check(repo: &Path, patch: &Path) -> Result<(), String> {
    let out = Command::new("git").arg("-C").arg(repo).args(["apply", "--check", "--whitespace=nowarn"]).arg(patch).stdin(Stdio::null()).output().map_err(|e| format!("cannot run git: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Apply a patch inside a directory that is not necessarily a repository (used to rebuild a checkout).
pub fn apply_in_dir(dir: &Path, patch: &Path) -> Result<(), String> {
    let out = Command::new("git").args(["apply", "--whitespace=nowarn"]).arg(patch).current_dir(dir).stdin(Stdio::null()).output().map_err(|e| format!("cannot run git: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;

    fn setup() -> (PathBuf, PathBuf, Snap, String) {
        let root = std::env::temp_dir().join(format!("agy_snap_{}", util::random_hex(4)));
        let wt = root.join("wt");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::write(wt.join("src/a.rs"), "fn a() {}\n").unwrap();
        fs::write(wt.join("src/b.rs"), "// b\n").unwrap();
        fs::write(wt.join("agy_out.md"), "report v0\n").unwrap();
        let (s, base) = Snap::init(&root.join("base.git"), &wt, &["agy_out.md".to_string(), "_agy_inputs".to_string()]).unwrap();
        (root, wt, s, base)
    }

    #[test]
    fn unchanged_tree_has_the_same_id_and_no_changes() {
        let (_r, wt, s, base) = setup();
        fs::write(wt.join("agy_out.md"), "report v1, excluded\n").unwrap();
        fs::create_dir_all(wt.join("_agy_inputs")).unwrap();
        fs::write(wt.join("_agy_inputs/diff.patch"), "x").unwrap();
        let t = s.tree().unwrap();
        assert_eq!(t, base);
        assert!(s.changes(&base, &t).unwrap().is_empty());
    }

    #[test]
    fn edits_additions_and_deletions_are_seen_and_flagged() {
        let (_r, wt, s, base) = setup();
        fs::write(wt.join("src/a.rs"), "fn a() { 1 }\n").unwrap();
        fs::write(wt.join("src/new.rs"), "fn n() {}\n").unwrap();
        fs::remove_file(wt.join("src/b.rs")).unwrap();
        let t = s.tree().unwrap();
        assert_ne!(t, base);
        let mut ch = s.changes(&base, &t).unwrap();
        ch.sort_by(|a, b| a.path.cmp(&b.path));
        let summary: Vec<(char, &str)> = ch.iter().map(|c| (c.status, c.path.as_str())).collect();
        assert_eq!(summary, vec![('M', "src/a.rs"), ('D', "src/b.rs"), ('A', "src/new.rs")]);
        assert_eq!(ch[1].flags(), vec!["deleted"]);
        assert!(ch[0].flags().is_empty());
        let (a, d, bin) = s.stats(&base, &t).unwrap();
        assert_eq!((a, d, bin), (2, 2, 0));
        let patch = s.patch(&base, &t).unwrap();
        let text = String::from_utf8_lossy(&patch);
        assert!(text.contains("diff --git a/src/a.rs b/src/a.rs") && text.contains("deleted file mode"));
    }

    #[test]
    fn symlinks_exec_bit_and_git_metadata_are_flagged() {
        let (_r, wt, s, base) = setup();
        std::os::unix::fs::symlink("/etc/passwd", wt.join("src/link")).unwrap();
        fs::write(wt.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(wt.join("run.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let t = s.tree().unwrap();
        let ch = s.changes(&base, &t).unwrap();
        let by = |p: &str| ch.iter().find(|c| c.path == p).unwrap().flags();
        assert_eq!(by("src/link"), vec!["symlink"]);
        assert_eq!(by("run.sh"), vec!["exec-bit"]);
        let c = Change { status: 'A', old_mode: "000000".into(), new_mode: "100644".into(), path: "x/.git/config".into() };
        assert_eq!(c.flags(), vec!["git-metadata"]);
    }

    #[test]
    fn binary_files_are_counted_and_the_patch_applies_elsewhere() {
        let (r, wt, s, base) = setup();
        fs::write(wt.join("blob.bin"), [0u8, 1, 2, 255, 0, 7]).unwrap();
        fs::write(wt.join("src/a.rs"), "fn a() { changed }\n").unwrap();
        let t = s.tree().unwrap();
        assert_eq!(s.stats(&base, &t).unwrap().2, 1);
        let patch = r.join("p.diff");
        fs::write(&patch, s.patch(&base, &t).unwrap()).unwrap();
        // a fresh copy of the starting tree accepts the patch
        let copy = r.join("copy");
        fs::create_dir_all(copy.join("src")).unwrap();
        fs::write(copy.join("src/a.rs"), "fn a() {}\n").unwrap();
        fs::write(copy.join("src/b.rs"), "// b\n").unwrap();
        apply_in_dir(&copy, &patch).unwrap();
        assert_eq!(fs::read_to_string(copy.join("src/a.rs")).unwrap(), "fn a() { changed }\n");
        assert_eq!(fs::read(copy.join("blob.bin")).unwrap(), vec![0u8, 1, 2, 255, 0, 7]);
    }

    #[test]
    fn snapshots_are_incremental_and_repeatable() {
        let (_r, wt, s, base) = setup();
        fs::write(wt.join("src/a.rs"), "one\n").unwrap();
        let t1 = s.tree().unwrap();
        assert_eq!(s.tree().unwrap(), t1);
        fs::write(wt.join("src/a.rs"), "two\n").unwrap();
        let t2 = s.tree().unwrap();
        assert_ne!(t1, t2);
        fs::write(wt.join("src/a.rs"), "fn a() {}\n").unwrap();
        assert_eq!(s.tree().unwrap(), base, "restoring the content restores the tree id");
    }
}

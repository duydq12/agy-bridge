//! Throwaway export of the target repo's HEAD: tracked files only (no .env, data, build output),
//! no `.git` (agy cannot read history), no symlinks, no files that look like credentials.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct Export {
    pub commit: String,
    pub repo_root: String,
    pub removed: Vec<String>,
}

pub fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(repo).args(args).stdin(Stdio::null()).output().map_err(|e| format!("cannot run git: {}", e))?;
    if !out.status.success() {
        return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn repo_root_and_head(repo: &Path) -> Result<(String, String), String> {
    let root = git(repo, &["rev-parse", "--show-toplevel"]).map_err(|_| format!("{} is not inside a git repository", repo.display()))?;
    let head = git(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).map_err(|_| "the repository has no commit yet".to_string())?;
    Ok((root, head))
}

/// Git revision range accepted for `diff`: no leading dash, no spaces, limited charset.
pub fn valid_rev_range(r: &str) -> bool {
    !r.is_empty()
        && r.len() <= 200
        && !r.starts_with('-')
        && r.chars().all(|c| c.is_ascii_alphanumeric() || "._/~^@{}:-+".contains(c) || c == '.')
}

/// `git diff` of a revision range, with external diff drivers and textconv disabled.
pub fn diff(repo: &Path, range: &str) -> Result<String, String> {
    if !valid_rev_range(range) {
        return Err(format!("invalid revision range {:?}", range));
    }
    git(repo, &["diff", "--no-ext-diff", "--no-textconv", "--no-color", range, "--"])
}

pub fn looks_like_secret_file(name: &str) -> bool {
    let n = name.to_lowercase();
    if n.starts_with(".env") {
        return !(n.ends_with(".example") || n.ends_with(".sample") || n.ends_with(".template") || n.ends_with(".dist"));
    }
    matches!(n.as_str(), "id_rsa" | "id_dsa" | "id_ecdsa" | "id_ed25519" | ".netrc" | ".npmrc" | ".pypirc" | "credentials" | "credentials.json" | "secrets.json" | "secrets.yml" | "secrets.yaml" | ".htpasswd")
        || [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".sqlite", ".sqlite3", ".db"].iter().any(|e| n.ends_with(e))
}

fn sanitize(dir: &Path, base: &Path, removed: &mut Vec<String>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let ft = e.file_type()?;
        let name = e.file_name().to_string_lossy().into_owned();
        let rel = p.strip_prefix(base).unwrap_or(&p).to_string_lossy().into_owned();
        if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
            fs::remove_file(&p)?;
            removed.push(format!("{} (symlink/special)", rel));
        } else if ft.is_dir() {
            if name == ".git" {
                fs::remove_dir_all(&p)?;
                removed.push(rel);
            } else {
                sanitize(&p, base, removed)?;
            }
        } else if looks_like_secret_file(&name) {
            fs::remove_file(&p)?;
            removed.push(rel);
        }
    }
    Ok(())
}

/// Export HEAD (or the given commit `rev`, optionally restricted to `paths`) into the directory `dest`.
pub fn export_rev(repo: &Path, dest: &Path, rev: Option<&str>, paths: &[String]) -> Result<Export, String> {
    let (root, head) = repo_root_and_head(repo)?;
    let commit = match rev {
        Some(r) if r.len() == 40 && r.chars().all(|c| c.is_ascii_hexdigit()) => r.to_string(),
        Some(r) => return Err(format!("invalid commit {:?}", r)),
        None => head,
    };
    for p in paths {
        if p.starts_with('-') || p.starts_with('/') || p.split('/').any(|c| c == "..") {
            return Err(format!("invalid export path {:?}", p));
        }
    }
    fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {}", dest.display(), e))?;
    let mut archive = Command::new("git");
    archive.arg("-C").arg(&root).args(["archive", "--format=tar", &commit]);
    if !paths.is_empty() {
        archive.arg("--");
        archive.args(paths);
    }
    let mut archive = archive.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("cannot run git archive: {}", e))?;
    let tar_in = archive.stdout.take().ok_or("no archive stdout")?;
    let tar = Command::new("tar")
        .args(["-x", "--no-same-owner", "--no-same-permissions", "-C"])
        .arg(dest)
        .stdin(Stdio::from(tar_in))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run tar: {}", e))?;
    let a = archive.wait_with_output().map_err(|e| e.to_string())?;
    if !a.status.success() {
        return Err(format!("git archive failed: {}", String::from_utf8_lossy(&a.stderr).trim()));
    }
    if !tar.status.success() {
        return Err(format!("tar failed: {}", String::from_utf8_lossy(&tar.stderr).trim()));
    }
    let mut removed = Vec::new();
    sanitize(dest, dest, &mut removed).map_err(|e| format!("cannot sanitize export: {}", e))?;
    Ok(Export { commit, repo_root: root, removed })
}

pub fn export_head(repo: &Path, dest: &Path, paths: &[String]) -> Result<Export, String> {
    export_rev(repo, dest, None, paths)
}

pub fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            if let Ok(md) = e.metadata() {
                total += if md.is_dir() { dir_size(&e.path()) } else { md.len() };
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;

    pub fn make_repo() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("agy_exp_{}", util::random_hex(4)));
        fs::create_dir_all(d.join("src")).unwrap();
        let run = |args: &[&str]| {
            let st = Command::new("git").arg("-C").arg(&d).args(args).output().unwrap();
            assert!(st.status.success(), "{:?}: {}", args, String::from_utf8_lossy(&st.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "t"]);
        run(&["config", "user.email", "t@example.com"]);
        fs::write(d.join("src/a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        fs::write(d.join(".env"), "TOKEN=abc").unwrap();
        fs::write(d.join(".env.example"), "TOKEN=").unwrap();
        fs::write(d.join("server.pem"), "x").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", d.join("link")).unwrap();
        run(&["add", "-A", "-f"]);
        run(&["commit", "-q", "-m", "one"]);
        fs::write(d.join("src/a.rs"), "uncommitted\n").unwrap();
        d
    }

    #[test]
    fn exports_head_without_secrets_symlinks_or_git() {
        let repo = make_repo();
        let dest = std::env::temp_dir().join(format!("agy_exp_dest_{}", util::random_hex(4)));
        let e = export_head(&repo, &dest, &[]).unwrap();
        assert_eq!(e.commit.len(), 40);
        assert_eq!(fs::read_to_string(dest.join("src/a.rs")).unwrap(), "fn a() {}\nfn b() {}\n", "HEAD content, not the working tree");
        assert!(!dest.join(".env").exists());
        assert!(dest.join(".env.example").exists());
        assert!(!dest.join("server.pem").exists());
        assert!(!dest.join("link").exists());
        assert!(!dest.join(".git").exists());
        assert!(e.removed.len() >= 3);
    }

    #[test]
    fn path_restriction_and_bad_paths() {
        let repo = make_repo();
        let dest = std::env::temp_dir().join(format!("agy_exp_dest_{}", util::random_hex(4)));
        export_head(&repo, &dest, &["src".to_string()]).unwrap();
        assert!(dest.join("src/a.rs").exists());
        assert!(!dest.join(".env.example").exists());
        assert!(export_head(&repo, &dest, &["../x".to_string()]).is_err());
        assert!(export_head(&repo, &dest, &["-x".to_string()]).is_err());
    }

    #[test]
    fn not_a_repo() {
        let d = std::env::temp_dir().join(format!("agy_norepo_{}", util::random_hex(4)));
        fs::create_dir_all(&d).unwrap();
        assert!(repo_root_and_head(&d).is_err());
    }

    #[test]
    fn diff_ranges() {
        let repo = make_repo();
        let d = diff(&repo, "HEAD").unwrap();
        assert!(d.contains("uncommitted"));
        assert!(diff(&repo, "--output=/tmp/x").is_err());
        assert!(diff(&repo, "a b").is_err());
        assert!(valid_rev_range("main~3..HEAD"));
    }
}

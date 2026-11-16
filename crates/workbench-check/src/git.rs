//! The few git facts the check needs, read by running the `git` binary.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub deleted: bool,
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Full commit id of `rev`.
pub fn commit_of(root: &Path, rev: &str) -> Result<String, String> {
    Ok(git(root, &["rev-parse", "--verify", &format!("{rev}^{{commit}}")])?.trim().to_string())
}

/// The commit the current branch forked from `base`, so a PR is compared with where it started.
pub fn merge_base(root: &Path, base: &str) -> Result<String, String> {
    Ok(git(root, &["merge-base", base, "HEAD"])?.trim().to_string())
}

/// Tracked files that differ between `base` and the working tree (committed or not).
/// A rename shows up as a deleted old path and a new path.
pub fn changed_files(root: &Path, base: &str) -> Result<Vec<ChangedFile>, String> {
    let out = git(root, &["diff", "--name-status", "--no-renames", "-z", base])?;
    let mut fields = out.split('\0').filter(|f| !f.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.push(ChangedFile { path: path.to_string(), deleted: status.starts_with('D') });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Whether `path` (a file or directory) exists in the tree of `commit`.
pub fn exists(root: &Path, commit: &str, path: &str) -> Result<bool, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e", &format!("{commit}:{}", path.trim_end_matches('/'))])
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    Ok(out.status.success())
}

/// Contents of `path` at `commit`, or `None` when the file did not exist there.
pub fn show(root: &Path, commit: &str, path: &str) -> Result<Option<String>, String> {
    if !exists(root, commit, path)? {
        return Ok(None);
    }
    git(root, &["show", &format!("{commit}:{path}")]).map(Some)
}

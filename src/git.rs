//! All git interaction, by shelling out to the `git` binary (not git2):
//! one less native library to link, and the user's git config just works.

use anyhow::{Context, Result};
use std::path::Path;
use std::process::Command;

fn git(workdir: &Path, args: &[&str]) -> Result<std::process::Output> {
    let out = Command::new("git")
        .args(args)
        .current_dir(workdir)
        .output()
        .context("failed to run `git` — is git installed?")?;
    Ok(out)
}

fn git_stdout(workdir: &Path, args: &[&str]) -> Result<String> {
    let out = git(workdir, args)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn is_repo(workdir: &Path) -> bool {
    git(workdir, &["rev-parse", "--git-dir"])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The full staged diff (`git diff --staged`).
pub fn staged_diff(workdir: &Path) -> Result<String> {
    git_stdout(workdir, &["diff", "--staged"])
}

/// Names of staged files, one per line.
pub fn staged_files(workdir: &Path) -> Result<Vec<String>> {
    let out = git_stdout(workdir, &["diff", "--staged", "--name-only"])?;
    Ok(out
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

/// Count added/removed lines in a diff, ignoring the `---`/`+++` headers.
pub fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if let Some(b' ') = line.as_bytes().first() {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

/// Commit `message`. With `edit`, git opens `$EDITOR` on the message first.
pub fn commit(workdir: &Path, message: &str, edit: bool) -> Result<()> {
    let mut args: Vec<&str> = vec!["commit", "-m", message];
    if edit {
        args.push("-e");
    }
    let out = git(workdir, &args)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("git commit failed: {}", err.trim());
    }
    // Show git's own output (e.g. "[main 3fa9c21] Add ...").
    print!("{}", String::from_utf8_lossy(&out.stdout));
    Ok(())
}

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn sanitize_worktree_slug(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else if matches!(ch, '/' | ' ' | '.') && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "worktree".to_string()
    } else {
        trimmed
    }
}

pub fn git_toplevel(dir: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("failed to execute git rev-parse --show-toplevel")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("directory {:?} is not inside a Git repository: {}", dir, stderr.trim());
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(PathBuf::from(root))
}

pub fn ensure_worktree(base_dir: &Path, name: &str) -> Result<(String, PathBuf)> {
    let slug = sanitize_worktree_slug(name);
    let repo_root = git_toplevel(base_dir)?;
    let wt_parent = repo_root.join(".agstew").join("worktrees");
    std::fs::create_dir_all(&wt_parent)
        .with_context(|| format!("failed to create worktree parent {:?}", wt_parent))?;

    let wt_path = wt_parent.join(&slug);
    if wt_path.join(".git").exists() {
        return Ok((slug, wt_path));
    }

    let branch_name = format!("agstew/{slug}");
    let branch_exists = Command::new("git")
        .arg("-C")
        .arg(&repo_root)
        .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch_name}")])
        .status()
        .map(|st| st.success())
        .unwrap_or(false);

    let output = if branch_exists {
        Command::new("git")
            .arg("-C")
            .arg(&repo_root)
            .arg("worktree")
            .arg("add")
            .arg(&wt_path)
            .arg(&branch_name)
            .output()
            .context("failed to execute git worktree add (existing branch)")?
    } else {
        Command::new("git")
            .arg("-C")
            .arg(&repo_root)
            .arg("worktree")
            .arg("add")
            .arg("-b")
            .arg(&branch_name)
            .arg(&wt_path)
            .output()
            .context("failed to execute git worktree add -b")?
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git worktree add failed: {}", stderr.trim());
    }

    // Remember where the branch started so "has new commits" can be answered on close.
    if let Some(head) = git_out(&wt_path, &["rev-parse", "HEAD"]) {
        let _ = git_out(
            &repo_root,
            &["config", &format!("branch.{branch_name}.agstewBase"), &head],
        );
    }
    exclude_agstew_dir(&repo_root);
    copy_worktree_includes(&repo_root, &wt_path);

    Ok((slug, wt_path))
}

/// Run `git -C dir <args>` and return trimmed stdout on success.
fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Keep `.agstew/` (managed worktrees) out of `git status` via the repo-local, never-committed
/// `.git/info/exclude` — the tracked `.gitignore` is left untouched.
pub fn exclude_agstew_dir(repo_root: &Path) {
    let Some(common) = git_out(repo_root, &["rev-parse", "--git-common-dir"]) else {
        return;
    };
    let common = if Path::new(&common).is_absolute() {
        PathBuf::from(common)
    } else {
        repo_root.join(common)
    };
    let info = common.join("info");
    let exclude = info.join("exclude");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    if current
        .lines()
        .any(|l| matches!(l.trim(), "/.agstew/" | ".agstew/" | "/.agstew" | ".agstew"))
    {
        return;
    }
    let _ = std::fs::create_dir_all(&info);
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("# agstew managed worktrees\n/.agstew/\n");
    let _ = std::fs::write(&exclude, text);
}

/// Copy untracked files matching the repo's `.worktreeinclude` (gitignore syntax, e.g. `.env`)
/// from the main checkout into a new worktree, so agents there have local config/secrets.
pub fn copy_worktree_includes(repo_root: &Path, wt_path: &Path) {
    let include = repo_root.join(".worktreeinclude");
    if !include.is_file() {
        return;
    }
    let Some(list) = git_out(
        repo_root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-from",
            &include.to_string_lossy(),
        ],
    ) else {
        return;
    };
    for rel in list.lines().filter(|l| !l.is_empty() && !l.starts_with(".agstew/")) {
        let (src, dst) = (repo_root.join(rel), wt_path.join(rel));
        if dst.exists() || !src.is_file() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(&src, &dst);
    }
}

/// Describe unsaved work in a managed worktree: uncommitted/untracked changes and commits made
/// since the branch was created. `None` means it is clean and safe to remove.
pub fn worktree_work_summary(wt_path: &Path) -> Option<String> {
    if !wt_path.exists() {
        return None;
    }
    let mut parts = Vec::new();
    let changed = git_out(wt_path, &["status", "--porcelain"])
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    if changed > 0 {
        parts.push(format!("{changed} changed/untracked file(s)"));
    }
    if let Some(branch) = git_out(wt_path, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        if let Some(base) = git_out(wt_path, &["config", &format!("branch.{branch}.agstewBase")]) {
            let ahead = git_out(wt_path, &["rev-list", "--count", &format!("{base}..HEAD")])
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            if ahead > 0 {
                parts.push(format!("{ahead} new commit(s) on {branch}"));
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

pub fn cleanup_worktree(base_dir: &Path, wt_path: &Path) -> Result<()> {
    if !wt_path.exists() {
        return Ok(());
    }
    let repo_root = git_toplevel(base_dir)?;
    let managed_prefix = repo_root.join(".agstew").join("worktrees");
    if !wt_path.starts_with(&managed_prefix) {
        bail!(
            "refusing to remove unmanaged worktree path {:?} outside {:?}",
            wt_path,
            managed_prefix
        );
    }

    let branch = git_out(wt_path, &["rev-parse", "--abbrev-ref", "HEAD"]);

    let output = Command::new("git")
        .arg("-C")
        .arg(&repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(wt_path)
        .output()
        .context("failed to execute git worktree remove")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git worktree remove failed: {}", stderr.trim());
    }
    // Delete the agstew-created branch too; a branch the user switched to is left alone.
    if let Some(b) = branch.filter(|b| b.starts_with("agstew/")) {
        let _ = git_out(&repo_root, &["branch", "-D", &b]);
        let _ = git_out(&repo_root, &["config", "--remove-section", &format!("branch.{b}")]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        assert!(Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success());
    }

    #[test]
    fn worktree_excludes_copies_includes_detects_work_and_cleans_branch() {
        let repo = std::env::temp_dir().join(format!("agstew-wt-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@agstew.local"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(repo.join(".worktreeinclude"), ".env\n").unwrap();
        std::fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "init"]);

        let (slug, wt) = ensure_worktree(&repo, "Fix Login").unwrap();
        assert_eq!(slug, "Fix-Login");
        // .agstew/ excluded locally, .env copied, clean right after creation.
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert!(exclude.contains("/.agstew/"));
        assert_eq!(std::fs::read_to_string(wt.join(".env")).unwrap(), "SECRET=1\n");
        assert_eq!(worktree_work_summary(&wt), None);
        assert_eq!(git_out(&repo, &["status", "--porcelain"]).unwrap(), "");

        // Uncommitted change, then a commit, both count as work.
        std::fs::write(wt.join("a.txt"), "changed\n").unwrap();
        assert!(worktree_work_summary(&wt).unwrap().contains("changed"));
        git(&wt, &["commit", "-qam", "work"]);
        assert!(worktree_work_summary(&wt).unwrap().contains("1 new commit"));

        cleanup_worktree(&repo, &wt).unwrap();
        assert!(!wt.exists());
        assert!(git_out(&repo, &["branch", "--list", "agstew/Fix-Login"]).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&repo);
    }
}

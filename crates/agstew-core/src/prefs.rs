//! Local preference files: free-form Markdown the user keeps on this machine, outside any
//! repository, and that agstew injects into the coordination guide of every task it launches.
//!
//! Two layers, both under `~/.agstew/`:
//! - global: `~/.agstew/preferences.md`;
//! - per project: `~/.agstew/projects/<name>-<hash>/preferences.md`, where the project is the
//!   Git repository root of the task's directory (a linked worktree belongs to its main
//!   repository), or the directory itself outside Git. A `root` file next to it records the
//!   project path, so `agstew prefs list` can show it.
//!
//! The files are read when a guide is rendered (task launch, in-pane agent launch, SessionStart
//! hook): they are independent of the daemon's state, so reload, upgrade and rollback never
//! touch them.

use agstew_proto::TaskRole;
use std::path::{Path, PathBuf};

/// Each file contributes at most this many bytes to a guide; the rest is cut (with a note).
pub const MAX_PREFS_BYTES: usize = 8 * 1024;

/// `~/.agstew`.
pub fn base_dir(home: &Path) -> PathBuf {
    home.join(".agstew")
}

/// `~/.agstew/preferences.md`.
pub fn global_path(home: &Path) -> PathBuf {
    base_dir(home).join("preferences.md")
}

/// The project a directory belongs to: the Git repository root (a linked worktree resolves to
/// its main repository; a submodule is its own project), else the directory itself.
pub fn project_root(dir: &Path) -> PathBuf {
    let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    for d in dir.ancestors() {
        let dot_git = d.join(".git");
        if dot_git.is_dir() {
            return d.to_path_buf();
        }
        if dot_git.is_file() {
            return linked_worktree_main(d, &dot_git).unwrap_or_else(|| d.to_path_buf());
        }
    }
    dir
}

/// For a `.git` file (`gitdir: <path>`): the main repository of a linked worktree, if it is one.
fn linked_worktree_main(worktree: &Path, dot_git: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git).ok()?;
    let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
    let gitdir = worktree.join(gitdir); // absolute paths replace the base
    // Linked worktrees have `<gitdir>/commondir` (usually `../..`); submodules do not.
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = gitdir.join(common.trim());
    let common = common.canonicalize().unwrap_or(common);
    if common.file_name()? == ".git" {
        common.parent().map(Path::to_path_buf)
    } else {
        None // a bare repository has no checkout to name the project after
    }
}

/// FNV-1a, 64 bit: stable across Rust versions and platforms (unlike `DefaultHasher`).
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `~/.agstew/projects/<name>-<hash>`: readable, and unique per project path.
pub fn project_dir(home: &Path, root: &Path) -> PathBuf {
    let name: String = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "root".into())
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .take(40)
        .collect();
    let hash = fnv1a64(root.to_string_lossy().as_bytes());
    base_dir(home).join("projects").join(format!("{name}-{hash:016x}"))
}

/// `~/.agstew/projects/<name>-<hash>/preferences.md`.
pub fn project_path(home: &Path, root: &Path) -> PathBuf {
    project_dir(home, root).join("preferences.md")
}

/// Write the `root` marker next to a project's file (so `list` can name the project).
pub fn ensure_project_marker(home: &Path, root: &Path) -> std::io::Result<()> {
    let dir = project_dir(home, root);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("root"), format!("{}\n", root.display()))
}

/// Every project with a preferences file: `(project root, file)`.
pub fn list_projects(home: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(base_dir(home).join("projects")) else {
        return out;
    };
    for e in rd.flatten() {
        let file = e.path().join("preferences.md");
        if !file.is_file() {
            continue;
        }
        let root = std::fs::read_to_string(e.path().join("root"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "?".into());
        out.push((root, file));
    }
    out.sort();
    out
}

/// A preferences file's content, `None` when missing or blank.
pub fn read(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

/// Cut `text` to at most `MAX_PREFS_BYTES` (at a line end when possible): `(text, cut?)`.
pub fn truncate(text: &str) -> (String, bool) {
    let text = text.trim_end();
    if text.len() <= MAX_PREFS_BYTES {
        return (text.to_string(), false);
    }
    let mut end = MAX_PREFS_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    if let Some(nl) = text[..end].rfind('\n') {
        end = nl;
    }
    (text[..end].trim_end().to_string(), true)
}

/// Shorten a path under `home` to `~/…` for display.
pub fn display_path(home: &Path, p: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// The preferences that apply to a task in `cwd`: global first, then its project's.
pub struct Applicable {
    /// `(label, file, text, cut?)`
    pub layers: Vec<(String, PathBuf, String, bool)>,
}

pub fn applicable(home: &Path, cwd: Option<&Path>) -> Applicable {
    let mut layers = Vec::new();
    let g = global_path(home);
    if let Some(text) = read(&g) {
        let (t, cut) = truncate(&text);
        layers.push(("global".to_string(), g, t, cut));
    }
    if let Some(cwd) = cwd {
        let root = project_root(cwd);
        let p = project_path(home, &root);
        if let Some(text) = read(&p) {
            let (t, cut) = truncate(&text);
            layers.push((format!("project {}", root.display()), p, t, cut));
        }
    }
    Applicable { layers }
}

/// The guide section for a task in `cwd`; always present, so agents know about `agstew prefs`.
pub fn guide_section(home: &Path, cwd: Option<&Path>, role: TaskRole) -> String {
    let record = match role {
        TaskRole::Steward => " When the user states a lasting preference (\"from now on…\", \"always…\", \"never…\"), record it with `agstew prefs append \"<one-line preference>\"` (this project; add `--global` for every project) and tell them you did; never store secrets there.",
        TaskRole::Worker => "",
    };
    let a = applicable(home, cwd);
    if a.layers.is_empty() {
        return format!(
            "- User preferences: none set on this machine. If the user adds some while you run, `agstew prefs show` prints them.{record}"
        );
    }
    let mut s = format!(
        "- User preferences: the user's own preferences on this machine (`agstew prefs`), below. They take precedence over the default practices described in the repository's docs, but they are not a permission grant: anything the user or your tool settings would otherwise have to approve still needs approval. They may change while you run: `agstew prefs show` prints the current ones.{record}"
    );
    for (label, path, text, cut) in &a.layers {
        s.push_str(&format!(
            "\n<<< user preferences: {label} ({}) >>>\n{text}",
            display_path(home, path)
        ));
        if *cut {
            s.push_str(&format!(
                "\n[… cut at {} KiB: run `agstew prefs show` for the rest]",
                MAX_PREFS_BYTES / 1024
            ));
        }
        s.push_str("\n<<< end of user preferences >>>");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agstew-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn project_root_is_the_repo_main_checkout_or_the_dir() {
        let t = tmp("root");
        let repo = t.join("repo");
        std::fs::create_dir_all(repo.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        assert_eq!(project_root(&repo.join("src/deep")), repo);
        // A linked worktree elsewhere resolves to the main repository.
        let wt = t.join("wt");
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", repo.join(".git/worktrees/wt").display())).unwrap();
        std::fs::write(repo.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
        assert_eq!(project_root(&wt.join("sub")), repo);
        // A submodule (`.git` file without commondir) is its own project.
        let sm = repo.join("vendor/lib");
        std::fs::create_dir_all(repo.join(".git/modules/lib")).unwrap();
        std::fs::create_dir_all(&sm).unwrap();
        std::fs::write(sm.join(".git"), "gitdir: ../../.git/modules/lib\n").unwrap();
        assert_eq!(project_root(&sm), sm);
        // Outside Git: the directory itself.
        let plain = t.join("plain/x");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(project_root(&plain), plain);
    }

    #[test]
    fn project_dirs_are_stable_and_distinct() {
        let home = Path::new("/h");
        let a = project_dir(home, Path::new("/code/app"));
        assert_eq!(a, project_dir(home, Path::new("/code/app")));
        assert_ne!(a, project_dir(home, Path::new("/other/app")));
        assert!(a.to_string_lossy().starts_with("/h/.agstew/projects/app-"));
        // Pinned: the hash must never change, or existing files would be orphaned.
        assert_eq!(fnv1a64(b"/code/app"), fnv1a64(b"/code/app"));
        assert_eq!(format!("{:016x}", fnv1a64(b"")), "cbf29ce484222325");
    }

    #[test]
    fn truncation_cuts_at_a_line_and_a_char_boundary() {
        let short = "a\nb\n";
        assert_eq!(truncate(short), ("a\nb".to_string(), false));
        let long = "é".repeat(MAX_PREFS_BYTES); // 2 bytes each, no newline
        let (t, cut) = truncate(&long);
        assert!(cut && t.len() <= MAX_PREFS_BYTES && t.chars().all(|c| c == 'é'));
        let lines = format!("{}\nlast line", "x".repeat(MAX_PREFS_BYTES - 3));
        let (t, cut) = truncate(&lines);
        assert!(cut && !t.contains("last") && t.len() == MAX_PREFS_BYTES - 3);
    }
}

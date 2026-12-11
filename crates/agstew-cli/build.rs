//! Computes the version this build reports (`agstew --version`, the TUI's top bar) and passes
//! it as `AGSTEW_BUILD_VERSION`.
//!
//! - Built exactly on a release tag (`vX.Y.Z`), without git, or outside a git checkout (a source
//!   tarball, a shallow CI clone without tags): the `Cargo.toml` version, unchanged. Release
//!   builds therefore report plain `X.Y.Z`.
//! - Any other commit: a SemVer pre-release with build metadata,
//!   `<next>-dev.<commits since the tag>+g<short sha>[.dirty]`, e.g. `git describe` →
//!   `v0.1.5-12-g32d6278` gives `0.1.6-dev.12+g32d6278`. `<next>` is the tag's patch + 1, or the
//!   `Cargo.toml` version when that is higher (a version bump not tagged yet). `.dirty`: tracked
//!   files differ from the commit.
//! - `AGSTEW_BUILD_VERSION` set in the environment overrides all of this.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap();
    println!("cargo:rerun-if-env-changed=AGSTEW_BUILD_VERSION");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    watch_git(&manifest);
    let version = match std::env::var("AGSTEW_BUILD_VERSION") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => dev_version(&manifest, &pkg).unwrap_or(pkg),
    };
    println!("cargo:rustc-env=AGSTEW_BUILD_VERSION={version}");
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        // Never take the index lock or refresh it from a build script.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn parse_semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    let v = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(v)
}

fn dev_version(dir: &Path, pkg: &str) -> Option<String> {
    // Release tags only: `vX.Y.Z` (rehearsal / pre-release tags contain `-`).
    let desc = git(
        dir,
        &["describe", "--tags", "--long", "--abbrev=7", "--match", "v[0-9]*", "--exclude", "*-*"],
    )?;
    // `v0.1.5-12-g32d6278`
    let mut parts = desc.rsplitn(3, '-');
    let sha = parts.next()?.strip_prefix('g')?.to_string();
    let count: u64 = parts.next()?.parse().ok()?;
    let tag = parts.next()?;
    let (ma, mi, pa) = parse_semver(tag)?;
    let dirty = git(dir, &["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    if count == 0 {
        if dirty {
            println!("cargo:warning=building release tag {tag} with uncommitted changes; reporting {pkg}");
        }
        return None;
    }
    let next = (ma, mi, pa + 1).max(parse_semver(pkg).unwrap_or_default());
    Some(format!(
        "{}.{}.{}-dev.{count}+g{sha}{}",
        next.0,
        next.1,
        next.2,
        if dirty { ".dirty" } else { "" }
    ))
}

/// Rebuild when the commit, the tags or the tracked files change.
fn watch_git(dir: &Path) {
    let Some(git_dir) = git(dir, &["rev-parse", "--absolute-git-dir"]) else { return };
    let common = git(dir, &["rev-parse", "--git-common-dir"])
        .map(|c| if Path::new(&c).is_absolute() { PathBuf::from(c) } else { dir.join(c) })
        .unwrap_or_else(|| PathBuf::from(&git_dir));
    let git_dir = PathBuf::from(git_dir);
    for p in [git_dir.join("HEAD"), git_dir.join("index"), common.join("packed-refs"), common.join("refs/tags")] {
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    if let Some(head_ref) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
        let p = common.join(&head_ref);
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    // Edits to tracked sources (`.dirty`): the workspace's crates and manifests.
    if let Some(root) = git(dir, &["rev-parse", "--show-toplevel"]) {
        let root = PathBuf::from(root);
        for p in ["crates", "Cargo.toml", "Cargo.lock"] {
            let p = root.join(p);
            if p.exists() {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
}

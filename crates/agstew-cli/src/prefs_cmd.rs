//! `agstew prefs`: the user's local preference files (`agstew_core::prefs`).
//! Pure file operations: no daemon needed.

use agstew_core::prefs;
use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use std::io::Read;
use std::path::{Path, PathBuf};

pub const PREFS_AFTER_HELP: &str = "\
Preferences are free-form Markdown that agstew adds to the guide of every task it launches \
(Main and subtasks, every agent): the global file first, then the file of the task's project. \
Agents treat them as the user's preferences on this machine: they take precedence over the \
default practices in a repository's docs, but grant no permissions. The files live under \
~/.agstew/ (never in your repository, nothing to gitignore) and are independent of the daemon: \
reload, upgrade and rollback keep them.

  global    ~/.agstew/preferences.md
  project   ~/.agstew/projects/<name>-<hash>/preferences.md

The project is the Git repository root of the directory (a linked worktree, such as one made \
by `agstew spawn --worktree`, belongs to its main repository); outside Git it is the directory \
itself. The directory is the current one, or --dir.

A task reads them when its agent starts; tasks already running are not updated (they can run \
`agstew prefs show`). Each file adds at most 8 KiB to a guide; the rest is cut with a note. Do \
not store secrets (tokens, passwords, keys): agents see the text.

Examples:
  agstew prefs show                                   # what applies here: global + this project
  agstew prefs append \"Run the macOS CI checks on this Mac for my own PRs\"
  agstew prefs append --global \"Answer in Chinese; keep code and identifiers in English\"
  agstew prefs set --project - < prefs.md             # replace from stdin
  agstew prefs edit --global                          # $VISUAL / $EDITOR (default vi)
  agstew prefs path                                   # this project's file
  agstew prefs clear --project                        # delete it (previous text kept in .bak)
  agstew prefs list                                   # every preferences file";

#[derive(Args, Debug, Clone)]
pub struct Scope {
    /// The global file (every project)
    #[arg(long, conflicts_with = "project")]
    global: bool,
    /// The project file (default for path / edit / set / append / clear)
    #[arg(long)]
    project: bool,
    /// Directory whose project is meant (default: the current directory)
    #[arg(long, short = 'C', value_name = "DIR")]
    dir: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum PrefsAction {
    /// Print the preferences that apply here (global, then this project), or one layer
    Show {
        #[command(flatten)]
        scope: Scope,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print the path of the project file (or --global), whether or not it exists
    Path {
        #[command(flatten)]
        scope: Scope,
    },
    /// Open the file in $VISUAL / $EDITOR (default vi), creating it if needed
    Edit {
        #[command(flatten)]
        scope: Scope,
    },
    /// Replace the file's text (`-` reads stdin); the previous text is kept in `.bak`
    Set {
        #[command(flatten)]
        scope: Scope,
        /// New text (Markdown), or `-` for stdin
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Add a preference at the end (a one-line text becomes a `- ` list item)
    Append {
        #[command(flatten)]
        scope: Scope,
        /// Text to add (Markdown), or `-` for stdin
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Delete the file (the previous text is kept in `.bak`)
    Clear {
        #[command(flatten)]
        scope: Scope,
    },
    /// List every preferences file: the global one and each project's
    List,
}

struct Target {
    home: PathBuf,
    path: PathBuf,
    /// `None` for the global file.
    project: Option<PathBuf>,
}

fn home() -> PathBuf {
    agstew_core::agents::submit::default_home_dir()
}

fn base_dir(scope: &Scope) -> Result<PathBuf> {
    match &scope.dir {
        Some(d) => {
            if !d.is_dir() {
                bail!("--dir {}: not a directory", d.display());
            }
            Ok(d.clone())
        }
        None => std::env::current_dir().context("current directory"),
    }
}

fn target(scope: &Scope) -> Result<Target> {
    let home = home();
    if scope.global {
        return Ok(Target { path: prefs::global_path(&home), home, project: None });
    }
    let root = prefs::project_root(&base_dir(scope)?);
    Ok(Target { path: prefs::project_path(&home, &root), home, project: Some(root) })
}

fn label(t: &Target) -> String {
    match &t.project {
        None => "global".into(),
        Some(r) => format!("project {}", r.display()),
    }
}

fn read_text(text: &str) -> Result<String> {
    if text == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).context("reading stdin")?;
        Ok(s)
    } else {
        Ok(text.to_string())
    }
}

fn prepare(t: &Target) -> Result<()> {
    if let Some(parent) = t.path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    if let Some(root) = &t.project {
        prefs::ensure_project_marker(&t.home, root)?;
    }
    Ok(())
}

fn backup(t: &Target) -> Result<()> {
    if t.path.is_file() {
        let bak = t.path.with_extension("md.bak");
        std::fs::copy(&t.path, &bak).with_context(|| format!("writing {}", bak.display()))?;
    }
    Ok(())
}

fn report_written(t: &Target, verb: &str) {
    let len = std::fs::metadata(&t.path).map(|m| m.len() as usize).unwrap_or(0);
    println!("{verb} {} preferences: {} ({len} bytes)", label(t), prefs::display_path(&t.home, &t.path));
    if len > prefs::MAX_PREFS_BYTES {
        eprintln!(
            "warning: {len} bytes is over the {} KiB that agstew adds to a guide; agents will see the first {} KiB and a note to run `agstew prefs show`",
            prefs::MAX_PREFS_BYTES / 1024,
            prefs::MAX_PREFS_BYTES / 1024
        );
    }
}

/// The layers `show` prints: both (global, project) unless one is chosen.
fn layers(scope: &Scope) -> Result<Vec<Target>> {
    if scope.global || scope.project {
        return Ok(vec![target(scope)?]);
    }
    let g = Scope { global: true, project: false, dir: None };
    let p = Scope { global: false, project: true, dir: scope.dir.clone() };
    Ok(vec![target(&g)?, target(&p)?])
}

pub fn run(action: PrefsAction) -> Result<()> {
    match action {
        PrefsAction::Show { scope, json } => {
            let ts = layers(&scope)?;
            if json {
                let items: Vec<serde_json::Value> = ts
                    .iter()
                    .map(|t| {
                        let text = prefs::read(&t.path);
                        let bytes = text.as_ref().map_or(0, String::len);
                        serde_json::json!({
                            "scope": if t.project.is_some() { "project" } else { "global" },
                            "project": t.project.as_ref().map(|p| p.display().to_string()),
                            "path": t.path.display().to_string(),
                            "exists": text.is_some(),
                            "text": text.unwrap_or_default(),
                            "bytes": bytes,
                            "over_limit": bytes > prefs::MAX_PREFS_BYTES,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "layers": items }))?);
                return Ok(());
            }
            for (i, t) in ts.iter().enumerate() {
                if i > 0 {
                    println!();
                }
                let shown = prefs::display_path(&t.home, &t.path);
                match prefs::read(&t.path) {
                    Some(text) => {
                        println!("## {} ({shown})", label(t));
                        println!("{}", text.trim_end());
                        if text.trim_end().len() > prefs::MAX_PREFS_BYTES {
                            println!("[over the {} KiB guide limit: agents see only the beginning]", prefs::MAX_PREFS_BYTES / 1024);
                        }
                    }
                    None => println!("## {} ({shown}): none", label(t)),
                }
            }
        }
        PrefsAction::Path { scope } => println!("{}", target(&scope)?.path.display()),
        PrefsAction::Edit { scope } => {
            let t = target(&scope)?;
            prepare(&t)?;
            if !t.path.exists() {
                std::fs::write(&t.path, "")?;
            }
            let editor = std::env::var("VISUAL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| std::env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| "vi".into());
            // Through the shell, so `EDITOR="code -w"` works.
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{editor} \"$1\""))
                .arg("sh")
                .arg(&t.path)
                .status()
                .with_context(|| format!("starting editor {editor:?}"))?;
            if !status.success() {
                bail!("editor {editor:?} exited with {status}");
            }
            report_written(&t, "saved");
        }
        PrefsAction::Set { scope, text } => {
            let t = target(&scope)?;
            let text = read_text(&text)?;
            prepare(&t)?;
            backup(&t)?;
            let mut body = text.trim_end().to_string();
            body.push('\n');
            std::fs::write(&t.path, body).with_context(|| format!("writing {}", t.path.display()))?;
            report_written(&t, "set");
        }
        PrefsAction::Append { scope, text } => {
            let t = target(&scope)?;
            let text = read_text(&text)?;
            let text = text.trim();
            if text.is_empty() {
                bail!("nothing to append");
            }
            prepare(&t)?;
            let mut body = std::fs::read_to_string(&t.path).unwrap_or_default();
            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }
            body.push_str(&as_item(text));
            body.push('\n');
            std::fs::write(&t.path, body).with_context(|| format!("writing {}", t.path.display()))?;
            report_written(&t, "appended to");
        }
        PrefsAction::Clear { scope } => {
            let t = target(&scope)?;
            if !t.path.exists() {
                println!("no {} preferences ({})", label(&t), prefs::display_path(&t.home, &t.path));
                return Ok(());
            }
            backup(&t)?;
            std::fs::remove_file(&t.path)?;
            println!(
                "cleared {} preferences ({}); previous text in {}",
                label(&t),
                prefs::display_path(&t.home, &t.path),
                prefs::display_path(&t.home, &t.path.with_extension("md.bak"))
            );
        }
        PrefsAction::List => {
            let home = home();
            let g = prefs::global_path(&home);
            let mark = |p: &Path| if prefs::read(p).is_some() { "" } else { "  (empty)" };
            if g.is_file() {
                println!("global\t{}{}", prefs::display_path(&home, &g), mark(&g));
            }
            for (root, file) in prefs::list_projects(&home) {
                println!("project {root}\t{}{}", prefs::display_path(&home, &file), mark(&file));
            }
        }
    }
    Ok(())
}

/// A one-line preference becomes a list item; anything else is added as written.
fn as_item(text: &str) -> String {
    let list_like = text.starts_with(['-', '*', '#', '>'])
        || text.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    if text.contains('\n') || list_like {
        text.to_string()
    } else {
        format!("- {text}")
    }
}

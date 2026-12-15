//! `agstew plugin …` (installed plugins, `agstew_core::plugins`) and `agstew <plugin command>`.
//! File operations; a running daemon is told to rescan (`ReloadPlugins`) when one answers.

use agstew_core::agents::submit::default_home_dir;
use agstew_core::plugins::{self, Plugin, Registry};
use agstew_proto::{RpcRequest, RpcResponse, PLUGIN_API_VERSION};
use agstew_server::UdsClient;
use anyhow::{bail, Result};
use clap::Subcommand;
use std::path::{Path, PathBuf};

pub const PLUGIN_AFTER_HELP: &str = "\
A plugin is a directory ~/.agstew/plugins/<name>/ holding a plugin.toml manifest and, optionally, \
helper programs it names (run on demand, one call at a time, like git subcommands; never a \
resident process or a library). The manifest only declares which of agstew's fixed mount points \
it uses:

  [[screen.match]]  a regex over the visible text of panes; action `image` draws a picture in the
                    placeholder rows under the hit (optional `transform` helper -> PNG)
  [[guide]]         text added to the guide agents get (filter: roles, agents)
  [[command]]       `agstew <name> ...` runs a helper with the remaining arguments

Unknown mount points or actions are ignored and shown by `list`. `api` must be the plugin API of \
this agstew (currently 1), otherwise the plugin is not loaded.

Installed plugins start disabled. `enable` prints everything the plugin declares, including the \
helpers it will run: plugins run as you, without a sandbox; enable only what you trust. After a \
change the running daemon (if any) rescans the plugins; attached TUIs follow within a second, and \
agents get the new guide text when they start.

Examples:
  agstew plugin install ./target/plugins/inline-image     # copy a local plugin directory
  agstew plugin enable inline-image
  agstew plugin list
  agstew plugin disable inline-image
  agstew plugin remove inline-image

See docs/plugins.md for the manifest format.";

#[derive(Subcommand, Debug)]
pub enum PluginAction {
    /// List installed plugins: version, enabled, problems, and what each declares
    List {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Copy a local plugin directory (with plugin.toml and its built helpers) into ~/.agstew/plugins
    Install {
        /// The plugin directory
        dir: PathBuf,
        /// Also enable it (prints its declarations)
        #[arg(long)]
        enable: bool,
    },
    /// Enable an installed plugin (prints what it declares and which helpers it runs)
    Enable { name: String },
    /// Disable a plugin (it stays installed)
    Disable { name: String },
    /// Delete an installed plugin and its cache
    Remove { name: String },
}

fn print_declarations(p: &Plugin) {
    let decl = p.declarations();
    if decl.is_empty() {
        println!("  (declares nothing this agstew uses)");
    }
    for d in decl {
        println!("  {d}");
    }
    for w in &p.warnings {
        println!("  ! {w}");
    }
}

/// Ask a running daemon to rescan; silent when none answers.
async fn reload_daemon(socket: &Path) {
    if !socket.exists() {
        return;
    }
    let Ok(mut client) = UdsClient::connect(socket).await else { return };
    if let Ok(RpcResponse::Plugins { problems, .. }) = client.request(&RpcRequest::ReloadPlugins).await {
        for p in problems {
            eprintln!("daemon: {p}");
        }
    }
}

pub async fn run(action: PluginAction, socket: &Path) -> Result<()> {
    let home = default_home_dir();
    match action {
        PluginAction::List { json } => {
            let reg = Registry::load(&home);
            if json {
                let list: Vec<_> = reg
                    .plugins
                    .iter()
                    .map(|p| {
                        serde_json::json!({
                            "name": p.name,
                            "version": p.version,
                            "description": p.description,
                            "api": p.api,
                            "enabled": p.enabled,
                            "dir": p.dir,
                            "error": p.error,
                            "warnings": p.warnings,
                            "declarations": p.declarations(),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            if reg.plugins.is_empty() {
                println!(
                    "No plugins installed in {} (plugin api {PLUGIN_API_VERSION}). Install one with `agstew plugin install <dir>`.",
                    plugins::plugins_dir(&home).display()
                );
                return Ok(());
            }
            for p in &reg.plugins {
                let state = match (&p.error, p.enabled) {
                    (Some(_), _) => "not loadable",
                    (None, true) => "enabled",
                    (None, false) => "disabled",
                };
                println!(
                    "{} {} [{state}]{}",
                    p.name,
                    if p.version.is_empty() { "-" } else { &p.version },
                    if p.description.is_empty() { String::new() } else { format!(" {}", p.description) }
                );
                if let Some(e) = &p.error {
                    println!("  ! {e}");
                }
                print_declarations(p);
            }
        }
        PluginAction::Install { dir, enable } => {
            let p = plugins::install(&home, &dir)?;
            println!("Installed {} {} into {}", p.name, p.version, p.dir.display());
            if enable || p.enabled {
                let p = plugins::set_enabled(&home, &p.name, true)?;
                println!("Enabled. It declares (helpers run as you, without a sandbox):");
                print_declarations(&p);
            } else {
                println!("It declares:");
                print_declarations(&p);
                println!("Disabled until you run `agstew plugin enable {}`.", p.name);
            }
            reload_daemon(socket).await;
        }
        PluginAction::Enable { name } => {
            let p = plugins::set_enabled(&home, &name, true)?;
            println!("Enabled {name}. It declares (helpers run as you, without a sandbox):");
            print_declarations(&p);
            reload_daemon(socket).await;
        }
        PluginAction::Disable { name } => {
            plugins::set_enabled(&home, &name, false)?;
            println!("Disabled {name}.");
            reload_daemon(socket).await;
        }
        PluginAction::Remove { name } => {
            plugins::remove(&home, &name)?;
            println!("Removed {name}.");
            reload_daemon(socket).await;
        }
    }
    Ok(())
}

/// `agstew <name> …` for a `[[command]]` of an enabled plugin: run its helper with the
/// remaining arguments (stdio inherited) and exit with its status.
pub fn run_external(args: Vec<String>) -> Result<()> {
    let Some((name, rest)) = args.split_first() else { bail!("missing subcommand") };
    let home = default_home_dir();
    let reg = Registry::load(&home);
    let Some((plugin, cmd)) = reg.command(name) else {
        let hint = reg
            .plugins
            .iter()
            .find(|p| p.commands.iter().any(|c| &c.name == name))
            .map(|p| format!(" (plugin `{}` declares it but is not enabled: `agstew plugin enable {}`)", p.name, p.name))
            .unwrap_or_default();
        bail!("unrecognized subcommand '{name}'{hint}; see `agstew --help` and `agstew plugin list`");
    };
    let status = std::process::Command::new(&cmd.exec)
        .args(&cmd.args)
        .args(rest)
        .env("AGSTEW_PLUGIN_NAME", &plugin.name)
        .env("AGSTEW_PLUGIN_DIR", &plugin.dir)
        .env("AGSTEW_PLUGIN_CACHE", plugins::cache_dir(&home, &plugin.name))
        .status()
        .map_err(|e| anyhow::anyhow!("cannot run {}: {e}", cmd.exec.display()))?;
    std::process::exit(status.code().unwrap_or(1));
}

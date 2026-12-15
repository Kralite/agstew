//! Plugins: optional add-ons installed under `~/.agstew/plugins/<name>/` (see `docs/plugins.md`).
//!
//! A plugin is a directory with a `plugin.toml` manifest and, optionally, helper executables it
//! names. It is neither a resident process nor a dynamic library: agstew defines fixed *mount
//! points* and *actions* in code, and a manifest only declares which mount point it uses, when
//! it fires and which helper (run once, then it exits) handles it. Unknown mount points and
//! actions are ignored and reported by `agstew plugin list`.
//!
//! Mount points (plugin API 1):
//! - `[[screen.match]]`: a regex over the visible text of each pane; action `image` draws a
//!   picture in the placeholder rows under the hit (TUI), optionally through a `transform`
//!   helper that turns the file into a PNG.
//! - `[[guide]]`: text appended to the guide injected into agents, filtered by role / agent.
//! - `[[command]]`: `agstew <name> …` runs a helper with the remaining arguments.
//!
//! Which plugins are enabled is kept in `~/.agstew/plugins/enabled.json` (installed plugins
//! start disabled). The daemon loads the registry when it starts and on `ReloadPlugins`; the
//! guide and `agstew <command>` read it when they run.

use agstew_proto::{parse_bg, parse_when, ScreenMatchRule, TaskRole, TransformSpec, PLUGIN_API_VERSION};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "plugin.toml";
const ENABLED_FILE: &str = "enabled.json";
/// Default helper timeout of a `transform`.
pub const DEFAULT_TRANSFORM_TIMEOUT_MS: u64 = 10_000;
/// Longest guide fragment taken from one plugin declaration.
const MAX_GUIDE_BYTES: usize = 4096;

/// Built-in actions of `[[screen.match]]`.
pub const SCREEN_MATCH_ACTIONS: &[&str] = &["image"];

/// `~/.agstew/plugins`.
pub fn plugins_dir(home: &Path) -> PathBuf {
    home.join(".agstew").join("plugins")
}

/// `~/.agstew/cache/plugins/<name>`: where a plugin's helpers may write.
pub fn cache_dir(home: &Path, name: &str) -> PathBuf {
    home.join(".agstew").join("cache").join("plugins").join(name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideDecl {
    /// Empty: every role.
    pub roles: Vec<TaskRole>,
    /// Agent adapter ids (`claude`, `codex`, …); empty: every agent.
    pub agents: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDecl {
    pub name: String,
    pub exec: PathBuf,
    pub args: Vec<String>,
    pub about: String,
}

/// One plugin found under `~/.agstew/plugins`.
#[derive(Debug, Clone)]
pub struct Plugin {
    pub name: String,
    pub dir: PathBuf,
    pub version: String,
    pub description: String,
    pub api: u32,
    pub enabled: bool,
    /// Why it cannot be loaded (bad manifest, unsupported `api`): nothing of it is used.
    pub error: Option<String>,
    /// Declarations that were ignored, with the reason.
    pub warnings: Vec<String>,
    pub screen_match: Vec<ScreenMatchRule>,
    pub guide: Vec<GuideDecl>,
    pub commands: Vec<CommandDecl>,
}

impl Plugin {
    /// Loaded and usable (enabled, manifest valid).
    pub fn active(&self) -> bool {
        self.enabled && self.error.is_none()
    }

    /// Human-readable list of everything the plugin declares (shown when it is enabled).
    pub fn declarations(&self) -> Vec<String> {
        let mut out = Vec::new();
        for r in &self.screen_match {
            out.push(format!("screen.match  /{}/ -> {} (path {}, rows {})", r.regex, r.action, r.path, r.rows));
            if let Some(h) = &r.hide_above {
                out.push(format!("  hide_above  a row `{h}` right above the marker"));
            }
            if let Some(b) = &r.bg {
                out.push(format!("  bg          {b} (empty: the picture's own transparency)"));
            }
            if let Some(t) = &r.transform {
                out.push(format!(
                    "  transform   runs {}{} when {} (timeout {} ms)",
                    t.exec,
                    if t.args.is_empty() { String::new() } else { format!(" {}", t.args.join(" ")) },
                    t.when.as_deref().unwrap_or("always"),
                    t.timeout_ms
                ));
            }
        }
        for g in &self.guide {
            let roles = if g.roles.is_empty() {
                "all roles".to_string()
            } else {
                g.roles.iter().map(|r| role_name(*r)).collect::<Vec<_>>().join(",")
            };
            let agents = if g.agents.is_empty() { "all agents".to_string() } else { g.agents.join(",") };
            out.push(format!("guide         {} chars for {roles} / {agents}", g.text.chars().count()));
        }
        for c in &self.commands {
            out.push(format!(
                "command       agstew {} … runs {}{}",
                c.name,
                c.exec.display(),
                if c.args.is_empty() { String::new() } else { format!(" {}", c.args.join(" ")) }
            ));
        }
        out
    }
}

fn role_name(r: TaskRole) -> &'static str {
    match r {
        TaskRole::Steward => "steward",
        TaskRole::Worker => "worker",
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct EnabledState {
    #[serde(default)]
    enabled: BTreeSet<String>,
}

fn read_enabled(home: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(plugins_dir(home).join(ENABLED_FILE))
        .ok()
        .and_then(|s| serde_json::from_str::<EnabledState>(&s).ok())
        .map(|s| s.enabled)
        .unwrap_or_default()
}

fn write_enabled(home: &Path, enabled: BTreeSet<String>) -> Result<()> {
    let dir = plugins_dir(home);
    std::fs::create_dir_all(&dir)?;
    let body = serde_json::to_string_pretty(&EnabledState { enabled })?;
    std::fs::write(dir.join(ENABLED_FILE), body + "\n")?;
    Ok(())
}

/// Valid plugin / command name: lowercase letters, digits, `-` and `_`, starting with a letter.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Every installed plugin, sorted by name.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    pub plugins: Vec<Plugin>,
}

impl Registry {
    /// Scan `~/.agstew/plugins` (missing: no plugins).
    pub fn load(home: &Path) -> Self {
        let dir = plugins_dir(home);
        let enabled = read_enabled(home);
        let mut plugins = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let path = e.path();
                if !path.is_dir() {
                    continue;
                }
                let dir_name = e.file_name().to_string_lossy().to_string();
                if dir_name.starts_with('.') {
                    continue;
                }
                let is_on = enabled.contains(&dir_name);
                plugins.push(parse_plugin_dir(home, &path, &dir_name, is_on));
            }
        }
        plugins.sort_by(|a, b| a.name.cmp(&b.name));
        Self { plugins }
    }

    pub fn get(&self, name: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.name == name)
    }

    pub fn active(&self) -> impl Iterator<Item = &Plugin> {
        self.plugins.iter().filter(|p| p.active())
    }

    /// `screen.match` rules of the enabled plugins.
    pub fn screen_match(&self) -> Vec<ScreenMatchRule> {
        self.active().flat_map(|p| p.screen_match.iter().cloned()).collect()
    }

    /// One line per enabled plugin that cannot load, or per declaration ignored.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in self.plugins.iter().filter(|p| p.enabled) {
            if let Some(e) = &p.error {
                out.push(format!("{}: not loaded: {e}", p.name));
            }
            for w in &p.warnings {
                out.push(format!("{}: {w}", p.name));
            }
        }
        out
    }

    /// The `agstew <name>` command of an enabled plugin.
    pub fn command(&self, name: &str) -> Option<(&Plugin, &CommandDecl)> {
        self.active()
            .flat_map(|p| p.commands.iter().map(move |c| (p, c)))
            .find(|(_, c)| c.name == name)
    }

    /// Guide fragments of the enabled plugins that apply to `role` / `agent`, as one section
    /// (empty when none).
    pub fn guide_section(&self, role: TaskRole, agent: Option<&str>) -> String {
        let mut s = String::new();
        for p in self.active() {
            for g in &p.guide {
                if !g.roles.is_empty() && !g.roles.contains(&role) {
                    continue;
                }
                if !g.agents.is_empty() && !agent.is_some_and(|a| g.agents.iter().any(|x| x == a)) {
                    continue;
                }
                s.push_str(&format!(
                    "\n<<< plugin {} (installed by the user, `agstew plugin list`) >>>\n{}\n<<< end of plugin {} >>>",
                    p.name,
                    g.text.trim_end(),
                    p.name
                ));
            }
        }
        s
    }
}

/// Built-in subcommand names a plugin `[[command]]` may not take.
pub const RESERVED_COMMANDS: &[&str] = &[
    "tui", "start", "stop", "restart", "reload", "resume", "group", "prefs", "notify", "spawn", "card",
    "update", "report", "watch", "wait", "screenshot", "status", "show", "inbox", "logs", "reply", "send",
    "pin", "unpin", "layout", "kill", "install", "agents", "context", "help", "plugin", "daemon", "shim",
    "hook", "version",
];

fn parse_plugin_dir(home: &Path, dir: &Path, dir_name: &str, enabled: bool) -> Plugin {
    let mut p = Plugin {
        name: dir_name.to_string(),
        dir: dir.to_path_buf(),
        version: String::new(),
        description: String::new(),
        api: 0,
        enabled,
        error: None,
        warnings: Vec::new(),
        screen_match: Vec::new(),
        guide: Vec::new(),
        commands: Vec::new(),
    };
    let text = match std::fs::read_to_string(dir.join(MANIFEST)) {
        Ok(t) => t,
        Err(e) => {
            p.error = Some(format!("cannot read {MANIFEST}: {e}"));
            return p;
        }
    };
    if let Err(e) = parse_manifest(home, &text, &mut p) {
        p.error = Some(format!("{e:#}"));
        p.screen_match.clear();
        p.guide.clear();
        p.commands.clear();
    }
    p
}

fn str_field(t: &toml::Table, key: &str) -> Result<Option<String>> {
    match t.get(key) {
        None => Ok(None),
        Some(toml::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("`{key}` must be a string"),
    }
}

fn str_list(t: &toml::Table, key: &str) -> Result<Vec<String>> {
    match t.get(key) {
        None => Ok(Vec::new()),
        Some(toml::Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_string).ok_or_else(|| anyhow!("`{key}` must list strings")))
            .collect(),
        Some(_) => bail!("`{key}` must be an array of strings"),
    }
}

fn table_list<'a>(v: &'a toml::Value, what: &str) -> Result<Vec<&'a toml::Table>> {
    match v {
        toml::Value::Array(a) => a
            .iter()
            .map(|x| x.as_table().ok_or_else(|| anyhow!("[[{what}]] entries must be tables")))
            .collect(),
        toml::Value::Table(t) => Ok(vec![t]),
        _ => bail!("`{what}` must be [[{what}]] tables"),
    }
}

/// A helper path from the manifest: relative to the plugin directory, which it may not leave.
fn helper_path(dir: &Path, exec: &str) -> Result<PathBuf> {
    let rel = Path::new(exec);
    if rel.is_absolute() || rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        bail!("helper `{exec}` must be a path inside the plugin directory");
    }
    Ok(dir.join(rel))
}

/// Check one `[[screen.match]]` entry. `Err`: the entry is ignored (reported as a warning).
fn parse_screen_match(home: &Path, p: &Plugin, t: &toml::Table) -> Result<ScreenMatchRule> {
    let regex = str_field(t, "regex")?.ok_or_else(|| anyhow!("`regex` is required"))?;
    regex_lite::Regex::new(&regex).map_err(|e| anyhow!("bad regex /{regex}/: {e}"))?;
    let action = str_field(t, "action")?.ok_or_else(|| anyhow!("`action` is required"))?;
    if !SCREEN_MATCH_ACTIONS.contains(&action.as_str()) {
        bail!("unknown action `{action}` (this agstew knows: {})", SCREEN_MATCH_ACTIONS.join(", "));
    }
    let path = str_field(t, "path")?.unwrap_or_else(|| "$1".to_string());
    let rows = str_field(t, "rows")?.unwrap_or_else(|| "$2".to_string());
    let transform = match t.get("transform") {
        None => None,
        Some(toml::Value::Table(tt)) => {
            let exec = str_field(tt, "exec")?.ok_or_else(|| anyhow!("transform needs `exec`"))?;
            let exec = helper_path(&p.dir, &exec)?;
            let when = str_field(tt, "when")?;
            if let Some(w) = &when {
                parse_when(w).map_err(|e| anyhow!(e))?;
            }
            let timeout_ms = match tt.get("timeout_ms") {
                None => DEFAULT_TRANSFORM_TIMEOUT_MS,
                Some(toml::Value::Integer(n)) if *n > 0 => *n as u64,
                Some(_) => bail!("transform `timeout_ms` must be a positive integer"),
            };
            Some(TransformSpec {
                exec: exec.to_string_lossy().to_string(),
                args: str_list(tt, "args")?,
                when,
                timeout_ms,
                cache_dir: cache_dir(home, &p.name).to_string_lossy().to_string(),
            })
        }
        Some(_) => bail!("`transform` must be a table: transform = {{ exec = \"bin/…\", when = \"…\" }}"),
    };
    let hide_above = str_field(t, "hide_above")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let bg = str_field(t, "bg")?.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if let Some(b) = &bg {
        // A literal colour is checked now; a template (`$3`) when a marker matches.
        if !b.contains('$') {
            parse_bg(b).map_err(|e| anyhow!(e))?;
        }
    }
    Ok(ScreenMatchRule { plugin: p.name.clone(), regex, action, path, rows, transform, hide_above, bg })
}

fn parse_guide(t: &toml::Table, dir: &Path) -> Result<GuideDecl> {
    let text = match (str_field(t, "text")?, str_field(t, "file")?) {
        (Some(t), None) => t,
        (None, Some(f)) => {
            let path = helper_path(dir, &f)?;
            std::fs::read_to_string(&path).with_context(|| format!("cannot read guide file {f}"))?
        }
        _ => bail!("give exactly one of `text` or `file`"),
    };
    if text.len() > MAX_GUIDE_BYTES {
        bail!("guide text is longer than {MAX_GUIDE_BYTES} bytes");
    }
    let roles = str_list(t, "roles")?
        .iter()
        .map(|r| match r.as_str() {
            "steward" => Ok(TaskRole::Steward),
            "worker" => Ok(TaskRole::Worker),
            other => bail!("unknown role `{other}` (steward, worker)"),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(GuideDecl { roles, agents: str_list(t, "agents")?, text })
}

fn parse_command(t: &toml::Table, dir: &Path) -> Result<CommandDecl> {
    let name = str_field(t, "name")?.ok_or_else(|| anyhow!("`name` is required"))?;
    if !valid_name(&name) {
        bail!("bad command name `{name}`");
    }
    if RESERVED_COMMANDS.contains(&name.as_str()) {
        bail!("`{name}` is a built-in agstew command");
    }
    let exec = str_field(t, "exec")?.ok_or_else(|| anyhow!("`exec` is required"))?;
    Ok(CommandDecl {
        name,
        exec: helper_path(dir, &exec)?,
        args: str_list(t, "args")?,
        about: str_field(t, "about")?.unwrap_or_default(),
    })
}

/// Parse a manifest into `p`. `Err`: the whole plugin is refused (bad TOML, wrong `api`,
/// name mismatch). A bad declaration only adds a warning.
fn parse_manifest(home: &Path, text: &str, p: &mut Plugin) -> Result<()> {
    let table: toml::Table = text.parse().map_err(|e| anyhow!("invalid {MANIFEST}: {e}"))?;
    let api = match table.get("api") {
        Some(toml::Value::Integer(n)) if *n >= 0 => *n as u32,
        Some(_) => bail!("`api` must be a positive integer"),
        None => bail!("`api` is missing (this agstew implements plugin api {PLUGIN_API_VERSION})"),
    };
    p.api = api;
    if api != PLUGIN_API_VERSION {
        bail!(
            "plugin api {api} is not supported: this agstew implements plugin api {PLUGIN_API_VERSION}{}",
            if api > PLUGIN_API_VERSION { " (update agstew)" } else { " (update the plugin)" }
        );
    }
    let name = str_field(&table, "name")?.ok_or_else(|| anyhow!("`name` is missing"))?;
    if name != p.name {
        bail!("manifest name `{name}` differs from its directory `{}`", p.name);
    }
    p.version = str_field(&table, "version")?.unwrap_or_default();
    p.description = str_field(&table, "description")?.unwrap_or_default();
    let dir = p.dir.clone();
    for (key, value) in &table {
        match key.as_str() {
            "name" | "version" | "api" | "description" => {}
            "screen" => {
                let Some(st) = value.as_table() else {
                    p.warnings.push("`screen` must hold [[screen.match]] tables".into());
                    continue;
                };
                for (sub, v) in st {
                    if sub != "match" {
                        p.warnings.push(format!("unknown mount point `screen.{sub}`: ignored"));
                        continue;
                    }
                    match table_list(v, "screen.match") {
                        Ok(list) => {
                            for (i, t) in list.into_iter().enumerate() {
                                match parse_screen_match(home, p, t) {
                                    Ok(r) => p.screen_match.push(r),
                                    Err(e) => p.warnings.push(format!("screen.match #{}: ignored: {e:#}", i + 1)),
                                }
                            }
                        }
                        Err(e) => p.warnings.push(format!("{e:#}")),
                    }
                }
            }
            "guide" => match table_list(value, "guide") {
                Ok(list) => {
                    for (i, t) in list.into_iter().enumerate() {
                        match parse_guide(t, &dir) {
                            Ok(g) => p.guide.push(g),
                            Err(e) => p.warnings.push(format!("guide #{}: ignored: {e:#}", i + 1)),
                        }
                    }
                }
                Err(e) => p.warnings.push(format!("{e:#}")),
            },
            "command" => match table_list(value, "command") {
                Ok(list) => {
                    for (i, t) in list.into_iter().enumerate() {
                        match parse_command(t, &dir) {
                            Ok(c) => p.commands.push(c),
                            Err(e) => p.warnings.push(format!("command #{}: ignored: {e:#}", i + 1)),
                        }
                    }
                }
                Err(e) => p.warnings.push(format!("{e:#}")),
            },
            other => p.warnings.push(format!("unknown mount point `{other}`: ignored")),
        }
    }
    Ok(())
}

/// Read a plugin directory that is not installed yet (for `install`).
pub fn inspect_dir(home: &Path, dir: &Path) -> Result<Plugin> {
    let text = std::fs::read_to_string(dir.join(MANIFEST))
        .with_context(|| format!("{} has no {MANIFEST}", dir.display()))?;
    let table: toml::Table = text.parse().map_err(|e| anyhow!("invalid {MANIFEST}: {e}"))?;
    let name = str_field(&table, "name")?.ok_or_else(|| anyhow!("{MANIFEST}: `name` is missing"))?;
    if !valid_name(&name) {
        bail!("bad plugin name `{name}` (lowercase letters, digits, - and _)");
    }
    let p = parse_plugin_dir(home, dir, &name, false);
    if let Some(e) = &p.error {
        bail!("{name}: {e}");
    }
    Ok(p)
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let ty = e.file_type()?;
        let dest = to.join(e.file_name());
        if ty.is_dir() {
            copy_dir(&e.path(), &dest)?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), &dest)
                .with_context(|| format!("cannot copy {}", e.path().display()))?;
        } else if ty.is_symlink() {
            // Copy what the link points to (a helper built elsewhere and linked in).
            let target = std::fs::canonicalize(e.path())?;
            if target.is_file() {
                std::fs::copy(&target, &dest)?;
            }
        }
    }
    Ok(())
}

/// Install (copy) the plugin in `src` into `~/.agstew/plugins/<name>`, replacing an older copy
/// (its enabled state is kept). Every helper it declares must exist and be executable.
pub fn install(home: &Path, src: &Path) -> Result<Plugin> {
    let src = std::fs::canonicalize(src).with_context(|| format!("cannot read {}", src.display()))?;
    let found = inspect_dir(home, &src)?;
    let mut helpers: Vec<PathBuf> = found.commands.iter().map(|c| c.exec.clone()).collect();
    helpers.extend(found.screen_match.iter().filter_map(|r| r.transform.as_ref()).map(|t| PathBuf::from(&t.exec)));
    for h in &helpers {
        let meta = std::fs::metadata(h).with_context(|| format!("helper {} is missing (build the plugin first)", h.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                bail!("helper {} is not executable", h.display());
            }
        }
        #[cfg(not(unix))]
        let _ = meta;
    }
    let dest = plugins_dir(home).join(&found.name);
    if dest == src {
        bail!("{} is already the installed copy", src.display());
    }
    let staging = plugins_dir(home).join(format!(".{}.installing", found.name));
    let _ = std::fs::remove_dir_all(&staging);
    copy_dir(&src, &staging)?;
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&staging, &dest)?;
    let enabled = read_enabled(home).contains(&found.name);
    Ok(parse_plugin_dir(home, &dest, &found.name, enabled))
}

/// Delete an installed plugin (and its enabled mark and cache).
pub fn remove(home: &Path, name: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("bad plugin name `{name}`");
    }
    let dir = plugins_dir(home).join(name);
    if !dir.is_dir() {
        bail!("plugin `{name}` is not installed");
    }
    std::fs::remove_dir_all(&dir)?;
    let _ = std::fs::remove_dir_all(cache_dir(home, name));
    let mut e = read_enabled(home);
    if e.remove(name) {
        write_enabled(home, e)?;
    }
    Ok(())
}

/// Enable or disable an installed plugin. Enabling a plugin that cannot load is refused.
pub fn set_enabled(home: &Path, name: &str, on: bool) -> Result<Plugin> {
    let reg = Registry::load(home);
    let p = reg.get(name).ok_or_else(|| anyhow!("plugin `{name}` is not installed (`agstew plugin list`)"))?;
    if on {
        if let Some(e) = &p.error {
            bail!("plugin `{name}` cannot be enabled: {e}");
        }
    }
    let mut e = read_enabled(home);
    if on {
        e.insert(name.to_string());
    } else {
        e.remove(name);
    }
    write_enabled(home, e)?;
    let mut p = p.clone();
    p.enabled = on;
    Ok(p)
}

/// The guide section of the enabled plugins for a task (empty when none applies).
pub fn guide_section(home: &Path, role: TaskRole, agent: Option<&str>) -> String {
    Registry::load(home).guide_section(role, agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agstew-plugins-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn write_plugin(dir: &Path, manifest: &str, helper: Option<&str>) {
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join(MANIFEST), manifest).unwrap();
        if let Some(h) = helper {
            let p = dir.join(h);
            std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
    }

    const GOOD: &str = r#"
name = "demo"
version = "0.1.0"
api = 1
description = "test plugin"

[[screen.match]]
regex = '⟪agstew:img\s*(\S+)\s+rows=(\d+)⟫'
action = "image"
path = "$1"
rows = "$2"
transform = { exec = "bin/helper", args = ["transform"], when = "ext != png" }
hide_above = " agstew-img "
bg = "$3"

[[screen.match]]
regex = 'y'
action = "image"
bg = "pink"

[[screen.match]]
regex = 'x'
action = "explode"

[[guide]]
roles = ["worker"]
agents = ["claude"]
text = "Use markers."

[[command]]
name = "demo"
exec = "bin/helper"

[[command]]
name = "status"
exec = "bin/helper"

[[toolbar.button]]
label = "x"
"#;

    #[test]
    fn manifest_parses_known_mounts_and_reports_unknown_ones() {
        let home = tmp_home("parse");
        let src = home.join("src");
        write_plugin(&src, GOOD, Some("bin/helper"));
        let p = install(&home, &src).unwrap();
        assert!(p.error.is_none(), "{:?}", p.error);
        assert!(!p.enabled, "installed plugins start disabled");
        assert_eq!(p.screen_match.len(), 1);
        let t = p.screen_match[0].transform.as_ref().unwrap();
        assert!(t.exec.ends_with(".agstew/plugins/demo/bin/helper"), "{}", t.exec);
        assert_eq!(t.args, vec!["transform"]);
        assert_eq!(t.timeout_ms, DEFAULT_TRANSFORM_TIMEOUT_MS);
        assert_eq!(p.screen_match[0].hide_above.as_deref(), Some("agstew-img"));
        assert_eq!(p.screen_match[0].bg.as_deref(), Some("$3"));
        assert_eq!(p.guide.len(), 1);
        assert_eq!(p.commands.len(), 1);
        let w = p.warnings.join("\n");
        assert!(w.contains("unknown action `explode`"), "{w}");
        assert!(w.contains("bg must be"), "{w}");
        assert!(w.contains("`status` is a built-in"), "{w}");
        assert!(w.contains("unknown mount point `toolbar`"), "{w}");
        // Disabled: nothing is used.
        let reg = Registry::load(&home);
        assert!(reg.screen_match().is_empty());
        assert!(reg.guide_section(TaskRole::Worker, Some("claude")).is_empty());
        assert!(reg.command("demo").is_none());
        // Enabled: rules, guide (filtered by role and agent) and command.
        set_enabled(&home, "demo", true).unwrap();
        let reg = Registry::load(&home);
        assert_eq!(reg.screen_match().len(), 1);
        let g = reg.guide_section(TaskRole::Worker, Some("claude"));
        assert!(g.contains("Use markers.") && g.contains("plugin demo"), "{g}");
        assert!(reg.guide_section(TaskRole::Steward, Some("claude")).is_empty());
        assert!(reg.guide_section(TaskRole::Worker, Some("codex")).is_empty());
        assert!(reg.command("demo").is_some());
        set_enabled(&home, "demo", false).unwrap();
        assert!(Registry::load(&home).screen_match().is_empty());
        remove(&home, "demo").unwrap();
        assert!(Registry::load(&home).plugins.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn incompatible_api_is_refused() {
        let home = tmp_home("api");
        let src = home.join("src");
        write_plugin(&src, "name = \"future\"\napi = 2\n", None);
        let err = install(&home, &src).unwrap_err().to_string();
        assert!(err.contains("plugin api 2 is not supported") && err.contains("update agstew"), "{err}");
        // A copy placed by hand is listed with the reason and cannot be enabled.
        let dest = plugins_dir(&home).join("future");
        write_plugin(&dest, "name = \"future\"\napi = 2\n", None);
        let reg = Registry::load(&home);
        assert!(reg.get("future").unwrap().error.as_deref().unwrap().contains("api 2"));
        assert!(set_enabled(&home, "future", true).is_err());
        write_plugin(&dest, "name = \"future\"\n", None);
        assert!(Registry::load(&home).get("future").unwrap().error.as_deref().unwrap().contains("`api` is missing"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn install_requires_helpers_inside_the_plugin() {
        let home = tmp_home("helpers");
        let src = home.join("src");
        write_plugin(&src, "name = \"p\"\napi = 1\n[[command]]\nname = \"p\"\nexec = \"bin/missing\"\n", None);
        assert!(install(&home, &src).unwrap_err().to_string().contains("missing"));
        write_plugin(&src, "name = \"p\"\napi = 1\n[[command]]\nname = \"p\"\nexec = \"../escape\"\n", None);
        let p = install(&home, &src).unwrap();
        assert!(p.commands.is_empty());
        assert!(p.warnings[0].contains("inside the plugin directory"), "{:?}", p.warnings);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn when_conditions() {
        use agstew_proto::transform_applies;
        assert!(transform_applies(Some("ext != png"), "svg"));
        assert!(!transform_applies(Some("ext != png"), "PNG"));
        assert!(transform_applies(Some("ext in [svg, svgz]"), "svgz"));
        assert!(!transform_applies(Some("ext not in [png, jpg, jpeg]"), "jpg"));
        assert!(transform_applies(None, "png"));
        assert!(!transform_applies(Some("size > 3"), "svg"));
        assert!(parse_when("ext ~ png").is_err());
    }
}

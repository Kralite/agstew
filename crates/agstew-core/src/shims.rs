use crate::agents::{
    agy::AgyAdapter, generic_coordination_guide, AgentRegistry, ShimExecPlan, TaskSessionEnv,
};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const ENV_SHIM_GUARD_PREFIX: &str = "AGSTEW_SHIM_INJECTED_";

/// A path to the agstew binary that stays valid across package-manager upgrades: a Homebrew
/// install runs from `<prefix>/Cellar/agstew/<version>/bin/agstew`, which `brew upgrade`
/// removes, so use the stable `<prefix>/bin/agstew` link instead. Other paths are returned as is.
pub fn stable_agstew_exe(exe: &Path) -> PathBuf {
    let real = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    let mut prefix = PathBuf::new();
    for comp in real.components() {
        if comp.as_os_str() == "Cellar" {
            let link = prefix.join("bin").join(real.file_name().unwrap_or_default());
            if link.exists() {
                return link;
            }
            break;
        }
        prefix.push(comp);
    }
    exe.to_path_buf()
}

/// Materialize lightweight executable wrapper scripts inside `<runtime_dir>/shims`
/// for every registered `AgentAdapter` (built-in `claude`, `agy`, `codex`, `opencode`
/// plus any custom declarative adapters in `~/.agstew/agents/*.json`).
pub fn ensure_shim_dir(
    runtime_dir: &Path,
    agstew_exe: &Path,
    registry: &AgentRegistry,
) -> Result<PathBuf> {
    let shims_dir = runtime_dir.join("shims");
    std::fs::create_dir_all(&shims_dir)
        .with_context(|| format!("failed to create shims dir {:?}", shims_dir))?;

    let exe_escaped = agstew_exe.to_string_lossy().replace('"', "\\\"");
    for adapter in registry.adapters() {
        let bin_name = adapter.binary_name();
        let script_path = shims_dir.join(bin_name);
        let script = format!("#!/bin/sh\nexec \"{exe_escaped}\" shim {bin_name} \"$@\"\n");
        let needs_write = match std::fs::read_to_string(&script_path) {
            Ok(existing) => existing != script,
            Err(_) => true,
        };
        if needs_write {
            let tmp_path = shims_dir.join(format!(".{bin_name}.tmp"));
            std::fs::write(&tmp_path, script.as_bytes())
                .with_context(|| format!("failed to write temp shim {:?}", tmp_path))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = std::fs::metadata(&tmp_path)?.permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(&tmp_path, perms)?;
            }
            std::fs::rename(&tmp_path, &script_path)
                .with_context(|| format!("failed to install shim {:?}", script_path))?;
        }
    }

    Ok(shims_dir)
}

/// Create a transparent `ZDOTDIR` proxy under `<runtime_dir>/zdotdir` that sources the user's
/// real `~/.zshenv` and `~/.zshrc`, restores `ZDOTDIR`, and ensures `$AGSTEW_SHIMS_DIR` stays at
/// the front of `PATH` even if `~/.zshrc` prepends `~/.local/bin` or other directories.
pub fn ensure_zdotdir_proxy(runtime_dir: &Path) -> Result<PathBuf> {
    let zdir = runtime_dir.join("zdotdir");
    std::fs::create_dir_all(&zdir)
        .with_context(|| format!("failed to create zdotdir proxy {:?}", zdir))?;

    let zshenv = r#"if [ -f "${AGSTEW_ORIG_ZDOTDIR:-$HOME}/.zshenv" ]; then
  . "${AGSTEW_ORIG_ZDOTDIR:-$HOME}/.zshenv"
fi
"#;
    let zshrc = r#"export ZDOTDIR="${AGSTEW_ORIG_ZDOTDIR:-$HOME}"
if [ -f "$ZDOTDIR/.zshrc" ]; then
  . "$ZDOTDIR/.zshrc"
fi
if [ -n "$AGSTEW_SHIMS_DIR" ]; then
  case ":$PATH:" in
    ":$AGSTEW_SHIMS_DIR:"*) ;;
    *) export PATH="$AGSTEW_SHIMS_DIR:$PATH" ;;
  esac
fi
# Restored after a reboot: put the previous command at the prompt (not run) ...
if [ -n "$AGSTEW_RESTORE_PREFILL" ]; then
  print -z -- "$AGSTEW_RESTORE_PREFILL"
  unset AGSTEW_RESTORE_PREFILL
fi
# ... or start the previous program again (interactive, no side effects) before the first prompt.
if [ -n "$AGSTEW_RESTORE_RUN" ]; then
  _agstew_restore_cmd="$AGSTEW_RESTORE_RUN"
  unset AGSTEW_RESTORE_RUN
  _agstew_restore_run() {
    precmd_functions=(${precmd_functions:#_agstew_restore_run})
    print -s -- "$_agstew_restore_cmd"
    eval "$_agstew_restore_cmd"
    unset _agstew_restore_cmd
  }
  precmd_functions+=(_agstew_restore_run)
fi
"#;
    std::fs::write(zdir.join(".zshenv"), zshenv)?;
    std::fs::write(zdir.join(".zshrc"), zshrc)?;
    Ok(zdir)
}

/// `--rcfile` for a bash restored after a reboot: sources the user's `~/.bashrc`, then starts
/// `$AGSTEW_RESTORE_RUN` or puts `$AGSTEW_RESTORE_PREFILL` in the history (↑) and prints it
/// (bash cannot pre-fill its prompt).
pub fn ensure_bash_restore_rc(runtime_dir: &Path) -> Result<PathBuf> {
    let dir = runtime_dir.join("bash");
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {:?}", dir))?;
    let rc = dir.join("restore.bashrc");
    let body = r#"[ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc"
if [ -n "$AGSTEW_SHIMS_DIR" ]; then
  case ":$PATH:" in
    ":$AGSTEW_SHIMS_DIR:"*) ;;
    *) export PATH="$AGSTEW_SHIMS_DIR:$PATH" ;;
  esac
fi
if [ -n "$AGSTEW_RESTORE_PREFILL" ]; then
  history -s "$AGSTEW_RESTORE_PREFILL"
  printf 'agstew: previous command, not run (press Up to edit it): %s
' "$AGSTEW_RESTORE_PREFILL"
  unset AGSTEW_RESTORE_PREFILL
fi
if [ -n "$AGSTEW_RESTORE_RUN" ]; then
  _agstew_restore_cmd="$AGSTEW_RESTORE_RUN"
  unset AGSTEW_RESTORE_RUN
  history -s "$_agstew_restore_cmd"
  eval "$_agstew_restore_cmd"
  unset _agstew_restore_cmd
fi
"#;
    std::fs::write(&rc, body)?;
    Ok(rc)
}

/// Build the `PATH` value injected into `agstew` child PTYs:
/// `<shims_dir>:<agstew_exe_dir>:<original_PATH>` (deduplicated).
pub fn build_pty_path(shims_dir: Option<&Path>, agstew_exe: Option<&Path>) -> String {
    let mut parts: Vec<PathBuf> = Vec::new();
    if let Some(sd) = shims_dir {
        parts.push(sd.to_path_buf());
    }
    if let Some(exe_dir) = agstew_exe.and_then(Path::parent) {
        if !parts.iter().any(|p| p == exe_dir) {
            parts.push(exe_dir.to_path_buf());
        }
    }
    if let Some(orig) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&orig) {
            if !parts.iter().any(|existing| existing == &p) {
                parts.push(p);
            }
        }
    }
    std::env::join_paths(parts)
        .map(|os| os.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string())
}

/// Dynamically generate the up-to-date coordination context from `$AGSTEW_*` env vars.
pub fn dynamic_context_from_env(
    registry: &AgentRegistry,
    agent_hint: Option<&str>,
) -> Option<String> {
    let ctx = TaskSessionEnv::from_process_env()?;
    let guide = match agent_hint.and_then(|h| registry.resolve(h)) {
        Some(adapter) => adapter.render_guide(&ctx),
        None => generic_coordination_guide(&ctx),
    };
    Some(guide)
}

/// Emit Antigravity (`agy`) `SessionStart` hook JSON (`{}` outside `agstew`).
pub fn agy_session_start_hook_json(registry: &AgentRegistry) -> String {
    session_start_hook_json(registry, "agy")
}

/// `SessionStart` hook payload for `agent` (`agy`, `claude`, …): the agent's own JSON shape
/// carrying the coordination guide inside an agstew pane, `{}` outside agstew.
pub fn session_start_hook_json(registry: &AgentRegistry, agent: &str) -> String {
    let ctx = TaskSessionEnv::from_process_env();
    registry
        .resolve(agent)
        .and_then(|a| a.render_hook_output("session-start", ctx.as_ref()))
        .unwrap_or_else(|| "{}".to_string())
}

/// Per-prompt hook payload for `agent` (`agstew hook user-prompt-submit`): the agent's JSON
/// carrying the delegation reminder in Main's pane; `None` for a worker, outside agstew, or an
/// agent without a per-prompt hook.
pub fn user_prompt_submit_hook_output(registry: &AgentRegistry, agent: &str) -> Option<String> {
    let ctx = TaskSessionEnv::from_process_env()?;
    registry
        .resolve(agent)?
        .render_hook_output("user-prompt-submit", Some(&ctx))
}

/// Locate the real underlying CLI binary in `PATH`, skipping our own `shims` directory.
pub fn resolve_real_binary(agent_bin: &str, agstew_exe: Option<&Path>) -> Result<PathBuf> {
    let path_os = std::env::var_os("PATH").unwrap_or_default();
    resolve_real_binary_in(agent_bin, agstew_exe, &path_os)
}

/// [`resolve_real_binary`] over an explicit `PATH` value (tests pass their own instead of
/// changing the process-wide variable, which races with every other thread spawning programs).
fn resolve_real_binary_in(
    agent_bin: &str,
    agstew_exe: Option<&Path>,
    path_os: &std::ffi::OsStr,
) -> Result<PathBuf> {
    let agstew_canon = agstew_exe.and_then(|p| p.canonicalize().ok());
    for dir in std::env::split_paths(path_os) {
        if dir.ends_with("shims") && dir.parent().is_some_and(|p| p.ends_with(".agstew")) {
            continue;
        }
        let candidate = dir.join(agent_bin);
        if !candidate.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&candidate) {
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
        }
        if let (Some(ref self_c), Ok(cand_c)) = (&agstew_canon, candidate.canonicalize()) {
            if self_c == &cand_c {
                continue;
            }
        }
        if dir.file_name().is_some_and(|n| n == "shims") {
            if let Ok(head) = std::fs::read_to_string(&candidate) {
                if head.contains(" shim ") {
                    continue;
                }
            }
        }
        return Ok(candidate);
    }

    bail!("could not find '{agent_bin}' executable in PATH")
}

/// Delegate shim argument & env transformation to the matching `AgentAdapter` in `AgentRegistry`.
pub fn build_shimmed_execution(
    registry: &AgentRegistry,
    binary_name: &str,
    orig_args: &[String],
) -> Result<ShimExecPlan> {
    let guard_key = format!(
        "{}{}",
        ENV_SHIM_GUARD_PREFIX,
        binary_name.to_ascii_uppercase().replace('-', "_")
    );
    let already_injected = std::env::var(&guard_key).ok().as_deref() == Some("1");
    if already_injected {
        return Ok(ShimExecPlan {
            args: orig_args.to_vec(),
            extra_envs: Vec::new(),
        });
    }

    let Some(ctx) = TaskSessionEnv::from_process_env() else {
        return Ok(ShimExecPlan {
            args: orig_args.to_vec(),
            extra_envs: Vec::new(),
        });
    };

    let Some(adapter) = registry.find_by_binary(binary_name) else {
        return Ok(ShimExecPlan {
            args: orig_args.to_vec(),
            extra_envs: Vec::new(),
        });
    };

    let mut plan = adapter.prepare_shim_exec(&ctx, orig_args)?;
    plan.extra_envs.push((guard_key, "1".to_string()));
    Ok(plan)
}

pub fn merge_agy_hooks_json(hooks_json_path: &Path, agstew_bin: &Path) -> Result<()> {
    AgyAdapter::merge_hooks_json(hooks_json_path, agstew_bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::opencode::OpenCodeAdapter;

    #[test]
    fn merge_hooks_preserves_existing_user_hooks() {
        let tmp = PathBuf::from("/tmp").join(format!(
            "agstew-hook-test-{}-{}",
            std::process::id(),
            12345
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let hooks_file = tmp.join("hooks.json");
        std::fs::write(
            &hooks_file,
            r#"{"my-existing-linter":{"PostToolUse":[{"matcher":"run_command","hooks":[{"command":"./lint.sh"}]}]}}"#,
        )
        .unwrap();

        merge_agy_hooks_json(&hooks_file, Path::new("/home/dev/.local/bin/agstew")).unwrap();

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_file).unwrap()).unwrap();
        assert!(parsed.get("my-existing-linter").is_some());
        let hook_cmd = parsed["agstew-session-context"]["SessionStart"][0]["command"]
            .as_str()
            .unwrap();
        assert!(hook_cmd.contains("agstew\" hook session-start"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn opencode_config_content_merges_without_clobbering_existing_settings() {
        let merged = OpenCodeAdapter::merge_config_content(
            Some(r#"{"model":"anthropic/claude-sonnet-4-5","instructions":["docs/style.md"]}"#),
            "/tmp/.agstew/context/t1-opencode.md",
        );
        let parsed: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(parsed["model"], "anthropic/claude-sonnet-4-5");
        let arr = parsed["instructions"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0], "docs/style.md");
        assert_eq!(arr[1], "/tmp/.agstew/context/t1-opencode.md");
    }

    #[test]
    fn resolve_real_binary_skips_generated_shims_directory() {
        let tmp = PathBuf::from("/tmp").join(format!("agstew-shim-resolve-{}", std::process::id()));
        let fake_agstew = tmp.join("agstew-bin");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(&fake_agstew, "#!/bin/sh\nexit 0\n").unwrap();
        let reg = AgentRegistry::builtin_only();
        let shims_dir = ensure_shim_dir(&tmp, &fake_agstew, &reg).unwrap();

        // Verify all 4 built-in agent shims were materialized!
        for bin in ["claude", "agy", "codex", "opencode"] {
            assert!(shims_dir.join(bin).exists(), "missing shim for {bin}");
        }

        let real_dir = tmp.join("real-bin");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real_claude = real_dir.join("claude");
        std::fs::write(&real_claude, "#!/bin/sh\necho REAL_CLAUDE\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&real_claude).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&real_claude, p).unwrap();
        }

        // An explicit PATH, not `set_var("PATH")`: changing the process environment made other
        // tests running in parallel fail to spawn `git` (ENOENT).
        let combined = std::env::join_paths([&shims_dir, &real_dir]).unwrap();
        let found = resolve_real_binary_in("claude", Some(&fake_agstew), &combined).unwrap();
        assert_eq!(found, real_claude);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stable_exe_maps_homebrew_cellar_to_prefix_bin() {
        let root = std::env::temp_dir().join(format!("agstew-brew-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cellar_bin = root.join("Cellar/agstew/0.1.0/bin");
        std::fs::create_dir_all(&cellar_bin).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let real = cellar_bin.join("agstew");
        std::fs::write(&real, "").unwrap();
        std::os::unix::fs::symlink(&real, root.join("bin/agstew")).unwrap();

        let stable = stable_agstew_exe(&real);
        assert_eq!(stable, root.canonicalize().unwrap().join("bin/agstew"));
        // Non-Homebrew paths are untouched.
        assert_eq!(stable_agstew_exe(&root.join("elsewhere")), root.join("elsewhere"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

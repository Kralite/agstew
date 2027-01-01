use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, SPAWN_AGENT_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, steward_ask_human_rule, submit::inspect_agy_submit_key,
    AgentAdapter, LaunchPlan, ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::{Context, Result};
use std::path::Path;

pub struct AgyAdapter;

/// The agy permission rule (`permissions.allow` in `~/.gemini/antigravity-cli/settings.json`)
/// that lets a plain `agstew ...` command run without an approval prompt, inside or outside agy's
/// terminal sandbox. agy matches it word by word against every command of a command line, so it
/// covers `agstew a && agstew b`, but not a line that also runs another program.
pub const AGY_COMMAND_ALLOW_RULE: &str = "command(agstew)";

/// agy's terminal sandbox (on by default in its `auto` mode) denies `connect()` to the daemon's
/// Unix socket, `--add-dir` or not, so every `agstew` call has to ask to run outside it.
const AGY_SANDBOX_RULE: &str = "Antigravity's terminal sandbox blocks agstew's daemon socket (`Operation not permitted`), so run EVERY `agstew` command with `run_command` and `BypassSandbox: true`, from the first try (do not try it sandboxed first), including the Background Task that runs `agstew wait`. Write it as a plain `agstew ...` command line of its own: no absolute path, no pipe, no `$(...)`, no other program on the same line (`agstew a && agstew b` is fine). Once the user has run `agstew install` (it adds the `command(agstew)` allow rule to agy's settings.json), that form runs without a prompt; until then, and for any other form, agy asks the user to approve each command: wait for that, do not retry it sandboxed (the user can choose to always allow commands starting with `agstew`). Everything that is not `agstew` stays in the sandbox as usual.";

impl AgyAdapter {
    /// Add [`AGY_COMMAND_ALLOW_RULE`] to `permissions.allow` of agy's `settings.json`, keeping
    /// everything else in the file. Returns whether the file was changed. Nothing is written
    /// when the rule (or `command(*)`) is already there, when agy's CLI data directory does not
    /// exist, or when the file is not the plain JSON object agy writes (an error: a file we
    /// cannot read back exactly is left alone).
    pub fn merge_command_allow_rule(settings_json_path: &Path) -> Result<bool> {
        let Some(parent) = settings_json_path.parent() else {
            return Ok(false);
        };
        if !parent.is_dir() {
            return Ok(false);
        }
        let mut root_map: serde_json::Map<String, serde_json::Value> = if settings_json_path.exists() {
            let raw = std::fs::read_to_string(settings_json_path)
                .with_context(|| format!("failed to read {:?}", settings_json_path))?;
            if raw.trim().is_empty() {
                serde_json::Map::new()
            } else {
                serde_json::from_str(&raw)
                    .with_context(|| format!("failed to parse JSON in {:?}", settings_json_path))?
            }
        } else {
            serde_json::Map::new()
        };

        let permissions = root_map
            .entry("permissions".to_string())
            .or_insert_with(|| serde_json::json!({}));
        let Some(permissions) = permissions.as_object_mut() else {
            anyhow::bail!("`permissions` in {:?} is not an object", settings_json_path);
        };
        let allow = permissions
            .entry("allow".to_string())
            .or_insert_with(|| serde_json::json!([]));
        let Some(allow) = allow.as_array_mut() else {
            anyhow::bail!("`permissions.allow` in {:?} is not an array", settings_json_path);
        };
        if allow
            .iter()
            .filter_map(|v| v.as_str())
            .any(|r| r == AGY_COMMAND_ALLOW_RULE || r == "command(*)")
        {
            return Ok(false);
        }
        allow.push(serde_json::Value::String(AGY_COMMAND_ALLOW_RULE.to_string()));

        let formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root_map))?;
        // Same directory, then rename: agy never sees a half-written file, and the mode of the
        // user's file (0600) is kept.
        let tmp = settings_json_path.with_extension("json.agstew-tmp");
        std::fs::write(&tmp, format!("{formatted}\n"))
            .with_context(|| format!("failed to write {:?}", tmp))?;
        if let Ok(meta) = std::fs::metadata(settings_json_path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
        }
        std::fs::rename(&tmp, settings_json_path)
            .with_context(|| format!("failed to replace {:?}", settings_json_path))?;
        Ok(true)
    }

    /// agy's CLI settings file under `home_dir`.
    pub fn settings_json_path(home_dir: &Path) -> std::path::PathBuf {
        home_dir.join(".gemini").join("antigravity-cli").join("settings.json")
    }

    pub fn merge_hooks_json(hooks_json_path: &Path, agstew_bin: &Path) -> Result<()> {
        if let Some(parent) = hooks_json_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {:?}", parent))?;
        }

        let mut root_map: serde_json::Map<String, serde_json::Value> = if hooks_json_path.exists() {
            let raw = std::fs::read_to_string(hooks_json_path)
                .with_context(|| format!("failed to read {:?}", hooks_json_path))?;
            if raw.trim().is_empty() {
                serde_json::Map::new()
            } else {
                serde_json::from_str(&raw)
                    .with_context(|| format!("failed to parse JSON in {:?}", hooks_json_path))?
            }
        } else {
            serde_json::Map::new()
        };

        let cmd = format!("\"{}\" hook session-start", agstew_bin.display());
        root_map.insert(
            "agstew-session-context".to_string(),
            serde_json::json!({
                "SessionStart": [
                    {
                        "type": "command",
                        "command": cmd,
                        "timeout": 5
                    }
                ]
            }),
        );

        let formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root_map))?;
        std::fs::write(hooks_json_path, format!("{formatted}\n"))
            .with_context(|| format!("failed to write {:?}", hooks_json_path))?;
        Ok(())
    }

    fn is_session_hook_installed() -> bool {
        let Ok(home) = std::env::var("HOME") else {
            return false;
        };
        let path = Path::new(&home)
            .join(".gemini")
            .join("config")
            .join("hooks.json");
        std::fs::read_to_string(path)
            .map(|s| s.contains("agstew-session-context"))
            .unwrap_or(false)
    }
}

impl AgentAdapter for AgyAdapter {
    fn id(&self) -> &str {
        "agy"
    }

    fn display_name(&self) -> &str {
        "Antigravity CLI (agy)"
    }

    fn card_label(&self) -> &str {
        "Antigravity"
    }

    fn binary_name(&self) -> &str {
        "agy"
    }

    fn aliases(&self) -> &[&str] {
        &["antigravity"]
    }

    fn passthrough_subcommands(&self) -> &[&str] {
        &[
            "acp",
            "agent",
            "agents",
            "changelog",
            "conversations",
            "help",
            "install",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "update",
            "usage",
        ]
    }

    fn wakeup_strategy(&self) -> &str {
        "Background Task (`WaitMsBeforeAsync: 500`, `BypassSandbox: true`) running `agstew wait --any` (Reactive Wakeup)"
    }

    fn injection_strategy(&self) -> &str {
        "Conditional `SessionStart` hook (`hooks.json`) + in-pane `--add-dir` socket shim + `command(agstew)` allow rule (`settings.json`, added by `agstew install`) for its terminal sandbox"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "[agstew steward · agy] group={} task={}\n\
                 0. {sandbox}\n\
                 1. {delegation} Spawn subtasks via `agstew spawn --title \"...\" [--agent agy|claude|codex|opencode|shell] [--model <model>] [--effort <level>] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`. {SPAWN_AGENT_RULE}\n\
                 2. Arm non-blocking wakeup using Antigravity Background Task (`run_command` with `WaitMsBeforeAsync: 500` and `BypassSandbox: true`) running `agstew wait --any`. \
                    Do NOT poll; end your turn normally. When any subtask reports or exits, `agstew wait --any` exits 0 and Reactive Wakeup wakes you. Re-arm if active subtasks remain.\n\
                 3. Inspect progress via `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
                 4. Communicating with an existing subtask (check `agstew status`):\n\
                    - If `waiting_mailbox=true` (blocked inside `agstew wait`): use `agstew reply <id> \"...\"`.\n\
                    - If `alive=true` and `waiting_mailbox=false` (interactive subtask already completed its prior turn, is idle at prompt, or is running and you want to assign a follow-up / steer / queue): use `agstew send <id> \"...\"`.\n\
                    - If `alive=false` (process exited): use `agstew spawn`.\n\
                 5. {}\n\
                 6. {ask_human}",
                ctx.group_id,
                ctx.task_id,
                STEWARD_COMPLETION_RULE,
                delegation = STEWARD_DELEGATION_RULE,
                sandbox = AGY_SANDBOX_RULE,
                ask_human = steward_ask_human_rule(Some("ask_question"))
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · agy] group={} task={} parent={parent}\n\
                     0. {sandbox}\n\
                     1. {}\n\
                     2. Update your card via `agstew card --status working --summary \"...\"`.\n\
                     3. If blocked needing a decision from {parent}, run `agstew report --status blocked \"<question>\"`, then launch `agstew wait` as an Antigravity Background Task (`WaitMsBeforeAsync: 500`, `BypassSandbox: true`) so Reactive Wakeup wakes you when {parent} replies.\n\
                     4. {}",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE, super::worker_long_wait_rule(super::LONG_WAIT_HOW_AGY),
                    sandbox = AGY_SANDBOX_RULE
                )
            }
        }
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let mut command = vec!["agy".to_string()];
        if let Some(sock_dir) = ctx.socket_path.as_deref().and_then(Path::parent) {
            command.push("--add-dir".to_string());
            command.push(sock_dir.to_string_lossy().to_string());
        }
        if let Some(p) = prompt {
            command.push("--prompt-interactive".to_string());
            if Self::is_session_hook_installed() {
                command.push(p.to_string());
            } else {
                command.push(format!("{}\n\nTask:\n{p}", self.render_guide(ctx)));
            }
        }
        Ok(LaunchPlan {
            command,
            extra_envs: Vec::new(),
            ..Default::default()
        })
    }

    fn apply_auto_approve(&self, plan: &mut LaunchPlan) {
        if !plan.command.is_empty()
            && !plan.command.iter().any(|a| a == "--dangerously-skip-permissions")
        {
            plan.command
                .insert(1, "--dangerously-skip-permissions".to_string());
        }
    }

    fn apply_model_effort(
        &self,
        plan: &mut LaunchPlan,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        if plan.command.is_empty() {
            return;
        }
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            if !plan.command.iter().any(|a| a == "--model" || a.starts_with("--model=")) {
                plan.command.insert(1, m.to_string());
                plan.command.insert(1, "--model".to_string());
            }
        }
        if let Some(e) = effort.map(str::trim).filter(|s| !s.is_empty()) {
            let flag = match super::effort::probe_agent_effort(self.binary_name()) {
                super::effort::ProbeOutcome::Probed(caps) => {
                    caps.effort_flag.unwrap_or_else(|| "--effort".to_string())
                }
                super::effort::ProbeOutcome::Unavailable => "--effort".to_string(),
            };
            let eq_prefix = format!("{flag}=");
            if !plan.command.iter().any(|a| a == &flag || a.starts_with(&eq_prefix)) {
                plan.command.insert(1, e.to_string());
                plan.command.insert(1, flag);
            }
        }
    }

    fn prepare_shim_exec(&self, ctx: &TaskSessionEnv, orig_args: &[String]) -> Result<ShimExecPlan> {
        if is_passthrough_invocation(self, orig_args) {
            return Ok(ShimExecPlan {
                args: orig_args.to_vec(),
                extra_envs: Vec::new(),
            });
        }
        let mut args = Vec::new();
        if let Some(sock_dir) = ctx.socket_path.as_deref().and_then(Path::parent) {
            let dir_str = sock_dir.to_string_lossy().to_string();
            let already_added = orig_args
                .windows(2)
                .any(|w| w[0] == "--add-dir" && w[1] == dir_str);
            if !already_added {
                args.push("--add-dir".to_string());
                args.push(dir_str);
            }
        }
        args.extend_from_slice(orig_args);
        Ok(ShimExecPlan {
            args,
            extra_envs: Vec::new(),
        })
    }

    fn install_host_hooks(
        &self,
        agstew_bin: &Path,
        home_dir: &Path,
        override_path: Option<&Path>,
    ) -> Result<Option<String>> {
        let hooks_path = override_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home_dir.join(".gemini").join("config").join("hooks.json"));
        Self::merge_hooks_json(&hooks_path, agstew_bin)?;
        Ok(Some(hooks_path.to_string_lossy().to_string()))
    }

    fn render_hook_output(&self, event: &str, ctx: Option<&TaskSessionEnv>) -> Option<String> {
        if event != "session-start" {
            return None;
        }
        match ctx {
            None => Some("{}".to_string()),
            Some(c) => Some(
                serde_json::json!({
                    "injectSteps": [
                        {
                            "systemMessage": {
                                "systemMessage": self.render_guide(c)
                            }
                        }
                    ]
                })
                .to_string(),
            ),
        }
    }

    fn session_id_env(&self) -> Option<&str> {
        Some("ANTIGRAVITY_CONVERSATION_ID")
    }

    fn resume_args(&self, session_id: &str) -> Option<Vec<String>> {
        Some(vec!["--conversation".to_string(), session_id.to_string()])
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        inspect_agy_submit_key(home_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("agstew-agy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx(role: TaskRole) -> TaskSessionEnv {
        TaskSessionEnv {
            task_id: "g1.t2".to_string(),
            group_id: "g1".to_string(),
            role,
            parent_id: Some("g1.t1".to_string()),
            socket_path: None,
            cwd: None,
        }
    }

    #[test]
    fn allow_rule_is_merged_without_touching_other_settings() {
        let home = tmp_dir("merge");
        let path = AgyAdapter::settings_json_path(&home);

        // No agy CLI data directory: nothing is created.
        assert!(!AgyAdapter::merge_command_allow_rule(&path).unwrap());
        assert!(!home.join(".gemini").exists());

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"colorScheme":"tokyo night","trustedWorkspaces":["/w"],"permissions":{"allow":["command(git)"],"deny":["command(sudo)"],"ask":["command(rm)"]}}"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(AgyAdapter::merge_command_allow_rule(&path).unwrap());
        let raw = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["colorScheme"], "tokyo night");
        assert_eq!(v["trustedWorkspaces"][0], "/w");
        assert_eq!(v["permissions"]["allow"], serde_json::json!(["command(git)", "command(agstew)"]));
        assert_eq!(v["permissions"]["deny"], serde_json::json!(["command(sudo)"]));
        assert_eq!(v["permissions"]["ask"], serde_json::json!(["command(rm)"]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!path.with_extension("json.agstew-tmp").exists());

        // Idempotent, byte for byte.
        assert!(!AgyAdapter::merge_command_allow_rule(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

        // `command(*)` already covers it.
        std::fs::write(&path, r#"{"permissions":{"allow":["command(*)"]}}"#).unwrap();
        assert!(!AgyAdapter::merge_command_allow_rule(&path).unwrap());

        // No settings file yet (agy installed, never configured): created with only the rule.
        std::fs::remove_file(&path).unwrap();
        assert!(AgyAdapter::merge_command_allow_rule(&path).unwrap());
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({"permissions": {"allow": ["command(agstew)"]}}));

        // Anything we cannot parse or do not understand is left exactly as it is.
        for odd in ["// comment\n{\"a\":1}", r#"{"permissions":[]}"#, r#"{"permissions":{"allow":"command(git)"}}"#] {
            std::fs::write(&path, odd).unwrap();
            assert!(AgyAdapter::merge_command_allow_rule(&path).is_err(), "{odd}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), odd);
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn guides_tell_agy_to_run_agstew_outside_its_sandbox() {
        let adapter = AgyAdapter;
        for role in [TaskRole::Steward, TaskRole::Worker] {
            let guide = adapter.render_role_guide(&ctx(role));
            assert!(guide.contains("0. Antigravity's terminal sandbox blocks agstew's daemon socket"), "{guide}");
            assert!(guide.contains("EVERY `agstew` command with `run_command` and `BypassSandbox: true`"), "{guide}");
            assert!(guide.contains("`command(agstew)`"), "{guide}");
            // The rule comes only from an explicit `agstew install`; without it agy asks.
            assert!(guide.contains("Once the user has run `agstew install`"), "{guide}");
            // The wakeup command is the one agy parks in the background: it needs the flag too.
            assert!(guide.contains("`WaitMsBeforeAsync: 500`") && guide.matches("BypassSandbox: true").count() >= 2, "{guide}");
        }
        assert!(adapter.wakeup_strategy().contains("BypassSandbox: true"));
        assert!(adapter.injection_strategy().contains("command(agstew)"));
    }
}

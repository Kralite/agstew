use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, submit::inspect_agy_submit_key, AgentAdapter, LaunchPlan,
    ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::{Context, Result};
use std::path::Path;

pub struct AgyAdapter;

impl AgyAdapter {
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
        "Background Task (`WaitMsBeforeAsync: 500`) running `agstew wait --any` (Reactive Wakeup)"
    }

    fn injection_strategy(&self) -> &str {
        "Conditional `SessionStart` hook (`hooks.json`) + in-pane `--add-dir` socket shim"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "[agstew steward · agy] group={} task={}\n\
                 1. {delegation} Spawn subtasks via `agstew spawn --title \"...\" [--agent agy|claude|codex|opencode|shell] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`.\n\
                 2. Arm non-blocking wakeup using Antigravity Background Task (`run_command` with `WaitMsBeforeAsync: 500`) running `agstew wait --any`. \
                    Do NOT poll; end your turn normally. When any subtask reports or exits, `agstew wait --any` exits 0 and Reactive Wakeup wakes you. Re-arm if active subtasks remain.\n\
                 3. Inspect progress via `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
                 4. Communicating with an existing subtask (check `agstew status`):\n\
                    - If `waiting_mailbox=true` (blocked inside `agstew wait`): use `agstew reply <id> \"...\"`.\n\
                    - If `alive=true` and `waiting_mailbox=false` (interactive subtask already completed its prior turn, is idle at prompt, or is running and you want to assign a follow-up / steer / queue): use `agstew send <id> \"...\"`.\n\
                    - If `alive=false` (process exited): use `agstew spawn`.\n\
                 5. {}",
                ctx.group_id, ctx.task_id, STEWARD_COMPLETION_RULE, delegation = STEWARD_DELEGATION_RULE
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · agy] group={} task={} parent={parent}\n\
                     1. {}\n\
                     2. Update your card via `agstew card --status working --summary \"...\"`.\n\
                     3. If blocked needing a decision from {parent}, run `agstew report --status blocked \"<question>\"`, then launch `agstew wait` as an Antigravity Background Task (`WaitMsBeforeAsync: 500`) so Reactive Wakeup wakes you when {parent} replies.\n\
                     4. {}",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE, super::worker_long_wait_rule(super::LONG_WAIT_HOW_AGY)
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

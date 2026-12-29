use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, SPAWN_AGENT_RULE, steward_turn_reminder, WORKER_DONE_RULE,
    is_passthrough_invocation, submit::inspect_claude_submit_key, AgentAdapter, LaunchPlan,
    ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::Result;
use std::path::Path;

pub struct ClaudeAdapter;

/// `--settings` JSON registering a SessionStart hook that runs
/// `agstew hook session-start --agent claude` on every session start (no matcher, so a source
/// Claude Code adds later still runs it): it records the session id with the daemon (for a
/// resume after a reboot) and prints the guide unless [`session_start_needs_guide`] says the
/// system prompt already has it. For Main (the
/// steward) only, it also registers a `UserPromptSubmit` hook running
/// `agstew hook user-prompt-submit --agent claude`, which adds [`steward_turn_reminder`] to
/// each prompt while the `delegation_reminder` setting is on.
pub fn session_hook_settings(ctx: &TaskSessionEnv) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let exe = crate::shims::stable_agstew_exe(&exe);
    let command = format!("\"{}\" hook session-start --agent claude", exe.display());
    let mut hooks = serde_json::json!({
        "SessionStart": [
            { "hooks": [ { "type": "command", "command": command } ] }
        ]
    });
    if ctx.role == TaskRole::Steward {
        let command = format!("\"{}\" hook user-prompt-submit --agent claude", exe.display());
        hooks["UserPromptSubmit"] =
            serde_json::json!([ { "hooks": [ { "type": "command", "command": command, "timeout": 5 } ] } ]);
    }
    Some(serde_json::json!({ "hooks": hooks }).to_string())
}

/// Whether Claude's SessionStart hook has to add the guide for this hook input `source`.
///
/// Only `startup` is a process agstew launched itself (the pane shim or a direct launch), whose
/// system prompt carries the guide from `--append-system-prompt`. Every other start may lack it:
/// a resumed conversation keeps the system prompt it was created with (`resume`), and Claude
/// Code relaunches its own binary without `--append-system-prompt` (but with the `--settings`
/// hooks and the pane's environment) when it turns a session into a background job (`fork`),
/// before a `/clear` or a compaction in that process (`clear`, `compact`). A process cannot tell
/// which kind it is (its environment is inherited), so all of these, an unknown future source
/// and a missing one get the guide; in a shim-launched process a `/clear` or a compaction then
/// carries it twice, which is harmless.
pub fn session_start_needs_guide(source: Option<&str>) -> bool {
    source != Some("startup")
}

impl ClaudeAdapter {
    /// `claude --append-system-prompt <guide> [--settings <session hook>]`.
    fn launch_base(&self, ctx: &TaskSessionEnv) -> Vec<String> {
        let mut command = vec![
            "claude".to_string(),
            "--append-system-prompt".to_string(),
            self.render_guide(ctx),
        ];
        if let Some(settings) = session_hook_settings(ctx) {
            command.push("--settings".to_string());
            command.push(settings);
        }
        command
    }
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> &str {
        "claude"
    }

    fn display_name(&self) -> &str {
        "Claude Code"
    }

    fn binary_name(&self) -> &str {
        "claude"
    }

    fn aliases(&self) -> &[&str] {
        &["claudecode", "claude-code"]
    }

    fn passthrough_subcommands(&self) -> &[&str] {
        &[
            "mcp", "plugin", "plugins", "config", "doctor", "update", "install", "auth", "login",
            "logout",
        ]
    }

    fn wakeup_strategy(&self) -> &str {
        "Monitor tool streaming `agstew watch` (single-line stdout interrupt)"
    }

    fn injection_strategy(&self) -> &str {
        "In-pane PATH shim (`--append-system-prompt`) + session `--settings` hooks (`SessionStart`; `UserPromptSubmit` reminder for Main)"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "[agstew steward · claude] group={} task={}\n\
                 1. {delegation} Spawn subtasks via `agstew spawn --title \"...\" [--agent claude|agy|codex|opencode|shell] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`. {SPAWN_AGENT_RULE}\n\
                 2. When you have active subtasks, arm Claude Code's `Monitor` tool on `agstew watch`. Monitor is a deferred tool: first call ToolSearch with query \"select:Monitor\", then call Monitor with command=\"agstew watch\", description=\"agstew subtask reports\", timeout_ms=1800000 (max 30 min; re-arm when it expires if subtasks are still active). Each subtask report or exit emits one plain-text stdout line that wakes you non-blockingly, and `agstew watch` automatically exits 0 (closing `Monitor` immediately) once all subtasks close or exit.\n\
                 3. Inspect progress via `agstew status` (checks `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
                 4. Communicating with an existing subtask (check `agstew status`):\n\
                    - If `waiting_mailbox=true` (subtask is blocked inside `agstew wait`): use `agstew reply <id> \"...\"`.\n\
                    - If `alive=true` and `waiting_mailbox=false` (interactive subtask already finished a turn, sits idle, or is running and you want to assign a follow-up / steer / queue): use `agstew send <id> \"...\"`.\n\
                    - If `alive=false` (process exited): use `agstew spawn`.\n\
                 5. {}",
                ctx.group_id, ctx.task_id, STEWARD_COMPLETION_RULE, delegation = STEWARD_DELEGATION_RULE
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · claude] group={} task={} parent={parent}\n\
                     1. {}\n\
                     2. Update your task card via `agstew card --status working --summary \"...\"`.\n\
                     3. If blocked waiting on a decision from {parent}, run `agstew report --status blocked \"<question>\"` and wait via `agstew wait` (or `Monitor` on `agstew watch`: call ToolSearch with query \"select:Monitor\" first, then Monitor with command=\"agstew watch\", description=\"agstew replies\", timeout_ms=1800000).\n\
                     4. {}",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE, super::worker_long_wait_rule(super::LONG_WAIT_HOW_CLAUDE)
                )
            }
        }
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let session_id = super::new_uuid_v4();
        let mut command = self.launch_base(ctx);
        command.push("--session-id".to_string());
        command.push(session_id.clone());
        if let Some(p) = prompt {
            command.push(p.to_string());
        }
        Ok(LaunchPlan {
            command,
            extra_envs: Vec::new(),
            session_id: Some(session_id),
        })
    }

    fn session_id_env(&self) -> Option<&str> {
        Some("CLAUDE_CODE_SESSION_ID")
    }

    fn resume_args(&self, session_id: &str) -> Option<Vec<String>> {
        Some(vec!["--resume".to_string(), session_id.to_string()])
    }

    fn build_resume_launch(&self, ctx: &TaskSessionEnv, session_id: &str) -> Result<Option<LaunchPlan>> {
        // No `--session-id` here: Claude refuses it together with `--resume`. The SessionStart
        // hook (`--settings`) adds the guide, which a resumed conversation does not take from
        // `--append-system-prompt`.
        let mut command = self.launch_base(ctx);
        command.extend(self.resume_args(session_id).unwrap_or_default());
        Ok(Some(LaunchPlan {
            command,
            extra_envs: Vec::new(),
            session_id: Some(session_id.to_string()),
        }))
    }

    fn prepare_shim_exec(&self, ctx: &TaskSessionEnv, orig_args: &[String]) -> Result<ShimExecPlan> {
        if is_passthrough_invocation(self, orig_args)
            || orig_args.iter().any(|a| a == "--append-system-prompt")
        {
            return Ok(ShimExecPlan {
                args: orig_args.to_vec(),
                extra_envs: Vec::new(),
            });
        }
        let mut args = orig_args.to_vec();
        args.push("--append-system-prompt".to_string());
        args.push(self.render_guide(ctx));
        // A resumed conversation (`--resume`, `-c`, `/resume`) keeps the system prompt it was
        // created with, and Claude Code's own relaunch of a session as a background job drops
        // `--append-system-prompt`, so that alone doesn't reach them. A session-scoped
        // SessionStart hook adds the guide as context for every start but `startup`
        // (`session_start_needs_guide`).
        if !orig_args.iter().any(|a| a == "--settings" || a.starts_with("--settings=")) {
            if let Some(settings) = session_hook_settings(ctx) {
                args.push("--settings".to_string());
                args.push(settings);
            }
        }
        Ok(ShimExecPlan {
            args,
            extra_envs: Vec::new(),
        })
    }

    fn render_hook_output(&self, event: &str, ctx: Option<&TaskSessionEnv>) -> Option<String> {
        if event == "user-prompt-submit" {
            // Main only: a worker (or a session outside agstew) adds nothing to the prompt.
            ctx.filter(|c| c.role == TaskRole::Steward)?;
            return Some(
                serde_json::json!({
                    "hookSpecificOutput": {
                        "hookEventName": "UserPromptSubmit",
                        "additionalContext": steward_turn_reminder(self.id()),
                    }
                })
                .to_string(),
            );
        }
        if event != "session-start" {
            return None;
        }
        Some(match ctx {
            None => "{}".to_string(),
            Some(c) => serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": self.render_guide(c),
                }
            })
            .to_string(),
        })
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        inspect_claude_submit_key(home_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_startup_skips_the_guide() {
        assert!(!session_start_needs_guide(Some("startup")));
        for source in [Some("resume"), Some("fork"), Some("clear"), Some("compact"), Some("later"), Some(""), None] {
            assert!(session_start_needs_guide(source), "{source:?}");
        }
    }

    #[test]
    fn session_start_hook_has_no_matcher() {
        let ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t1".into(),
            parent_id: None,
            role: TaskRole::Steward,
            socket_path: None,
            cwd: None,
        };
        let v: serde_json::Value = serde_json::from_str(&session_hook_settings(&ctx).unwrap()).unwrap();
        let entries = v["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].get("matcher").is_none(), "{v}");
        assert!(v["hooks"]["UserPromptSubmit"].is_array(), "{v}");
    }
}

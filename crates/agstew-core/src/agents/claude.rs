use super::{
    STEWARD_COMPLETION_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, submit::inspect_claude_submit_key, AgentAdapter, LaunchPlan,
    ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::Result;
use std::path::Path;

pub struct ClaudeAdapter;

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
        "In-pane PATH shim (`--append-system-prompt`)"
    }

    fn render_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "[agstew steward · claude] group={} task={}\n\
                 1. Start Claude Code's built-in `Monitor` tool in background running `agstew watch` when you have active subtasks. Each subtask report or exit emits one plain-text stdout line that wakes you non-blockingly, and `agstew watch` automatically exits 0 (closing `Monitor` immediately) once all subtasks close or exit.\n\
                 2. Spawn subtasks via `agstew spawn --title \"...\" [--agent claude|agy|codex|opencode|shell] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`.\n\
                 3. Inspect progress via `agstew status` (checks `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
                 4. Communicating with an existing subtask (check `agstew status`):\n\
                    - If `waiting_mailbox=true` (subtask is blocked inside `agstew wait`): use `agstew reply <id> \"...\"`.\n\
                    - If `alive=true` and `waiting_mailbox=false` (interactive subtask already finished a turn, sits idle, or is running and you want to assign a follow-up / steer / queue): use `agstew send <id> \"...\"`.\n\
                    - If `alive=false` (process exited): use `agstew spawn`.\n\
                 5. {}",
                ctx.group_id, ctx.task_id, STEWARD_COMPLETION_RULE
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · claude] group={} task={} parent={parent}\n\
                     1. Update your task card via `agstew update --status working --summary \"...\"`.\n\
                     2. If blocked waiting on a decision from {parent}, run `agstew report --status blocked \"<question>\"` and wait via `agstew wait` (or `Monitor` on `agstew watch`).\n\
                     3. {}",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE
                )
            }
        }
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let guide = self.render_guide(ctx);
        let mut command = vec![
            "claude".to_string(),
            "--append-system-prompt".to_string(),
            guide,
        ];
        if let Some(p) = prompt {
            command.push(p.to_string());
        }
        Ok(LaunchPlan {
            command,
            extra_envs: Vec::new(),
        })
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
        Ok(ShimExecPlan {
            args,
            extra_envs: Vec::new(),
        })
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        inspect_claude_submit_key(home_dir)
    }
}

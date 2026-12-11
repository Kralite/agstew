use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, submit::inspect_codex_submit_key, AgentAdapter, LaunchPlan,
    ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::Result;
use std::path::Path;

pub struct CodexAdapter;

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &str {
        "codex"
    }

    fn display_name(&self) -> &str {
        "OpenAI Codex CLI"
    }

    fn card_label(&self) -> &str {
        "Codex"
    }

    fn binary_name(&self) -> &str {
        "codex"
    }

    fn aliases(&self) -> &[&str] {
        &["openai-codex"]
    }

    fn passthrough_subcommands(&self) -> &[&str] {
        &["login", "logout", "mcp", "completion", "debug"]
    }

    fn wakeup_strategy(&self) -> &str {
        "Background or blocking `agstew wait --any` / `agstew inbox`"
    }

    fn injection_strategy(&self) -> &str {
        "In-pane PATH shim (`-c developer_instructions=...`)"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "[agstew steward · codex] group={} task={}\n\
                 1. {delegation} Spawn subtasks via `agstew spawn --title \"...\" [--agent codex|claude|agy|opencode|shell] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`.\n\
                 2. Wait for subtask reports or process exits via `agstew wait --any --timeout 300` (or check `agstew inbox` between user turns without polling loops).\n\
                 3. Inspect progress via `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
                 4. Communicating with an existing subtask:\n\
                    - `waiting_mailbox=true`: `agstew reply <id> \"...\"`.\n\
                    - `alive=true` & `waiting_mailbox=false` (follow-up task / steer / queue to live interactive agent): `agstew send <id> \"...\"`.\n\
                    - `alive=false`: `agstew spawn`.\n\
                 5. {}",
                ctx.group_id, ctx.task_id, STEWARD_COMPLETION_RULE, delegation = STEWARD_DELEGATION_RULE
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · codex] group={} task={} parent={parent}\n\
                     1. {}\n\
                     2. Update your task card via `agstew card --status working --summary \"...\"`.\n\
                     3. If blocked needing a decision from {parent}, run `agstew report --status blocked \"<question>\"` followed by `agstew wait`.\n\
                     4. {}",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE, super::worker_long_wait_rule(super::LONG_WAIT_HOW_AGSTEW)
                )
            }
        }
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let guide = self.render_guide(ctx);
        let escaped = serde_json::to_string(&guide)?;
        let mut command = vec![
            "codex".to_string(),
            "-c".to_string(),
            format!("developer_instructions={escaped}"),
        ];
        if let Some(p) = prompt {
            command.push(p.to_string());
        }
        Ok(LaunchPlan {
            command,
            extra_envs: Vec::new(),
            ..Default::default()
        })
    }

    fn prepare_shim_exec(&self, ctx: &TaskSessionEnv, orig_args: &[String]) -> Result<ShimExecPlan> {
        let already_set = orig_args
            .iter()
            .any(|a| a.starts_with("developer_instructions="));
        if is_passthrough_invocation(self, orig_args) || already_set {
            return Ok(ShimExecPlan {
                args: orig_args.to_vec(),
                extra_envs: Vec::new(),
            });
        }
        let guide = self.render_guide(ctx);
        let escaped = serde_json::to_string(&guide)?;
        let mut args = vec![
            "-c".to_string(),
            format!("developer_instructions={escaped}"),
        ];
        args.extend_from_slice(orig_args);
        Ok(ShimExecPlan {
            args,
            extra_envs: Vec::new(),
        })
    }

    fn session_id_env(&self) -> Option<&str> {
        Some("CODEX_THREAD_ID")
    }

    fn resume_args(&self, session_id: &str) -> Option<Vec<String>> {
        // `codex [-c ...] resume <SESSION_ID>`: the global `-c developer_instructions` stays.
        Some(vec!["resume".to_string(), session_id.to_string()])
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        inspect_codex_submit_key(home_dir)
    }
}

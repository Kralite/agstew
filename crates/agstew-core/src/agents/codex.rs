use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, SPAWN_AGENT_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, steward_ask_human_rule, submit::inspect_codex_submit_key,
    AgentAdapter, LaunchPlan, ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::Result;
use std::path::Path;

pub struct CodexAdapter;

/// Step 2 of the steward guide when the daemon wakes this session with `codex queue`.
pub const STEWARD_QUEUE_WAKE_STEP: &str = "Wakeups are automatic: when a subtask reports, exits or goes idle, agstew queues a message beginning with `[agstew event]` into this Codex session, which starts a new turn. Run `agstew status` once at the start of the session so agstew learns this session's thread id (without it no wakeup arrives). After spawning, tell the user what you spawned and end your turn normally; do not run `agstew wait`, `agstew watch` or any polling loop. On an `[agstew event]` message, run `agstew inbox` and `agstew status`, then act on what they show (one wakeup can stand for several events).";
/// Step 2 of the steward guide when the installed codex cannot queue (or the push is off).
pub const STEWARD_WAIT_STEP: &str = "Wait for subtask reports or process exits via `agstew wait --any --timeout 300` (or check `agstew inbox` between user turns without polling loops).";

/// Last item of both Codex guides: Codex lets an execpolicy rule that allows `agstew` (needed
/// to reach the daemon socket from its sandbox) apply only to plain commands.
pub const PLAIN_AGSTEW_COMMANDS_RULE: &str = "Run agstew commands plainly: each on its own or chained with `&&`, with no pipes and no `\\\"` escapes inside quotes (use single quotes inside double quotes, or the reverse). Codex lets a rule allowing `agstew` past its sandbox only for such plain commands; an agstew call left inside the sandbox fails with `cannot reach the agstew daemon socket`.";

/// The Codex steward guide; `queue_wake`: the daemon pushes `[agstew event]` wakeups.
pub fn steward_guide(ctx: &TaskSessionEnv, queue_wake: bool) -> String {
    let wait = if queue_wake { STEWARD_QUEUE_WAKE_STEP } else { STEWARD_WAIT_STEP };
    format!(
        "[agstew steward · codex] group={} task={}\n\
         1. {delegation} Spawn subtasks via `agstew spawn --title \"...\" [--agent codex|claude|agy|opencode|shell] [--model <model>] [--effort <level>] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`. {SPAWN_AGENT_RULE}\n\
         2. {wait}\n\
         3. Inspect progress via `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, or `agstew logs <id> --tail 30`.\n\
         4. Communicating with an existing subtask:\n\
            - `waiting_mailbox=true`: `agstew reply <id> \"...\"`.\n\
            - `alive=true` & `waiting_mailbox=false` (follow-up task / steer / queue to live interactive agent): `agstew send <id> \"...\"`.\n\
            - `alive=false`: `agstew spawn`.\n\
         5. {}\n\
         6. {ask_human}\n\
         7. {PLAIN_AGSTEW_COMMANDS_RULE}",
        ctx.group_id,
        ctx.task_id,
        STEWARD_COMPLETION_RULE,
        delegation = STEWARD_DELEGATION_RULE,
        ask_human = steward_ask_human_rule(Some("request_user_input"))
    )
}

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
        // `queue` must run without `-c` overrides (codex refuses to queue with them).
        &["login", "logout", "mcp", "completion", "debug", "queue"]
    }

    fn wakeup_strategy(&self) -> &str {
        "Steward: `[agstew event]` messages pushed with `codex queue` (when the installed codex has it); otherwise, and for workers, blocking `agstew wait --any` / `agstew inbox`"
    }

    fn injection_strategy(&self) -> &str {
        "In-pane PATH shim (`-c developer_instructions=...`)"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => steward_guide(ctx, super::codex_wake::queue_wake_available()),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "[agstew worker · codex] group={} task={} parent={parent}\n\
                     1. {}\n\
                     2. Update your task card via `agstew card --status working --summary \"...\"`.\n\
                     3. If blocked needing a decision from {parent}, run `agstew report --status blocked \"<question>\"` followed by `agstew wait`.\n\
                     4. {}\n\
                     5. {PLAIN_AGSTEW_COMMANDS_RULE}",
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

    fn apply_auto_approve(&self, plan: &mut LaunchPlan) {
        if !plan.command.is_empty()
            && !plan
                .command
                .iter()
                .any(|a| a == "--dangerously-bypass-approvals-and-sandbox" || a == "--yolo")
        {
            plan.command
                .insert(1, "--dangerously-bypass-approvals-and-sandbox".to_string());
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
            if !plan
                .command
                .iter()
                .any(|a| a == "-m" || a == "--model" || a.starts_with("--model="))
            {
                plan.command.insert(1, m.to_string());
                plan.command.insert(1, "-m".to_string());
            }
        }
        if let Some(e) = effort.map(str::trim).filter(|s| !s.is_empty()) {
            let discovered_flag = match super::effort::probe_agent_effort(self.binary_name()) {
                super::effort::ProbeOutcome::Probed(caps) => caps.effort_flag,
                super::effort::ProbeOutcome::Unavailable => None,
            };
            if let Some(flag) = discovered_flag {
                let eq_prefix = format!("{flag}=");
                if !plan.command.iter().any(|a| a == &flag || a.starts_with(&eq_prefix)) {
                    plan.command.insert(1, e.to_string());
                    plan.command.insert(1, flag);
                }
            } else if !plan
                .command
                .iter()
                .any(|a| a.starts_with("model_reasoning_effort="))
            {
                let escaped = serde_json::to_string(e).unwrap_or_else(|_| format!("\"{e}\""));
                plan.command
                    .insert(1, format!("model_reasoning_effort={escaped}"));
                plan.command.insert(1, "-c".to_string());
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx(role: TaskRole) -> TaskSessionEnv {
        TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t1".into(),
            parent_id: (role == TaskRole::Worker).then(|| "g1.t1".to_string()),
            role,
            socket_path: Some(PathBuf::from("/tmp/agstew-test.sock")),
            cwd: None,
        }
    }

    #[test]
    fn steward_guide_with_queue_wake_says_end_the_turn_and_never_wait() {
        let g = steward_guide(&ctx(TaskRole::Steward), true);
        assert!(g.contains(&format!("2. {STEWARD_QUEUE_WAKE_STEP}\n")), "{g}");
        for needle in ["`[agstew event]`", "end your turn normally", "do not run `agstew wait`", "Run `agstew status` once at the start"] {
            assert!(g.contains(needle), "{needle}: {g}");
        }
        assert!(!g.contains("agstew wait --any --timeout 300"), "{g}");
        assert!(g.contains(STEWARD_COMPLETION_RULE) && g.contains(STEWARD_DELEGATION_RULE));
    }

    #[test]
    fn steward_guide_without_queue_keeps_the_blocking_wait() {
        let g = steward_guide(&ctx(TaskRole::Steward), false);
        assert!(g.contains(&format!("2. {STEWARD_WAIT_STEP}\n")), "{g}");
        assert!(!g.contains("[agstew event]"), "{g}");
        assert!(g.contains(STEWARD_COMPLETION_RULE) && g.contains(STEWARD_DELEGATION_RULE));
    }

    #[test]
    fn both_codex_guides_end_with_the_plain_command_rule() {
        for queue_wake in [true, false] {
            let g = steward_guide(&ctx(TaskRole::Steward), queue_wake);
            assert!(g.ends_with(&format!("7. {PLAIN_AGSTEW_COMMANDS_RULE}")), "{g}");
        }
        let w = CodexAdapter.render_role_guide(&ctx(TaskRole::Worker));
        assert!(w.ends_with(&format!("5. {PLAIN_AGSTEW_COMMANDS_RULE}")), "{w}");
        assert!(PLAIN_AGSTEW_COMMANDS_RULE.contains("cannot reach the agstew daemon socket"));
    }

    #[test]
    fn queue_is_a_passthrough_subcommand_without_injection() {
        let plan = CodexAdapter
            .prepare_shim_exec(&ctx(TaskRole::Steward), &["queue".into(), "--thread".into(), "T".into()])
            .unwrap();
        assert_eq!(plan.args, ["queue", "--thread", "T"]);
    }

    #[test]
    fn apply_auto_approve_inserts_flag_and_avoids_duplicates() {
        let mut plan = CodexAdapter
            .build_direct_launch(&ctx(TaskRole::Worker), Some("hi"))
            .unwrap();
        CodexAdapter.apply_auto_approve(&mut plan);
        assert_eq!(plan.command[0], "codex");
        assert_eq!(plan.command[1], "--dangerously-bypass-approvals-and-sandbox");

        // Idempotent when called again.
        let count_before = plan.command.len();
        CodexAdapter.apply_auto_approve(&mut plan);
        assert_eq!(plan.command.len(), count_before);

        // Skips insertion when `--yolo` alias is already present.
        let mut yolo_plan = LaunchPlan {
            command: vec!["codex".into(), "--yolo".into(), "hi".into()],
            ..Default::default()
        };
        CodexAdapter.apply_auto_approve(&mut yolo_plan);
        assert_eq!(yolo_plan.command, ["codex", "--yolo", "hi"]);
    }
}

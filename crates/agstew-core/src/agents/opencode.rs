use super::{
    STEWARD_COMPLETION_RULE, STEWARD_DELEGATION_RULE, WORKER_DONE_RULE,
    is_passthrough_invocation, submit::inspect_opencode_submit_key, AgentAdapter, LaunchPlan,
    ShimExecPlan, TaskSessionEnv,
};
use agstew_proto::TaskRole;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub struct OpenCodeAdapter;

impl OpenCodeAdapter {
    /// Materialize an ephemeral runtime instruction file under `<runtime_dir>/context/`
    /// (outside the user's Git repo and outside global skills) and merge it into
    /// `OPENCODE_CONFIG_CONTENT`'s `"instructions"` array.
    fn build_opencode_config_env(&self, ctx: &TaskSessionEnv) -> Result<(String, String)> {
        let context_dir = ctx.runtime_dir().join("context");
        std::fs::create_dir_all(&context_dir)
            .with_context(|| format!("failed to create {:?}", context_dir))?;

        let md_path: PathBuf = context_dir.join(format!("{}-opencode.md", ctx.task_id));
        let guide = self.render_guide(ctx);
        std::fs::write(&md_path, format!("{guide}\n"))
            .with_context(|| format!("failed to write {:?}", md_path))?;

        let md_path_str = md_path.to_string_lossy().to_string();
        let existing_raw = std::env::var("OPENCODE_CONFIG_CONTENT").ok();
        let merged = Self::merge_config_content(existing_raw.as_deref(), &md_path_str);
        Ok(("OPENCODE_CONFIG_CONTENT".to_string(), merged))
    }

    pub fn merge_config_content(existing_json: Option<&str>, instruction_path: &str) -> String {
        let mut obj: serde_json::Map<String, serde_json::Value> = existing_json
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();

        let entry = obj
            .entry("instructions".to_string())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));

        if let serde_json::Value::Array(ref mut arr) = entry {
            let already = arr
                .iter()
                .any(|v| v.as_str() == Some(instruction_path));
            if !already {
                arr.push(serde_json::Value::String(instruction_path.to_string()));
            }
        } else {
            *entry = serde_json::json!([instruction_path]);
        }

        serde_json::Value::Object(obj).to_string()
    }
}

impl AgentAdapter for OpenCodeAdapter {
    fn id(&self) -> &str {
        "opencode"
    }

    fn display_name(&self) -> &str {
        "OpenCode CLI"
    }

    fn card_label(&self) -> &str {
        "OpenCode"
    }

    fn binary_name(&self) -> &str {
        "opencode"
    }

    fn aliases(&self) -> &[&str] {
        &["open-code"]
    }

    fn passthrough_subcommands(&self) -> &[&str] {
        &[
            "auth",
            "agent",
            "mcp",
            "models",
            "upgrade",
            "uninstall",
            "github",
            "stats",
            "export",
            "import",
        ]
    }

    fn wakeup_strategy(&self) -> &str {
        "Blocking or background `agstew wait --any` / `agstew inbox`"
    }

    fn injection_strategy(&self) -> &str {
        "In-pane PATH shim (`OPENCODE_CONFIG_CONTENT` ephemeral `instructions`)"
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        match ctx.role {
            TaskRole::Steward => format!(
                "# agstew Steward Coordination Protocol (OpenCode)\n\
                 - Context: `group={}` `task={}` `role=steward`\n\
                 - {delegation}\n\
                 - Spawn subtasks: `agstew spawn --title \"...\" [--agent opencode|claude|agy|codex|shell] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`\n\
                 - Receive events: run `agstew wait --any --timeout 300` when waiting on subtasks, or `agstew inbox` between user turns.\n\
                 - Plain-text inspection: `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, `agstew logs <id> --tail 30`.\n\
                 - Communicating with an existing subtask:\n\
                   * `waiting_mailbox=true`: `agstew reply <id> \"...\"`.\n\
                   * `alive=true` & `waiting_mailbox=false` (follow-up task / steer / queue to live interactive agent): `agstew send <id> \"...\"`.\n\
                   * `alive=false`: `agstew spawn`.\n\
                 - {}",
                ctx.group_id, ctx.task_id, STEWARD_COMPLETION_RULE, delegation = STEWARD_DELEGATION_RULE
            ),
            TaskRole::Worker => {
                let parent = ctx.parent_id.as_deref().unwrap_or("steward");
                format!(
                    "# agstew Worker Coordination Protocol (OpenCode)\n\
                     - Context: `group={}` `task={}` `parent={parent}` `role=worker`\n\
                     - {}\n\
                     - Update card progress: `agstew card --status working --summary \"...\"`\n\
                     - If blocked needing a decision from {parent}: `agstew report --status blocked \"<question>\"` then `agstew wait`",
                    ctx.group_id, ctx.task_id, WORKER_DONE_RULE
                )
            }
        }
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let cfg_env = self.build_opencode_config_env(ctx)?;
        let mut command = vec!["opencode".to_string()];
        if let Some(p) = prompt {
            command.push("--prompt".to_string());
            command.push(p.to_string());
        }
        Ok(LaunchPlan {
            command,
            extra_envs: vec![cfg_env],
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
        let cfg_env = self.build_opencode_config_env(ctx)?;
        Ok(ShimExecPlan {
            args: orig_args.to_vec(),
            extra_envs: vec![cfg_env],
        })
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        inspect_opencode_submit_key(home_dir)
    }
}

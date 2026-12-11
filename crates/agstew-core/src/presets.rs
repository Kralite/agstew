use crate::agents::{generic_coordination_guide, AgentRegistry, LaunchPlan, TaskSessionEnv};
use anyhow::Result;
use std::path::Path;

pub fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if Path::new("/bin/zsh").exists() {
                "/bin/zsh".to_string()
            } else {
                "/bin/sh".to_string()
            }
        })
}

pub fn resolve_launch_plan(
    registry: &AgentRegistry,
    agent_choice: Option<&str>,
    explicit_cmd: &[String],
    prompt: Option<&str>,
    ctx: &TaskSessionEnv,
) -> Result<(LaunchPlan, String)> {
    let maybe_adapter = match agent_choice {
        Some(raw) => registry.validate_agent_choice(raw)?,
        None => None,
    };

    let guide = match maybe_adapter {
        Some(ref adapter) => adapter.render_guide(ctx),
        None => generic_coordination_guide(ctx),
    };

    if !explicit_cmd.is_empty() {
        return Ok((
            LaunchPlan {
                command: explicit_cmd.to_vec(),
                extra_envs: Vec::new(),
                ..Default::default()
            },
            guide,
        ));
    }

    let plan = match maybe_adapter {
        Some(adapter) => adapter.build_direct_launch(ctx, prompt)?,
        None => LaunchPlan {
            command: vec![default_shell()],
            extra_envs: Vec::new(),
            ..Default::default()
        },
    };

    Ok((plan, guide))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agstew_proto::TaskRole;
    use std::path::PathBuf;

    #[test]
    fn resolves_all_four_builtin_agent_adapters() {
        let reg = AgentRegistry::builtin_only();
        let ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "t1".into(),
            parent_id: None,
            role: TaskRole::Steward,
            socket_path: Some(PathBuf::from("/tmp/agstew-test/agstew.sock")),
            cwd: None,
        };

        // 1. claude -> --append-system-prompt + Monitor guide
        let (claude_plan, claude_guide) =
            resolve_launch_plan(&reg, Some("claude"), &[], Some("audit repo"), &ctx).unwrap();
        assert_eq!(claude_plan.command[0], "claude");
        assert_eq!(claude_plan.command[1], "--append-system-prompt");
        assert!(claude_guide.contains("Monitor"));
        assert_eq!(claude_plan.command.last().unwrap(), "audit repo");

        // 2. agy -> --add-dir + --prompt-interactive + Background Task guide
        let (agy_plan, agy_guide) =
            resolve_launch_plan(&reg, Some("agy"), &[], Some("coordinate tasks"), &ctx).unwrap();
        assert_eq!(agy_plan.command[0], "agy");
        assert_eq!(agy_plan.command[1], "--add-dir");
        assert!(agy_plan.command.contains(&"--prompt-interactive".to_string()));
        assert!(agy_guide.contains("WaitMsBeforeAsync: 500"));

        // 3. codex -> -c developer_instructions=...
        let (codex_plan, _) =
            resolve_launch_plan(&reg, Some("codex"), &[], Some("fix tests"), &ctx).unwrap();
        assert_eq!(codex_plan.command[0], "codex");
        assert_eq!(codex_plan.command[1], "-c");
        assert!(codex_plan.command[2].starts_with("developer_instructions="));
        assert_eq!(codex_plan.command[3], "fix tests");

        // 4. opencode -> OPENCODE_CONFIG_CONTENT instructions + --prompt
        let (oc_plan, _) =
            resolve_launch_plan(&reg, Some("opencode"), &[], Some("refactor api"), &ctx).unwrap();
        assert_eq!(oc_plan.command, vec!["opencode", "--prompt", "refactor api"]);
        assert_eq!(oc_plan.extra_envs[0].0, "OPENCODE_CONFIG_CONTENT");
        assert!(oc_plan.extra_envs[0].1.contains("\"instructions\""));
    }
}

use crate::agents::{generic_coordination_guide, AgentRegistry, LaunchPlan, TaskSessionEnv};
use anyhow::{bail, Result};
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

/// The prompt to hand an agent: `None` when absent, empty or only whitespace (an empty
/// `--prompt ""` means "no prompt", as the TUI's spawn dialog already treats an empty field).
pub fn effective_prompt(prompt: Option<&str>) -> Option<&str> {
    prompt.filter(|p| !p.trim().is_empty())
}

/// Normalize an optional `--model` or `--effort` string (trim whitespace; blank becomes `None`).
pub fn effective_opt(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

/// Per-launch options applied on top of an agent adapter's base launch plan.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions<'a> {
    pub auto_approve: bool,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
}

/// What a `--prompt` needs, appended to every error that refuses one.
fn prompt_needs_agent_hint(registry: &AgentRegistry) -> String {
    format!(
        "--prompt needs an agent adapter to receive it. Pass `--agent <id>` (registered: {}) to start \
         an agent with this prompt, or drop --prompt to start a plain shell (no command) or run a \
         command (`-- <cmd>`)",
        registry.agent_choices().join(", ")
    )
}

/// Decides which agent a new subtask runs, before anything is created (no task id is used up and
/// no task is left behind when it fails). `parent` is the parent task's id and the agent it is
/// running now (`None` for a plain shell, or when the parent is unknown).
///
/// 1. `-- <cmd>` runs as given; combined with a non-empty prompt it is an error.
/// 2. An explicit `--agent` wins (unknown ids are an error); `shell`/`sh`/`bash`/`zsh` with a
///    non-empty prompt is an error, since a shell would silently drop the prompt.
/// 3. No `--agent` and a non-empty prompt: inherit the parent's running agent; a parent that runs
///    a plain shell is an error.
/// 4. Otherwise (no agent, no prompt, no command): a plain shell (`Ok(None)`).
pub fn resolve_spawn_agent(
    registry: &AgentRegistry,
    agent_choice: Option<&str>,
    explicit_cmd: &[String],
    prompt: Option<&str>,
    parent: Option<(&str, Option<&str>)>,
) -> Result<Option<String>> {
    let has_prompt = effective_prompt(prompt).is_some();
    if has_prompt && !explicit_cmd.is_empty() {
        bail!(
            "--prompt cannot be combined with an explicit command (`-- {}`): the command runs as \
             given and would ignore the prompt. {}",
            explicit_cmd.join(" "),
            prompt_needs_agent_hint(registry)
        );
    }
    if let Some(raw) = agent_choice {
        return match registry.validate_agent_choice(raw)? {
            Some(adapter) => Ok(Some(adapter.id().to_string())),
            None if has_prompt => bail!(
                "--agent {} starts a plain shell, which would ignore --prompt. {}",
                raw.trim(),
                prompt_needs_agent_hint(registry)
            ),
            None => Ok(None),
        };
    }
    if !has_prompt || !explicit_cmd.is_empty() {
        return Ok(None);
    }
    match parent {
        Some((_, Some(agent))) => match registry.validate_agent_choice(agent)? {
            Some(adapter) => Ok(Some(adapter.id().to_string())),
            None => bail!(
                "--agent was omitted, so the subtask would inherit its parent's agent, but the \
                 parent runs a plain shell. {}",
                prompt_needs_agent_hint(registry)
            ),
        },
        Some((pid, None)) => bail!(
            "--agent was omitted, so the subtask would inherit the agent of its parent task {pid}, \
             but {pid} runs a plain shell (no agent). {}",
            prompt_needs_agent_hint(registry)
        ),
        None => bail!(
            "--agent was omitted, so the subtask would inherit its parent task's agent, but the parent task was not found. {}",
            prompt_needs_agent_hint(registry)
        ),
    }
}

pub fn resolve_launch_plan(
    registry: &AgentRegistry,
    agent_choice: Option<&str>,
    explicit_cmd: &[String],
    prompt: Option<&str>,
    ctx: &TaskSessionEnv,
) -> Result<(LaunchPlan, String)> {
    resolve_launch_plan_with_options(
        registry,
        agent_choice,
        explicit_cmd,
        prompt,
        ctx,
        LaunchOptions::default(),
    )
}

pub fn resolve_launch_plan_with_options(
    registry: &AgentRegistry,
    agent_choice: Option<&str>,
    explicit_cmd: &[String],
    prompt: Option<&str>,
    ctx: &TaskSessionEnv,
    opts: LaunchOptions<'_>,
) -> Result<(LaunchPlan, String)> {
    let maybe_adapter = match agent_choice {
        Some(raw) => registry.validate_agent_choice(raw)?,
        None => None,
    };

    let guide = match maybe_adapter {
        Some(ref adapter) => adapter.render_guide(ctx),
        None => generic_coordination_guide(ctx),
    };

    let model = effective_opt(opts.model);
    let effort = effective_opt(opts.effort);

    if !explicit_cmd.is_empty() {
        if effective_prompt(prompt).is_some() {
            bail!(
                "--prompt cannot be combined with an explicit command. {}",
                prompt_needs_agent_hint(registry)
            );
        }
        if model.is_some() || effort.is_some() {
            bail!(
                "--model/--effort cannot be combined with an explicit command (`-- {}`): \
                 pass `--agent <id>` instead",
                explicit_cmd.join(" ")
            );
        }
        return Ok((
            LaunchPlan {
                command: explicit_cmd.to_vec(),
                extra_envs: Vec::new(),
                ..Default::default()
            },
            guide,
        ));
    }

    let prompt = effective_prompt(prompt);
    let plan = match maybe_adapter {
        Some(adapter) => {
            let mut plan = adapter.build_direct_launch(ctx, prompt)?;
            if opts.auto_approve {
                adapter.apply_auto_approve(&mut plan);
            }
            if model.is_some() || effort.is_some() {
                adapter.apply_model_effort(&mut plan, model, effort);
            }
            plan
        }
        // Never start a shell that silently drops a prompt (callers check this earlier, before
        // creating anything; this is the last line of defence).
        None if prompt.is_some() => bail!("{}", prompt_needs_agent_hint(registry)),
        None if model.is_some() || effort.is_some() => bail!(
            "--model/--effort need an agent adapter; pass `--agent <id>` (registered: {}) or `--prompt`",
            registry.agent_choices().join(", ")
        ),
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

    fn spawn_agent(
        agent: Option<&str>,
        cmd: &[&str],
        prompt: Option<&str>,
        parent: Option<(&str, Option<&str>)>,
    ) -> Result<Option<String>> {
        let cmd: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
        resolve_spawn_agent(&AgentRegistry::builtin_only(), agent, &cmd, prompt, parent)
    }

    #[test]
    fn spawn_agent_matrix() {
        let claude_parent = Some(("g1.t1", Some("claude")));
        let shell_parent = Some(("g1.t1", None));
        // 1. A command without a prompt runs as given (no agent inherited).
        assert_eq!(spawn_agent(None, &["cargo", "test"], None, claude_parent).unwrap(), None);
        // 2. Nothing at all: a shell, under any parent; a blank prompt is no prompt.
        assert_eq!(spawn_agent(None, &[], None, claude_parent).unwrap(), None);
        assert_eq!(spawn_agent(None, &[], Some("  \n"), shell_parent).unwrap(), None);
        assert_eq!(spawn_agent(None, &["true"], Some(""), claude_parent).unwrap(), None);
        // 3. --agent shell without a prompt: a shell.
        assert_eq!(spawn_agent(Some("shell"), &[], None, claude_parent).unwrap(), None);
        // 4. An explicit agent wins; unknown ones are refused.
        assert_eq!(
            spawn_agent(Some("codex"), &[], Some("p"), claude_parent).unwrap().as_deref(),
            Some("codex")
        );
        assert!(spawn_agent(Some("gpt-cli"), &[], None, claude_parent).is_err());
        // 5. A prompt without --agent inherits the parent's agent.
        assert_eq!(
            spawn_agent(None, &[], Some("p"), claude_parent).unwrap().as_deref(),
            Some("claude")
        );
        // 6. Never drop a prompt.
        for alias in ["shell", "sh", "bash", "zsh"] {
            let err = spawn_agent(Some(alias), &[], Some("p"), claude_parent).unwrap_err();
            assert!(err.to_string().contains("would ignore --prompt"), "{err}");
        }
        let err = spawn_agent(None, &["true"], Some("p"), claude_parent).unwrap_err();
        assert!(err.to_string().contains("cannot be combined"), "{err}");
        let err = spawn_agent(Some("claude"), &["true"], Some("p"), None).unwrap_err();
        assert!(err.to_string().contains("cannot be combined"), "{err}");
        let err = spawn_agent(None, &[], Some("p"), shell_parent).unwrap_err().to_string();
        assert!(err.contains("g1.t1 runs a plain shell"), "{err}");
        assert!(err.contains("--prompt needs an agent adapter") && err.contains("`--agent <id>`"), "{err}");
        assert!(spawn_agent(None, &[], Some("p"), None).is_err());
    }

    #[test]
    fn launch_plan_never_starts_a_shell_that_drops_a_prompt() {
        let reg = AgentRegistry::builtin_only();
        let ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t2".into(),
            parent_id: Some("g1.t1".into()),
            role: TaskRole::Worker,
            socket_path: None,
            cwd: None,
        };
        assert!(resolve_launch_plan(&reg, None, &[], Some("p"), &ctx).is_err());
        assert!(resolve_launch_plan(&reg, Some("shell"), &[], Some("p"), &ctx).is_err());
        assert!(resolve_launch_plan(&reg, None, &["true".into()], Some("p"), &ctx).is_err());
        let (plan, _) = resolve_launch_plan(&reg, None, &[], Some(" "), &ctx).unwrap();
        assert_eq!(plan.command, vec![default_shell()]);
        // A blank prompt reaches the agent as no prompt.
        let (plan, _) = resolve_launch_plan(&reg, Some("codex"), &[], Some(" "), &ctx).unwrap();
        assert_eq!(plan.command.len(), 3, "{:?}", plan.command);
    }

    #[test]
    fn auto_approve_injects_per_agent_bypass_for_newly_spawned_tasks() {
        let reg = AgentRegistry::builtin_only();
        let ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t2".into(),
            parent_id: Some("g1.t1".into()),
            role: TaskRole::Worker,
            socket_path: Some(PathBuf::from("/tmp/agstew-test/agstew.sock")),
            cwd: None,
        };

        let on = LaunchOptions { auto_approve: true, ..Default::default() };
        let off = LaunchOptions::default();

        let (agy_on, _) = resolve_launch_plan_with_options(&reg, Some("agy"), &[], Some("hi"), &ctx, on.clone()).unwrap();
        assert_eq!(agy_on.command[0], "agy");
        assert_eq!(agy_on.command[1], "--dangerously-skip-permissions");
        let (agy_off, _) = resolve_launch_plan_with_options(&reg, Some("agy"), &[], Some("hi"), &ctx, off.clone()).unwrap();
        assert!(!agy_off.command.iter().any(|a| a == "--dangerously-skip-permissions"));

        let (claude_on, _) = resolve_launch_plan_with_options(&reg, Some("claude"), &[], Some("hi"), &ctx, on.clone()).unwrap();
        assert_eq!(claude_on.command[0], "claude");
        assert_eq!(claude_on.command[1], "--dangerously-skip-permissions");
        let (claude_off, _) = resolve_launch_plan_with_options(&reg, Some("claude"), &[], Some("hi"), &ctx, off.clone()).unwrap();
        assert!(!claude_off.command.iter().any(|a| a == "--dangerously-skip-permissions"));

        let (codex_on, _) = resolve_launch_plan_with_options(&reg, Some("codex"), &[], Some("hi"), &ctx, on.clone()).unwrap();
        assert_eq!(codex_on.command[0], "codex");
        assert_eq!(codex_on.command[1], "--dangerously-bypass-approvals-and-sandbox");
        let (codex_off, _) = resolve_launch_plan_with_options(&reg, Some("codex"), &[], Some("hi"), &ctx, off.clone()).unwrap();
        assert!(!codex_off.command.iter().any(|a| a == "--dangerously-bypass-approvals-and-sandbox"));

        let (oc_on, _) = resolve_launch_plan_with_options(&reg, Some("opencode"), &[], Some("hi"), &ctx, on).unwrap();
        let cfg_raw = oc_on
            .extra_envs
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .map(|(_, v)| v.as_str())
            .expect("OPENCODE_CONFIG_CONTENT");
        let cfg: serde_json::Value = serde_json::from_str(cfg_raw).unwrap();
        assert_eq!(cfg["permission"], "allow");
        assert!(cfg["instructions"].is_array());
        let (oc_off, _) = resolve_launch_plan_with_options(&reg, Some("opencode"), &[], Some("hi"), &ctx, off).unwrap();
        let cfg_off_raw = oc_off
            .extra_envs
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .map(|(_, v)| v.as_str())
            .expect("OPENCODE_CONFIG_CONTENT");
        let cfg_off: serde_json::Value = serde_json::from_str(cfg_off_raw).unwrap();
        assert!(cfg_off.get("permission").is_none());
    }

    #[test]
    fn model_and_effort_map_across_builtin_and_custom_agents() {
        let mut reg = AgentRegistry::builtin_only();
        reg.register(std::sync::Arc::new(
            crate::agents::custom::DeclarativeAgentAdapter::from_spec(
                crate::agents::custom::DeclarativeAgentSpec {
                    id: "myagent".into(),
                    display_name: Some("My Agent".into()),
                    binary: "myagent-nonexistent-bin".into(),
                    aliases: vec![],
                    system_prompt_flag: None,
                    system_prompt_env: None,
                    prompt_flag: Some("--prompt".into()),
                    submit_key: None,
                    extra_args: vec![],
                    auto_approve_args: vec![],
                    model_flag: Some("--model".into()),
                    effort_flag: Some("--thinking".into()),
                    passthrough_subcommands: vec![],
                    session_id_env: None,
                    resume_args: vec![],
                },
            ),
        ));
        let ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t2".into(),
            parent_id: Some("g1.t1".into()),
            role: TaskRole::Worker,
            socket_path: Some(PathBuf::from("/tmp/agstew-test/agstew.sock")),
            cwd: None,
        };
        let opts = LaunchOptions {
            auto_approve: false,
            model: Some("sonnet"),
            effort: Some("high"),
        };

        // claude: --model + --effort
        let (claude, _) =
            resolve_launch_plan_with_options(&reg, Some("claude"), &[], Some("hi"), &ctx, opts.clone())
                .unwrap();
        assert!(claude.command.windows(2).any(|w| w == ["--model", "sonnet"]), "{:?}", claude.command);
        assert!(claude.command.windows(2).any(|w| w == ["--effort", "high"]), "{:?}", claude.command);
        assert_eq!(claude.command.last().unwrap(), "hi");

        // agy: --model + --effort
        let (agy, _) =
            resolve_launch_plan_with_options(&reg, Some("agy"), &[], Some("hi"), &ctx, opts.clone())
                .unwrap();
        assert!(agy.command.windows(2).any(|w| w == ["--model", "sonnet"]), "{:?}", agy.command);
        assert!(agy.command.windows(2).any(|w| w == ["--effort", "high"]), "{:?}", agy.command);

        // codex: -m + (-c model_reasoning_effort="high" OR --effort high)
        let (codex, _) =
            resolve_launch_plan_with_options(&reg, Some("codex"), &[], Some("hi"), &ctx, opts.clone())
                .unwrap();
        assert!(codex.command.windows(2).any(|w| w == ["-m", "sonnet"]), "{:?}", codex.command);
        let has_codex_effort = codex
            .command
            .windows(2)
            .any(|w| w == ["-c", "model_reasoning_effort=\"high\""] || w == ["--effort", "high"]);
        assert!(has_codex_effort, "{:?}", codex.command);
        assert_eq!(codex.command.last().unwrap(), "hi");

        // opencode: --model (effort ignored unless interactive opencode --help advertises one)
        let (oc, _) = resolve_launch_plan_with_options(
            &reg,
            Some("opencode"),
            &[],
            Some("hi"),
            &ctx,
            LaunchOptions {
                auto_approve: false,
                model: Some("anthropic/claude-sonnet"),
                effort: Some("high"),
            },
        )
        .unwrap();
        assert!(
            oc.command
                .windows(2)
                .any(|w| w == ["--model", "anthropic/claude-sonnet"]),
            "{:?}",
            oc.command
        );

        // custom adapter: configured model_flag & effort_flag
        let (custom, _) =
            resolve_launch_plan_with_options(&reg, Some("myagent"), &[], Some("hi"), &ctx, opts.clone())
                .unwrap();
        assert!(custom.command.windows(2).any(|w| w == ["--model", "sonnet"]), "{:?}", custom.command);
        assert!(custom.command.windows(2).any(|w| w == ["--thinking", "high"]), "{:?}", custom.command);

        // Refused for plain shell or explicit `-- <cmd>`
        assert!(resolve_launch_plan_with_options(&reg, Some("shell"), &[], None, &ctx, opts.clone()).is_err());
        assert!(resolve_launch_plan_with_options(&reg, None, &["echo".into()], None, &ctx, opts).is_err());

        // Blank values count as omitted (allowed for plain shell).
        let blank = LaunchOptions {
            auto_approve: false,
            model: Some("  "),
            effort: Some(""),
        };
        assert!(resolve_launch_plan_with_options(&reg, Some("shell"), &[], None, &ctx, blank).is_ok());
    }
}

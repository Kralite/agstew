use super::{
    generic_role_guide, is_passthrough_invocation, AgentAdapter, LaunchPlan, ShimExecPlan,
    TaskSessionEnv,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// User-extensible declarative agent profile loaded from `~/.agstew/agents/<id>.json`.
/// Allows adding future vendor CLIs (e.g. `gemini`, `aider`, `goose`, internal company CLIs)
/// without recompiling `agstew`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativeAgentSpec {
    pub id: String,
    pub display_name: Option<String>,
    pub binary: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Optional CLI flag accepting an inline system prompt (e.g. `"--append-system-prompt"` or `"--system-prompt"`).
    pub system_prompt_flag: Option<String>,
    /// Optional environment variable accepting the system prompt string (e.g. `"MYAGENT_SYSTEM_PROMPT"`).
    pub system_prompt_env: Option<String>,
    /// Optional CLI flag for initial task prompt (e.g. `"--prompt"` or `"-i"`); if omitted, passed positionally.
    pub prompt_flag: Option<String>,
    /// Optional chat submit key or chord (e.g. `"cmd+enter"`, `"ctrl+enter"`), defaulting to `"enter"`.
    pub submit_key: Option<String>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Optional CLI arguments injected on newly spawned tasks when `auto_approve` is enabled.
    #[serde(default)]
    pub auto_approve_args: Vec<String>,
    /// Optional CLI flag for model selection (e.g. `"--model"` or `"-m"`).
    #[serde(default)]
    pub model_flag: Option<String>,
    /// Optional CLI flag for reasoning effort (e.g. `"--effort"`). When omitted, agstew still
    /// dynamically probes `<binary> --help` for an effort flag.
    #[serde(default)]
    pub effort_flag: Option<String>,
    #[serde(default)]
    pub passthrough_subcommands: Vec<String>,
    /// Environment variable the agent sets for the commands it runs, holding its session id.
    #[serde(default)]
    pub session_id_env: Option<String>,
    /// Arguments that resume a session after a reboot, `{session_id}` standing for the id
    /// (e.g. `["--resume", "{session_id}"]`). Empty: restored agents start afresh.
    #[serde(default)]
    pub resume_args: Vec<String>,
}

pub struct DeclarativeAgentAdapter {
    spec: DeclarativeAgentSpec,
    display_name: String,
    aliases_static: Vec<String>,
    passthrough_static: Vec<String>,
    injection_desc: String,
}

impl DeclarativeAgentAdapter {
    pub fn from_spec(spec: DeclarativeAgentSpec) -> Self {
        let display_name = spec
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| spec.id.clone());
        let injection_desc = match (&spec.system_prompt_flag, &spec.system_prompt_env) {
            (Some(flag), _) => format!("Custom PATH shim (`{flag}`)"),
            (None, Some(env_key)) => format!("Custom PATH shim (`${env_key}`)"),
            (None, None) => "Custom PATH shim (AGSTEW_* env)".to_string(),
        };
        let aliases_static = spec.aliases.clone();
        let passthrough_static = spec.passthrough_subcommands.clone();
        Self {
            spec,
            display_name,
            aliases_static,
            passthrough_static,
            injection_desc,
        }
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read custom agent spec {:?}", path))?;
        let spec: DeclarativeAgentSpec = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse custom agent spec {:?}", path))?;
        Ok(Self::from_spec(spec))
    }
}

impl AgentAdapter for DeclarativeAgentAdapter {
    fn id(&self) -> &str {
        &self.spec.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn binary_name(&self) -> &str {
        &self.spec.binary
    }

    fn matches_alias(&self, candidate: &str) -> bool {
        self.aliases_static
            .iter()
            .any(|al| al.eq_ignore_ascii_case(candidate))
    }

    fn is_passthrough_subcommand(&self, first_arg: &str) -> bool {
        self.passthrough_static.iter().any(|p| p == first_arg)
    }

    fn wakeup_strategy(&self) -> &str {
        "Blocking or background `agstew wait --any` / `agstew inbox`"
    }

    fn injection_strategy(&self) -> &str {
        &self.injection_desc
    }

    fn is_builtin(&self) -> bool {
        false
    }

    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String {
        generic_role_guide(ctx)
    }

    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan> {
        let guide = self.render_guide(ctx);
        let mut command = vec![self.spec.binary.clone()];
        command.extend(self.spec.extra_args.iter().cloned());

        let mut extra_envs = Vec::new();
        if let Some(ref flag) = self.spec.system_prompt_flag {
            command.push(flag.clone());
            command.push(guide.clone());
        }
        if let Some(ref env_key) = self.spec.system_prompt_env {
            extra_envs.push((env_key.clone(), guide.clone()));
        }

        if let Some(p) = prompt {
            let effective_prompt =
                if self.spec.system_prompt_flag.is_none() && self.spec.system_prompt_env.is_none() {
                    format!("{guide}\n\nTask:\n{p}")
                } else {
                    p.to_string()
                };
            if let Some(ref pflag) = self.spec.prompt_flag {
                command.push(pflag.clone());
            }
            command.push(effective_prompt);
        }

        Ok(LaunchPlan {
            command,
            extra_envs,
            ..Default::default()
        })
    }

    fn apply_auto_approve(&self, plan: &mut LaunchPlan) {
        if plan.command.is_empty() || self.spec.auto_approve_args.is_empty() {
            return;
        }
        let mut insert_at = 1;
        for arg in &self.spec.auto_approve_args {
            if !plan.command.iter().any(|a| a == arg) {
                plan.command.insert(insert_at, arg.clone());
                insert_at += 1;
            }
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
        if let (Some(flag), Some(m)) = (
            self.spec.model_flag.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            model.map(str::trim).filter(|s| !s.is_empty()),
        ) {
            let eq_prefix = format!("{flag}=");
            if !plan.command.iter().any(|a| a == flag || a.starts_with(&eq_prefix)) {
                plan.command.insert(1, m.to_string());
                plan.command.insert(1, flag.to_string());
            }
        }
        if let Some(e) = effort.map(str::trim).filter(|s| !s.is_empty()) {
            let flag = self
                .spec
                .effort_flag
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| match super::effort::probe_agent_effort(self.binary_name()) {
                    super::effort::ProbeOutcome::Probed(caps) => caps.effort_flag,
                    super::effort::ProbeOutcome::Unavailable => None,
                });
            if let Some(flag) = flag {
                let eq_prefix = format!("{flag}=");
                if !plan.command.iter().any(|a| a == &flag || a.starts_with(&eq_prefix)) {
                    plan.command.insert(1, e.to_string());
                    plan.command.insert(1, flag);
                }
            }
        }
    }

    fn prepare_shim_exec(&self, ctx: &TaskSessionEnv, orig_args: &[String]) -> Result<ShimExecPlan> {
        let first_is_passthrough = orig_args
            .first()
            .is_some_and(|f| self.passthrough_static.iter().any(|p| p == f));
        if is_passthrough_invocation(self, orig_args) || first_is_passthrough {
            return Ok(ShimExecPlan {
                args: orig_args.to_vec(),
                extra_envs: Vec::new(),
            });
        }

        let guide = self.render_guide(ctx);
        let mut args = self.spec.extra_args.clone();
        let mut extra_envs = Vec::new();

        if let Some(ref flag) = self.spec.system_prompt_flag {
            if !orig_args.iter().any(|a| a == flag) {
                args.push(flag.clone());
                args.push(guide.clone());
            }
        }
        if let Some(ref env_key) = self.spec.system_prompt_env {
            extra_envs.push((env_key.clone(), guide));
        }

        args.extend_from_slice(orig_args);
        Ok(ShimExecPlan { args, extra_envs })
    }

    fn session_id_env(&self) -> Option<&str> {
        self.spec.session_id_env.as_deref().filter(|v| !v.trim().is_empty())
    }

    fn resume_args(&self, session_id: &str) -> Option<Vec<String>> {
        if self.spec.resume_args.is_empty() {
            return None;
        }
        Some(
            self.spec
                .resume_args
                .iter()
                .map(|a| a.replace("{session_id}", session_id))
                .collect(),
        )
    }

    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        super::submit::check_user_submit_override(&self.spec.id, home_dir)
            .or_else(|| self.spec.submit_key.clone())
            .unwrap_or_else(|| "enter".to_string())
    }

    fn to_info(&self) -> agstew_proto::AgentAdapterInfo {
        let home = super::submit::default_home_dir();
        agstew_proto::AgentAdapterInfo {
            id: self.spec.id.clone(),
            display_name: self.display_name.clone(),
            binary: self.spec.binary.clone(),
            aliases: self.aliases_static.clone(),
            wakeup_strategy: self.wakeup_strategy().to_string(),
            injection_strategy: self.injection_strategy().to_string(),
            submit_key: self.resolve_submit_key(&home),
            builtin: false,
            resume: self.resume_strategy(),
        }
    }
}

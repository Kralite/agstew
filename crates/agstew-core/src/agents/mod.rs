pub mod agy;
pub mod claude;
pub mod codex;
pub mod codex_wake;
pub mod custom;
pub mod effort;
pub mod opencode;
pub mod submit;

use agstew_proto::{
    AgentAdapterInfo, TaskRole, ENV_GROUP_ID, ENV_PARENT_ID, ENV_ROLE, ENV_SOCKET, ENV_TASK_ID,
};
use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Runtime session context passed into an `AgentAdapter` when generating prompts,
/// building direct launch plans, or transforming in-pane shim invocations.
#[derive(Debug, Clone)]
pub struct TaskSessionEnv {
    pub group_id: String,
    pub task_id: String,
    pub parent_id: Option<String>,
    pub role: TaskRole,
    pub socket_path: Option<PathBuf>,
    /// The task's working directory: picks the project whose preferences apply (`prefs`).
    pub cwd: Option<PathBuf>,
}

impl TaskSessionEnv {
    pub fn from_process_env() -> Option<Self> {
        let task_id = std::env::var(ENV_TASK_ID)
            .ok()
            .filter(|s| !s.trim().is_empty())?;
        let group_id = std::env::var(ENV_GROUP_ID)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "default".to_string());
        let parent_id = std::env::var(ENV_PARENT_ID)
            .ok()
            .filter(|s| !s.trim().is_empty());
        let role = match std::env::var(ENV_ROLE).ok().as_deref() {
            Some("steward") => TaskRole::Steward,
            _ => TaskRole::Worker,
        };
        let socket_path = std::env::var(ENV_SOCKET)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        Some(Self {
            group_id,
            task_id,
            parent_id,
            role,
            socket_path,
            cwd: std::env::current_dir().ok(),
        })
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.socket_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".agstew"))
            })
            .unwrap_or_else(|| PathBuf::from("/tmp/.agstew"))
    }

    /// Path to the daemon's `settings.json` for this task's socket (mirrors
    /// `agstew_server::settings_path_for`).
    pub fn settings_path(&self) -> PathBuf {
        let home_dir = submit::default_home_dir().join(".agstew");
        let home_settings = home_dir.join("settings.json");
        let Some(sock) = self.socket_path.as_deref() else {
            return home_settings;
        };
        let home_sock = home_dir.join("agstew.sock");
        if sock == home_sock {
            return home_settings;
        }
        let dir = sock.parent().unwrap_or_else(|| Path::new("/tmp"));
        let beside = dir.join("settings.json");
        if beside == home_settings {
            let name = sock
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            dir.join(format!("settings-{name}.json"))
        } else {
            beside
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LaunchPlan {
    pub command: Vec<String>,
    pub extra_envs: Vec<(String, String)>,
    /// The agent's own session id when agstew chose it up front (Claude `--session-id`).
    pub session_id: Option<String>,
}

/// A random RFC 4122 version 4 UUID (lowercase, hyphenated).
pub fn new_uuid_v4() -> String {
    use std::io::Read;
    let mut b = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok();
    if !filled {
        // No /dev/urandom: time and pid are still unique enough for a session id.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b[..16].copy_from_slice(&(t ^ ((std::process::id() as u128) << 64)).to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Environment variables through which agents tell the commands they run their own session
/// id. agstew removes them from every pane's environment (a daemon started from inside an
/// agent would otherwise pass its session id to every task).
pub const AGENT_SESSION_ENV_VARS: [&str; 3] = [
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
];

#[derive(Debug, Clone, Default)]
pub struct ShimExecPlan {
    pub args: Vec<String>,
    pub extra_envs: Vec<(String, String)>,
}

/// Pluggable vendor/custom CLI Agent integration contract.
/// Adding support for a new CLI agent requires only implementing this trait (or placing a
/// declarative JSON spec in `~/.agstew/agents/<id>.json`) and registering it in `AgentRegistry`.
pub trait AgentAdapter: Send + Sync {
    /// Canonical lowercase identifier (e.g. "claude", "agy", "codex", "opencode").
    fn id(&self) -> &str;

    /// Human-readable display name.
    fn display_name(&self) -> &str;

    /// Short, human-friendly name shown on TUI task cards (e.g. "Claude Code", "Codex").
    /// Defaults to [`display_name`](Self::display_name); a custom adapter without a
    /// `display_name` therefore shows its `id`.
    fn card_label(&self) -> &str {
        self.display_name()
    }

    /// Underlying CLI binary name on `PATH`.
    fn binary_name(&self) -> &str;

    /// Accepted CLI `--agent` aliases (e.g. `["claudecode", "claude-code"]`).
    fn aliases(&self) -> &[&str] {
        &[]
    }

    fn matches_alias(&self, candidate: &str) -> bool {
        self.aliases()
            .iter()
            .any(|al| al.eq_ignore_ascii_case(candidate))
    }

    /// Management subcommands that must bypass prompt/flag injection (`mcp`, `auth`, `models`, etc.).
    fn passthrough_subcommands(&self) -> &[&str] {
        &[]
    }

    /// Whether `first_arg` is a management subcommand that must bypass injection and agent
    /// registration. Adapters whose list is not `'static` (e.g. declarative JSON agents) override this.
    fn is_passthrough_subcommand(&self, first_arg: &str) -> bool {
        self.passthrough_subcommands().contains(&first_arg)
    }

    /// Short human-readable summary of how this agent wakes up on subtask events.
    fn wakeup_strategy(&self) -> &str;

    /// Short human-readable summary of how `agstew` silently injects coordination context.
    fn injection_strategy(&self) -> &str;

    /// Whether this adapter is compiled-in (`true`) or loaded from user config (`false`).
    fn is_builtin(&self) -> bool {
        true
    }

    /// Render the dynamic Steward / Worker coordination guide tailored to this agent, without
    /// the user's preferences (see `render_guide`).
    fn render_role_guide(&self, ctx: &TaskSessionEnv) -> String;

    /// The full guide injected into the agent: its role guide, then the user's local
    /// preferences that apply to the task (`crate::prefs`), then the guide fragments of the
    /// enabled plugins (`crate::plugins`).
    fn render_guide(&self, ctx: &TaskSessionEnv) -> String {
        with_prefs(self.render_role_guide(ctx), ctx, Some(self.id()))
    }

    /// Build command + extra env vars when `agstew` directly spawns this agent (`--agent <id>`).
    fn build_direct_launch(&self, ctx: &TaskSessionEnv, prompt: Option<&str>) -> Result<LaunchPlan>;

    /// Apply this agent's auto-approve / skip-permissions flag or config to a newly spawned
    /// [`LaunchPlan`] when `DaemonSettings::auto_approve` is enabled.
    fn apply_auto_approve(&self, _plan: &mut LaunchPlan) {}

    /// Apply explicit `--model` and/or `--effort` overrides to a [`LaunchPlan`] (both on fresh
    /// spawn and on reboot/resume). No-op for flags this agent does not support.
    fn apply_model_effort(
        &self,
        _plan: &mut LaunchPlan,
        _model: Option<&str>,
        _effort: Option<&str>,
    ) {
    }

    /// Transform `(args, extra_envs)` when the user invokes `<binary>` inside an `agstew` shell pane.
    fn prepare_shim_exec(&self, ctx: &TaskSessionEnv, orig_args: &[String]) -> Result<ShimExecPlan>;

    /// Environment variable the agent sets for the commands it runs (its tool calls), holding
    /// its own session id; `agstew` calls made from inside the agent report it to the daemon,
    /// so the session can be resumed after a reboot.
    fn session_id_env(&self) -> Option<&str> {
        None
    }

    /// Arguments that resume the agent's session `session_id`, added to its launch command.
    /// `None`: the agent cannot resume a session by id (a restore starts it afresh).
    fn resume_args(&self, _session_id: &str) -> Option<Vec<String>> {
        None
    }

    /// Launch plan that resumes `session_id` (direct launch, no prompt, plus
    /// [`resume_args`](Self::resume_args)); `None` when the agent cannot resume.
    fn build_resume_launch(&self, ctx: &TaskSessionEnv, session_id: &str) -> Result<Option<LaunchPlan>> {
        let Some(extra) = self.resume_args(session_id) else {
            return Ok(None);
        };
        let mut plan = self.build_direct_launch(ctx, None)?;
        plan.command.extend(extra);
        plan.session_id = Some(session_id.to_string());
        Ok(Some(plan))
    }

    /// One-line description of how a session is resumed, for `agstew agents` and docs.
    fn resume_strategy(&self) -> String {
        match self.resume_args("<id>") {
            Some(args) => format!("`{} {}`", self.binary_name(), args.join(" ")),
            None => "not supported: restarted with a context prompt".to_string(),
        }
    }

    /// Optional host-level hook registration executed during `agstew install` (e.g. `agy` `hooks.json`).
    fn install_host_hooks(
        &self,
        _agstew_bin: &Path,
        _home_dir: &Path,
        _override_path: Option<&Path>,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Optional lifecycle hook payload emitter (`agstew hook <event>`).
    fn render_hook_output(&self, _event: &str, _ctx: Option<&TaskSessionEnv>) -> Option<String> {
        None
    }

    /// Resolve the active chat/prompt submit key or chord for this agent (e.g. `"enter"`,
    /// `"cmd+enter"`, `"ctrl+enter"`, `"ctrl+x ctrl+s"`), inspecting local agent keybinding configs.
    fn resolve_submit_key(&self, home_dir: &Path) -> String {
        submit::check_user_submit_override(self.id(), home_dir)
            .unwrap_or_else(|| "enter".to_string())
    }

    /// Resolve the exact PTY byte frame(s) that trigger message submission in this agent.
    fn resolve_submit_frames(&self, home_dir: &Path) -> Vec<Vec<u8>> {
        submit::encode_key_spec_to_frames(&self.resolve_submit_key(home_dir))
    }

    fn to_info(&self) -> AgentAdapterInfo {
        let home = submit::default_home_dir();
        AgentAdapterInfo {
            id: self.id().to_string(),
            display_name: self.display_name().to_string(),
            binary: self.binary_name().to_string(),
            aliases: self.aliases().iter().map(|s| (*s).to_string()).collect(),
            wakeup_strategy: self.wakeup_strategy().to_string(),
            injection_strategy: self.injection_strategy().to_string(),
            submit_key: self.resolve_submit_key(&home),
            builtin: self.is_builtin(),
            resume: self.resume_strategy(),
        }
    }
}

pub fn has_help_or_version_flag(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "-h" | "--help" | "-V" | "--version" | "-v" | "help" | "version"
        )
    })
}

pub fn is_passthrough_invocation(adapter: &dyn AgentAdapter, args: &[String]) -> bool {
    if has_help_or_version_flag(args) {
        return true;
    }
    if let Some(first) = args.first() {
        if adapter.is_passthrough_subcommand(first) {
            return true;
        }
    }
    false
}

/// Shared registry of all built-in + user-defined (`~/.agstew/agents/*.json`) Agent adapters.
#[derive(Clone)]
pub struct AgentRegistry {
    adapters: Vec<Arc<dyn AgentAdapter>>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::with_default_dirs()
    }
}

impl AgentRegistry {
    pub fn builtin_only() -> Self {
        let adapters: Vec<Arc<dyn AgentAdapter>> = vec![
            Arc::new(claude::ClaudeAdapter),
            Arc::new(agy::AgyAdapter),
            Arc::new(codex::CodexAdapter),
            Arc::new(opencode::OpenCodeAdapter),
        ];
        Self { adapters }
    }

    pub fn with_default_dirs() -> Self {
        let mut reg = Self::builtin_only();
        if let Ok(home) = std::env::var("HOME") {
            let user_agents_dir = PathBuf::from(home).join(".agstew").join("agents");
            let _ = reg.load_custom_dir(&user_agents_dir);
        }
        reg
    }

    pub fn with_runtime_dir(runtime_dir: &Path) -> Self {
        let mut reg = Self::with_default_dirs();
        let local_agents_dir = runtime_dir.join("agents");
        let _ = reg.load_custom_dir(&local_agents_dir);
        reg
    }

    pub fn load_custom_dir(&mut self, dir: &Path) -> Result<usize> {
        if !dir.is_dir() {
            return Ok(0);
        }
        let mut loaded = 0usize;
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok().map(|d| d.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect();
        entries.sort();

        for path in entries {
            if let Ok(custom_adapter) = custom::DeclarativeAgentAdapter::from_file(&path) {
                self.register(Arc::new(custom_adapter));
                loaded += 1;
            }
        }
        Ok(loaded)
    }

    pub fn register(&mut self, adapter: Arc<dyn AgentAdapter>) {
        // Replace existing adapter if same id so custom profiles can override built-ins if desired
        self.adapters.retain(|a| a.id() != adapter.id());
        self.adapters.push(adapter);
    }

    pub fn adapters(&self) -> &[Arc<dyn AgentAdapter>] {
        &self.adapters
    }

    pub fn resolve(&self, name_or_alias: &str) -> Option<Arc<dyn AgentAdapter>> {
        let needle = name_or_alias.trim().to_ascii_lowercase();
        if needle.is_empty() || matches!(needle.as_str(), "shell" | "sh" | "bash" | "zsh") {
            return None;
        }
        self.adapters
            .iter()
            .find(|a| {
                a.id().eq_ignore_ascii_case(&needle)
                    || a.binary_name().eq_ignore_ascii_case(&needle)
                    || a.matches_alias(&needle)
            })
            .cloned()
    }

    pub fn find_by_binary(&self, binary_name: &str) -> Option<Arc<dyn AgentAdapter>> {
        self.adapters
            .iter()
            .find(|a| a.binary_name() == binary_name)
            .cloned()
    }

    pub fn validate_agent_choice(&self, raw: &str) -> Result<Option<Arc<dyn AgentAdapter>>> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "shell" | "sh" | "bash" | "zsh"
            )
        {
            return Ok(None);
        }
        self.resolve(trimmed).map(Some).ok_or_else(|| {
            anyhow!(
                "unknown agent '{}'; registered agents: {}",
                trimmed,
                self.agent_choices().join(", ")
            )
        })
    }

    /// Every value `--agent` accepts: `shell`, then each registered adapter id.
    pub fn agent_choices(&self) -> Vec<&str> {
        std::iter::once("shell")
            .chain(self.adapters.iter().map(|a| a.id()))
            .collect()
    }
}

/// Steward-side guidance on when to delegate to a subtask vs. doing the work itself, shared by
/// every adapter guide and placed first in it. [`STEWARD_TURN_REMINDER`] repeats its core with
/// every user prompt where the agent has a per-prompt hook.
pub const STEWARD_DELEGATION_RULE: &str = "Delegation first: you are the coordinator. Before acting on a request, and again whenever the work turns out bigger than it looked, decide whether to spawn. Spawn by default when any of these holds: it will take more than about 3 tool calls; it repeats over a list of items (files, documents, links, PRs, hosts), however simple each one is; it has two or more independent parts; it will keep you busy for more than a few minutes; or it changes the system (installs, uninstalls, upgrades). This applies equally to non-code work: lookups, reading or extracting from documents, research, writing. Keep your own scouting to 1–2 calls that size the job; once it shows a list or more work than that, stop and spawn with what you found (paths, ids), even if you have already started. Do it yourself only for a single short answer, or a step that strictly needs the previous result in your own context. Right after spawning, tell the user what you spawned. Your own part is splitting the work, combining the results and making the judgment calls. Spawning also fits a long command (run it as a subtask with `-- <cmd>`), work that would flood your context with output you only need a conclusion from, work that needs another agent (`--agent ...`) or isolation (`--worktree <name>` whenever subtasks may edit the same files), and work the user would want to watch or step into in its own pane. Split by independently checkable deliverables, not sequential steps, and run independent ones in parallel. A subtask sees only its `--prompt`: state the goal, scope, what is ruled out, how to verify, and what its final `agstew report --status done` must contain (workers' own guides already tell them to keep long waits in the background, so you need not repeat that). After spawning, keep working or talking to the user; do not redo delegated work, but spot-check results that matter.";

/// How `agstew spawn` picks the agent for a `--prompt`; follows the spawn command in every steward
/// guide (and the generic one), so agents never rely on a prompt that a plain shell would drop.
pub const SPAWN_AGENT_RULE: &str = "Without `--agent`, a subtask spawned with `--prompt` runs the agent you are running yourself (its parent's). A `--prompt` needs an agent: a spawn that would start a plain shell with it (`--agent shell`, a `-- <cmd>`, or no `--agent` while you run in a plain shell) is refused with an error and creates nothing; for a command, pass `-- <cmd>` without `--prompt`. The `spawned task=...` line names the `agent=` that runs.";

/// The one line added to every prompt the user sends Main (the steward), through the agent's
/// per-prompt hook (`agstew hook user-prompt-submit`), unless `delegation_reminder` is off.
/// Workers never get it.
pub const STEWARD_TURN_REMINDER: &str = "[agstew] Main: spawn if this takes more than ~3 tool calls, repeats over a list, has independent parts or changes the system — code or not; scout with 1–2 calls at most, then delegate.";

/// Steward-side completion rule shared by every adapter guide (prevents premature summaries).
pub const STEWARD_COMPLETION_RULE: &str = "Completion rule: a subtask is finished ONLY after you receive `event=report status=done` or `event=exited` for it. `running`/`idle` status, progress lines and card summaries are NOT results. `event=status status=idle` means a subtask went quiet WITHOUT reporting (a fallback wake-up): read `agstew logs <id> --tail 80`; if it really finished, `agstew send <id>` asking it to run `agstew report --status done \"<result>\"` (or use its output), otherwise keep waiting. Before writing any final summary, run `agstew status` and confirm every subtask you dispatched is `done` or `alive=false`; if any is still running, keep waiting instead of summarizing. Then read full results via `agstew inbox` (and `agstew logs <id> --tail 80` if a report is too terse). When the user closes a subtask no event is sent; if `agstew watch` / `Monitor` ends for that reason, do not comment on it. Notifications are for the user (the 🔔 in the TUI): a subtask's `done` report to you and a failed exit already appear there as infos, and a `blocked` question you leave unanswered for 10 minutes becomes a decision, so do not raise those again. When the user (not you) has to decide something, raise it with `agstew notify raise --kind decision \"<one-line question>\" \"<details>\"` and tell them in chat too; once it is settled, `agstew notify ack <id> --reason \"<why>\"` (`agstew notify list` shows the ids). If the user has turned notifications off, `raise` fails with \"not raised: the user turned notifications off\": then ask only in the chat.";

/// Steward-side rule for handling a `blocked` subtask whose decision requires the user (not Main
/// alone): invoke the agent's native interactive ask-human / multiple-choice tool (`native_tool`)
/// in addition to raising a decision notification, then forward the user's answer via `agstew reply`.
/// Custom or plain-shell stewards (`None`) present clear numbered options in chat.
pub fn steward_ask_human_rule(native_tool: Option<&str>) -> String {
    match native_tool {
        Some(tool) => format!(
            "Blocked subtasks needing a user decision: when a subtask reports `status=blocked` and the choice requires the user (not something you can decide alone), raise `agstew notify raise --kind decision \"<one-line question>\" \"<details>\"` (unless notifications are off) AND invoke your native `{tool}` tool with concrete multiple-choice options so the user can pick interactively (fall back to clear numbered options in chat if `{tool}` is unavailable). Once the user answers, forward their decision with `agstew reply <id> \"...\"` and ack the notification."
        ),
        None => "Blocked subtasks needing a user decision: when a subtask reports `status=blocked` and the choice requires the user (not something you can decide alone), raise `agstew notify raise --kind decision \"<one-line question>\" \"<details>\"` (unless notifications are off) AND present clear numbered options in chat so the user can pick. Once the user answers, forward their decision with `agstew reply <id> \"...\"` and ack the notification.".to_string(),
    }
}

/// Worker-side completion rule shared by every adapter guide.
pub const WORKER_DONE_RULE: &str = "IMPORTANT, this is the only way the steward learns you finished: end EVERY task, including follow-up instructions sent to you later, by running `agstew report --status done \"<complete final result>\"` as your very LAST action, after all work and final output are complete. The message must contain your full final result (key findings, numbers, files changed, conclusions) because it is all the steward sees; do not print anything after it. Use `agstew card --summary \"...\"` for progress (it does not wake the steward); never use `agstew report` for intermediate progress.";

/// How a Claude Code worker keeps a long wait off its own turn (see [`worker_long_wait_rule`]).
pub const LONG_WAIT_HOW_CLAUDE: &str = "run them in the background with the Bash tool's `run_in_background: true` (you are notified when the command exits, whatever its exit code), or with `Monitor` on a command that prints a line for every end state (call ToolSearch with query \"select:Monitor\" first)";
/// How an Antigravity (`agy`) worker does it.
pub const LONG_WAIT_HOW_AGY: &str = "run them as an Antigravity Background Task (`run_command` with `WaitMsBeforeAsync: 500`); Reactive Wakeup wakes you when the command exits, whatever its exit code";
/// How any other agent (Codex, OpenCode, custom, plain) does it: through agstew itself, whose
/// `exited` event (with the exit code) reaches the task that spawned the command.
pub const LONG_WAIT_HOW_AGSTEW: &str = "run them as your own agstew subtask (`agstew spawn --title \"<what>\" -- sh -c '<cmd>'`), whose `event=exited` (with the exit code) reaches you through `agstew inbox`, which you check between other steps, or `agstew wait --any --timeout 300` once nothing else is left to do";

/// Worker-side rule for long waits, worded with the agent's own background facility (`how`).
pub fn worker_long_wait_rule(how: &str) -> String {
    format!(
        "Long waits (CI runs, release pipelines, builds or test suites that take minutes) must not block you: {how}. Cover both success and failure end states, and keep working or report in the meantime; if you report before the result, say what is still pending."
    )
}

/// Shared by every guide (added after the role guide by [`with_prefs`]): an agent whose agstew
/// calls cannot reach the daemon must not "repair" it. The pane's daemon runs (it holds the
/// pane); the error almost always means a sandbox, and agstew already refuses to start a
/// second daemon from a pane.
pub const DAEMON_UNREACHABLE_RULE: &str = "If an agstew command fails with `cannot reach the agstew daemon socket`, do not try to repair it: never run `agstew start`, `agstew restart`, `agstew stop` or `agstew daemon run` for it, and never delete the socket or `daemon.lock`. Your pane's daemon is still running; something around you (usually your sandbox) blocks the socket. Tell the user, quoting the error, so they can let `agstew` run outside the sandbox.";

/// Whether `steward_picks_model` is enabled for `ctx` (read from the daemon's `settings.json`,
/// defaulting to `true` when the file or field is absent).
pub fn steward_picks_model_enabled(ctx: &TaskSessionEnv) -> bool {
    let path = ctx.settings_path();
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("steward_picks_model").and_then(|x| x.as_bool()))
        .unwrap_or(true)
}

/// Append the Steward model/effort guidance (when `steward_picks_model` is on), the shared
/// [`DAEMON_UNREACHABLE_RULE`], the user's preferences section (`crate::prefs`) and the enabled
/// plugins' guide fragments for `agent` (`crate::plugins`) to a role guide.
pub fn with_prefs(guide: String, ctx: &TaskSessionEnv, agent: Option<&str>) -> String {
    let home = submit::default_home_dir();
    let model_effort_line = if ctx.role == TaskRole::Steward && steward_picks_model_enabled(ctx) {
        format!("\n- {}", effort::render_steward_model_effort_rule())
    } else {
        String::new()
    };
    format!(
        "{guide}{model_effort_line}\n- {DAEMON_UNREACHABLE_RULE}\n{}{}",
        crate::prefs::guide_section(&home, ctx.cwd.as_deref(), ctx.role),
        crate::plugins::guide_section(&home, ctx.role, agent)
    )
}

/// The guide for a task without a (known) agent adapter, including the user's preferences.
pub fn generic_coordination_guide(ctx: &TaskSessionEnv) -> String {
    with_prefs(generic_role_guide(ctx), ctx, None)
}

/// The agent-neutral role guide (used by custom adapters and plain tasks).
pub fn generic_role_guide(ctx: &TaskSessionEnv) -> String {
    match ctx.role {
        TaskRole::Steward => format!(
            "[agstew steward] group={} task={}\n\
             - {STEWARD_DELEGATION_RULE}\n\
             - Spawn subtasks: `agstew spawn --title \"...\" [--agent claude|agy|codex|opencode|shell] [--model <model>] [--effort <level>] [--prompt \"...\"] [--worktree <name>] [-- <cmd>]`. {SPAWN_AGENT_RULE}\n\
             - Event wakeup: Claude Code `Monitor` -> `agstew watch`; Antigravity `agy` Background Task (`WaitMsBeforeAsync: 500`, `BypassSandbox: true`) -> `agstew wait --any`; others -> `agstew wait --any` / `agstew inbox`\n\
             - Plain-text inspection: `agstew status` (shows `alive` & `waiting_mailbox`), `agstew inbox`, `agstew logs <id> --tail 30`\n\
             - Dispatching to an existing subtask (check `agstew status` first):\n\
               * `waiting_mailbox=true` (blocked inside `agstew wait`): use `agstew reply <id> \"...\"` (mailbox delivery).\n\
               * `alive=true` & `waiting_mailbox=false` (interactive agent finished prior turn, idle at prompt, or running and you want to steer/queue a follow-up): use `agstew send <id> \"...\"`.\n\
               * `alive=false` (one-shot process already exited): use `agstew spawn` to start a new subtask.\n\
             - {STEWARD_COMPLETION_RULE}\n\
             - {ask_human}",
            ctx.group_id,
            ctx.task_id,
            ask_human = steward_ask_human_rule(None)
        ),
        TaskRole::Worker => {
            let parent = ctx.parent_id.as_deref().unwrap_or("steward");
            format!(
                "[agstew worker] group={} task={} parent={parent}\n\
                 - {WORKER_DONE_RULE}\n\
                 - Update card progress: `agstew card --status working --summary \"...\"`\n\
                 - Ask {parent} when blocked: `agstew report --status blocked \"...\"` then `agstew wait`\n\
                 - {}",
                ctx.group_id, ctx.task_id, worker_long_wait_rule(LONG_WAIT_HOW_AGSTEW)
            )
        }
    }
}

#[cfg(test)]
mod daemon_rule_tests {
    use super::*;

    #[test]
    fn every_guide_says_not_to_repair_an_unreachable_daemon() {
        for role in [TaskRole::Steward, TaskRole::Worker] {
            let ctx = TaskSessionEnv {
                group_id: "g1".into(),
                task_id: "g1.t2".into(),
                parent_id: Some("g1.t1".into()),
                role,
                socket_path: Some(PathBuf::from("/tmp/agstew-test.sock")),
                cwd: None,
            };
            let reg = AgentRegistry::default();
            for a in reg.adapters() {
                assert!(a.render_guide(&ctx).contains(DAEMON_UNREACHABLE_RULE), "{} {role:?}", a.id());
            }
            assert!(generic_coordination_guide(&ctx).contains(DAEMON_UNREACHABLE_RULE));
        }
        assert!(DAEMON_UNREACHABLE_RULE.contains("cannot reach the agstew daemon socket"));
    }

    #[test]
    fn steward_guides_specify_native_ask_human_tool_and_reply_flow() {
        let steward_ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t1".into(),
            parent_id: None,
            role: TaskRole::Steward,
            socket_path: Some(PathBuf::from("/tmp/agstew-test.sock")),
            cwd: None,
        };
        let worker_ctx = TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t2".into(),
            parent_id: Some("g1.t1".into()),
            role: TaskRole::Worker,
            socket_path: Some(PathBuf::from("/tmp/agstew-test.sock")),
            cwd: None,
        };
        let reg = AgentRegistry::builtin_only();
        let expected = [
            ("agy", "ask_question"),
            ("claude", "AskUserQuestion"),
            ("codex", "request_user_input"),
            ("opencode", "question"),
        ];
        for (id, tool) in expected {
            let adapter = reg.resolve(id).unwrap();
            let guide = adapter.render_role_guide(&steward_ctx);
            assert!(
                guide.contains(&format!("invoke your native `{tool}` tool")),
                "{id}: missing native tool `{tool}`:\n{guide}"
            );
            assert!(
                guide.contains(&format!("fall back to clear numbered options in chat if `{tool}` is unavailable")),
                "{id}: missing chat fallback:\n{guide}"
            );
            assert!(
                guide.contains("agstew notify raise --kind decision")
                    && guide.contains("agstew reply <id>"),
                "{id}: missing notify/reply flow:\n{guide}"
            );
            for (_, other_tool) in expected.iter().filter(|(oid, _)| *oid != id) {
                assert!(
                    !guide.contains(&format!("`{other_tool}`")),
                    "{id}: must not mention another agent's tool `{other_tool}`:\n{guide}"
                );
            }
            let worker = adapter.render_role_guide(&worker_ctx);
            assert!(
                !worker.contains("Blocked subtasks needing a user decision"),
                "{id}: worker guide must not contain steward ask-human rule:\n{worker}"
            );
        }

        // Generic / custom steward guide uses numbered options in chat without vendor tool names.
        let generic = generic_role_guide(&steward_ctx);
        assert!(generic.contains("Blocked subtasks needing a user decision"), "{generic}");
        assert!(generic.contains("present clear numbered options in chat"), "{generic}");
        assert!(generic.contains("agstew reply <id>"), "{generic}");
        for (_, tool) in expected {
            assert!(!generic.contains(&format!("`{tool}`")), "generic must not mention `{tool}`");
        }
        assert!(
            !generic_role_guide(&worker_ctx).contains("Blocked subtasks needing a user decision")
        );
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    fn ctx() -> TaskSessionEnv {
        TaskSessionEnv {
            group_id: "g1".into(),
            task_id: "g1.t2".into(),
            parent_id: Some("g1.t1".into()),
            role: TaskRole::Worker,
            socket_path: Some(PathBuf::from("/tmp/agstew-test.sock")),
            cwd: None,
        }
    }

    fn resume(agent: &str) -> Option<Vec<String>> {
        let reg = AgentRegistry::default();
        let a = reg.resolve(agent).unwrap();
        a.build_resume_launch(&ctx(), "SID-123").unwrap().map(|p| {
            assert_eq!(p.session_id.as_deref(), Some("SID-123"));
            p.command
        })
    }

    #[test]
    fn claude_resumes_by_id_with_the_guide_and_without_a_new_session_id() {
        let cmd = resume("claude").unwrap();
        assert_eq!(cmd[0], "claude");
        assert!(cmd.windows(2).any(|w| w == ["--resume", "SID-123"]), "{cmd:?}");
        assert!(cmd.iter().any(|a| a == "--append-system-prompt"), "{cmd:?}");
        assert!(cmd.iter().any(|a| a == "--settings"), "SessionStart hook: {cmd:?}");
        assert!(!cmd.iter().any(|a| a == "--session-id"), "{cmd:?}");
        // A new task gets a fresh id it can be resumed with.
        let reg = AgentRegistry::default();
        let p = reg.resolve("claude").unwrap().build_direct_launch(&ctx(), Some("hi")).unwrap();
        let id = p.session_id.clone().unwrap();
        assert!(p.command.windows(2).any(|w| w[0] == "--session-id" && w[1] == id), "{:?}", p.command);
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn codex_resumes_with_its_subcommand_after_the_options() {
        let cmd = resume("codex").unwrap();
        assert_eq!(cmd[0], "codex");
        let n = cmd.len();
        assert_eq!(&cmd[n - 2..], ["resume", "SID-123"], "{cmd:?}");
        // Guide options stay before the subcommand.
        assert!(cmd[..n - 2].iter().any(|a| a == "-c"), "{cmd:?}");
    }

    #[test]
    fn agy_resumes_its_conversation() {
        let cmd = resume("agy").unwrap();
        assert_eq!(cmd[0], "agy");
        assert!(cmd.ends_with(&["--conversation".to_string(), "SID-123".to_string()]), "{cmd:?}");
    }

    #[test]
    fn opencode_cannot_resume_by_id() {
        assert!(resume("opencode").is_none());
        let reg = AgentRegistry::default();
        assert!(reg.resolve("opencode").unwrap().resume_strategy().starts_with("not supported"));
    }

    #[test]
    fn session_env_vars_are_the_ones_stripped_from_panes() {
        let reg = AgentRegistry::default();
        for a in reg.adapters() {
            if let Some(var) = a.session_id_env() {
                assert!(AGENT_SESSION_ENV_VARS.contains(&var), "{var} must not leak into child panes");
            }
        }
    }
}

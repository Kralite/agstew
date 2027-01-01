use serde::{Deserialize, Serialize};

pub type GroupId = String;
pub type TaskId = String;

static BUILD_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Record the version this build reports (the `agstew` binary sets it first thing: see
/// `crates/agstew-cli/build.rs`, e.g. `0.1.6-dev.12+g32d6278` between releases).
pub fn set_build_version(version: &str) {
    let _ = BUILD_VERSION.set(version.to_string());
}

/// The version this build reports (`agstew --version`, the TUI's top bar, saved snapshots):
/// what [`set_build_version`] recorded, else the crate version.
pub fn build_version() -> &'static str {
    BUILD_VERSION.get().map(String::as_str).unwrap_or(env!("CARGO_PKG_VERSION"))
}

pub const ENV_SOCKET: &str = "AGSTEW_SOCKET";
pub const ENV_GROUP_ID: &str = "AGSTEW_GROUP_ID";
pub const ENV_TASK_ID: &str = "AGSTEW_TASK_ID";
pub const ENV_PARENT_ID: &str = "AGSTEW_PARENT_ID";
pub const ENV_ROLE: &str = "AGSTEW_ROLE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRole {
    Steward,
    Worker,
}

impl TaskRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Steward => "steward",
            Self::Worker => "worker",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    Idle,
    Blocked,
    Done,
    Exited,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Exited => "exited",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" | "working" | "active" => Some(Self::Running),
            "idle" | "waiting" | "ready" => Some(Self::Idle),
            "blocked" | "stuck" | "need_input" => Some(Self::Blocked),
            "done" | "completed" | "finished" | "ok" => Some(Self::Done),
            "exited" | "stopped" | "dead" => Some(Self::Exited),
            _ => None,
        }
    }
}

/// Extensible agent identifier (e.g. "shell", "claude", "agy", "codex", "opencode", or any custom adapter id).
pub type AgentId = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAdapterInfo {
    pub id: AgentId,
    pub display_name: String,
    pub binary: String,
    pub aliases: Vec<String>,
    pub wakeup_strategy: String,
    pub injection_strategy: String,
    #[serde(default = "default_submit_key")]
    pub submit_key: String,
    pub builtin: bool,
    /// How a session of this agent is resumed after a reboot (or that it cannot be).
    #[serde(default)]
    pub resume: String,
}

fn default_submit_key() -> String {
    "enter".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: TaskId,
    pub group_id: GroupId,
    pub parent_id: Option<TaskId>,
    pub role: TaskRole,
    pub title: String,
    pub status: TaskStatus,
    pub summary: String,
    #[serde(default)]
    pub agent_id: Option<AgentId>,
    /// Human-friendly name of `agent_id`'s adapter for task cards (e.g. "Claude Code", "Codex";
    /// a custom adapter without `display_name` falls back to its id). `None` when no agent is
    /// active (a plain shell task).
    #[serde(default)]
    pub agent_label: Option<String>,
    pub command: Vec<String>,
    pub cwd: String,
    pub worktree_name: Option<String>,
    pub worktree_path: Option<String>,
    pub pinned: bool,
    pub unread_count: usize,
    #[serde(default = "default_true")]
    pub alive: bool,
    #[serde(default)]
    pub waiting_on_mailbox: bool,
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    /// The agent's own session id (reported by the agent's hook or by `agstew` calls made from
    /// inside it), used to resume it after a reboot.
    #[serde(default)]
    pub agent_session: Option<AgentSession>,
    /// Set when the task was restored from the reboot snapshot, until it is used again.
    #[serde(default)]
    pub restored: Option<RestoreNote>,
    /// Explicit model passed at spawn time (`--model`), kept so reboot/resume can re-apply it.
    #[serde(default)]
    pub model: Option<String>,
    /// Explicit reasoning effort passed at spawn time (`--effort`), kept so reboot/resume can re-apply it.
    #[serde(default)]
    pub effort: Option<String>,
}

/// An agent's native session (Claude session id, Codex thread id, Antigravity conversation id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub agent: AgentId,
    pub id: String,
}

/// How a task came back after a reboot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreMode {
    /// The agent resumed its own session (e.g. `claude --resume <id>`).
    Resumed,
    /// The agent could not resume and started afresh, with a context prompt.
    Fresh,
    /// A shell, with its screen history replayed and its program reopened.
    Reopened,
    /// A shell, with its screen history replayed; the previous command was put at the
    /// prompt (or printed), not run.
    Prefilled,
    /// A shell, with its screen history replayed (nothing was running in it).
    Shell,
}

impl RestoreMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::Fresh => "fresh",
            Self::Reopened => "reopened",
            Self::Prefilled => "prefilled",
            Self::Shell => "shell",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreNote {
    pub at_ms: u64,
    pub mode: RestoreMode,
    /// One line: what was restored and what was lost.
    pub detail: String,
}

/// A task of the reboot snapshot, as `agstew resume --list` and the TUI's restore dialog show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorableTask {
    pub id: TaskId,
    pub title: String,
    pub role: TaskRole,
    pub parent_id: Option<TaskId>,
    pub agent_label: Option<String>,
    pub cwd: String,
    pub worktree_path: Option<String>,
    /// The worktree directory is gone: the task starts in its group's directory.
    pub worktree_missing: bool,
    pub pinned: bool,
    /// What a restore does with it.
    pub mode: RestoreMode,
    /// Human-readable plan, e.g. "resume Claude Code session 4f1c…" or "shell; reopen `less a`".
    pub plan: String,
    /// Saved screen history (bytes).
    pub history_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorableGroup {
    pub id: GroupId,
    pub name: String,
    pub dir: String,
    pub tasks: Vec<RestorableTask>,
    /// Why it cannot be restored now (e.g. a WorkGroup with the same id is open).
    pub conflict: Option<String>,
}

/// How the daemon that saved a reboot snapshot ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEnd {
    /// `agstew stop` (the user closed everything on purpose).
    Stop,
    /// `agstew restart` (stop + start).
    Restart,
    /// `SIGTERM` / `SIGHUP`: the computer shutting down, a logout, a plain `kill`.
    Signal,
    /// No final save: a crash, a power cut, `kill -9`.
    Unexpected,
}

impl SessionEnd {
    /// The user ended the daemon on purpose (`agstew stop` / `restart`).
    pub fn is_deliberate(self) -> bool {
        matches!(self, Self::Stop | Self::Restart)
    }
}

/// The session the previous daemon left behind (any way it ended, except `--discard`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorableSnapshot {
    pub saved_at_ms: u64,
    pub agstew_version: String,
    pub groups: Vec<RestorableGroup>,
    /// How the previous daemon ended (older daemons: `unexpected`, or `stop` when clean).
    #[serde(default = "unexpected_end")]
    pub ended_by: SessionEnd,
    /// One sentence for the user: how and when (local time) it ended, e.g. "You stopped it
    /// with `agstew stop` at 2026-12-11 14:03."
    #[serde(default)]
    pub origin: String,
}

fn unexpected_end() -> SessionEnd {
    SessionEnd::Unexpected
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardGridLayout {
    pub rows: Vec<Vec<TaskId>>,
    pub preferred_rows: usize,
}

impl Default for CardGridLayout {
    fn default() -> Self {
        Self {
            rows: vec![Vec::new(), Vec::new()],
            preferred_rows: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSlot {
    pub task_id: TaskId,
    pub weight: u16,
}

impl PaneSlot {
    pub fn new(task_id: TaskId) -> Self {
        Self {
            task_id,
            weight: 100,
        }
    }
}

fn default_layout_weight() -> u16 {
    100
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionColumn {
    pub panes: Vec<PaneSlot>,
    /// Relative width among the session columns of the same page (default 100; changed by
    /// dragging column borders).
    #[serde(default = "default_layout_weight")]
    pub weight: u16,
    /// 0-based page this column belongs to. The lower track shows one page at a time; columns
    /// are kept sorted by page and page numbers are dense (`0..page_count`).
    #[serde(default)]
    pub page: u32,
}

impl SessionColumn {
    pub fn new(panes: Vec<PaneSlot>) -> Self {
        Self {
            panes,
            weight: default_layout_weight(),
            page: 0,
        }
    }
}

impl Default for SessionColumn {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkGroupInfo {
    pub id: GroupId,
    pub name: String,
    pub root_dir: String,
    pub steward_id: TaskId,
    pub tasks: Vec<TaskInfo>,
    pub card_grid: CardGridLayout,
    pub session_columns: Vec<SessionColumn>,
    #[serde(default)]
    pub preview_task_id: Option<TaskId>,
    /// Relative width of the temporary preview column (same scale as `SessionColumn.weight`).
    #[serde(default = "default_layout_weight")]
    pub preview_weight: u16,
    pub created_at_ms: u64,
    /// The group's notifications for the user (see [`Notification`]): every open one, then the
    /// most recently handled ones, oldest first.
    #[serde(default)]
    pub notifications: Vec<Notification>,
}

impl WorkGroupInfo {
    /// Open `info` notifications (the tab's `●`).
    pub fn open_infos(&self) -> usize {
        self.notifications
            .iter()
            .filter(|n| n.is_open() && n.kind == NotificationKind::Info)
            .count()
    }

    /// Open `decision` notifications (the tab's `!N`).
    pub fn open_decisions(&self) -> usize {
        self.notifications
            .iter()
            .filter(|n| n.is_open() && n.kind == NotificationKind::Decision)
            .count()
    }

    /// The strongest open notification kind of `task_id` (decision over info), for its card.
    pub fn task_open_kind(&self, task_id: &str) -> Option<NotificationKind> {
        let mut out = None;
        for n in self.notifications.iter().filter(|n| n.is_open() && n.task_id == task_id) {
            if n.kind == NotificationKind::Decision {
                return Some(NotificationKind::Decision);
            }
            out = Some(NotificationKind::Info);
        }
        out
    }
}

/// `info`: something the user may want to know (a result, a failure); it is handled once the
/// user has looked at it. `decision`: the user has to decide something; handled only explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Info,
    Decision,
}

impl NotificationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Decision => "decision",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "info" => Some(Self::Info),
            "decision" => Some(Self::Decision),
            _ => None,
        }
    }
}

/// The explicit event a notification came from (never inferred from terminal output).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationSource {
    /// A subtask's `report --status done` reached Main.
    Report,
    /// A task exited with a non-zero code without having reported `done`.
    Exit,
    /// Main raised it (`agstew notify raise`).
    Steward,
    /// A subtask's `blocked` question went unanswered by Main for too long.
    BlockedTimeout,
}

impl NotificationSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Exit => "exit",
            Self::Steward => "steward",
            Self::BlockedTimeout => "blocked_timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStatus {
    Open,
    Handled,
}

impl NotificationStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Handled => "handled",
        }
    }
}

/// Who handled a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationHandler {
    User,
    Steward,
}

impl NotificationHandler {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Steward => "steward",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "steward" | "main" => Some(Self::Steward),
            _ => None,
        }
    }
}

/// A notification for the user, kept by the daemon (and across `agstew reload`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// Daemon-wide, increasing.
    pub id: u64,
    pub group_id: GroupId,
    /// Task it is about (the reporter, the exited task, or Main for its own notices).
    pub task_id: TaskId,
    #[serde(default)]
    pub task_title: String,
    pub kind: NotificationKind,
    pub source: NotificationSource,
    /// One line.
    pub title: String,
    /// Full text.
    pub body: String,
    pub created_at_ms: u64,
    pub status: NotificationStatus,
    #[serde(default)]
    pub handled_by: Option<NotificationHandler>,
    /// Why it counts as handled (required when Main handles it).
    #[serde(default)]
    pub handled_reason: Option<String>,
    #[serde(default)]
    pub handled_at_ms: Option<u64>,
}

impl Notification {
    pub fn is_open(&self) -> bool {
        self.status == NotificationStatus::Open
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CardMoveTarget {
    /// Insert into existing row `row` at `index`, collapsing any empty rows afterward
    /// and updating `preferred_rows` to the resulting row count.
    ToRow { row: usize, index: usize },
    /// Create a brand-new row at the bottom containing this card and update `preferred_rows`.
    ToNewBottomRow,
    /// Create a brand-new row at the top containing this card and update `preferred_rows`.
    ToNewTopRow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionMoveTarget {
    /// Insert task as a standalone full-height column before global column `col_index`
    /// (joining that column's page; `col_index == len` appends to the last page).
    InsertColumn { col_index: usize },
    /// Insert task as a standalone column at position `index` within page `page`
    /// (`page == page_count` creates a new last page).
    InsertColumnInPage { page: usize, index: usize },
    /// Stack task vertically inside `col_index` at `pane_index` (creating or reordering a vertical split).
    SplitInColumn { col_index: usize, pane_index: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxKind {
    Report,
    Reply,
    Exited,
    /// Daemon-generated status change, e.g. a subtask that went idle without reporting.
    Status,
}

impl MailboxKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Reply => "reply",
            Self::Exited => "exited",
            Self::Status => "status",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxMessage {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub group_id: GroupId,
    pub from_task_id: TaskId,
    pub from_title: String,
    pub to_task_id: TaskId,
    pub kind: MailboxKind,
    pub status: TaskStatus,
    pub body: String,
    pub read: bool,
}

impl MailboxMessage {
    pub fn format_plain_line(&self) -> String {
        let clean_body = self.body.replace(['\r', '\n'], " ");
        format!(
            "[seq={}] event={} from={}({}) to={} status={} | {}",
            self.seq,
            self.kind.as_str(),
            self.from_task_id,
            self.from_title,
            self.to_task_id,
            self.status.as_str(),
            clean_body.trim()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "t", content = "c", rename_all = "snake_case")]
pub enum TermColor {
    #[default]
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

pub const CELL_BOLD: u8 = 1 << 0;
pub const CELL_ITALIC: u8 = 1 << 1;
pub const CELL_UNDERLINE: u8 = 1 << 2;
pub const CELL_INVERSE: u8 = 1 << 3;
pub const CELL_DIM: u8 = 1 << 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRun {
    pub text: String,
    pub width: u16,
    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSnapshot {
    pub task_id: TaskId,
    pub rows: u16,
    pub cols: u16,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub hide_cursor: bool,
    #[serde(default)]
    pub scrollback_offset: usize,
    #[serde(default)]
    pub alternate_screen: bool,
    #[serde(default)]
    pub mouse_protocol: bool,
    pub lines: Vec<Vec<ScreenRun>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSettings {
    pub idle_threshold_ms: u64,
    /// TUI color theme id (`slate`, `ocean`, `violet`, `dusk`, `classic`, `mono`); shared by every TUI client.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Pin tasks the user creates (TUI, or `agstew spawn` from an outside terminal) by default.
    /// Subtasks spawned from inside a task (agents) always default to unpinned.
    #[serde(default = "default_true")]
    pub pin_new_tasks: bool,
    /// A subtask's `blocked` question that Main has not answered (`agstew reply`) within this
    /// long becomes a `decision` notification for the user. `0` turns it off.
    #[serde(default = "default_blocked_escalation_ms")]
    pub blocked_escalation_ms: u64,
    /// Notifications for the user (the 🔔 center). Off: nothing raises new ones (done reports,
    /// failed exits, unanswered `blocked` questions; `agstew notify raise` is refused), and the
    /// TUI shows no markers; the ones already open are kept, hidden, for when it is on again.
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    /// Keep each session's screen history (raw output, up to 2 MiB) in `~/.agstew/state/` so it
    /// can be replayed after a reboot. Off: nothing is written and saved history is deleted.
    #[serde(default = "default_true")]
    pub save_screen_history: bool,
    /// Extra programs (command names) that a restore after a reboot may start again in a shell,
    /// besides the built-in list of interactive programs without side effects.
    #[serde(default)]
    pub restore_programs: Vec<String>,
    /// Add a one-line delegation reminder to every prompt the user sends Main (the steward),
    /// through the agent's per-prompt hook where it has one (Claude Code `UserPromptSubmit`).
    /// Workers never get it.
    #[serde(default = "default_true")]
    pub delegation_reminder: bool,
    /// Guide Main (the steward) to pick an appropriate `--model` and `--effort` by task
    /// complexity when spawning subtasks. On by default; explicit `--model`/`--effort` CLI
    /// flags always work even when this is off.
    #[serde(default = "default_true")]
    pub steward_picks_model: bool,
    /// Launch newly spawned agent tasks with each agent's auto-approve / skip-permissions flag
    /// (agy/claude: `--dangerously-skip-permissions`, codex: `--dangerously-bypass-approvals-and-sandbox`,
    /// opencode: `permission: "allow"`). Off by default.
    #[serde(default)]
    pub auto_approve: bool,
}

fn default_blocked_escalation_ms() -> u64 {
    600_000
}


fn default_theme() -> String {
    "slate".to_string()
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            idle_threshold_ms: 1800,
            theme: default_theme(),
            pin_new_tasks: true,
            blocked_escalation_ms: default_blocked_escalation_ms(),
            notifications_enabled: true,
            save_screen_history: true,
            restore_programs: Vec::new(),
            delegation_reminder: true,
            steward_picks_model: true,
            auto_approve: false,
        }
    }
}

/// The latest `agstew show` request: every attached TUI opens a preview overlay for it once
/// (each TUI remembers the last `seq` it showed; the request held when it attaches is skipped).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageShow {
    /// Increases with every request (daemon-wide).
    pub seq: u64,
    /// Absolute path of the image file (`.png` / `.jpg` / `.gif` / `.webp` / `.svg`); the TUI
    /// reads it itself (it runs on the same machine as the daemon).
    pub path: String,
    /// The task whose pane ran `agstew show`, if any.
    #[serde(default)]
    pub from_task_id: Option<TaskId>,
    pub at_ms: u64,
}

/// Plugin interface version this build of agstew implements (`api = …` in `plugin.toml`).
/// See `docs/plugins.md`.
pub const PLUGIN_API_VERSION: u32 = 1;

/// A `[[screen.match]]` declaration of an enabled plugin, resolved by the daemon (paths made
/// absolute) and handed to TUIs: a regex run over each visible pane row, and the action taken
/// on a hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenMatchRule {
    /// The plugin that declared it.
    pub plugin: String,
    /// Regex (`regex-lite` syntax) matched against a pane row (a marker wrapped over up to
    /// [`SCREEN_MATCH_MAX_JOIN`] rows is joined first).
    pub regex: String,
    /// Built-in action: `image` (draw a picture in the placeholder area under the hit).
    pub action: String,
    /// Template of the image path (`$1`… are the regex's capture groups).
    pub path: String,
    /// Template of the placeholder height in rows, under the hit.
    pub rows: String,
    #[serde(default)]
    pub transform: Option<TransformSpec>,
    /// A row right above the marker whose text (blanks trimmed) is exactly this is hidden too
    /// (e.g. the code fence's language name an agent's renderer shows): the picture starts on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_above: Option<String>,
    /// Template of an optional background (`$3`…): `transparent`, `white`, `black`, `#rgb` or
    /// `#rrggbb` (see [`parse_bg`]). Empty (an optional group that did not match) or absent: the
    /// picture keeps its own transparency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
}

/// Parse a background colour: `transparent` / `none` / empty → `Ok(None)` (keep the picture's
/// own alpha), `white`, `black`, `#rgb` or `#rrggbb` → `Ok(Some([r, g, b]))` (case ignored).
pub fn parse_bg(s: &str) -> Result<Option<[u8; 3]>, String> {
    let v = s.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "transparent" | "none" => return Ok(None),
        "white" => return Ok(Some([255, 255, 255])),
        "black" => return Ok(Some([0, 0, 0])),
        _ => {}
    }
    let hex = v
        .strip_prefix('#')
        .filter(|h| (h.len() == 3 || h.len() == 6) && h.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| format!("bg must be transparent, white, black, #rgb or #rrggbb: {s}"))?;
    let digit = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).unwrap_or(0);
    Ok(Some(if hex.len() == 3 {
        [digit(0, 1) * 17, digit(1, 1) * 17, digit(2, 1) * 17]
    } else {
        [digit(0, 2), digit(2, 2), digit(4, 2)]
    }))
}

/// A colour as `#rrggbb` (what a `transform` helper gets as `bg`).
pub fn bg_hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// How many pane rows a `screen.match` hit may span (a long marker wrapped by the agent).
pub const SCREEN_MATCH_MAX_JOIN: usize = 4;

/// A plugin helper that turns an image file the host cannot decode into a PNG.
/// Called once per (file, mtime, pixel size, background): JSON on stdin
/// `{"input": path, "width_px": w, "height_px": h, "cache_dir": dir}`, plus `"bg": "#rrggbb"`
/// when the marker asked for a background (the helper composites the picture over it; the host
/// composites again after decoding, so a helper that ignores `bg` still works), JSON on stdout
/// `{"output": "/abs/file.png"}` (or `{"error": "..."}`), then it exits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransformSpec {
    /// Absolute path of the helper executable.
    pub exec: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// When to call it (see [`transform_applies`]); `None`: always.
    #[serde(default)]
    pub when: Option<String>,
    /// The helper is killed after this long (and the image is not drawn).
    pub timeout_ms: u64,
    /// A directory the helper may write its output to (`~/.agstew/cache/plugins/<name>`).
    pub cache_dir: String,
}

/// Parse a `when` condition on the file extension (lowercase, without the dot):
/// `ext == svg`, `ext != png`, `ext in [svg, svgz]`, `ext not in [png, jpg]`, or `always`.
/// Returns the condition as `(negated, extensions)`.
pub fn parse_when(expr: &str) -> Result<(bool, Vec<String>), String> {
    let e = expr.trim();
    if e == "always" {
        return Ok((true, Vec::new()));
    }
    let rest = e
        .strip_prefix("ext")
        .ok_or_else(|| format!("`when` must start with `ext` (or be `always`): {expr}"))?
        .trim_start();
    let (negated, list) = if let Some(r) = rest.strip_prefix("==") {
        (false, r)
    } else if let Some(r) = rest.strip_prefix("!=") {
        (true, r)
    } else if let Some(r) = rest.strip_prefix("not in") {
        (true, r)
    } else if let Some(r) = rest.strip_prefix("in") {
        (false, r)
    } else {
        return Err(format!("`when` operator must be ==, !=, in or not in: {expr}"));
    };
    let list = list.trim().trim_start_matches('[').trim_end_matches(']');
    let exts: Vec<String> = list
        .split(',')
        .map(|x| x.trim().trim_matches('"').trim_start_matches('.').to_ascii_lowercase())
        .filter(|x| !x.is_empty())
        .collect();
    if exts.is_empty() {
        return Err(format!("`when` names no extension: {expr}"));
    }
    Ok((negated, exts))
}

/// Whether a transform with condition `when` applies to a file with extension `ext`.
/// A condition that does not parse never applies.
pub fn transform_applies(when: Option<&str>, ext: &str) -> bool {
    let Some(w) = when else { return true };
    match parse_when(w) {
        Ok((negated, exts)) => exts.iter().any(|x| x.eq_ignore_ascii_case(ext)) != negated,
        Err(_) => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateGroupParams {
    pub name: String,
    pub root_dir: String,
    pub steward_title: Option<String>,
    pub steward_agent: Option<AgentId>,
    pub steward_command: Option<Vec<String>>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnTaskParams {
    pub group_id: Option<GroupId>,
    pub parent_id: Option<TaskId>,
    pub title: String,
    pub summary: Option<String>,
    pub agent: Option<AgentId>,
    pub prompt: Option<String>,
    /// Optional model override passed to the spawned agent (`--model`).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional reasoning effort / thinking level passed to the spawned agent (`--effort`).
    #[serde(default)]
    pub effort: Option<String>,
    pub command: Vec<String>,
    pub cwd: Option<String>,
    pub worktree: Option<String>,
    pub pin: bool,
    #[serde(default)]
    pub placement: Option<SessionMoveTarget>,
    pub rows: Option<u16>,
    pub cols: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTaskParams {
    pub task_id: TaskId,
    pub title: Option<String>,
    pub status: Option<TaskStatus>,
    pub summary: Option<String>,
    #[serde(default)]
    pub agent_id: Option<AgentId>,
    /// PID of the process that registered `agent_id` (sent by the in-pane shim, which `exec`s
    /// into the agent so the PID is the agent's). Once that process is gone the registration
    /// expires and the pane is treated as a plain shell again.
    #[serde(default)]
    pub agent_pid: Option<u32>,
    /// The agent's own session id, reported from inside the agent (see `TaskInfo::agent_session`).
    #[serde(default)]
    pub agent_session: Option<AgentSession>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportTaskParams {
    pub from_task_id: TaskId,
    pub to_task_id: Option<TaskId>,
    pub status: Option<TaskStatus>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyTaskParams {
    pub from_task_id: Option<TaskId>,
    pub to_task_id: TaskId,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitEventsParams {
    pub target_task_id: Option<TaskId>,
    pub group_id: Option<GroupId>,
    pub filter_from_task_id: Option<TaskId>,
    pub wait_all_children: bool,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "params", rename_all = "snake_case")]
pub enum RpcRequest {
    Ping,
    GetState {
        group_id: Option<GroupId>,
    },
    CreateGroup(CreateGroupParams),
    RenameGroup {
        group_id: GroupId,
        name: String,
    },
    CloseGroup {
        group_id: GroupId,
    },
    /// Notifications of one group (or all), open ones only unless `include_handled`.
    ListNotifications {
        #[serde(default)]
        group_id: Option<GroupId>,
        #[serde(default)]
        include_handled: bool,
    },
    /// Raise a notification for the user (Main's `agstew notify raise`). `task_id` defaults to
    /// the group's Main; `group_id` defaults to the task's group.
    RaiseNotification {
        #[serde(default)]
        group_id: Option<GroupId>,
        #[serde(default)]
        task_id: Option<TaskId>,
        kind: NotificationKind,
        title: String,
        #[serde(default)]
        body: String,
    },
    /// Ask every attached TUI to open an image preview overlay (`agstew show <file>`).
    /// `path` must be absolute. Answered with `Ok`.
    ShowImage {
        path: String,
        #[serde(default)]
        from_task_id: Option<TaskId>,
    },
    /// The `screen.match` rules of the enabled plugins (answered with `Plugins`).
    GetPlugins,
    /// Scan `~/.agstew/plugins` again (after `agstew plugin enable|disable|install|remove`);
    /// answered with `Plugins`.
    ReloadPlugins,
    /// Mark notifications handled. `reason` is required when `by` is the steward.
    ResolveNotifications {
        ids: Vec<u64>,
        by: NotificationHandler,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Undo "handled": the notifications are open again.
    ReopenNotifications {
        ids: Vec<u64>,
    },
    SpawnTask(SpawnTaskParams),
    UpdateTask(UpdateTaskParams),
    ReportTask(ReportTaskParams),
    ReplyTask(ReplyTaskParams),
    GetInbox {
        task_id: TaskId,
        mark_read: bool,
    },
    WaitEvents(WaitEventsParams),
    WatchEvents {
        group_id: Option<GroupId>,
        target_task_id: Option<TaskId>,
        #[serde(default)]
        filter_from_task_id: Option<TaskId>,
        #[serde(default)]
        persistent: bool,
    },
    GetLogs {
        task_id: TaskId,
        tail: usize,
    },
    SendInput {
        task_id: TaskId,
        text: String,
        press_enter: bool,
        #[serde(default)]
        submit_key_override: Option<String>,
        /// Don't append the "report when done" reminder that `send` adds for agent workers.
        #[serde(default)]
        no_report_reminder: bool,
    },
    WritePtyRaw {
        task_id: TaskId,
        data: Vec<u8>,
    },
    ResizePty {
        task_id: TaskId,
        rows: u16,
        cols: u16,
    },
    ScrollPty {
        task_id: TaskId,
        delta_lines: i32,
    },
    GetScreens {
        task_ids: Vec<TaskId>,
    },
    GetSettings,
    UpdateSettings {
        idle_threshold_ms: Option<u64>,
        group_id: Option<GroupId>,
        preferred_card_rows: Option<usize>,
        /// New TUI theme id (see `DaemonSettings::theme`).
        #[serde(default)]
        theme: Option<String>,
        /// See `DaemonSettings::pin_new_tasks`.
        #[serde(default)]
        pin_new_tasks: Option<bool>,
        /// See `DaemonSettings::blocked_escalation_ms`.
        #[serde(default)]
        blocked_escalation_ms: Option<u64>,
        /// See `DaemonSettings::notifications_enabled`.
        #[serde(default)]
        notifications_enabled: Option<bool>,
        /// See `DaemonSettings::save_screen_history`.
        #[serde(default)]
        save_screen_history: Option<bool>,
        /// See `DaemonSettings::delegation_reminder`.
        #[serde(default)]
        delegation_reminder: Option<bool>,
        /// See `DaemonSettings::steward_picks_model`.
        #[serde(default)]
        steward_picks_model: Option<bool>,
        /// See `DaemonSettings::auto_approve`.
        #[serde(default)]
        auto_approve: Option<bool>,
    },
    SetPin {
        task_id: TaskId,
        pinned: bool,
    },
    SetPreview {
        group_id: GroupId,
        task_id: Option<TaskId>,
    },
    MoveCard {
        group_id: GroupId,
        task_id: TaskId,
        target: CardMoveTarget,
    },
    MoveSession {
        group_id: GroupId,
        task_id: TaskId,
        target: SessionMoveTarget,
    },
    /// Set relative sizes in the lower session track: column widths when `col_index` is `None`,
    /// otherwise the heights of the vertically split panes inside column `col_index`.
    /// `weights` must have one entry per column / pane (each clamped to `1..=10000`); for column
    /// widths, one extra trailing entry sets the temporary preview column's width.
    SetSessionWeights {
        group_id: GroupId,
        col_index: Option<usize>,
        weights: Vec<u16>,
    },
    KillTask {
        task_id: TaskId,
        cleanup_worktree: bool,
    },
    /// Live restart: the daemon re-`exec`s itself (optionally as `exe`, e.g. a freshly installed
    /// binary) in the same process, keeping every PTY and all state. Answered with `Ok` first.
    LiveRestart {
        #[serde(default)]
        exe: Option<String>,
    },
    /// Inspect a task's Git worktree before closing it (answered with `WorktreeStatus`).
    WorktreeStatus {
        task_id: TaskId,
    },
    /// What the previous daemon left behind and can be restored (answered with `Restorable`).
    ListRestorable,
    /// Restore the reboot snapshot: every WorkGroup, or only `group_ids` / `task_ids` (a group
    /// always comes back with its Main). Whatever is not restored is archived.
    RestoreSnapshot {
        #[serde(default)]
        group_ids: Option<Vec<GroupId>>,
        #[serde(default)]
        task_ids: Option<Vec<TaskId>>,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
    },
    /// Archive the reboot snapshot under `~/.agstew/state/archive/` without restoring it.
    DiscardRestorable,
    /// Stop the daemon (`agstew stop`; an older client's form of [`RpcRequest::StopDaemon`]
    /// with no options).
    Shutdown,
    /// Stop the daemon. Its final snapshot stays restorable for the next daemon (marked as
    /// ended by `agstew stop`, or `agstew restart` with `restart`), unless `discard`: then it
    /// is archived as `<time>-discarded` and nothing is offered.
    StopDaemon {
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        discard: bool,
    },
}

impl RpcRequest {
    /// Whether the request only observes daemon state. Observers such as `agstew screenshot`
    /// send nothing else: no input, no PTY resize, no layout / settings / read-state change.
    /// Unknown future requests default to "changes something" (the match is exhaustive).
    pub fn is_read_only(&self) -> bool {
        match self {
            RpcRequest::Ping
            | RpcRequest::GetState { .. }
            | RpcRequest::GetLogs { .. }
            | RpcRequest::GetScreens { .. }
            | RpcRequest::GetSettings
            | RpcRequest::ListNotifications { .. }
            | RpcRequest::ListRestorable
            | RpcRequest::GetPlugins
            | RpcRequest::WorktreeStatus { .. } => true,
            RpcRequest::GetInbox { mark_read, .. } => !mark_read,
            RpcRequest::CreateGroup(_)
            | RpcRequest::RenameGroup { .. }
            | RpcRequest::CloseGroup { .. }
            | RpcRequest::SpawnTask(_)
            | RpcRequest::UpdateTask(_)
            | RpcRequest::ReportTask(_)
            | RpcRequest::ReplyTask(_)
            | RpcRequest::WaitEvents(_)
            | RpcRequest::WatchEvents { .. }
            | RpcRequest::SendInput { .. }
            | RpcRequest::WritePtyRaw { .. }
            | RpcRequest::ResizePty { .. }
            | RpcRequest::ScrollPty { .. }
            | RpcRequest::UpdateSettings { .. }
            | RpcRequest::SetPin { .. }
            | RpcRequest::SetPreview { .. }
            | RpcRequest::MoveCard { .. }
            | RpcRequest::MoveSession { .. }
            | RpcRequest::SetSessionWeights { .. }
            | RpcRequest::KillTask { .. }
            | RpcRequest::LiveRestart { .. }
            | RpcRequest::RaiseNotification { .. }
            // Opens an overlay in every attached TUI.
            | RpcRequest::ShowImage { .. }
            // Changes the plugin rules every attached TUI applies.
            | RpcRequest::ReloadPlugins
            // Handling a notification changes what every attached TUI shows.
            | RpcRequest::ResolveNotifications { .. }
            | RpcRequest::ReopenNotifications { .. }
            | RpcRequest::RestoreSnapshot { .. }
            | RpcRequest::DiscardRestorable
            | RpcRequest::Shutdown
            | RpcRequest::StopDaemon { .. } => false,
        }
    }
}

/// Task ids are group-scoped: `<group>.t<n>` (e.g. `g2.t1`), numbered from `t1` in every group.
/// The part after the last `.` is the short id shown in the UI.
pub fn short_task_id(id: &str) -> &str {
    id.rsplit_once('.').map_or(id, |(_, short)| short)
}

impl RpcRequest {
    /// Visit every task id carried by this request together with the request's own group (if
    /// any), so clients/servers can expand short ids like `t3` into full ids like `g2.t3`.
    pub fn for_each_task_id(
        &mut self,
        mut f: impl FnMut(&mut TaskId, Option<&str>) -> Result<(), String>,
    ) -> Result<(), String> {
        match self {
            Self::SpawnTask(p) => {
                if let Some(pid) = p.parent_id.as_mut() {
                    f(pid, p.group_id.as_deref())?;
                }
            }
            Self::UpdateTask(p) => f(&mut p.task_id, None)?,
            Self::ReportTask(p) => {
                f(&mut p.from_task_id, None)?;
                if let Some(t) = p.to_task_id.as_mut() {
                    f(t, None)?;
                }
            }
            Self::ReplyTask(p) => {
                if let Some(t) = p.from_task_id.as_mut() {
                    f(t, None)?;
                }
                f(&mut p.to_task_id, None)?;
            }
            Self::WaitEvents(p) => {
                let g = p.group_id.clone();
                if let Some(t) = p.target_task_id.as_mut() {
                    f(t, g.as_deref())?;
                }
                if let Some(t) = p.filter_from_task_id.as_mut() {
                    f(t, g.as_deref())?;
                }
            }
            Self::WatchEvents {
                group_id,
                target_task_id,
                filter_from_task_id,
                ..
            } => {
                if let Some(t) = target_task_id.as_mut() {
                    f(t, group_id.as_deref())?;
                }
                if let Some(t) = filter_from_task_id.as_mut() {
                    f(t, group_id.as_deref())?;
                }
            }
            Self::GetInbox { task_id, .. }
            | Self::GetLogs { task_id, .. }
            | Self::SendInput { task_id, .. }
            | Self::WritePtyRaw { task_id, .. }
            | Self::ResizePty { task_id, .. }
            | Self::ScrollPty { task_id, .. }
            | Self::SetPin { task_id, .. }
            | Self::KillTask { task_id, .. }
            | Self::WorktreeStatus { task_id } => f(task_id, None)?,
            Self::SetPreview { group_id, task_id } => {
                if let Some(t) = task_id.as_mut() {
                    f(t, Some(group_id))?;
                }
            }
            Self::MoveCard {
                group_id, task_id, ..
            }
            | Self::MoveSession {
                group_id, task_id, ..
            } => f(task_id, Some(group_id))?,
            Self::RaiseNotification {
                group_id, task_id, ..
            } => {
                if let Some(t) = task_id.as_mut() {
                    f(t, group_id.as_deref())?;
                }
            }
            Self::ShowImage { from_task_id, .. } => {
                if let Some(t) = from_task_id.as_mut() {
                    f(t, None)?;
                }
            }
            Self::GetScreens { task_ids } => {
                for t in task_ids {
                    f(t, None)?;
                }
            }
            Self::Ping
            | Self::GetState { .. }
            | Self::GetPlugins
            | Self::ReloadPlugins
            | Self::CreateGroup(_)
            | Self::RenameGroup { .. }
            | Self::CloseGroup { .. }
            | Self::ListNotifications { .. }
            | Self::ResolveNotifications { .. }
            | Self::ReopenNotifications { .. }
            | Self::GetSettings
            | Self::UpdateSettings { .. }
            | Self::SetSessionWeights { .. }
            | Self::LiveRestart { .. }
            // Ids of the snapshot, not of live tasks: never expanded.
            | Self::ListRestorable
            | Self::RestoreSnapshot { .. }
            | Self::DiscardRestorable
            | Self::Shutdown
            | Self::StopDaemon { .. } => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RpcResponse {
    Pong,
    State {
        groups: Vec<WorkGroupInfo>,
        /// `DaemonSettings::notifications_enabled`, so clients follow a change made elsewhere
        /// (CLI, another TUI) with the state they already poll. Absent from older daemons: on.
        #[serde(default = "default_true")]
        notifications_enabled: bool,
        /// The latest `agstew show` request (see [`ImageShow`]); absent from older daemons.
        #[serde(default)]
        image_show: Option<ImageShow>,
        /// Changes whenever the daemon loads its plugins (start, `ReloadPlugins`): a TUI that
        /// saw another value asks `GetPlugins` again. Absent from older daemons: 0.
        #[serde(default)]
        plugins_rev: u64,
    },
    /// Answer to `GetPlugins` / `ReloadPlugins`.
    Plugins {
        rev: u64,
        screen_match: Vec<ScreenMatchRule>,
        /// One line per plugin that was not loaded, or per declaration that was ignored.
        #[serde(default)]
        problems: Vec<String>,
    },
    GroupCreated {
        group: WorkGroupInfo,
    },
    TaskSpawned {
        task: TaskInfo,
    },
    TaskUpdated {
        task: TaskInfo,
    },
    MessageDelivered {
        message: MailboxMessage,
    },
    Inbox {
        messages: Vec<MailboxMessage>,
    },
    Logs {
        task_id: TaskId,
        lines: Vec<String>,
    },
    Screens {
        screens: Vec<ScreenSnapshot>,
    },
    Settings {
        settings: DaemonSettings,
    },
    /// Final frame of a `watch` stream that ended normally (no watched subtask left). A stream
    /// that closes without it was interrupted (e.g. by a live restart) and should reconnect.
    WatchEnded,
    WorktreeStatus {
        /// `None` when the task has no worktree.
        worktree_path: Option<String>,
        /// Another open task uses the same worktree (it must be kept).
        shared: bool,
        /// Unsaved work (changed/untracked files, new commits); `None` = clean.
        work: Option<String>,
    },
    WatchStarted,
    Notifications {
        notifications: Vec<Notification>,
    },
    WatchEvent {
        message: MailboxMessage,
    },
    Restorable {
        /// `None`: nothing to restore.
        snapshot: Option<RestorableSnapshot>,
        /// The snapshot exists but cannot be used (newer schema, unreadable file).
        #[serde(default)]
        error: Option<String>,
    },
    Restored {
        groups: Vec<WorkGroupInfo>,
        /// One line per thing worth knowing (lost questions, missing worktrees, …).
        notes: Vec<String>,
    },
    Ok,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    #[test]
    fn bg_values_parse() {
        use super::{bg_hex, parse_bg};
        assert_eq!(parse_bg(""), Ok(None));
        assert_eq!(parse_bg("transparent"), Ok(None));
        assert_eq!(parse_bg(" None "), Ok(None));
        assert_eq!(parse_bg("white"), Ok(Some([255, 255, 255])));
        assert_eq!(parse_bg("BLACK"), Ok(Some([0, 0, 0])));
        assert_eq!(parse_bg("#232136"), Ok(Some([0x23, 0x21, 0x36])));
        assert_eq!(parse_bg("#FfF"), Ok(Some([255, 255, 255])));
        assert_eq!(parse_bg("#0a0"), Ok(Some([0, 0xaa, 0])));
        for bad in ["red", "#12345", "#gggggg", "232136", "#1234567"] {
            assert!(parse_bg(bad).is_err(), "{bad}");
        }
        assert_eq!(bg_hex([0x23, 0x21, 0x36]), "#232136");
    }

    use super::*;

    #[test]
    fn read_only_requests_are_exactly_the_observing_ones() {
        let observe = [
            RpcRequest::Ping,
            RpcRequest::GetState { group_id: None },
            RpcRequest::GetScreens { task_ids: vec![] },
            RpcRequest::GetSettings,
            RpcRequest::GetLogs {
                task_id: "g1.t1".into(),
                tail: 5,
            },
            RpcRequest::GetInbox {
                task_id: "g1.t1".into(),
                mark_read: false,
            },
            RpcRequest::ListNotifications {
                group_id: None,
                include_handled: true,
            },
        ];
        assert!(observe.iter().all(RpcRequest::is_read_only));
        let change = [
            RpcRequest::GetInbox {
                task_id: "g1.t1".into(),
                mark_read: true,
            },
            RpcRequest::ResizePty {
                task_id: "g1.t1".into(),
                rows: 10,
                cols: 10,
            },
            RpcRequest::ScrollPty {
                task_id: "g1.t1".into(),
                delta_lines: 1,
            },
            RpcRequest::WritePtyRaw {
                task_id: "g1.t1".into(),
                data: vec![],
            },
            RpcRequest::SetPreview {
                group_id: "g1".into(),
                task_id: None,
            },
            RpcRequest::ResolveNotifications {
                ids: vec![1],
                by: NotificationHandler::User,
                reason: None,
            },
            RpcRequest::ReopenNotifications { ids: vec![1] },
            RpcRequest::RaiseNotification {
                group_id: None,
                task_id: None,
                kind: NotificationKind::Decision,
                title: "t".into(),
                body: String::new(),
            },
            RpcRequest::Shutdown,
            RpcRequest::StopDaemon { restart: true, discard: false },
        ];
        assert!(change.iter().all(|r| !r.is_read_only()));
    }
}

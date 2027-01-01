use crate::agents::{
    codex_wake,
    submit::{default_home_dir, encode_key_spec_to_frames},
    AgentRegistry, TaskSessionEnv,
};
use crate::layout::{
    init_card_grid, is_task_pinned, set_session_weights, move_card, move_session, pin_task_default, place_new_card,
    remove_card_keep_preference, unpin_task,
};
use crate::logging::{append_log, LogFileKind};
use crate::presets::{resolve_launch_plan_with_options, resolve_spawn_agent};
use crate::pty::{PtyHandoff, PtySession, SpawnExtras};
use serde::{Deserialize, Serialize};
use crate::shims::{build_pty_path, ensure_shim_dir, ensure_zdotdir_proxy};
use crate::worktree::{cleanup_worktree, ensure_worktree, worktree_work_summary};
use agstew_proto::{
    CardGridLayout, CardMoveTarget, CreateGroupParams, DaemonSettings, GroupId, MailboxKind,
    MailboxMessage, Notification, NotificationHandler, NotificationKind, NotificationSource,
    NotificationStatus, ReplyTaskParams, ReportTaskParams, ScreenSnapshot, SessionColumn,
    SessionMoveTarget, SpawnTaskParams, TaskId, TaskInfo, TaskRole, TaskStatus, UpdateTaskParams,
    WaitEventsParams, WorkGroupInfo, AgentSession, ENV_GROUP_ID, ENV_PARENT_ID, ENV_ROLE, ENV_SOCKET,
    ENV_TASK_ID,
};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, Notify};

/// Upper bound for holding a `done` report wake-up while the sender is still printing.
pub const DONE_SETTLE_MAX_MS: u64 = 60_000;

/// Status-event poll period, and the thresholds for an `event=status status=idle` wake-up: a
/// worker that produced output continuously (no gap longer than the idle threshold) for at
/// least `IDLE_EVENT_MIN_BUSY_MS` and then stayed quiet for `IDLE_EVENT_QUIET_MS` (or the idle
/// threshold, if longer) without reporting. A byte of output, a short burst or a periodic tick
/// is not work worth waking Main for.
pub const STATUS_POLL_MS: u64 = 500;
const IDLE_EVENT_MIN_BUSY_MS: u64 = 10_000;
const IDLE_EVENT_QUIET_MS: u64 = 5_000;
/// A `running` phase starting this soon after a PTY resize is the program redrawing.
const RESIZE_REDRAW_MS: u64 = 1_500;
/// Handled notifications kept per group (open ones are never dropped).
const MAX_HANDLED_NOTIFICATIONS: usize = 100;
/// The answer to `agstew notify raise` while the user has turned notifications off.
pub const NOTIFICATIONS_OFF: &str = "not raised: the user turned notifications off (`agstew notify status`); tell the user in the chat instead";

/// Longest one-line notification title (chars).
const NOTIFICATION_TITLE_MAX: usize = 120;

const DEFAULT_LOG_CAPACITY: usize = 500;
const DEFAULT_PTY_ROWS: u16 = 24;
const DEFAULT_PTY_COLS: u16 = 80;

struct WorkGroupRecord {
    id: GroupId,
    name: String,
    root_dir: String,
    steward_id: TaskId,
    task_order: Vec<TaskId>,
    card_grid: CardGridLayout,
    session_columns: Vec<SessionColumn>,
    preview_task_id: Option<TaskId>,
    /// Width weight of the temporary preview column.
    preview_weight: u16,
    created_at_ms: u64,
    /// Last per-group task number: ids are `<group>.t<n>`, starting at `t1` in every group.
    task_seq: u64,
    /// Notifications for the user, oldest first (see [`Notification`]).
    notifications: Vec<Notification>,
}

struct TaskRecord {
    info: TaskInfo,
    mailbox: Vec<MailboxMessage>,
    mailbox_waiters: usize,
    /// When a `codex queue` wake was last pushed to this (Codex steward) task and not yet
    /// consumed by reading its mailbox; `0`: none pending (see `codex_wake_on_event`).
    codex_wake_pending_ms: u64,
    explicit_quiet_status_at_ms: u64,
    pty: Option<Arc<PtySession>>,
    /// Process that registered `info.agent_id` from inside the pane (in-pane shim). `None` for
    /// agents launched directly as the task command, whose registration lives as long as the task.
    agent_pid: Option<u32>,
    /// When the current (non-redraw) `running` phase was first seen; `0` outside one.
    run_started_ms: u64,
    /// A `running` phase with at least `IDLE_EVENT_MIN_BUSY_MS` of continuous output happened
    /// since the last idle event / report: going quiet now earns Main an `event=status` idle.
    idle_event_armed: bool,
    /// Status seen by the last status poll, to detect a task leaving `running`.
    observed_status: Option<TaskStatus>,
    /// When a client last changed this PTY's size (the program redraws in response).
    resized_at_ms: u64,
    /// The current `running` phase began right after a resize: a redraw, not work. Its end is
    /// not an update for the user and it does not count towards the idle fallback event.
    running_is_redraw: bool,
    /// An unanswered `blocked` report to Main (escalated to a `decision` notification).
    pending_blocked: Option<PendingBlocked>,
    /// When the process exited (for the reboot snapshot: a signal shortly before the daemon
    /// itself goes down is the computer shutting down, not the user closing it).
    exited_at_ms: u64,
}

/// A `blocked` question a worker reported to its group's Main, awaiting an answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingBlocked {
    since_ms: u64,
    question: String,
    /// The `decision` notification raised for it once it went unanswered too long.
    #[serde(default)]
    notification_id: Option<u64>,
}

impl TaskRecord {
    /// The agent currently in the foreground of this task: a shim-registered agent stops counting
    /// once its process has exited (the pane is back at a plain shell prompt).
    /// Finished tasks keep their agent label for history.
    fn active_agent_id(&self) -> Option<String> {
        match self.agent_pid {
            Some(pid) if self.info.exit_code.is_none() && !process_alive(pid) => None,
            _ => self.info.agent_id.clone(),
        }
    }
}

/// Appended to follow-up work typed into an agent worker (`agstew send`, or a `reply` that falls
/// back to the PTY) so it remembers to report back; skipped when the text already mentions it.
pub const REPORT_REMINDER: &str = "(agstew: when this is done, run `agstew report --status done \"<complete result>\"` so your steward is notified.)";

fn with_report_reminder(text: &str, enabled: bool) -> String {
    let t = text.trim_start();
    // Slash commands (`/compact`) and shell-mode input (`!ls`) must reach the agent verbatim;
    // `AGSTEW_NO_REPORT_REMINDER=1` (daemon env) turns the reminder off entirely.
    if !enabled
        || t.is_empty()
        || t.starts_with('/')
        || t.starts_with('!')
        || text.contains("agstew report")
        || std::env::var("AGSTEW_NO_REPORT_REMINDER").is_ok_and(|v| !v.is_empty() && v != "0")
    {
        return text.to_string();
    }
    format!("{} {REPORT_REMINDER}", text.trim_end())
}

fn process_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 performs only the existence / permission check, it delivers nothing.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Serialized daemon state for a live restart: the new binary is `exec`'d in the same process,
/// inherits every PTY master descriptor and rebuilds the engine from this snapshot, so the
/// shells / agents running in the panes never notice.
#[derive(Serialize, Deserialize)]
pub struct EngineHandoff {
    version: u32,
    next_group_num: u64,
    next_seq: u64,
    settings: DaemonSettings,
    group_order: Vec<GroupId>,
    groups: Vec<GroupHandoff>,
    tasks: Vec<TaskHandoff>,
    #[serde(default)]
    next_notification_id: u64,
}

#[derive(Serialize, Deserialize)]
struct GroupHandoff {
    id: GroupId,
    name: String,
    root_dir: String,
    steward_id: TaskId,
    task_order: Vec<TaskId>,
    card_grid: CardGridLayout,
    session_columns: Vec<SessionColumn>,
    preview_task_id: Option<TaskId>,
    preview_weight: u16,
    created_at_ms: u64,
    task_seq: u64,
    // An older daemon's `activity_seq` / `seen_seq` (the unseen-updates dot) are ignored: after
    // an upgrade the notification list starts empty.
    #[serde(default)]
    notifications: Vec<Notification>,
}

#[derive(Serialize, Deserialize)]
struct TaskHandoff {
    info: TaskInfo,
    mailbox: Vec<MailboxMessage>,
    explicit_quiet_status_at_ms: u64,
    agent_pid: Option<u32>,
    pty: Option<PtyHandoff>,
    #[serde(default)]
    pending_blocked: Option<PendingBlocked>,
}

const HANDOFF_VERSION: u32 = 1;

#[derive(Default)]
struct EngineInner {
    next_group_num: u64,
    /// `(before, reserved)`: `next_group_num` before and after [`StewardEngine::reserve_pending_ids`].
    group_num_reserved: Option<(u64, u64)>,
    next_seq: u64,
    settings: DaemonSettings,
    group_order: Vec<GroupId>,
    groups: HashMap<GroupId, WorkGroupRecord>,
    tasks: HashMap<TaskId, TaskRecord>,
    next_notification_id: u64,
}

pub struct MailboxWaiterGuard {
    engine: Arc<StewardEngine>,
    task_id: TaskId,
}

impl Drop for MailboxWaiterGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.engine.inner.lock() {
            if let Some(rec) = guard.tasks.get_mut(&self.task_id) {
                rec.mailbox_waiters = rec.mailbox_waiters.saturating_sub(1);
            }
        }
    }
}

/// A change to [`DaemonSettings`]: `None` keeps the current value.
#[derive(Debug, Clone, Default)]
pub struct SettingsChange {
    pub idle_threshold_ms: Option<u64>,
    pub theme: Option<String>,
    pub pin_new_tasks: Option<bool>,
    pub blocked_escalation_ms: Option<u64>,
    pub notifications_enabled: Option<bool>,
    pub save_screen_history: Option<bool>,
    pub delegation_reminder: Option<bool>,
    pub steward_picks_model: Option<bool>,
    pub auto_approve: Option<bool>,
}

#[path = "engine_reboot.rs"]
mod reboot_impl;
pub use reboot_impl::HistorySources;

pub struct StewardEngine {
    socket_path: PathBuf,
    /// `~/.agstew/settings.json` once the daemon has called [`Self::use_settings_file`]: every
    /// settings change is written there, so settings survive a daemon restart and upgrades.
    settings_file: Mutex<Option<PathBuf>>,
    /// Whether this daemon still owns its state (its `daemon.lock`); set by the daemon with
    /// [`Self::set_state_owner`]. A daemon that lost it writes no settings.
    state_owner: Mutex<Option<StateOwner>>,
    inner: Mutex<EngineInner>,
    event_tx: broadcast::Sender<MailboxMessage>,
    notify: Notify,
    /// Asks the reboot-snapshot writer to save now (a task / WorkGroup was closed).
    persist: Notify,
    /// The latest `agstew show` request, handed to TUIs with the state they poll. Not saved.
    image_show: Mutex<Option<agstew_proto::ImageShow>>,
    /// Plugins under `~/.agstew/plugins` (see [`crate::plugins`]), loaded on first use and on
    /// `ReloadPlugins`, with the revision TUIs compare (`State.plugins_rev`).
    plugins: Mutex<Option<(u64, crate::plugins::Registry)>>,
}

/// Asked before the engine writes shared state (settings): `false` once this daemon no longer
/// owns its `daemon.lock`.
pub type StateOwner = Arc<dyn Fn() -> bool + Send + Sync>;

/// A pushed codex wake not consumed after this long no longer holds back the next one.
pub const CODEX_WAKE_STALE_MS: u64 = 10 * 60 * 1000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl StewardEngine {
    pub fn new(socket_path: PathBuf) -> Arc<Self> {
        let (event_tx, _) = broadcast::channel(1024);
        Arc::new(Self {
            socket_path,
            settings_file: Mutex::new(None),
            state_owner: Mutex::new(None),
            inner: Mutex::new(EngineInner::default()),
            event_tx,
            notify: Notify::new(),
            persist: Notify::new(),
            image_show: Mutex::new(None),
            plugins: Mutex::new(None),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Install the check that this daemon still owns its state (see [`StateOwner`]).
    pub fn set_state_owner(&self, owner: StateOwner) {
        *self.state_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(owner);
    }

    /// `true` unless a [`StateOwner`] says this daemon was superseded.
    pub fn owns_state(&self) -> bool {
        let owner = self.state_owner.lock().unwrap_or_else(|e| e.into_inner()).clone();
        owner.is_none_or(|f| f())
    }

    pub fn acquire_mailbox_waiter(self: &Arc<Self>, task_id: &str) -> Option<MailboxWaiterGuard> {
        let mut guard = self.inner.lock().ok()?;
        let rec = guard.tasks.get_mut(task_id)?;
        rec.mailbox_waiters += 1;
        Some(MailboxWaiterGuard {
            engine: Arc::clone(self),
            task_id: task_id.to_string(),
        })
    }

    fn base_pty_envs(
        &self,
        group_id: &str,
        task_id: &str,
        parent_id: Option<&str>,
        role: TaskRole,
        guide: String,
    ) -> Vec<(String, String)> {
        let runtime_dir = self
            .socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"));
        let registry = AgentRegistry::with_runtime_dir(runtime_dir);
        let current_exe = std::env::current_exe()
            .ok()
            .map(|p| crate::shims::stable_agstew_exe(&p));
        let shims_dir = current_exe
            .as_deref()
            .and_then(|exe| ensure_shim_dir(runtime_dir, exe, &registry).ok());
        let pty_path = build_pty_path(shims_dir.as_deref(), current_exe.as_deref());

        let mut envs = vec![
            (
                ENV_SOCKET.to_string(),
                self.socket_path.to_string_lossy().to_string(),
            ),
            (ENV_GROUP_ID.to_string(), group_id.to_string()),
            (ENV_TASK_ID.to_string(), task_id.to_string()),
            (ENV_ROLE.to_string(), role.as_str().to_string()),
            ("AGSTEW_GUIDE".to_string(), guide),
            ("PATH".to_string(), pty_path),
        ];
        if let Some(ref sd) = shims_dir {
            envs.push((
                "AGSTEW_SHIMS_DIR".to_string(),
                sd.to_string_lossy().to_string(),
            ));
        }
        if let Some(pid) = parent_id {
            envs.push((ENV_PARENT_ID.to_string(), pid.to_string()));
        }
        envs
    }

    fn maybe_inject_zdotdir(cmd: &[String], socket_path: &Path, envs: &mut Vec<(String, String)>) {
        let is_plain_zsh = cmd.len() == 1 && cmd[0].ends_with("zsh");
        if !is_plain_zsh {
            return;
        }
        let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
        if let Ok(zdir) = ensure_zdotdir_proxy(runtime_dir) {
            let orig = std::env::var("ZDOTDIR")
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| std::env::var("HOME").ok())
                .unwrap_or_else(|| "/tmp".to_string());
            envs.push(("AGSTEW_ORIG_ZDOTDIR".to_string(), orig));
            envs.push(("ZDOTDIR".to_string(), zdir.to_string_lossy().to_string()));
        }
    }

    /// Expand a short task id (`t3`) to its full group-scoped id (`g2.t3`): first within
    /// `group_hint`, otherwise by a unique match across all groups. Full or unknown ids are
    /// returned unchanged; a short id present in several groups is an error.
    pub fn canonical_task_id(&self, raw: &str, group_hint: Option<&str>) -> Result<String, String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.tasks.contains_key(raw) || raw.contains('.') {
            return Ok(raw.to_string());
        }
        if let Some(g) = group_hint {
            let full = format!("{g}.{raw}");
            if guard.tasks.contains_key(&full) {
                return Ok(full);
            }
        }
        let suffix = format!(".{raw}");
        let mut hits: Vec<&String> = guard.tasks.keys().filter(|k| k.ends_with(&suffix)).collect();
        hits.sort();
        match hits.len() {
            0 => Ok(raw.to_string()),
            1 => Ok(hits[0].clone()),
            _ => Err(format!(
                "task id '{raw}' is ambiguous ({}); pass the full id or a group (-g / $AGSTEW_GROUP_ID)",
                hits.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<MailboxMessage> {
        self.event_tx.subscribe()
    }

    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }

    /// Resolve the active Agent ID for a task if explicitly set or inferable from `command[0]`.
    fn infer_agent_id(
        registry: &AgentRegistry,
        explicit_agent: Option<&str>,
        cmd: &[String],
    ) -> Option<String> {
        if let Some(raw) = explicit_agent {
            if let Some(adapter) = registry.resolve(raw) {
                return Some(adapter.id().to_string());
            }
        }
        let first = cmd.first()?;
        let bin_name = Path::new(first).file_name()?.to_str()?;
        registry
            .find_by_binary(bin_name)
            .map(|a| a.id().to_string())
    }

    /// Human-friendly card label for an agent id: the adapter's `card_label()` (a custom adapter
    /// without `display_name` yields its id), or the raw id when no adapter is registered.
    fn agent_label_for(registry: &AgentRegistry, agent_id: Option<&str>) -> Option<String> {
        let id = agent_id?;
        Some(
            registry
                .resolve(id)
                .map(|a| a.card_label().to_string())
                .unwrap_or_else(|| id.to_string()),
        )
    }

    fn registry(&self) -> AgentRegistry {
        let runtime_dir = self
            .socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"));
        AgentRegistry::with_runtime_dir(runtime_dir)
    }

    /// Resolve the PTY submit byte sequence(s) for a task based on its active `AgentAdapter`
    /// (inspecting `~/.claude/keybindings.json`, `~/.codex/config.toml`, `~/.config/opencode/tui.json`,
    /// `~/.gemini/antigravity-cli/keybindings.json`, etc.) or an explicit override.
    fn resolve_task_submit_frames(
        &self,
        agent_id: Option<&str>,
        cmd: &[String],
        submit_key_override: Option<&str>,
    ) -> Vec<Vec<u8>> {
        if let Some(ov) = submit_key_override {
            let trimmed = ov.trim();
            if !trimmed.is_empty() {
                return encode_key_spec_to_frames(trimmed);
            }
        }
        let runtime_dir = self
            .socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"));
        let registry = AgentRegistry::with_runtime_dir(runtime_dir);
        let resolved_id = Self::infer_agent_id(&registry, agent_id, cmd);
        if let Some(id) = resolved_id {
            if let Some(adapter) = registry.resolve(&id) {
                let home = default_home_dir();
                return adapter.resolve_submit_frames(&home);
            }
        }
        vec![b"\r".to_vec()]
    }

    /// Determine whether a non-persistent `agstew watch` stream (such as Claude Code's `Monitor`)
    /// should terminate cleanly (`exit 0`) because its watched subtask(s) or WorkGroup closed/exited.
    pub fn check_watch_should_end(
        &self,
        group_id: Option<&str>,
        target_task_id: Option<&str>,
        filter_from_task_id: Option<&str>,
        saw_live_worker: &mut bool,
        flushed_initial_unread: bool,
    ) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(from_id) = filter_from_task_id {
            return match guard.tasks.get(from_id) {
                None => true,
                Some(rec) => rec.info.exit_code.is_some(),
            };
        }

        if let Some(tid) = target_task_id {
            let Some(rec) = guard.tasks.get(tid) else {
                return true;
            };
            if rec.info.exit_code.is_some() {
                return true;
            }
            if rec.info.role == TaskRole::Steward {
                let gid = &rec.info.group_id;
                if !guard.groups.contains_key(gid) {
                    return true;
                }
                let live_workers = guard
                    .tasks
                    .values()
                    .filter(|t| {
                        &t.info.group_id == gid
                            && t.info.role == TaskRole::Worker
                            && t.info.exit_code.is_none()
                    })
                    .count();
                if live_workers > 0 {
                    *saw_live_worker = true;
                    return false;
                }
                return *saw_live_worker || flushed_initial_unread;
            }
            return false;
        }

        if let Some(gid) = group_id {
            if !guard.groups.contains_key(gid) {
                return true;
            }
            let live_workers = guard
                .tasks
                .values()
                .filter(|t| {
                    t.info.group_id == gid
                        && t.info.role == TaskRole::Worker
                        && t.info.exit_code.is_none()
                })
                .count();
            if live_workers > 0 {
                *saw_live_worker = true;
                return false;
            }
            return *saw_live_worker || flushed_initial_unread;
        }

        false
    }

    pub fn get_settings(&self) -> DaemonSettings {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.settings.clone()
    }

    /// Apply a settings change (the legacy per-group `preferred_card_rows` of the RPC is not
    /// part of it: card rows wrap by terminal width) and write the settings file.
    pub fn update_settings(&self, change: SettingsChange) -> Result<DaemonSettings> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ms) = change.blocked_escalation_ms {
            guard.settings.blocked_escalation_ms = ms;
        }
        if let Some(t) = change.theme {
            guard.settings.theme = t;
        }
        if let Some(p) = change.pin_new_tasks {
            guard.settings.pin_new_tasks = p;
        }
        if let Some(ms) = change.idle_threshold_ms {
            guard.settings.idle_threshold_ms = ms.clamp(300, 30_000);
        }
        if let Some(on) = change.save_screen_history {
            guard.settings.save_screen_history = on;
            for rec in guard.tasks.values() {
                if let Some(p) = rec.pty.as_ref() {
                    p.set_keep_history(on);
                }
            }
            self.persist.notify_one();
        }
        if let Some(on) = change.delegation_reminder {
            guard.settings.delegation_reminder = on;
        }
        if let Some(on) = change.steward_picks_model {
            guard.settings.steward_picks_model = on;
        }
        if let Some(on) = change.auto_approve {
            guard.settings.auto_approve = on;
        }
        if let Some(on) = change.notifications_enabled {
            if !on {
                // Questions asked so far never escalate later: turning notifications back on
                // does not catch up on what happened while they were off.
                for rec in guard.tasks.values_mut() {
                    rec.pending_blocked = None;
                }
            }
            guard.settings.notifications_enabled = on;
        }
        let settings = guard.settings.clone();
        drop(guard);
        self.save_settings_file(&settings);
        Ok(settings)
    }

    /// Keep the settings in `path` (`~/.agstew/settings.json`) from now on. A fresh daemon
    /// (`restored == false`) takes every setting from the file; after `agstew reload` the
    /// handed-over settings stand, except `notifications_enabled`, which only this file keeps
    /// across a reload through a build that does not know it (and `delegation_reminder`, likewise). A missing or unreadable file
    /// changes nothing (and is written at the next change).
    pub fn use_settings_file(&self, path: PathBuf, restored: bool) {
        let from_file = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if let Some(value) = from_file {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !restored {
                if let Ok(settings) = serde_json::from_value::<DaemonSettings>(value.clone()) {
                    guard.settings = settings;
                }
            }
            if let Some(on) = value.get("notifications_enabled").and_then(|v| v.as_bool()) {
                guard.settings.notifications_enabled = on;
            }
            if let Some(on) = value.get("delegation_reminder").and_then(|v| v.as_bool()) {
                guard.settings.delegation_reminder = on;
            }
            if let Some(on) = value.get("steward_picks_model").and_then(|v| v.as_bool()) {
                guard.settings.steward_picks_model = on;
            }
            if let Some(on) = value.get("auto_approve").and_then(|v| v.as_bool()) {
                guard.settings.auto_approve = on;
            }
        }
        *self.settings_file.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
    }

    fn save_settings_file(&self, settings: &DaemonSettings) {
        let Some(path) = self.settings_file.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        if !self.owns_state() {
            crate::logging::append_log(
                &self.socket_path,
                crate::logging::LogFileKind::Daemon,
                "WARN",
                &format!("settings not saved to {}: this daemon no longer owns its daemon.lock", path.display()),
            );
            return;
        }
        let write = || -> Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(settings)?)?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
        };
        if let Err(err) = write() {
            crate::logging::append_log(
                &self.socket_path,
                crate::logging::LogFileKind::Daemon,
                "WARN",
                &format!("could not save settings to {}: {err:#}", path.display()),
            );
        }
    }

    /// Record an `agstew show` request for the attached TUIs. `path` must be absolute.
    pub fn show_image(&self, path: &str, from_task_id: Option<&str>) -> Result<()> {
        if !Path::new(path).is_absolute() {
            bail!("image path must be absolute: {path}");
        }
        if let Some(t) = from_task_id {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.tasks.contains_key(t) {
                bail!("unknown task {t}");
            }
        }
        let mut slot = self.image_show.lock().unwrap_or_else(|e| e.into_inner());
        let seq = slot.as_ref().map_or(1, |s| s.seq + 1);
        *slot = Some(agstew_proto::ImageShow {
            seq,
            path: path.to_string(),
            from_task_id: from_task_id.map(str::to_string),
            at_ms: now_ms(),
        });
        Ok(())
    }

    /// The plugin registry with its revision, loading it the first time.
    fn with_plugins<R>(&self, f: impl FnOnce(u64, &crate::plugins::Registry) -> R) -> R {
        let mut slot = self.plugins.lock().unwrap_or_else(|e| e.into_inner());
        let (rev, reg) = slot.get_or_insert_with(|| (now_ms().max(1), crate::plugins::Registry::load(&default_home_dir())));
        f(*rev, reg)
    }

    /// Revision of the loaded plugins (changes on every load, also across daemons).
    pub fn plugins_rev(&self) -> u64 {
        self.with_plugins(|rev, _| rev)
    }

    /// `(rev, screen.match rules, problems)` of the enabled plugins.
    pub fn plugin_rules(&self) -> (u64, Vec<agstew_proto::ScreenMatchRule>, Vec<String>) {
        self.with_plugins(|rev, reg| (rev, reg.screen_match(), reg.problems()))
    }

    /// Scan `~/.agstew/plugins` again.
    pub fn reload_plugins(&self) -> (u64, Vec<agstew_proto::ScreenMatchRule>, Vec<String>) {
        {
            let mut slot = self.plugins.lock().unwrap_or_else(|e| e.into_inner());
            let old = slot.as_ref().map_or(0, |(r, _)| *r);
            *slot = Some(((now_ms()).max(old + 1), crate::plugins::Registry::load(&default_home_dir())));
        }
        self.plugin_rules()
    }

    /// The latest `agstew show` request (see [`Self::show_image`]).
    pub fn image_show(&self) -> Option<agstew_proto::ImageShow> {
        self.image_show.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn notifications_enabled(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).settings.notifications_enabled
    }

    pub fn get_state(&self, filter_group: Option<&str>) -> Vec<WorkGroupInfo> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for gid in &guard.group_order {
            if let Some(target) = filter_group {
                if gid != target {
                    continue;
                }
            }
            if let Some(g) = guard.groups.get(gid) {
                out.push(Self::snapshot_group(&guard, g));
            }
        }
        out
    }

    /// Live working directory of a task's terminal process (follows `cd`), if still running.
    fn live_dir(t: &TaskRecord) -> Option<String> {
        t.pty
            .as_ref()
            .filter(|_| t.info.exit_code.is_none())
            .and_then(|p| p.current_dir())
            .map(|d| d.to_string_lossy().to_string())
    }

    /// A group's directory = its Main (steward) terminal's live cwd; the directory it was
    /// created in is only the fallback.
    fn group_dir(inner: &EngineInner, g: &WorkGroupRecord) -> String {
        inner
            .tasks
            .get(&g.steward_id)
            .and_then(Self::live_dir)
            .unwrap_or_else(|| g.root_dir.clone())
    }

    fn snapshot_task_record(t: &TaskRecord, pinned: bool, idle_threshold_ms: u64) -> TaskInfo {
        let mut info = t.info.clone();
        if let Some(dir) = Self::live_dir(t) {
            info.cwd = dir;
        }
        info.pinned = pinned;
        info.unread_count = t.mailbox.iter().filter(|m| !m.read).count();
        info.alive = info.exit_code.is_none();
        info.agent_id = t.active_agent_id();
        if info.agent_id.is_none() {
            info.agent_label = None;
        }
        // A live task that reported `blocked` is awaiting a reply: `agstew reply` will queue it in
        // its mailbox even before it reaches `agstew wait`, so report it as waiting on the mailbox.
        info.waiting_on_mailbox = t.mailbox_waiters > 0
            || (info.exit_code.is_none() && t.info.status == TaskStatus::Blocked);

        if info.alive {
            let quiet_cutoff = if matches!(info.status, TaskStatus::Done | TaskStatus::Blocked)
                && t.explicit_quiet_status_at_ms > 0
            {
                t.explicit_quiet_status_at_ms.saturating_add(300)
            } else {
                t.explicit_quiet_status_at_ms
            };
            let pty_active = t
                .pty
                .as_ref()
                .is_some_and(|p| p.is_actively_working_since(idle_threshold_ms, quiet_cutoff));
            info.status = if info.status == TaskStatus::Blocked && !pty_active {
                TaskStatus::Blocked
            } else if pty_active {
                TaskStatus::Running
            } else if info.status == TaskStatus::Done {
                TaskStatus::Done
            } else {
                TaskStatus::Idle
            };
        }
        info
    }

    fn snapshot_group(inner: &EngineInner, g: &WorkGroupRecord) -> WorkGroupInfo {
        let mut tasks = Vec::with_capacity(g.task_order.len());
        let threshold = inner.settings.idle_threshold_ms;
        for tid in &g.task_order {
            if let Some(t) = inner.tasks.get(tid) {
                let pinned = is_task_pinned(&g.session_columns, tid);
                tasks.push(Self::snapshot_task_record(t, pinned, threshold));
            }
        }
        let preview_task_id = g
            .preview_task_id
            .as_ref()
            .filter(|ptid| {
                inner.tasks.contains_key(*ptid) && !is_task_pinned(&g.session_columns, ptid)
            })
            .cloned();
        WorkGroupInfo {
            id: g.id.clone(),
            name: g.name.clone(),
            // A group has no fixed directory: it follows its Main (steward) terminal's live cwd.
            root_dir: Self::group_dir(inner, g),
            steward_id: g.steward_id.clone(),
            tasks,
            card_grid: g.card_grid.clone(),
            session_columns: g.session_columns.clone(),
            preview_task_id,
            preview_weight: g.preview_weight,
            created_at_ms: g.created_at_ms,
            // Open ones only: handled ones are fetched on demand (`ListNotifications`).
            notifications: g.notifications.iter().filter(|n| n.is_open()).cloned().collect(),
        }
    }

    /// Store a new open notification in `group_id` (no-op for an unknown group).
    fn push_notification(
        inner: &mut EngineInner,
        group_id: &str,
        task_id: &str,
        kind: NotificationKind,
        source: NotificationSource,
        title: String,
        body: String,
    ) -> Option<Notification> {
        // Turned off by the user: nothing is raised (and nothing is caught up on later).
        if !inner.settings.notifications_enabled {
            return None;
        }
        let task_title = inner
            .tasks
            .get(task_id)
            .map(|t| t.info.title.clone())
            .unwrap_or_default();
        inner.groups.get(group_id)?;
        inner.next_notification_id += 1;
        let title = one_line(&title, NOTIFICATION_TITLE_MAX);
        let n = Notification {
            id: inner.next_notification_id,
            group_id: group_id.to_string(),
            task_id: task_id.to_string(),
            task_title,
            kind,
            source,
            title: if title.is_empty() { kind.as_str().to_string() } else { title },
            body,
            created_at_ms: now_ms(),
            status: NotificationStatus::Open,
            handled_by: None,
            handled_reason: None,
            handled_at_ms: None,
        };
        let g = inner.groups.get_mut(group_id)?;
        g.notifications.push(n.clone());
        Self::trim_handled(g);
        Some(n)
    }

    fn trim_handled(g: &mut WorkGroupRecord) {
        let handled = g.notifications.iter().filter(|n| !n.is_open()).count();
        if handled <= MAX_HANDLED_NOTIFICATIONS {
            return;
        }
        // Drop the handled ones handled longest ago.
        let mut stamps: Vec<u64> = g
            .notifications
            .iter()
            .filter(|n| !n.is_open())
            .map(|n| n.handled_at_ms.unwrap_or(0))
            .collect();
        stamps.sort_unstable();
        let cutoff = stamps[handled - MAX_HANDLED_NOTIFICATIONS - 1];
        let mut excess = handled - MAX_HANDLED_NOTIFICATIONS;
        g.notifications.retain(|n| {
            if excess > 0 && !n.is_open() && n.handled_at_ms.unwrap_or(0) <= cutoff {
                excess -= 1;
                return false;
            }
            true
        });
    }

    /// The daemon itself marks notification `id` handled by Main (an answer it saw). Reversible.
    fn auto_resolve(inner: &mut EngineInner, group_id: &str, id: u64, reason: String) {
        if let Some(n) = inner
            .groups
            .get_mut(group_id)
            .and_then(|g| g.notifications.iter_mut().find(|n| n.id == id && n.is_open()))
        {
            n.status = NotificationStatus::Handled;
            n.handled_by = Some(NotificationHandler::Steward);
            n.handled_reason = Some(reason);
            n.handled_at_ms = Some(now_ms());
        }
    }

    /// A report reaching the group's Main: `done` becomes an `info` notification; `blocked`
    /// starts the unanswered-question clock (see [`Self::escalate_blocked`]). Progress reports
    /// and reports between workers notify nobody.
    fn notify_on_report(inner: &mut EngineInner, msg: &MailboxMessage, explicit: Option<TaskStatus>) {
        let to_steward = inner
            .groups
            .get(&msg.group_id)
            .is_some_and(|g| g.steward_id == msg.to_task_id && g.steward_id != msg.from_task_id);
        if !to_steward {
            return;
        }
        match explicit {
            Some(TaskStatus::Done) => {
                let title = msg.body.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                let title = if title.trim().is_empty() { "Reported done".to_string() } else { title.to_string() };
                Self::push_notification(
                    inner,
                    &msg.group_id,
                    &msg.from_task_id,
                    NotificationKind::Info,
                    NotificationSource::Report,
                    title,
                    msg.body.clone(),
                );
            }
            Some(TaskStatus::Blocked) if inner.settings.notifications_enabled => {
                if let Some(rec) = inner.tasks.get_mut(&msg.from_task_id) {
                    rec.pending_blocked = Some(PendingBlocked {
                        since_ms: msg.timestamp_ms,
                        question: msg.body.clone(),
                        notification_id: None,
                    });
                }
            }
            _ => {}
        }
    }

    /// Raise a `decision` for every `blocked` question Main left unanswered for
    /// `blocked_escalation_ms`. A question stops counting once the task leaves `blocked`
    /// (it reports again, gets a reply / input, the user types into it, or it exits).
    fn escalate_blocked(inner: &mut EngineInner) {
        let limit = inner.settings.blocked_escalation_ms;
        if limit == 0 {
            return;
        }
        let now = now_ms();
        let mut due = Vec::new();
        for rec in inner.tasks.values_mut() {
            let Some(p) = rec.pending_blocked.as_ref() else {
                continue;
            };
            if rec.info.status != TaskStatus::Blocked || rec.info.exit_code.is_some() {
                rec.pending_blocked = None;
                continue;
            }
            if p.notification_id.is_none() && now.saturating_sub(p.since_ms) >= limit {
                due.push((rec.info.group_id.clone(), rec.info.id.clone(), p.question.clone(), p.since_ms));
            }
        }
        for (gid, tid, question, since) in due {
            let mins = now.saturating_sub(since) / 60_000;
            let title = question.lines().find(|l| !l.trim().is_empty()).unwrap_or("Blocked").to_string();
            let body = format!(
                "{tid} reported `blocked` {mins} min ago and Main has not answered yet:\n\n{question}"
            );
            let id = Self::push_notification(
                inner,
                &gid,
                &tid,
                NotificationKind::Decision,
                NotificationSource::BlockedTimeout,
                title,
                body,
            )
            .map(|n| n.id);
            if let Some(p) = inner.tasks.get_mut(&tid).and_then(|r| r.pending_blocked.as_mut()) {
                // Even for a vanished group: never retry this question.
                p.notification_id = Some(id.unwrap_or(u64::MAX));
            }
        }
    }

    /// Notifications of one group (or every group, in tab order).
    pub fn list_notifications(&self, group_id: Option<&str>, include_handled: bool) -> Result<Vec<Notification>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gid) = group_id {
            if !guard.groups.contains_key(gid) {
                bail!("workgroup not found: {gid}");
            }
        }
        Ok(guard
            .group_order
            .iter()
            .filter(|gid| group_id.is_none_or(|want| want == gid.as_str()))
            .filter_map(|gid| guard.groups.get(gid))
            .flat_map(|g| g.notifications.iter())
            .filter(|n| include_handled || n.is_open())
            .cloned()
            .collect())
    }

    /// Raise a notification for the user (Main's `agstew notify raise`).
    pub fn raise_notification(
        &self,
        group_id: Option<&str>,
        task_id: Option<&str>,
        kind: NotificationKind,
        title: &str,
        body: &str,
    ) -> Result<Notification> {
        if title.trim().is_empty() {
            bail!("a notification needs a title");
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.settings.notifications_enabled {
            bail!("{NOTIFICATIONS_OFF}");
        }
        let (gid, tid) = match (group_id, task_id) {
            (_, Some(tid)) => {
                let rec = guard.tasks.get(tid).ok_or_else(|| anyhow!("task not found: {tid}"))?;
                if group_id.is_some_and(|g| g != rec.info.group_id) {
                    bail!("task {tid} is not in workgroup {}", group_id.unwrap_or_default());
                }
                (rec.info.group_id.clone(), tid.to_string())
            }
            (Some(gid), None) => {
                let g = guard.groups.get(gid).ok_or_else(|| anyhow!("workgroup not found: {gid}"))?;
                (gid.to_string(), g.steward_id.clone())
            }
            (None, None) => bail!("give a workgroup or a task"),
        };
        Self::push_notification(
            &mut guard,
            &gid,
            &tid,
            kind,
            NotificationSource::Steward,
            title.to_string(),
            body.to_string(),
        )
        .ok_or_else(|| anyhow!("workgroup not found: {gid}"))
    }

    /// Mark notifications handled. Main (`by` = steward) must say why. An unknown or already
    /// handled id fails the whole call (nothing changes).
    pub fn resolve_notifications(
        &self,
        ids: &[u64],
        by: NotificationHandler,
        reason: Option<String>,
    ) -> Result<Vec<Notification>> {
        let reason = reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        if by == NotificationHandler::Steward && reason.is_none() {
            bail!("--reason is required when Main (steward) handles a notification");
        }
        self.update_notifications(ids, true, |n| {
            {
                n.status = NotificationStatus::Handled;
                n.handled_by = Some(by);
                n.handled_reason = reason.clone();
                n.handled_at_ms = Some(now_ms());
            }
        })
    }

    /// Undo "handled". An unknown or open id fails the whole call (nothing changes).
    pub fn reopen_notifications(&self, ids: &[u64]) -> Result<Vec<Notification>> {
        self.update_notifications(ids, false, |n| {
            n.status = NotificationStatus::Open;
            n.handled_by = None;
            n.handled_reason = None;
            n.handled_at_ms = None;
        })
    }

    /// Apply `f` to notifications `ids`, which must all exist and be open (`want_open`) or all
    /// be handled.
    fn update_notifications(
        &self,
        ids: &[u64],
        want_open: bool,
        mut f: impl FnMut(&mut Notification),
    ) -> Result<Vec<Notification>> {
        if ids.is_empty() {
            bail!("no notification ids given");
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            let Some(n) = guard
                .groups
                .values()
                .find_map(|g| g.notifications.iter().find(|n| n.id == *id))
            else {
                bail!("notification not found: {id}");
            };
            match (want_open, n.is_open()) {
                (true, false) => bail!(
                    "notification {id} is already handled (by {}); `agstew notify reopen {id}` first",
                    n.handled_by.map(|b| b.as_str()).unwrap_or("?")
                ),
                (false, true) => bail!("notification {id} is open, nothing to reopen"),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for g in guard.groups.values_mut() {
            for n in g.notifications.iter_mut().filter(|n| ids.contains(&n.id)) {
                f(n);
                out.push(n.clone());
            }
            Self::trim_handled(g);
        }
        out.sort_by_key(|n| n.id);
        Ok(out)
    }

    pub fn create_group(self: &Arc<Self>, params: CreateGroupParams) -> Result<WorkGroupInfo> {
        let root_path = PathBuf::from(&params.root_dir);
        if !root_path.exists() {
            bail!("root_dir does not exist: {}", params.root_dir);
        }
        let canonical_root = root_path
            .canonicalize()
            .unwrap_or_else(|_| root_path.clone())
            .to_string_lossy()
            .to_string();

        let (group_id, steward_id, created_at) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_group_num += 1;
            let gid = format!("g{}", guard.next_group_num);
            let steward = format!("{gid}.t1");
            (gid, steward, now_ms())
        };

        let steward_title = params
            .steward_title
            .unwrap_or_else(|| "Main".to_string());
        let runtime_dir = self
            .socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"));
        let registry = AgentRegistry::with_runtime_dir(runtime_dir);
        let session_ctx = TaskSessionEnv {
            group_id: group_id.clone(),
            task_id: steward_id.clone(),
            parent_id: None,
            role: TaskRole::Steward,
            socket_path: Some(self.socket_path.clone()),
            cwd: Some(PathBuf::from(&canonical_root)),
        };
        let auto_approve = self.get_settings().auto_approve;
        let (launch_plan, guide) = resolve_launch_plan_with_options(
            &registry,
            params.steward_agent.as_deref(),
            params.steward_command.as_deref().unwrap_or(&[]),
            None,
            &session_ctx,
            crate::presets::LaunchOptions {
                auto_approve,
                model: None,
                effort: None,
            },
        )?;
        let launch_session = launch_plan.session_id.clone();
        let cmd = launch_plan.command;

        let mut envs = self.base_pty_envs(&group_id, &steward_id, None, TaskRole::Steward, guide);
        envs.extend(launch_plan.extra_envs);
        Self::maybe_inject_zdotdir(&cmd, &self.socket_path, &mut envs);

        let rows = params.rows.unwrap_or(DEFAULT_PTY_ROWS);
        let cols = params.cols.unwrap_or(DEFAULT_PTY_COLS);
        let engine_weak = Arc::downgrade(self);
        let exit_tid = steward_id.clone();

        let pty = PtySession::spawn(
            steward_id.clone(),
            &cmd,
            Path::new(&canonical_root),
            &envs,
            rows,
            cols,
            DEFAULT_LOG_CAPACITY,
            true,
            &self.spawn_extras(None),
            move |code| {
                if let Some(eng) = engine_weak.upgrade() {
                    eng.on_task_process_exit(&exit_tid, code);
                }
            },
        )?;

        let steward_agent_id =
            Self::infer_agent_id(&registry, params.steward_agent.as_deref(), &cmd);
        let steward_session = launch_session
            .zip(steward_agent_id.clone())
            .map(|(id, agent)| AgentSession { agent, id });
        let steward_info = TaskInfo {
            id: steward_id.clone(),
            group_id: group_id.clone(),
            parent_id: None,
            role: TaskRole::Steward,
            title: steward_title,
            status: TaskStatus::Idle,
            summary: "Ready".to_string(),
            agent_label: Self::agent_label_for(&registry, steward_agent_id.as_deref()),
            agent_id: steward_agent_id,
            command: cmd,
            cwd: canonical_root.clone(),
            worktree_name: None,
            worktree_path: None,
            pinned: true,
            unread_count: 0,
            alive: true,
            waiting_on_mailbox: false,
            exit_code: None,
            created_at_ms: created_at,
            agent_session: steward_session,
            restored: None,
            model: None,
            effort: None,
        };

        let mut session_columns = Vec::new();
        pin_task_default(&mut session_columns, steward_id.clone());
        let card_grid = init_card_grid(steward_id.clone());

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let group_record = WorkGroupRecord {
            id: group_id.clone(),
            name: params.name,
            root_dir: canonical_root,
            steward_id: steward_id.clone(),
            task_order: vec![steward_id.clone()],
            card_grid,
            session_columns,
            preview_task_id: None,
            preview_weight: 100,
            created_at_ms: created_at,
            task_seq: 1,
            notifications: Vec::new(),
        };
        guard.tasks.insert(
            steward_id.clone(),
            TaskRecord {
                info: steward_info,
                mailbox: Vec::new(),
                mailbox_waiters: 0,
                codex_wake_pending_ms: 0,
                explicit_quiet_status_at_ms: 0,
                pty: Some(pty),
                agent_pid: None,
                run_started_ms: 0,
                idle_event_armed: false,
                observed_status: None,
                resized_at_ms: 0,
                running_is_redraw: false,
                pending_blocked: None,
                exited_at_ms: 0,
            },
        );
        guard.group_order.push(group_id.clone());
        guard.groups.insert(group_id.clone(), group_record);

        append_log(
            &self.socket_path,
            LogFileKind::Daemon,
            "INFO",
            &format!("created workgroup id={group_id} steward={steward_id}"),
        );

        let snap = Self::snapshot_group(&guard, guard.groups.get(&group_id).unwrap());
        Ok(snap)
    }

    pub fn rename_group(&self, group_id: &str, name: String) -> Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let g = guard
            .groups
            .get_mut(group_id)
            .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
        g.name = name;
        Ok(())
    }

    pub fn close_group(&self, group_id: &str) -> Result<()> {
        let ptys = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let g = guard
                .groups
                .remove(group_id)
                .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
            guard.group_order.retain(|id| id != group_id);
            let mut collected = Vec::new();
            for tid in g.task_order {
                if let Some(mut rec) = guard.tasks.remove(&tid) {
                    if let Some(pty) = rec.pty.take() {
                        collected.push(pty);
                    }
                }
            }
            collected
        };
        for pty in ptys {
            let _ = pty.kill();
        }
        append_log(
            &self.socket_path,
            LogFileKind::Daemon,
            "INFO",
            &format!("closed workgroup id={group_id}"),
        );
        self.persist.notify_one();
        self.notify.notify_waiters();
        Ok(())
    }

    pub fn spawn_task(self: &Arc<Self>, params: SpawnTaskParams) -> Result<TaskInfo> {
        let runtime_dir = self
            .socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"));
        let registry = AgentRegistry::with_runtime_dir(runtime_dir);
        let (group_id, group_root, steward_id, task_id, created_at, agent) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let resolved_gid = match params.group_id.clone() {
                Some(gid) => gid,
                None => {
                    if let Some(ref pid) = params.parent_id {
                        guard
                            .tasks
                            .get(pid)
                            .map(|t| t.info.group_id.clone())
                            .ok_or_else(|| anyhow!("parent task not found: {pid}"))?
                    } else {
                        guard
                            .group_order
                            .first()
                            .cloned()
                            .ok_or_else(|| anyhow!("no workgroup exists yet; create a group first"))?
                    }
                }
            };
            let g = guard
                .groups
                .get(&resolved_gid)
                .ok_or_else(|| anyhow!("workgroup not found: {resolved_gid}"))?;
            let root = Self::group_dir(&guard, g);
            let st_id = g.steward_id.clone();
            // Which agent runs (an explicit --agent, else the parent's own agent when a prompt
            // needs one): decided before the task id is taken, so a refused spawn leaves no task
            // behind and does not use up a task number.
            let parent_for_agent = params.parent_id.as_deref().unwrap_or(&st_id);
            let parent_agent = guard
                .tasks
                .get(parent_for_agent)
                .map(|t| t.active_agent_id());
            let agent = resolve_spawn_agent(
                &registry,
                params.agent.as_deref(),
                &params.command,
                params.prompt.as_deref(),
                parent_agent
                    .as_ref()
                    .map(|a| (parent_for_agent, a.as_deref())),
            )?;
            let has_model = crate::presets::effective_opt(params.model.as_deref()).is_some();
            let has_effort = crate::presets::effective_opt(params.effort.as_deref()).is_some();
            if (has_model || has_effort) && agent.is_none() {
                if !params.command.is_empty() {
                    bail!(
                        "--model/--effort cannot be combined with an explicit command (`-- {}`): \
                         pass `--agent <id>` instead",
                        params.command.join(" ")
                    );
                }
                bail!(
                    "--model/--effort need an agent adapter; pass `--agent <id>` (registered: {}) or `--prompt`",
                    registry.agent_choices().join(", ")
                );
            }
            let g = guard
                .groups
                .get_mut(&resolved_gid)
                .ok_or_else(|| anyhow!("workgroup not found: {resolved_gid}"))?;
            g.task_seq += 1;
            let tid = format!("{resolved_gid}.t{}", g.task_seq);
            (resolved_gid, root, st_id, tid, now_ms(), agent)
        };

        let parent_id = params.parent_id.or_else(|| Some(steward_id.clone()));

        let (wt_name, wt_path, effective_cwd) = if let Some(ref wt_req) = params.worktree {
            let base = params.cwd.as_deref().unwrap_or(&group_root);
            let (slug, path) = ensure_worktree(Path::new(base), wt_req)?;
            let path_str = path.to_string_lossy().to_string();
            (Some(slug), Some(path_str.clone()), path_str)
        } else {
            let dir = params.cwd.unwrap_or_else(|| group_root.clone());
            (None, None, dir)
        };

        let session_ctx = TaskSessionEnv {
            group_id: group_id.clone(),
            task_id: task_id.clone(),
            parent_id: parent_id.clone(),
            role: TaskRole::Worker,
            socket_path: Some(self.socket_path.clone()),
            cwd: Some(PathBuf::from(&effective_cwd)),
        };
        let auto_approve = self.get_settings().auto_approve;
        let effective_model = crate::presets::effective_opt(params.model.as_deref()).map(str::to_string);
        let effective_effort = crate::presets::effective_opt(params.effort.as_deref()).map(str::to_string);
        let (launch_plan, guide) = resolve_launch_plan_with_options(
            &registry,
            agent.as_deref(),
            &params.command,
            params.prompt.as_deref(),
            &session_ctx,
            crate::presets::LaunchOptions {
                auto_approve,
                model: effective_model.as_deref(),
                effort: effective_effort.as_deref(),
            },
        )?;
        let launch_session = launch_plan.session_id.clone();
        let cmd = launch_plan.command;

        let mut envs =
            self.base_pty_envs(&group_id, &task_id, parent_id.as_deref(), TaskRole::Worker, guide);
        envs.extend(launch_plan.extra_envs);
        Self::maybe_inject_zdotdir(&cmd, &self.socket_path, &mut envs);

        let rows = params.rows.unwrap_or(DEFAULT_PTY_ROWS);
        let cols = params.cols.unwrap_or(DEFAULT_PTY_COLS);
        let engine_weak = Arc::downgrade(self);
        let exit_tid = task_id.clone();

        let pty = PtySession::spawn(
            task_id.clone(),
            &cmd,
            Path::new(&effective_cwd),
            &envs,
            rows,
            cols,
            DEFAULT_LOG_CAPACITY,
            false,
            &self.spawn_extras(None),
            move |code| {
                if let Some(eng) = engine_weak.upgrade() {
                    eng.on_task_process_exit(&exit_tid, code);
                }
            },
        )?;

        let summary = params
            .summary
            .unwrap_or_else(|| cmd.join(" "));

        let worker_agent_id = Self::infer_agent_id(&registry, agent.as_deref(), &cmd);
        let will_pin = params.pin || params.placement.is_some();
        let worker_session = launch_session
            .zip(worker_agent_id.clone())
            .map(|(id, agent)| AgentSession { agent, id });
        let mut task_info = TaskInfo {
            id: task_id.clone(),
            group_id: group_id.clone(),
            parent_id,
            role: TaskRole::Worker,
            title: params.title,
            status: TaskStatus::Running,
            summary,
            agent_label: Self::agent_label_for(&registry, worker_agent_id.as_deref()),
            agent_id: worker_agent_id,
            command: cmd,
            cwd: effective_cwd,
            worktree_name: wt_name,
            worktree_path: wt_path,
            pinned: will_pin,
            unread_count: 0,
            alive: true,
            waiting_on_mailbox: false,
            exit_code: None,
            created_at_ms: created_at,
            agent_session: worker_session,
            restored: None,
            model: effective_model,
            effort: effective_effort,
        };

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let g = guard
            .groups
            .get_mut(&group_id)
            .ok_or_else(|| anyhow!("workgroup disappeared: {group_id}"))?;
        g.task_order.push(task_id.clone());
        place_new_card(&mut g.card_grid, task_id.clone());
        if let Some(target_placement) = params.placement {
            move_session(&mut g.session_columns, task_id.clone(), target_placement);
        } else if params.pin {
            pin_task_default(&mut g.session_columns, task_id.clone());
        }
        task_info.pinned = is_task_pinned(&g.session_columns, &task_id);

        guard.tasks.insert(
            task_id,
            TaskRecord {
                info: task_info.clone(),
                mailbox: Vec::new(),
                mailbox_waiters: 0,
                codex_wake_pending_ms: 0,
                explicit_quiet_status_at_ms: 0,
                pty: Some(pty),
                agent_pid: None,
                run_started_ms: 0,
                idle_event_armed: false,
                observed_status: None,
                resized_at_ms: 0,
                running_is_redraw: false,
                pending_blocked: None,
                exited_at_ms: 0,
            },
        );
        append_log(
            &self.socket_path,
            LogFileKind::Daemon,
            "INFO",
            &format!(
                "spawned task id={} group={} title=\"{}\" pinned={}",
                task_info.id, task_info.group_id, task_info.title, task_info.pinned
            ),
        );
        self.notify.notify_waiters();
        Ok(task_info)
    }

    pub fn update_task(&self, params: UpdateTaskParams) -> Result<TaskInfo> {
        // Resolve the new agent's card label before taking the lock (reads custom adapter specs).
        let new_agent = params.agent_id.as_deref().map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                (None, None)
            } else {
                let registry = self.registry();
                let id = registry
                    .resolve(trimmed)
                    .map(|a| a.id().to_string())
                    .unwrap_or_else(|| trimmed.to_string());
                let label = Self::agent_label_for(&registry, Some(&id));
                (Some(id), label)
            }
        });
        // Every `agstew` call from inside an agent passes its session id on: nothing to tell
        // the clients unless something changed.
        let mut changed = params.title.is_some()
            || params.status.is_some()
            || params.summary.is_some()
            || new_agent.is_some();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let threshold = guard.settings.idle_threshold_ms;
        let rec = guard
            .tasks
            .get_mut(&params.task_id)
            .ok_or_else(|| anyhow!("task not found: {}", params.task_id))?;
        if let Some(title) = params.title {
            rec.info.title = title;
        }
        if let Some(status) = params.status {
            rec.info.status = status;
            if status == TaskStatus::Running {
                rec.explicit_quiet_status_at_ms = 0;
                if let Some(ref p) = rec.pty {
                    p.touch_activity();
                }
            } else {
                rec.explicit_quiet_status_at_ms = now_ms();
            }
        }
        if let Some(summary) = params.summary {
            rec.info.summary = summary;
        }
        if let Some((agent_id, agent_label)) = new_agent {
            rec.info.agent_id = agent_id;
            rec.info.agent_label = agent_label;
            rec.agent_pid = params.agent_pid;
        }
        if let Some(sess) = params.agent_session.filter(|s| !s.id.trim().is_empty()) {
            if rec.info.agent_session.as_ref() != Some(&sess) {
                rec.info.agent_session = Some(sess);
                self.persist.notify_one();
                changed = true;
            }
        }
        let gid = rec.info.group_id.clone();
        let pinned = guard
            .groups
            .get(&gid)
            .map(|g| is_task_pinned(&g.session_columns, &params.task_id))
            .unwrap_or(false);
        let snap = Self::snapshot_task_record(&guard.tasks[&params.task_id], pinned, threshold);
        if changed {
            self.notify.notify_waiters();
        }
        Ok(snap)
    }

    /// Nearest *live* task walking up the parent chain from `start` (inclusive). Missing or
    /// exited ancestors are skipped; the group's steward is always the final fallback, so reports
    /// and exit events of orphaned subtasks are never lost.
    fn nearest_live_ancestor(inner: &EngineInner, group_id: &str, start: Option<&str>) -> Option<TaskId> {
        let steward = inner.groups.get(group_id).map(|g| g.steward_id.clone());
        let mut cur = start.map(str::to_string);
        for _ in 0..64 {
            let Some(id) = cur.take() else { break };
            match inner.tasks.get(&id) {
                Some(t) if t.info.exit_code.is_none() => return Some(id),
                Some(t) => cur = t.info.parent_id.clone(),
                None => break,
            }
        }
        steward
    }

    /// Emit `event=status status=idle` for workers that went quiet after working without
    /// reporting, as a fallback wake-up for stewards (called every [`STATUS_POLL_MS`]).
    pub fn poll_status_events(&self) {
        let mut out = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let threshold = guard.settings.idle_threshold_ms;
            let quiet_needed = threshold.max(IDLE_EVENT_QUIET_MS);
            for rec in guard.tasks.values_mut() {
                let now = Self::snapshot_task_record(rec, false, threshold).status;
                let prev = rec.observed_status.replace(now);
                if now == TaskStatus::Running && prev != Some(TaskStatus::Running) {
                    // Viewing a group resizes its PTYs; the redraw that follows is not work.
                    rec.running_is_redraw =
                        now_ms().saturating_sub(rec.resized_at_ms) <= RESIZE_REDRAW_MS;
                }
            }
            Self::escalate_blocked(&mut guard);
            let ids: Vec<TaskId> = guard.tasks.keys().cloned().collect();
            for tid in ids {
                let (status, quiet, group_id, parent, title, last_line) = {
                    let Some(rec) = guard.tasks.get(&tid) else {
                        continue;
                    };
                    if rec.info.role != TaskRole::Worker || rec.info.exit_code.is_some() {
                        continue;
                    }
                    let Some(pty) = rec.pty.as_ref() else {
                        continue;
                    };
                    (
                        Self::snapshot_task_record(rec, false, threshold).status,
                        pty.quiet_ms(),
                        rec.info.group_id.clone(),
                        rec.info.parent_id.clone(),
                        rec.info.title.clone(),
                        pty.log_tail(1).pop().unwrap_or_default(),
                    )
                };
                let rec = guard.tasks.get_mut(&tid).expect("checked above");
                let now = now_ms();
                match status {
                    TaskStatus::Running => {
                        if rec.running_is_redraw {
                            continue;
                        }
                        if rec.run_started_ms == 0 {
                            rec.run_started_ms = now;
                        }
                        // Continuous output so far: from the phase start to the last output.
                        let last_output = now.saturating_sub(quiet);
                        if last_output.saturating_sub(rec.run_started_ms) >= IDLE_EVENT_MIN_BUSY_MS {
                            rec.idle_event_armed = true;
                        }
                        continue;
                    }
                    TaskStatus::Idle => rec.run_started_ms = 0,
                    // Reported (done / blocked): nothing to fall back on.
                    _ => {
                        rec.run_started_ms = 0;
                        rec.idle_event_armed = false;
                        continue;
                    }
                }
                if !rec.idle_event_armed || quiet < quiet_needed {
                    continue;
                }
                rec.idle_event_armed = false;
                let Some(to) = Self::nearest_live_ancestor(&guard, &group_id, parent.as_deref())
                    .or_else(|| guard.groups.get(&group_id).map(|g| g.steward_id.clone()))
                else {
                    continue;
                };
                guard.next_seq += 1;
                let last: String = last_line.chars().take(160).collect();
                let msg = MailboxMessage {
                    seq: guard.next_seq,
                    timestamp_ms: now_ms(),
                    group_id,
                    from_task_id: tid.clone(),
                    from_title: title,
                    to_task_id: to.clone(),
                    kind: MailboxKind::Status,
                    status: TaskStatus::Idle,
                    body: format!(
                        "went idle without reporting; check `agstew logs {tid} --tail 80` (last line: {last})"
                    ),
                    read: false,
                };
                if let Some(target) = guard.tasks.get_mut(&to) {
                    target.mailbox.push(msg.clone());
                    target.info.unread_count = target.mailbox.iter().filter(|m| !m.read).count();
                }
                out.push(msg);
            }
        }
        if out.is_empty() {
            return;
        }
        for msg in out {
            let _ = self.event_tx.send(msg);
        }
        self.notify.notify_waiters();
    }

    pub fn report_task(&self, params: ReportTaskParams) -> Result<MailboxMessage> {
        let msg = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let (group_id, from_title, default_recipient, current_status) = {
                let from_rec = guard
                    .tasks
                    .get_mut(&params.from_task_id)
                    .ok_or_else(|| anyhow!("sender task not found: {}", params.from_task_id))?;
                // Any new report supersedes an earlier unanswered `blocked` question.
                let superseded = from_rec.pending_blocked.take();
                from_rec.info.restored = None;
                if let Some(st) = params.status {
                    from_rec.info.status = st;
                    if st == TaskStatus::Running {
                        from_rec.explicit_quiet_status_at_ms = 0;
                        if let Some(ref p) = from_rec.pty {
                            p.touch_activity();
                        }
                    } else {
                        from_rec.explicit_quiet_status_at_ms = now_ms();
                    }
                }
                from_rec.info.summary = params.message.clone();
                let gid = from_rec.info.group_id.clone();
                let title = from_rec.info.title.clone();
                let st = from_rec.info.status;
                let parent = from_rec.info.parent_id.clone();
                if let Some(nid) = superseded.and_then(|p| p.notification_id) {
                    let reason = format!("{} reported `{}` since", params.from_task_id, st.as_str());
                    Self::auto_resolve(&mut guard, &gid, nid, reason);
                }
                (gid, title, parent, st)
            };

            let steward_fallback = guard
                .groups
                .get(&group_id)
                .map(|g| g.steward_id.clone())
                .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;

            let to_task_id = params.to_task_id.unwrap_or_else(|| {
                Self::nearest_live_ancestor(&guard, &group_id, default_recipient.as_deref())
                    .unwrap_or(steward_fallback)
            });

            guard.next_seq += 1;
            let message = MailboxMessage {
                seq: guard.next_seq,
                timestamp_ms: now_ms(),
                group_id,
                from_task_id: params.from_task_id,
                from_title,
                to_task_id: to_task_id.clone(),
                kind: MailboxKind::Report,
                status: current_status,
                body: params.message,
                read: false,
            };

            let target = guard
                .tasks
                .get_mut(&to_task_id)
                .ok_or_else(|| anyhow!("recipient task not found: {to_task_id}"))?;
            target.mailbox.push(message.clone());
            target.info.unread_count = target.mailbox.iter().filter(|m| !m.read).count();
            Self::notify_on_report(&mut guard, &message, params.status);
            message
        };

        let _ = self.event_tx.send(msg.clone());
        self.notify.notify_waiters();
        Ok(msg)
    }

    pub fn reply_task(&self, params: ReplyTaskParams) -> Result<MailboxMessage> {
        let raw_text = params.message.clone();
        let (msg, fallback_pty, fallback_agent_meta) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let group_id = {
                let target_check = guard
                    .tasks
                    .get(&params.to_task_id)
                    .ok_or_else(|| anyhow!("recipient task not found: {}", params.to_task_id))?;
                if let Some(code) = target_check.info.exit_code {
                    bail!(
                        "task {} process has already exited (code {code}); use `agstew spawn` to launch a new subtask",
                        params.to_task_id
                    );
                }
                target_check.info.group_id.clone()
            };

            let steward_id = guard
                .groups
                .get(&group_id)
                .map(|g| g.steward_id.clone())
                .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;

            let from_id = params.from_task_id.unwrap_or(steward_id);
            let (from_title, from_status) = guard
                .tasks
                .get(&from_id)
                .map(|t| (t.info.title.clone(), t.info.status))
                .unwrap_or_else(|| ("steward".to_string(), TaskStatus::Running));

            guard.next_seq += 1;
            let seq = guard.next_seq;

            let target = guard
                .tasks
                .get_mut(&params.to_task_id)
                .ok_or_else(|| anyhow!("recipient task not found: {}", params.to_task_id))?;

            // Mailbox delivery when someone is waiting on it, or when the task reported `blocked`
            // (it is about to run `agstew wait`; typing the answer into its PTY would strand it).
            let has_mailbox_waiter = target.mailbox_waiters > 0
                || (target.info.status == TaskStatus::Blocked && target.info.exit_code.is_none());
            target.info.status = TaskStatus::Running;
            target.explicit_quiet_status_at_ms = 0;
            let answered = target.pending_blocked.take();

            let (message, direct_pty, agent_meta) = if has_mailbox_waiter {
                let msg = MailboxMessage {
                    seq,
                    timestamp_ms: now_ms(),
                    group_id,
                    from_task_id: from_id,
                    from_title,
                    to_task_id: params.to_task_id.clone(),
                    kind: MailboxKind::Reply,
                    status: from_status,
                    body: params.message,
                    read: false,
                };
                target.mailbox.push(msg.clone());
                (msg, None, None)
            } else {
                // Subtask is alive at its interactive Agent/Shell prompt and NOT waiting on mailbox:
                // automatically forward directly to its PTY using its Agent's configured submit key.
                target.info.summary = params.message.clone();
                let agent_meta = (target.active_agent_id(), target.info.command.clone());
                let msg = MailboxMessage {
                    seq,
                    timestamp_ms: now_ms(),
                    group_id,
                    from_task_id: from_id,
                    from_title,
                    to_task_id: params.to_task_id.clone(),
                    kind: MailboxKind::Reply,
                    status: from_status,
                    body: format!(
                        "{} [auto-delivered to PTY stdin: task had no active mailbox waiter; prefer `agstew send` for follow-up tasks]",
                        params.message
                    ),
                    read: true,
                };
                target.mailbox.push(msg.clone());
                (msg, target.pty.clone(), Some(agent_meta))
            };

            target.info.unread_count = target.mailbox.iter().filter(|m| !m.read).count();
            if let Some(nid) = answered.and_then(|p| p.notification_id) {
                let gid = message.group_id.clone();
                let reason = format!("{} replied: {}", message.from_task_id, one_line(&raw_text, 200));
                Self::auto_resolve(&mut guard, &gid, nid, reason);
            }
            (message, direct_pty, agent_meta)
        };

        if let Some(pty) = fallback_pty {
            let (aid, cmd) = fallback_agent_meta.unwrap_or((None, Vec::new()));
            let submit_frames = self.resolve_task_submit_frames(aid.as_deref(), &cmd, None);
            let text = with_report_reminder(&raw_text, aid.is_some());
            pty.send_text_with_submit(&text, &submit_frames)?;
        } else {
            let _ = self.event_tx.send(msg.clone());
        }
        self.notify.notify_waiters();
        Ok(msg)
    }

    fn on_task_process_exit(&self, task_id: &str, exit_code: i32) {
        let maybe_msg = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(task_rec) = guard.tasks.get_mut(task_id) else {
                return;
            };
            task_rec.info.exit_code = Some(exit_code);
            task_rec.info.alive = false;
            task_rec.exited_at_ms = now_ms();
            let final_status = if task_rec.info.status == TaskStatus::Done || exit_code == 0 {
                TaskStatus::Done
            } else {
                TaskStatus::Exited
            };
            let failed = exit_code != 0 && task_rec.info.status != TaskStatus::Done;
            task_rec.info.status = final_status;
            task_rec.info.summary = format!("Exited (code {exit_code})");
            let pending = task_rec.pending_blocked.take();
            let last_output = if failed {
                task_rec.pty.as_ref().map(|p| p.log_tail(8)).unwrap_or_default()
            } else {
                Vec::new()
            };

            let gid = task_rec.info.group_id.clone();
            let from_title = task_rec.info.title.clone();
            let parent = task_rec.info.parent_id.clone();
            let is_steward = task_rec.info.role == TaskRole::Steward;
            if let Some(nid) = pending.and_then(|p| p.notification_id) {
                let reason = format!("{task_id} exited (code {exit_code})");
                Self::auto_resolve(&mut guard, &gid, nid, reason);
            }
            if failed {
                let mut body = format!("{task_id} · {from_title} exited with code {exit_code}.");
                let tail: Vec<&String> = last_output.iter().filter(|l| !l.trim().is_empty()).collect();
                if !tail.is_empty() {
                    body.push_str("\n\nLast output:");
                    for l in tail {
                        body.push_str("\n  ");
                        body.push_str(l);
                    }
                }
                Self::push_notification(
                    &mut guard,
                    &gid,
                    task_id,
                    NotificationKind::Info,
                    NotificationSource::Exit,
                    format!("Exited with code {exit_code}"),
                    body,
                );
            }

            if is_steward {
                None
            } else {
                let recipient = Self::nearest_live_ancestor(&guard, &gid, parent.as_deref());
                if let Some(to_id) = recipient {
                    guard.next_seq += 1;
                    let msg = MailboxMessage {
                        seq: guard.next_seq,
                        timestamp_ms: now_ms(),
                        group_id: gid,
                        from_task_id: task_id.to_string(),
                        from_title,
                        to_task_id: to_id.clone(),
                        kind: MailboxKind::Exited,
                        status: final_status,
                        body: format!("Process exited with code {exit_code}"),
                        read: false,
                    };
                    if let Some(target_rec) = guard.tasks.get_mut(&to_id) {
                        target_rec.mailbox.push(msg.clone());
                        target_rec.info.unread_count =
                            target_rec.mailbox.iter().filter(|m| !m.read).count();
                    }
                    Some(msg)
                } else {
                    None
                }
            }
        };

        if let Some(msg) = maybe_msg {
            let _ = self.event_tx.send(msg);
        }
        self.notify.notify_waiters();
    }

    pub fn get_inbox(&self, task_id: &str, mark_read: bool) -> Result<Vec<MailboxMessage>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard
            .tasks
            .get_mut(task_id)
            .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
        let mut out = Vec::new();
        for m in &mut rec.mailbox {
            if !m.read {
                out.push(m.clone());
                if mark_read {
                    m.read = true;
                }
            }
        }
        if mark_read {
            rec.codex_wake_pending_ms = 0;
        }
        rec.info.unread_count = rec.mailbox.iter().filter(|m| !m.read).count();
        Ok(out)
    }

    /// Wake a Codex steward for the mailbox event `msg` by pushing one `[agstew event]` line
    /// into its thread with `codex queue` (the Codex counterpart of Claude Code's `Monitor` on
    /// `agstew watch`). Called by the daemon for every event; it never blocks: the queue call
    /// runs on its own thread, time-boxed.
    ///
    /// Only for a live steward whose foreground agent is `codex` and whose thread id agstew
    /// knows, that is not already blocked in `agstew wait` (that wait delivers the event).
    /// Coalesced: while an earlier push has not been consumed (the task has not read its
    /// mailbox since; at most [`CODEX_WAKE_STALE_MS`]) no further wake is pushed, so several
    /// events cause one turn. When the installed codex cannot queue or the call fails, nothing
    /// else happens (the event stays in the mailbox) and the daemon log says why.
    pub fn codex_wake_on_event(self: &Arc<Self>, msg: &MailboxMessage) {
        if !codex_wake::wake_enabled_by_env() {
            return;
        }
        let now = now_ms();
        let (thread, cwd) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rec) = guard.tasks.get_mut(&msg.to_task_id) else {
                return;
            };
            if rec.info.role != TaskRole::Steward
                || rec.info.exit_code.is_some()
                || rec.pty.is_none()
                || rec.active_agent_id().as_deref() != Some("codex")
                || rec.mailbox_waiters > 0
                || !rec.mailbox.iter().any(|m| m.seq == msg.seq && !m.read)
            {
                return;
            }
            let Some(sess) = rec.info.agent_session.as_ref().filter(|s| s.agent == "codex") else {
                drop(guard);
                append_log(
                    &self.socket_path,
                    LogFileKind::Daemon,
                    "INFO",
                    &format!(
                        "codex wake for {}: thread id not known yet (the steward has not run an agstew command); event left in the mailbox",
                        msg.to_task_id
                    ),
                );
                return;
            };
            if rec.codex_wake_pending_ms != 0
                && now.saturating_sub(rec.codex_wake_pending_ms) < CODEX_WAKE_STALE_MS
            {
                return;
            }
            rec.codex_wake_pending_ms = now;
            (sess.id.clone(), rec.info.cwd.clone())
        };
        let engine = Arc::clone(self);
        let text = codex_wake::wake_message(msg);
        let task_id = msg.to_task_id.clone();
        let spawned = std::thread::Builder::new()
            .name("codex-wake".into())
            .spawn(move || engine.run_codex_wake(&task_id, now, &thread, &cwd, &text));
        if spawned.is_err() {
            self.clear_codex_wake(&msg.to_task_id, now);
        }
    }

    fn clear_codex_wake(&self, task_id: &str, stamp: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.tasks.get_mut(task_id) {
            if rec.codex_wake_pending_ms == stamp {
                rec.codex_wake_pending_ms = 0;
            }
        }
    }

    fn run_codex_wake(&self, task_id: &str, stamp: u64, thread: &str, cwd: &str, text: &str) {
        let log = |level: &str, m: String| append_log(&self.socket_path, LogFileKind::Daemon, level, &m);
        let fail = |why: String| {
            self.clear_codex_wake(task_id, stamp);
            log(
                "WARN",
                format!("codex wake for {task_id} not sent ({why}); the event stays in the mailbox (`agstew inbox` / `agstew wait`)"),
            );
        };
        let Some(bin) = codex_wake::real_codex_binary() else {
            return fail("no `codex` binary on PATH".into());
        };
        if !codex_wake::queue_supported() {
            return fail(format!("{} has no `queue` subcommand", bin.display()));
        }
        let cmd = codex_wake::queue_command(&bin, thread, text, Some(Path::new(cwd)));
        match codex_wake::run_with_timeout(cmd, codex_wake::QUEUE_TIMEOUT) {
            Some(out) if out.status.success() => log(
                "INFO",
                format!("codex wake queued for {task_id} (thread {thread}): {text}"),
            ),
            Some(out) => {
                let err = String::from_utf8_lossy(&out.stderr).replace('\n', " ");
                fail(format!("`codex queue` exited with {}: {}", out.status, err.trim()))
            }
            None => fail(format!(
                "`codex queue` did not finish within {}s or could not start",
                codex_wake::QUEUE_TIMEOUT.as_secs()
            )),
        }
    }

    pub fn mark_message_read(&self, task_id: &str, seq: u64) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.tasks.get_mut(task_id) {
            for m in &mut rec.mailbox {
                if m.seq == seq {
                    m.read = true;
                }
            }
            rec.codex_wake_pending_ms = 0;
            rec.info.unread_count = rec.mailbox.iter().filter(|m| !m.read).count();
        }
    }

    pub fn resolve_default_recipient(
        &self,
        target_task: Option<&str>,
        group_id: Option<&str>,
    ) -> Result<TaskId> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tid) = target_task {
            if guard.tasks.contains_key(tid) {
                return Ok(tid.to_string());
            }
            bail!("task not found: {tid}");
        }
        let gid = match group_id {
            Some(g) => g.to_string(),
            None => guard
                .group_order
                .first()
                .cloned()
                .ok_or_else(|| anyhow!("no workgroup available"))?,
        };
        let g = guard
            .groups
            .get(&gid)
            .ok_or_else(|| anyhow!("workgroup not found: {gid}"))?;
        Ok(g.steward_id.clone())
    }

    /// Whether the task's PTY is still streaming output (snapshot status `Running`).
    fn task_output_still_flowing(&self, task_id: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t) = guard.tasks.get(task_id) else {
            return false;
        };
        if t.info.exit_code.is_some() {
            return false;
        }
        let threshold = guard.settings.idle_threshold_ms;
        Self::snapshot_task_record(t, false, threshold).status == TaskStatus::Running
    }

    /// Hold back a `status=done` report wake-up until the sender's terminal has settled.
    ///
    /// Interactive agents (notably Claude Code) usually call `agstew report --status done` as a
    /// tool call and then keep streaming their final answer. Waking the steward immediately makes
    /// it summarize before the subtask's final output exists, so `watch` / `wait` deliver the event
    /// only once the sender's PTY has been quiet for the idle threshold (capped at
    /// [`DONE_SETTLE_MAX_MS`]). Other events are delivered immediately.
    pub async fn settle_before_delivery(&self, msg: &MailboxMessage) {
        if msg.kind != MailboxKind::Report || msg.status != TaskStatus::Done {
            return;
        }
        let threshold = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.settings.idle_threshold_ms
        };
        let start = tokio::time::Instant::now();
        let max = Duration::from_millis(DONE_SETTLE_MAX_MS);
        // A full quiet window lets the sender start printing its trailing output first.
        tokio::time::sleep(Duration::from_millis(threshold + 500).min(max)).await;
        while start.elapsed() < max && self.task_output_still_flowing(&msg.from_task_id) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn wait_events(
        self: &Arc<Self>,
        params: WaitEventsParams,
    ) -> Result<Vec<MailboxMessage>> {
        let target_id = self.resolve_default_recipient(
            params.target_task_id.as_deref(),
            params.group_id.as_deref(),
        )?;
        let _waiter_guard = self.acquire_mailbox_waiter(&target_id);

        let deadline = params
            .timeout_ms
            .map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms));

        loop {
            let notified = self.notify.notified();
            let ready: Option<Vec<MailboxMessage>> = 'scan: {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if params.wait_all_children {
                    let group_id = guard
                        .tasks
                        .get(&target_id)
                        .map(|t| t.info.group_id.clone())
                        .ok_or_else(|| anyhow!("task not found: {target_id}"))?;

                    let children: Vec<&TaskRecord> = guard
                        .tasks
                        .values()
                        .filter(|t| {
                            t.info.group_id == group_id
                                && t.info.id != target_id
                                && (t.info.parent_id.as_deref() == Some(target_id.as_str())
                                    || params.target_task_id.is_none())
                        })
                        .collect();

                    let any_blocked = children.iter().any(|c| c.info.status == TaskStatus::Blocked);
                    let all_finished = children.iter().all(|c| {
                        c.info.exit_code.is_some()
                            || matches!(c.info.status, TaskStatus::Done | TaskStatus::Exited)
                    });

                    if children.is_empty() || any_blocked || all_finished {
                        let rec = guard.tasks.get_mut(&target_id).unwrap();
                        let mut drained = Vec::new();
                        for m in &mut rec.mailbox {
                            if !m.read {
                                if let Some(ref filter_from) = params.filter_from_task_id {
                                    if &m.from_task_id != filter_from {
                                        continue;
                                    }
                                }
                                m.read = true;
                                drained.push(m.clone());
                            }
                        }
                        rec.codex_wake_pending_ms = 0;
                        rec.info.unread_count = rec.mailbox.iter().filter(|m| !m.read).count();
                        break 'scan Some(drained);
                    }
                } else {
                    let rec = guard
                        .tasks
                        .get_mut(&target_id)
                        .ok_or_else(|| anyhow!("task not found: {target_id}"))?;
                    let mut matched = Vec::new();
                    for m in &mut rec.mailbox {
                        if !m.read {
                            if let Some(ref filter_from) = params.filter_from_task_id {
                                if &m.from_task_id != filter_from {
                                    continue;
                                }
                            }
                            m.read = true;
                            matched.push(m.clone());
                        }
                    }
                    rec.info.unread_count = rec.mailbox.iter().filter(|m| !m.read).count();
                    if !matched.is_empty() {
                        rec.codex_wake_pending_ms = 0;
                        break 'scan Some(matched);
                    }
                }
                None
            };
            if let Some(msgs) = ready {
                for m in &msgs {
                    self.settle_before_delivery(m).await;
                }
                return Ok(msgs);
            }

            if let Some(dl) = deadline {
                if tokio::time::Instant::now() >= dl {
                    return Ok(Vec::new());
                }
                if tokio::time::timeout_at(dl, notified).await.is_err() {
                    return Ok(Vec::new());
                }
            } else {
                notified.await;
            }
        }
    }

    pub fn get_logs(&self, task_id: &str, tail: usize) -> Result<Vec<String>> {
        let pty = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            rec.pty
                .clone()
                .ok_or_else(|| anyhow!("task has no active terminal buffer: {task_id}"))?
        };
        Ok(pty.log_tail(tail))
    }

    pub fn send_input(
        &self,
        task_id: &str,
        text: &str,
        press_enter: bool,
        submit_key_override: Option<&str>,
        report_reminder: bool,
    ) -> Result<()> {
        let (pty, agent_id, cmd, is_worker) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get_mut(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            if let Some(code) = rec.info.exit_code {
                bail!("task {task_id} process has already exited (code {code}); cannot send input");
            }
            let mut answered = None;
            if press_enter {
                rec.info.status = TaskStatus::Running;
                rec.explicit_quiet_status_at_ms = 0;
                if !text.trim().is_empty() {
                    rec.info.summary = text.trim().to_string();
                }
                // Input typed into a task that asked a `blocked` question answers it.
                answered = rec.pending_blocked.take();
                rec.info.restored = None;
            }
            let pty = rec
                .pty
                .clone()
                .ok_or_else(|| anyhow!("task has no PTY: {task_id}"))?;
            let out = (
                pty,
                rec.active_agent_id(),
                rec.info.command.clone(),
                rec.info.role == TaskRole::Worker,
            );
            let gid = rec.info.group_id.clone();
            if let Some(nid) = answered.and_then(|p| p.notification_id) {
                let reason = format!("input was sent to {task_id}: {}", one_line(text, 200));
                Self::auto_resolve(&mut guard, &gid, nid, reason);
            }
            out
        };
        if press_enter {
            let submit_frames =
                self.resolve_task_submit_frames(agent_id.as_deref(), &cmd, submit_key_override);
            let text = with_report_reminder(
                text,
                report_reminder && is_worker && agent_id.is_some(),
            );
            pty.send_text_with_submit(&text, &submit_frames)
        } else {
            pty.send_text_with_submit(text, &[])
        }
    }

    pub fn write_pty_raw(&self, task_id: &str, data: &[u8]) -> Result<()> {
        let pty = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get_mut(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            if rec.info.exit_code.is_none() && (data.contains(&b'\r') || data.contains(&b'\n')) {
                rec.explicit_quiet_status_at_ms = 0;
                rec.info.restored = None;
                if matches!(rec.info.status, TaskStatus::Done | TaskStatus::Blocked) {
                    rec.info.status = TaskStatus::Running;
                }
            }
            rec.pty
                .clone()
                .ok_or_else(|| anyhow!("task has no PTY: {task_id}"))?
        };
        pty.write_bytes(data)
    }

    pub fn resize_pty(&self, task_id: &str, rows: u16, cols: u16) -> Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rec = guard
            .tasks
            .get_mut(task_id)
            .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
        let pty = rec
            .pty
            .clone()
            .ok_or_else(|| anyhow!("task has no PTY: {task_id}"))?;
        if pty.size() != (rows.max(2), cols.max(8)) {
            rec.resized_at_ms = now_ms();
        }
        drop(guard);
        pty.resize(rows, cols)
    }

    pub fn scroll_pty(&self, task_id: &str, delta_lines: i32) -> Result<()> {
        let pty = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            rec.pty
                .clone()
                .ok_or_else(|| anyhow!("task has no PTY: {task_id}"))?
        };
        let _ = pty.scroll(delta_lines);
        Ok(())
    }

    pub fn get_screens(&self, task_ids: &[TaskId]) -> Vec<ScreenSnapshot> {
        let ptys: Vec<Arc<PtySession>> = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            task_ids
                .iter()
                .filter_map(|id| guard.tasks.get(id).and_then(|r| r.pty.clone()))
                .collect()
        };
        ptys.into_iter().map(|p| p.screen_snapshot()).collect()
    }

    pub fn set_pin(&self, task_id: &str, pinned: bool) -> Result<TaskInfo> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let threshold = guard.settings.idle_threshold_ms;
        let gid = guard
            .tasks
            .get(task_id)
            .map(|t| t.info.group_id.clone())
            .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
        {
            let g = guard
                .groups
                .get_mut(&gid)
                .ok_or_else(|| anyhow!("workgroup not found: {gid}"))?;
            if pinned {
                pin_task_default(&mut g.session_columns, task_id.to_string());
                if g.preview_task_id.as_deref() == Some(task_id) {
                    g.preview_task_id = None;
                }
            } else {
                unpin_task(&mut g.session_columns, task_id);
            }
        }
        let is_pinned = guard
            .groups
            .get(&gid)
            .map(|g| is_task_pinned(&g.session_columns, task_id))
            .unwrap_or(false);
        guard.tasks.get_mut(task_id).unwrap().info.pinned = is_pinned;
        Ok(Self::snapshot_task_record(
            &guard.tasks[task_id],
            is_pinned,
            threshold,
        ))
    }

    pub fn set_preview(&self, group_id: &str, task_id: Option<&str>) -> Result<WorkGroupInfo> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tid) = task_id {
            let belongs = guard
                .tasks
                .get(tid)
                .map(|t| t.info.group_id == group_id)
                .unwrap_or(false);
            if !belongs {
                bail!("task {tid} does not belong to workgroup {group_id}");
            }
        }
        {
            let g = guard
                .groups
                .get_mut(group_id)
                .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
            match task_id {
                Some(tid) if !is_task_pinned(&g.session_columns, tid) => {
                    g.preview_task_id = Some(tid.to_string());
                }
                _ => {
                    g.preview_task_id = None;
                }
            }
        }
        Ok(Self::snapshot_group(&guard, guard.groups.get(group_id).unwrap()))
    }

    pub fn move_card(
        &self,
        group_id: &str,
        task_id: &str,
        target: CardMoveTarget,
    ) -> Result<WorkGroupInfo> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.tasks.contains_key(task_id) {
            bail!("task not found: {task_id}");
        }
        let g = guard
            .groups
            .get_mut(group_id)
            .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
        if !g.task_order.iter().any(|t| t == task_id) {
            bail!("task {task_id} does not belong to workgroup {group_id}");
        }
        move_card(&mut g.card_grid, task_id.to_string(), target);
        Ok(Self::snapshot_group(&guard, guard.groups.get(group_id).unwrap()))
    }

    pub fn set_session_weights(
        &self,
        group_id: &str,
        col_index: Option<usize>,
        weights: &[u16],
    ) -> Result<WorkGroupInfo> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let g = guard
            .groups
            .get_mut(group_id)
            .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
        let col_weights = if col_index.is_none() && weights.len() == g.session_columns.len() + 1 {
            // Trailing entry = temporary preview column.
            g.preview_weight = weights[weights.len() - 1].clamp(1, 10_000);
            &weights[..weights.len() - 1]
        } else {
            weights
        };
        set_session_weights(&mut g.session_columns, col_index, col_weights).map_err(|e| anyhow!(e))?;
        Ok(Self::snapshot_group(&guard, guard.groups.get(group_id).unwrap()))
    }

    pub fn move_session(
        &self,
        group_id: &str,
        task_id: &str,
        target: SessionMoveTarget,
    ) -> Result<WorkGroupInfo> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.tasks.contains_key(task_id) {
            bail!("task not found: {task_id}");
        }
        {
            let g = guard
                .groups
                .get_mut(group_id)
                .ok_or_else(|| anyhow!("workgroup not found: {group_id}"))?;
            if !g.task_order.iter().any(|t| t == task_id) {
                bail!("task {task_id} does not belong to workgroup {group_id}");
            }
            move_session(&mut g.session_columns, task_id.to_string(), target);
            if g.preview_task_id.as_deref() == Some(task_id) {
                g.preview_task_id = None;
            }
        }
        if let Some(rec) = guard.tasks.get_mut(task_id) {
            rec.info.pinned = true;
        }
        Ok(Self::snapshot_group(&guard, guard.groups.get(group_id).unwrap()))
    }

    /// `(worktree_path, shared_with_another_task, unsaved_work)` for a task's worktree.
    pub fn worktree_status(&self, task_id: &str) -> Result<(Option<String>, bool, Option<String>)> {
        let (path, shared) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            let Some(path) = rec.info.worktree_path.clone() else {
                return Ok((None, false, None));
            };
            let shared = guard
                .tasks
                .values()
                .any(|t| t.info.id != task_id && t.info.worktree_path.as_deref() == Some(&path));
            (path, shared)
        };
        let work = worktree_work_summary(Path::new(&path));
        Ok((Some(path), shared, work))
    }

    pub fn kill_task(&self, task_id: &str, remove_worktree: bool) -> Result<()> {
        let (pty, wt_cleanup) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let rec = guard
                .tasks
                .get(task_id)
                .ok_or_else(|| anyhow!("task not found: {task_id}"))?;
            if rec.info.role == TaskRole::Steward {
                bail!(
                    "cannot remove the primary steward task {task_id}; close the workgroup instead"
                );
            }
            let gid = rec.info.group_id.clone();
            let rec = guard.tasks.remove(task_id).unwrap();
            // Re-parent the closed task's direct children to its nearest live ancestor (the
            // steward at the latest) so their reports, exit events and `wait --all` keep working.
            let adoptive = Self::nearest_live_ancestor(&guard, &gid, rec.info.parent_id.as_deref());
            for t in guard.tasks.values_mut() {
                if t.info.group_id == gid && t.info.parent_id.as_deref() == Some(task_id) {
                    t.info.parent_id = adoptive.clone();
                }
            }
            // Its open notifications are settled: nothing to go to any more.
            let open_ids: Vec<u64> = guard
                .groups
                .get(&gid)
                .map(|g| {
                    g.notifications
                        .iter()
                        .filter(|n| n.is_open() && n.task_id == task_id)
                        .map(|n| n.id)
                        .collect()
                })
                .unwrap_or_default();
            for id in open_ids {
                Self::auto_resolve(&mut guard, &gid, id, format!("{task_id} was closed"));
            }
            let mut wt_info = None;
            if let Some(g) = guard.groups.get_mut(&gid) {
                g.task_order.retain(|id| id != task_id);
                remove_card_keep_preference(&mut g.card_grid, task_id);
                unpin_task(&mut g.session_columns, task_id);
                if g.preview_task_id.as_deref() == Some(task_id) {
                    g.preview_task_id = None;
                }
                if remove_worktree {
                    if let Some(wt_path) = rec.info.worktree_path.clone() {
                        // `<repo>/.agstew/worktrees/<slug>` → its repo, independent of where the
                        // group (Main) is now.
                        let wt = PathBuf::from(wt_path);
                        let repo = wt
                            .ancestors()
                            .nth(3)
                            .map(PathBuf::from)
                            .unwrap_or_else(|| PathBuf::from(g.root_dir.clone()));
                        wt_info = Some((repo, wt));
                    }
                }
            }
            // Never remove a worktree another open task still works in.
            if let Some(ref wt) = rec.info.worktree_path {
                if guard
                    .tasks
                    .values()
                    .any(|t| t.info.worktree_path.as_deref() == Some(wt.as_str()))
                {
                    wt_info = None;
                }
            }

            // A user-initiated close (TUI `Close` / `agstew kill`) is deliberately NOT turned into a
            // mailbox event: the steward must not be woken to comment on it. Waking waiters below
            // still lets `agstew watch` exit once no watched subtask remains ("Monitor ended").

            (rec.pty, wt_info)
        };

        if let Some(pty) = pty {
            let _ = pty.kill();
        }
        if let Some((base, wt_path)) = wt_cleanup {
            cleanup_worktree(&base, &wt_path).context("failed cleaning up git worktree")?;
        }
        append_log(
            &self.socket_path,
            LogFileKind::Daemon,
            "INFO",
            &format!("killed task id={task_id} remove_worktree={remove_worktree}"),
        );
        self.persist.notify_one();
        self.notify.notify_waiters();
        Ok(())
    }

    /// Snapshot everything for a live restart. PTY masters stay open (CLOEXEC cleared) so they
    /// survive the coming `exec`; after this call the process must exec or exit.
    pub fn export_handoff(&self) -> EngineHandoff {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let groups = guard
            .group_order
            .iter()
            .filter_map(|gid| guard.groups.get(gid))
            .map(|g| GroupHandoff {
                id: g.id.clone(),
                name: g.name.clone(),
                root_dir: g.root_dir.clone(),
                steward_id: g.steward_id.clone(),
                task_order: g.task_order.clone(),
                card_grid: g.card_grid.clone(),
                session_columns: g.session_columns.clone(),
                preview_task_id: g.preview_task_id.clone(),
                preview_weight: g.preview_weight,
                created_at_ms: g.created_at_ms,
                task_seq: g.task_seq,
                notifications: g.notifications.clone(),
            })
            .collect();
        let tasks = guard
            .tasks
            .values()
            .map(|t| TaskHandoff {
                info: t.info.clone(),
                mailbox: t.mailbox.clone(),
                explicit_quiet_status_at_ms: t.explicit_quiet_status_at_ms,
                agent_pid: t.agent_pid,
                pty: t
                    .pty
                    .as_ref()
                    .filter(|_| t.info.exit_code.is_none())
                    .map(|p| p.handoff()),
                pending_blocked: t.pending_blocked.clone(),
            })
            .collect();
        EngineHandoff {
            version: HANDOFF_VERSION,
            next_group_num: guard.next_group_num,
            next_seq: guard.next_seq,
            settings: guard.settings.clone(),
            group_order: guard.group_order.clone(),
            groups,
            tasks,
            next_notification_id: guard.next_notification_id,
        }
    }

    /// Rebuild a freshly started engine from a hand-off, re-attaching every live PTY.
    pub fn import_handoff(self: &Arc<Self>, h: EngineHandoff) -> Result<()> {
        if h.version != HANDOFF_VERSION {
            bail!("unsupported hand-off version {}", h.version);
        }
        let registry = self.registry();
        let keep_history = h.settings.save_screen_history;
        let cur_dir = crate::reboot::current_dir(&self.runtime_dir());
        let mut tasks = HashMap::new();
        for mut t in h.tasks {
            // A hand-off from an older daemon carries no card label: derive it from the agent id.
            if t.info.agent_label.is_none() {
                t.info.agent_label = Self::agent_label_for(&registry, t.info.agent_id.as_deref());
            }
            let tid = t.info.id.clone();
            let pty = match t.pty {
                Some(ph) => {
                    let engine_weak = Arc::downgrade(self);
                    let exit_tid = tid.clone();
                    // The screen history saved for the reboot snapshot carries on in memory.
                    let seed = keep_history.then(|| {
                        std::fs::read(crate::reboot::scrollback_file(&cur_dir, &tid)).unwrap_or_default()
                    });
                    match PtySession::resume(tid.clone(), ph, DEFAULT_LOG_CAPACITY, seed, move |code| {
                        if let Some(eng) = engine_weak.upgrade() {
                            eng.on_task_process_exit(&exit_tid, code);
                        }
                    }) {
                        Ok(p) => Some(p),
                        Err(err) => {
                            append_log(
                                &self.socket_path,
                                LogFileKind::Daemon,
                                "WARN",
                                &format!("could not re-attach PTY of {tid}: {err:#}"),
                            );
                            None
                        }
                    }
                }
                None => None,
            };
            let has_pty = pty.is_some();
            tasks.insert(
                tid,
                TaskRecord {
                    info: t.info,
                    mailbox: t.mailbox,
                    mailbox_waiters: 0,
                codex_wake_pending_ms: 0,
                    explicit_quiet_status_at_ms: t.explicit_quiet_status_at_ms,
                    pty,
                    agent_pid: t.agent_pid,
                    run_started_ms: 0,
                    idle_event_armed: false,
                    observed_status: None,
                    // Restoring nudges every PTY with SIGWINCH so full-screen apps repaint; that
                    // redraw is no update (no red dot, no idle event), like a TUI resize.
                    resized_at_ms: if has_pty { now_ms() } else { 0 },
                    running_is_redraw: false,
                    pending_blocked: t.pending_blocked,
                    exited_at_ms: 0,
                },
            );
        }
        let groups = h
            .groups
            .into_iter()
            .map(|g| {
                (
                    g.id.clone(),
                    WorkGroupRecord {
                        id: g.id,
                        name: g.name,
                        root_dir: g.root_dir,
                        steward_id: g.steward_id,
                        task_order: g.task_order,
                        card_grid: g.card_grid,
                        session_columns: g.session_columns,
                        preview_task_id: g.preview_task_id,
                        preview_weight: g.preview_weight,
                        created_at_ms: g.created_at_ms,
                        task_seq: g.task_seq,
                        notifications: g.notifications,
                    },
                )
            })
            .collect();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.next_group_num = h.next_group_num;
        guard.next_seq = h.next_seq;
        guard.settings = h.settings;
        guard.group_order = h.group_order;
        guard.groups = groups;
        guard.tasks = tasks;
        guard.next_notification_id = h.next_notification_id;
        Ok(())
    }

    pub fn shutdown_all(&self) {
        let ptys: Vec<Arc<PtySession>> = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .tasks
                .values_mut()
                .filter_map(|t| t.pty.take())
                .collect()
        };
        for p in ptys {
            let _ = p.kill();
        }
        self.notify.notify_waiters();
    }
}

/// First non-empty line of `text`, trimmed and cut to `max` chars (with `…`).
fn one_line(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    if line.chars().count() <= max {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod reminder_tests {
    use super::*;

    #[test]
    fn report_reminder_is_appended_once_and_only_when_enabled() {
        let t = with_report_reminder("Now add tests", true);
        assert!(t.starts_with("Now add tests (agstew:") && t.contains("agstew report --status done"));
        assert_eq!(with_report_reminder("Now add tests", false), "Now add tests");
        // Already mentions reporting / empty input: untouched.
        let own = "fix it, then agstew report -s done";
        assert_eq!(with_report_reminder(own, true), own);
        assert_eq!(with_report_reminder("  ", true), "  ");
        // Slash commands / shell mode are delivered verbatim.
        assert_eq!(with_report_reminder("/compact", true), "/compact");
        assert_eq!(with_report_reminder("!ls", true), "!ls");
    }
}

#[cfg(test)]
mod notification_tests {
    use super::*;

    #[test]
    fn settings_file_fresh_start_reload_and_writes() {
        let dir = std::env::temp_dir().join(format!("agstew-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("settings.json");
        let sock = dir.join("agstew.sock");
        // No file: defaults; a change writes it.
        let e = StewardEngine::new(sock.clone());
        e.use_settings_file(file.clone(), false);
        assert!(e.notifications_enabled());
        assert!(e.get_settings().delegation_reminder, "the delegation reminder is on by default");
        assert!(e.get_settings().steward_picks_model, "steward_picks_model is on by default");
        assert!(!e.get_settings().auto_approve, "auto_approve is off by default");
        e.update_settings(SettingsChange {
            notifications_enabled: Some(false),
            delegation_reminder: Some(false),
            steward_picks_model: Some(false),
            auto_approve: Some(true),
            theme: Some("ocean".into()),
            ..Default::default()
        })
        .unwrap();
        let saved: DaemonSettings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(
            !saved.notifications_enabled
                && !saved.delegation_reminder
                && !saved.steward_picks_model
                && saved.auto_approve
                && saved.theme == "ocean"
        );
        // A fresh daemon takes every setting from the file.
        let fresh = StewardEngine::new(sock.clone());
        fresh.use_settings_file(file.clone(), false);
        assert_eq!(fresh.get_settings(), saved);
        // After a reload the handed-over settings stand, but the switches come from the file
        // (a hand-off from a build that does not know it says nothing about it).
        let reloaded = StewardEngine::new(sock.clone());
        reloaded.inner.lock().unwrap().settings.theme = "violet".into();
        reloaded.use_settings_file(file.clone(), true);
        let st = reloaded.get_settings();
        assert_eq!(
            (
                st.theme.as_str(),
                st.notifications_enabled,
                st.delegation_reminder,
                st.steward_picks_model,
                st.auto_approve
            ),
            ("violet", false, false, false, true)
        );
        // Off: nothing raised, `raise` refused; questions asked before never escalate.
        assert!(fresh
            .raise_notification(Some("g1"), None, NotificationKind::Decision, "x", "")
            .unwrap_err()
            .to_string()
            .starts_with("not raised: the user turned notifications off"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_line_takes_the_first_non_empty_line_and_cuts_it() {
        assert_eq!(one_line("\n  \n  Ship it?  \nmore", 50), "Ship it?");
        assert_eq!(one_line("abcdef", 4), "abc…");
        assert_eq!(one_line("", 4), "");
    }

    /// A hand-off written by 0.1.3 / the red-dot build (`activity_seq` / `seen_seq`, no
    /// notifications) loads with an empty notification list; one written by this build still
    /// loads in those older daemons (they ignore the new fields), so `agstew reload` works both
    /// ways.
    #[test]
    fn handoff_is_compatible_with_the_previous_format_both_ways() {
        let old_group = r#"{"id":"g1","name":"A","root_dir":"/tmp","steward_id":"g1.t1",
            "task_order":["g1.t1"],"card_grid":{"rows":[["g1.t1"]],"preferred_rows":1},
            "session_columns":[],"preview_task_id":null,"preview_weight":100,"created_at_ms":1,
            "task_seq":1,"activity_seq":7,"seen_seq":3}"#;
        let g: GroupHandoff = serde_json::from_str(old_group).unwrap();
        assert!(g.notifications.is_empty());
        let old_settings = r#"{"idle_threshold_ms":1800,"theme":"slate","pin_new_tasks":true}"#;
        let st: DaemonSettings = serde_json::from_str(old_settings).unwrap();
        assert_eq!(st.blocked_escalation_ms, 600_000);
        let old_engine = r#"{"version":1,"next_group_num":1,"next_seq":5,
            "settings":{"idle_threshold_ms":1800,"theme":"slate","pin_new_tasks":true},
            "group_order":[],"groups":[],"tasks":[]}"#;
        let h: EngineHandoff = serde_json::from_str(old_engine).unwrap();
        assert_eq!((h.next_seq, h.next_notification_id), (5, 0));

        // The previous build's shape of a group hand-off: our output must load into it.
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct PrevGroupHandoff {
            id: GroupId,
            task_order: Vec<TaskId>,
            card_grid: CardGridLayout,
            session_columns: Vec<SessionColumn>,
            task_seq: u64,
            #[serde(default)]
            activity_seq: u64,
            #[serde(default)]
            seen_seq: u64,
        }
        let mut g = g;
        g.notifications.push(Notification {
            id: 1,
            group_id: "g1".into(),
            task_id: "g1.t1".into(),
            task_title: "Main".into(),
            kind: NotificationKind::Decision,
            source: NotificationSource::Steward,
            title: "t".into(),
            body: "b".into(),
            created_at_ms: 1,
            status: NotificationStatus::Open,
            handled_by: None,
            handled_reason: None,
            handled_at_ms: None,
        });
        let json = serde_json::to_string(&g).unwrap();
        let prev: PrevGroupHandoff = serde_json::from_str(&json).unwrap();
        assert_eq!((prev.activity_seq, prev.seen_seq), (0, 0));
        let back: GroupHandoff = serde_json::from_str(&json).unwrap();
        assert_eq!(back.notifications.len(), 1);
    }
}

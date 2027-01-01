//! Restoring sessions after the whole computer restarted.
//!
//! A live daemon keeps `~/.agstew/state/current/`: `snapshot.json` (WorkGroups, tasks, layout,
//! mailboxes, notifications and what each pane was running) and `scrollback/<task>.bin` (the
//! raw output each session put on screen). Both are written a moment after something changes
//! (closing a task or a WorkGroup immediately), and a final time when the daemon goes down,
//! with how it ended (`ended_by`: `agstew stop`, `agstew restart`, a signal).
//!
//! A daemon that starts fresh (not through `agstew reload`) never writes over what its
//! predecessor left in `current/`: it moves it to `pending/` (however the old daemon ended:
//! that is what `agstew resume` and the TUI's restore dialog offer), or to
//! `archive/<time>-<why>/` when it cannot be offered (unreadable, incomplete). `agstew stop
//! --discard` archives `current/` itself (`<time>-discarded`). Restoring (all or part of it) or
//! declining moves `pending/` to the archive too; nothing is deleted except by the user (a
//! snapshot without any WorkGroup holds nothing to restore and is removed). Every directory is
//! `0700`, every file `0600`.

use crate::agents::AgentRegistry;
use crate::pty::ForegroundProcess;
use agstew_proto::{
    CardGridLayout, GroupId, MailboxMessage, Notification, RestoreMode, SessionColumn,
    SessionEnd, TaskId, TaskInfo,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Version of `snapshot.json`. A snapshot with a higher version (written by a newer agstew) is
/// never restored or overwritten by this build; `agstew resume --discard` archives it.
pub const SNAPSHOT_SCHEMA: u32 = 1;

/// Total screen history kept on disk for all sessions together.
pub const HISTORY_TOTAL_MAX: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebootSnapshot {
    pub schema: u32,
    pub agstew_version: String,
    pub saved_at_ms: u64,
    pub daemon_pid: u32,
    /// Ended deliberately (`agstew stop` / `restart`). Still offered for restore (see
    /// `ended_by`); kept for older builds, which read `clean_shutdown` alone.
    pub clean_shutdown: bool,
    /// How the daemon ended: set by its final save only (`None` while it runs, so a crash
    /// leaves `None`). Older snapshots lack it.
    #[serde(default)]
    pub ended_by: Option<SessionEnd>,
    pub next_group_num: u64,
    pub next_seq: u64,
    pub next_notification_id: u64,
    pub group_order: Vec<GroupId>,
    pub groups: Vec<GroupSnapshot>,
    pub tasks: Vec<TaskSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSnapshot {
    pub id: GroupId,
    pub name: String,
    /// The group's live directory (its Main's cwd) when saved.
    pub root_dir: String,
    pub steward_id: TaskId,
    pub task_order: Vec<TaskId>,
    pub card_grid: CardGridLayout,
    pub session_columns: Vec<SessionColumn>,
    pub preview_weight: u16,
    pub created_at_ms: u64,
    pub task_seq: u64,
    #[serde(default)]
    pub notifications: Vec<Notification>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    /// `cwd` is the live directory, `pinned` the layout's.
    pub info: TaskInfo,
    /// Unread mailbox messages.
    #[serde(default)]
    pub mailbox: Vec<MailboxMessage>,
    /// A `blocked` question that was waiting for an answer (lost with the process).
    #[serde(default)]
    pub blocked_question: Option<String>,
    /// The task's command is this agent itself (`agstew spawn --agent ...`).
    #[serde(default)]
    pub launched_agent: Option<String>,
    /// An agent started inside the task's shell (through the pane shim) was running.
    #[serde(default)]
    pub shell_agent: Option<String>,
    /// A program other than the task's own process was in the terminal's foreground.
    #[serde(default)]
    pub foreground: Option<ForegroundProcess>,
    pub rows: u16,
    pub cols: u16,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub exited_at_ms: Option<u64>,
}

/// `<runtime_dir>/state`.
pub fn state_dir(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("state")
}

pub fn current_dir(runtime_dir: &Path) -> PathBuf {
    state_dir(runtime_dir).join("current")
}

pub fn pending_dir(runtime_dir: &Path) -> PathBuf {
    state_dir(runtime_dir).join("pending")
}

pub fn archive_dir(runtime_dir: &Path) -> PathBuf {
    state_dir(runtime_dir).join("archive")
}

/// `<dir>/scrollback/<task>.bin`.
pub fn scrollback_file(dir: &Path, task_id: &str) -> PathBuf {
    dir.join("scrollback").join(format!("{task_id}.bin"))
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // `state/` and everything under it: only the user can read screen history.
        let mut d = Some(dir);
        while let Some(p) = d {
            let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
            if p.file_name().is_some_and(|n| n == "state") {
                break;
            }
            d = p.parent();
        }
    }
    Ok(())
}

/// Write `bytes` to `path` atomically (temp file + rename), mode `0600`.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).with_context(|| format!("write {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all().ok();
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(())
}

fn timestamp_label() -> String {
    timestamp_label_at(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    )
}

/// UTC `YYYYmmdd-HHMMSS` without a date crate.
fn timestamp_label_at(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 → (year, month, day) (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Move `dir` to `archive/<time>-<why>/` (a unique name). Returns the new path.
pub fn archive(runtime_dir: &Path, dir: &Path, why: &str) -> Result<PathBuf> {
    let base = archive_dir(runtime_dir);
    ensure_private_dir(&base)?;
    let stamp = timestamp_label();
    let mut target = base.join(format!("{stamp}-{why}"));
    let mut n = 1;
    while target.exists() {
        n += 1;
        target = base.join(format!("{stamp}-{why}-{n}"));
    }
    std::fs::rename(dir, &target)
        .with_context(|| format!("archive {} to {}", dir.display(), target.display()))?;
    Ok(target)
}

/// How a `snapshot.json` header reads, without trusting the rest of the file.
enum SnapshotHeader {
    Missing,
    Unreadable(String),
    NewerSchema(u32),
    Usable { end: SessionEnd, groups: usize },
}

/// How the daemon that wrote a snapshot ended. Snapshots from before `ended_by` existed: a
/// clean one was an `agstew stop` (or `restart`, indistinguishable), anything else unexpected.
pub fn snapshot_end(ended_by: Option<SessionEnd>, clean_shutdown: bool) -> SessionEnd {
    ended_by.unwrap_or(if clean_shutdown { SessionEnd::Stop } else { SessionEnd::Unexpected })
}

/// `YYYY-mm-dd HH:MM` in the local time zone.
pub fn local_time_label(at_ms: u64) -> String {
    let secs = (at_ms / 1000) as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return format!("{} (UTC)", timestamp_label_at(at_ms / 1000));
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// One sentence saying how and when the saved session ended (shown by the restore dialog and
/// `agstew resume --list`).
pub fn origin_text(end: SessionEnd, saved_at_ms: u64) -> String {
    let at = local_time_label(saved_at_ms);
    match end {
        SessionEnd::Stop => format!("You stopped it with `agstew stop` at {at} (not a crash)."),
        SessionEnd::Restart => format!("You restarted the daemon with `agstew restart` at {at} (not a crash)."),
        SessionEnd::Signal => format!(
            "The daemon was ended by a signal at {at} (the computer shutting down, a logout or `kill`)."
        ),
        SessionEnd::Unexpected => format!(
            "The daemon ended unexpectedly (a crash, a power cut or `kill -9`); last saved at {at}."
        ),
    }
}

fn read_header(dir: &Path) -> SnapshotHeader {
    let path = dir.join("snapshot.json");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SnapshotHeader::Missing,
        Err(e) => return SnapshotHeader::Unreadable(e.to_string()),
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return SnapshotHeader::Unreadable(e.to_string()),
    };
    let schema = v.get("schema").and_then(|s| s.as_u64()).unwrap_or(0) as u32;
    if schema > SNAPSHOT_SCHEMA {
        return SnapshotHeader::NewerSchema(schema);
    }
    if schema == 0 {
        return SnapshotHeader::Unreadable("no schema version".into());
    }
    let ended_by = v.get("ended_by").and_then(|e| serde_json::from_value(e.clone()).ok());
    let clean = v.get("clean_shutdown").and_then(|c| c.as_bool()).unwrap_or(false);
    SnapshotHeader::Usable {
        end: snapshot_end(ended_by, clean),
        groups: v.get("groups").and_then(|g| g.as_array()).map_or(0, Vec::len),
    }
}

/// What a fresh daemon found from its predecessor (for the daemon log).
#[derive(Debug, PartialEq, Eq)]
pub enum Rotation {
    /// Nothing left behind.
    Nothing,
    /// A snapshot without any WorkGroup (nothing to restore): removed.
    Empty,
    /// The previous daemon's state is now pending restore. `superseded`: an older pending
    /// snapshot (never restored nor declined) that was moved to the archive to make room.
    Pending { groups: usize, ended_by: SessionEnd, superseded: Option<PathBuf> },
    /// The previous daemon wrote a newer snapshot format: kept in place, untouched.
    KeptNewer(u32),
    /// An unreadable snapshot was archived.
    ArchivedCorrupt(PathBuf, String),
    /// `current/` without a `snapshot.json` (only screen history): archived.
    ArchivedIncomplete(PathBuf),
}

/// Run once by a daemon that starts fresh (never after a live-restart hand-off): turn what the
/// previous daemon left in `current/` into `pending/` (or the archive), so that nothing this
/// daemon saves overwrites it. However the previous daemon ended (`agstew stop`, `restart`, a
/// signal, a crash), its WorkGroups are offered for restore.
pub fn rotate_on_start(runtime_dir: &Path) -> Result<Rotation> {
    let cur = current_dir(runtime_dir);
    if !cur.exists() {
        return Ok(Rotation::Nothing);
    }
    match read_header(&cur) {
        SnapshotHeader::Missing => {
            let empty = std::fs::read_dir(&cur).map(|mut d| d.next().is_none()).unwrap_or(true);
            if empty {
                std::fs::remove_dir_all(&cur).ok();
                return Ok(Rotation::Nothing);
            }
            Ok(Rotation::ArchivedIncomplete(archive(runtime_dir, &cur, "incomplete")?))
        }
        SnapshotHeader::Usable { groups: 0, .. } => {
            std::fs::remove_dir_all(&cur).ok();
            Ok(Rotation::Empty)
        }
        SnapshotHeader::NewerSchema(v) => {
            // Leave it for the newer agstew; this daemon writes nothing over it.
            let pend = pending_dir(runtime_dir);
            if pend.exists() {
                archive(runtime_dir, &pend, "superseded")?;
            }
            std::fs::rename(&cur, &pend)?;
            Ok(Rotation::KeptNewer(v))
        }
        SnapshotHeader::Unreadable(err) => {
            let to = archive(runtime_dir, &cur, "unreadable")?;
            Ok(Rotation::ArchivedCorrupt(to, err))
        }
        SnapshotHeader::Usable { groups, end } => {
            let pend = pending_dir(runtime_dir);
            let superseded = if pend.exists() { Some(archive(runtime_dir, &pend, "superseded")?) } else { None };
            std::fs::rename(&cur, &pend)?;
            Ok(Rotation::Pending { groups, ended_by: end, superseded })
        }
    }
}

/// `agstew stop --discard`: archive the final `current/` as `<time>-discarded` (nothing is
/// offered next time). No-op without one.
pub fn discard_current(runtime_dir: &Path) -> Result<Option<PathBuf>> {
    let cur = current_dir(runtime_dir);
    if !cur.exists() {
        return Ok(None);
    }
    archive(runtime_dir, &cur, "discarded").map(Some)
}

/// The pending snapshot: `Ok(None)` when there is none; an error when it cannot be used (a
/// newer schema, or unreadable: then it is archived and the error says where).
pub fn load_pending(runtime_dir: &Path) -> Result<Option<RebootSnapshot>> {
    let pend = pending_dir(runtime_dir);
    match read_header(&pend) {
        SnapshotHeader::Missing => Ok(None),
        SnapshotHeader::NewerSchema(v) => bail!(
            "the saved session was written by a newer agstew (snapshot schema {v}, this build reads {SNAPSHOT_SCHEMA}); \
             upgrade agstew to restore it, or `agstew resume --discard`"
        ),
        SnapshotHeader::Unreadable(err) => {
            let to = archive(runtime_dir, &pend, "unreadable")?;
            bail!("the saved session could not be read ({err}); moved to {}", to.display())
        }
        SnapshotHeader::Usable { .. } => {
            let bytes = std::fs::read(pend.join("snapshot.json"))?;
            match serde_json::from_slice::<RebootSnapshot>(&bytes) {
                Ok(s) => Ok(Some(s)),
                Err(err) => {
                    let to = archive(runtime_dir, &pend, "unreadable")?;
                    bail!("the saved session could not be read ({err}); moved to {}", to.display())
                }
            }
        }
    }
}

/// Saved screen history of `task_id` in the pending snapshot.
pub fn pending_history(runtime_dir: &Path, task_id: &str) -> Option<Vec<u8>> {
    std::fs::read(scrollback_file(&pending_dir(runtime_dir), task_id)).ok()
}

pub fn pending_history_len(runtime_dir: &Path, task_id: &str) -> u64 {
    std::fs::metadata(scrollback_file(&pending_dir(runtime_dir), task_id))
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Archive the pending snapshot (`why`: `declined`, `restored`, …). No-op without one.
pub fn archive_pending(runtime_dir: &Path, why: &str) -> Result<Option<PathBuf>> {
    let pend = pending_dir(runtime_dir);
    if !pend.exists() {
        return Ok(None);
    }
    archive(runtime_dir, &pend, why).map(Some)
}

/// A process killed by a signal this recently is taken to be going down with the computer (a
/// shutdown signals everything at once): the snapshot keeps it as it was before.
const SHUTDOWN_SIGNAL_GRACE_MS: u64 = 10_000;

/// Keeps `current/` up to date for a live daemon (see the module docs).
pub struct SnapshotWriter {
    runtime_dir: PathBuf,
    last_written: Vec<u8>,
    history_generations: std::collections::HashMap<TaskId, u64>,
    previous: std::collections::HashMap<TaskId, TaskSnapshot>,
    /// The final save happened (the daemon is going down): later calls change nothing.
    closed: bool,
}

impl SnapshotWriter {
    pub fn new(runtime_dir: &Path) -> Self {
        Self {
            runtime_dir: runtime_dir.to_path_buf(),
            last_written: Vec::new(),
            history_generations: Default::default(),
            previous: Default::default(),
            closed: false,
        }
    }

    /// Save one last time, recording how the daemon ended, and stop (it is going down).
    pub fn close(&mut self, engine: &crate::StewardEngine, ended_by: SessionEnd) -> Result<()> {
        let res = self.write(engine, Some(ended_by));
        self.closed = true;
        res
    }

    /// Save the engine's state now (only what changed).
    pub fn save(&mut self, engine: &crate::StewardEngine) -> Result<()> {
        self.write(engine, None)
    }

    fn write(&mut self, engine: &crate::StewardEngine, ended_by: Option<SessionEnd>) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let (mut snap, sources) = engine.export_reboot(ended_by);
        let now = snap.saved_at_ms;
        for t in snap.tasks.iter_mut() {
            let by_signal = t.info.exit_code.is_some_and(|c| c >= 128);
            let recent = t.exited_at_ms.is_some_and(|at| now.saturating_sub(at) < SHUTDOWN_SIGNAL_GRACE_MS);
            if by_signal && recent {
                if let Some(prev) = self.previous.get(&t.info.id).filter(|p| p.info.exit_code.is_none()) {
                    *t = prev.clone();
                }
            }
        }
        self.previous = snap.tasks.iter().map(|t| (t.info.id.clone(), t.clone())).collect();
        let cur = current_dir(&self.runtime_dir);
        let mut cmp = snap.clone();
        cmp.saved_at_ms = 0;
        let key = serde_json::to_vec(&cmp)?;
        if key != self.last_written || !cur.join("snapshot.json").exists() {
            write_private(&cur.join("snapshot.json"), &serde_json::to_vec_pretty(&snap)?)?;
            self.last_written = key;
        }

        let sb = cur.join("scrollback");
        if !engine.get_settings().save_screen_history {
            if sb.exists() {
                std::fs::remove_dir_all(&sb).ok();
            }
            self.history_generations.clear();
            return Ok(());
        }
        let cap = crate::pty::HISTORY_RING_MAX.min(HISTORY_TOTAL_MAX / sources.len().max(1));
        let live: std::collections::HashSet<&str> = sources.iter().map(|(t, _)| t.as_str()).collect();
        for (tid, pty) in &sources {
            let Some(generation) = pty.history_generation() else { continue };
            if self.history_generations.get(tid) == Some(&generation) {
                continue;
            }
            if let Some(bytes) = pty.history_bytes(cap) {
                write_private(&scrollback_file(&cur, tid), &bytes)?;
                self.history_generations.insert(tid.clone(), generation);
            }
        }
        // Closed tasks: their history goes too.
        if let Ok(rd) = std::fs::read_dir(&sb) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                let tid = name.strip_suffix(".bin").unwrap_or(&name);
                if !live.contains(tid) {
                    std::fs::remove_file(e.path()).ok();
                }
            }
        }
        self.history_generations.retain(|t, _| live.contains(t.as_str()));
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// What a restore does with each task.
// ---------------------------------------------------------------------------------------------

/// Programs reopened after a reboot with any arguments: interactive viewers / editors / monitors
/// that change nothing by starting.
const REOPEN_ANY_ARGS: &[&str] = &[
    "vim", "nvim", "vi", "view", "nano", "emacs", "less", "more", "most", "man", "htop", "top",
    "btop", "atop", "glances",
];
/// Options that make a viewer or editor run commands or scripts.
const REOPEN_DENY_ARGS: &[&str] = &[
    "-c", "--cmd", "-S", "-s", "-u", "-x", "--eval", "-l", "--load", "-f", "--funcall", "--batch",
    "--script", "--script-file", "-P", "--pager", "-H", "--html", "-E", "--exec",
];
/// Reopened only with no arguments: REPLs (with arguments they would run a script).
const REOPEN_BARE: &[&str] = &[
    "python", "python3", "ipython", "node", "irb", "ghci", "lua", "bun", "deno", "R", "julia",
];

/// Whether `argv` (the foreground program of a pane before the reboot) may be started again
/// on its own: interactive and without side effects. Everything else is only put at the
/// prompt. `extra`: the user's additions (`restore_programs` in settings), any arguments.
pub fn safe_to_reopen(argv: &[String], extra: &[String]) -> bool {
    let Some(first) = argv.first() else {
        return false;
    };
    let name = Path::new(first)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let name = name.trim_start_matches('-'); // login shells' `-zsh` style
    if extra.iter().any(|e| e.trim() == name) {
        return true;
    }
    if REOPEN_ANY_ARGS.contains(&name) {
        // Viewers and editors, unless told to run something (`vim -c '!…'`, `less +!…`,
        // `man -P <cmd>`, `emacs --eval …`): those are only put at the prompt.
        return !argv[1..].iter().any(|a| {
            a.starts_with('+')
                || REOPEN_DENY_ARGS.contains(&a.as_str())
                || REOPEN_DENY_ARGS.iter().any(|d| d.starts_with("--") && a.starts_with(&format!("{d}=")))
        });
    }
    let versioned_python = name
        .strip_prefix("python")
        .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.'));
    if (REOPEN_BARE.contains(&name) || versioned_python) && argv.len() == 1 {
        return true;
    }
    match name {
        // Only following a file: `tail` itself never writes.
        "tail" => argv[1..].iter().any(|a| a == "-f" || a == "-F" || a == "--follow" || a.starts_with("--follow=")),
        // A login only (`ssh host`): with a remote command or options it stays at the prompt.
        "ssh" | "mosh" => argv.len() == 2 && !argv[1].starts_with('-'),
        _ => false,
    }
}

/// Shells a task can run (`zsh`, `-l` …): a pane where the user ran programs.
pub fn is_shell_command(cmd: &[String]) -> bool {
    let Some(first) = cmd.first() else {
        return false;
    };
    let name = Path::new(first)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    matches!(
        name.trim_start_matches('-'),
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "mksh" | "tcsh" | "csh" | "nu" | "elvish" | "xonsh"
    ) && cmd[1..].iter().all(|a| a.starts_with('-'))
}

/// POSIX shell quoting of one word.
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c))
    {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

pub fn shell_join(argv: &[String]) -> String {
    argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
}

/// What a restore starts for one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskPlan {
    /// Launch the agent resuming its own session.
    ResumeAgent { agent: String, session_id: String },
    /// Launch the agent afresh with a context prompt (it cannot resume, or no id is known).
    FreshAgent { agent: String, reason: String },
    /// Run the task's (safe) program again as the task's command.
    Command { command: Vec<String> },
    /// Start a shell (the task's own, or the default one), replaying its screen; then `run`
    /// (started automatically) or `prefill` (put at the prompt, not run).
    Shell {
        shell: Option<Vec<String>>,
        run: Option<String>,
        prefill: Option<String>,
        /// Shown in the plan: "resume Claude Code session …" for an agent run in the shell.
        what: Option<String>,
    },
}

impl TaskPlan {
    pub fn mode(&self) -> RestoreMode {
        match self {
            Self::ResumeAgent { .. } => RestoreMode::Resumed,
            Self::FreshAgent { .. } => RestoreMode::Fresh,
            Self::Command { .. } => RestoreMode::Reopened,
            Self::Shell { run: Some(_), what: Some(_), .. } => RestoreMode::Resumed,
            Self::Shell { run: Some(_), .. } => RestoreMode::Reopened,
            Self::Shell { prefill: Some(_), .. } => RestoreMode::Prefilled,
            Self::Shell { .. } => RestoreMode::Shell,
        }
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn label(registry: &AgentRegistry, agent: &str) -> String {
    registry
        .resolve(agent)
        .map(|a| a.card_label().to_string())
        .unwrap_or_else(|| agent.to_string())
}

/// Decide what a restore starts for `t` (see [`TaskPlan`]), and a one-line description.
pub fn plan_task(t: &TaskSnapshot, registry: &AgentRegistry, extra_programs: &[String]) -> (TaskPlan, String) {
    let session_for = |agent: &str| -> Option<String> {
        t.info
            .agent_session
            .as_ref()
            .filter(|s| s.agent == agent)
            .map(|s| s.id.clone())
    };
    if t.info.exit_code.is_some() {
        let code = t.info.exit_code.unwrap_or_default();
        return (
            TaskPlan::Shell { shell: None, run: None, prefill: None, what: None },
            format!("its process had exited (code {code}): a shell with its screen history"),
        );
    }
    if let Some(agent) = t.launched_agent.as_deref() {
        let adapter = registry.resolve(agent);
        let name = label(registry, agent);
        return match (session_for(agent), adapter.as_ref().map(|a| a.resume_args("x").is_some())) {
            (Some(id), Some(true)) => (
                TaskPlan::ResumeAgent { agent: agent.to_string(), session_id: id.clone() },
                format!("resume {name} session {}", short_id(&id)),
            ),
            (_, None) => (
                TaskPlan::Shell { shell: None, run: None, prefill: None, what: None },
                format!("{name} is no longer installed as an agent: a shell with its screen history"),
            ),
            (None, Some(true)) => (
                TaskPlan::FreshAgent { agent: agent.to_string(), reason: "no session id was reported".into() },
                format!("start {name} afresh (its session id is unknown), with the task's context"),
            ),
            (_, Some(false)) => (
                TaskPlan::FreshAgent { agent: agent.to_string(), reason: format!("{name} cannot resume a session by id") },
                format!("start {name} afresh ({name} cannot resume by id), with the task's context"),
            ),
        };
    }
    if is_shell_command(&t.info.command) {
        let shell = Some(t.info.command.clone());
        // An agent started in the shell (shim-registered, or recognised by its binary).
        let fg_agent = t.shell_agent.clone().or_else(|| {
            let fg = t.foreground.as_ref()?;
            let bin = Path::new(fg.argv.first()?).file_name()?.to_string_lossy().to_string();
            registry.find_by_binary(&bin).map(|a| a.id().to_string())
        });
        if let Some(agent) = fg_agent {
            let name = label(registry, &agent);
            let adapter = registry.resolve(&agent);
            let bin = adapter.as_ref().map(|a| a.binary_name().to_string()).unwrap_or_else(|| agent.clone());
            if let (Some(id), Some(args)) = (
                session_for(&agent),
                adapter.as_ref().and_then(|a| session_for(&agent).and_then(|id| a.resume_args(&id))),
            ) {
                let mut argv = vec![bin];
                argv.extend(args);
                return (
                    TaskPlan::Shell { shell, run: Some(shell_join(&argv)), prefill: None, what: Some(format!("resume {name} session {}", short_id(&id))) },
                    format!("shell; resume {name} session {} in it", short_id(&id)),
                );
            }
            return (
                TaskPlan::Shell { shell, run: None, prefill: Some(bin.clone()), what: None },
                format!("shell; `{bin}` typed at the prompt, not run ({name} session not resumable)"),
            );
        }
        if let Some(fg) = t.foreground.as_ref() {
            let mut line = shell_join(&fg.argv);
            let shell_cwd = t.info.cwd.as_str();
            if let Some(dir) = fg.cwd.as_deref().filter(|d| *d != shell_cwd) {
                line = format!("cd {} && {line}", shell_quote(dir));
            }
            if safe_to_reopen(&fg.argv, extra_programs) {
                let desc = format!("shell; reopen `{}`", shell_join(&fg.argv));
                return (TaskPlan::Shell { shell, run: Some(line), prefill: None, what: None }, desc);
            }
            let desc = format!("shell; `{}` typed at the prompt, not run", shell_join(&fg.argv));
            return (TaskPlan::Shell { shell, run: None, prefill: Some(line), what: None }, desc);
        }
        return (TaskPlan::Shell { shell, run: None, prefill: None, what: None }, "shell with its screen history".into());
    }
    // A task started with an explicit command (`agstew spawn -- <cmd>`).
    if safe_to_reopen(&t.info.command, extra_programs) {
        let desc = format!("reopen `{}`", shell_join(&t.info.command));
        return (TaskPlan::Command { command: t.info.command.clone() }, desc);
    }
    let line = shell_join(&t.info.command);
    (
        TaskPlan::Shell { shell: None, run: None, prefill: Some(line.clone()), what: None },
        format!("shell; `{line}` typed at the prompt, not run"),
    )
}

/// Text given to an agent that starts afresh in place of its lost session.
pub fn fresh_agent_prompt(t: &TaskSnapshot, reason: &str, end: SessionEnd, last_lines: &[String]) -> String {
    let when = match end {
        SessionEnd::Stop => "the user stopped agstew (`agstew stop`)",
        SessionEnd::Restart => "the user restarted agstew (`agstew restart`)",
        SessionEnd::Signal | SessionEnd::Unexpected => "the computer restarted",
    };
    let mut p = format!(
        "(agstew) This task was restored after {when}, but its previous agent session could not be resumed ({reason}). \
         Task {} \"{}\". Last summary: {}",
        t.info.id,
        t.info.title,
        t.info.summary.trim()
    );
    if let Some(q) = t.blocked_question.as_deref() {
        p.push_str(&format!("\nIt was waiting for an answer to this `blocked` question, which was lost: {}", q.trim()));
    }
    if !last_lines.is_empty() {
        p.push_str("\nLast terminal output before the restart:\n");
        for l in last_lines {
            p.push_str("  ");
            p.push_str(l);
            p.push('\n');
        }
    }
    p.push_str(
        "\nDo not redo work blindly: check the current state (files, git status) first, then continue the task or ask what to do next.",
    );
    p
}

/// The last `n` non-empty plain-text lines of saved raw output.
pub fn plain_tail(raw: &[u8], n: usize) -> Vec<String> {
    let mut ring = crate::log_ring::PlainTextLogRing::new(n.max(1) * 4);
    ring.push_bytes(raw);
    let mut lines: Vec<String> = ring.tail(n * 4).into_iter().filter(|l| !l.trim().is_empty()).collect();
    let skip = lines.len().saturating_sub(n);
    lines.drain(..skip);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use agstew_proto::{AgentSession, TaskRole, TaskStatus};

    fn v(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_interactive_side_effect_free_programs_reopen() {
        let none: Vec<String> = Vec::new();
        for ok in [
            &["vim", "src/main.rs"][..],
            &["/usr/bin/less", "README.md"],
            &["man", "git"],
            &["htop"],
            &["tail", "-f", "log.txt"],
            &["ssh", "build-box"],
            &["python3"],
            &["python3.12"],
            &["node"],
        ] {
            assert!(safe_to_reopen(&v(ok), &none), "{ok:?}");
        }
        for no in [
            &["rm", "-rf", "build"][..],
            &["cargo", "publish"],
            &["tail", "log.txt"],
            &["ssh", "prod", "./deploy.sh"],
            &["ssh", "-t", "host"],
            &["python3", "deploy.py"],
            &["watch", "kubectl", "apply", "-f", "x"],
            &["make", "release"],
            &["vim", "-c", "!rm -rf x", "f"],
            &["nvim", "+!make deploy"],
            &["less", "+!sh"],
            &["man", "-P", "sh -c x", "ls"],
            &["emacs", "--eval=(shell-command \"x\")"],
            &[],
        ] {
            assert!(!safe_to_reopen(&v(no), &none), "{no:?}");
        }
        assert!(safe_to_reopen(&v(&["k9s", "--context", "dev"]), &v(&["k9s"])));
    }

    #[test]
    fn shells_and_quoting() {
        assert!(is_shell_command(&v(&["/bin/zsh"])));
        assert!(is_shell_command(&v(&["bash", "-l"])));
        assert!(!is_shell_command(&v(&["bash", "script.sh"])));
        assert!(!is_shell_command(&v(&["cargo", "test"])));
        assert_eq!(shell_join(&v(&["less", "my file.txt", "it's"])), "less 'my file.txt' 'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    fn task(cmd: &[&str]) -> TaskSnapshot {
        TaskSnapshot {
            info: TaskInfo {
                id: "g1.t2".into(),
                group_id: "g1".into(),
                parent_id: Some("g1.t1".into()),
                role: TaskRole::Worker,
                title: "T".into(),
                status: TaskStatus::Running,
                summary: "S".into(),
                agent_id: None,
                agent_label: None,
                command: v(cmd),
                cwd: "/w".into(),
                worktree_name: None,
                worktree_path: None,
                pinned: false,
                unread_count: 0,
                alive: true,
                waiting_on_mailbox: false,
                exit_code: None,
                created_at_ms: 0,
                agent_session: None,
                restored: None,
                model: None,
                effort: None,
            },
            mailbox: Vec::new(),
            blocked_question: None,
            launched_agent: None,
            shell_agent: None,
            foreground: None,
            rows: 24,
            cols: 80,
            pid: None,
            exited_at_ms: None,
        }
    }

    #[test]
    fn plans_follow_what_was_running() {
        let reg = AgentRegistry::builtin_only();
        let none: Vec<String> = Vec::new();
        // Direct agents: resume with an id, else afresh; opencode cannot resume by id.
        let mut t = task(&["claude", "--append-system-prompt", "g"]);
        t.launched_agent = Some("claude".into());
        t.info.agent_session = Some(AgentSession { agent: "claude".into(), id: "abc-123".into() });
        assert_eq!(plan_task(&t, &reg, &none).0, TaskPlan::ResumeAgent { agent: "claude".into(), session_id: "abc-123".into() });
        t.info.agent_session = None;
        assert!(matches!(plan_task(&t, &reg, &none).0, TaskPlan::FreshAgent { .. }));
        let mut oc = task(&["opencode"]);
        oc.launched_agent = Some("opencode".into());
        oc.info.agent_session = Some(AgentSession { agent: "opencode".into(), id: "ses_1".into() });
        assert!(matches!(plan_task(&oc, &reg, &none).0, TaskPlan::FreshAgent { .. }));

        // Shells: safe programs reopen, others are only typed, agents resume in the shell.
        let mut sh = task(&["/bin/zsh"]);
        sh.foreground = Some(ForegroundProcess { pid: 9, argv: v(&["less", "a b"]), cwd: Some("/w".into()) });
        assert_eq!(plan_task(&sh, &reg, &none).0.mode(), RestoreMode::Reopened);
        sh.foreground = Some(ForegroundProcess { pid: 9, argv: v(&["make", "deploy"]), cwd: Some("/x".into()) });
        let (p, _) = plan_task(&sh, &reg, &none);
        assert_eq!(p, TaskPlan::Shell { shell: Some(v(&["/bin/zsh"])), run: None, prefill: Some("cd /x && make deploy".into()), what: None });
        sh.foreground = Some(ForegroundProcess { pid: 9, argv: v(&["/opt/codex", "-c", "x"]), cwd: None });
        sh.shell_agent = Some("codex".into());
        sh.info.agent_session = Some(AgentSession { agent: "codex".into(), id: "th-1".into() });
        let (p, _) = plan_task(&sh, &reg, &none);
        assert!(matches!(p, TaskPlan::Shell { run: Some(ref r), .. } if r == "codex resume th-1"), "{p:?}");
        assert_eq!(p.mode(), RestoreMode::Resumed);

        // Explicit commands: safe ones run again, others wait at a prompt.
        assert_eq!(plan_task(&task(&["less", "x"]), &reg, &none).0.mode(), RestoreMode::Reopened);
        assert_eq!(plan_task(&task(&["cargo", "test"]), &reg, &none).0.mode(), RestoreMode::Prefilled);
        let mut dead = task(&["cargo", "test"]);
        dead.info.exit_code = Some(0);
        assert_eq!(plan_task(&dead, &reg, &none).0.mode(), RestoreMode::Shell);
    }

    #[test]
    fn rotation_moves_unclean_state_to_pending_and_archives_the_rest() {
        let rt = std::env::temp_dir().join(format!("agstew-reboot-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&rt);
        let cur = current_dir(&rt);
        let write = |json: &str| write_private(&cur.join("snapshot.json"), json.as_bytes()).unwrap();

        assert_eq!(rotate_on_start(&rt).unwrap(), Rotation::Nothing);
        // A deliberate stop is offered too (an older build's `clean_shutdown` alone: a stop).
        write(r#"{"schema":1,"clean_shutdown":true,"groups":[{}]}"#);
        assert_eq!(
            rotate_on_start(&rt).unwrap(),
            Rotation::Pending { groups: 1, ended_by: SessionEnd::Stop, superseded: None }
        );
        assert!(!cur.exists());
        // A second start never writes over the first: the older pending one is archived.
        write(r#"{"schema":1,"clean_shutdown":true,"ended_by":"restart","groups":[{}]}"#);
        let Rotation::Pending { ended_by: SessionEnd::Restart, superseded: Some(old), .. } = rotate_on_start(&rt).unwrap() else {
            panic!("restart snapshot not pending");
        };
        assert!(old.join("snapshot.json").exists() && old.to_string_lossy().ends_with("superseded"));
        write(r#"{"schema":1,"clean_shutdown":false,"groups":[{},{}]}"#);
        assert!(matches!(
            rotate_on_start(&rt).unwrap(),
            Rotation::Pending { groups: 2, ended_by: SessionEnd::Unexpected, superseded: Some(_) }
        ));
        assert!(pending_dir(&rt).join("snapshot.json").exists());
        // Nothing to restore in it: removed. History without a snapshot: archived.
        write(r#"{"schema":1,"clean_shutdown":true,"groups":[]}"#);
        assert_eq!(rotate_on_start(&rt).unwrap(), Rotation::Empty);
        write_private(&scrollback_file(&cur, "g1.t1"), b"x").unwrap();
        assert!(matches!(rotate_on_start(&rt).unwrap(), Rotation::ArchivedIncomplete(_)));
        write(r#"{"schema":1,"groups":[{}]}"#);
        let to = discard_current(&rt).unwrap().unwrap();
        assert!(to.to_string_lossy().ends_with("discarded") && !cur.exists());
        assert_eq!(rotate_on_start(&rt).unwrap(), Rotation::Nothing);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(pending_dir(&rt).join("snapshot.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            let mode = std::fs::metadata(state_dir(&rt)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // A broken file is archived, never fatal; a newer schema is refused, kept.
        write("{not json");
        assert!(matches!(rotate_on_start(&rt).unwrap(), Rotation::ArchivedCorrupt(..)));
        let err = load_pending(&rt).unwrap_err().to_string();
        assert!(err.contains("could not be read"), "{err}");
        assert!(!pending_dir(&rt).exists());
        write(r#"{"schema":99,"groups":[{}]}"#);
        assert_eq!(rotate_on_start(&rt).unwrap(), Rotation::KeptNewer(99));
        let err = load_pending(&rt).unwrap_err().to_string();
        assert!(err.contains("newer agstew"), "{err}");
        assert!(archive_pending(&rt, "declined").unwrap().is_some());
        // superseded ×2 (+ the one the newer-schema rotation made room from), incomplete,
        // discarded, unreadable, declined.
        assert_eq!(std::fs::read_dir(archive_dir(&rt)).unwrap().count(), 7);
        let _ = std::fs::remove_dir_all(&rt);
    }

    #[test]
    fn origin_says_how_it_ended() {
        assert!(origin_text(SessionEnd::Stop, 0).contains("`agstew stop`"));
        assert!(origin_text(SessionEnd::Restart, 0).contains("`agstew restart`"));
        assert!(origin_text(SessionEnd::Unexpected, 0).contains("unexpectedly"));
        assert_eq!(snapshot_end(None, true), SessionEnd::Stop);
        assert_eq!(snapshot_end(None, false), SessionEnd::Unexpected);
        assert_eq!(local_time_label(1_700_000_000_000).len(), 16);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }

    #[test]
    fn plain_tail_strips_escapes() {
        let raw = b"\x1b[31mred\x1b[0m\r\none\r\n\r\ntwo\r\n";
        assert_eq!(plain_tail(raw, 2), vec!["one".to_string(), "two".to_string()]);
    }
}

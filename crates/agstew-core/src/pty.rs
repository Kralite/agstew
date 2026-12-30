use crate::log_ring::PlainTextLogRing;
use agstew_proto::{
    ScreenRun, ScreenSnapshot, TaskId, TermColor, CELL_BOLD, CELL_DIM, CELL_INVERSE, CELL_ITALIC,
    CELL_UNDERLINE,
};
use anyhow::{Context, Result};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_SCROLLBACK_LINES: usize = 5000;
const BOOT_QUIET_GRACE_MS: u64 = 450;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct PtyState {
    parser: vt100::Parser,
    log_ring: PlainTextLogRing,
    rows: u16,
    cols: u16,
    /// Raw output kept for the reboot snapshot (`None` = screen history saving is off).
    history: Option<HistoryRing>,
}

/// Upper bound of the raw output kept per session for the reboot snapshot.
pub const HISTORY_RING_MAX: usize = 2 * 1024 * 1024;

/// The most recent raw PTY output (with ANSI), oldest bytes dropped first: what a session had
/// put on screen, replayed after a reboot.
#[derive(Default)]
struct HistoryRing {
    bytes: std::collections::VecDeque<u8>,
    /// Bumped on every change, so the snapshot writer rewrites only sessions that changed.
    generation: u64,
    /// Older bytes were dropped: the first (partial) line is not exported.
    truncated: bool,
}

impl HistoryRing {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        if self.bytes.len() > HISTORY_RING_MAX {
            let excess = self.bytes.len() - HISTORY_RING_MAX;
            self.bytes.drain(..excess);
            self.truncated = true;
        }
        self.generation += 1;
    }

    /// At most the last `max` bytes, starting at a line boundary when anything was cut.
    fn export(&self, max: usize) -> Vec<u8> {
        let len = self.bytes.len();
        let start = len.saturating_sub(max);
        let mut out: Vec<u8> = self.bytes.range(start..).copied().collect();
        if start > 0 || self.truncated {
            match out.iter().position(|&b| b == b'\n') {
                Some(nl) => {
                    out.drain(..=nl);
                }
                None => out.clear(),
            }
        }
        out
    }
}

/// Extra options for [`PtySession::spawn`].
#[derive(Debug, Clone, Default)]
pub struct SpawnExtras {
    /// Environment variables removed from the child (e.g. an agent session id the daemon
    /// itself inherited, which must not leak into every pane).
    pub env_remove: Vec<String>,
    /// Keep raw output for the reboot snapshot.
    pub keep_history: bool,
    /// Output to put on screen before the program starts (display only, never input): a
    /// session's saved history after a reboot, followed by a banner line.
    pub replay: Option<(Vec<u8>, String)>,
}

/// The process in the foreground of a PTY (not the shell / program agstew started there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundProcess {
    pub pid: u32,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// Everything needed to re-attach a live PTY in a re-exec'd daemon (`agstew restart`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyHandoff {
    /// PTY master file descriptor, kept open (CLOEXEC cleared) across `exec`.
    pub master_fd: RawFd,
    pub child_pid: Option<u32>,
    pub rows: u16,
    pub cols: u16,
    /// `vt100` screen state (`state_formatted`) replayed into the new parser.
    pub screen: Vec<u8>,
    pub log_lines: Vec<String>,
    pub spawned_at_ms: u64,
    pub last_activity_ms: u64,
    pub has_user_interaction: u64,
}

/// `dup` with `FD_CLOEXEC` so PTY masters never leak into later-spawned children.
fn dup_cloexec(fd: RawFd) -> Result<OwnedFd> {
    // SAFETY: F_DUPFD_CLOEXEC returns a fresh descriptor we exclusively own (or -1).
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if new < 0 {
        return Err(std::io::Error::last_os_error()).context("failed to dup PTY master");
    }
    // SAFETY: `new` is a valid, owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// Set or clear `FD_CLOEXEC` on `fd` (live restart hands descriptors across `exec`).
pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: plain flag update on a descriptor we own.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let flags = if on {
                flags | libc::FD_CLOEXEC
            } else {
                flags & !libc::FD_CLOEXEC
            };
            libc::fcntl(fd, libc::F_SETFD, flags);
        }
    }
}

/// Block until `pid` exits and return its exit code (`128 + signal` when killed by a signal).
fn wait_pid(pid: u32) -> i32 {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waiting on our own child; `status` is a valid out-pointer.
        let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
        if rc == pid as libc::pid_t {
            break;
        }
        if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return -1;
    }
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        -1
    }
}

pub struct PtySession {
    task_id: TaskId,
    state: Arc<Mutex<PtyState>>,
    /// PTY master; owned here (not by `portable-pty`) so it can be handed to a re-exec'd daemon.
    master_fd: OwnedFd,
    writer: Mutex<Box<dyn Write + Send>>,
    spawned_at_ms: u64,
    last_activity_ms: Arc<AtomicU64>,
    has_user_interaction: Arc<AtomicU64>,
    /// PID of the process spawned in the PTY (the shell / agent), for live cwd lookups.
    child_pid: Option<u32>,
    /// Serializes whole `text + submit-key` deliveries so concurrent `agstew send` / `reply`
    /// callers targeting the same PTY can never interleave their keystrokes.
    submit_lock: Mutex<()>,
}

/// Current working directory of a live process (macOS `proc_pidinfo`, Linux `/proc/<pid>/cwd`).
pub fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        // SAFETY: `info` is a properly sized, zeroed out-buffer for PROC_PIDVNODEPATHINFO.
        let n = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                (&mut info as *mut libc::proc_vnodepathinfo).cast(),
                size,
            )
        };
        if n != size {
            return None;
        }
        let raw: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|&c| c as u8)
            .take_while(|&b| b != 0)
            .collect();
        let path = String::from_utf8(raw).ok()?;
        (!path.is_empty()).then(|| std::path::PathBuf::from(path))
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// Command line of a live process (macOS `KERN_PROCARGS2`, Linux `/proc/<pid>/cmdline`).
pub fn process_argv(pid: u32) -> Option<Vec<String>> {
    #[cfg(target_os = "macos")]
    {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut buf = vec![0u8; 256 * 1024];
        let mut size = buf.len();
        // SAFETY: `buf` is a writable buffer of `size` bytes; the mib names one process.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size < 4 {
            return None;
        }
        buf.truncate(size);
        let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).max(0) as usize;
        let mut rest = &buf[4..];
        // Skip the executable path and the NUL padding after it.
        let end = rest.iter().position(|&b| b == 0)?;
        rest = &rest[end..];
        let start = rest.iter().position(|&b| b != 0)?;
        rest = &rest[start..];
        let argv: Vec<String> = rest
            .split(|&b| b == 0)
            .take(argc)
            .map(|a| String::from_utf8_lossy(a).to_string())
            .collect();
        Some(argv)
    }
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        Some(
            raw.split(|&b| b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).to_string())
                .collect(),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

impl PtySession {
    /// Live working directory of the process running in this PTY (follows `cd`).
    pub fn current_dir(&self) -> Option<std::path::PathBuf> {
        self.child_pid.and_then(process_cwd)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn<F>(
        task_id: TaskId,
        command: &[String],
        cwd: &Path,
        envs: &[(String, String)],
        rows: u16,
        cols: u16,
        log_capacity: usize,
        is_steward_shell: bool,
        extras: &SpawnExtras,
        on_exit: F,
    ) -> Result<Arc<Self>>
    where
        F: FnOnce(i32) + Send + 'static,
    {
        let rows = rows.max(4);
        let cols = cols.max(12);
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("failed to open native PTY")?;

        let prog = command.first().map(String::as_str).unwrap_or("/bin/sh");
        let mut cmd = CommandBuilder::new(prog);
        if command.len() > 1 {
            cmd.args(&command[1..]);
        }
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        for k in &extras.env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }

        // Saved history goes on screen before the program can print anything.
        let mut parser = vt100::Parser::new(rows, cols, DEFAULT_SCROLLBACK_LINES);
        let mut log_ring = PlainTextLogRing::new(log_capacity);
        let mut history = extras.keep_history.then(HistoryRing::default);
        if let Some((saved, banner)) = &extras.replay {
            let mut shown = saved.clone();
            parser.process(saved);
            if parser.screen().alternate_screen() {
                // A full-screen program was open: leave its screen, as it is gone.
                shown.extend_from_slice(b"\x1b[?1049l");
                parser.process(b"\x1b[?1049l");
            }
            let mut tail = b"\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l".to_vec();
            if parser.screen().cursor_position().1 > 0 {
                tail.extend_from_slice(b"\r\n");
            }
            tail.extend_from_slice(banner.as_bytes());
            tail.extend_from_slice(b"\r\n");
            parser.process(&tail);
            shown.extend_from_slice(&tail);
            // The plain log also holds what a full-screen program drew: start the banner on a
            // line of its own there too.
            log_ring.push_bytes(saved);
            if !saved.ends_with(b"\n") {
                log_ring.push_bytes(b"\r\n");
            }
            log_ring.push_bytes(&shown[saved.len()..]);
            if let Some(h) = history.as_mut() {
                h.push(&shown);
            }
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn command {:?}", command))?;
        drop(pair.slave);

        let child_pid = child.process_id();
        // We reap the child ourselves (`waitpid`), so `portable-pty`'s handle is not needed.
        drop(child);
        let raw = pair
            .master
            .as_raw_fd()
            .context("PTY master has no file descriptor")?;
        let master_fd = dup_cloexec(raw)?;
        drop(pair.master);

        let boot_ms = now_ms();
        // Workers start active immediately; interactive Steward shell starts idle during initial prompt draw
        let initial_activity = if is_steward_shell { 0 } else { boot_ms };
        Self::start(
            task_id,
            master_fd,
            child_pid,
            (rows, cols),
            parser,
            log_ring,
            history,
            boot_ms,
            initial_activity,
            u64::from(!is_steward_shell),
            on_exit,
        )
    }

    /// Re-attach a PTY handed over by the previous daemon process (live `agstew restart`).
    pub fn resume<F>(
        task_id: TaskId,
        h: PtyHandoff,
        log_capacity: usize,
        history_seed: Option<Vec<u8>>,
        on_exit: F,
    ) -> Result<Arc<Self>>
    where
        F: FnOnce(i32) + Send + 'static,
    {
        // SAFETY: the descriptor was inherited across exec and is owned by nobody else here.
        let master_fd = unsafe { OwnedFd::from_raw_fd(h.master_fd) };
        set_cloexec(master_fd.as_raw_fd(), true);
        let mut parser = vt100::Parser::new(h.rows, h.cols, DEFAULT_SCROLLBACK_LINES);
        parser.process(&h.screen);
        let mut ring = PlainTextLogRing::new(log_capacity);
        ring.restore_lines(h.log_lines);
        let session = Self::start(
            task_id,
            master_fd,
            h.child_pid,
            (h.rows, h.cols),
            parser,
            ring,
            history_seed.map(|seed| {
                let mut r = HistoryRing::default();
                r.push(&seed);
                r
            }),
            h.spawned_at_ms,
            h.last_activity_ms,
            h.has_user_interaction,
            on_exit,
        )?;
        // Nudge full-screen apps to repaint against the restored screen (SIGWINCH).
        if h.cols > 9 {
            session.set_winsize(h.rows, h.cols - 1);
            session.set_winsize(h.rows, h.cols);
        }
        Ok(session)
    }

    /// State for handing this PTY to a re-exec'd daemon; clears `FD_CLOEXEC` on the master so
    /// it survives `exec`.
    pub fn handoff(&self) -> PtyHandoff {
        set_cloexec(self.master_fd.as_raw_fd(), false);
        let (rows, cols, screen, log_lines) = match self.state.lock() {
            Ok(mut g) => (
                g.rows,
                g.cols,
                live_state_formatted(&mut g.parser),
                g.log_ring.export_lines(),
            ),
            Err(_) => (24, 80, Vec::new(), Vec::new()),
        };
        PtyHandoff {
            master_fd: self.master_fd.as_raw_fd(),
            child_pid: self.child_pid,
            rows,
            cols,
            screen,
            log_lines,
            spawned_at_ms: self.spawned_at_ms,
            last_activity_ms: self.last_activity_ms.load(Ordering::Relaxed),
            has_user_interaction: self.has_user_interaction.load(Ordering::Relaxed),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start<F>(
        task_id: TaskId,
        master_fd: OwnedFd,
        child_pid: Option<u32>,
        (rows, cols): (u16, u16),
        parser: vt100::Parser,
        log_ring: PlainTextLogRing,
        history: Option<HistoryRing>,
        boot_ms: u64,
        initial_activity: u64,
        interacted: u64,
        on_exit: F,
    ) -> Result<Arc<Self>>
    where
        F: FnOnce(i32) + Send + 'static,
    {
        let mut reader = File::from(dup_cloexec(master_fd.as_raw_fd())?);
        let writer: Box<dyn Write + Send> = Box::new(File::from(dup_cloexec(master_fd.as_raw_fd())?));

        let state = Arc::new(Mutex::new(PtyState {
            parser,
            log_ring,
            rows,
            cols,
            history,
        }));
        let last_activity_ms = Arc::new(AtomicU64::new(initial_activity));
        let has_user_interaction = Arc::new(AtomicU64::new(interacted));

        let session = Arc::new(Self {
            task_id: task_id.clone(),
            state: Arc::clone(&state),
            master_fd,
            writer: Mutex::new(writer),
            spawned_at_ms: boot_ms,
            last_activity_ms: Arc::clone(&last_activity_ms),
            has_user_interaction: Arc::clone(&has_user_interaction),
            child_pid,
            submit_lock: Mutex::new(()),
        });

        let reader_state = Arc::clone(&state);
        let reader_activity = Arc::clone(&last_activity_ms);
        let reader_interacted = Arc::clone(&has_user_interaction);
        std::thread::Builder::new()
            .name(format!("agstew-pty-read-{task_id}"))
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let ts = now_ms();
                            if reader_interacted.load(Ordering::Relaxed) > 0
                                || ts.saturating_sub(boot_ms) > BOOT_QUIET_GRACE_MS
                            {
                                reader_activity.store(ts, Ordering::Relaxed);
                            }
                            if let Ok(mut guard) = reader_state.lock() {
                                guard.parser.process(&buf[..n]);
                                guard.log_ring.push_bytes(&buf[..n]);
                                if let Some(h) = guard.history.as_mut() {
                                    h.push(&buf[..n]);
                                }
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })
            .context("failed to spawn PTY reader thread")?;

        if let Some(pid) = child_pid {
            std::thread::Builder::new()
                .name(format!("agstew-pty-wait-{task_id}"))
                .spawn(move || {
                    let code = wait_pid(pid);
                    std::thread::sleep(Duration::from_millis(25));
                    on_exit(code);
                })
                .context("failed to spawn PTY child-wait thread")?;
        }

        Ok(session)
    }

    /// Generation of the saved raw output (`None` when history saving is off).
    pub fn history_generation(&self) -> Option<u64> {
        self.state.lock().ok()?.history.as_ref().map(|h| h.generation)
    }

    /// The last `max` bytes of raw output (from a line start), or `None` when not kept.
    pub fn history_bytes(&self, max: usize) -> Option<Vec<u8>> {
        self.state.lock().ok()?.history.as_ref().map(|h| h.export(max))
    }

    /// Turn keeping raw output on or off (off drops what was kept).
    pub fn set_keep_history(&self, on: bool) {
        if let Ok(mut g) = self.state.lock() {
            match (on, g.history.is_some()) {
                (true, false) => g.history = Some(HistoryRing::default()),
                (false, true) => g.history = None,
                _ => {}
            }
        }
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// The process group in the foreground of the terminal when it is not the program agstew
    /// started (e.g. `vim` run from the shell): its command line and working directory.
    pub fn foreground_process(&self) -> Option<ForegroundProcess> {
        // SAFETY: tcgetpgrp on our own PTY master descriptor.
        let pgrp = unsafe { libc::tcgetpgrp(self.master_fd.as_raw_fd()) };
        if pgrp <= 0 {
            return None;
        }
        let pid = pgrp as u32;
        if Some(pid) == self.child_pid {
            return None;
        }
        let argv = process_argv(pid)?;
        if argv.is_empty() {
            return None;
        }
        Some(ForegroundProcess {
            pid,
            argv,
            cwd: process_cwd(pid).map(|p| p.to_string_lossy().to_string()),
        })
    }

    fn set_winsize(&self, rows: u16, cols: u16) {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCSWINSZ on our PTY master with a valid winsize pointer.
        unsafe {
            libc::ioctl(self.master_fd.as_raw_fd(), libc::TIOCSWINSZ, &ws);
        }
    }

    pub fn is_actively_working(&self, threshold_ms: u64) -> bool {
        self.is_actively_working_since(threshold_ms, 0)
    }

    pub fn is_actively_working_since(&self, threshold_ms: u64, min_after_ms: u64) -> bool {
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        if last == 0 || last <= min_after_ms {
            return false;
        }
        let _ = self.spawned_at_ms;
        now_ms().saturating_sub(last) <= threshold_ms
    }

    /// Milliseconds since the PTY last produced output (or was typed into).
    pub fn quiet_ms(&self) -> u64 {
        let last = self.last_activity_ms.load(Ordering::Relaxed);
        if last == 0 {
            return u64::MAX;
        }
        now_ms().saturating_sub(last)
    }

    pub fn touch_activity(&self) {
        self.has_user_interaction.store(1, Ordering::Relaxed);
        self.last_activity_ms.store(now_ms(), Ordering::Relaxed);
    }

    pub fn write_bytes(&self, bytes: &[u8]) -> Result<()> {
        if bytes.contains(&b'\r')
            || bytes.contains(&b'\n')
            || bytes.starts_with(b"\x1b[13;")
            || bytes == [0x13]
        {
            self.has_user_interaction.store(1, Ordering::Relaxed);
            self.last_activity_ms.store(now_ms(), Ordering::Relaxed);
        }
        // Snap view back to live bottom when typing into the terminal
        if !bytes.starts_with(b"\x1b[<64;") && !bytes.starts_with(b"\x1b[<65;") {
            if let Ok(mut guard) = self.state.lock() {
                if guard.parser.screen().scrollback() > 0 {
                    guard.parser.set_scrollback(0);
                }
            }
        }
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("PTY writer mutex poisoned"))?;
        writer
            .write_all(bytes)
            .context("failed writing bytes to PTY")?;
        writer.flush().ok();
        Ok(())
    }

    /// Send text and (optionally) dispatch the Agent's resolved submit frame(s) (e.g. `\r`,
    /// Kitty CSI-u `\x1b[13;9u` for `cmd+enter`, or multi-step chords like `ctrl+x ctrl+s`)
    /// separated by a short frame gap so TUI CLI Agents treat it as an actual submit action.
    pub fn send_text_with_submit(&self, text: &str, submit_frames: &[Vec<u8>]) -> Result<()> {
        let _delivery = self.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !text.is_empty() {
            self.write_bytes(text.as_bytes())?;
        }
        if !submit_frames.is_empty() {
            if !text.is_empty() {
                std::thread::sleep(Duration::from_millis(40));
            }
            for (idx, frame) in submit_frames.iter().enumerate() {
                if idx > 0 {
                    std::thread::sleep(Duration::from_millis(25));
                }
                self.write_bytes(frame)?;
            }
            self.touch_activity();
        }
        Ok(())
    }

    pub fn send_text_and_enter(&self, text: &str, press_enter: bool) -> Result<()> {
        let frames = if press_enter {
            vec![b"\r".to_vec()]
        } else {
            Vec::new()
        };
        self.send_text_with_submit(text, &frames)
    }

    /// Adjust scrollback offset (`delta_lines > 0` scrolls UP into history, `< 0` scrolls DOWN,
    /// `i32::MIN` jumps straight to `0` live bottom). Returns the new offset: at most the
    /// number of lines the scrollback holds ([`scrollback_limit`]), so the oldest screen of it
    /// is as far back as it goes; it may be more than the screen's height (the vendored vt100
    /// shows scrollback rows only then, see `vendor/vt100/PATCHED.md`).
    pub fn scroll(&self, delta_lines: i32) -> usize {
        let Ok(mut guard) = self.state.lock() else {
            return 0;
        };
        scroll_parser(&mut guard.parser, delta_lines)
    }

    /// Current `(rows, cols)` of the PTY.
    pub fn size(&self) -> (u16, u16) {
        self.state
            .lock()
            .map(|s| (s.rows, s.cols))
            .unwrap_or((0, 0))
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let rows = rows.max(2);
        let cols = cols.max(8);
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| anyhow::anyhow!("PTY state mutex poisoned"))?;
            if state.rows == rows && state.cols == cols {
                return Ok(());
            }
            state.rows = rows;
            state.cols = cols;
            state.parser.set_size(rows, cols);
        }
        self.set_winsize(rows, cols);
        Ok(())
    }

    /// Hang up the task's process group (SIGHUP), escalating to SIGKILL if it lingers.
    pub fn kill(&self) -> Result<()> {
        let Some(pid) = self.child_pid else {
            return Ok(());
        };
        let pid = pid as libc::pid_t;
        // SAFETY: signalling our own child's process group (it is a session leader).
        unsafe {
            if libc::kill(-pid, libc::SIGHUP) != 0 {
                libc::kill(pid, libc::SIGHUP);
            }
        }
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            // SAFETY: as above; harmless if the process is already gone.
            unsafe {
                if libc::kill(pid, 0) == 0 {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        });
        Ok(())
    }

    pub fn log_tail(&self, count: usize) -> Vec<String> {
        self.state
            .lock()
            .map(|g| g.log_ring.tail(count))
            .unwrap_or_default()
    }

    pub fn screen_snapshot(&self) -> ScreenSnapshot {
        let guard = self.state.lock().expect("PTY state mutex poisoned");
        let screen = guard.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let hide_cursor = screen.hide_cursor();
        let scrollback_offset = screen.scrollback();
        let alternate_screen = screen.alternate_screen();
        let mouse_protocol =
            !matches!(screen.mouse_protocol_mode(), vt100::MouseProtocolMode::None);

        let mut lines = Vec::with_capacity(rows as usize);
        for r in 0..rows {
            let mut row_runs: Vec<ScreenRun> = Vec::new();
            let mut c = 0u16;
            while c < cols {
                let Some(cell) = screen.cell(r, c) else {
                    c += 1;
                    continue;
                };
                if cell.is_wide_continuation() {
                    c += 1;
                    continue;
                }
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " ".to_string()
                };
                let width: u16 = if cell.is_wide() { 2 } else { 1 };
                let fg = convert_color(cell.fgcolor());
                let bg = convert_color(cell.bgcolor());
                let mut flags = 0u8;
                if cell.bold() {
                    flags |= CELL_BOLD;
                }
                if cell.italic() {
                    flags |= CELL_ITALIC;
                }
                if cell.underline() {
                    flags |= CELL_UNDERLINE;
                }
                if cell.inverse() {
                    flags |= CELL_INVERSE;
                }

                if let Some(last) = row_runs.last_mut() {
                    if last.fg == fg && last.bg == bg && last.flags == flags {
                        last.text.push_str(&text);
                        last.width += width;
                        c += 1;
                        continue;
                    }
                }
                row_runs.push(ScreenRun {
                    text,
                    width,
                    fg,
                    bg,
                    flags: flags & !CELL_DIM,
                });
                c += 1;
            }
            lines.push(row_runs);
        }

        ScreenSnapshot {
            task_id: self.task_id.clone(),
            rows,
            cols,
            cursor_row,
            cursor_col,
            hide_cursor,
            scrollback_offset,
            alternate_screen,
            mouse_protocol,
            lines,
        }
    }
}

/// [`PtySession::scroll`] on the parser.
fn scroll_parser(parser: &mut vt100::Parser, delta_lines: i32) -> usize {
    if delta_lines == i32::MIN {
        parser.set_scrollback(0);
        return 0;
    }
    let cur = parser.screen().scrollback();
    let target = if delta_lines >= 0 {
        cur.saturating_add(delta_lines as usize)
    } else {
        cur.saturating_sub(delta_lines.unsigned_abs() as usize)
    };
    let target = target.min(scrollback_limit(parser));
    parser.set_scrollback(target);
    parser.screen().scrollback()
}

/// How many lines `parser`'s scrollback holds (the largest scrollback offset). vt100 does not
/// say directly: its `set_scrollback` clamps to it, and the offset is put back.
fn scrollback_limit(parser: &mut vt100::Parser) -> usize {
    let cur = parser.screen().scrollback();
    parser.set_scrollback(usize::MAX);
    let max = parser.screen().scrollback();
    parser.set_scrollback(cur);
    max
}

/// The live screen's state (what a re-exec'd daemon restores), whatever scrollback the user is
/// looking at: vt100 formats the visible rows, which are the scrollback's while scrolled back.
fn live_state_formatted(parser: &mut vt100::Parser) -> Vec<u8> {
    let cur = parser.screen().scrollback();
    parser.set_scrollback(0);
    let state = parser.screen().state_formatted();
    parser.set_scrollback(cur);
    state
}

fn convert_color(color: vt100::Color) -> TermColor {
    match color {
        vt100::Color::Default => TermColor::Default,
        vt100::Color::Idx(i) => TermColor::Idx(i),
        vt100::Color::Rgb(r, g, b) => TermColor::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod cwd_tests {
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn process_argv_reads_own_command_line() {
        let argv = super::process_argv(std::process::id()).expect("own argv");
        let want: Vec<String> = std::env::args().collect();
        assert_eq!(argv, want);
    }

    #[test]
    fn history_ring_drops_oldest_and_exports_from_a_line_start() {
        let mut r = super::HistoryRing::default();
        r.push(b"one\ntwo\nthree\n");
        assert_eq!(r.export(100), b"one\ntwo\nthree\n");
        assert_eq!(r.export(8), b"three\n");
        let big = vec![b'x'; super::HISTORY_RING_MAX];
        r.push(&big);
        r.push(b"\nlast\n");
        assert!(r.truncated);
        assert_eq!(r.export(usize::MAX), b"last\n");
    }

    /// The rows a parser shows (trailing blanks trimmed), the way `screen_snapshot` reads them.
    fn shown(p: &vt100::Parser) -> Vec<String> {
        let (rows, cols) = p.screen().size();
        (0..rows)
            .map(|r| {
                (0..cols)
                    .map(|c| p.screen().cell(r, c).map(|x| if x.has_contents() { x.contents() } else { " ".into() }).unwrap_or_default())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn scrolling_back_goes_through_the_whole_scrollback_and_stops_at_its_end() {
        // A 5-row screen with 300 lines written: 296 lines of scrollback (the last row is the
        // empty line after "line 300"), far more than one screen.
        let mut p = vt100::Parser::new(5, 20, super::DEFAULT_SCROLLBACK_LINES);
        for i in 1..=300 {
            p.process(format!("line {i}\r\n").as_bytes());
        }
        assert_eq!(shown(&p), vec!["line 297", "line 298", "line 299", "line 300", ""]);
        assert_eq!(super::scrollback_limit(&mut p), 296);
        // One screen back, then several screens (the offset past the screen's height used to
        // overflow in vt100's `visible_rows`: a panic in a debug build).
        assert_eq!(super::scroll_parser(&mut p, 5), 5);
        assert_eq!(shown(&p), vec!["line 292", "line 293", "line 294", "line 295", "line 296"]);
        assert_eq!(super::scroll_parser(&mut p, 7), 12);
        assert_eq!(shown(&p), vec!["line 285", "line 286", "line 287", "line 288", "line 289"]);
        assert_eq!(super::scroll_parser(&mut p, 200), 212);
        assert_eq!(shown(&p)[0], "line 85");
        // Past the end of the scrollback: its oldest screen, and no further.
        assert_eq!(super::scroll_parser(&mut p, 1000), 296);
        assert_eq!(shown(&p), vec!["line 1", "line 2", "line 3", "line 4", "line 5"]);
        assert_eq!(super::scroll_parser(&mut p, i32::MAX), 296);
        assert_eq!(shown(&p), vec!["line 1", "line 2", "line 3", "line 4", "line 5"]);
        // Every row reader agrees on exactly one screen of rows (no extra or wrapped rows).
        assert_eq!(p.screen().contents().lines().count(), 5);
        assert_eq!(p.screen().rows(0, 20).count(), 5);
        // While scrolled back, new output keeps the view where it is (vt100 moves the offset).
        p.process(b"line 301\r\n");
        assert_eq!(p.screen().scrollback(), 297, "one more line of scrollback, same view");
        assert_eq!(shown(&p)[0], "line 1");
        // Back down, past the live screen: offset 0.
        assert_eq!(super::scroll_parser(&mut p, -100), 197);
        assert_eq!(super::scroll_parser(&mut p, -1000), 0);
        assert_eq!(shown(&p)[..4], ["line 298", "line 299", "line 300", "line 301"]);
        assert_eq!(super::scroll_parser(&mut p, 50), 50);
        assert_eq!(super::scroll_parser(&mut p, i32::MIN), 0);
        // No scrollback at all: nothing to scroll.
        let mut empty = vt100::Parser::new(5, 20, super::DEFAULT_SCROLLBACK_LINES);
        assert_eq!(super::scroll_parser(&mut empty, 10), 0);
    }

    #[test]
    fn the_saved_state_is_the_live_screen_while_scrolled_back() {
        let mut p = vt100::Parser::new(5, 20, super::DEFAULT_SCROLLBACK_LINES);
        for i in 1..=50 {
            p.process(format!("line {i}\r\n").as_bytes());
        }
        let live = p.screen().state_formatted();
        super::scroll_parser(&mut p, 30);
        let saved = super::live_state_formatted(&mut p);
        assert_eq!(saved, live);
        assert_eq!(p.screen().scrollback(), 30, "the view stays scrolled back");
        let mut restored = vt100::Parser::new(5, 20, 0);
        restored.process(&saved);
        assert_eq!(shown(&restored)[..4], ["line 47", "line 48", "line 49", "line 50"]);
    }

    #[test]
    fn cbt_and_cht_move_cursor_across_tab_stops() {
        let mut p = vt100::Parser::new(4, 80, 0);
        // CBT (CSI Pn Z): from col 52 (1-based 53), 4 backtabs land on 48 -> 40 -> 32 -> 24.
        p.process(b"\x1b[53G\x1b[4Z");
        assert_eq!(p.screen().cursor_position(), (0, 24));
        // Already on a tab stop (24): 1 backtab lands on 16; default param (no number) = 1.
        p.process(b"\x1b[Z");
        assert_eq!(p.screen().cursor_position(), (0, 16));
        // Overshooting col 0 clamps to 0.
        p.process(b"\x1b[99Z");
        assert_eq!(p.screen().cursor_position(), (0, 0));
        // CHT (CSI Pn I): forward tab stops and clamping at cols - 1.
        p.process(b"\x1b[3I");
        assert_eq!(p.screen().cursor_position(), (0, 24));
        p.process(b"\x1b[I");
        assert_eq!(p.screen().cursor_position(), (0, 32));
        p.process(b"\x1b[99I");
        assert_eq!(p.screen().cursor_position(), (0, 79));
        // From pending-wrap column (col == cols), CBT clamps then steps back to 72.
        p.process(b"\x1b[80G!");
        p.process(b"\x1b[Z");
        assert_eq!(p.screen().cursor_position(), (0, 72));
    }

    #[test]
    fn mid_line_cjk_backspace_using_cbt_does_not_corrupt_tail() {
        // Reproduces the exact sequence agy emits when backspacing in the middle of a CJK line
        // and the edit cursor lands on an 8-column tab stop (col 24 -> \x1b[53G\x1b[4Z).
        let mut p = vt100::Parser::new(4, 100, 0);
        p.process("> 我发现 agstew 里跑 agy 候，如果我在句中（而非句末）".as_bytes());
        // Move cursor onto '候' (col 25, 1-based 26), then backspace ' ' (col 24) and 'y' (col 23).
        p.process(b"\x1b[26G");
        p.process("\x1b[?25l\x1b[?7l\x08\x1b[K候，如果我在句中（而非句末）\x1b[?7h\x1b[53G\x1b[4Z\x1b[?25h".as_bytes());
        assert_eq!(p.screen().cursor_position(), (0, 24));
        p.process("\x1b[?25l\x1b[?7l\x08\x1b[K候，如果我在句中（而非句末）\x1b[?7h\x1b[52G\x1b[28D\x1b[?25h".as_bytes());
        assert_eq!(p.screen().cursor_position(), (0, 23));
        // Read row the way screen_snapshot does (skipping wide continuation cells).
        let line: String = (0..100)
            .filter_map(|c| {
                let cell = p.screen().cell(0, c)?;
                if cell.is_wide_continuation() {
                    return None;
                }
                Some(if cell.has_contents() { cell.contents() } else { " ".into() })
            })
            .collect::<String>()
            .trim_end()
            .to_string();
        assert_eq!(line, "> 我发现 agstew 里跑 ag候，如果我在句中（而非句末）");
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn process_cwd_reads_live_directory() {
        let me = super::process_cwd(std::process::id()).expect("own cwd");
        let expected = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(me.canonicalize().unwrap(), expected);
    }
}

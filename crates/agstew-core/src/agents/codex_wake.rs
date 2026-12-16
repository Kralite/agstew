//! Waking a Codex CLI steward on mailbox events with `codex queue`.
//!
//! Codex has no equivalent of Claude Code's `Monitor`: a background command does not wake the
//! model and hooks cannot start a turn. `codex queue --thread <id> --message <text>` (verified on
//! codex-cli 0.177.4) does: an idle loaded thread starts a new turn with the message within a
//! couple of seconds, a busy one runs it as its own turn afterwards. The daemon pushes one short
//! `[agstew event] ...` line per wake (see `StewardEngine::codex_wake_on_event`); the steward's
//! guide says so only when the installed `codex` has the subcommand ([`queue_wake_available`]).
//!
//! The daemon calls the real `codex` (the first one on `PATH` that is not an agstew shim, e.g. a
//! user wrapper script that sets `CODEX_HOME`) with no `-c` overrides: through the shim the
//! injected `-c developer_instructions=...` makes codex refuse to queue.

use agstew_proto::MailboxMessage;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// `AGSTEW_CODEX_QUEUE_WAKE=0` turns the push (and its guide text) off; anything else or unset
/// leaves it on whenever the installed `codex` supports `queue`.
pub const ENV_CODEX_QUEUE_WAKE: &str = "AGSTEW_CODEX_QUEUE_WAKE";
/// Every pushed message starts with this tag (the steward's guide names it).
pub const WAKE_TAG: &str = "[agstew event]";
/// Longest the probe (`codex queue --help`) may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a `codex queue` call may take before it is killed and counted as failed.
pub const QUEUE_TIMEOUT: Duration = Duration::from_secs(15);
/// A probe result is reused for this long (a `codex` upgrade is noticed after it).
const PROBE_TTL: Duration = Duration::from_secs(600);

/// Whether the switch [`ENV_CODEX_QUEUE_WAKE`] allows the push.
pub fn wake_enabled_by_env() -> bool {
    !matches!(
        std::env::var(ENV_CODEX_QUEUE_WAKE).ok().as_deref().map(str::trim),
        Some("0" | "false" | "off" | "no")
    )
}

/// The real `codex` binary (shims skipped), as the in-pane shim resolves it.
pub fn real_codex_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    crate::shims::resolve_real_binary("codex", exe.as_deref()).ok()
}

struct ProbeCache {
    bin: PathBuf,
    mtime: Option<SystemTime>,
    at: Instant,
    supported: bool,
}

static PROBE: Mutex<Option<ProbeCache>> = Mutex::new(None);

/// Whether `bin queue --help` describes the `queue` subcommand (`--thread` and `--message`).
/// An older codex without it exits 0 too (it takes `queue` for a prompt) but prints its main
/// help, so the exit code alone proves nothing.
pub fn probe_queue_support(bin: &Path) -> bool {
    let mut cmd = Command::new(bin);
    cmd.args(["queue", "--help"]);
    match run_with_timeout(cmd, PROBE_TIMEOUT) {
        Some(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            text.contains("--thread") && text.contains("--message")
        }
        _ => false,
    }
}

/// [`probe_queue_support`] of [`real_codex_binary`], cached per binary (path + mtime) for
/// [`PROBE_TTL`].
pub fn queue_supported() -> bool {
    let Some(bin) = real_codex_binary() else {
        return false;
    };
    let mtime = std::fs::metadata(&bin).and_then(|m| m.modified()).ok();
    let mut guard = PROBE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = guard.as_ref() {
        if c.bin == bin && c.mtime == mtime && c.at.elapsed() < PROBE_TTL {
            return c.supported;
        }
    }
    let supported = probe_queue_support(&bin);
    *guard = Some(ProbeCache {
        bin,
        mtime,
        at: Instant::now(),
        supported,
    });
    supported
}

/// Whether a Codex steward is woken by `codex queue` pushes: the switch allows it and the
/// installed codex has the subcommand. The steward guide and the daemon both ask this.
pub fn queue_wake_available() -> bool {
    wake_enabled_by_env() && queue_supported()
}

/// The one-line message pushed into the steward's thread for `msg`.
pub fn wake_message(msg: &MailboxMessage) -> String {
    let body: String = msg.body.replace(['\r', '\n'], " ");
    let body = body.trim();
    let short: String = body.chars().take(120).collect();
    let ellipsis = if body.chars().count() > 120 { "…" } else { "" };
    format!(
        "{WAKE_TAG} {from} ({title}) {kind} status={status}: {short}{ellipsis} — run `agstew inbox` and `agstew status` to read every pending event, then continue.",
        from = msg.from_task_id,
        title = msg.from_title.replace(['\r', '\n'], " "),
        kind = msg.kind.as_str(),
        status = msg.status.as_str(),
    )
}

/// `codex queue --thread <thread> --message <message>`: no config overrides, never `--resume`.
pub fn queue_command(bin: &Path, thread: &str, message: &str, cwd: Option<&Path>) -> Command {
    let mut cmd = Command::new(bin);
    cmd.args(["queue", "--thread", thread, "--message", message]);
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    cmd
}

/// Run `cmd` (stdin closed, output captured) and kill it after `timeout`: `None` when it could
/// not start or timed out.
pub fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Option<Output> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut so = child.stdout.take()?;
    let mut se = child.stderr.take()?;
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    // A grandchild holding the pipes open must not block us past the deadline.
    let stdout = join_until(t_out, deadline + Duration::from_millis(500));
    let stderr = join_until(t_err, deadline + Duration::from_millis(500));
    Some(Output {
        status: status?,
        stdout,
        stderr,
    })
}

fn join_until(h: std::thread::JoinHandle<Vec<u8>>, deadline: Instant) -> Vec<u8> {
    while !h.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if h.is_finished() {
        h.join().unwrap_or_default()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agstew_proto::{MailboxKind, TaskStatus};

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agstew-codex-wake-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn probe_needs_the_queue_help_not_just_exit_zero() {
        let d = tmp("probe");
        let new = script(&d, "new", "echo 'Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>'");
        // An old codex takes `queue` for a prompt and prints its main help with exit 0.
        let old = script(&d, "old", "echo 'Usage: codex [OPTIONS] [PROMPT]'");
        let broken = script(&d, "broken", "echo '--thread --message'; exit 2");
        assert!(probe_queue_support(&new));
        assert!(!probe_queue_support(&old));
        assert!(!probe_queue_support(&broken));
        assert!(!probe_queue_support(&d.join("missing")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn run_with_timeout_kills_a_hung_child() {
        let d = tmp("timeout");
        let hang = script(&d, "hang", "sleep 30");
        let t = Instant::now();
        assert!(run_with_timeout(Command::new(&hang), Duration::from_millis(300)).is_none());
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn queue_command_has_no_config_overrides_and_no_resume() {
        let cmd = queue_command(Path::new("/x/codex"), "T-1", "hi", None);
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert_eq!(args, ["queue", "--thread", "T-1", "--message", "hi"]);
    }

    #[test]
    fn wake_message_is_one_tagged_line() {
        let msg = MailboxMessage {
            seq: 3,
            timestamp_ms: 0,
            group_id: "g1".into(),
            from_task_id: "g1.t2".into(),
            from_title: "build\nthing".into(),
            to_task_id: "g1.t1".into(),
            kind: MailboxKind::Report,
            status: TaskStatus::Done,
            body: format!("line one\nline two {}", "x".repeat(300)),
            read: false,
        };
        let m = wake_message(&msg);
        assert!(m.starts_with("[agstew event] g1.t2 (build thing) report status=done: line one line two"), "{m}");
        assert!(m.contains("…"), "{m}");
        assert!(m.contains("`agstew inbox`"), "{m}");
        assert!(!m.contains('\n'), "{m}");
        assert!(m.chars().count() < 300, "{m}");
    }
}

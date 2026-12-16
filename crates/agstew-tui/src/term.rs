//! Terminal modes of the interactive TUI and their restoration on every catchable exit path.
//!
//! `run_tui` turns on raw mode, the alternate screen, mouse reporting (`?1000h` `?1002h`
//! `?1003h` `?1015h` `?1006h`), the kitty keyboard flags and (through ratatui) a hidden cursor.
//! Each of them must be turned off again however the TUI ends, or the user's shell is left with
//! any-motion mouse reporting on, and moving the mouse prints `35;22;2M35;23;3M…`.
//!
//! Exit paths and who restores:
//! - normal return and `?` errors (detach, a failed draw or a stdout write error):
//!   [`RestoreGuard`]'s `Drop`;
//! - panic: the panic hook calls [`restore`] before printing;
//! - `SIGHUP` (ssh or the terminal went away), `SIGTERM`, `SIGINT`, `SIGQUIT` sent to the
//!   process: the signal thread hands the signal to the main loop, which leaves through the normal
//!   path and then re-raises it with the default action (so the exit status still says "killed by
//!   SIGx"); if the main loop does not get there within [`SIGNAL_GRACE`] (stuck on a daemon call),
//!   the signal thread restores the terminal itself and re-raises;
//! - `SIGTSTP` (`kill -TSTP`; `Ctrl-Z` itself is a key in raw mode): the terminal is restored,
//!   the process stops, and on `SIGCONT` every mode is turned on again and the screen redrawn.
//!
//! `SIGKILL` cannot be caught; nor can a dropped ssh connection be fixed from the remote side
//! (the bytes never reach the local terminal). Both are documented with the manual fix
//! (`reset`, or `printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l'`).

use crossterm::{
    cursor,
    event::{
        DisableMouseCapture, EnableMouseCapture, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    Command,
};
pub use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
use std::io::{self, Write};
use std::mem::ManuallyDrop;
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Once;
use std::time::{Duration, Instant};

/// Signals the TUI turns into a terminal restore before acting on them.
pub const HANDLED_SIGNALS: [i32; 5] = [SIGHUP, SIGTERM, SIGINT, SIGQUIT, SIGTSTP];

/// How long the signal thread waits for the main loop before restoring the terminal itself.
pub const SIGNAL_GRACE: Duration = Duration::from_millis(1500);

/// The modes are on (set by [`enter`], cleared by the first [`restore`]).
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The kitty keyboard flags were pushed and must be popped (exactly once).
static KBD_PUSHED: AtomicBool = AtomicBool::new(false);
/// The main loop is running and polls [`take_pending_signal`].
static LOOP_RUNNING: AtomicBool = AtomicBool::new(false);
/// A signal the main loop has not acted on yet (0 = none).
static PENDING: AtomicI32 = AtomicI32::new(0);
/// The signal thread stopped the process itself (`SIGTSTP` fallback); the main loop must turn the
/// modes on again.
static NEEDS_REENTER: AtomicBool = AtomicBool::new(false);

fn ansi(cmd: impl Command, out: &mut String) {
    let _ = cmd.write_ansi(out);
}

/// Bytes that turn every TUI mode on (alternate screen, mouse reporting, keyboard flags).
pub fn enter_sequence() -> String {
    let mut s = String::new();
    ansi(EnterAlternateScreen, &mut s);
    ansi(EnableMouseCapture, &mut s);
    s
}

/// Bytes that turn every TUI mode off again; mouse reporting goes first so no report can arrive
/// after the screen switched back.
pub fn restore_sequence(pop_keyboard_flags: bool) -> String {
    // Scroll margins (`crate::scroll_region`) off, in case a frame was cut short: `DECLRMM` off
    // (which also resets the left/right margins), top/bottom margins reset.
    let mut s = String::from("\x1b[?69l\x1b[r");
    ansi(DisableMouseCapture, &mut s);
    if pop_keyboard_flags {
        ansi(PopKeyboardEnhancementFlags, &mut s);
    }
    ansi(cursor::Show, &mut s);
    ansi(LeaveAlternateScreen, &mut s);
    s
}

/// Write straight to fd 1, without `Stdout`'s lock: the signal thread may restore while the main
/// thread is stuck holding it.
fn write_raw(bytes: &[u8]) -> io::Result<()> {
    // SAFETY: fd 1 stays open for the whole process; `ManuallyDrop` keeps it from being closed.
    let mut out = ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(1) });
    out.write_all(bytes)?;
    out.flush()
}

/// Turn on raw mode, the alternate screen, mouse reporting and the keyboard flags.
pub fn enter() -> io::Result<()> {
    ACTIVE.store(true, Ordering::SeqCst);
    enable_raw_mode()?;
    write_raw(enter_sequence().as_bytes())?;
    let mut push = String::new();
    ansi(
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
        &mut push,
    );
    let pushed = write_raw(push.as_bytes()).is_ok();
    KBD_PUSHED.store(pushed, Ordering::SeqCst);
    Ok(())
}

/// Turn every mode off. Idempotent: only the first call after [`enter`] writes anything, so the
/// guard, the panic hook and the signal thread can all call it.
pub fn restore() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let pop = KBD_PUSHED.swap(false, Ordering::SeqCst);
    let _ = write_raw(restore_sequence(pop).as_bytes());
    let _ = disable_raw_mode();
}

/// Restores the terminal when dropped (normal return, `?` errors, unwinding).
pub struct RestoreGuard;

impl RestoreGuard {
    /// Marks the main loop as running so signals are handed to it.
    pub fn arm() -> Self {
        install_signal_thread();
        LOOP_RUNNING.store(true, Ordering::SeqCst);
        RestoreGuard
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        LOOP_RUNNING.store(false, Ordering::SeqCst);
        restore();
    }
}

/// The signal the main loop must act on, if any (taken: a second call returns `None`).
pub fn take_pending_signal() -> Option<i32> {
    match PENDING.swap(0, Ordering::SeqCst) {
        0 => None,
        sig => Some(sig),
    }
}

/// True once after the signal thread stopped and resumed the process on its own.
pub fn take_needs_reenter() -> bool {
    NEEDS_REENTER.swap(false, Ordering::SeqCst)
}

/// Act on `sig` with its default action (terminate, or stop for `SIGTSTP`). Returns only for
/// `SIGTSTP`, once the process is continued.
pub fn raise_default(sig: i32) {
    let _ = signal_hook::low_level::emulate_default_handler(sig);
}

/// Stop the process the way `SIGTSTP` would, with the terminal restored meanwhile; the caller
/// turns the modes on again afterwards.
pub fn suspend() {
    restore();
    raise_default(SIGTSTP);
}

fn install_signal_thread() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut signals = match signal_hook::iterator::Signals::new(HANDLED_SIGNALS) {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = std::thread::Builder::new()
            .name("agstew-tui-signals".into())
            .spawn(move || {
                for sig in signals.forever() {
                    on_signal(sig);
                }
            });
    });
}

fn on_signal(sig: i32) {
    if !LOOP_RUNNING.load(Ordering::SeqCst) {
        // Outside the main loop (after it ended): behave as if no handler were installed, after
        // making sure nothing is left on.
        restore();
        raise_default(sig);
        return;
    }
    PENDING.store(sig, Ordering::SeqCst);
    let deadline = Instant::now() + SIGNAL_GRACE;
    while Instant::now() < deadline {
        if PENDING.load(Ordering::SeqCst) == 0 {
            return; // the main loop took it: it restores, then re-raises or suspends
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The main loop is stuck (e.g. waiting on the daemon): restore from here.
    if PENDING
        .compare_exchange(sig, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return; // taken just now
    }
    restore();
    raise_default(sig);
    if sig == SIGTSTP {
        NEEDS_REENTER.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_sequence_turns_off_every_mode_enter_turns_on() {
        let off = restore_sequence(true);
        for mode in ["1000", "1002", "1003", "1006", "1015", "1049"] {
            assert!(enter_sequence().contains(&format!("\x1b[?{mode}h")), "enter {mode}");
            assert!(off.contains(&format!("\x1b[?{mode}l")), "restore {mode}");
        }
        assert!(off.contains("\x1b[?25h"), "cursor shown");
        assert!(off.contains("\x1b[<1u"), "keyboard flags popped");
        assert!(!restore_sequence(false).contains("\x1b[<1u"));
        // Mouse reporting stops before the screen switches back.
        assert!(off.find("\x1b[?1003l").unwrap() < off.find("\x1b[?1049l").unwrap());
    }
}

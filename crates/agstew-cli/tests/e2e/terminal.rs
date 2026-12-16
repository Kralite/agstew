//! The interactive TUI (`agstew tui`) run on a real pseudo-terminal: every exit path must turn
//! off each terminal mode it turned on (mouse reporting `?1000/1002/1003/1015/1006`, the
//! alternate screen `?1049`, the kitty keyboard flags, the hidden cursor), or the user's shell is
//! left printing `35;22;2M…` whenever the mouse moves. Covers `Ctrl-b q` detach, `SIGHUP`
//! (ssh / terminal gone), `SIGTERM`, `SIGINT`, `SIGQUIT` (each re-raised, so the exit status
//! still names the signal), and `SIGTSTP` / `SIGCONT` (restored while stopped, re-entered after).

use crate::support::{env::poll, runner::Test, E2e};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "terminal";
        detach_restores_every_terminal_mode,
        sighup_restores_the_terminal_and_exits_by_the_signal,
        sigterm_restores_the_terminal_and_exits_by_the_signal,
        sigint_and_sigquit_restore_the_terminal,
        sigtstp_restores_then_sigcont_reenters,
        show_draws_the_image_with_iterm2_under_wezterm_and_clears_it,
        show_draws_the_image_with_kitty_and_deletes_it,
        show_picks_iterm2_when_xtversion_names_wezterm_over_ssh,
        inline_image_is_sent_once_and_repainted_when_it_moves,
        inline_images_cost_nothing_while_idle_and_are_sent_once_each,
        zoom_overlay_sends_one_picture_per_settled_view,
    ]
}

const WAIT: Duration = Duration::from_secs(20);

/// Every mode the TUI turns on, as the bytes that turn it off again.
const RESTORE: &[(&str, &str)] = &[
    ("mouse ?1000", "\x1b[?1000l"),
    ("mouse ?1002", "\x1b[?1002l"),
    ("mouse ?1003 (any motion)", "\x1b[?1003l"),
    ("mouse ?1015", "\x1b[?1015l"),
    ("mouse ?1006 (SGR)", "\x1b[?1006l"),
    ("alternate screen", "\x1b[?1049l"),
    ("cursor shown", "\x1b[?25h"),
    ("keyboard flags popped", "\x1b[<1u"),
];

/// `agstew tui` as the session leader of a fresh pty, its output collected.
struct PtyTui {
    child: Child,
    master: File,
    out: Arc<Mutex<Vec<u8>>>,
}

impl PtyTui {
    fn start(e: &E2e) -> Self {
        Self::start_with(e, &[])
    }

    /// Like [`Self::start`], with extra environment for the TUI process.
    fn start_with(e: &E2e, env: &[(&str, &str)]) -> Self {
        let t = Self::spawn(e, env);
        t.ready();
        t
    }

    /// Start `agstew tui` on a new pty without waiting for its first frame (to answer terminal
    /// queries it sends while starting); [`Self::ready`] waits for it.
    fn spawn(e: &E2e, env: &[(&str, &str)]) -> Self {
        // A daemon started outside the pty, so it is nobody's child there.
        e.ok(&["start", "--no-tui"]);
        let (mut master, mut slave) = (0, 0);
        let ws = libc::winsize { ws_row: 40, ws_col: 140, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: plain openpty with out-pointers to locals.
        let rc = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &ws as *const _ as *mut _)
        };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: both fds were just returned by openpty and are owned here.
        let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let mut cmd = e.cmd();
        cmd.envs(env.iter().copied());
        cmd.arg("tui")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // SIGQUIT is re-raised with its default action: no core files from the suite.
                let no_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                libc::setrlimit(libc::RLIMIT_CORE, &no_core);
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn agstew tui on a pty");
        let out = Arc::new(Mutex::new(Vec::new()));
        let (sink, mut reader) = (out.clone(), master.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // EIO once the last slave fd is closed ends the loop.
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        PtyTui { child, master, out }
    }

    /// Wait for the alternate screen and the first frame.
    fn ready(&self) {
        self.wait_for("TUI on the alternate screen with mouse reporting", |o| {
            contains(o, "\x1b[?1049h") && contains(o, "\x1b[?1003h") && contains(o, "\x1b[>1u")
        });
        self.wait_for("first frame drawn", |o| contains(o, "agstew"));
    }

    fn output(&self) -> Vec<u8> {
        self.out.lock().unwrap().clone()
    }

    fn len(&self) -> usize {
        self.out.lock().unwrap().len()
    }

    fn wait_for(&self, what: &str, mut cond: impl FnMut(&[u8]) -> bool) {
        let ok = poll(WAIT, || cond(&self.output()));
        assert!(ok, "timed out waiting for {what}; output tail: {:?}", tail(&self.output()));
    }

    fn signal(&self, sig: i32) {
        // SAFETY: signalling our own child.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, sig) }, 0);
    }

    fn write(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    fn wait_exit(&mut self) -> ExitStatus {
        let mut status = None;
        let ok = poll(WAIT, || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        assert!(ok, "agstew tui did not exit; output tail: {:?}", tail(&self.output()));
        status.unwrap()
    }

    /// Wait until the process is stopped (job-control stop, as a shell would see it).
    fn wait_stopped(&self) {
        let pid = self.child.id() as i32;
        let ok = poll(WAIT, || {
            let mut st = 0;
            // SAFETY: waitpid on our own child; WUNTRACED only reports the stop, it does not reap.
            let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG | libc::WUNTRACED) };
            r == pid && libc::WIFSTOPPED(st)
        });
        assert!(ok, "agstew tui did not stop; output tail: {:?}", tail(&self.output()));
    }
}

impl Drop for PtyTui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn contains(hay: &[u8], needle: &str) -> bool {
    find(hay, needle).is_some()
}

fn find(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle.as_bytes())
}

fn rfind(hay: &[u8], needle: &str) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle.as_bytes())
}

fn tail(out: &[u8]) -> String {
    String::from_utf8_lossy(&out[out.len().saturating_sub(600)..]).into_owned()
}

/// Everything written from `mark` on turns off every mode, and nothing turns mouse reporting or
/// the alternate screen on again afterwards.
fn assert_restored(out: &[u8], mark: usize, how: &str) {
    let after = &out[mark..];
    for (what, seq) in RESTORE {
        assert!(contains(after, seq), "{how}: {what} not restored ({seq:?}); tail: {:?}", tail(out));
    }
    let off = mark + find(after, "\x1b[?1003l").unwrap();
    for on in ["\x1b[?1003h", "\x1b[?1000h", "\x1b[?1049h"] {
        if let Some(last_on) = rfind(out, on) {
            assert!(last_on < off, "{how}: {on:?} written again after the restore");
        }
    }
}

fn detach_restores_every_terminal_mode() {
    let e = E2e::new("term-detach");
    let mut t = PtyTui::start(&e);
    let mark = t.len();
    t.write(b"\x02"); // Ctrl-b
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    let st = t.wait_exit();
    assert_eq!(st.code(), Some(0), "detach exits 0: {st:?}");
    assert_restored(&t.output(), mark, "Ctrl-b q");
    // The daemon is untouched.
    e.ok(&["status"]);
}

fn exits_by_signal(name: &str, sig: i32) {
    let e = E2e::new(&format!("term-{name}"));
    let mut t = PtyTui::start(&e);
    let mark = t.len();
    t.signal(sig);
    let st = t.wait_exit();
    assert_eq!(st.signal(), Some(sig), "{name}: the signal is re-raised after the restore: {st:?}");
    assert_restored(&t.output(), mark, name);
    e.ok(&["status"]);
    let log = std::fs::read_to_string(e.runtime_dir().join("logs/tui.log")).unwrap_or_default();
    assert!(
        log.contains(&format!("terminal restored, exiting on signal {sig}")),
        "{name}: tui.log records the signal exit: {log}"
    );
}

fn sighup_restores_the_terminal_and_exits_by_the_signal() {
    exits_by_signal("SIGHUP", libc::SIGHUP);
}

fn sigterm_restores_the_terminal_and_exits_by_the_signal() {
    exits_by_signal("SIGTERM", libc::SIGTERM);
}

fn sigint_and_sigquit_restore_the_terminal() {
    exits_by_signal("SIGINT", libc::SIGINT);
    exits_by_signal("SIGQUIT", libc::SIGQUIT);
}

fn sigtstp_restores_then_sigcont_reenters() {
    let e = E2e::new("term-tstp");
    let mut t = PtyTui::start(&e);
    let mark = t.len();
    t.signal(libc::SIGTSTP);
    t.wait_stopped();
    // Everything is off while the process is stopped (the shell owns the terminal again).
    t.wait_for("restore before stopping", |o| contains(&o[mark..], "\x1b[?1049l"));
    assert_restored(&t.output(), mark, "SIGTSTP");

    let resumed = t.len();
    t.signal(libc::SIGCONT);
    t.wait_for("modes on again after SIGCONT", |o| {
        let a = &o[resumed..];
        contains(a, "\x1b[?1049h") && contains(a, "\x1b[?1003h") && contains(a, "\x1b[>1u")
    });
    t.wait_for("redrawn after SIGCONT", |o| contains(&o[resumed..], "agstew"));

    // Still interactive: detach restores again.
    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    let st = t.wait_exit();
    assert_eq!(st.code(), Some(0), "detach after resume exits 0: {st:?}");
    assert_restored(&t.output(), mark, "Ctrl-b q after SIGCONT");
}

/// `agstew show` on the real TUI: the terminal is asked for its cell size and name (one query:
/// kitty graphics, `XTVERSION`, DA1, `CSI 16 t`, then `CSI 5 n`; answered here like a terminal
/// would, `replies` before the cell size), the picture goes out once in `proto` inside the
/// overlay, the TUI log says how the protocol was chosen (`why`), and Esc removes the picture
/// (kitty: an explicit delete) by erasing and repainting its rectangle only (no full clear).
fn show_on_a_real_terminal(name: &str, env: &[(&str, &str)], replies: &str, proto: &str, why: &str) {
    let kitty = proto == "kitty";
    let e = E2e::new(name);
    crate::support::write_png(&e.project.join("diagram.png"), 200, 100);
    let mut t = PtyTui::start_with(&e, env);
    let mark = t.len();
    let out = e.ok(&["show", "diagram.png"]);
    assert!(out.contains("diagram.png"), "{out}");
    t.wait_for("cell size query", |o| contains(&o[mark..], "\x1b[16t") && contains(&o[mark..], "\x1b[5n"));
    let o = t.output();
    let q = &o[mark..];
    let at = |n: &str| q.windows(n.len()).position(|w| w == n.as_bytes());
    assert!(at("\x1b[>q").is_some_and(|x| x < at("\x1b[5n").unwrap()), "XTVERSION not asked: {:?}", tail(q));
    t.write(format!("{replies}\x1b[6;20;10t\x1b[0n").as_bytes());
    let image = if kitty { "\x1b_Gq=2,i=" } else { "\x1b]1337;File=" };
    t.wait_for("image sent", |o| contains(&o[mark..], image));
    let tui_log = std::fs::read_to_string(e.home.join(".agstew/logs/tui.log")).unwrap_or_default();
    let line = format!("image protocol {proto} ({why}), cell 10x20 px (CSI 16t)");
    assert!(tui_log.contains(&line), "{line} not in {tui_log}");
    t.wait_for("overlay drawn", |o| {
        contains(&o[mark..], "diagram.png") && contains(&o[mark..], &format!("Esc/q close · {proto}"))
    });
    // Sent once, not on every frame.
    std::thread::sleep(Duration::from_millis(500));
    let o = t.output();
    assert_eq!(o[mark..].windows(image.len()).filter(|w| *w == image.as_bytes()).count(), 1);

    let closed = t.len();
    t.write(b"\x1b");
    // 140x40 screen: the overlay's image area is 110x30 cells at (15, 5); the 200x100 px picture
    // (10x20 px cells) takes 20x5 cells, centered at (60, 17). Each of its rows is erased (ECH)
    // and drawn again; the rest of the screen is only what changed.
    t.wait_for("picture rectangle erased after Esc", |o| {
        (18..23).all(|row| contains(&o[closed..], &format!("\x1b[{row};61H\x1b[20X")))
    });
    if kitty {
        t.wait_for("kitty image deleted", |o| contains(&o[closed..], "\x1b_Ga=d,d=I,i="));
    }
    std::thread::sleep(Duration::from_millis(300));
    let after = &t.output()[closed..];
    assert!(!contains(after, "\x1b[2J"), "screen cleared: {:?}", tail(after));
    assert!(!contains(after, "Esc/q close"), "overlay drawn again: {:?}", tail(after));
    assert!(!contains(after, image), "image sent again: {:?}", tail(after));

    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    assert_eq!(t.wait_exit().code(), Some(0));
    assert_restored(&t.output(), mark, "Ctrl-b q after show");
}

fn show_draws_the_image_with_iterm2_under_wezterm_and_clears_it() {
    show_on_a_real_terminal("term-show-iterm2", &[("TERM_PROGRAM", "WezTerm")], "", "iterm2", "TERM_PROGRAM=WezTerm");
}

fn show_draws_the_image_with_kitty_and_deletes_it() {
    show_on_a_real_terminal(
        "term-show-kitty",
        &[],
        "\x1b_Gi=31;OK\x1b\\\x1bP>|kitty(0.35.2)\x1b\\",
        "kitty",
        "kitty graphics reply, XTVERSION kitty(0.35.2)",
    );
}

/// WezTerm reached over SSH: no `TERM_PROGRAM` in the environment, and WezTerm answers the kitty
/// graphics query, but it does not draw kitty's Unicode placeholders (red boxes instead of the
/// picture). Its `XTVERSION` name picks iTerm2.
fn show_picks_iterm2_when_xtversion_names_wezterm_over_ssh() {
    show_on_a_real_terminal(
        "term-show-wezterm-ssh",
        &[],
        "\x1b_Gi=31;OK\x1b\\\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b[?65;4;6;18;22c",
        "iterm2",
        "XTVERSION WezTerm 20240203-110809-5046fc22",
    );
}

/// A plugin marker in a pane on the real TUI (iTerm2 protocol under WezTerm): with a plugin
/// enabled the TUI asks the terminal for its cell size when it starts, before any synchronized
/// update (WezTerm holds its answers until such an update ends: asked inside one, the query
/// timed out and fell back to 10x20 half blocks). The picture is sent at the real pixel size
/// (Retina cells of 17x34 px), once while it stays in place; when the text scrolls, its old
/// rectangle is erased and repainted (never the whole screen) and, once it has settled, it is sent
/// again at its new place, inside a synchronized update (`?2026h` … `?2026l`).
fn inline_image_is_sent_once_and_repainted_when_it_moves() {
    let e = E2e::new("term-inline-image");
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 120, 60);
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(&e, "demo", crate::tui::DEMO_PLUGIN, &crate::tui::demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    let (_g, s) = e.group_new("pics", None, &["sh"]);
    let marker = e.script(
        "marker.sh",
        r#"printf 'agstew-img\n⟪agstew:img %s rows=%s⟫\n' "$1" "$2"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    let mut t = PtyTui::spawn(&e, &[("TERM_PROGRAM", "WezTerm")]);
    // Asked at startup (before the first frame), outside any synchronized update.
    t.wait_for("cell size query", |o| contains(o, "\x1b[16t") && contains(o, "\x1b[5n"));
    let o = t.output();
    let q = o.windows(5).position(|w| w == b"\x1b[16t").unwrap();
    let opened = o[..q].windows(8).filter(|w| *w == b"\x1b[?2026h").count();
    let closed = o[..q].windows(8).filter(|w| *w == b"\x1b[?2026l").count();
    assert_eq!(opened, closed, "query sent inside a synchronized update");
    t.write(b"\x1b[6;34;17t\x1b[0n");
    t.ready();
    let mark = t.len();
    e.send(&s, &format!("seq 1 60; sh {marker} {} 4", png.display()));
    let image = "\x1b]1337;File=";
    t.wait_for("picture sent", |o| contains(&o[mark..], image));
    // 120x60 px is not scaled up: padded to whole 17x34 px cells (8x2 cells = 136x68 px).
    t.wait_for("picture size", |o| contains(&o[mark..], "width=136px;height=68px"));
    std::thread::sleep(Duration::from_millis(500));
    let count = |o: &[u8]| o.windows(image.len()).filter(|w| *w == image.as_bytes()).count();
    assert_eq!(count(&t.output()[mark..]), 1, "sent again while in place");
    assert!(contains(&t.output()[mark..], "\x1b[?2026h") && contains(&t.output()[mark..], "\x1b[?2026l"));
    assert_eq!(
        t.output().windows(5).filter(|w| *w == b"\x1b[16t").count(),
        1,
        "terminal asked more than once"
    );
    let tui_log = std::fs::read_to_string(e.home.join(".agstew/logs/tui.log")).unwrap_or_default();
    assert!(tui_log.contains("image protocol iterm2 (TERM_PROGRAM=WezTerm), cell 17x34 px (CSI 16t)"), "{tui_log}");
    assert!(tui_log.contains("inline image pic.png in "), "{tui_log}");

    let moved = t.len();
    e.send(&s, "echo one");
    t.wait_for("picture sent again after scrolling", |o| contains(&o[moved..], image));
    std::thread::sleep(Duration::from_millis(500));
    let o = t.output();
    let after = &o[moved..];
    assert!(!contains(after, "\x1b[2J"), "screen cleared on a move");
    assert_eq!(count(after), 1, "sent once at its new place");
    // Its old rectangle (8 cells wide) was erased before.
    let img = find(after, image).unwrap();
    assert!(contains(&after[..img], "X\x1b") && contains(&after[..img], "[8X"), "old rectangle not erased: {:?}", tail(&after[..img]));
    // Sent inside a synchronized update.
    let sync = after[..img].windows(8).rposition(|w| w == b"\x1b[?2026h").expect("inside a synchronized update");
    assert!(!after[sync..img].windows(8).any(|w| w == b"\x1b[?2026l"), "update ended before the picture");
    assert!(after[img..].windows(8).any(|w| w == b"\x1b[?2026l"), "update never ended");

    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    assert_eq!(t.wait_exit().code(), Some(0));
    assert_restored(&t.output(), mark, "Ctrl-b q after inline images");
}

fn count_of(hay: &[u8], needle: &str) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle.as_bytes()).count()
}

/// Bytes written to the terminal with plugin pictures on screen (iTerm2 under WezTerm, two
/// pictures in one pane): nothing at all while the screen is idle; a cell that changes after the
/// pictures (row-major order) costs a few bytes, never the text after it or the pictures again;
/// each picture goes out once, and when the pane scrolls continuously it is held back until it
/// has been still for a moment, then sent once at its new place (no full-screen clear).
fn inline_images_cost_nothing_while_idle_and_are_sent_once_each() {
    let e = E2e::new("term-inline-bytes");
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 120, 60);
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(&e, "demo", crate::tui::DEMO_PLUGIN, &crate::tui::demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    let (_g, s) = e.group_new("pics", None, &["sh"]);
    let marker = e.script(
        "marker.sh",
        r#"printf 'agstew-img\n⟪agstew:img %s rows=%s⟫\n' "$1" "$2"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    let (go, go2, done) = (e.root.join("go"), e.root.join("go2"), e.root.join("done"));
    // Two pictures, then (on `go`) a counter rewriting one cell on the last row, then (on `go2`)
    // 15 lines 50 ms apart: the pictures scroll up for about a second.
    let script = e.script(
        "scene.sh",
        &format!(
            r#"seq 1 60; sh {marker} {png} 4; sh {marker} {png} 4
while [ ! -e {go} ]; do sleep 0.05; done
i=0; while [ "$i" -lt 10 ]; do printf '\r%s' "$i"; i=$((i+1)); sleep 0.1; done
while [ ! -e {go2} ]; do sleep 0.05; done
echo; for i in $(seq 1 15); do echo "line $i"; sleep 0.05; done; echo done-scrolling; touch {done}"#,
            png = png.display(),
            go = go.display(),
            go2 = go2.display(),
            done = done.display(),
        ),
    );
    let mut t = PtyTui::spawn(&e, &[("TERM_PROGRAM", "WezTerm")]);
    t.wait_for("cell size query", |o| contains(o, "\x1b[16t") && contains(o, "\x1b[5n"));
    t.write(b"\x1b[6;34;17t\x1b[0n");
    t.ready();
    let mark = t.len();
    e.send(&s, &format!("sh {script}"));
    let image = "\x1b]1337;File=";
    t.wait_for("both pictures sent", |o| count_of(&o[mark..], image) >= 2);
    // The screen still changes for a while (the task's card turns `IDLE`): wait until it is still.
    let quiet = poll(WAIT, || {
        let n = t.len();
        std::thread::sleep(Duration::from_millis(400));
        t.len() == n
    });
    assert!(quiet, "the TUI never stopped writing: {:?}", tail(&t.output()));

    // 1. Idle: nothing changes on screen, so nothing is written.
    let idle = t.len();
    std::thread::sleep(Duration::from_millis(1000));
    let o = t.output();
    let (idle_bytes, idle_images) = (o.len() - idle, count_of(&o[idle..], image));
    let shown = count_of(&o[mark..], image);
    eprintln!(
        "[bytes] idle 1 s: {idle_bytes} bytes, {idle_images} picture sends; pictures sent until idle: {shown}; idle output: {:?}",
        String::from_utf8_lossy(&o[idle..idle + idle_bytes.min(400)])
    );

    // 2. One cell after both pictures changes 10 times in a second.
    let counting = t.len();
    std::fs::write(&go, "").unwrap();
    std::thread::sleep(Duration::from_millis(1400));
    let o = t.output();
    let (count_bytes, count_images) = (o.len() - counting, count_of(&o[counting..], image));
    eprintln!("[bytes] one changing cell, 1.4 s: {count_bytes} bytes, {count_images} picture sends");

    // 3. The pane scrolls for about a second; then the pictures settle at their new places.
    let scrolling = t.len();
    std::fs::write(&go2, "").unwrap();
    // (Text is not matched in the output: only the cells that changed are written.)
    assert!(poll(WAIT, || done.exists()), "the scene never finished");
    std::thread::sleep(Duration::from_millis(60));
    let done_at = t.len();
    std::thread::sleep(Duration::from_millis(800));
    let o = t.output();
    let during = count_of(&o[scrolling..done_at], image);
    let moved_images = count_of(&o[scrolling..], image);
    let moved_bytes = o.len() - scrolling;
    let clears = count_of(&o[scrolling..], "\x1b[2J");
    eprintln!(
        "[bytes] scrolling ~1 s + settle: {moved_bytes} bytes, {moved_images} picture sends ({during} while scrolling), {clears} screen clears"
    );

    assert_eq!(shown, 2, "each picture sent once");
    assert!(idle_bytes == 0, "idle screen wrote {idle_bytes} bytes: {:?}", tail(&o[idle..idle + idle_bytes]));
    assert_eq!(count_images, 0, "a changing cell re-sent a picture");
    assert!(count_bytes < 1500, "a changing cell cost {count_bytes} bytes");
    assert_eq!(moved_images, 2, "each moved picture is sent once, after it settled");
    assert_eq!(clears, 0, "a moving picture cleared the screen");

    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    assert_eq!(t.wait_exit().code(), Some(0));
    assert_restored(&t.output(), mark, "Ctrl-b q after inline images");
}

/// Where the last picture before `end` was written: the cursor move right before its sequence
/// (1-based row, column).
fn last_picture_at(out: &[u8], end: usize) -> (u16, u16) {
    let image = "\x1b]1337;File=";
    let at = out[..end].windows(image.len()).rposition(|w| w == image.as_bytes()).expect("a picture");
    let before = String::from_utf8_lossy(&out[at.saturating_sub(2000)..at]).into_owned();
    // The last `CSI row;col H` (the payload itself starts with relative moves).
    before
        .split("\x1b[")
        .filter_map(|p| {
            let (r, rest) = p.split_once(';')?;
            let c = rest.strip_suffix('H').or_else(|| rest.split_once('H').map(|(c, _)| c))?;
            Some((r.parse().ok()?, c.parse().ok()?))
        })
        .last()
        .expect("cursor move before the picture")
}

/// Wait until the TUI has written nothing for 400 ms.
fn quiet(t: &PtyTui) {
    let ok = poll(WAIT, || {
        let n = t.len();
        std::thread::sleep(Duration::from_millis(400));
        t.len() == n
    });
    assert!(ok, "the TUI never stopped writing: {:?}", tail(&t.output()));
}

/// The zoom overlay on a real terminal (iTerm2 under WezTerm): a click on an inline picture opens
/// it and sends it once; nothing is written while it is idle; a burst of wheel ticks sends one
/// picture once the zoom settles (not one per tick); `b` (background) sends one; Esc closes it
/// without clearing the screen and the inline picture comes back, sent once.
fn zoom_overlay_sends_one_picture_per_settled_view() {
    let e = E2e::new("term-zoom-overlay");
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 800, 400);
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(&e, "demo", crate::tui::DEMO_PLUGIN, &crate::tui::demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    let (_g, s) = e.group_new("pics", None, &["sh"]);
    let marker = e.script(
        "marker.sh",
        r#"printf 'agstew-img\n⟪agstew:img %s rows=%s⟫\n' "$1" "$2"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    let mut t = PtyTui::spawn(&e, &[("TERM_PROGRAM", "WezTerm")]);
    t.wait_for("cell size query", |o| contains(o, "\x1b[16t") && contains(o, "\x1b[5n"));
    t.write(b"\x1b[6;34;17t\x1b[0n");
    t.ready();
    let mark = t.len();
    e.send(&s, &format!("clear; sh {marker} {} 6", png.display()));
    let image = "\x1b]1337;File=";
    t.wait_for("inline picture sent", |o| count_of(&o[mark..], image) >= 1);
    // The task's card turns IDLE a moment after its output stops (a real change on screen).
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let (row, col) = last_picture_at(&t.output(), t.len());

    // Click (press + release, SGR mouse) on the picture.
    let clicked = t.len();
    t.write(format!("\x1b[<0;{};{}M\x1b[<0;{};{}m", col + 2, row + 1, col + 2, row + 1).as_bytes());
    t.wait_for("overlay picture sent", |o| count_of(&o[clicked..], image) >= 1);
    t.wait_for("overlay drawn", |o| contains(&o[clicked..], "Esc/q close · iterm2"));
    quiet(&t);
    let opened = count_of(&t.output()[clicked..], image);

    let idle = t.len();
    std::thread::sleep(Duration::from_millis(1000));
    let idle_bytes = t.len() - idle;

    // Six wheel ticks at once over the overlay's picture.
    let (orow, ocol) = last_picture_at(&t.output(), t.len());
    let wheel = t.len();
    let ticks: String = (0..6).map(|_| format!("\x1b[<64;{};{}M", ocol + 3, orow + 2)).collect();
    t.write(ticks.as_bytes());
    t.wait_for("zoomed picture sent", |o| count_of(&o[wheel..], image) >= 1);
    quiet(&t);
    let o = t.output();
    let zoom_sends = count_of(&o[wheel..], image);
    let zoom_bytes = o.len() - wheel;
    // "zoom 100%" became "zoom 381%" (1.25^6): only the changed cells are written.
    assert!(contains(&o[wheel..], "381"), "zoom label: {:?}", tail(&o[wheel..]));

    // `b`: next background, one picture.
    let bg = t.len();
    t.write(b"b");
    t.wait_for("picture with a white background", |o| count_of(&o[bg..], image) >= 1);
    quiet(&t);
    let bg_sends = count_of(&t.output()[bg..], image);

    // Esc: closed without a screen clear; the inline picture comes back once.
    let closed = t.len();
    t.write(b"\x1b");
    t.wait_for("inline picture back", |o| count_of(&o[closed..], image) >= 1);
    quiet(&t);
    let o = t.output();
    let after = &o[closed..];
    eprintln!(
        "[bytes] overlay: opened with {opened} send(s); idle 1 s: {idle_bytes} bytes; 6 wheel ticks: {zoom_sends} send(s), {zoom_bytes} bytes; background: {bg_sends} send(s); after Esc: {} send(s), {} clears",
        count_of(after, image),
        count_of(after, "\x1b[2J")
    );
    assert_eq!(opened, 1, "overlay picture sent once");
    assert_eq!(idle_bytes, 0, "idle overlay wrote bytes: {:?}", String::from_utf8_lossy(&o[idle..idle + idle_bytes]));
    assert_eq!(zoom_sends, 1, "one picture for a burst of wheel ticks");
    assert_eq!(bg_sends, 1);
    assert_eq!(count_of(after, image), 1, "inline picture sent once after closing");
    assert_eq!(count_of(after, "\x1b[2J"), 0, "screen cleared on close");
    assert!(!contains(after, "Esc/q close"), "overlay drawn after Esc");
    // (The press focuses the pane like any click, which shows its cursor; the overlay hides it.)
    let shown = rfind(&o[..closed], "\x1b[?25h").unwrap_or(0);
    let hidden = rfind(&o[..closed], "\x1b[?25l").unwrap_or(0);
    assert!(hidden > shown, "pane cursor shown over the overlay: {:?}", String::from_utf8_lossy(&o[shown.saturating_sub(300)..(shown + 300).min(closed)]));

    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    assert_eq!(t.wait_exit().code(), Some(0));
    assert_restored(&t.output(), mark, "Ctrl-b q after the overlay");
}

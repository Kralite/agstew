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
use std::time::{Duration, Instant};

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
        streaming_pane_scrolls_its_picture_in_the_terminal_over_ssh,
        wheel_scroll_moves_the_picture_with_the_terminal_and_back,
        popup_over_a_scrolling_pane_falls_back_and_leaves_a_correct_screen,
        other_terminals_keep_holding_and_sending_moved_pictures,
        wheel_scroll_without_terminal_scrolling_sends_once_soon_after,
        picture_cut_at_the_top_then_scrolled_back_is_whole_again,
        random_scroll_sequences_leave_what_a_full_redraw_draws,
        random_streaming_under_a_fixed_input_box_leaves_what_a_full_redraw_draws,
        fullscreen_agent_picture_cut_under_its_header_stays_after_a_small_scroll,
        random_fullscreen_agent_sessions_keep_pictures_where_the_text_is,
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
    /// When each read from the pty arrived: (length of `out` after it, time).
    reads: Arc<Mutex<Vec<(usize, Instant)>>>,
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
        let reads = Arc::new(Mutex::new(Vec::new()));
        let (sink, mut reader, times) = (out.clone(), master.try_clone().unwrap(), reads.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // EIO once the last slave fd is closed ends the loop.
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut o = sink.lock().unwrap();
                o.extend_from_slice(&buf[..n]);
                times.lock().unwrap().push((o.len(), Instant::now()));
            }
        });
        PtyTui { child, master, out, reads }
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
/// again at its new place, inside a synchronized update (`?2026h` … `?2026l`). That is the path
/// when the terminal does not scroll pictures itself (`AGSTEW_IMAGE_SCROLL=0` here; WezTerm
/// does by default: `streaming_pane_scrolls_its_picture_in_the_terminal_over_ssh`).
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
    let mut t = PtyTui::spawn(&e, &[("TERM_PROGRAM", "WezTerm"), ("AGSTEW_IMAGE_SCROLL", "0")]);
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
    // 120x60 px is not scaled up, and is sent at its own size (it takes 8x2 cells of 17x34 px;
    // the cells' last pixels show the background, as transparent padding did before).
    t.wait_for("picture size", |o| contains(&o[mark..], "width=120px;height=60px"));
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
/// each picture goes out once, and when the pane scrolls continuously the terminal scrolls the
/// pane's rows with the pictures in them (WezTerm: scroll margins), so nothing is sent again and
/// nothing is cleared.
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
    t.wait_for("task idle", |o| screen_of(o).text().iter().any(|l| l.contains("● IDLE")));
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
    let pane = {
        let sc = screen_of(&t.output());
        let p = sc.pictures().into_iter().next().expect("a picture before scrolling");
        pane_rows(&sc, p.x as u16, p.y as u16)
    };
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
    let scrolls = count_of(&o[scrolling..], "\x1b[?69h");
    let paused = pauses(&t, scrolling, pane, STREAM_STILL);
    eprintln!(
        "[bytes] scrolling ~1 s + settle: {moved_bytes} bytes, {moved_images} picture sends ({during} while scrolling), {clears} screen clears, {scrolls} region scrolls; pauses >= {STREAM_STILL:?}: {paused:?}"
    );

    assert_eq!(shown, 2, "each picture sent once");
    assert!(idle_bytes == 0, "idle screen wrote {idle_bytes} bytes: {:?}", tail(&o[idle..idle + idle_bytes]));
    assert_eq!(count_images, 0, "a changing cell re-sent a picture");
    assert!(count_bytes < 1500, "a changing cell cost {count_bytes} bytes");
    // Strict while the lines came at their pace; a pause long enough to settle (a slow machine)
    // lets a moved picture be sent where it is, at most once per pause per picture.
    if paused.is_empty() {
        assert_eq!(moved_images, 0, "a picture the terminal scrolled is sent again");
    } else {
        assert!(moved_images <= 2 * paused.len(), "{moved_images} picture sends with {} pauses: {paused:?}", paused.len());
    }
    assert!(scrolls >= 5, "the terminal scrolled the pane only {scrolls} times");
    assert_margins_reset(&o, "two pictures");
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

/// A pause in pane output at least this long lets a moved picture settle and be sent where it
/// is (`inline::decoration::SETTLE`, 120 ms, for streamed output), a little less for slack.
const STREAM_STILL: Duration = Duration::from_millis(100);
/// The same after the user's wheel (`inline::decoration::USER_SETTLE`, 55 ms).
const WHEEL_STILL: Duration = Duration::from_millis(45);

/// The pauses of at least `min` in what the TUI wrote from `from` until the rows `[top, bottom)`
/// first showed the text they show now: the times a picture moving with that text could settle
/// on the way (by design it is then sent where it is). A send counted against such a pause
/// happens on a machine too slow to keep the scene's pace (a shell loop with `sleep 0.05`
/// printing a line every 250 ms, the TUI drawing every 250 ms on a loaded CI runner); with no
/// such pause the scene ran at its pace and the strict expectation holds.
fn pauses(t: &PtyTui, from: usize, (top, bottom): (u16, u16), min: Duration) -> Vec<Duration> {
    let o = t.output();
    let rows = |sc: &crate::support::vt::Screen| sc.text()[top as usize..bottom as usize].to_vec();
    let last = rows(&screen_of(&o));
    let mut sc = screen_of(&o[..from]);
    let mut end = from;
    while rows(&sc) != last {
        let Some(i) = find(&o[end..], "\x1b[?2026l") else {
            end = o.len();
            break;
        };
        sc.feed(&o[end..end + i + 8]);
        end += i + 8;
    }
    // The reads after `from`, up to the one that brought the end of that frame.
    let all = t.reads.lock().unwrap();
    let upto = all.iter().position(|(n, _)| *n >= end).map_or(all.len(), |i| i + 1);
    let reads: Vec<Instant> = all[..upto].iter().filter(|(n, _)| *n > from).map(|r| r.1).collect();
    reads.windows(2).map(|w| w[1] - w[0]).filter(|d| *d >= min).collect()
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

// ---------------------------------------------------------------------------------------------
// Terminal-side scrolling of pictures (`crate::scroll_region` in agstew-tui).

/// A WezTerm reply to the startup query, over SSH (no `TERM_PROGRAM`): its `XTVERSION` name and
/// Retina cells of 17x34 px, then the end marker.
const WEZTERM_SSH_REPLY: &str = "\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\\x1b[6;34;17t\x1b[0n";
/// The end of every scroll-region sequence: margins back to the 140-column screen while `DECLRMM`
/// is on, `DECLRMM` off, top/bottom margins reset, cursor restored.
const MARGINS_RESET: &str = "\x1b[1;140s\x1b[?69l\x1b[r\x1b8";
const IMAGE: &str = "\x1b]1337;File=";

/// A TUI on a pty with the demo plugin enabled and a `sh` pane, its startup query answered with
/// `reply`; returns the pane's task and the marker script (`sh marker.sh <png> <rows>`).
fn picture_tui(e: &E2e, env: &[(&str, &str)], reply: &str, png_h: u32) -> (PtyTui, String, std::path::PathBuf, String) {
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 120, png_h);
    let log = e.root.join("transform.log");
    let dir = crate::support::write_plugin(e, "demo", crate::tui::DEMO_PLUGIN, &crate::tui::demo_helper(&png, &log));
    e.ok(&["plugin", "install", dir.to_str().unwrap(), "--enable"]);
    let (_g, s) = e.group_new("pics", None, &["sh"]);
    let marker = e.script(
        "marker.sh",
        r#"printf 'agstew-img\n⟪agstew:img %s rows=%s⟫\n' "$1" "$2"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo after"#,
    );
    let mut t = PtyTui::spawn(e, env);
    t.wait_for("cell size query", |o| contains(o, "\x1b[16t") && contains(o, "\x1b[5n"));
    t.write(reply.as_bytes());
    t.ready();
    (t, s, png, marker)
}

/// The terminal model after everything the TUI wrote.
fn screen_of(out: &[u8]) -> crate::support::vt::Screen {
    let mut sc = crate::support::vt::Screen::new(140, 40, (17, 34));
    sc.feed(out);
    sc
}

/// Every scroll-region sequence in `out` ends with the margins and `DECLRMM` reset, before the
/// next one starts and before its synchronized update ends.
fn assert_margins_reset(out: &[u8], what: &str) {
    let mut at = 0;
    let mut n = 0;
    while let Some(i) = find(&out[at..], "\x1b[?69h") {
        let start = at + i;
        let rest = &out[start..];
        let reset = find(rest, MARGINS_RESET).unwrap_or_else(|| panic!("{what}: margins never reset after a scroll: {:?}", tail(rest)));
        if let Some(next) = find(&rest[6..], "\x1b[?69h") {
            assert!(reset < next + 6, "{what}: a second scroll before the reset");
        }
        let end = find(rest, "\x1b[?2026l").unwrap_or_else(|| panic!("{what}: scroll outside a synchronized update"));
        assert!(reset < end, "{what}: synchronized update ended with margins set");
        at = start + reset + MARGINS_RESET.len();
        n += 1;
    }
    assert_eq!(count_of(out, MARGINS_RESET), count_of(out, "\x1b[?69h"), "{what}: every DECLRMM on is turned off ({n} scrolls)");
}

/// The screen as the TUI drew it step by step matches a full redraw of the same state (the TUI
/// suspended and resumed: everything cleared and drawn again): the same text in every cell no
/// picture covers, and every picture of the full redraw at the same place, whole and untorn.
/// What is left of a picture scrolled partly out of a pane exists only step by step (a full
/// redraw shows the text under it). Returns the step-by-step screen.
fn assert_screen_matches_a_full_redraw(t: &PtyTui, what: &str) -> crate::support::vt::Screen {
    // The task's card turns from RUN to IDLE a moment after its output stops.
    let idle = poll(WAIT, || !screen_of(&t.output()).text().iter().any(|l| l.contains("▶ RUN")));
    assert!(idle, "{what}: the task never turned idle");
    quiet(t);
    let a = screen_of(&t.output());
    let mark = t.len();
    t.signal(libc::SIGTSTP);
    t.wait_stopped();
    t.signal(libc::SIGCONT);
    t.wait_for("redrawn after SIGCONT", |o| contains(&o[mark..], "\x1b[?1049h") && contains(&o[mark..], "agstew"));
    quiet(t);
    let b = screen_of(&t.output());
    let (ta, tb) = (a.text(), b.text());
    for y in 0..40u16 {
        for x in 0..140u16 {
            let (ca, cb) = (a.cell(x, y), b.cell(x, y));
            match (ca.img, cb.img) {
                (None, None) => assert_eq!(
                    ca.ch, cb.ch,
                    "{what}: stale cell at ({x},{y}): step by step {:?} vs full redraw {:?}\nrow step by step: {:?}\nrow full redraw:  {:?}",
                    ca.ch, cb.ch, ta[y as usize], tb[y as usize]
                ),
                (None, Some(_)) => panic!("{what}: picture missing at ({x},{y}); row: {:?}", ta[y as usize]),
                _ => {}
            }
        }
    }
    let (pa, pb) = (a.pictures(), b.pictures());
    for p in &pa {
        assert!(p.consistent, "{what}: torn picture {p:?}");
        let whole = p.cells == p.cols as usize * p.rows as usize;
        assert!(!whole || pb.contains(p), "{what}: picture {p:?} not where a full redraw puts it: {pb:?}");
    }
    for p in &pb {
        assert!(pa.contains(p), "{what}: picture {p:?} of the full redraw not shown step by step: {pa:?}");
    }
    a
}

/// An agent streaming 20 lines under a picture, WezTerm over SSH (identified by `XTVERSION`):
/// the terminal scrolls the pane's rows with the picture in them (scroll margins), the picture
/// is never sent again and never blanked, the margins are reset after each scroll, and the
/// screen ends up exactly as a full redraw draws it. The same scene with
/// `AGSTEW_IMAGE_SCROLL=0` (the hold-and-send path) is measured for comparison.
fn streaming_pane_scrolls_its_picture_in_the_terminal_over_ssh() {
    let mut results = Vec::new();
    for (label, env) in [("scroll regions", vec![]), ("AGSTEW_IMAGE_SCROLL=0", vec![("AGSTEW_IMAGE_SCROLL", "0")])] {
        let e = E2e::new(if env.is_empty() { "term-scroll-stream" } else { "term-scroll-stream-off" });
        let (mut t, s, png, marker) = picture_tui(&e, &env, WEZTERM_SSH_REPLY, 60);
        let tui_log = std::fs::read_to_string(e.home.join(".agstew/logs/tui.log")).unwrap_or_default();
        let expect = if env.is_empty() {
            "picture scrolling by the terminal on (XTVERSION WezTerm 20240203-110809-5046fc22)"
        } else {
            "picture scrolling by the terminal off (AGSTEW_IMAGE_SCROLL=0)"
        };
        assert!(tui_log.contains(expect), "{label}: {expect} not in {tui_log}");
        let go = e.root.join("go");
        let done = e.root.join("done");
        let scene = e.script(
            "scene.sh",
            &format!(
                "clear; seq 1 12; sh {marker} {png} 4; seq 1 3\nwhile [ ! -e {go} ]; do sleep 0.05; done\nfor i in $(seq 1 20); do echo \"streamed line $i\"; sleep 0.05; done; touch {done}",
                marker = marker,
                png = png.display(),
                go = go.display(),
                done = done.display()
            ),
        );
        let mark = t.len();
        e.send(&s, &format!("sh {scene}"));
        t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
        t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
        quiet(&t);
        let streaming = t.len();
        let pane = {
            let sc = screen_of(&t.output());
            let p = sc.pictures().into_iter().next().expect("a picture before streaming");
            pane_rows(&sc, p.x as u16, p.y as u16)
        };
        std::fs::write(&go, "").unwrap();
        assert!(poll(WAIT, || done.exists()), "the scene never finished");
        quiet(&t);
        let o = t.output();
        let (bytes, sends, scrolls) = (o.len() - streaming, count_of(&o[streaming..], IMAGE), count_of(&o[streaming..], "\x1b[?69h"));
        let paused = pauses(&t, streaming, pane, STREAM_STILL);
        eprintln!(
            "[bytes] {label}: 20 streamed lines under a picture: {bytes} bytes, {sends} picture sends, {scrolls} region scrolls; pauses >= {STREAM_STILL:?}: {paused:?}"
        );
        results.push((bytes, sends, scrolls));
        assert_margins_reset(&o, label);
        if env.is_empty() && !paused.is_empty() {
            // A machine too slow for the scene's pace: the picture settled during a pause and was
            // sent where it was (by design), at most once per pause; frames stay consistent.
            assert!(sends <= paused.len(), "{sends} picture sends with {} pauses: {paused:?}", paused.len());
            let mut sc = screen_of(&o[..streaming]);
            let mut at = streaming;
            while let Some(end) = find(&o[at..], "\x1b[?2026l") {
                sc.feed(&o[at..at + end + 8]);
                at += end + 8;
                assert!(sc.pictures().iter().all(|p| p.consistent), "torn picture: {:?}", sc.pictures());
            }
        } else if env.is_empty() {
            assert_eq!(sends, 0, "picture sent again while the pane streamed");
            assert!(scrolls >= 3, "the terminal scrolled the region only {scrolls} times");
            assert!(contains(&o[streaming..], "S\x1b[1;140s"), "scrolled up (SU)");
            // Frame by frame (each synchronized update), the picture moves up with the text and is
            // cut at the pane's top row by row: never blanked, never back whole, seen clipped.
            let mut sc = screen_of(&o[..streaming]);
            let cells = |sc: &crate::support::vt::Screen| sc.pictures().iter().map(|p| p.cells).sum::<usize>();
            let (full, mut last, mut clipped) = (cells(&sc), cells(&sc), false);
            assert!(full > 0, "no picture before streaming");
            let mut at = streaming;
            while let Some(end) = find(&o[at..], "\x1b[?2026l") {
                sc.feed(&o[at..at + end + 8]);
                at += end + 8;
                let now = cells(&sc);
                assert!(now <= last, "picture grew back (sent again?): {last} -> {now}");
                assert!(!(last >= 16 && now == 0), "picture blanked while on screen ({last} cells -> 0)");
                assert!(sc.pictures().iter().all(|p| p.consistent), "torn picture: {:?}", sc.pictures());
                clipped |= now > 0 && now < full;
                last = now;
            }
            assert!(clipped, "never seen clipped at the pane's top");
        } else {
            assert_eq!(scrolls, 0, "scroll margins used although turned off");
            assert!(sends >= 1, "the moved picture is sent again once it settled");
        }
        let a = assert_screen_matches_a_full_redraw(&t, label);
        assert!(a.text().iter().any(|l| l.contains("streamed line 20")), "{:?}", a.text());
        let mark = t.len();
        t.write(b"\x02");
        std::thread::sleep(Duration::from_millis(200));
        t.write(b"q");
        assert_eq!(t.wait_exit().code(), Some(0));
        assert_restored(&t.output(), mark, label);
        assert!(contains(&t.output()[mark..], "\x1b[?69l\x1b[r"), "restore resets the margins");
    }
    eprintln!("[bytes] streaming: scroll regions {:?} vs hold-and-send {:?} (bytes, sends, scrolls)", results[0], results[1]);
}

/// Wheel scrolls over a pane with a picture (the pane's scrollback): the terminal moves the
/// picture down and back up with the text (SD, SU), nothing is sent; scrolled until it is partly
/// out of the pane's bottom, what is left stays (clipped); back up, it is whole again: sent once
/// (the rows that left the pane are gone in the terminal). The screen matches a full redraw
/// after each step.
fn wheel_scroll_moves_the_picture_with_the_terminal_and_back() {
    let e = E2e::new("term-scroll-wheel");
    let (mut t, s, png, marker) = picture_tui(&e, &[("TERM_PROGRAM", "WezTerm")], "\x1b[6;34;17t\x1b[0n", 130);
    let mark = t.len();
    // A 4-row picture 17 rows above the pane's bottom (5 lines of scrollback per wheel tick).
    e.send(&s, &format!("seq 1 80; sh {marker} {} 4; seq 1 9", png.display()));
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let (row, col) = last_picture_at(&t.output(), t.len());
    let wheel = |t: &mut PtyTui, up: bool, ticks: usize| {
        let b = if up { 64 } else { 65 };
        for _ in 0..ticks {
            t.write(format!("\x1b[<{b};{};{}M", col + 2, row).as_bytes());
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    let pic = |sc: &crate::support::vt::Screen| sc.pictures().into_iter().next().expect("a picture on screen");
    let start = pic(&screen_of(&t.output()));

    // One tick up (5 lines of scrollback): the picture moves down 5 rows, whole.
    let step = t.len();
    wheel(&mut t, true, 1);
    quiet(&t);
    let o = t.output();
    eprintln!("[bytes] wheel up 1 tick: {} bytes, {} picture sends, {} region scrolls", o.len() - step, count_of(&o[step..], IMAGE), count_of(&o[step..], "\x1b[?69h"));
    let a = assert_screen_matches_a_full_redraw(&t, "wheel up");
    let o = t.output();
    let p = pic(&a);
    assert_eq!((p.x, p.y), (start.x, start.y + 5), "moved down with the text: {p:?}");
    assert!(contains(&o[step..], "\x1b[5T"), "scrolled down (SD 5) in the terminal");
    // (The suspend/resume of the check above sends it once: count only before it.)
    let sigtstp = rfind(&o, "\x1b[?1049l").unwrap();
    assert_eq!(count_of(&o[step..sigtstp], IMAGE), 0, "sent again on a wheel scroll");

    // Back down: moved up 5 rows by the terminal, nothing sent.
    let step = t.len();
    wheel(&mut t, false, 1);
    quiet(&t);
    let o = t.output();
    assert!(contains(&o[step..], "\x1b[5S"), "scrolled up (SU 5) in the terminal");
    assert_eq!(count_of(&o[step..], IMAGE), 0, "sent again on a wheel scroll back");
    let p = pic(&screen_of(&o));
    assert_eq!((p.x, p.y), (start.x, start.y));

    // Up until the picture is partly out of the pane's bottom: what is left stays, clipped.
    let step = t.len();
    let mut ticks = 0;
    let clipped = loop {
        wheel(&mut t, true, 1);
        ticks += 1;
        quiet(&t);
        let sc = screen_of(&t.output());
        if let Some(p) = sc.pictures().into_iter().next().filter(|p| p.cells < p.cols as usize * p.rows as usize) {
            break p;
        }
        assert!(ticks < 5, "the picture never reached the pane's bottom: {:?}", sc.pictures());
    };
    let o = t.output();
    assert!(clipped.consistent && clipped.cells > 0, "{clipped:?}");
    assert_eq!(count_of(&o[step..], IMAGE), 0, "sent while scrolling out");
    assert_margins_reset(&o, "wheel");
    // Back the same number of ticks: whole again, sent once, at its first place.
    let back = t.len();
    wheel(&mut t, false, ticks);
    quiet(&t);
    let o = t.output();
    let sends = count_of(&o[back..], IMAGE);
    eprintln!("[bytes] scrolled partly out ({ticks} ticks) and back: {} bytes, {sends} picture send(s)", o.len() - back);
    assert_eq!(sends, 1, "a picture whole again is sent once");
    let a = assert_screen_matches_a_full_redraw(&t, "scrolled back");
    let p = pic(&a);
    assert_eq!((p.x, p.y, p.cells), (start.x, start.y, start.cols as usize * start.rows as usize), "whole again: {p:?}");
    assert_margins_reset(&t.output(), "wheel");

    // Far back: more than one screen (12 ticks, 60 lines), then past the end of the scrollback
    // (30 ticks, 150 lines; the offset once overflowed in vt100 past the screen's height), each
    // tick 30 ms apart (some land in the same frame); the picture leaves the pane entirely.
    let far = t.len();
    let pane_rows = {
        let sc = screen_of(&t.output());
        let (top, bottom) = pane_rows(&sc, start.x as u16, start.y as u16);
        (bottom - top) as usize
    };
    wheel(&mut t, true, 12);
    quiet(&t);
    let sc = screen_of(&t.output());
    assert!(60 > pane_rows && sc.text().iter().any(|l| l.contains("[↑60]")), "60 lines back ({pane_rows}-row pane): {:?}", sc.text());
    assert!(sc.pictures().is_empty(), "the picture left the pane: {:?}", sc.pictures());
    wheel(&mut t, true, 30);
    quiet(&t);
    let sc = screen_of(&t.output());
    let back = sc.text().iter().find_map(|l| l.split("[↑").nth(1).and_then(|r| r.split(']').next()).and_then(|n| n.parse::<usize>().ok()));
    assert!(back.is_some_and(|n| n > 60 && n < 60 + 150), "stopped at the scrollback's end: {back:?}");
    // Back to the live screen, the same way: the picture whole at its first place, sent once.
    wheel(&mut t, false, 42);
    quiet(&t);
    let o = t.output();
    let sends = count_of(&o[far..], IMAGE);
    eprintln!("[bytes] {back:?} lines back and to the live screen: {} bytes, {sends} picture send(s)", o.len() - far);
    assert_eq!(sends, 1, "sent once when it came back whole");
    let a = assert_screen_matches_a_full_redraw(&t, "far back and back");
    let p = pic(&a);
    assert_eq!((p.x, p.y, p.cells), (start.x, start.y, start.cols as usize * start.rows as usize), "whole again: {p:?}");
    assert!(!a.text().iter().any(|l| l.contains("[↑")), "back on the live screen");
    assert_margins_reset(&t.output(), "wheel far");
}

/// A context menu over a pane that streams under a picture: nothing over the region may move
/// with it, so the terminal is not scrolled (hold-and-send instead); after the menu closes the
/// screen is exactly what a full redraw draws.
fn popup_over_a_scrolling_pane_falls_back_and_leaves_a_correct_screen() {
    let e = E2e::new("term-scroll-popup");
    let (mut t, s, png, marker) = picture_tui(&e, &[("TERM_PROGRAM", "WezTerm")], "\x1b[6;34;17t\x1b[0n", 60);
    let (go, done) = (e.root.join("go"), e.root.join("done"));
    let scene = e.script(
        "scene.sh",
        &format!(
            "clear; seq 1 12; sh {marker} {png} 4; seq 1 3\nwhile [ ! -e {go} ]; do sleep 0.05; done\nfor i in $(seq 1 10); do echo \"streamed line $i\"; sleep 0.05; done; touch {done}",
            marker = marker,
            png = png.display(),
            go = go.display(),
            done = done.display()
        ),
    );
    let mark = t.len();
    e.send(&s, &format!("sh {scene}"));
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let (row, col) = last_picture_at(&t.output(), t.len());
    // Right-click on the pane, below the picture: its context menu opens over the pane.
    let menu = t.len();
    t.write(format!("\x1b[<2;{};{}M\x1b[<2;{};{}m", col + 3, row + 3, col + 3, row + 3).as_bytes());
    quiet(&t);
    assert!(t.len() > menu, "no context menu drawn");
    let streaming = t.len();
    std::fs::write(&go, "").unwrap();
    assert!(poll(WAIT, || done.exists()), "the scene never finished");
    quiet(&t);
    let o = t.output();
    assert_eq!(count_of(&o[streaming..], "\x1b[?69h"), 0, "terminal scrolled under a popup");
    // Close the menu: the picture comes back (sent once) and the screen is right.
    let closed = t.len();
    t.write(b"\x1b");
    quiet(&t);
    let o = t.output();
    assert!(count_of(&o[closed..], IMAGE) <= 1);
    let a = assert_screen_matches_a_full_redraw(&t, "after a popup");
    assert!(a.text().iter().any(|l| l.contains("streamed line 10")));
    assert_margins_reset(&t.output(), "popup");
}

/// A terminal not known to move pictures with scrolled text (iTerm2 protocol, `TERM_PROGRAM`
/// iTerm.app): never scroll margins; a moved picture is held back and sent again (the path
/// before scroll regions), and the TUI log says why.
fn other_terminals_keep_holding_and_sending_moved_pictures() {
    let e = E2e::new("term-scroll-iterm");
    let (mut t, s, png, marker) = picture_tui(&e, &[("TERM_PROGRAM", "iTerm.app")], "\x1b[6;34;17t\x1b[0n", 60);
    let tui_log = std::fs::read_to_string(e.home.join(".agstew/logs/tui.log")).unwrap_or_default();
    assert!(tui_log.contains("image protocol iterm2 (TERM_PROGRAM=iTerm.app)"), "{tui_log}");
    assert!(tui_log.contains("picture scrolling by the terminal off (iTerm.app not known to move pictures with scrolled text)"), "{tui_log}");
    let mark = t.len();
    e.send(&s, &format!("clear; seq 1 12; sh {marker} {} 4; seq 1 3", png.display()));
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let moved = t.len();
    let pane = {
        let sc = screen_of(&t.output());
        let p = sc.pictures().into_iter().next().expect("a picture before streaming");
        pane_rows(&sc, p.x as u16, p.y as u16)
    };
    e.send(&s, "for i in $(seq 1 8); do echo \"streamed line $i\"; sleep 0.05; done");
    t.wait_for("picture sent again after it settled", |o| contains(&o[moved..], IMAGE));
    quiet(&t);
    let o = t.output();
    assert_eq!(count_of(&o, "\x1b[?69h"), 0, "scroll margins used on an unknown terminal");
    // Once it settled; a pause long enough to settle while the lines came (a slow machine) lets
    // it be sent at that place too, at most once per pause.
    let (sends, paused) = (count_of(&o[moved..], IMAGE), pauses(&t, moved, pane, STREAM_STILL));
    eprintln!("[bytes] iTerm.app: 8 streamed lines: {sends} picture sends; pauses >= {STREAM_STILL:?}: {paused:?}");
    if paused.is_empty() {
        assert_eq!(sends, 1, "sent once after it settled");
    } else {
        assert!((1..=1 + paused.len()).contains(&sends), "{sends} picture sends with {} pauses: {paused:?}", paused.len());
    }
    assert_screen_matches_a_full_redraw(&t, "iTerm.app");
    let mark = t.len();
    t.write(b"\x02");
    std::thread::sleep(Duration::from_millis(200));
    t.write(b"q");
    assert_eq!(t.wait_exit().code(), Some(0));
    assert_restored(&t.output(), mark, "iTerm.app");
}

/// Without terminal-side scrolling (`AGSTEW_IMAGE_SCROLL=0`), a picture a wheel tick moved is
/// held back and sent once, soon after the last wheel event (`USER_SETTLE`, 55 ms, instead of the
/// 120 ms kept for streamed output). The delay is printed; the bound asserted is loose (a loaded
/// machine), the exact rule is unit-tested in `decoration.rs`.
fn wheel_scroll_without_terminal_scrolling_sends_once_soon_after() {
    let e = E2e::new("term-wheel-settle");
    let (mut t, s, png, marker) =
        picture_tui(&e, &[("TERM_PROGRAM", "WezTerm"), ("AGSTEW_IMAGE_SCROLL", "0")], "\x1b[6;34;17t\x1b[0n", 60);
    let mark = t.len();
    e.send(&s, &format!("seq 1 80; sh {marker} {} 4; seq 1 9", png.display()));
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let (row, col) = last_picture_at(&t.output(), t.len());
    let step = t.len();
    let at = std::time::Instant::now();
    t.write(format!("\x1b[<64;{};{}M", col + 2, row).as_bytes());
    t.wait_for("picture sent again", |o| contains(&o[step..], IMAGE));
    let delay = at.elapsed();
    quiet(&t);
    let o = t.output();
    eprintln!("[timing] wheel tick to picture sent again (AGSTEW_IMAGE_SCROLL=0): {} ms", delay.as_millis());
    assert_eq!(count_of(&o[step..], IMAGE), 1, "sent once after the wheel scroll");
    assert_eq!(count_of(&o, "\x1b[?69h"), 0);
    assert!(delay < Duration::from_millis(1000), "sent {} ms after the wheel event", delay.as_millis());
}

/// The text of `n` cells from `(x, y)` (a wide glyph is one char).
fn text_at(sc: &crate::support::vt::Screen, x: u16, y: u16, n: u16) -> String {
    (x..(x + n).min(sc.w)).map(|x| sc.cell(x, y).ch.clone()).collect()
}

/// The rows `[top, bottom)` inside the pane whose left border is the column left of `x`, seen
/// from its row `y`.
fn pane_rows(sc: &crate::support::vt::Screen, x: u16, y: u16) -> (u16, u16) {
    let border = |r: u16| sc.cell(x - 1, r).ch == "│";
    let mut top = y;
    while top > 0 && border(top - 1) {
        top -= 1;
    }
    let mut bottom = y + 1;
    while bottom < sc.h && border(bottom) {
        bottom += 1;
    }
    (top, bottom)
}

/// Where a marker block's `after` line is, in rows below its picture's top row (taken from a
/// whole picture).
fn after_offset(sc: &crate::support::vt::Screen, p: &crate::support::vt::Picture) -> i32 {
    let row = (p.y.max(0) as u16..sc.h).find(|&y| text_at(sc, p.x as u16, y, 5) == "after").expect("the block's after line");
    row as i32 - p.y
}

/// A picture of a test scene: its id in the terminal model, its size, and where its block's
/// last line (`trailer`, e.g. `after A`) is, in rows below the picture's top row.
#[derive(Debug, Clone)]
struct Block {
    pic: u64,
    rows: u16,
    after: i32,
    trailer: String,
    /// Its label row is the plugin's `hide_above` (covered, and the picture drawn from it):
    /// with the label out of view the picture is laid out from the marker row, one row lower.
    hidden_label: bool,
}

/// A marker block script: `sh block.sh <png> <rows> <trailer> [<label>]` prints the label row
/// (`agstew-img`, the demo plugin's `hide_above`, when not given; Claude Code shows the fence's
/// language as `● agstew-img`, which is not hidden), the marker, `rows` blank placeholder rows and
/// the trailer line.
fn block_script(e: &E2e) -> String {
    e.script(
        "block.sh",
        r#"printf '%s\n⟪agstew:img %s rows=%s⟫\n' "${4:-agstew-img}" "$1" "$2"; i=0; while [ "$i" -lt "$2" ]; do echo; i=$((i+1)); done; echo "$3""#,
    )
}

/// Every picture in the pane area (`x`, rows `[top, bottom)`) is where the text says it is and
/// shows every row of it inside the area: untorn, its block's trailer line `after` rows below
/// its top row (when that row is in the area), and clipped only by the area's edges (a remnant
/// of a picture the terminal scrolled partly out may show, but never at the wrong rows nor with
/// a gap where the picture's rows are in view). With `settled`, every block wholly in the area
/// also shows its picture, whole, at its place.
fn assert_pictures_follow_the_text(sc: &crate::support::vt::Screen, area: (u16, u16, u16), blocks: &[Block], settled: bool, what: &str) {
    assert_pictures_follow_the_text_or_smaller(sc, area, blocks, settled, None, what)
}

/// [`assert_pictures_follow_the_text`]; `smaller_at`: a block whose placeholder rows run under
/// a fixed box has its picture laid out over the rows above it (smaller, another id): one at
/// that top row is fine.
fn assert_pictures_follow_the_text_or_smaller(
    sc: &crate::support::vt::Screen,
    area: (u16, u16, u16),
    blocks: &[Block],
    settled: bool,
    smaller_at: Option<i32>,
    what: &str,
) {
    let (x, top, bottom) = area;
    let screen = || sc.text().join("\n");
    let pictures = sc.pictures();
    for p in pictures.iter().filter(|p| p.x == x as i32) {
        if !blocks.iter().any(|b| b.pic == p.pic) && smaller_at == Some(p.y) {
            assert!(p.consistent && p.whole(), "{what}: torn picture {p:?}");
            continue;
        }
        assert!(p.consistent, "{what}: torn picture {p:?}");
        let b = blocks.iter().find(|b| b.pic == p.pic).unwrap_or_else(|| panic!("{what}: unknown picture {p:?}"));
        let want = (p.y.max(top as i32) as u16, (p.y + p.rows as i32).min(bottom as i32) as u16);
        assert_eq!(p.shown, want, "{what}: picture {p:?} shows rows {:?}, its rows in view are {want:?}\n{}", p.shown, screen());
        let trailer_at = |a: i32| text_at(sc, x, a as u16, b.trailer.chars().count() as u16) == b.trailer;
        let a = p.y + b.after;
        let in_area = |a: i32| (top as i32..bottom as i32).contains(&a);
        let ok = !in_area(a) || trailer_at(a) || (b.hidden_label && in_area(a - 1) && trailer_at(a - 1));
        assert!(ok, "{what}: picture {p:?} is not where its text is (row {a} should be {:?})\n{}", b.trailer, screen());
    }
    if !settled {
        return;
    }
    for b in blocks {
        for y in top..bottom {
            // Laid out from the label row, or from the marker row when the label is out of view.
            let mut ptop = y as i32 - b.after;
            if b.hidden_label && ptop == top as i32 - 1 {
                ptop += 1;
            }
            if text_at(sc, x, y, b.trailer.chars().count() as u16) != b.trailer || ptop < top as i32 {
                continue;
            }
            let p = pictures.iter().find(|p| p.pic == b.pic && p.y == ptop);
            assert!(
                p.is_some_and(|p| p.whole() && p.rows == b.rows),
                "{what}: the block of {:?} is in view (picture rows {ptop}..), its picture is not shown whole there: {pictures:?}\n{}",
                b.trailer,
                screen()
            );
        }
    }
}

/// The screen of the user's report (WezTerm, iTerm2, a 12-row picture): output pushes the
/// picture partly out of the pane's top (the terminal keeps its lower rows), then the wheel
/// scrolls back up a little at a time. The rows under what was left of it did not change on the
/// first tick (all placeholder rows), so it was taken as still and kept where it was; the next
/// tick scrolled it down from there: the picture's lower rows showed at the top of its area, the
/// rest blank, and it was never sent whole again. Now it must end up whole, at its place, the
/// same as a full redraw.
fn picture_cut_at_the_top_then_scrolled_back_is_whole_again() {
    let e = E2e::new("term-scroll-cut-back");
    let (mut t, s, png, _) = picture_tui(&e, &[("TERM_PROGRAM", "WezTerm")], "\x1b[6;34;17t\x1b[0n", 400);
    let block = block_script(&e);
    let steps = e.root.join("steps");
    std::fs::create_dir_all(&steps).unwrap();
    // The block as Claude Code shows it: `● agstew-img` (not hidden), the marker, 12 rows.
    let scene = e.script(
        "scene.sh",
        &format!(
            "clear; sh {block} {png} 12 after '● agstew-img'\ni=0; while :; do while [ ! -e {steps}/$i ]; do sleep 0.02; done; echo \"streamed line $i\"; i=$((i+1)); done",
            png = png.display(),
            steps = steps.display()
        ),
    );
    let mark = t.len();
    e.send(&s, &format!("sh {scene}"));
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    t.wait_for("task idle", |o| contains(&o[mark..], "IDLE"));
    quiet(&t);
    let sc = screen_of(&t.output());
    let start = sc.pictures().into_iter().next().expect("the picture");
    assert!(start.whole() && start.rows == 12, "{start:?}");
    let after = after_offset(&sc, &start);
    let blocks = [Block { pic: start.pic, rows: 12, after, trailer: "after".into(), hidden_label: false }];
    let (top, bottom) = pane_rows(&sc, start.x as u16, start.y as u16);
    let area = (start.x as u16, top, bottom);
    // Stream one line at a time until 7 of its 12 rows have left the pane's top.
    let mut i = 0;
    let cut = loop {
        std::fs::write(steps.join(i.to_string()), "").unwrap();
        let line = format!("streamed line {i}");
        t.wait_for(&line, |o| screen_of(o).text().iter().any(|l| l.contains(&line)));
        i += 1;
        let sc = screen_of(&t.output());
        if let Some(p) = sc.pictures().into_iter().next().filter(|p| p.y <= top as i32 - 7) {
            break p;
        }
        assert!(i < 80, "the picture never left the pane's top: {:?}\n{}", sc.pictures(), sc.text().join("\n"));
    };
    quiet(&t);
    let sc = screen_of(&t.output());
    assert_eq!(cut.y, top as i32 - 7, "{cut:?}");
    assert_pictures_follow_the_text(&sc, area, &blocks, true, "cut at the top");
    // Wheel up (into the scrollback) one tick at a time, waiting for each.
    let (x, y) = (start.x as u16 + 3, top + 6);
    for tick in 0..3 {
        t.write(format!("\x1b[<64;{};{}M", x + 1, y + 1).as_bytes());
        quiet(&t);
        assert_pictures_follow_the_text(&screen_of(&t.output()), area, &blocks, true, &format!("wheel tick {}", tick + 1));
    }
    let a = assert_screen_matches_a_full_redraw(&t, "cut at the top, scrolled back");
    let p = a.pictures().into_iter().next().expect("the picture");
    assert!(p.whole(), "whole again: {p:?}");
}

/// A small deterministic random generator (xorshift64*) for the scroll sequences.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n.max(1)
    }
}

/// The seeds the random scroll tests run (`AGSTEW_E2E_SCROLL_SEEDS=1,2,3` to choose others; a
/// failure names its seed and every step that led to it).
fn scroll_seeds(default: &[u64]) -> Vec<u64> {
    match std::env::var("AGSTEW_E2E_SCROLL_SEEDS") {
        Ok(v) if !v.trim().is_empty() => v.split(',').map(|s| s.trim().parse().expect("AGSTEW_E2E_SCROLL_SEEDS: numbers")).collect(),
        _ => default.to_vec(),
    }
}

/// A random scroll session over a pane with two pictures (WezTerm, iTerm2): output streamed
/// in bursts (fast, or a line every 30 ms), wheel ticks up and down (alone, or several within a
/// refresh, coalesced into one frame of a bigger move), pictures scrolled partly and wholly out
/// of the pane and back, more than one screen into the scrollback and past its end (if
/// `fixed_box`: under an input box fixed at the pane's bottom, the agent's own scroll region,
/// so only the rows above it scroll). Each time the TUI is quiet: every picture is where its
/// text is, clipped only at the area's edges, and every block in view shows its picture whole;
/// at the end the screen is what a full redraw draws.
fn random_scroll_session(seed: u64, fixed_box: bool, hidden_label: bool) {
    let e = E2e::new(&format!("term-scroll-random-{}{seed}", if fixed_box { "box-" } else { "" }));
    let what0 = format!("seed {seed}{}{}", if fixed_box { " (fixed box)" } else { "" }, if hidden_label { " (hidden labels)" } else { "" });
    // Pictures of 10 and 5 rows (34 px cells): the scene's 23 rows fit in the pane.
    let (mut t, s, png_a, _) = picture_tui(&e, &[("TERM_PROGRAM", "WezTerm")], "\x1b[6;34;17t\x1b[0n", 330);
    let png_b = e.project.join("pic-b.png");
    crate::support::write_png(&png_b, 150, 170);
    let block = block_script(&e);
    let label = if hidden_label { "agstew-img" } else { "● agstew-img" };
    let steps = e.root.join("steps");
    std::fs::create_dir_all(&steps).unwrap();
    // The fixed box: three rows at the bottom, the rows above them the agent's scroll region.
    let setup = if fixed_box {
        "clear; rows=$(stty size | cut -d' ' -f1); b=$((rows-3)); printf '\\033[%d;1H────────────\\n> type here\\nstatus line' \"$((b+1))\"; printf '\\033[1;%dr\\033[1;1H' \"$b\"\n"
    } else {
        "clear\n"
    };
    let scene = e.script(
        "scene.sh",
        &format!(
            "{setup}sh {block} {a} 10 'after A' '{label}'; echo mid 1; echo mid 2; sh {block} {b} 5 'after B' '{label}'\n\
             n=0; while :; do while [ ! -e {steps}/$n ]; do sleep 0.02; done; read c slow < {steps}/$n; j=0\n\
             while [ $j -lt $c ]; do echo \"streamed $n.$j\"; j=$((j+1)); [ $slow = 1 ] && sleep 0.03; done; n=$((n+1)); done",
            a = png_a.display(),
            b = png_b.display(),
            steps = steps.display()
        ),
    );
    let mark = t.len();
    e.send(&s, &format!("sh {scene}"));
    t.wait_for("both pictures sent", |o| count_of(&o[mark..], IMAGE) >= 2);
    quiet(&t);
    let sc = screen_of(&t.output());
    let pics = sc.pictures();
    assert_eq!(pics.len(), 2, "two pictures: {pics:?}\n{}", sc.text().join("\n"));
    let blocks: Vec<Block> = pics
        .iter()
        .map(|p| {
            let (row, trailer) = (p.y.max(0) as u16..sc.h)
                .find_map(|y| ["after A", "after B"].into_iter().find(|t| text_at(&sc, p.x as u16, y, 7) == *t).map(|t| (y, t)))
                .expect("the block's trailer");
            assert!(p.whole(), "{p:?}");
            Block { pic: p.pic, rows: p.rows, after: row as i32 - p.y, trailer: trailer.into(), hidden_label }
        })
        .collect();
    let x = pics[0].x as u16;
    let (top, mut bottom) = pane_rows(&sc, x, pics[0].y as u16);
    if fixed_box {
        bottom = (top..bottom).find(|&y| text_at(&sc, x, y, 4) == "────").expect("the fixed box");
    }
    let area = (x, top, bottom);
    let mut rng = Rng::new(seed);
    let mut log: Vec<String> = Vec::new();
    let mut step = 0;
    let wheel = |t: &mut PtyTui, up: bool| t.write(format!("\x1b[<{};{};{}M", if up { 64 } else { 65 }, x + 4, top + 4).as_bytes());
    // Some output first, so that there is scrollback to scroll in.
    for (c, slow) in [(10, 0), (8, 1)] {
        std::fs::write(steps.join(step.to_string()), format!("{c} {slow}\n")).unwrap();
        log.push(format!("stream {c}{}", if slow == 1 { " slow" } else { "" }));
        step += 1;
    }
    for round in 0..14 {
        for _ in 0..1 + rng.below(3) {
            match rng.below(5) {
                0 | 1 => {
                    let (c, slow) = (1 + rng.below(8), rng.below(2));
                    std::fs::write(steps.join(step.to_string()), format!("{c} {slow}\n")).unwrap();
                    step += 1;
                    log.push(format!("stream {c}{}", if slow == 1 { " slow" } else { "" }));
                }
                2 | 3 => {
                    // Up into the scrollback more often than back (so it goes past one screen).
                    let up = rng.below(5) < 3;
                    let (ticks, gap) = (1 + rng.below(4), [5, 25, 70][rng.below(3) as usize]);
                    for _ in 0..ticks {
                        wheel(&mut t, up);
                        std::thread::sleep(Duration::from_millis(gap));
                    }
                    log.push(format!("wheel {} x{ticks} every {gap} ms", if up { "up" } else { "down" }));
                }
                _ => {
                    let ms = rng.below(150);
                    std::thread::sleep(Duration::from_millis(ms));
                    log.push(format!("pause {ms} ms"));
                }
            }
        }
        // Mostly let it settle and check; sometimes go on mid-motion.
        if rng.below(10) < 7 || round == 13 {
            quiet(&t);
            log.push("quiet".into());
            let what = format!("{what0}, after {log:?}");
            assert_pictures_follow_the_text(&screen_of(&t.output()), area, &blocks, true, &what);
        }
    }
    let what = format!("{what0}, at the end of {log:?}");
    let a = assert_screen_matches_a_full_redraw(&t, &what);
    assert_pictures_follow_the_text(&a, area, &blocks, true, &what);
    assert_margins_reset(&t.output(), &what);
    eprintln!("[random scroll] {what}: {} picture sends, {} region scrolls", count_of(&t.output(), IMAGE), count_of(&t.output(), "\x1b[?69h"));
}

/// [`random_scroll_session`] over a plain pane, for several seeds (labels hidden or shown as
/// Claude Code shows them).
fn random_scroll_sequences_leave_what_a_full_redraw_draws() {
    for seed in scroll_seeds(&[1, 2, 3, 4]) {
        random_scroll_session(seed, false, seed % 2 == 0);
    }
}

/// [`random_scroll_session`] with an input box fixed at the pane's bottom.
fn random_streaming_under_a_fixed_input_box_leaves_what_a_full_redraw_draws() {
    for seed in scroll_seeds(&[11, 12]) {
        random_scroll_session(seed, true, seed % 2 == 0);
    }
}



/// A fullscreen agent like Claude Code's (alternate screen, its own scrolling): a sticky prompt
/// header on the pane's first row, the transcript under it, a 3-row input box fixed at the
/// bottom. Driven by numbered step files: `add` (append the lines of `<n>.txt`; the view follows
/// only when it was at the end), `up <n>` / `down <n>` (scroll the transcript by `n` lines,
/// clamped), `split <seconds>` (from now on each redraw is written in two parts that far apart,
/// the upper half of the transcript first, as an SSH link may deliver one write; `0`: in one
/// write). The test keeps the same model of the view ([`FsApp::off`]).
struct FsApp {
    steps: std::path::PathBuf,
    n: usize,
    /// Lines in the transcript.
    lines: usize,
    /// Transcript rows the view shows.
    body: usize,
    /// First transcript line shown (0-based).
    off: usize,
}

/// The transcript of the screenshot's reply: some history, the prompt, a tool line, then
/// `● agstew-img`, the marker and 12 placeholder rows (the 8-row picture is shorter than its
/// block). Line 16 (1-based) is the marker.
const FS_MARKER_LINE: usize = 16;

impl FsApp {
    /// Start it in the pane of `s` (`png`: the picture), the view at the transcript's end.
    fn start(e: &E2e, s: &str, png: &std::path::Path) -> Self {
        let dir = e.root.join("fsapp");
        std::fs::create_dir_all(dir.join("steps")).unwrap();
        let tr = dir.join("transcript");
        let mut lines: Vec<String> = (0..10).map(|i| format!("history {i}")).collect();
        lines.extend(["❯ 给我画张图说明一下JEPA的大致原理".into(), "".into(), "Made 1 scratchpad edit".into(), "".into(), "● agstew-img".into()]);
        lines.push(format!("⟪agstew:img {} rows=12⟫", png.display()));
        lines.extend((0..12).map(|_| String::new()));
        assert_eq!(lines[FS_MARKER_LINE - 1].chars().next(), Some('⟪'));
        std::fs::write(&tr, lines.join("\n") + "\n").unwrap();
        let app = e.script(
            "fsapp.sh",
            &format!(
                r#"T={tr}; S={steps}; G=0; stty raw -echo; printf '\033[?1049h\033[?1000h\033[?1006h\033[2J'
rows=$(stty size | cut -d' ' -f1); body=$((rows-4)); off=0; n=0
draw() {{
  top=$(awk -v o=$off -v b=$body '{{l[NR]=$0}} END{{for(i=1;i<=int(b/2);i++) printf "%s\033[K\r\n", l[o+i]}}' $T)
  rest=$(awk -v o=$off -v b=$body '{{l[NR]=$0}} END{{for(i=int(b/2)+1;i<=b;i++) printf "%s\033[K\r\n", l[o+i]}}' $T)
  printf '\033[H\033[1m❯ 给我画张图说明一下JEPA的大致原理\033[0m\033[K\r\n%s\r\n' "$top"
  [ "$G" != 0 ] && sleep $G
  printf '%s\r\n────────────\033[K\r\n> type here\033[K\r\nstatus line\033[K' "$rest"
}}
last() {{ c=$(wc -l < $T); l=$((c-body)); [ $l -lt 0 ] && l=0; }}
last; off=$l; draw
while :; do while [ ! -e $S/$n ]; do sleep 0.01; done; read cmd arg < $S/$n
  case $cmd in
    add) last; at=$off; was=$l; cat $S/$n.txt >> $T; last; [ $at = $was ] && off=$l;;
    up) off=$((off-arg)); [ $off -lt 0 ] && off=0;;
    down) off=$((off+arg)); last; [ $off -gt $l ] && off=$l;;
    split) G=$arg;;
  esac
  [ $cmd != split ] && draw; n=$((n+1)); done"#,
                tr = tr.display(),
                steps = dir.join("steps").display(),
            ),
        );
        e.send(s, &format!("sh {app}"));
        // The pane's 26 rows: the header, 22 transcript rows, the box.
        let body = 22;
        Self { steps: dir.join("steps"), n: 0, lines: lines.len(), body, off: lines.len().saturating_sub(body) }
    }

    fn last(&self) -> usize {
        self.lines.saturating_sub(self.body)
    }

    fn step(&mut self, cmd: &str, add: &[String]) {
        if !add.is_empty() {
            std::fs::write(self.steps.join(format!("{}.txt", self.n)), add.join("\n") + "\n").unwrap();
        }
        std::fs::write(self.steps.join(self.n.to_string()), format!("{cmd}\n")).unwrap();
        self.n += 1;
    }

    fn add(&mut self, lines: &[String]) {
        let follow = self.off == self.last();
        self.lines += lines.len();
        if follow {
            self.off = self.last();
        }
        self.step("add", lines);
    }

    /// Scroll `n` lines toward older (`older`) or newer lines.
    fn scroll(&mut self, older: bool, n: usize) {
        if older {
            self.off = self.off.saturating_sub(n);
            self.step(&format!("up {n}"), &[]);
        } else {
            self.off = (self.off + n).min(self.last());
            self.step(&format!("down {n}"), &[]);
        }
    }

    fn split(&mut self, gap: &str) {
        self.step(&format!("split {gap}"), &[]);
    }

    /// The marker's screen row (the picture's top row) for transcript rows from `body_top`.
    fn picture_top(&self, body_top: u16) -> i32 {
        body_top as i32 + FS_MARKER_LINE as i32 - 1 - self.off as i32
    }
}

/// A TUI with [`FsApp`] in its pane: the 8-row picture (12-row block) whole at the view's end,
/// the reply (`JEPA core …` and 14 more lines) streamed under it a line at a time (one write per
/// redraw), the view following. Returns the app, the wheel position and the scene's geometry:
/// the picture's column, the transcript rows `[top, bottom)` and the block.
fn fullscreen_scene(e: &E2e) -> (PtyTui, FsApp, (u16, u16, u16), Block) {
    let (t, s, png, _) = picture_tui(e, &[("TERM_PROGRAM", "WezTerm")], "\x1b[6;34;17t\x1b[0n", 270);
    let mark = t.len();
    let mut app = FsApp::start(e, &s, &png);
    t.wait_for("picture sent", |o| contains(&o[mark..], IMAGE));
    quiet(&t);
    let sc = screen_of(&t.output());
    let p = sc.pictures().into_iter().next().expect("the picture");
    assert!(p.whole() && p.rows == 8, "{p:?}");
    let x = p.x as u16;
    let (ptop, _) = pane_rows(&sc, x, p.y as u16);
    let body_top = ptop + 1;
    assert_eq!(p.y, app.picture_top(body_top), "the model of the view\n{}", sc.text().join("\n"));
    let bottom = body_top + app.body as u16;
    assert_eq!(text_at(&sc, x, bottom, 4), "────", "the box under the transcript\n{}", sc.text().join("\n"));
    let mut reply: Vec<String> = vec!["JEPA core: predict the representation of the masked part".into()];
    reply.extend((0..14).map(|i| format!("reply line {i}")));
    for l in &reply {
        app.add(std::slice::from_ref(l));
        std::thread::sleep(Duration::from_millis(60));
    }
    std::thread::sleep(Duration::from_millis(600));
    quiet(&t);
    let block = Block { pic: p.pic, rows: 8, after: 13, trailer: "JEPA core".into(), hidden_label: false };
    (t, app, (x, body_top, bottom), block)
}

/// The rows of the picture (relative to its top) inside the transcript rows `[top, bottom)` when
/// its top row is `ptop`.
fn rows_in_view(ptop: i32, rows: u16, top: u16, bottom: u16) -> std::ops::Range<i32> {
    (top as i32 - ptop).max(0)..(bottom as i32 - ptop).min(rows as i32)
}

/// What is left of the picture after the agent scrolled it partly under its header: shown at its
/// rows (every one of them in view), not blank.
fn assert_cut_picture_shown(sc: &crate::support::vt::Screen, area: (u16, u16, u16), b: &Block, ptop: i32, what: &str) {
    let p = sc.pictures().into_iter().find(|p| p.pic == b.pic);
    let want = (ptop.max(area.1 as i32) as u16, (ptop + b.rows as i32).min(area.2 as i32) as u16);
    assert!(
        p.as_ref().is_some_and(|p| p.y == ptop && p.shown == want && p.consistent),
        "{what}: the picture (top row {ptop}) should show rows {want:?}, the terminal shows {p:?}\n{}",
        sc.text().join("\n")
    );
}

/// The user's report (WezTerm over SSH, Claude Code in its fullscreen mode, a 20-row picture
/// shorter than its block): the picture shows; a swipe scrolls the transcript a little toward
/// newer lines, the picture's top rows go under the sticky prompt header, and the rest of it
/// vanished for good: the agent's redraw reached the TUI in two reads, the frame in between
/// moved the upper rows only (the line under the picture was on it twice), no move was found,
/// the text no longer proved the picture where the terminal had it, and it was erased; its
/// marker under the header, nothing could draw it again. Now what the terminal keeps of it stays
/// where its text is. Both orders, ticks coalesced and trailing off: a move toward the cut side
/// brings back rows the terminal dropped, so that one blanks it until it is whole again (what a
/// full redraw shows too).
fn fullscreen_agent_picture_cut_under_its_header_stays_after_a_small_scroll() {
    let e = E2e::new("term-fs-cut");
    let (mut t, mut app, area, block) = fullscreen_scene(&e);
    let (x, top, bottom) = area;
    let blocks = [block.clone()];
    let wheel = |t: &mut PtyTui, app: &mut FsApp, older: bool, gaps: &[u64]| {
        for g in gaps {
            t.write(format!("\x1b[<{};{};{}M", if older { 64 } else { 65 }, x + 4, top + 4).as_bytes());
            app.scroll(older, 3);
            std::thread::sleep(Duration::from_millis(*g));
        }
    };
    let rest = |t: &PtyTui| {
        std::thread::sleep(Duration::from_millis(600));
        quiet(t);
        screen_of(&t.output())
    };
    app.split("0.03");
    // Older: the picture whole in view (ticks trailing off like a swipe's momentum).
    wheel(&mut t, &mut app, true, &[8, 15, 30, 60]);
    let sc = rest(&t);
    assert_pictures_follow_the_text(&sc, area, &blocks, true, "older 12 lines");
    let whole_top = app.picture_top(top);
    assert!(whole_top >= top as i32 && whole_top + 8 <= bottom as i32, "whole in view at {whole_top}");
    assert!(sc.pictures().iter().any(|p| p.y == whole_top && p.whole()), "whole: {:?}", sc.pictures());
    // A little newer (two ticks in one refresh, one more): its top rows go under the header.
    wheel(&mut t, &mut app, false, &[3, 3, 40]);
    let sc = rest(&t);
    let ptop = app.picture_top(top);
    assert!(ptop < top as i32 && ptop + 8 > top as i32, "cut under the header at {ptop}");
    assert_pictures_follow_the_text(&sc, area, &blocks, true, "newer 9 lines");
    assert_cut_picture_shown(&sc, area, &block, ptop, "swiped older, then a little newer");
    // Newer again, one tick: less of it, still there.
    wheel(&mut t, &mut app, false, &[40]);
    let sc = rest(&t);
    let ptop = app.picture_top(top);
    assert_cut_picture_shown(&sc, area, &block, ptop, "one more tick newer");
    // The other way, one tick: the rows that went under the header are gone in the terminal; the
    // picture is blank until it is whole, as in a full redraw (its marker is out of view).
    wheel(&mut t, &mut app, true, &[40]);
    let sc = rest(&t);
    let ptop = app.picture_top(top);
    assert!(ptop < top as i32, "still cut at {ptop}");
    assert_pictures_follow_the_text(&sc, area, &blocks, true, "back one tick");
    assert!(sc.pictures().iter().all(|p| p.pic != block.pic), "no picture with a gap: {:?}", sc.pictures());
    let a = assert_screen_matches_a_full_redraw(&t, "back one tick, still cut");
    assert!(a.pictures().is_empty(), "{:?}", a.pictures());
    // Older until whole: sent once, at its place.
    let before = t.len();
    wheel(&mut t, &mut app, true, &[8, 30]);
    let sc = rest(&t);
    assert_pictures_follow_the_text(&sc, area, &blocks, true, "whole again");
    // (Once, or a few times when a frame read in parts showed it whole at an in-between place
    // for longer than a wheel's settle time.)
    // A pause after a tick longer than the wheel's settle time (a slow machine) lets it be sent
    // at that in-between place too, at most once per pause.
    let sends = count_of(&t.output()[before..], IMAGE);
    let paused = pauses(&t, before, (top, bottom), WHEEL_STILL);
    eprintln!("[fs] whole again: {sends} picture send(s); pauses >= {WHEEL_STILL:?}: {paused:?}");
    assert!((1..=3 + paused.len()).contains(&sends), "sent {sends} times with {} pauses: {paused:?}", paused.len());
    let a = assert_screen_matches_a_full_redraw(&t, "whole again");
    assert_pictures_follow_the_text(&a, area, &blocks, true, "whole again, full redraw");
}

/// A random session with [`FsApp`] (the agent scrolls its own transcript under a sticky header,
/// its redraws in one write or in two parts): wheel ticks both ways (one, several within a
/// refresh, or trailing off like a swipe's momentum), lines added, pauses. Each time the TUI has
/// been still for 600 ms (longer than the settle, record and hold times): every picture is where
/// its text is and shows every row of it in view; a block in view shows its picture whole (or
/// smaller, over the rows above the box, when its placeholder rows run under it); and a picture
/// cut under the header (its marker out of view: nothing but the terminal can show it) that the
/// terminal still carries is still shown: it was shown at the last check and since then no step
/// brought back a row of it that had gone under the header (the terminal drops those, and the
/// rest is erased rather than shown with a gap) and no lines were added while redraws came in
/// parts. At the end the screen is what a full redraw draws.
fn random_fullscreen_session(seed: u64) {
    let e = E2e::new(&format!("term-fs-random-{seed}"));
    let (mut t, mut app, area, block) = fullscreen_scene(&e);
    let (x, top, bottom) = area;
    let blocks = [block.clone()];
    let mut rng = Rng::new(seed);
    let mut log: Vec<String> = Vec::new();
    let view = |app: &FsApp| rows_in_view(app.picture_top(top), block.rows, top, bottom);
    // The picture's rows (relative to its top) in view, while the terminal may still carry it: it
    // was shown at the last check and no step since brought back a row it had lost.
    let mut carried: Option<std::ops::Range<i32>> = None;
    let mut split = "0.03";
    app.split(split);
    let mut reply = 0;
    let mut carried_checks = 0;
    for round in 0..16 {
        for _ in 0..1 + rng.below(3) {
            match rng.below(7) {
                0..=2 => {
                    // Mostly toward where the picture is partly under the header.
                    let ptop = app.picture_top(top);
                    let older = match rng.below(10) {
                        0..=6 if ptop > top as i32 + 2 => false,
                        0..=6 if ptop < top as i32 - 6 => true,
                        _ => rng.below(2) == 0,
                    };
                    let gaps: Vec<u64> = match rng.below(4) {
                        0 | 1 => vec![40],
                        2 => vec![3; 1 + rng.below(3) as usize],
                        _ => vec![8, 12, 20, 35, 60, 100][..2 + rng.below(5) as usize].to_vec(),
                    };
                    for g in &gaps {
                        t.write(format!("\x1b[<{};{};{}M", if older { 64 } else { 65 }, x + 4, top + 4).as_bytes());
                        app.scroll(older, 3);
                        let v = view(&app);
                        carried = carried.filter(|c| c.start <= v.start && v.end <= c.end).map(|_| v);
                        std::thread::sleep(Duration::from_millis(*g));
                    }
                    log.push(format!("{} x{} {gaps:?}", if older { "older" } else { "newer" }, gaps.len()));
                }
                3 => {
                    split = ["0", "0.01", "0.03", "0.03"][rng.below(4) as usize];
                    app.split(split);
                    log.push(format!("split {split}"));
                }
                4 => {
                    let n = 1 + rng.below(3);
                    let lines: Vec<String> = (0..n).map(|_| {
                        reply += 1;
                        format!("more {reply}")
                    }).collect();
                    app.add(&lines);
                    if split != "0" {
                        carried = None;
                    }
                    let v = view(&app);
                    carried = carried.filter(|c| c.start <= v.start && v.end <= c.end).map(|_| v);
                    log.push(format!("add {n}"));
                }
                _ => {
                    let ms = rng.below(150);
                    std::thread::sleep(Duration::from_millis(ms));
                    log.push(format!("pause {ms} ms"));
                }
            }
        }
        if rng.below(10) < 7 || round == 15 {
            std::thread::sleep(Duration::from_millis(600));
            quiet(&t);
            let what = format!("seed {seed}, after {log:?}");
            let sc = screen_of(&t.output());
            let ptop = app.picture_top(top);
            let under_box = ptop + 1 + 12 > bottom as i32;
            assert_pictures_follow_the_text_or_smaller(&sc, area, &blocks, true, under_box.then_some(ptop), &what);
            let v = view(&app);
            // (With its marker in view the matcher places it: checked above.)
            if ptop < top as i32 && carried.as_ref().is_some_and(|c| !v.is_empty() && c.start <= v.start && v.end <= c.end) {
                assert_cut_picture_shown(&sc, area, &block, ptop, &format!("{what}: carried by the terminal"));
                carried_checks += 1;
            }
            let shown = sc.pictures().iter().any(|p| p.pic == block.pic);
            carried = shown.then_some(v);
            log.push(format!("checked (picture top {ptop}, {})", if shown { "shown" } else { "not shown" }));
        }
    }
    let what = format!("seed {seed}, at the end of {log:?}");
    let a = assert_screen_matches_a_full_redraw(&t, &what);
    let ptop = app.picture_top(top);
    assert_pictures_follow_the_text_or_smaller(&a, area, &blocks, true, (ptop + 1 + 12 > bottom as i32).then_some(ptop), &what);
    assert_margins_reset(&t.output(), &what);
    eprintln!(
        "[random fullscreen] {what}: {} picture sends, {} region scrolls, {carried_checks} checks of a picture cut under the header",
        count_of(&t.output(), IMAGE),
        count_of(&t.output(), "\x1b[?69h")
    );
}

/// [`random_fullscreen_session`] for several seeds (`AGSTEW_E2E_SCROLL_SEEDS` to choose others).
fn random_fullscreen_agent_sessions_keep_pictures_where_the_text_is() {
    for seed in scroll_seeds(&[31, 32, 33, 34]) {
        random_fullscreen_session(seed);
    }
}

//! Taps on the WorkGroup tabs the way touch clients (Termius, Blink, other phone SSH apps)
//! deliver them: a press a row below the one-row bar or on the gap between two tabs, finger
//! jitter (a drag to the next cell before the release), motion before the press, a release
//! without its press, legacy X10 (`?1000`) encoding, a tap while a right-click menu is open, and
//! a double tap (Termius sends it as a Tab key right after the first tap's click).
//! Each must show the tapped group; a press elsewhere (a card, a pane) must still not.
//! Headless (the real `TuiApp` dispatcher) and on a real pty (raw bytes through crossterm's
//! parser, the screen checked through the terminal model).

use crate::support::{as_task, env::poll, runner::Test, vt::Screen, E2e};
use agstew_tui::HeadlessTui;
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "tap";
        touch_taps_on_a_group_tab_switch_groups_headless,
        touch_taps_on_a_group_tab_switch_groups_on_a_pty,
    ]
}

/// One mouse event: kind, column, row.
type Ev = (MouseEventKind, u16, u16);

/// A phone in portrait is narrow and short.
const W: u16 = 72;
const H: u16 = 26;

/// Group 1 `one` (a shell Main) and group 2 `two` with a task titled `zulu`, shown only there.
fn two_groups(name: &str) -> E2e {
    let e = E2e::new(name);
    e.group_new("one", None, &["/bin/sh"]);
    let (g2, s2) = e.group_new("two", None, &["/bin/sh"]);
    e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "zulu", "--", "/bin/sh"]);
    e
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(f)
}

pub fn touch_taps_on_a_group_tab_switch_groups_headless() {
    let e = two_groups("tap-headless");
    block_on(async {
        let mut t = HeadlessTui::attach(&e.sock, &e.project.display().to_string(), W, H).await.unwrap();
        t.disable_auto_copy();
        let tab = |t: &HeadlessTui, i: usize| t.hit_map().tab_rects.iter().find(|(idx, _)| *idx == i).map(|(_, r)| *r).unwrap_or_else(|| panic!("tab {i} not drawn:\n{}", t.text()));
        let m = |kind| (kind, KeyModifiers::NONE);
        use MouseEventKind::*;
        const L: MouseButton = MouseButton::Left;

        let r = tab(&t, 1);
        let (x, y) = (r.x + 1, r.y);
        let gap = (r.x + r.width, r.y);
        let below = (r.x + 2, r.y + 1);
        // (what, events) — every sequence is one tap on tab 2.
        let variants: Vec<(&str, Vec<Ev>)> = vec![
            ("press + release on the tab", vec![(Down(L), x, y), (Up(L), x, y)]),
            ("press + release on the gap after the tab", vec![(Down(L), gap.0, gap.1), (Up(L), gap.0, gap.1)]),
            ("press + release a row below the bar", vec![(Down(L), below.0, below.1), (Up(L), below.0, below.1)]),
            ("1-cell jitter: drag to the next cell, release there", vec![(Down(L), x, y), (Drag(L), x + 1, y), (Up(L), x + 1, y)]),
            ("jitter down onto the row below", vec![(Down(L), x, y), (Drag(L), x, y + 1), (Up(L), x, y + 1)]),
            ("hover motion, press, drag, release", vec![(Moved, x, y + 3), (Moved, x, y), (Down(L), x, y), (Drag(L), x, y), (Up(L), x, y)]),
            ("release without a press", vec![(Up(L), x, y)]),
            ("release without a press, a row below", vec![(Up(L), below.0, below.1)]),
        ];
        for (what, events) in variants {
            t.select_group(0).await.unwrap();
            assert!(!t.contains("zulu"), "{what}: group 1 shows no zulu:\n{}", t.text());
            for (kind, x, y) in events {
                let (kind, mods) = m(kind);
                t.mouse(kind, x, y, mods).await.unwrap();
            }
            assert_eq!(t.active_group_idx(), 1, "{what}: group 2 shown\n{}", t.text());
            assert!(t.contains("zulu"), "{what}: the screen shows group 2:\n{}", t.text());
        }

        // A tap on a tab while a right-click menu is open closes the menu and switches.
        t.select_group(0).await.unwrap();
        let card = t.find("one").map(|_| t.hit_map().cards[0].rect).expect("a card");
        t.right_click(card.x + 2, card.y + 1).await.unwrap();
        assert!(t.context_menu().is_some(), "right-click opened a menu");
        t.mouse(Down(L), x, y, KeyModifiers::NONE).await.unwrap();
        t.mouse(Up(L), x, y, KeyModifiers::NONE).await.unwrap();
        assert!(t.context_menu().is_none(), "menu closed");
        assert!(t.modal().is_none(), "menu tap opened a modal:\n{}", t.text());
        assert_eq!(t.active_group_idx(), 1, "one tap closed the menu and switched");

        // Not taps on a tab: two rows below the bar is the card zone; a press in a pane
        // released on the tab ends a text selection; a release whose press was seen elsewhere.
        t.select_group(0).await.unwrap();
        t.mouse(Down(L), x, y + 2, KeyModifiers::NONE).await.unwrap();
        t.mouse(Up(L), x, y + 2, KeyModifiers::NONE).await.unwrap();
        assert_eq!(t.active_group_idx(), 0, "a press in the card zone is no tab tap");
        // (It is the `＋ New Task` card here: its dialog opens, as a click on it should.)
        t.key(crossterm::event::KeyCode::Esc).await.unwrap();
        assert!(t.modal().is_none(), "dialog closed:\n{}", t.text());
        t.select_group(0).await.unwrap();
        let pane = t.hit_map().panes.first().expect("a pane").inner_rect;
        t.mouse(Down(L), pane.x + 1, pane.y, KeyModifiers::NONE).await.unwrap();
        t.mouse(Drag(L), pane.x + 3, pane.y, KeyModifiers::NONE).await.unwrap();
        t.mouse(Up(L), x, y, KeyModifiers::NONE).await.unwrap();
        assert_eq!(t.active_group_idx(), 0, "a selection released over the bar is no tab tap");
        assert!(t.selection().is_some_and(|s| !s.dragging), "the selection ended normally: {:?} pane {pane:?}\n{}", t.selection(), t.text());
        // Termius sends a double tap as Tab: right after a tap on a tab it does not move on to
        // the next group; later, Tab does.
        t.select_group(0).await.unwrap();
        t.click(x, y).await.unwrap();
        t.key(crossterm::event::KeyCode::Tab).await.unwrap();
        assert_eq!(t.active_group_idx(), 1, "a double tap's Tab right after the tap is ignored");
        tokio::time::sleep(Duration::from_millis(600)).await;
        t.key(crossterm::event::KeyCode::Tab).await.unwrap();
        assert_eq!(t.active_group_idx(), 0, "a Tab typed later still shows the next group");
        // The brand left of the tabs is no tab.
        t.select_group(0).await.unwrap();
        t.mouse(Down(L), 1, 0, KeyModifiers::NONE).await.unwrap();
        t.mouse(Up(L), 1, 0, KeyModifiers::NONE).await.unwrap();
        assert_eq!(t.active_group_idx(), 0, "the brand is no tab");
    });
}

/// `agstew tui` on a fresh pty of `W`x`H`, its output collected.
struct Pty {
    child: Child,
    master: File,
    out: Arc<Mutex<Vec<u8>>>,
}

impl Pty {
    fn start(e: &E2e) -> Self {
        e.ok(&["start", "--no-tui"]);
        let (mut master, mut slave) = (0, 0);
        let ws = libc::winsize { ws_row: H, ws_col: W, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: plain openpty with out-pointers to locals.
        let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &ws as *const _ as *mut _) };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: both fds were just returned by openpty and are owned here.
        let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let mut cmd = e.cmd();
        cmd.arg("tui").stdin(Stdio::from(slave.try_clone().unwrap())).stdout(Stdio::from(slave.try_clone().unwrap())).stderr(Stdio::from(slave));
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn agstew tui on a pty");
        let out = Arc::new(Mutex::new(Vec::new()));
        let (sink, mut reader) = (out.clone(), master.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        let p = Pty { child, master, out };
        p.wait("the first frame with mouse reporting on", |sc, o| o.windows(8).any(|w| w == b"\x1b[?1006h") && sc[0].contains("1:one"));
        p
    }

    fn screen(&self) -> (Vec<String>, Vec<u8>) {
        let out = self.out.lock().unwrap().clone();
        let mut sc = Screen::new(W, H, (9, 18));
        sc.feed(&out);
        (sc.text(), out)
    }

    fn wait(&self, what: &str, mut cond: impl FnMut(&[String], &[u8]) -> bool) {
        let ok = poll(Duration::from_secs(20), || {
            let (sc, out) = self.screen();
            cond(&sc, &out)
        });
        assert!(ok, "timed out waiting for {what}; screen:\n{}", self.screen().0.join("\n"));
    }

    /// One `write` (the terminal's whole tap in a single read on the TUI's side).
    fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    /// Column of `needle` on row 0 (the bar is ASCII up to the tabs).
    fn col(&self, needle: &str) -> u16 {
        let sc = self.screen().0;
        sc[0].find(needle).unwrap_or_else(|| panic!("{needle:?} not on the bar: {:?}", sc[0])) as u16
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// SGR (`?1006`) report, 0-based cell; `press` false = release (`m`).
fn sgr(cb: u8, x: u16, y: u16, press: bool) -> Vec<u8> {
    format!("\x1b[<{cb};{};{}{}", x + 1, y + 1, if press { 'M' } else { 'm' }).into_bytes()
}

/// Legacy X10 / normal (`?1000` without `?1006`) report: release is button 3, naming no button.
fn x10(cb: u8, x: u16, y: u16) -> Vec<u8> {
    vec![0x1b, b'[', b'M', 32 + cb, 32 + 1 + x as u8, 32 + 1 + y as u8]
}

pub fn touch_taps_on_a_group_tab_switch_groups_on_a_pty() {
    let e = two_groups("tap-pty");
    let mut t = Pty::start(&e);
    let one = t.col("1:one");
    let x = t.col("2:two");
    let gap = x + "2:two".len() as u16 + 1; // ` 2:two ` then the gap cell
    let cat = |parts: &[Vec<u8>]| parts.concat();
    let variants: Vec<(&str, Vec<u8>)> = vec![
        ("SGR press + release in one read", cat(&[sgr(0, x, 0, true), sgr(0, x, 0, false)])),
        ("SGR press + release on the gap", cat(&[sgr(0, gap, 0, true), sgr(0, gap, 0, false)])),
        ("SGR press + release a row below", cat(&[sgr(0, x + 1, 1, true), sgr(0, x + 1, 1, false)])),
        ("SGR 1-cell jitter", cat(&[sgr(0, x, 0, true), sgr(32, x + 1, 0, true), sgr(0, x + 1, 0, false)])),
        ("SGR hover motion before the press", cat(&[sgr(35, x, 3, true), sgr(35, x, 0, true), sgr(0, x, 0, true), sgr(0, x, 0, false)])),
        ("SGR release without a press", sgr(0, x, 0, false)),
        ("X10 press + release in one read", cat(&[x10(0, x, 0), x10(3, x, 0)])),
        ("X10 press + release a row below", cat(&[x10(0, x, 1), x10(3, x, 1)])),
        ("X10 release without a press", x10(3, x, 0)),
    ];
    for (what, bytes) in variants {
        // Back to group 1 with a plain click, then the tap under test.
        t.send(&cat(&[sgr(0, one + 1, 0, true), sgr(0, one + 1, 0, false)]));
        t.wait(&format!("{what}: group 1 shown first"), |sc, _| !sc.iter().any(|l| l.contains("zulu")));
        t.send(&bytes);
        t.wait(&format!("{what}: group 2 on screen"), |sc, _| sc.iter().any(|l| l.contains("zulu")));
    }
}

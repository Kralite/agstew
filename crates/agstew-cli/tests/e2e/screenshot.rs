//! `agstew screenshot`: the real TUI rendered headlessly by the CLI binary. Pins the read-only
//! contract (a capture changes nothing a user or another TUI sees: layout, pins, preview, unread
//! state, PTY sizes, groups) and the input-driving actions (keys, clicks, typing into a pane,
//! waits on screen text, scripts, failures).

use crate::support::{as_task, runner::Test, E2e};
use agstew_proto::{RpcRequest, RpcResponse};
use agstew_server::UdsClient;
use agstew_tui::HeadlessTui;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "screenshot";
        read_only_capture_changes_nothing_the_user_sees,
        never_starts_a_daemon_or_creates_a_group,
        input_actions_drive_the_real_tui,
        captures_never_mark_a_group_seen,
    ]
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// What the user's TUI shows and the daemon keeps: layout, pins, preview, unread counters.
fn fingerprint(e: &E2e) -> String {
    let groups: Vec<_> = e
        .state()
        .into_iter()
        .map(|g| {
            let tasks: Vec<_> = g
                .tasks
                .iter()
                .map(|t| (t.id.clone(), t.pinned, t.unread_count))
                .collect();
            serde_json::json!([
                g.id,
                g.name,
                g.card_grid,
                g.session_columns,
                g.preview_task_id,
                g.preview_weight,
                g.activity_seq,
                g.seen_seq,
                tasks
            ])
        })
        .collect();
    serde_json::to_string(&groups).unwrap()
}

/// PTY size (rows, cols) of every task.
fn pty_sizes(e: &E2e) -> Vec<(String, u16, u16)> {
    let ids: Vec<String> = e
        .state()
        .iter()
        .flat_map(|g| g.tasks.iter().map(|t| t.id.clone()))
        .collect();
    block_on(async {
        let mut c = UdsClient::connect(&e.sock).await.unwrap();
        match c
            .request(&RpcRequest::GetScreens { task_ids: ids })
            .await
            .unwrap()
        {
            RpcResponse::Screens { screens } => screens
                .into_iter()
                .map(|s| (s.task_id, s.rows, s.cols))
                .collect(),
            other => panic!("{other:?}"),
        }
    })
}

/// Attach and detach a 160x48 TUI, as the user would: it sizes the PTYs to its panes.
fn user_tui_sizes_ptys(e: &E2e) {
    block_on(async {
        let t = HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 160, 48)
            .await
            .expect("attach");
        drop(t);
    });
}

pub fn read_only_capture_changes_nothing_the_user_sees() {
    let e = E2e::new("shot-ro");
    let (g, s) = e.group_new("alpha", None, &["/bin/sh"]);
    e.group_new("beta", None, &["/bin/sh"]);
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "shot worker", "--pin", "--", "/bin/sh"],
    );
    e.ok_as(
        Some(as_task(&g, &w.id, Some(&s))),
        &["report", "-s", "working", "halfway"],
    );
    user_tui_sizes_ptys(&e);
    let (before, sizes) = (fingerprint(&e), pty_sizes(&e));
    assert!(
        sizes.iter().any(|&(_, r, c)| (r, c) != (24, 80)),
        "the user's TUI sized the panes: {sizes:?}"
    );
    assert_eq!(e.task(&s).unread_count, 1);

    // Default: first group, text, at a size different from the user's TUI.
    let out = e.ok(&["screenshot", "--size", "100x30"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 30, "{out}");
    assert!(lines.iter().all(|l| l.chars().count() <= 100), "{out}");
    assert!(
        out.contains("1:alpha") && out.contains("2:beta") && out.contains("shot worker"),
        "{out}"
    );

    // Group by name / tab number, ANSI and SVG to a file, and read-only actions.
    let ansi = e.ok(&["screenshot", "-g", "beta", "-f", "ansi", "--size", "90x24"]);
    assert!(
        ansi.contains("\x1b[") && ansi.lines().count() == 24,
        "{ansi}"
    );
    let svg = e.project.join("beta.svg");
    let svg_s = svg.display().to_string();
    assert_eq!(
        e.ok(&["screenshot", "-g", "2", "-f", "svg", "-o", &svg_s]),
        ""
    );
    let svg = std::fs::read_to_string(&svg).unwrap();
    assert!(
        svg.starts_with("<svg ") && svg.contains("agstew — beta"),
        "{}",
        &svg[..200]
    );
    let out = e.ok(&["screenshot", "resize:80x20", "wait:shot worker", "-g", &g]);
    assert_eq!(out.lines().count(), 20, "{out}");
    // $AGSTEW_GROUP_ID picks the group like the other commands.
    let out = e.ok_as(
        Some(as_task("g2", "g2.t1", None)),
        &["screenshot", "--size", "100x30"],
    );
    assert!(!out.contains("shot worker"), "group g2 shown:\n{out}");
    assert!(e
        .fails(&["screenshot", "-g", "nope"])
        .contains("no WorkGroup \"nope\""));

    assert_eq!(
        fingerprint(&e),
        before,
        "layout / pins / preview / unread unchanged"
    );
    assert_eq!(pty_sizes(&e), sizes, "PTY sizes unchanged");
    assert_eq!(e.peek(&s).len(), 1, "the report is still unread");
}

pub fn never_starts_a_daemon_or_creates_a_group() {
    let e = E2e::new("shot-nodaemon");
    let err = e.fails(&["screenshot"]);
    assert!(
        err.contains("not running") && err.contains("never starts one"),
        "{err}"
    );
    assert!(!e.sock.exists(), "no daemon was started");

    e.ok(&["status"]); // starts an empty daemon
    let err = e.fails(&["screenshot"]);
    assert!(err.contains("no WorkGroup to show"), "{err}");
    assert!(
        e.state().is_empty(),
        "a TUI would have created a default group; a screenshot must not"
    );

    // Syntax errors are reported before anything runs.
    let err = e.fails(&["screenshot", "frob:1"]);
    assert!(err.contains("unknown action \"frob\""), "{err}");
    assert!(e
        .fails(&["screenshot", "--size", "10"])
        .contains("COLSxROWS"));
}

pub fn input_actions_drive_the_real_tui() {
    let e = E2e::new("shot-drive");
    let (g, s) = e.group_new("drive", None, &["/bin/sh"]);
    e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "drv", "--pin", "--", "/bin/sh"],
    );
    user_tui_sizes_ptys(&e);
    let sizes = pty_sizes(&e);

    // A dialog: open it, wait until it is drawn.
    let out = e.ok(&["screenshot", "key:?", "wait:Switch WorkGroup"]);
    assert!(
        out.contains("Switch WorkGroup") && out.contains("Shortcuts"),
        "{out}"
    );
    // A context menu from a right click on the card found by its text.
    let out = e.ok(&["screenshot", "rclick:@t2 · drv", "wait:Rename"]);
    assert!(out.contains("Unpin") && out.contains("Rename"), "{out}");

    // Real input: focus the Main pane, run a command in its shell, wait for the output.
    // (At a size other than the user's 160x48, so a resize would show.)
    let out = e.ok(&[
        "screenshot",
        "--size",
        "130x40",
        "key:Enter",
        "type:echo SHOT_$((6*7))",
        "key:Enter",
        "wait:SHOT_42",
    ]);
    assert!(out.contains("SHOT_42"), "{out}");
    e.wait_log(&s, "SHOT_42");
    // Driving still adds no implicit side effect: the panes keep the user's sizes.
    assert_eq!(
        pty_sizes(&e),
        sizes,
        "a driven capture at 130x40 must not resize the PTYs"
    );

    // Script file with comments; `wait-gone` after closing the dialog.
    let script = e.project.join("steps.txt");
    std::fs::write(&script, "# shortcuts, then close them\nkey:?\nwait:Switch WorkGroup\n\nkey:Esc\nwait-gone:Switch WorkGroup\n").unwrap();
    let out = e.ok(&["screenshot", "--script", &script.display().to_string()]);
    assert!(!out.contains("Switch WorkGroup"), "{out}");

    // A wait that never comes true fails with the last frame on stderr.
    let r = e.run(&["screenshot", "wait:NEVER_THERE", "--timeout", "0.5"]);
    assert_eq!(r.code, Some(1), "{r:?}");
    assert!(
        r.stderr.contains("action `wait:NEVER_THERE` failed") && r.stderr.contains("timed out"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("1:drive"), "frame dumped: {}", r.stderr);
    let r = e.run(&["screenshot", "click:@NOPE"]);
    assert!(r.stderr.contains("not on screen"), "{}", r.stderr);

    assert_eq!(pty_sizes(&e), sizes);
}

/// Showing a group with unseen updates (the red dot) must not mark it seen: the capture is not
/// the user looking at it. Neither a read-only capture (which would otherwise fail with an
/// internal error for the refused `MarkGroupSeen`) nor a driven one.
pub fn captures_never_mark_a_group_seen() {
    let e = E2e::new("shot-seen");
    e.group_new("front", None, &["/bin/sh"]);
    let (g, s) = e.group_new("back", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "bw", "--", "/bin/sh"]);
    e.ok_as(
        Some(as_task(&g, &w.id, Some(&s))),
        &["report", "-s", "done", "finished"],
    );
    e.wait_until("group has unseen updates", || {
        e.group(&g).has_unseen_updates()
    });
    let before = fingerprint(&e);

    // Front group shown: the background tab carries the dot.
    let out = e.ok(&["screenshot", "--size", "120x30"]);
    assert!(out.contains("2:back ●"), "{out}");
    // The group itself shown, read-only and driven (a key that only opens a dialog).
    e.ok(&["screenshot", "-g", "back"]);
    e.ok(&["screenshot", "-g", "back", "key:?", "wait:Switch WorkGroup"]);

    let gi = e.group(&g);
    assert!(
        gi.has_unseen_updates(),
        "seen={} activity={}",
        gi.seen_seq,
        gi.activity_seq
    );
    assert_eq!(fingerprint(&e), before);
}

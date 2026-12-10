//! User notifications (`agstew notify`, the TUI's notification center), end to end against the
//! real binary and an isolated daemon: which events raise them (only explicit ones: a `done`
//! report reaching Main, a `blocked` question Main leaves unanswered, a failed exit, Main's own
//! `notify raise`), which never do (output, running ↔ idle, card updates, progress reports,
//! `send`, exit 0, redraws after a resize or a reload, captures), the CLI, closing tasks and
//! groups, and `agstew reload` to and from older daemons.
//!
//! Notifications are never derived from timing except the blocked-question escalation, so
//! "nothing was raised" is checked right after a witnessed condition (the output was logged,
//! the task is idle, the exit code is recorded), not after a sleep.

use crate::support::{as_task, runner::Test, E2e};
use agstew_proto::{
    Notification, NotificationHandler, NotificationKind, NotificationSource, TaskStatus,
};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "notify";
        done_reports_and_failed_exits_notify_nothing_else_does,
        unanswered_blocked_question_becomes_a_decision,
        cli_raise_list_ack_reopen_and_errors,
        resize_and_reload_redraws_raise_nothing,
        idle_fallback_needs_ten_seconds_of_continuous_output,
        closing_tasks_and_groups_settles_their_notifications,
        turned_off_nothing_is_raised_and_the_switch_persists,
        reload_round_trip_with_older_daemons,
    ]
}

fn shell_group(e: &E2e, name: &str) -> (String, String) {
    e.group_new(name, None, &["/bin/sh"])
}

/// `[stage] what`: every assertion names the link of the chain it checks.
fn none_raised(e: &E2e, g: &str, stage: &str) {
    let n = e.notifications(g, true);
    assert!(n.is_empty(), "[source/none] {stage} raised a notification: {n:#?}");
}

/// The tab of group `idx` (1-based) as `agstew screenshot` shows it, with no marker.
fn tab_unmarked(e: &E2e, label: &str, stage: &str) {
    let shot = e.ok(&["screenshot", "--size", "140x30"]);
    let top = shot.lines().next().unwrap_or_default().to_string();
    assert!(top.contains(&format!("{label} ")), "[display/tab] {stage}: no tab {label:?}: {top}");
    assert!(
        !top.contains(&format!("{label} ●")) && !top.contains(&format!("{label} !")),
        "[display/tab] {stage}: tab marked: {top}"
    );
    assert!(!top.contains("🔔 1"), "[display/bell] {stage}: bell counts something: {top}");
}

/// Sources. `report --status done` reaching Main → one info (title = first line, body = full
/// text); a non-zero exit (without a `done` report) → one info with the last output. Nothing
/// else: plain / periodic output, running ↔ idle, progress reports, reports to a non-Main
/// parent, `card --summary` / `--status`, `send`, a reply, exit 0, `kill`.
pub fn done_reports_and_failed_exits_notify_nothing_else_does() {
    let e = E2e::new("notify-sources");
    let (g, s) = shell_group(&e, "src");
    let main = as_task(&g, &s, None);
    let w = e.spawn(Some(main), &["-t", "worker", "--", "/bin/sh"]);
    let me = as_task(&g, &w.id, Some(&s));
    let sub = e.spawn(Some(me), &["-t", "sub", "--", "/bin/sh"]);
    // Small output now and then: one byte every ~2.2 s (longer than the idle threshold, so the
    // task goes running → idle → running …).
    let ticker = e.spawn(
        Some(main),
        &["-t", "ticker", "--", "/bin/sh", "-c", "for i in 1 2 3; do printf \"T$i\"; sleep 2.2; done; echo TICKS_DONE; exec sleep 60"],
    );

    // Plain output; running → idle.
    e.send(&w.id, "i=0; while [ $i -lt 6 ]; do echo OUT$i; sleep 0.2; i=$((i+1)); done");
    e.wait_log(&w.id, "\nOUT5");
    e.wait_task(&w.id, "worker running → idle", |t| t.status == TaskStatus::Idle);
    none_raised(&e, &g, "output, running → idle");
    // Progress reports, card updates, `send`, a reply, a report to a non-Main parent.
    e.ok_as(Some(me), &["report", "halfway there"]);
    e.ok_as(Some(me), &["report", "-s", "working", "still going"]);
    e.ok_as(Some(me), &["card", "--summary", "pause"]);
    e.ok_as(Some(me), &["card", "--status", "done"]);
    e.send(&w.id, "echo SENT_$((1+1))");
    e.wait_log(&w.id, "\nSENT_2");
    e.ok_as(Some(main), &["reply", &w.id, "keep going"]);
    e.ok_as(Some(as_task(&g, &sub.id, Some(&w.id))), &["report", "-s", "done", "sub result for my parent"]);
    none_raised(&e, &g, "progress report / card / send / reply / report to a non-Main parent");
    // Exit 0 and a killed task.
    let ok = e.spawn(Some(main), &["-t", "ok", "--", "/bin/sh", "-c", "echo bye; exit 0"]);
    e.wait_task(&ok.id, "exit 0 recorded", |t| t.exit_code == Some(0));
    let killed = e.spawn(Some(main), &["-t", "killed", "--", "/bin/sh", "-c", "exec sleep 60"]);
    e.ok(&["kill", &killed.id]);
    e.wait_log(&ticker.id, "TICKS_DONE");
    e.wait_task(&ticker.id, "ticker idle", |t| t.status == TaskStatus::Idle);
    none_raised(&e, &g, "periodic small output / exit 0 / kill");
    let gi = e.group(&g);
    assert_eq!((gi.open_infos(), gi.open_decisions()), (0, 0), "[display/counts] nothing open");
    tab_unmarked(&e, "1:src", "after the events that raise nothing");

    // A done report reaching Main.
    e.ok_as(Some(me), &["report", "-s", "done", "Built the parser\nAll 42 tests pass.\nSee src/parse.rs"]);
    let n = e.notifications(&g, false);
    assert_eq!(n.len(), 1, "[source/done] one info: {n:#?}");
    let done = &n[0];
    assert_eq!((done.kind, done.source), (NotificationKind::Info, NotificationSource::Report), "[source/done]");
    assert_eq!((done.task_id.as_str(), done.task_title.as_str()), (w.id.as_str(), "worker"), "[source/done]");
    assert_eq!(done.title, "Built the parser", "[source/done] title = first line");
    assert!(done.body.contains("All 42 tests pass.") && done.body.contains("src/parse.rs"), "[source/done] full body");
    assert!(done.is_open() && done.handled_by.is_none(), "[source/done] open");
    let gi = e.group(&g);
    assert_eq!((gi.open_infos(), gi.open_decisions()), (1, 0), "[display/counts]");
    assert_eq!(gi.task_open_kind(&w.id), Some(NotificationKind::Info), "[display/card]");
    assert_eq!(gi.task_open_kind(&s), None, "[display/card]");

    // A failed exit: one info with the last output; a task that reported done first: none.
    let bad = e.spawn(Some(main), &["-t", "bad", "--", "/bin/sh", "-c", "echo BOOM_LINE; exit 7"]);
    e.wait_task(&bad.id, "exit 7 recorded", |t| t.exit_code == Some(7));
    let finished = e.spawn(
        Some(main),
        &["-t", "finished", "--", "/bin/sh", "-c", "agstew report -s done 'finished ok'; exit 3"],
    );
    e.wait_task(&finished.id, "exit 3 recorded", |t| t.exit_code == Some(3));
    let n = e.notifications(&g, false);
    let exits: Vec<&Notification> = n.iter().filter(|n| n.source == NotificationSource::Exit).collect();
    assert_eq!(exits.len(), 1, "[source/exit] only the task that failed without reporting done: {n:#?}");
    assert_eq!(exits[0].task_id, bad.id, "[source/exit]");
    assert_eq!((exits[0].kind, exits[0].title.as_str()), (NotificationKind::Info, "Exited with code 7"), "[source/exit]");
    assert!(exits[0].body.contains("BOOM_LINE"), "[source/exit] last output in the body: {}", exits[0].body);
    assert_eq!(n.iter().filter(|n| n.task_id == finished.id).count(), 1, "[source/exit] only its done report: {n:#?}");
}

/// Sources. A `blocked` report to Main raises nothing at first. Left unanswered past
/// `blocked_escalation_ms` it becomes a decision; answered in time (`reply`, `send`) it never
/// does; answered later, the decision is handled by Main with the answer as the reason.
pub fn unanswered_blocked_question_becomes_a_decision() {
    let e = E2e::new("notify-blocked");
    let (g, s) = shell_group(&e, "blk");
    e.set_blocked_escalation(2500);
    let main = as_task(&g, &s, None);
    let ask = |title: &str, q: &str| {
        let script = e.script(&format!("{title}.sh"), &format!("agstew report --status blocked \"{q}\"\nexec sleep 60"));
        let t = e.spawn(Some(main), &["-t", title, "--", "/bin/sh", &script]);
        e.wait_task(&t.id, &format!("{title} blocked"), |t| t.status == TaskStatus::Blocked);
        t
    };
    // Answered in time — before the later question is even asked.
    let replied = ask("replied", "Use SQLite?");
    let sent = ask("sent", "Which port?");
    none_raised(&e, &g, "a blocked report alone");
    e.ok_as(Some(main), &["reply", &replied.id, "yes, SQLite"]);
    e.ok_as(Some(main), &["send", &sent.id, "8080"]);
    let late = ask("late", "Ship today?\nThe API review is still pending.");

    // `late` escalating proves the threshold has passed for the two earlier questions as well.
    e.wait_until("decision for the unanswered question", || !e.notifications(&g, false).is_empty());
    let n = e.notifications(&g, true);
    assert_eq!(n.len(), 1, "[source/blocked] only the unanswered question: {n:#?}");
    let d = &n[0];
    assert_eq!((d.kind, d.source), (NotificationKind::Decision, NotificationSource::BlockedTimeout), "[source/blocked]");
    assert_eq!((d.task_id.as_str(), d.title.as_str()), (late.id.as_str(), "Ship today?"), "[source/blocked]");
    assert!(d.body.contains("The API review is still pending."), "[source/blocked] full question: {}", d.body);
    assert_eq!(e.group(&g).open_decisions(), 1, "[display/counts]");
    assert_eq!(e.group(&g).task_open_kind(&late.id), Some(NotificationKind::Decision), "[display/card]");

    // Main answers late: the decision is handled by Main, the answer quoted (reopenable).
    e.ok_as(Some(main), &["reply", &late.id, "wait for the review"]);
    let n = e.notifications(&g, true);
    assert!(!n[0].is_open(), "[source/blocked] answered: {n:#?}");
    assert_eq!(n[0].handled_by, Some(NotificationHandler::Steward), "[source/blocked]");
    assert!(n[0].handled_reason.as_deref().unwrap_or("").contains("wait for the review"), "[source/blocked] {n:#?}");
    assert_eq!(e.group(&g).open_decisions(), 0, "[display/counts]");
    e.ok(&["notify", "reopen", &n[0].id.to_string()]);
    assert_eq!(e.group(&g).open_decisions(), 1, "[cli/reopen]");
}

/// CLI. `raise` (defaults from the environment), `list` filters and its JSON, `resolve` /
/// `ack` (Main must give a reason), `reopen`, and the errors (unknown, already handled, open).
pub fn cli_raise_list_ack_reopen_and_errors() {
    let e = E2e::new("notify-cli");
    let (g1, s1) = shell_group(&e, "one");
    let (g2, s2) = shell_group(&e, "two");
    let in1 = Some(as_task(&g1, &s1, None));
    let w = e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "w2", "--", "/bin/sh"]);

    let out = e.ok_as(in1, &["notify", "raise", "--kind", "decision", "Merge #20?", "CI is green."]);
    assert!(out.starts_with("#1\topen\tdecision\tgroup=g1\ttask=g1.t1\tsource=steward"), "[cli/raise] {out}");
    assert!(out.contains("title=\"Merge #20?\""), "[cli/raise] {out}");
    // About a worker's card in another group, from outside any task (short id expanded).
    let out = e.ok(&["notify", "raise", "--task", &w.id, "Benchmarks ready", "--json"]);
    let raised: Vec<Notification> = serde_json::from_str(&out).unwrap();
    assert_eq!((raised[0].id, raised[0].group_id.as_str(), raised[0].kind), (2, g2.as_str(), NotificationKind::Info), "[cli/raise]");
    e.ok(&["notify", "raise", "-g", &g2, "-k", "info", "Third"]);
    assert!(e.fails(&["notify", "raise", "no group"]).contains("--task or --group"), "[cli/raise]");
    assert!(e.fails(&["notify", "raise", "-g", &g1, "--kind", "urgent", "x"]).contains("invalid kind"), "[cli/raise]");
    assert!(e.fails(&["notify", "raise", "-g", "g9", "x"]).contains("workgroup not found: g9"), "[cli/raise]");

    // list: $AGSTEW_GROUP_ID by default, every group outside a task / with --all-groups.
    let l = e.ok_as(in1, &["notify", "list"]);
    assert!(l.contains("#1\t") && !l.contains("#2\t"), "[cli/list] env group: {l}");
    let l = e.ok(&["notify", "list"]);
    assert!(l.contains("#1\t") && l.contains("#2\t") && l.contains("#3\t"), "[cli/list] all groups: {l}");
    let l = e.ok_as(in1, &["notify", "list", "--all-groups"]);
    assert!(l.contains("#2\t"), "[cli/list] --all-groups: {l}");
    let l = e.ok(&["notify", "list", "-g", &g2]);
    assert!(!l.contains("#1\t") && l.contains("#3\t"), "[cli/list] -g: {l}");
    // JSON: an array of notification objects.
    let v: serde_json::Value = serde_json::from_str(&e.ok(&["notify", "list", "--json"])).unwrap();
    let first = &v.as_array().expect("[cli/json] array")[0];
    for key in ["id", "group_id", "task_id", "task_title", "kind", "source", "title", "body", "created_at_ms", "status", "handled_by", "handled_reason", "handled_at_ms"] {
        assert!(first.get(key).is_some(), "[cli/json] key {key} missing: {first}");
    }
    assert_eq!((first["kind"].as_str(), first["status"].as_str(), first["source"].as_str()), (Some("decision"), Some("open"), Some("steward")), "[cli/json] {first}");

    // resolve / ack: Main (inside a task) must say why; the user need not.
    let err = e.run_as(in1, &["notify", "resolve", "1"]);
    assert_eq!(err.code, Some(1), "[cli/ack] steward without --reason");
    assert!(err.stderr.contains("--reason is required"), "[cli/ack] {}", err.stderr);
    assert_eq!(e.group(&g1).open_decisions(), 1, "[cli/ack] rejected call changed nothing");
    let out = e.ok_as(in1, &["notify", "ack", "1", "--reason", "Merged it myself"]);
    assert!(out.contains("#1\thandled") && out.contains("handled_by=steward") && out.contains("reason=\"Merged it myself\""), "[cli/ack] {out}");
    let out = e.ok(&["notify", "resolve", "2"]);
    assert!(out.contains("handled_by=user"), "[cli/ack] outside a task = user: {out}");
    let out = e.ok(&["notify", "ack", "3", "--by", "steward", "--reason", "dup"]);
    assert!(out.contains("handled_by=steward"), "[cli/ack] --by: {out}");
    assert!(e.fails(&["notify", "ack", "3", "--by", "robot"]).contains("invalid --by"), "[cli/ack]");
    // Errors: unknown, already handled, reopening an open one; exit code 1, nothing changed.
    for (args, want) in [
        (vec!["notify", "ack", "99"], "notification not found: 99"),
        (vec!["notify", "ack", "2"], "notification 2 is already handled (by user)"),
        (vec!["notify", "reopen", "99"], "notification not found: 99"),
    ] {
        let r = e.run(&args);
        assert_eq!(r.code, Some(1), "[cli/errors] {args:?}: {}{}", r.stdout, r.stderr);
        assert!(r.stderr.contains(want), "[cli/errors] {args:?}: {}", r.stderr);
    }
    assert_eq!(e.ok(&["notify", "list"]).trim(), "(no notifications)", "[cli/list] none open");
    let h = e.ok(&["notify", "list", "--handled"]);
    assert!(h.contains("#1\thandled") && h.contains("#2\thandled\tinfo"), "[cli/list] --handled: {h}");
    assert_eq!(e.group(&g1).notifications.len(), 0, "[state] carries open ones only");

    // reopen; reopening it again is an error; a mixed batch changes nothing.
    e.ok(&["notify", "reopen", "1"]);
    let gi = e.group(&g1);
    assert_eq!(gi.open_decisions(), 1, "[cli/reopen] count restored");
    assert!(gi.notifications[0].handled_reason.is_none() && gi.notifications[0].handled_by.is_none(), "[cli/reopen]");
    let r = e.run(&["notify", "reopen", "1"]);
    assert!(r.code == Some(1) && r.stderr.contains("notification 1 is open"), "[cli/errors] {}", r.stderr);
    let r = e.run(&["notify", "reopen", "2", "1"]);
    assert_eq!(r.code, Some(1), "[cli/errors] mixed batch");
    assert!(!e.notifications(&g2, true).iter().any(|n| n.id == 2 && n.is_open()), "[cli/errors] mixed batch reopened #2");
}

/// Sources (none). Viewing a group resizes its PTYs and `agstew reload` nudges every PTY; the
/// shells redraw. Neither raises a notification nor marks a tab.
pub fn resize_and_reload_redraws_raise_nothing() {
    let e = E2e::new("notify-redraw");
    let (g, s) = shell_group(&e, "redraw");
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "repaints", "--", "/bin/sh", "-c", "trap 'printf R' WINCH; while :; do sleep 0.1; done"],
    );
    let (g2, s2) = shell_group(&e, "other");
    for t in [&s, &w.id, &s2] {
        e.wait_task(t, "settled", |t| t.status == TaskStatus::Idle);
    }
    let resp = e.rpc(agstew_proto::RpcRequest::ResizePty { task_id: w.id.clone(), rows: 33, cols: 101 });
    assert!(matches!(resp, agstew_proto::RpcResponse::Ok), "{resp:?}");
    e.wait_log(&w.id, "R");
    e.wait_task(&w.id, "resize redraw settled", |t| t.status == TaskStatus::Idle);
    none_raised(&e, &g, "a resize redraw");

    let redraws = e.logs(&w.id).matches('R').count();
    assert!(e.ok(&["reload"]).contains("sessions kept"));
    e.wait_until("the reload's SIGWINCH made the task repaint", || e.logs(&w.id).matches('R').count() > redraws);
    e.wait_task(&w.id, "reload redraw settled", |t| t.status == TaskStatus::Idle);
    none_raised(&e, &g, "a reload redraw");
    none_raised(&e, &g2, "a reload redraw");
    tab_unmarked(&e, "1:redraw", "after a reload");
}

/// Idle fallback. Main's `event=status status=idle` ("went idle without reporting") needs at
/// least 10 s of continuous output first: one byte, a short burst and a periodic tick wake
/// nobody; a worker that really worked does — and even that is no notification for the user.
/// The long worker finishes last, so its event proves the others' would have come by then.
pub fn idle_fallback_needs_ten_seconds_of_continuous_output() {
    let e = E2e::new("notify-idle-fallback");
    let (g, s) = shell_group(&e, "idle");
    let main = as_task(&g, &s, None);
    let watch = e.spawn_bg(Some(main), &["watch", "--persistent"]);
    e.wait_task(&s, "watcher attached", |t| t.waiting_on_mailbox);
    let byte = e.spawn(Some(main), &["-t", "byte", "--", "/bin/sh", "-c", "printf x; exec sleep 60"]);
    let burst = e.spawn(
        Some(main),
        &["-t", "burst", "--", "/bin/sh", "-c", "i=0; while [ $i -lt 12 ]; do echo b$i; sleep 0.25; i=$((i+1)); done; exec sleep 60"],
    );
    let ticks = e.spawn(
        Some(main),
        &["-t", "ticks", "--", "/bin/sh", "-c", "for i in 1 2 3; do printf t$i; sleep 2.2; done; exec sleep 60"],
    );
    let long = e.spawn(
        Some(main),
        &["-t", "long", "--", "/bin/sh", "-c", "i=0; while [ $i -lt 44 ]; do echo step$i; sleep 0.25; i=$((i+1)); done; echo LONG_FINAL; exec sleep 60"],
    );
    let line = watch.wait_line(&format!("event=status from={}", long.id));
    assert!(line.contains("status=idle") && line.contains("LONG_FINAL"), "[idle/long] {line}");
    for quiet in [&byte, &burst, &ticks] {
        assert!(
            !watch.lines().iter().any(|l| l.contains("event=status") && l.contains(&format!("from={}", quiet.id))),
            "[idle/short] {} ({}) woke Main: {:#?}",
            quiet.id,
            quiet.title,
            watch.lines()
        );
    }
    assert_eq!(
        watch.lines().iter().filter(|l| l.contains("event=status")).count(),
        1,
        "[idle/watch] only the long worker's event: {:#?}",
        watch.lines()
    );
    none_raised(&e, &g, "the idle fallback event");
}

/// Lifecycle. Closing a task marks its open notifications handled (by Main, reason "<task> was
/// closed") so none points at a task that is gone; reopening one is allowed (going to it then
/// shows its group's Main, see the TUI suite). Closing a WorkGroup drops its notifications.
pub fn closing_tasks_and_groups_settles_their_notifications() {
    let e = E2e::new("notify-lifecycle");
    let (g, s) = shell_group(&e, "life");
    let main = as_task(&g, &s, None);
    let w = e.spawn(Some(main), &["-t", "doomed", "--", "/bin/sh"]);
    let keep = e.spawn(Some(main), &["-t", "keep", "--", "/bin/sh"]);
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["report", "-s", "done", "result A"]);
    e.ok_as(Some(main), &["notify", "raise", "--task", &w.id, "--kind", "decision", "About doomed"]);
    e.ok_as(Some(as_task(&g, &keep.id, Some(&s))), &["report", "-s", "done", "result B"]);
    assert_eq!((e.group(&g).open_infos(), e.group(&g).open_decisions()), (2, 1), "[lifecycle] setup");

    e.ok(&["kill", &w.id]);
    let n = e.notifications(&g, true);
    let of_doomed: Vec<&Notification> = n.iter().filter(|n| n.task_id == w.id).collect();
    assert_eq!(of_doomed.len(), 2, "[lifecycle/kill] kept as handled records: {n:#?}");
    for x in &of_doomed {
        assert!(!x.is_open(), "[lifecycle/kill] settled: {x:#?}");
        assert_eq!(x.handled_by, Some(NotificationHandler::Steward), "[lifecycle/kill]");
        assert_eq!(x.handled_reason.as_deref(), Some(format!("{} was closed", w.id).as_str()), "[lifecycle/kill]");
    }
    let gi = e.group(&g);
    assert_eq!((gi.open_infos(), gi.open_decisions()), (1, 0), "[lifecycle/kill] other tasks' notifications stay open");
    e.ok(&["notify", "reopen", &of_doomed[0].id.to_string()]);
    assert_eq!(e.group(&g).open_infos() + e.group(&g).open_decisions(), 2, "[lifecycle/kill] reopenable");

    // A group closed with open and handled notifications: all gone, nothing else touched.
    let (g2, s2) = shell_group(&e, "gone");
    e.ok_as(Some(as_task(&g2, &s2, None)), &["notify", "raise", "-k", "decision", "Left behind"]);
    let id = e.notifications(&g2, false)[0].id;
    e.ok(&["group", "close", &g2]);
    let all = e.ok(&["notify", "list", "--handled"]);
    assert!(!all.contains(&format!("#{id}\t")) && !all.contains("group=g2"), "[lifecycle/close-group] {all}");
    assert!(e.fails(&["notify", "ack", &id.to_string()]).contains("not found"), "[lifecycle/close-group]");
    assert!(e.fails(&["notify", "list", "-g", &g2]).contains("workgroup not found"), "[lifecycle/close-group]");
    assert_eq!(e.notifications(&g, true).len(), 3, "[lifecycle/close-group] other groups untouched");
}

fn status_json(e: &E2e) -> serde_json::Value {
    serde_json::from_str(&e.ok(&["notify", "status", "--json"])).expect("notify status --json")
}

/// The on/off switch (CLI side; the TUI side is in `tui`). On by default. Off: notifications
/// already open are kept (listed, hidden from the TUI's markers), `raise` is refused with a clear
/// error, and no source raises anything (a done report, a failed exit, a blocked question,
/// whether asked before or while off); `list` and `status` say it is off. On again: nothing
/// that happened while off is caught up on, new events notify again. The switch is kept in
/// `~/.agstew/settings.json` and survives `agstew reload` and a daemon restart.
pub fn turned_off_nothing_is_raised_and_the_switch_persists() {
    let e = E2e::new("notify-off");
    let (g, s) = shell_group(&e, "quiet");
    let main = as_task(&g, &s, None);
    let settings_file = e.home.join(".agstew").join("settings.json");
    assert_eq!(e.ok(&["notify", "status"]).trim(), "notifications: on (0 open)", "[switch/default]");
    assert_eq!(status_json(&e), serde_json::json!({"enabled": true, "open": 0}), "[switch/default]");

    // Open before turning off (kept), and a question whose clock runs before turning off.
    e.ok_as(Some(main), &["notify", "raise", "-k", "decision", "Kept while off"]);
    e.set_blocked_escalation(600_000);
    let ask = |title: &str| {
        let script = e.script(&format!("{title}.sh"), &format!("agstew report --status blocked \"{title}?\"\nexec sleep 60"));
        let t = e.spawn(Some(main), &["-t", title, "--", "/bin/sh", &script]);
        e.wait_task(&t.id, &format!("{title} blocked"), |t| t.status == TaskStatus::Blocked);
        t
    };
    ask("early");
    let off = e.ok(&["notify", "off"]);
    assert!(off.starts_with("notifications: off") && off.contains("1 open, kept hidden"), "[switch/off] {off}");
    assert_eq!(status_json(&e), serde_json::json!({"enabled": false, "open": 1}), "[switch/status]");
    let file = std::fs::read_to_string(&settings_file).expect("[switch/persist] settings file written");
    assert!(file.contains("\"notifications_enabled\": false"), "[switch/persist] {file}");
    let l = e.ok(&["notify", "list"]);
    assert!(l.starts_with("notifications: off") && l.contains("#1\t") && l.contains("Kept while off"), "[cli/list] {l}");
    let top = e.ok(&["screenshot", "--size", "140x30"]).lines().next().unwrap_or_default().to_string();
    assert!(top.contains(" 🔕 ") && !top.contains("🔔") && !top.contains("1:quiet !"), "[display/off] {top}");

    // `raise` is refused, not dropped silently.
    let r = e.run_as(Some(main), &["notify", "raise", "-k", "decision", "Anyone there?"]);
    assert_eq!(r.code, Some(1), "[switch/raise] exit 1: {r:?}");
    assert!(r.stderr.contains("not raised: the user turned notifications off"), "[switch/raise] {r:?}");

    // Every source while off: a done report, a failed exit, a blocked question past the limit.
    e.set_blocked_escalation(1500);
    let w = e.spawn(Some(main), &["-t", "worker", "--", "/bin/sh"]);
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["report", "-s", "done", "done while off"]);
    let bad = e.spawn(Some(main), &["-t", "bad", "--", "/bin/sh", "-c", "echo BOOM; exit 7"]);
    e.wait_task(&bad.id, "exit 7 recorded", |t| t.exit_code == Some(7));
    ask("late");
    // Escalation is the one timed source: wait well past the limit (several status polls).
    std::thread::sleep(std::time::Duration::from_millis(3500));
    let n = e.notifications(&g, true);
    assert_eq!(n.len(), 1, "[source/off] nothing raised while off: {n:#?}");

    // On again: nothing is caught up on (neither question escalates), new events notify.
    assert_eq!(e.ok(&["notify", "on"]).trim(), "notifications: on (1 open)", "[switch/on]");
    assert!(!e.ok(&["notify", "list"]).contains("notifications: off"), "[cli/list] on");
    std::thread::sleep(std::time::Duration::from_millis(3500));
    let n = e.notifications(&g, true);
    assert_eq!(n.len(), 1, "[switch/on] no catch-up for what happened while off: {n:#?}");
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["report", "-s", "done", "done after on"]);
    e.ok_as(Some(main), &["notify", "raise", "Raised again"]);
    let titles: Vec<String> = e.notifications(&g, true).into_iter().map(|n| n.title).collect();
    assert_eq!(titles, ["Kept while off", "done after on", "Raised again"], "[switch/on]");

    // Kept across `agstew reload` and a daemon restart (the settings file).
    e.ok(&["notify", "off"]);
    assert!(e.ok(&["reload"]).contains("sessions kept"));
    assert_eq!(status_json(&e)["enabled"], false, "[switch/reload]");
    e.ok(&["daemon", "stop"]);
    assert_eq!(status_json(&e)["enabled"], false, "[switch/restart] a new daemon reads the file");
    e.ok(&["notify", "on"]);
    e.ok(&["daemon", "stop"]);
    assert_eq!(status_json(&e)["enabled"], true, "[switch/restart]");
}

/// Persistence across binaries. Set `AGSTEW_E2E_OLD_BINS` to `:`-separated older `agstew`
/// builds (e.g. 0.1.3 and the build before notifications) to run it; skipped otherwise. For
/// each: a daemon started by the old build, with groups, tasks and old unseen-update state,
/// reloads onto this build (sessions kept, notification list empty, no crash), gets
/// notifications, reloads back onto the old build (sessions kept, no crash; the old build
/// drops the notifications), and onto this build again.
pub fn reload_round_trip_with_older_daemons() {
    let Ok(list) = std::env::var("AGSTEW_E2E_OLD_BINS") else {
        eprintln!("notify::reload_round_trip_with_older_daemons: AGSTEW_E2E_OLD_BINS not set, skipped");
        return;
    };
    for old in list.split(':').filter(|p| !p.is_empty()) {
        let e = E2e::new("notify-old-reload");
        // The harness's hermetic command, pointed at the old binary.
        let run_old = |args: &[&str]| {
            let c = e.cmd();
            let out = std::process::Command::new(old)
                .args(args)
                .env_clear()
                .envs(c.get_envs().filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned()))))
                .current_dir(c.get_current_dir().unwrap())
                .stdin(std::process::Stdio::null())
                .output()
                .expect("run old agstew");
            assert!(out.status.success(), "[persist/old] {old} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        // The old daemon, with two groups, a worker, a report to Main (old unseen-update state).
        run_old(&["group", "new", "--name", "one", "--", "/bin/sh"]);
        run_old(&["group", "new", "--name", "two", "--", "/bin/sh"]);
        let w = e.spawn(Some(as_task("g1", "g1.t1", None)), &["-t", "w", "--", "/bin/sh"]);
        e.ok_as(Some(as_task("g1", &w.id, Some("g1.t1"))), &["report", "-s", "done", "before upgrade"]);
        let before = e.ok(&["daemon", "status"]);
        // Witness: the old daemon does not know the notification RPCs.
        assert_ne!(e.run(&["notify", "list"]).code, Some(0), "[persist/old] {old}: the daemon is not the old build");

        // Up: sessions kept, notifications start empty (old state is not turned into any).
        assert!(e.ok(&["reload"]).contains("sessions kept"), "[persist/upgrade] {old}");
        assert_eq!(e.ok(&["daemon", "status"]), before, "[persist/upgrade] {old}: sessions kept");
        assert!(e.notifications("g1", true).is_empty() && e.notifications("g2", true).is_empty(), "[persist/upgrade] {old}: list starts empty");
        e.send(&w.id, "echo UPGRADED_$((2+2))");
        e.wait_log(&w.id, "\nUPGRADED_4");
        e.ok_as(Some(as_task("g1", "g1.t1", None)), &["notify", "raise", "-k", "decision", "After upgrade"]);
        e.ok(&["notify", "ack", "1", "--by", "steward", "--reason", "fine"]);
        e.ok(&["notify", "off"]);

        // Down: the old build takes the new hand-off.
        let down = run_old(&["reload"]);
        assert!(down.contains("sessions kept"), "[persist/rollback] {old}: {down}");
        assert_eq!(run_old(&["daemon", "status"]), before, "[persist/rollback] {old}: sessions kept");
        assert_ne!(e.run(&["notify", "list"]).code, Some(0), "[persist/rollback] {old}: the daemon is not the old build");
        run_old(&["send", &w.id, "echo ROLLED_BACK"]);
        e.wait_log(&w.id, "\nROLLED_BACK");

        // And up again.
        assert!(e.ok(&["reload"]).contains("sessions kept"), "[persist/re-upgrade] {old}");
        assert_eq!(e.ok(&["daemon", "status"]), before, "[persist/re-upgrade] {old}");
        assert!(e.notifications("g1", true).is_empty(), "[persist/re-upgrade] {old}: the old build dropped them");
        assert_eq!(status_json(&e)["enabled"], false, "[persist/re-upgrade] {old}: still off (settings file)");
    }
}

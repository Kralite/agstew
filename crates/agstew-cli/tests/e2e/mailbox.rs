//! Event mailbox protocol: report / inbox / wait / watch / reply / send / logs / status / update.
//! Workers here are plain shells so the suite isolates protocol semantics from agent adapters.

use crate::support::{as_task, runner::Test, E2e};
use agstew_proto::{MailboxKind, MailboxMessage, TaskStatus};
use std::time::{Duration, Instant};

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "mailbox";
        report_routing_inbox_and_unread_counters,
        wait_any_timeout_and_from_filter,
        wait_all_returns_when_children_finish_or_block,
        watch_streams_flushes_unread_and_closes_with_last_worker,
        watch_from_and_persistent_lifecycles,
        reply_uses_mailbox_when_waiting_and_pty_otherwise,
        reply_to_blocked_task_is_queued_before_it_starts_waiting,
        send_text_no_enter_and_explicit_submit_key,
        exit_codes_produce_exit_events_and_kill_is_silent,
        logs_are_ansi_stripped_plain_text,
        activity_detection_and_explicit_card_updates,
        group_unseen_updates_count_main_mail_not_replies,
        resize_redraws_are_not_updates,
        reload_redraws_are_not_updates,
        idle_fallback_event_is_not_a_second_update,
    ]
}

fn shell_group(e: &E2e) -> (String, String) {
    e.group_new("mail", None, &["/bin/sh"])
}

pub fn report_routing_inbox_and_unread_counters() {
    let e = E2e::new("report");
    let (g, s) = shell_group(&e);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "reporter", "--", "/bin/sh"]);
    let w2 = e.spawn(Some(as_task(&g, &s, None)), &["-t", "sibling", "--", "/bin/sh"]);

    // From inside the worker pane: AGSTEW_TASK_ID / AGSTEW_PARENT_ID are picked up automatically.
    e.send(&w.id, "agstew report --status working 'step one done'");
    e.wait_until("steward receives the report", || e.peek(&s).len() == 1);
    let m = &e.peek(&s)[0];
    assert_eq!((m.kind, m.status), (MailboxKind::Report, TaskStatus::Running));
    assert_eq!((m.from_task_id.as_str(), m.to_task_id.as_str()), (w.id.as_str(), s.as_str()));
    assert_eq!(m.from_title, "reporter");
    assert_eq!(m.body, "step one done");
    assert_eq!(e.task(&s).unread_count, 1);
    assert_eq!(e.task(&w.id).summary, "step one done", "report text becomes the card summary");
    assert!(e.ok(&["status", &s]).contains("unread=1"));

    // Explicit `--to` routes to a sibling instead of the parent.
    e.ok_as(Some(as_task(&g, &w2.id, Some(&s))), &["report", "--to", &w.id, "hello sibling"]);
    assert_eq!(e.peek(&w.id).len(), 1);
    assert_eq!(e.peek(&w.id)[0].body, "hello sibling");
    assert_eq!(e.peek(&s).len(), 1, "sibling message must not reach the steward");

    // `--json` output is a full MailboxMessage.
    let j: MailboxMessage =
        serde_json::from_str(&e.ok_as(Some(as_task(&g, &w2.id, Some(&s))), &["report", "--json", "json body"])).unwrap();
    assert_eq!((j.to_task_id.as_str(), j.kind), (s.as_str(), MailboxKind::Report));

    // `inbox` (default target = $AGSTEW_TASK_ID) prints plain lines and marks them read.
    let inbox = e.ok_as(Some(as_task(&g, &s, None)), &["inbox"]);
    assert!(inbox.contains(&format!("event=report from={}(reporter) to={s} status=running | step one done", w.id)), "{inbox}");
    assert!(inbox.contains("json body"));
    assert!(e.peek(&s).is_empty());
    assert_eq!(e.task(&s).unread_count, 0);
    assert!(e.ok(&["inbox", "--task", &s]).contains("(inbox empty)"));
    // Without --task or env the group's steward inbox is used.
    assert!(e.ok(&["inbox", "-g", &g]).contains("(inbox empty)"));
}

pub fn wait_any_timeout_and_from_filter() {
    let e = E2e::new("wait-any");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);
    let w1 = e.spawn(Some(st), &["-t", "w1", "--", "/bin/sh"]);
    let w2 = e.spawn(Some(st), &["-t", "w2", "--", "/bin/sh"]);

    let t0 = Instant::now();
    assert!(e.ok_as(Some(st), &["wait", "--timeout", "1"]).contains("(timeout: 0 new events)"));
    assert!(t0.elapsed() >= Duration::from_millis(900));

    let mut bg = e.spawn_bg(Some(st), &["wait", "--any", "--timeout", "20"]);
    e.wait_task(&s, "steward is waiting on its mailbox", |t| t.waiting_on_mailbox);
    e.ok_as(Some(as_task(&g, &w1.id, Some(&s))), &["report", "ping-from-w1"]);
    assert_eq!(bg.wait_exit(), Some(0));
    assert!(bg.wait_line("ping-from-w1").contains(&format!("from={}(w1)", w1.id)));
    e.wait_task(&s, "waiter released", |t| !t.waiting_on_mailbox);

    // `--from` only wakes on the chosen subtask; other messages stay unread.
    let mut bg = e.spawn_bg(Some(st), &["wait", "--from", &w2.id, "--timeout", "20", "--json"]);
    e.wait_task(&s, "steward waiting again", |t| t.waiting_on_mailbox);
    e.ok_as(Some(as_task(&g, &w1.id, Some(&s))), &["report", "noise-from-w1"]);
    bg.assert_running_for(Duration::from_millis(400));
    e.ok_as(Some(as_task(&g, &w2.id, Some(&s))), &["report", "signal-from-w2"]);
    assert_eq!(bg.wait_exit(), Some(0));
    let msgs: Vec<MailboxMessage> = serde_json::from_str(&bg.lines().join("")).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].body, "signal-from-w2");
    let left = e.peek(&s);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].body, "noise-from-w1");
}

pub fn wait_all_returns_when_children_finish_or_block() {
    let e = E2e::new("wait-all");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "fast-ok", "--", "/bin/sh", "-c", "sleep 0.3; exit 0"]);
    let b = e.spawn(Some(st), &["-t", "slow-fail", "--", "/bin/sh", "-c", "sleep 1; exit 3"]);

    let out = e.ok_as(Some(st), &["wait", "--all", "--timeout", "20"]);
    assert!(out.contains(&format!("event=exited from={}(fast-ok)", a.id)), "{out}");
    assert!(out.contains(&format!("event=exited from={}(slow-fail)", b.id)), "{out}");
    let ta = e.task(&a.id);
    let tb = e.task(&b.id);
    assert_eq!((ta.status, ta.exit_code, ta.alive), (TaskStatus::Done, Some(0), false));
    assert_eq!((tb.status, tb.exit_code, tb.alive), (TaskStatus::Exited, Some(3), false));

    // A blocked child short-circuits `--all` even while others keep running.
    let c = e.spawn(Some(st), &["-t", "asker", "--", "/bin/sh"]);
    e.spawn(Some(st), &["-t", "long", "--", "/bin/sh", "-c", "sleep 60"]);
    let mut bg = e.spawn_bg(Some(st), &["wait", "--all", "--timeout", "20"]);
    bg.assert_running_for(Duration::from_millis(300));
    e.ok_as(Some(as_task(&g, &c.id, Some(&s))), &["report", "--status", "blocked", "need a decision"]);
    assert_eq!(bg.wait_exit(), Some(0));
    assert!(bg.wait_line("need a decision").contains("status=blocked"));
}

pub fn watch_streams_flushes_unread_and_closes_with_last_worker() {
    let e = E2e::new("watch");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);

    // Unread events that arrived before `watch` started are flushed first. With no live worker
    // left, a non-persistent watch then exits 0 immediately (no orphaned Claude `Monitor`).
    let early = e.spawn(Some(st), &["-t", "early", "--", "/bin/sh", "-c", "exit 0"]);
    e.wait_until("early exit event", || !e.peek(&s).is_empty());
    let mut w = e.spawn_bg(Some(st), &["watch"]);
    assert_eq!(w.wait_exit(), Some(0));
    assert!(w.wait_line("event=exited").contains(&format!("from={}(early)", early.id)));
    assert!(e.peek(&s).is_empty(), "flushed events are marked read");

    // Live streaming: one line per event, process ends right after the last worker closes.
    let mut w = e.spawn_bg(Some(st), &["watch"]);
    let a = e.spawn(Some(st), &["-t", "alpha", "--", "/bin/sh"]);
    let b = e.spawn(Some(st), &["-t", "beta", "--", "/bin/sh"]);
    e.ok_as(Some(as_task(&g, &a.id, Some(&s))), &["report", "alpha progress"]);
    e.ok_as(Some(as_task(&g, &b.id, Some(&s))), &["report", "--status", "done", "beta finished"]);
    w.wait_line("alpha progress");
    assert!(w.wait_line("beta finished").contains("status=done"));
    // A user-initiated close emits no mailbox event; `b` is still alive so watch keeps going.
    e.ok(&["kill", &a.id]);
    w.assert_running_for(Duration::from_millis(400));
    assert!(!w.lines().iter().any(|l| l.contains("event=exited")), "{:#?}", w.lines());
    e.send(&b.id, "exit 0");
    assert_eq!(w.wait_exit(), Some(0), "watch must exit with the last live worker");
    assert!(w
        .wait_line(&format!("event=exited from={}(beta)", b.id))
        .contains("Process exited with code 0"));
    assert!(e.peek(&s).is_empty(), "streamed events are marked read for the watcher");
}

pub fn watch_from_and_persistent_lifecycles() {
    let e = E2e::new("watch-modes");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);
    let a = e.spawn(Some(st), &["-t", "a", "--", "/bin/sh"]);
    let b = e.spawn(Some(st), &["-t", "b", "--", "/bin/sh"]);

    let mut only_a = e.spawn_bg(Some(st), &["watch", "--from", &a.id, "--json"]);
    let mut forever = e.spawn_bg(Some(st), &["watch", "--persistent"]);
    e.wait_task(&s, "watchers registered", |t| t.waiting_on_mailbox);

    e.ok_as(Some(as_task(&g, &b.id, Some(&s))), &["report", "from-b"]);
    e.ok_as(Some(as_task(&g, &a.id, Some(&s))), &["report", "from-a"]);
    let first: MailboxMessage = serde_json::from_str(&only_a.wait_line("from-a")).unwrap();
    assert_eq!(first.from_task_id, a.id);
    assert!(!only_a.lines().iter().any(|l| l.contains("from-b")));
    forever.wait_line("from-b");

    // `--from a` ends as soon as `a` exits even though `b` is still alive.
    e.send(&a.id, "exit 0");
    assert_eq!(only_a.wait_exit(), Some(0));

    // A non-persistent watch ends (EOF, exit 0) once its last watched subtask is closed, even
    // though a user-initiated close produces no mailbox event; `--persistent` keeps streaming.
    let mut plain = e.spawn_bg(Some(st), &["watch"]);
    e.wait_until("plain watcher attached", || e.task(&s).waiting_on_mailbox);
    e.ok(&["kill", &b.id]);
    assert_eq!(plain.wait_exit(), Some(0));
    assert!(!plain.lines().iter().any(|l| l.contains("event=exited")), "{:#?}", plain.lines());
    forever.assert_running_for(Duration::from_millis(500));
    assert!(!forever.lines().iter().any(|l| l.contains("Subtask closed")));
}

pub fn reply_uses_mailbox_when_waiting_and_pty_otherwise() {
    let e = E2e::new("reply");
    let (g, s) = shell_group(&e);
    let script = e.script(
        "blocked-worker.sh",
        r#"agstew report --status blocked "Which database?"
agstew wait --timeout 30
echo WORKER_RESUMED
exec /bin/sh"#,
    );
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "db worker", "--", "/bin/sh", &script]);
    let t = e.wait_task(&w.id, "blocked and waiting on mailbox", |t| {
        t.waiting_on_mailbox && t.status == TaskStatus::Blocked
    });
    assert!(t.alive);
    assert!(e.ok(&["status", &w.id]).contains("status=blocked\talive=true\twaiting_mailbox=true"));
    assert_eq!(e.peek(&s)[0].body, "Which database?");

    // Mailbox path: the reply wakes `agstew wait` inside the worker; nothing is typed into its PTY.
    let r: MailboxMessage =
        serde_json::from_str(&e.ok_as(Some(as_task(&g, &s, None)), &["reply", &w.id, "Use Postgres", "--json"])).unwrap();
    assert_eq!((r.kind, r.body.as_str(), r.from_task_id.as_str()), (MailboxKind::Reply, "Use Postgres", s.as_str()));
    let logs = e.wait_log(&w.id, "WORKER_RESUMED");
    assert!(logs.contains(&format!("event=reply from={s}(Main) to={} status=", w.id)), "{logs}");
    assert!(logs.contains("| Use Postgres"));
    e.wait_task(&w.id, "no longer waiting", |t| !t.waiting_on_mailbox);

    // Fallback path: live but not waiting → the reply is typed into the PTY and annotated.
    let r: MailboxMessage =
        serde_json::from_str(&e.ok(&["reply", &w.id, "echo AUTO_FWD_$((40+37))", "--json"])).unwrap();
    assert!(r.body.contains("[auto-delivered to PTY stdin"), "{}", r.body);
    assert!(r.read);
    e.wait_log(&w.id, "AUTO_FWD_77");
    assert!(e.peek(&w.id).is_empty());
}

/// Race guard: the worker reports `blocked`, but the steward answers *before* the worker reaches
/// `agstew wait`. The reply must still land in the mailbox (not be typed into the PTY), and the
/// worker's later `wait` must return it immediately.
pub fn reply_to_blocked_task_is_queued_before_it_starts_waiting() {
    let e = E2e::new("reply-race");
    let (g, s) = shell_group(&e);
    let script = e.script(
        "slow-waiter.sh",
        r#"agstew report --status blocked "Which region?"
sleep 1.5
agstew wait --timeout 30
echo SLOW_WAITER_RESUMED
exec /bin/sh"#,
    );
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "slow", "--", "/bin/sh", &script]);
    e.wait_until("blocked report arrived", || !e.peek(&s).is_empty());
    let t = e.task(&w.id);
    assert_eq!(t.status, TaskStatus::Blocked);
    assert!(t.waiting_on_mailbox, "a blocked task is reported as awaiting a mailbox reply");

    let r: MailboxMessage =
        serde_json::from_str(&e.ok_as(Some(as_task(&g, &s, None)), &["reply", &w.id, "eu-west-1", "--json"])).unwrap();
    assert_eq!(r.body, "eu-west-1", "delivered through the mailbox, not auto-forwarded");
    assert!(!r.read);
    let logs = e.wait_log(&w.id, "SLOW_WAITER_RESUMED");
    assert!(logs.contains("| eu-west-1"), "{logs}");
    assert!(!logs.contains("\neu-west-1"), "the answer must not have been typed into the PTY:\n{logs}");
}

pub fn send_text_no_enter_and_explicit_submit_key() {
    let e = E2e::new("send");
    let (g, s) = shell_group(&e);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "typist", "--", "/bin/sh"]);
    e.wait_log(&w.id, "$");

    e.ok(&["send", &w.id, "--no-enter", "echo PART"]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!e.logs(&w.id).contains("PART_TWO"), "nothing executes without a submit key");
    e.ok(&["send", &w.id, "--submit-key", "enter", "_TWO"]);
    e.wait_log(&w.id, "\nPART_TWO");
    assert_eq!(e.task(&w.id).summary, "_TWO", "send updates the card summary");

    // Writing into the steward from a worker pane (explicit keystroke delivery is allowed).
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["send", &s, "echo FROM_WORKER_TO_STEWARD"]);
    e.wait_log(&s, "\nFROM_WORKER_TO_STEWARD");
}

pub fn exit_codes_produce_exit_events_and_kill_is_silent() {
    let e = E2e::new("exits");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);
    let ok = e.spawn(Some(st), &["-t", "ok", "--", "/bin/sh", "-c", "exit 0"]);
    let bad = e.spawn(Some(st), &["-t", "bad", "--", "/bin/sh", "-c", "exit 7"]);
    let live = e.spawn(Some(st), &["-t", "live", "--", "/bin/sh", "-c", "sleep 60"]);
    e.wait_task(&bad.id, "exited", |t| !t.alive);
    e.wait_task(&ok.id, "exited", |t| !t.alive);
    e.ok(&["kill", &live.id]);

    let msgs = e.peek(&s);
    let body_of = |id: &str| msgs.iter().find(|m| m.from_task_id == id).map(|m| (m.kind, m.status, m.body.clone()));
    assert_eq!(body_of(&ok.id), Some((MailboxKind::Exited, TaskStatus::Done, "Process exited with code 0".into())));
    assert_eq!(body_of(&bad.id), Some((MailboxKind::Exited, TaskStatus::Exited, "Process exited with code 7".into())));
    assert_eq!(body_of(&live.id), None, "user-initiated close emits no mailbox event");
    assert_eq!(e.task(&bad.id).summary, "Exited (code 7)");
    assert!(e.ok(&["status", &bad.id]).contains("status=exited\talive=false"));
    assert!(e.group(&g).tasks.iter().all(|t| t.id != live.id), "killed task is removed");
    e.ok(&["kill", &ok.id]);
    assert_eq!(e.peek(&s).len(), 2);
}

pub fn logs_are_ansi_stripped_plain_text() {
    let e = E2e::new("logs");
    let (g, s) = shell_group(&e);
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &[
            "-t",
            "ansi",
            "--",
            "/bin/sh",
            "-c",
            r"printf '\033[1;32mGREEN_OK\033[0m\n\033]0;window title\007TITLE_DONE\nprogress 10%%\rprogress 100%%\nback\bX\n'; for i in $(seq 1 40); do echo L$i; done; sleep 30",
        ],
    );
    let logs = e.wait_log(&w.id, "L40");
    assert!(!logs.contains('\u{1b}') && !logs.contains('\u{7}'), "escape sequences must be stripped: {logs:?}");
    let lines: Vec<&str> = logs.lines().collect();
    for expect in ["GREEN_OK", "TITLE_DONE", "progress 100%", "bacX"] {
        assert!(lines.contains(&expect), "missing clean line {expect:?} in {lines:?}");
    }
    let tail = e.ok(&["logs", &w.id, "--tail", "3"]);
    assert_eq!(tail.lines().collect::<Vec<_>>(), vec!["L38", "L39", "L40"]);
    let json: Vec<String> = serde_json::from_str(&e.ok(&["logs", &w.id, "-n", "1", "--json"])).unwrap();
    assert_eq!(json, vec!["L40".to_string()]);
}

pub fn activity_detection_and_explicit_card_updates() {
    let e = E2e::new("activity");
    let (g, s) = shell_group(&e);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "busy", "--", "/bin/sh"]);
    e.wait_task(&w.id, "settles to idle", |t| t.status == TaskStatus::Idle);

    // Continuous output keeps the card RUNNING; silence drops it back to IDLE.
    e.send(&w.id, "for i in $(seq 1 30); do echo tick$i; sleep 0.1; done");
    e.wait_task(&w.id, "running while printing", |t| t.status == TaskStatus::Running);
    e.wait_log(&w.id, "tick30");
    e.wait_task(&w.id, "idle after silence", |t| t.status == TaskStatus::Idle);

    // Explicit updates from inside the pane: title / summary / sticky blocked & done.
    let me = as_task(&g, &w.id, Some(&s));
    let upd = e.ok_as(Some(me), &["update", "--title", "Renamed Worker", "--status", "blocked", "--summary", "waiting on API key"]);
    assert!(upd.contains("status=blocked") && upd.contains("title=\"Renamed Worker\""), "{upd}");
    std::thread::sleep(Duration::from_millis(2300));
    let t = e.task(&w.id);
    assert_eq!((t.status, t.title.as_str(), t.summary.as_str()), (TaskStatus::Blocked, "Renamed Worker", "waiting on API key"));
    e.ok_as(Some(me), &["update", "--status", "done"]);
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(e.task(&w.id).status, TaskStatus::Done, "done stays sticky while quiet");
    assert!(e.fails(&["update", "--task", &w.id, "--status", "nope"]).contains("invalid status"));
}

/// The group's unseen-updates counter (the TUI tab's red dot): reports and exit events reaching
/// Main count; replies and mail to other tasks do not; `MarkGroupSeen` never runs ahead of it.
pub fn group_unseen_updates_count_main_mail_not_replies() {
    let e = E2e::new("unseen");
    let (g, s) = shell_group(&e);
    let script = e.script(
        "quiet-blocked.sh",
        "agstew report --status blocked \"Which region?\"\nexec sleep 60",
    );
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "quiet", "--", "/bin/sh", &script],
    );
    e.wait_until("blocked report reached Main", || !e.peek(&s).is_empty());
    assert!(e.group(&g).has_unseen_updates());
    // Let start-up settle (no task left `running`), then mark everything seen (clamped).
    let settled = || {
        let mut last = e.group(&g).activity_seq;
        let mut since = Instant::now();
        while since.elapsed() < Duration::from_millis(2500) {
            std::thread::sleep(Duration::from_millis(250));
            let now = e.group(&g).activity_seq;
            if now != last {
                (last, since) = (now, Instant::now());
            }
        }
        last
    };
    let base = settled();
    e.mark_group_seen(&g, u64::MAX);
    let gi = e.group(&g);
    assert_eq!((gi.activity_seq, gi.seen_seq), (base, base));
    assert!(!gi.has_unseen_updates());

    // A reply into the worker's mailbox and mail to a non-Main task are not updates for the user.
    e.ok_as(Some(as_task(&g, &s, None)), &["reply", &w.id, "eu-west-1"]);
    e.ok_as(
        Some(as_task(&g, &s, None)),
        &["report", "--to", &w.id, "fyi"],
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        e.group(&g).activity_seq,
        base,
        "replies / mail to workers do not count"
    );

    // A report reaching Main does, immediately.
    e.ok_as(Some(as_task(&g, &w.id, Some(&s))), &["report", "progress"]);
    let after_report = e.group(&g).activity_seq;
    assert!(after_report > base && e.group(&g).has_unseen_updates());

    // So does an exit event.
    let x = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "exiter", "--", "/bin/sh", "-c", "sleep 0.3; exit 3"],
    );
    e.wait_task(&x.id, "exit", |t| t.exit_code == Some(3));
    e.wait_until("exit event counted", || {
        e.group(&g).activity_seq > after_report
    });
}

/// Viewing a group for the first time resizes its PTYs and the shells redraw. That output must
/// not count as an update (no red dot once the user leaves), nor feed the "went idle without
/// reporting" fallback event to Main.
pub fn resize_redraws_are_not_updates() {
    let e = E2e::new("resize-redraw");
    let (g, s) = shell_group(&e);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "sh", "--", "/bin/sh"]);
    for t in [&s, &w.id] {
        e.wait_task(t, "settled", |t| t.status == TaskStatus::Idle);
    }
    std::thread::sleep(Duration::from_millis(2500));
    e.mark_group_seen(&g, u64::MAX);
    let base = e.group(&g).activity_seq;
    let mail_before = e.peek(&s).len();

    let mut saw_redraw = false;
    for (i, t) in [&s, &w.id].into_iter().enumerate() {
        let resp = e.rpc(agstew_proto::RpcRequest::ResizePty {
            task_id: t.to_string(),
            rows: 33 + i as u16,
            cols: 101,
        });
        assert!(matches!(resp, agstew_proto::RpcResponse::Ok), "{resp:?}");
    }
    // Longer than the idle threshold plus the idle-event quiet period.
    let until = Instant::now() + Duration::from_millis(8000);
    while Instant::now() < until {
        saw_redraw |= e.task(&w.id).status == TaskStatus::Running;
        std::thread::sleep(Duration::from_millis(200));
    }
    let gi = e.group(&g);
    assert_eq!(
        gi.activity_seq, base,
        "a resize redraw is not an update (saw_redraw={saw_redraw})"
    );
    assert!(!gi.has_unseen_updates());
    assert_eq!(
        e.peek(&s).len(),
        mail_before,
        "no idle fallback event for a redraw: {:?}",
        e.peek(&s)
    );

    // Real work after that still counts.
    e.send(&w.id, "echo REAL_WORK");
    e.wait_log(&w.id, "\nREAL_WORK");
    e.wait_until("work → idle counted", || e.group(&g).activity_seq > base);
}

/// `agstew reload` nudges every restored PTY with SIGWINCH so full-screen apps repaint. That
/// redraw made every live task look busy for a moment, so each reload lit the red dot of every
/// group (one update per task) and could send Main a "went idle without reporting" event, with
/// nothing new to see. It is a redraw, like a TUI resize: no update, no event.
pub fn reload_redraws_are_not_updates() {
    let e = E2e::new("reload-redraw");
    let (g, s) = shell_group(&e);
    let st = as_task(&g, &s, None);
    // Prints on every SIGWINCH (portable: dash, unlike bash, does not redraw its prompt).
    let w = e.spawn(
        Some(st),
        &["-t", "repaints", "--", "/bin/sh", "-c", "trap 'printf R' WINCH; while :; do sleep 0.1; done"],
    );
    let (g2, s2) = e.group_new("other", None, &["/bin/sh"]);
    for t in [&s, &w.id, &s2] {
        e.wait_task(t, "settled", |t| t.status == TaskStatus::Idle);
    }
    std::thread::sleep(Duration::from_millis(2500));
    e.mark_group_seen(&g, u64::MAX);
    e.mark_group_seen(&g2, u64::MAX);
    let base = (e.group(&g).activity_seq, e.group(&g2).activity_seq);
    let mail_before = e.peek(&s).len();

    assert!(e.ok(&["reload"]).contains("sessions kept"));
    // Longer than the idle threshold plus the idle-event quiet period.
    let mut saw_redraw = false;
    let until = Instant::now() + Duration::from_millis(8000);
    while Instant::now() < until {
        saw_redraw |= e.task(&w.id).status == TaskStatus::Running;
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(saw_redraw, "the reload's SIGWINCH made the task repaint");
    let (gi, gi2) = (e.group(&g), e.group(&g2));
    assert_eq!(
        (gi.activity_seq, gi2.activity_seq),
        base,
        "a reload redraw is not an update"
    );
    assert!(!gi.has_unseen_updates() && !gi2.has_unseen_updates());
    assert_eq!(
        e.peek(&s).len(),
        mail_before,
        "no idle fallback event for a reload redraw: {:?}",
        e.peek(&s)
    );

    // Real work after the reload still counts.
    e.send(&s, "echo AFTER_RELOAD");
    e.wait_log(&s, "\nAFTER_RELOAD");
    e.wait_until("work → idle counted", || e.group(&g).activity_seq > base.0);
}

/// A worker that works, then goes quiet without reporting, is one update (leaving `running`);
/// the daemon's later "went idle without reporting" event to Main does not add another.
pub fn idle_fallback_event_is_not_a_second_update() {
    let e = E2e::new("idle-fallback");
    let (g, s) = shell_group(&e);
    e.wait_task(&s, "Main settled", |t| t.status == TaskStatus::Idle);
    std::thread::sleep(Duration::from_millis(2500));
    let base = e.group(&g).activity_seq;
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &[
            "-t",
            "busy",
            "--",
            "/bin/sh",
            "-c",
            "i=0; while [ $i -lt 8 ]; do echo tick$i; sleep 0.4; i=$((i+1)); done; exec sleep 60",
        ],
    );
    e.wait_until("idle fallback event reached Main", || {
        e.peek(&s)
            .iter()
            .any(|m| m.kind == MailboxKind::Status && m.from_task_id == w.id)
    });
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(
        e.group(&g).activity_seq,
        base + 1,
        "one update: the worker leaving `running`"
    );
}

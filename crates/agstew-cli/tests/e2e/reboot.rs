//! Restore after a reboot: the daemon and every session are killed with SIGKILL (what a power
//! cut or a restart does to them), then a new daemon offers what the old one saved in
//! `~/.agstew/state/current/` (`agstew resume`, the TUI's dialog).

use crate::support::env::{poll, As, E2e};
use agstew_proto::{RestorableSnapshot, TaskInfo, WorkGroupInfo};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub fn tests() -> Vec<crate::support::runner::Test> {
    crate::e2e_tests!("reboot";
        reboot_restores_groups_layout_and_resumes_agent_sessions,
        reboot_shell_reopens_safe_programs_and_only_prefills_others,
        reboot_decline_archives_and_closed_or_stopped_work_is_not_offered,
        reboot_snapshot_coexists_with_reload_and_survives_bad_files,
        reboot_tui_asks_before_creating_a_group,
    )
}

fn snapshot_path(e: &E2e) -> PathBuf {
    e.runtime_dir().join("state/current/snapshot.json")
}

fn read_snapshot(e: &E2e) -> serde_json::Value {
    std::fs::read_to_string(snapshot_path(e))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null)
}

fn snapshot_task<'a>(snap: &'a serde_json::Value, tid: &str) -> Option<&'a serde_json::Value> {
    snap["tasks"].as_array()?.iter().find(|t| t["info"]["id"] == tid)
}

/// Wait until the saved snapshot satisfies `cond` (it is written a moment after each change).
fn wait_snapshot(e: &E2e, what: &str, mut cond: impl FnMut(&serde_json::Value) -> bool) -> serde_json::Value {
    let mut last = serde_json::Value::Null;
    let ok = poll(Duration::from_secs(20), || {
        last = read_snapshot(e);
        cond(&last)
    });
    assert!(ok, "[{}] snapshot never showed {what}; last: {last:#}", e.name);
    last
}

/// What a power cut does: SIGKILL the daemon and every process of every session.
fn crash(e: &E2e) {
    let snap = read_snapshot(e);
    let mut pids: Vec<i64> = Vec::new();
    if let Some(p) = snap["daemon_pid"].as_i64() {
        pids.push(p);
    }
    let mut groups: Vec<i64> = Vec::new();
    for t in snap["tasks"].as_array().cloned().unwrap_or_default() {
        if let Some(p) = t["pid"].as_i64() {
            groups.push(p);
        }
        if let Some(p) = t["foreground"]["pid"].as_i64() {
            pids.push(p);
        }
    }
    for p in &pids {
        kill9(&p.to_string());
    }
    for p in &groups {
        // Each session leads its own process group (its children run in it or in job groups).
        kill9(&format!("-{p}"));
        kill9(&p.to_string());
    }
    let daemon = snap["daemon_pid"].as_i64().unwrap_or(0);
    assert!(
        poll(Duration::from_secs(10), || !alive(daemon)),
        "daemon {daemon} survived SIGKILL"
    );
}

fn kill9(target: &str) {
    let _ = Command::new("kill")
        .args(["-9", "--", target])
        .stderr(std::process::Stdio::null())
        .status();
}

fn alive(pid: i64) -> bool {
    pid > 0
        && Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

fn pgrep(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn restorable(e: &E2e) -> Option<RestorableSnapshot> {
    serde_json::from_str(&e.ok(&["resume", "--list", "--json"])).expect("resume --list --json")
}

/// The parts of a group a restore must give back unchanged.
fn shape(g: &WorkGroupInfo) -> serde_json::Value {
    let tasks: Vec<_> = g
        .tasks
        .iter()
        .map(|t: &TaskInfo| {
            serde_json::json!({
                "id": t.id, "title": t.title, "role": t.role, "parent": t.parent_id,
                "pinned": t.pinned, "cwd": t.cwd, "worktree": t.worktree_path,
            })
        })
        .collect();
    serde_json::json!({
        "id": g.id, "name": g.name, "dir": g.root_dir, "steward": g.steward_id,
        "cards": g.card_grid, "columns": g.session_columns, "tasks": tasks,
    })
}

/// Groups, ids, titles, parents, pins, cards, pages/columns/splits/sizes and a worktree are
/// given back; each agent resumes its own session (with the id it had), an agent that cannot
/// starts afresh with the task's context, a shell replays its screen, and new ids never reuse
/// old ones.
pub fn reboot_restores_groups_layout_and_resumes_agent_sessions() {
    let e = E2e::builder("reboot-agents").git_repo().build();
    let (g1, st1) = e.group_new("alpha", Some("claude"), &[]);
    let st = As { group: &g1, task: &st1, parent: None };
    let codex = e.spawn(Some(st), &["-t", "codex worker", "--agent", "codex"]);
    let agy = e.spawn(Some(st), &["-t", "agy worker", "--agent", "agy"]);
    let mybot = e.spawn(Some(st), &["-t", "custom worker", "--agent", "mybot"]);
    let oc = e.spawn(Some(st), &["-t", "opencode worker", "--agent", "opencode"]);
    let wt = e.spawn(Some(st), &["-t", "in worktree", "--worktree", "feat", "--", "/bin/sh"]);
    // A nested task: its parent is a worker.
    let sub = e.spawn(
        Some(As { group: &g1, task: &codex.id, parent: Some(&st1) }),
        &["-t", "sub of codex", "--", "/bin/sh"],
    );
    let (g2, st2) = e.group_new("beta", None, &["/bin/sh"]);

    // Layout: a pin, a split, a second page, sizes, a card order.
    e.ok(&["pin", &wt.id]);
    e.ok(&["pin", &sub.id]);
    e.ok(&["layout", "move-session", "-g", &g1, &sub.id, "--col", "1", "--split-index", "1"]);
    e.ok(&["layout", "move-session", "-g", &g1, &agy.id, "--page", "1", "--col", "0"]);
    e.ok(&["layout", "resize", "-g", &g1, "3", "1", "2"]);
    e.ok(&["layout", "move-card", "-g", &g1, &oc.id, "--index", "1"]);

    // Screen history of a shell.
    e.send(&wt.id, "echo HISTORY_MARK_$((40+2))");
    e.wait_log(&wt.id, "HISTORY_MARK_42");
    e.send(&st2, "echo BETA_MARK_$((6*7))");
    e.wait_log(&st2, "BETA_MARK_42");

    // Each agent tells its session id through its tool calls (claude: chosen at launch).
    for t in [&codex, &agy, &mybot, &oc] {
        e.wait_log(&t.id, "READY");
        e.send(&t.id, "agstew card --summary 'working on it'");
    }
    let mut sessions = std::collections::HashMap::new();
    for t in [&st1, &codex.id, &agy.id, &mybot.id] {
        let info = e.wait_task(t, "agent session reported", |t| t.agent_session.is_some());
        sessions.insert(t.clone(), info.agent_session.unwrap().id);
    }
    assert!(e.task(&oc.id).agent_session.is_none(), "opencode has no session id to tell");

    let before: Vec<_> = e.state().iter().map(shape).collect();
    wait_snapshot(&e, "every task, its pid and the history", |s| {
        let tasks = s["tasks"].as_array().map(|t| t.len()).unwrap_or(0);
        tasks == 8
            && snapshot_task(s, &st1).is_some_and(|t| t["info"]["agent_session"]["id"].is_string())
            && snapshot_task(s, &mybot.id).is_some_and(|t| t["info"]["agent_session"]["id"].is_string())
            && e.runtime_dir().join(format!("state/current/scrollback/{}.bin", wt.id)).exists()
    });
    let scroll = e.runtime_dir().join(format!("state/current/scrollback/{}.bin", wt.id));
    assert!(std::fs::read(&scroll).unwrap().windows(15).any(|w| w == b"HISTORY_MARK_42"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&snapshot_path(&e)), 0o600);
        assert_eq!(mode(&scroll), 0o600);
        assert_eq!(mode(&e.runtime_dir().join("state")), 0o700);
    }

    crash(&e);

    // Non-interactive start: only a hint, nothing restored.
    let out = e.ok(&["start", "--no-tui"]);
    assert!(out.contains("`agstew resume`"), "{out}");
    assert!(e.state().is_empty(), "start must not restore by itself");

    let list = e.ok(&["resume", "--list"]);
    for needle in [
        g1.as_str(), "alpha", g2.as_str(), "beta", "codex worker", "in worktree", "sub of codex",
        "resume Claude", "resume Codex", "afresh", "history",
    ] {
        assert!(list.contains(needle), "resume --list lacks {needle:?}:\n{list}");
    }
    let snap = restorable(&e).expect("something to restore");
    assert_eq!(snap.groups.len(), 2);
    assert_eq!(snap.groups[0].tasks.len(), 7);

    // Without a TTY it never restores without --yes.
    assert!(e.fails(&["resume"]).contains("--yes"));
    let out = e.ok(&["resume", "--yes"]);
    assert!(out.contains(&format!("restored {g1}")) && out.contains(&format!("restored {g2}")), "{out}");

    let after: Vec<_> = e.state().iter().map(shape).collect();
    assert_eq!(after, before, "groups, tasks and layout must come back as they were");
    for t in e.state().iter().flat_map(|g| g.tasks.clone()) {
        assert!(t.restored.is_some(), "{} should be marked restored", t.id);
    }

    // Agents got their own sessions back.
    let resumed = |agent: &str, task: &str, args: &[&str]| {
        let id = &sessions[task];
        let ok = poll(Duration::from_secs(20), || {
            e.invocations(agent).iter().any(|inv| {
                inv["task_id"] == task && {
                    let a: Vec<String> = serde_json::from_value(inv["args"].clone()).unwrap_or_default();
                    a.windows(args.len() + 1).any(|w| w[..args.len()] == *args && &w[args.len()] == id)
                }
            })
        });
        assert!(ok, "{agent} {task} not resumed with {args:?} {id}: {:#?}", e.invocations(agent));
    };
    resumed("claude", &st1, &["--resume"]);
    resumed("codex", &codex.id, &["resume"]);
    resumed("agy", &agy.id, &["--conversation"]);
    resumed("mybot", &mybot.id, &["--resume-session"]);
    e.wait_log(&codex.id, &format!("SESSION {}", sessions[&codex.id]));
    let claude_last = e.invocations("claude").into_iter().rev().find(|v| v["task_id"] == st1.as_str()).unwrap();
    let args: Vec<String> = serde_json::from_value(claude_last["args"].clone()).unwrap();
    assert!(args.iter().any(|a| a == "--append-system-prompt"), "the guide is injected on resume too: {args:?}");
    assert!(!args.iter().any(|a| a == "--session-id"), "{args:?}");

    // opencode cannot resume by id: started afresh, told what the task was.
    let oc_log = e.wait_log(&oc.id, "restored after the computer restarted");
    assert!(oc_log.contains("opencode worker"), "{oc_log}");

    // A shell's screen is replayed (display only), with a separator.
    let log = e.wait_log(&wt.id, "restored after a restart");
    assert!(log.contains("HISTORY_MARK_42"), "{log}");
    e.wait_log(&st2, "BETA_MARK_42");
    // The worktree task is back in its worktree.
    assert_eq!(e.task(&wt.id).cwd, wt.worktree_path.clone().unwrap());

    // A restored mark goes away once the task is used; ids never go back.
    e.send(&wt.id, "echo AFTER");
    e.wait_task(&wt.id, "restored mark cleared", |t| t.restored.is_none());
    let new = e.spawn(Some(st), &["-t", "new after restore", "--", "/bin/sh"]);
    let num = |id: &str| id.rsplit('t').next().unwrap().parse::<u32>().unwrap();
    assert!(num(&new.id) > num(&sub.id), "{} reuses an old id", new.id);
    let (g3, _) = e.group_new("gamma", None, &["/bin/sh"]);
    assert_eq!(g3, "g3");

    // Restored, so archived: nothing is offered any more.
    assert!(restorable(&e).is_none());
    let archived: Vec<_> = std::fs::read_dir(e.runtime_dir().join("state/archive")).unwrap().flatten().collect();
    assert!(archived.iter().any(|d| d.file_name().to_string_lossy().ends_with("restored")), "{archived:?}");
}

/// A shell in vim/less/... reopens it; any other command is put at the prompt, not run.
pub fn reboot_shell_reopens_safe_programs_and_only_prefills_others() {
    let e = E2e::new("reboot-shells");
    let doc = e.project.join("notes.txt");
    std::fs::write(&doc, "BEFORE_CONTENT\n").unwrap();
    let (gid, st) = e.group_new("shells", None, &["/bin/sh"]);
    let who = Some(As { group: &gid, task: &st, parent: None });
    let shells: Vec<&str> = ["/bin/zsh", "/bin/bash"].into_iter().filter(|s| Path::new(s).exists()).collect();
    if shells.is_empty() {
        eprintln!("reboot_shell_reopens_safe_programs_and_only_prefills_others: no zsh/bash, skipped");
        return;
    }
    // Per shell: one pane in `less`, one in a long `sleep` (unique durations to find them).
    let mut cases = Vec::new();
    for (i, sh) in shells.iter().enumerate() {
        let name = Path::new(sh).file_name().unwrap().to_string_lossy().to_string();
        let viewer = e.spawn(who, &["-t", &format!("{name} less"), "--", sh]);
        let busy = e.spawn(who, &["-t", &format!("{name} busy"), "--", sh]);
        let secs = 3171 + i;
        e.send(&viewer.id, &format!("less {}", doc.display()));
        e.wait_log(&viewer.id, "BEFORE_CONTENT");
        e.send(&busy.id, &format!("sleep {secs}"));
        cases.push((name, viewer.id, busy.id, secs));
    }
    wait_snapshot(&e, "the foreground programs", |s| {
        cases.iter().all(|(_, v, b, _)| {
            snapshot_task(s, v).is_some_and(|t| t["foreground"]["argv"][0].as_str().is_some_and(|a| a.ends_with("less")))
                && snapshot_task(s, b).is_some_and(|t| t["foreground"]["argv"][0].as_str().is_some_and(|a| a.ends_with("sleep")))
        })
    });
    crash(&e);
    for (_, _, _, secs) in &cases {
        assert!(!pgrep(&format!("sleep {secs}")), "the crash should have ended sleep {secs}");
    }
    // The file changed while the computer was off: a reopened `less` shows the new content.
    std::fs::write(&doc, "AFTER_CONTENT\n").unwrap();

    let list = e.ok(&["resume", "--list"]);
    assert!(list.contains("reopen `less"), "{list}");
    assert!(list.contains("typed at the prompt, not run"), "{list}");
    e.ok(&["resume", "--yes"]);

    for (name, viewer, busy, secs) in &cases {
        e.wait_log(viewer, "AFTER_CONTENT");
        // The screen history was replayed before the reopened program drew (`logs` may show
        // only its alternate screen): the history the new daemon saves holds both.
        let scroll = e.runtime_dir().join(format!("state/current/scrollback/{viewer}.bin"));
        assert!(
            poll(Duration::from_secs(10), || {
                let h = String::from_utf8_lossy(&std::fs::read(&scroll).unwrap_or_default()).to_string();
                matches!((h.find("BEFORE_CONTENT"), h.find("restored after a restart")), (Some(x), Some(y)) if x < y)
            }),
            "[{name}] history replayed before the separator"
        );
        // Never run by itself ...
        e.wait_log(busy, &format!("sleep {secs}"));
        std::thread::sleep(Duration::from_millis(800));
        assert!(!pgrep(&format!("sleep {secs}")), "[{name}] `sleep {secs}` must not be run on restore");
        if name == "zsh" {
            // ... but waiting at the prompt: Enter runs it.
            e.ok(&["send", busy, " "]);
            assert!(
                poll(Duration::from_secs(10), || pgrep(&format!("sleep {secs}"))),
                "[zsh] Enter should run the pre-filled `sleep {secs}`"
            );
        } else {
            e.wait_log(busy, "previous command, not run");
        }
    }
    for (_, _, _, secs) in &cases {
        let _ = Command::new("pkill").args(["-f", &format!("sleep {secs}")]).status();
    }
}

/// `--discard` (the TUI's `d`) archives; work closed before the crash is not offered, and
/// neither is anything after a deliberate `agstew stop` / `restart`.
pub fn reboot_decline_archives_and_closed_or_stopped_work_is_not_offered() {
    let e = E2e::new("reboot-decline");
    let (g1, st1) = e.group_new("keep", None, &["/bin/sh"]);
    let who = Some(As { group: &g1, task: &st1, parent: None });
    let gone = e.spawn(who, &["-t", "closed before", "--", "/bin/sh"]);
    let kept = e.spawn(who, &["-t", "still open", "--", "/bin/sh"]);
    let (g2, _) = e.group_new("closed group", None, &["/bin/sh"]);
    e.ok(&["kill", &gone.id]);
    e.ok(&["group", "close", &g2]);
    wait_snapshot(&e, "the closed task and group gone", |s| {
        s["tasks"].as_array().is_some_and(|t| t.len() == 2) && snapshot_task(s, &kept.id).is_some()
    });
    crash(&e);

    let snap = restorable(&e).expect("offered");
    assert_eq!(snap.groups.len(), 1, "a closed group is not offered: {snap:?}");
    let ids: Vec<_> = snap.groups[0].tasks.iter().map(|t| t.id.clone()).collect();
    assert_eq!(ids, vec![st1.clone(), kept.id.clone()], "a closed task is not offered");

    let out = e.ok(&["resume", "--discard"]);
    assert!(out.contains("archived"), "{out}");
    assert!(restorable(&e).is_none());
    assert!(e.state().is_empty());
    let archive = e.runtime_dir().join("state/archive");
    let dirs: Vec<_> = std::fs::read_dir(&archive).unwrap().flatten().map(|d| d.path()).collect();
    assert!(
        dirs.iter().any(|d| d.to_string_lossy().ends_with("declined") && d.join("snapshot.json").exists()),
        "declined snapshot kept in the archive: {dirs:?}"
    );

    // A deliberate stop or restart closes everything: nothing to offer afterwards.
    e.group_new("after", None, &["/bin/sh"]);
    e.ok(&["stop"]);
    assert!(read_snapshot(&e)["clean_shutdown"].as_bool() == Some(true));
    assert!(restorable(&e).is_none(), "nothing is offered after `agstew stop`");
    e.group_new("again", None, &["/bin/sh"]);
    e.ok(&["restart", "--no-tui"]);
    assert!(restorable(&e).is_none(), "nothing is offered after `agstew restart`");

    // Partial restore: only the picked task (with its Main) comes back.
    let (g, st) = e.group_new("partial", None, &["/bin/sh"]);
    let who = Some(As { group: &g, task: &st, parent: None });
    let a = e.spawn(who, &["-t", "a", "--", "/bin/sh"]);
    let b = e.spawn(who, &["-t", "b", "--", "/bin/sh"]);
    wait_snapshot(&e, "three tasks", |s| s["tasks"].as_array().is_some_and(|t| t.len() == 3));
    crash(&e);
    let out = e.ok(&["resume", "--task", agstew_proto::short_task_id(&b.id), "--yes"]);
    assert!(out.contains("not restored is kept in"), "{out}");
    let ids: Vec<_> = e.group(&g).tasks.iter().map(|t| t.id.clone()).collect();
    assert_eq!(ids, vec![st.clone(), b.id.clone()], "only Main and the picked task");
    let g_now = e.group(&g);
    assert!(!g_now.card_grid.rows.iter().flatten().any(|t| t == &a.id), "no card left for {}", a.id);
    assert!(!g_now.session_columns.iter().any(|c| format!("{c:?}").contains(&format!("\"{}\"", a.id))));
}

/// A hot reload keeps its sessions and offers nothing; a corrupt or newer snapshot never
/// stops the daemon from starting.
pub fn reboot_snapshot_coexists_with_reload_and_survives_bad_files() {
    let e = E2e::new("reboot-files");
    let (g, st) = e.group_new("live", None, &["/bin/sh"]);
    e.send(&st, "echo BEFORE_RELOAD");
    e.wait_log(&st, "BEFORE_RELOAD");
    wait_snapshot(&e, "the group", |s| snapshot_task(s, &st).is_some());
    let out = e.ok(&["reload"]);
    assert!(out.contains("reload"), "{out}");
    assert!(restorable(&e).is_none(), "a reload hands the live sessions over: nothing to restore");
    assert_eq!(e.group(&g).tasks.len(), 1);
    e.send(&st, "echo AFTER_RELOAD");
    e.wait_log(&st, "AFTER_RELOAD");
    // The new daemon keeps saving (with the history it was handed).
    wait_snapshot(&e, "the reloaded daemon's pid", |s| {
        s["daemon_pid"].as_i64().is_some_and(alive) && snapshot_task(s, &st).is_some()
    });
    let scroll = e.runtime_dir().join(format!("state/current/scrollback/{st}.bin"));
    assert!(
        poll(Duration::from_secs(10), || {
            let s = std::fs::read(&scroll).unwrap_or_default();
            s.windows(12).any(|w| w == b"AFTER_RELOAD") && s.windows(13).any(|w| w == b"BEFORE_RELOAD")
        }),
        "history (from before and after the reload) keeps being saved"
    );

    // Corrupt file: the daemon starts, logs it and moves it aside.
    crash(&e);
    std::fs::write(snapshot_path(&e), b"{ not json").unwrap();
    assert!(restorable(&e).is_none(), "the unreadable file is not offered");
    assert!(e.ok(&["daemon", "status"]).contains("groups=0"));
    let archive = e.runtime_dir().join("state/archive");
    assert!(std::fs::read_dir(&archive).unwrap().flatten().any(|d| d.file_name().to_string_lossy().ends_with("unreadable")));
    assert!(e.ok(&["logs", "--daemon", "-n", "200"]).contains("unreadable"));

    // A snapshot from a newer agstew: left alone, with a clear message.
    let (_, st) = e.group_new("next", None, &["/bin/sh"]);
    wait_snapshot(&e, "the new group", |s| snapshot_task(s, &st).is_some());
    crash(&e);
    let mut v = read_snapshot(&e);
    v["schema"] = serde_json::json!(999);
    std::fs::write(snapshot_path(&e), v.to_string()).unwrap();
    let out = e.run(&["resume", "--list"]);
    assert_ne!(out.code, Some(0));
    assert!(out.stderr.contains("newer agstew"), "{out:?}");
    assert!(e.ok(&["daemon", "status"]).contains("groups=0"));
    assert!(e.runtime_dir().join("state/pending/snapshot.json").exists(), "kept for the newer agstew");
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

async fn tui_until(t: &mut agstew_tui::HeadlessTui, what: &str, mut cond: impl FnMut(&agstew_tui::HeadlessTui) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        t.tick().await.unwrap();
        if cond(t) {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "TUI never showed: {what}\n{}", t.text());
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}

/// The TUI asks first (before a fresh daemon gets its default WorkGroup): Space unchecks a
/// task, Enter restores the rest; `d` declines (archived) and the usual first group appears.
pub fn reboot_tui_asks_before_creating_a_group() {
    use agstew_tui::render::PromptModal;
    use crossterm::event::KeyCode;
    let e = E2e::new("reboot-tui");
    let (g, st) = e.group_new("work", None, &["/bin/sh"]);
    let who = Some(As { group: &g, task: &st, parent: None });
    let a = e.spawn(who, &["-t", "keep me", "--", "/bin/sh"]);
    let b = e.spawn(who, &["-t", "drop me", "--", "/bin/sh"]);
    wait_snapshot(&e, "three tasks", |s| s["tasks"].as_array().is_some_and(|t| t.len() == 3));
    crash(&e);
    e.ok(&["start", "--no-tui"]);

    block_on(async {
        let mut t = agstew_tui::HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 160, 48)
            .await
            .unwrap();
        tui_until(&mut t, "the restore dialog", |t| t.contains("Restore the session from before the restart?")).await;
        assert!(matches!(t.modal(), Some(PromptModal::Restore(_))));
        assert!(t.contains("keep me") && t.contains("drop me") && t.contains("[x]"), "{}", t.text());
        assert!(t.groups().is_empty(), "no group is created while it asks");
        // Rows: group, Main, keep me, drop me.
        for _ in 0..3 {
            t.key(KeyCode::Down).await.unwrap();
        }
        t.key(KeyCode::Char(' ')).await.unwrap();
        t.key(KeyCode::Enter).await.unwrap();
        tui_until(&mut t, "the restored group", |t| t.modal().is_none() && !t.groups().is_empty()).await;
        tui_until(&mut t, "the restored mark", |t| t.contains("RESTORED")).await;
    });
    let ids: Vec<_> = e.group(&g).tasks.iter().map(|t| t.id.clone()).collect();
    assert_eq!(ids, vec![st.clone(), a.id.clone()], "{} was unchecked", b.id);
    assert_eq!(e.state().len(), 1, "no extra first group after a restore");

    // Declined: archived, and the usual first group is created.
    wait_snapshot(&e, "the restored tasks", |s| s["tasks"].as_array().is_some_and(|t| t.len() == 2));
    crash(&e);
    e.ok(&["start", "--no-tui"]);
    block_on(async {
        let mut t = agstew_tui::HeadlessTui::attach(&e.sock, &e.project.display().to_string(), 160, 48)
            .await
            .unwrap();
        tui_until(&mut t, "the restore dialog", |t| matches!(t.modal(), Some(PromptModal::Restore(_)))).await;
        t.key(KeyCode::Char('d')).await.unwrap();
        tui_until(&mut t, "a fresh first group", |t| t.modal().is_none() && t.groups().len() == 1).await;
    });
    let groups = e.state();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].tasks.len(), 1, "a fresh group, not the old one");
    assert!(restorable(&e).is_none(), "declined: archived");
}

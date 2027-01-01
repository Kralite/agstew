//! One daemon per socket directory (`<socket dir>/daemon.lock`): a socket that cannot be
//! reached never leads to a second daemon, concurrent starts leave one, a live reload keeps
//! the lock and the listening socket, `restart` waits for the old daemon, a superseded daemon
//! stops writing, a pane never auto-starts its own daemon, and `stop --force` / `daemon status`
//! handle a running daemon whose socket is unreachable.

use crate::support::env::{poll, E2e};
use agstew_proto::{RpcRequest, RpcResponse};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn tests() -> Vec<crate::support::runner::Test> {
    crate::e2e_tests!("single_instance";
        held_lock_with_unreachable_socket_refuses_a_second_daemon_and_stop_force_stops_it,
        concurrent_daemon_runs_leave_exactly_one_daemon,
        status_calls_during_reloads_never_start_a_second_daemon,
        reload_onto_a_build_without_listener_handover_keeps_lock_and_sessions,
        pane_never_auto_starts_its_own_daemon,
        auto_started_daemon_runs_in_its_own_session_without_pane_env,
        restart_waits_for_a_slow_final_snapshot,
        superseded_daemon_neither_removes_the_new_socket_nor_writes_state,
        show_never_starts_a_daemon_and_says_why_it_cannot_reach_one,
    )
}

fn lock_file(e: &E2e) -> std::path::PathBuf {
    e.runtime_dir().join("daemon.lock")
}

/// The pid `daemon.lock` names.
fn lock_pid(e: &E2e) -> u32 {
    let text = std::fs::read_to_string(lock_file(e)).unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix("pid=")).and_then(|p| p.trim().parse().ok()).unwrap_or(0)
}

fn alive(pid: u32) -> bool {
    pid > 0 && unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
}

/// Pids of every `agstew … daemon run` process serving `sock`.
fn daemon_pids(sock: &Path) -> Vec<u32> {
    let out = Command::new("ps").args(["-ax", "-ww", "-o", "pid=,args="]).output().unwrap();
    let needle = format!("--socket {}", sock.display());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(&needle) && l.contains(" daemon run"))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A daemon that holds the lock but whose socket the caller may not reach (chmod 000 here, a
/// sandbox in real life): `daemon run` is refused naming the pid, `daemon status` says
/// `running but unreachable`, `stop` refuses, and `stop --force` (after checking the pid) stops it.
pub fn held_lock_with_unreachable_socket_refuses_a_second_daemon_and_stop_force_stops_it() {
    let e = E2e::new("lock-held");
    let (gid, _) = e.group_new("keep", None, &["/bin/sh"]);
    let pid = lock_pid(&e);
    assert!(alive(pid), "daemon.lock names the running daemon: {pid}");
    let lock_text = std::fs::read_to_string(lock_file(&e)).unwrap();
    assert!(lock_text.contains(&format!("socket={}", e.sock.display())) && lock_text.contains("version="), "{lock_text}");

    set_mode(&e.sock, 0o000);
    let t = Instant::now();
    let out = e.run(&["daemon", "run"]);
    let text = format!("{}{}", out.stdout, out.stderr);
    assert_ne!(out.code, Some(0), "{text}");
    assert!(text.contains(&format!("pid {pid}")) && text.contains("daemon.lock") && text.contains("left alone"), "{text}");
    assert!(t.elapsed() < Duration::from_secs(8), "an unreachable socket is not waited for: {:?}", t.elapsed());
    assert!(e.sock.exists(), "the socket is kept");

    let out = e.run(&["daemon", "status"]);
    assert_ne!(out.code, Some(0));
    assert!(out.stdout.starts_with("running but unreachable") && out.stdout.contains(&format!("pid={pid}")), "{out:?}");
    assert!(out.stderr.contains("stop --force"), "{out:?}");

    let out = e.run(&["stop"]);
    assert_ne!(out.code, Some(0), "plain stop refuses: {out:?}");
    assert!(out.stderr.contains(&format!("pid {pid}")), "{out:?}");

    // --force checks the pid first: a lock file naming another process is refused.
    let mut sleeper = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    std::fs::write(lock_file(&e), lock_text.replace(&format!("pid={pid}"), &format!("pid={}", sleeper.id()))).unwrap();
    let out = e.run(&["stop", "--force"]);
    assert_ne!(out.code, Some(0), "{out:?}");
    assert!(out.stderr.contains("refusing to signal") && out.stderr.contains("not an agstew daemon"), "{out:?}");
    assert!(alive(sleeper.id()) && alive(pid), "nobody was signalled");
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    std::fs::write(lock_file(&e), &lock_text).unwrap();
    assert_eq!(daemon_pids(&e.sock), vec![pid], "still exactly the one daemon");

    let out = e.ok(&["stop", "--force"]);
    assert!(out.contains("SIGTERM") && out.contains("stopped (--force)"), "{out}");
    assert!(poll(Duration::from_secs(10), || !alive(pid)), "daemon {pid} exited");
    assert!(!e.sock.exists(), "the daemon removed its own socket");
    assert!(e.ok(&["daemon", "status"]).starts_with("stopped"));
    // It saved its final snapshot: the group is offered at the next start.
    let list = e.ok(&["resume", "--list", "--json"]);
    assert!(list.contains("\"keep\"") || list.contains(&gid), "{list}");
}

/// Several `daemon run` at once on an empty directory: one daemon, the others exit 0.
pub fn concurrent_daemon_runs_leave_exactly_one_daemon() {
    let e = E2e::new("lock-race");
    let mut kids: Vec<_> = (0..4)
        .map(|_| e.cmd().args(["daemon", "run"]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap())
        .collect();
    assert!(poll(Duration::from_secs(15), || e.run(&["daemon", "status"]).stdout.starts_with("running")));
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut exited = 0;
    while Instant::now() < deadline {
        exited = 0;
        for k in kids.iter_mut() {
            if let Some(st) = k.try_wait().unwrap() {
                assert!(st.success(), "a losing `daemon run` exits quietly: {st}");
                exited += 1;
            }
        }
        if exited == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(exited, 3, "all but one exited");
    let survivors: Vec<u32> = kids.iter_mut().filter_map(|k| k.try_wait().unwrap().is_none().then(|| k.id())).collect();
    assert_eq!(survivors, vec![lock_pid(&e)], "the survivor holds the lock");
    e.group_new("one", None, &["/bin/sh"]);
    assert!(e.ok(&["daemon", "status"]).contains("groups=1"));
    assert!(e.ok(&["stop"]).contains("stopped"));
    for mut k in kids {
        let _ = k.kill();
        let _ = k.wait();
    }
}

/// `agstew status` in a tight loop while the daemon live-reloads several times: every call is
/// answered (the listening socket is handed over, never refusing), no second daemon appears,
/// the pid and the sessions stay.
pub fn status_calls_during_reloads_never_start_a_second_daemon() {
    let e = std::sync::Arc::new(E2e::new("lock-reload"));
    let (g, st) = e.group_new("live", None, &["/bin/sh"]);
    let pid = lock_pid(&e);
    let before = e.ok(&["daemon", "status"]);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hammers: Vec<_> = (0..3)
        .map(|_| {
            let (e, stop) = (std::sync::Arc::clone(&e), std::sync::Arc::clone(&stop));
            std::thread::spawn(move || {
                let (mut ok, mut failed) = (0, Vec::new());
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let out = e.run(&["status"]);
                    if out.code == Some(0) {
                        ok += 1;
                    } else {
                        failed.push(out.stderr);
                    }
                }
                (ok, failed)
            })
        })
        .collect();
    for _ in 0..3 {
        assert!(e.ok(&["reload"]).contains("sessions kept"));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for h in hammers {
        let (ok, failed) = h.join().unwrap();
        assert!(ok > 0 && failed.is_empty(), "status calls during reloads: {ok} ok, failed: {failed:?}");
    }
    assert_eq!(lock_pid(&e), pid, "same daemon process");
    assert_eq!(daemon_pids(&e.sock), vec![pid], "exactly one daemon");
    assert_eq!(e.ok(&["daemon", "status"]), before, "same groups / tasks");
    e.send(&st, "echo AFTER_RELOADS");
    e.wait_log(&st, "AFTER_RELOADS");
    assert_eq!(e.group(&g).tasks.len(), 1);
    let log = e.ok(&["logs", "--daemon", "-n", "200"]);
    assert!(log.contains("handing over daemon.lock and the listening socket"), "{log}");
}

/// A reload onto a build that does not take over the listener (an older agstew, faked by a
/// wrapper whose `daemon run --help` lacks the marker): only the lock is handed over, the new
/// image binds the socket again, the same process keeps every session.
pub fn reload_onto_a_build_without_listener_handover_keeps_lock_and_sessions() {
    let e = E2e::new("lock-old-build");
    let (g, st) = e.group_new("live", None, &["/bin/sh"]);
    let pid = lock_pid(&e);
    // This build advertises the hand-over (what a reloading daemon checks for).
    let help = e.ok(&["daemon", "run", "--help"]).split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(help.contains(agstew_server::HANDOFF_FDS_MARKER), "{help}");
    let real = Path::new(crate::support::env::AGSTEW).canonicalize().unwrap();
    let wrapper = e.script(
        "agstew-old",
        &format!("case \"$*\" in *--help*) echo 'older agstew'; exit 0;; esac\nexec \"{}\" \"$@\"\n", real.display()),
    );
    match e.rpc(RpcRequest::LiveRestart { exe: Some(wrapper) }) {
        RpcResponse::Ok => {}
        other => panic!("{other:?}"),
    }
    assert!(poll(Duration::from_secs(20), || {
        e.run(&["daemon", "status"]).stdout.contains("groups=1")
            && e.ok(&["logs", "--daemon", "-n", "100"]).contains("state and sessions restored")
    }));
    let log = e.ok(&["logs", "--daemon", "-n", "100"]);
    assert!(log.contains("an older build: handing over daemon.lock only"), "{log}");
    assert_eq!(lock_pid(&e), pid);
    assert_eq!(daemon_pids(&e.sock).len(), 1, "one daemon");
    // The lock stayed with the process: a second daemon is still refused / exits quietly.
    let out = e.run(&["daemon", "run"]);
    assert_eq!(out.code, Some(0), "the socket answers, so a second `daemon run` exits quietly: {out:?}");
    assert_eq!(daemon_pids(&e.sock).len(), 1);
    e.send(&st, "echo STILL_HERE");
    e.wait_log(&st, "STILL_HERE");
    assert_eq!(e.group(&g).tasks.len(), 1);
}

/// In an agstew pane ($AGSTEW_TASK_ID set, $AGSTEW_SOCKET = the target socket) a daemon that
/// cannot be reached is an error, never a reason to start one, whether the socket is missing
/// or stale. Another socket, or outside a pane, starts as before.
pub fn pane_never_auto_starts_its_own_daemon() {
    let e = E2e::new("pane-rule");
    let sock = e.sock.display().to_string();
    let in_pane = |args: &[&str]| {
        let out = e.cmd().env("AGSTEW_TASK_ID", "g1.t2").env("AGSTEW_SOCKET", &sock).args(args).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    for args in [&["group", "list"][..], &["start", "--no-tui"], &["reload", "--no-tui"], &["status"]] {
        let (code, err) = in_pane(args);
        assert_ne!(code, Some(0), "`agstew {}` in a pane must fail", args.join(" "));
        assert!(err.contains("agstew pane g1.t2") && err.contains("sandbox") && err.contains("left alone"), "{err}");
    }
    assert!(!e.sock.exists() && daemon_pids(&e.sock).is_empty(), "nothing started");
    // A stale socket file: still not touched from a pane.
    std::fs::create_dir_all(e.sock.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&e.sock).unwrap());
    let (code, err) = in_pane(&["group", "list"]);
    assert_ne!(code, Some(0), "{err}");
    assert!(e.sock.exists() && daemon_pids(&e.sock).is_empty(), "stale file kept, nothing started");

    // Another socket (a nested agstew) from the same pane starts normally.
    let other = e.root.join("nested/agstew.sock");
    let out = e
        .cmd()
        .env("AGSTEW_TASK_ID", "g1.t2")
        .env("AGSTEW_SOCKET", &sock)
        .arg("--socket")
        .arg(&other)
        .args(["start", "--no-tui"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(daemon_pids(&other).len(), 1);
    // Its settings live next to its socket, never in ~/.agstew/settings.json.
    let out = e.cmd().arg("--socket").arg(&other).args(["notify", "off"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(e.root.join("nested/settings.json").exists());
    assert!(!e.home.join(".agstew/settings.json").exists(), "the default socket's settings are untouched");
    assert_eq!(e.cmd().arg("--socket").arg(&other).arg("stop").output().unwrap().status.code(), Some(0));

    // Outside a pane: the stale socket is replaced by a fresh daemon.
    assert!(e.ok(&["start", "--no-tui"]).contains("running"));
    assert_eq!(daemon_pids(&e.sock).len(), 1);
}

/// A daemon auto-started from a pane-like environment runs in its own session and does not
/// pass the caller's pane identity, agent session id or sandbox markers on to its panes.
pub fn auto_started_daemon_runs_in_its_own_session_without_pane_env() {
    let e = E2e::new("daemon-env");
    let out = e
        .cmd()
        // A pane of another daemon (so the pane rule does not apply to this socket).
        .env("AGSTEW_SOCKET", e.root.join("outer/agstew.sock"))
        .env("AGSTEW_TASK_ID", "g9.t9")
        .env("AGSTEW_GROUP_ID", "g9")
        .env("AGSTEW_PARENT_ID", "g9.t1")
        .env("AGSTEW_ROLE", "worker")
        .env("AGSTEW_GUIDE", "OUTER_GUIDE")
        .env("CODEX_SANDBOX", "seatbelt")
        .env("CODEX_SANDBOX_NETWORK_DISABLED", "1")
        .env("CLAUDE_CODE_SESSION_ID", "OUTER_SESSION")
        .arg("--socket")
        .arg(&e.sock)
        .args(["start", "--no-tui"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let pid = lock_pid(&e);
    let ps = Command::new("ps").args(["-o", "pgid=", "-p", &pid.to_string()]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ps.stdout).trim(), pid.to_string(), "setsid: the daemon leads its own group");
    let (_, st) = e.group_new("env", None, &["/bin/sh", "-c", "env | sort; echo ENV_DONE; sleep 30"]);
    let log = e.wait_log(&st, "ENV_DONE");
    for leaked in ["g9.t9", "g9.t1", "OUTER_GUIDE", "CODEX_SANDBOX", "OUTER_SESSION", "outer/agstew.sock"] {
        assert!(!log.contains(leaked), "{leaked} leaked into the new daemon's pane:\n{log}");
    }
    assert!(log.contains(&format!("AGSTEW_TASK_ID={st}")), "{log}");
    assert!(log.contains("If an agstew command fails with `cannot reach the agstew daemon socket`, do not try to repair it"), "the guide rule reaches the pane: {log}");
}

/// `restart` while the old daemon takes long to save its final snapshot: the new daemon starts
/// only after the old one released the lock; the old one never removes the new socket and the
/// saved session is complete.
pub fn restart_waits_for_a_slow_final_snapshot() {
    let e = E2e::builder("slow-final").env("AGSTEW_E2E_SLOW_FINAL_SNAPSHOT_MS", "3000").build();
    let (g, _) = e.group_new("slow", None, &["/bin/sh"]);
    let old = lock_pid(&e);
    let t = Instant::now();
    assert!(e.ok(&["restart", "--no-tui"]).contains("restarted"));
    assert!(t.elapsed() >= Duration::from_millis(2800), "restart waited for the final snapshot: {:?}", t.elapsed());
    assert!(!alive(old) || poll(Duration::from_secs(5), || !alive(old)), "old daemon {old} exited");
    std::thread::sleep(Duration::from_millis(500));
    let new = lock_pid(&e);
    assert_ne!(new, old);
    assert_eq!(daemon_pids(&e.sock), vec![new], "exactly the new daemon");
    assert!(e.sock.exists() && e.ok(&["daemon", "status"]).starts_with("running"), "the new socket survived");
    let list = e.ok(&["resume", "--list", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!(v["ended_by"], "restart", "{list}");
    assert!(v["groups"].as_array().is_some_and(|gs| gs.iter().any(|x| x["id"] == g.as_str())), "{list}");
    let _ = std::fs::remove_dir_all(e.runtime_dir().join("state/pending"));
}

fn raw_rpc(stream: &mut std::os::unix::net::UnixStream, req: &RpcRequest) -> RpcResponse {
    let mut line = serde_json::to_vec(req).unwrap();
    line.push(b'\n');
    stream.write_all(&line).unwrap();
    let mut resp = String::new();
    BufReader::new(stream.try_clone().unwrap()).read_line(&mut resp).unwrap();
    serde_json::from_str(&resp).unwrap()
}

fn settings_change(on: bool) -> RpcRequest {
    RpcRequest::UpdateSettings {
        idle_threshold_ms: None,
        group_id: None,
        preferred_card_rows: None,
        theme: None,
        pin_new_tasks: None,
        blocked_escalation_ms: None,
        notifications_enabled: Some(on),
        save_screen_history: None,
        delegation_reminder: None,
        steward_picks_model: None,
        auto_approve: None,
    }
}

/// Someone deletes the socket and the lock file of a running daemon A, and daemon B starts:
/// A is superseded. Through a connection it still has, A neither writes settings nor
/// snapshots any more, and its exit (SIGTERM) leaves B's socket alone.
pub fn superseded_daemon_neither_removes_the_new_socket_nor_writes_state() {
    let e = E2e::new("superseded");
    e.group_new("a-group", None, &["/bin/sh"]);
    let a = lock_pid(&e);
    let mut conn = std::os::unix::net::UnixStream::connect(&e.sock).unwrap();
    assert!(matches!(raw_rpc(&mut conn, &RpcRequest::Ping), RpcResponse::Pong | RpcResponse::Ok));
    assert!(poll(Duration::from_secs(10), || e.runtime_dir().join("state/current/snapshot.json").exists()));

    std::fs::remove_file(&e.sock).unwrap();
    std::fs::remove_file(lock_file(&e)).unwrap();
    let mut b_proc = e.cmd().args(["daemon", "run"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    assert!(poll(Duration::from_secs(15), || lock_pid(&e) == b_proc.id() && e.run(&["daemon", "status"]).stdout.starts_with("running")));
    let current = e.runtime_dir().join("state/current/snapshot.json");
    let settings = e.home.join(".agstew/settings.json");
    let settings_before = std::fs::read(&settings).ok();

    // A still answers its old connection: its changes are not saved anywhere shared.
    assert!(matches!(raw_rpc(&mut conn, &settings_change(false)), RpcResponse::Settings { .. }));
    let create = RpcRequest::CreateGroup(agstew_proto::CreateGroupParams {
        name: "a-late".into(),
        root_dir: e.project.display().to_string(),
        steward_title: None,
        steward_agent: None,
        steward_command: Some(vec!["/bin/sh".into()]),
        rows: None,
        cols: None,
    });
    let _ = raw_rpc(&mut conn, &create);
    std::thread::sleep(Duration::from_secs(5)); // > two snapshot periods
    assert_eq!(std::fs::read(&settings).ok(), settings_before, "A wrote settings.json");
    let snap = std::fs::read_to_string(&current).unwrap_or_default();
    assert!(!snap.contains("a-group") && !snap.contains("a-late"), "A wrote state/current: {snap}");
    let log = e.ok(&["logs", "--daemon", "-n", "200"]);
    assert!(log.contains("no longer owns daemon.lock"), "{log}");

    drop(conn);
    unsafe { libc::kill(a as libc::pid_t, libc::SIGTERM) };
    assert!(poll(Duration::from_secs(10), || !alive(a)), "A exited");
    assert!(e.sock.exists(), "A removed B's socket");
    assert!(e.ok(&["daemon", "status"]).starts_with("running"), "B still answers");
    assert!(e.ok(&["stop"]).contains("stopped"));
    let _ = b_proc.wait();
}

/// `agstew show` never starts a daemon, and when it cannot reach one it says why the way every
/// other command does: none running (start the TUI), a pane of this socket (`cannot reach the
/// agstew daemon socket`, never a new daemon), or a socket the caller may not reach while a
/// daemon holds `daemon.lock` (its pid named).
pub fn show_never_starts_a_daemon_and_says_why_it_cannot_reach_one() {
    let e = E2e::new("show-unreachable");
    let png = e.project.join("pic.png");
    crate::support::write_png(&png, 4, 4);

    let none = e.fails(&["show", "pic.png"]);
    assert!(none.contains("no agstew daemon") && none.contains("start the TUI"), "{none}");
    let out = e
        .cmd()
        .env("AGSTEW_TASK_ID", "g1.t2")
        .env("AGSTEW_SOCKET", e.sock.display().to_string())
        .args(["show", "pic.png"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_ne!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("cannot reach the agstew daemon socket") && err.contains("agstew pane g1.t2"), "{err}");
    assert!(!e.sock.exists() && daemon_pids(&e.sock).is_empty(), "nothing started");

    e.group_new("keep", None, &["/bin/sh"]);
    let pid = lock_pid(&e);
    let mode = std::fs::metadata(&e.sock).unwrap().permissions().mode();
    set_mode(&e.sock, 0o000);
    let blocked = e.fails(&["show", "pic.png"]);
    set_mode(&e.sock, mode);
    assert!(
        blocked.contains("cannot reach the agstew daemon socket") && blocked.contains(&format!("pid {pid}")),
        "{blocked}"
    );
    assert_eq!(daemon_pids(&e.sock), vec![pid], "still the one daemon");
    assert!(e.ok(&["show", "pic.png"]).contains("pic.png"));
}

//! Daemon lifecycle, WorkGroup CRUD, detach persistence, install / hooks, `--help` contract,
//! diagnostics and error paths.

use crate::support::{as_task, runner::Test, E2e};
use std::time::Duration;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "lifecycle";
        daemon_autostart_status_restart_and_stop,
        unreachable_socket_is_never_removed_or_replaced,
        stale_socket_is_replaced_by_a_fresh_daemon,
        live_reload_keeps_sessions_mailboxes_layout_and_watchers,
        detach_persistence_and_group_crud,
        error_paths_fail_cleanly_without_killing_the_daemon,
        help_contract_covers_every_subcommand,
        install_into_isolated_home_is_idempotent_and_non_destructive,
        pane_environment_hooks_and_dynamic_context,
        diagnostic_logs,
    ]
}

pub fn daemon_autostart_status_restart_and_stop() {
    let e = E2e::new("daemon");
    assert!(e.ok(&["daemon", "status"]).starts_with("stopped"));

    // `start` without a TTY just ensures the daemon; `reload` with no daemon starts one.
    assert!(e.ok(&["start"]).contains("agstew daemon running at"));
    assert!(e.ok(&["stop"]).contains("stopped"));
    assert!(e.ok(&["reload"]).contains("agstew daemon started at"));
    assert!(e.ok(&["stop"]).contains("stopped"));

    // Any client command bootstraps the daemon at the default `$HOME/.agstew/agstew.sock`.
    assert_eq!(e.ok(&["group", "list"]).trim(), "");
    assert!(e.sock.exists(), "default socket should live under the isolated $HOME");
    assert!(e.ok(&["daemon", "status"]).contains("groups=0 tasks=0"));

    let (gid, _) = e.group_new("alpha", None, &["/bin/sh"]);
    e.spawn(None, &["-t", "sleeper", "--", "/bin/sh", "-c", "sleep 60"]);
    assert!(e.ok(&["daemon", "status"]).contains("groups=1 tasks=2"));

    // `restart` replaces the daemon: managed sessions are terminated, state starts fresh.
    assert!(e.ok(&["restart"]).contains("restarted") && e.ok(&["daemon", "status"]).contains("groups=0"));
    assert!(e.ok(&["restart", "--no-tui"]).contains("all sessions closed"));
    assert!(e.ok(&["daemon", "status"]).contains("groups=0 tasks=0"));
    assert!(e.fails(&["status", "--group", &gid, "t1"]).contains("not found"));

    assert!(e.ok(&["stop"]).contains("stopped"));
    assert!(!e.sock.exists(), "socket must be removed on stop");
    assert!(e.ok(&["daemon", "status"]).starts_with("stopped"));
    assert!(e.ok(&["stop"]).contains("not running"));
}

/// A socket the CLI may not reach (EPERM/EACCES, e.g. from a sandbox around the caller) may
/// belong to a live daemon: every command fails with a clear error, and none removes the socket
/// or starts a second daemon. Once it is reachable again, the same daemon answers.
pub fn unreachable_socket_is_never_removed_or_replaced() {
    use std::os::unix::fs::PermissionsExt;
    let e = E2e::new("socket-blocked");
    let (gid, _) = e.group_new("keep", None, &["/bin/sh"]);
    let set_mode = |m: u32| std::fs::set_permissions(&e.sock, std::fs::Permissions::from_mode(m)).unwrap();
    set_mode(0o000);
    for args in [&["status"][..], &["group", "list"], &["daemon", "start"], &["daemon", "status"], &["stop"]] {
        let out = e.run(args);
        let text = format!("{}{}", out.stdout, out.stderr);
        assert_ne!(out.code, Some(0), "`agstew {}` must fail: {text}", args.join(" "));
        assert!(text.contains("sandbox") && text.contains("left alone"), "`agstew {}`: {text}", args.join(" "));
        assert!(e.sock.exists(), "`agstew {}` removed the socket", args.join(" "));
    }
    // A directly started daemon refuses too, keeping the socket.
    let out = e.run(&["daemon", "run"]);
    assert_ne!(out.code, Some(0), "{out:?}");
    assert!(e.sock.exists());
    set_mode(0o700);
    let groups = e.state();
    assert!(groups.iter().any(|g| g.id == gid), "the original daemon must still serve its group: {groups:?}");
    assert!(e.ok(&["stop"]).contains("stopped"));
}

/// A leftover socket file nobody listens on (ECONNREFUSED) is stale: it is replaced.
pub fn stale_socket_is_replaced_by_a_fresh_daemon() {
    let e = E2e::new("socket-stale");
    std::fs::create_dir_all(e.sock.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&e.sock).unwrap());
    assert!(e.sock.exists());
    assert!(e.ok(&["daemon", "status"]).starts_with("stopped"));
    assert_eq!(e.ok(&["group", "list"]).trim(), "");
    assert!(e.ok(&["daemon", "status"]).starts_with("running"));
    assert!(e.ok(&["stop"]).contains("stopped"));
}

/// `agstew reload` is a live reload: the daemon re-execs in place and every session, PTY,
/// mailbox, layout and setting survives; an `agstew watch` started before it keeps streaming.
pub fn live_reload_keeps_sessions_mailboxes_layout_and_watchers() {
    let e = E2e::new("live-reload");
    let (g, s) = e.group_new("live", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);
    let ticker = e.spawn(
        Some(st),
        &["-t", "ticker", "--pin", "--", "/bin/sh", "-c", "echo PID=$$; i=0; while [ $i -lt 60 ]; do echo TICK_$i; i=$((i+1)); sleep 0.1; done; exit 5"],
    );
    let claude = e.spawn(Some(st), &["-t", "agent", "--agent", "claude"]);
    e.wait_log(&claude.id, "[fake:claude] READY");
    let pid_line = e.wait_log(&ticker.id, "TICK_3");
    let pid: String = pid_line.lines().find_map(|l| l.strip_prefix("PID=")).unwrap().trim().to_string();
    // Unread mail for a task nobody is watching (a watcher would flush and mark it read).
    e.ok_as(Some(st), &["report", "--to", &claude.id, "unread before reload"]);
    e.ok(&["layout", "move-session", "-g", &g, &ticker.id, "--col", "0"]);
    // Notifications (open and handled) survive the reload, ids included.
    e.ok_as(Some(st), &["notify", "raise", "--kind", "decision", "Pick a region", "eu or us?"]);
    let info = e.ok_as(Some(st), &["notify", "raise", "FYI", "--json"]);
    let info: Vec<agstew_proto::Notification> = serde_json::from_str(&info).unwrap();
    e.ok(&["notify", "resolve", &info[0].id.to_string(), "--by", "steward", "--reason", "seen"]);
    let notes_before = e.notifications(&g, true);
    assert_eq!(notes_before.len(), 2);
    let before_status = e.ok(&["daemon", "status"]);
    let before_layout = e.group(&g).session_columns;
    let watch = e.spawn_bg(Some(st), &["watch", "--persistent"]);
    e.wait_task(&s, "watcher attached", |t| t.waiting_on_mailbox);

    assert!(e.ok(&["reload"]).contains("sessions kept"));

    assert_eq!(e.ok(&["daemon", "status"]), before_status, "same groups / tasks");
    assert_eq!(e.group(&g).session_columns, before_layout, "layout survives");
    assert_eq!(e.notifications(&g, true), notes_before, "notifications survive");
    assert!(e.peek(&claude.id).iter().any(|m| m.body == "unread before reload"), "mailbox survives");
    // Same process, still producing output into the same PTY.
    let alive = std::process::Command::new("kill").args(["-0", &pid]).status().unwrap();
    assert!(alive.success(), "ticker pid {pid} survived the reload");
    e.wait_log(&ticker.id, "TICK_40");
    // Input still reaches PTYs, with each agent's submit key.
    e.send(&s, "echo AFTER_RESTART_$((1+1))");
    e.wait_log(&s, "\nAFTER_RESTART_2");
    e.send(&claude.id, "@print AGENT_AFTER_RESTART");
    e.wait_log(&claude.id, "\nAGENT_AFTER_RESTART");
    // The pre-reload watcher keeps streaming new events, and exit codes are still delivered.
    e.ok_as(Some(as_task(&g, &claude.id, Some(&s))), &["report", "report after reload"]);
    watch.wait_line("report after reload");
    let exit = watch.wait_line(&format!("event=exited from={}(ticker)", ticker.id));
    assert!(exit.contains("Process exited with code 5"), "{exit}");
    assert_eq!(e.task(&ticker.id).exit_code, Some(5));
    // The failed exit after the reload is a new notification, numbered after the old ones.
    let notes = e.notifications(&g, false);
    let failed = notes.iter().find(|n| n.task_id == ticker.id).expect("exit notification");
    assert_eq!(failed.title, "Exited with code 5");
    assert!(notes_before.iter().all(|n| n.id < failed.id), "{notes:?}");
}

pub fn detach_persistence_and_group_crud() {
    let e = E2e::new("groups");
    let (g1, s1) = e.group_new("alpha", None, &["/bin/sh"]);
    let (g2, s2) = e.group_new("beta", Some("claude"), &[]);
    assert_eq!((g1.as_str(), s1.as_str(), g2.as_str(), s2.as_str()), ("g1", "g1.t1", "g2", "g2.t1"));

    // Every CLI invocation is a separate, short-lived client: state lives only in the daemon.
    let w = e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "beta worker", "--", "/bin/sh"]);
    assert_eq!(w.group_id, g2);
    assert_eq!(w.parent_id.as_deref(), Some(s2.as_str()));
    e.ok(&["send", &s1, "echo STEWARD_ONE_ALIVE"]);
    e.wait_log(&s1, "STEWARD_ONE_ALIVE");

    let list = e.ok(&["group", "list"]);
    assert!(list.contains("g1\tname=\"alpha\"\ttasks=1\t"), "{list}");
    assert!(list.contains("session_cols=1"), "{list}");
    assert!(list.contains("g2\tname=\"beta\"\ttasks=2"), "{list}");

    e.ok(&["group", "rename", &g1, "alpha-renamed"]);
    assert_eq!(e.group(&g1).name, "alpha-renamed");

    // Status filtered by group, and env fallback ($AGSTEW_GROUP_ID) for `status`.
    let st = e.ok_as(Some(as_task(&g2, &s2, None)), &["status"]);
    assert!(st.contains("group=g2") && !st.contains("group=g1"), "{st}");
    assert!(st.contains("agent=claude"), "claude steward should be registered: {st}");

    // Closing a group terminates all of its sessions and removes it.
    e.ok(&["group", "close", &g2]);
    let state = e.state();
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].id, g1);
    assert!(e.fails(&["logs", &w.id]).contains("not found"));
    assert!(e.fails(&["group", "close", "g99"]).contains("not found"));
}

pub fn error_paths_fail_cleanly_without_killing_the_daemon() {
    let e = E2e::new("errors");
    let (g, s) = e.group_new("errs", None, &["/bin/sh"]);
    let quick = e.spawn(None, &["-t", "quick", "--", "/bin/sh", "-c", "exit 0"]);
    e.wait_task(&quick.id, "exited", |t| !t.alive);

    let unknown = e.fails(&["spawn", "-t", "x", "--agent", "gpt-cli"]);
    for known in ["shell", "claude", "agy", "codex", "opencode", "mybot"] {
        assert!(unknown.contains(known), "unknown-agent error should list `{known}`: {unknown}");
    }
    assert!(e.fails(&["spawn", "-t", "x", "-g", "g42", "--", "/bin/sh"]).contains("not found"));
    assert!(e.fails(&["update", "--task", &s, "--status", "sleepy"]).contains("invalid status"));
    assert!(e.fails(&["update", "--status", "done"]).contains("--task is required"));
    assert!(e.fails(&["report", "hello"]).contains("--task is required"));
    assert!(e.fails(&["kill", &s]).contains("cannot remove the primary steward"));
    assert!(e.fails(&["reply", &quick.id, "too late"]).contains("already exited"));
    assert!(e.fails(&["send", &quick.id, "too late"]).contains("already exited"));
    assert!(e.fails(&["logs"]).contains("task_id is required"));
    assert!(e.fails(&["report", "--task", "t999", "x"]).contains("not found"));
    assert!(e.fails(&["layout", "move-session", "-g", &g, "t999", "--col", "0"]).contains("not found"));
    assert!(e.fails(&["group", "new", "--name", "bad", "--dir", "/definitely/missing/dir"]).contains("does not exist"));

    // The daemon is still healthy after all of the above.
    assert!(e.ok(&["daemon", "status"]).contains("groups=1"));
}

pub fn help_contract_covers_every_subcommand() {
    let e = E2e::new("help");
    let root = e.ok(&["--help"]);
    for needle in [
        "AGSTEW_SOCKET",
        "AGSTEW_GROUP_ID",
        "AGSTEW_TASK_ID",
        "AGSTEW_PARENT_ID",
        "AGSTEW_ROLE",
        "agstew watch",
        "agstew wait --any",
        // agy's permission rule is only written by an explicit `agstew install`: say how to get it.
        "Run `agstew install` once to add the",
        "first launch never writes that file",
    ] {
        assert!(root.contains(needle), "root --help missing {needle:?}");
    }

    let cases: &[(&[&str], &[&str])] = &[
        (&["tui"], &["--dir"]),
        (&["install"], &["--skip-agy-hook", "command(agstew)", "never first launch", "asks you to approve"]),
        (&["stop"], &["--discard", "agstew resume", "Examples:"]),
        (&["start"], &["--no-tui"]),
        (&["restart"], &["--no-tui", "--discard", "agstew resume --yes"]),
        (&["reload"], &["--no-tui"]),
        (&["group", "new"], &["--name", "--dir", "--agent", "--json"]),
        (&["group", "list"], &["--json"]),
        (&["group", "rename"], &["<GROUP_ID>", "<NAME>"]),
        (&["group", "close"], &["<GROUP_ID>"]),
        (
            &["spawn"],
            &["--title", "--agent", "--prompt", "--worktree", "--pin", "--parent", "$AGSTEW_GROUP_ID", "$AGSTEW_TASK_ID", "Examples:"],
        ),
        (&["card"], &["--title", "--status", "--summary", "$AGSTEW_TASK_ID", "agstew update"]),
        (&["update"], &["--check", "--no-reload", "agstew card", "AGSTEW_UPDATE_API", "SHA-256", "AGSTEW_UPDATE_CURRENT", "local development build"]),
        (&["report"], &["--status", "--to", "$AGSTEW_PARENT_ID", "Examples:"]),
        (&["watch"], &["--persistent", "--from", "--json", "exits 0", "status=idle"]),
        (&["wait"], &["--any", "--all", "--timeout", "--from", "WaitMsBeforeAsync: 500"]),
        (
            &["screenshot"],
            &[
                "--group",
                "--size",
                "--format",
                "--output",
                "--script",
                "--timeout",
                "Read-only",
                "DRIVES",
                "wait:TEXT",
                "key:C-b",
                "Examples:",
            ],
        ),
        (&["status"], &["--group", "--json"]),
        (&["inbox"], &["--peek", "--json"]),
        (&["logs"], &["--tail", "--crash", "--daemon", "--tui"]),
        (&["reply"], &["--from", "waiting_mailbox", "agstew send"]),
        (&["send"], &["--no-enter", "--submit-key", "--no-reminder", "cmd+enter", "keybindings.json"]),
        (&["pin"], &["<TASK_ID>"]),
        (&["unpin"], &["<TASK_ID>"]),
        (&["layout", "move-card"], &["--index"]),
        (&["layout", "move-session"], &["--col", "--split-index"]),
        (&["kill"], &["--cleanup-worktree"]),
        (&["install"], &["--bin-dir", "--agy-hooks-path", "--skip-agy-hook"]),
        (&["agents"], &["--json", "agents/<id>.json"]),
        (&["context"], &["--agent"]),
        (&["prefs"], &["~/.agstew/preferences.md", "~/.agstew/projects/", "take precedence", "secrets", "worktree", "Examples:"]),
        (&["prefs", "show"], &["--global", "--project", "--dir", "--json"]),
        (&["prefs", "append"], &["--global", "--project", "--dir", "stdin", "list item"]),
        (&["prefs", "set"], &["stdin", ".bak"]),
        (&["prefs", "edit"], &["$EDITOR"]),
        (&["prefs", "clear"], &[".bak"]),
        (&["notify", "raise"], &["--kind", "--task", "$AGSTEW_TASK_ID"]),
        (&["notify", "resolve"], &["--by", "--reason"]),
        (&["notify"], &["agstew notify off", "agstew notify status", "~/.agstew/settings.json", "notifications: off"]),
        (&["notify", "off"], &["--json"]),
        (&["notify", "on"], &["--json"]),
        (&["notify", "status"], &["\"enabled\": bool"]),
    ];
    for (sub, needles) in cases {
        let mut args: Vec<&str> = sub.to_vec();
        args.push("--help");
        let out = e.ok(&args);
        assert!(out.contains("Usage:"), "`agstew {} --help` has no usage line", sub.join(" "));
        for n in *needles {
            assert!(out.contains(n), "`agstew {} --help` should mention {n:?}:\n{out}", sub.join(" "));
        }
    }
    assert!(!e.sock.exists(), "--help must never bootstrap the daemon");
}

pub fn install_into_isolated_home_is_idempotent_and_non_destructive() {
    let e = E2e::new("install");
    // A pre-existing user hook must survive the merge.
    let hooks = e.home.join(".gemini/config/hooks.json");
    std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    std::fs::write(&hooks, r#"{"user-hook":{"SessionStart":[{"type":"command","command":"echo hi"}]}}"#).unwrap();

    // agy's own settings: the sandbox allow rule is merged in, everything else stays.
    let agy_settings = e.home.join(".gemini/antigravity-cli/settings.json");
    std::fs::write(
        &agy_settings,
        r#"{"colorScheme":"tokyo night","permissions":{"allow":["command(git)"],"deny":["command(sudo)"]}}"#,
    )
    .unwrap();

    let out = e.ok(&["install"]);
    assert!(out.contains("installed binary:"), "{out}");
    assert!(out.contains("registered agy host hook"), "{out}");
    assert!(out.contains("allowed `agstew` in agy's terminal sandbox (command(agstew))"), "{out}");
    let settings_raw = std::fs::read_to_string(&agy_settings).unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings_raw).unwrap();
    assert_eq!(settings["colorScheme"], "tokyo night", "{settings_raw}");
    assert_eq!(settings["permissions"]["allow"], serde_json::json!(["command(git)", "command(agstew)"]), "{settings_raw}");
    assert_eq!(settings["permissions"]["deny"], serde_json::json!(["command(sudo)"]), "{settings_raw}");
    let installed = e.home.join(".local/bin/agstew");
    assert!(installed.exists());
    let v = std::process::Command::new(&installed).arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&v.stdout).starts_with("agstew "), "installed binary must run");

    let zshrc = std::fs::read_to_string(e.home.join(".zshrc")).unwrap();
    assert_eq!(zshrc.matches(".local/bin").count(), 1);

    let merged: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&hooks).unwrap()).unwrap();
    assert!(merged.get("user-hook").is_some(), "existing hooks must be preserved: {merged}");
    let cmd = merged["agstew-session-context"]["SessionStart"][0]["command"].as_str().unwrap();
    assert!(cmd.ends_with("hook session-start") && cmd.contains(".local/bin/agstew"), "{cmd}");

    let shims = e.runtime_dir().join("shims");
    for bin in ["claude", "agy", "codex", "opencode", "mybot"] {
        let body = std::fs::read_to_string(shims.join(bin)).unwrap_or_else(|_| panic!("missing shim {bin}"));
        assert!(body.contains(&format!(" shim {bin} \"$@\"")), "{bin} shim: {body}");
    }
    assert!(e.runtime_dir().join("zdotdir/.zshrc").exists());

    // Idempotent: no duplicate PATH line, hooks still a single entry, agy settings untouched.
    let again = e.ok(&["install"]);
    assert!(!again.contains("allowed `agstew` in agy's terminal sandbox"), "{again}");
    assert_eq!(std::fs::read_to_string(&agy_settings).unwrap(), settings_raw, "the rule is added once");
    let zshrc = std::fs::read_to_string(e.home.join(".zshrc")).unwrap();
    assert_eq!(zshrc.matches(".local/bin").count(), 1, "install must not duplicate PATH lines");

    // `--skip-agy-hook` + custom bin dir leaves an explicit hooks path untouched.
    let custom_hooks = e.root.join("custom-hooks.json");
    let out = e.ok(&[
        "install",
        "--bin-dir",
        e.root.join("alt-bin").to_str().unwrap(),
        "--agy-hooks-path",
        custom_hooks.to_str().unwrap(),
        "--skip-agy-hook",
    ]);
    assert!(!out.contains("registered agy host hook"));
    assert!(!custom_hooks.exists());
    // ... and agy's settings: without the rule, `--skip-agy-hook` does not add it; a file that
    // is not plain JSON is reported and left as it is by a normal install.
    std::fs::write(&agy_settings, r#"{"permissions":{"allow":[]}}"#).unwrap();
    e.ok(&["install", "--bin-dir", e.root.join("alt-bin").to_str().unwrap(), "--skip-agy-hook"]);
    assert_eq!(std::fs::read_to_string(&agy_settings).unwrap(), r#"{"permissions":{"allow":[]}}"#);
    std::fs::write(&agy_settings, "// mine\n{}").unwrap();
    let odd = e.run(&["install", "--bin-dir", e.root.join("alt-bin").to_str().unwrap()]);
    assert_eq!(odd.code, Some(0), "an unreadable agy settings file must not fail install: {}", odd.stderr);
    assert!(odd.stderr.contains("was not changed"), "{}", odd.stderr);
    assert_eq!(std::fs::read_to_string(&agy_settings).unwrap(), "// mine\n{}");
    assert!(e.root.join("alt-bin/agstew").exists());
}

pub fn pane_environment_hooks_and_dynamic_context() {
    let e = E2e::new("pane-env");

    // Outside agstew panes: hook and context inject nothing.
    assert_eq!(e.ok(&["hook", "session-start"]).trim(), "{}");
    assert_eq!(e.ok(&["context", "--agent", "codex"]).trim(), "");

    let (g, s) = e.group_new("env", None, &["/bin/sh"]);
    let probe = e.script(
        "probe.sh",
        r#"env | grep '^AGSTEW_' | sort
echo "PATH_HEAD=${PATH%%:*}"
agstew hook session-start
agstew context --agent codex
sleep 30"#,
    );
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "probe", "--", "/bin/sh", &probe]);
    let logs = e.wait_log(&w.id, "[agstew worker · codex]");
    let rt = e.runtime_dir();
    for expected in [
        format!("AGSTEW_SOCKET={}", e.sock.display()),
        format!("AGSTEW_GROUP_ID={g}"),
        format!("AGSTEW_TASK_ID={}", w.id),
        format!("AGSTEW_PARENT_ID={s}"),
        "AGSTEW_ROLE=worker".to_string(),
        format!("AGSTEW_SHIMS_DIR={}", rt.join("shims").display()),
        format!("PATH_HEAD={}", rt.join("shims").display()),
    ] {
        assert!(logs.contains(&expected), "pane env missing {expected:?}:\n{logs}");
    }
    assert!(logs.contains("injectSteps"), "agy SessionStart hook should inject inside panes:\n{logs}");
    assert!(logs.contains("[agstew worker · agy]"), "{logs}");
    assert!(logs.contains(&format!("parent={s}")), "{logs}");

    // The steward pane gets ROLE=steward and the steward flavour of the guide.
    e.ok(&["send", &s, "echo ROLE=$AGSTEW_ROLE; agstew context --agent claude"]);
    let st = e.wait_log(&s, "[agstew steward · claude]");
    assert!(st.contains("ROLE=steward"), "{st}");
}

pub fn diagnostic_logs() {
    let e = E2e::new("diag-logs");
    assert!(e.ok(&["logs", "--crash"]).contains("(no entries"));
    let (_, _) = e.group_new("diag", None, &["/bin/sh"]);
    e.spawn(None, &["-t", "noted", "--", "/bin/sh", "-c", "sleep 5"]);
    let daemon = e.ok(&["logs", "--daemon", "-n", "50"]);
    assert!(daemon.contains("agstew daemon listening"), "{daemon}");
    assert!(daemon.contains("created workgroup id=g1 steward=g1.t1"), "{daemon}");
    assert!(daemon.contains("spawned task id=g1.t2 group=g1 title=\"noted\""), "{daemon}");
    let json: Vec<String> = serde_json::from_str(&e.ok(&["logs", "--daemon", "--json", "-n", "3"])).unwrap();
    assert_eq!(json.len(), 3);
    std::thread::sleep(Duration::from_millis(10));
}

use agstew_proto::{
    CardMoveTarget, CreateGroupParams, MailboxKind, ReplyTaskParams, ReportTaskParams, RpcRequest,
    RpcResponse, SessionMoveTarget, SpawnTaskParams, TaskStatus, WaitEventsParams,
};
use agstew_server::{run_uds_daemon, UdsClient};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let dir = PathBuf::from("/tmp").join(format!("agstew-{prefix}-{}-{millis}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn e2e_daemon_detach_mailbox_watch_wait_logs_layout_and_worktree() {
    let base_dir = unique_temp_dir("e2e");
    let repo_dir = base_dir.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Initialize a real temporary git repo so we can also test on-demand Git Worktree isolation
    assert!(Command::new("git")
        .arg("init")
        .current_dir(&repo_dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.email", "test@agstew.local"])
        .current_dir(&repo_dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["config", "user.name", "agstew-test"])
        .current_dir(&repo_dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(repo_dir.join("hello.txt"), "initial\n").unwrap();
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo_dir)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(&repo_dir)
        .status()
        .unwrap()
        .success());

    let socket_path = base_dir.join("agstew.sock");
    let daemon_sock = socket_path.clone();
    let daemon_handle = tokio::spawn(async move {
        run_uds_daemon(daemon_sock).await.unwrap();
    });

    // Wait for UDS socket to bind
    for _ in 0..40 {
        if UdsClient::connect(&socket_path).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 1. Client #1 connects, creates a WorkGroup, then disconnects (simulating TUI detach)
    let (group_id, steward_id) = {
        let mut client1 = UdsClient::connect(&socket_path).await.unwrap();
        let resp = client1
            .request(&RpcRequest::CreateGroup(CreateGroupParams {
                name: "core-group".into(),
                root_dir: repo_dir.to_string_lossy().to_string(),
                steward_title: Some("Main Steward".into()),
                steward_agent: None,
                steward_command: Some(vec!["/bin/sh".into()]),
                rows: Some(24),
                cols: Some(80),
            }))
            .await
            .unwrap();
        match resp {
            RpcResponse::GroupCreated { group } => {
                assert_eq!(group.card_grid.rows, vec![vec![group.steward_id.clone()]]);
                assert_eq!(group.session_columns.len(), 1);
                assert_eq!(group.session_columns[0].panes[0].task_id, group.steward_id);
                (group.id, group.steward_id)
            }
            other => panic!("unexpected response: {:?}", other),
        }
    }; // client1 dropped (detached!)

    // 2. Reconnect Client #2 + open a `watch` stream client (Claude Code `Monitor` simulation)
    let mut client2 = UdsClient::connect(&socket_path).await.unwrap();
    let mut watch_client = UdsClient::connect(&socket_path).await.unwrap();
    watch_client
        .start_watch(Some(group_id.clone()), Some(steward_id.clone()))
        .await
        .unwrap();

    // 3. Spawn Worker #1 (plain shell outputting ANSI escape sequences, then exiting 0)
    let worker1_id = match client2
        .request(&RpcRequest::SpawnTask(SpawnTaskParams {
            group_id: Some(group_id.clone()),
            parent_id: Some(steward_id.clone()),
            title: "ANSI Build Task".into(),
            summary: None,
            agent: None,
            prompt: None,
            model: None,
            effort: None,
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '\\033[32mBUILD_OK\\033[0m\\nSECOND_LINE\\n'".into(),
            ],
            cwd: None,
            worktree: None,
            pin: true,
            placement: None,
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::TaskSpawned { task } => task.id,
        other => panic!("unexpected: {:?}", other),
    };

    // Watch stream automatically receives the process exit notification!
    let exit_ev = tokio::time::timeout(Duration::from_secs(5), watch_client.next_watch_event())
        .await
        .expect("timed out waiting for watch exit event")
        .unwrap()
        .unwrap();
    assert_eq!(exit_ev.from_task_id, worker1_id);
    assert_eq!(exit_ev.kind, MailboxKind::Exited);
    assert_eq!(exit_ev.status, TaskStatus::Done);

    // Because worker1 was the only live subtask and exited, `watch` must close immediately (no 30-min orphan Monitor)!
    let watch_eof = tokio::time::timeout(Duration::from_secs(2), watch_client.next_watch_event())
        .await
        .expect("watch stream should terminate immediately once last subtask exits")
        .unwrap();
    assert!(watch_eof.is_none(), "expected watch stream EOF, got {:?}", watch_eof);

    // Re-arm a fresh watch client for the next batch of subtasks
    let mut watch_client = UdsClient::connect(&socket_path).await.unwrap();
    watch_client
        .start_watch(Some(group_id.clone()), Some(steward_id.clone()))
        .await
        .unwrap();

    // Check ANSI-stripped plain-text logs --tail
    if let RpcResponse::Logs { lines, .. } = client2
        .request(&RpcRequest::GetLogs {
            task_id: worker1_id.clone(),
            tail: 10,
        })
        .await
        .unwrap()
    {
        assert!(
            lines.iter().any(|l| l == "BUILD_OK"),
            "expected stripped BUILD_OK in {:?}",
            lines
        );
        assert!(lines.iter().any(|l| l == "SECOND_LINE"));
    } else {
        panic!("expected Logs response");
    }

    // 4. Spawn Worker #2 WITH isolated Git Worktree (`--worktree feat-auth`)
    let worker2 = match client2
        .request(&RpcRequest::SpawnTask(SpawnTaskParams {
            group_id: Some(group_id.clone()),
            parent_id: Some(steward_id.clone()),
            title: "Auth Worker".into(),
            summary: Some("Implementing auth".into()),
            agent: None,
            prompt: None,
            model: None,
            effort: None,
            command: vec!["/bin/sh".into()],
            cwd: None,
            worktree: Some("feat-auth".into()),
            pin: false,
            placement: None,
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::TaskSpawned { task } => task,
        other => panic!("unexpected: {:?}", other),
    };
    assert_eq!(worker2.worktree_name.as_deref(), Some("feat-auth"));
    assert!(worker2.cwd.contains(".agstew/worktrees/feat-auth"));
    assert!(PathBuf::from(&worker2.cwd).exists());
    assert!(!worker2.pinned);

    // Preview Pane test: clicking unpinned worker2 opens it in `preview_task_id`, and pinning promotes it!
    if let RpcResponse::GroupCreated { group } = client2
        .request(&RpcRequest::SetPreview {
            group_id: group_id.clone(),
            task_id: Some(worker2.id.clone()),
        })
        .await
        .unwrap()
    {
        assert_eq!(group.preview_task_id.as_deref(), Some(worker2.id.as_str()));
    } else {
        panic!("expected GroupCreated from SetPreview");
    }
    client2
        .request(&RpcRequest::SetPin {
            task_id: worker2.id.clone(),
            pinned: true,
        })
        .await
        .unwrap();
    if let RpcResponse::State { groups, .. } = client2
        .request(&RpcRequest::GetState {
            group_id: Some(group_id.clone()),
        })
        .await
        .unwrap()
    {
        assert!(
            groups[0].preview_task_id.is_none(),
            "pinning a previewed task must auto-promote and clear preview_task_id"
        );
    }

    // 5. Bidirectional Event Mailbox: Worker #2 reports BLOCKED and waits for Steward's reply
    let _ = client2
        .request(&RpcRequest::ReportTask(ReportTaskParams {
            from_task_id: worker2.id.clone(),
            to_task_id: None,
            status: Some(TaskStatus::Blocked),
            message: "Use Ed25519 or RS256?".into(),
        }))
        .await
        .unwrap();

    // Steward's `watch` stream immediately wakes with the report
    let report_ev = tokio::time::timeout(Duration::from_secs(3), watch_client.next_watch_event())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report_ev.from_task_id, worker2.id);
    assert_eq!(report_ev.status, TaskStatus::Blocked);
    assert_eq!(report_ev.body, "Use Ed25519 or RS256?");

    // Worker #2 waits asynchronously on its mailbox while Steward sends `reply`
    let sock_for_worker = socket_path.clone();
    let w2_id = worker2.id.clone();
    let worker_wait = tokio::spawn(async move {
        let mut w_client = UdsClient::connect(&sock_for_worker).await.unwrap();
        w_client
            .request(&RpcRequest::WaitEvents(WaitEventsParams {
                target_task_id: Some(w2_id),
                group_id: None,
                filter_from_task_id: None,
                wait_all_children: false,
                timeout_ms: Some(3000),
            }))
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(40)).await;
    let _ = client2
        .request(&RpcRequest::ReplyTask(ReplyTaskParams {
            from_task_id: Some(steward_id.clone()),
            to_task_id: worker2.id.clone(),
            message: "Use Ed25519".into(),
        }))
        .await
        .unwrap();

    if let RpcResponse::Inbox { messages } = worker_wait.await.unwrap() {
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].kind, MailboxKind::Reply);
        assert_eq!(messages[0].body, "Use Ed25519");
    } else {
        panic!("expected Inbox messages");
    }

    // 6. Test flat card reorder & Lower Session vertical Split!
    // Card order is steward, worker1, worker2; moving worker2 before worker1 reorders the sequence.
    if let RpcResponse::GroupCreated { group } = client2
        .request(&RpcRequest::MoveCard {
            group_id: group_id.clone(),
            task_id: worker2.id.clone(),
            target: CardMoveTarget::ToRow { row: 0, index: 1 },
        })
        .await
        .unwrap()
    {
        assert_eq!(group.card_grid.rows.len(), 1);
        assert_eq!(
            group.card_grid.rows[0],
            vec![steward_id.clone(), worker2.id.clone(), worker1_id.clone()]
        );
    } else {
        panic!("expected updated group");
    }

    // Drag worker2 into column 1 vertically split below worker1!
    if let RpcResponse::GroupCreated { group } = client2
        .request(&RpcRequest::MoveSession {
            group_id: group_id.clone(),
            task_id: worker2.id.clone(),
            target: SessionMoveTarget::SplitInColumn {
                col_index: 1,
                pane_index: 1,
            },
        })
        .await
        .unwrap()
    {
        assert_eq!(group.session_columns.len(), 2);
        assert_eq!(group.session_columns[0].panes.len(), 1);
        assert_eq!(group.session_columns[1].panes.len(), 2);
    } else {
        panic!("expected updated group");
    }

    // 7. Verify follow-up `reply` auto-forwards to PTY when live subtask is NOT waiting on mailbox,
    //    AND verify real-time PTY output activity switches Steward status to Running, plus Scrollback!
    let _ = client2
        .request(&RpcRequest::ReplyTask(ReplyTaskParams {
            from_task_id: Some(steward_id.clone()),
            to_task_id: worker2.id.clone(),
            message: "echo AUTO_FORWARD_FOLLOWUP_88".into(),
        }))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    if let RpcResponse::Logs { lines, .. } = client2
        .request(&RpcRequest::GetLogs {
            task_id: worker2.id.clone(),
            tail: 20,
        })
        .await
        .unwrap()
    {
        assert!(
            lines.iter().any(|l| l.contains("AUTO_FORWARD_FOLLOWUP_88")),
            "expected non-waiting interactive subtask to execute auto-forwarded reply in PTY, got {:?}",
            lines
        );
    }

    // Steward activity detection: writing a command into Steward makes Steward status Running!
    client2
        .request(&RpcRequest::SendInput {
            task_id: steward_id.clone(),
            text: "for i in $(seq 1 40); do echo LINE_$i; done".into(),
            press_enter: true,
            submit_key_override: None,
            no_report_reminder: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    if let RpcResponse::State { groups, .. } = client2
        .request(&RpcRequest::GetState {
            group_id: Some(group_id.clone()),
        })
        .await
        .unwrap()
    {
        let st = groups[0]
            .tasks
            .iter()
            .find(|t| t.id == steward_id)
            .unwrap();
        assert_eq!(st.status, TaskStatus::Running);
    }

    // Scrollback verification on Steward's 24-row PTY after 40 lines printed
    client2
        .request(&RpcRequest::ScrollPty {
            task_id: steward_id.clone(),
            delta_lines: 10,
        })
        .await
        .unwrap();
    if let RpcResponse::Screens { screens } = client2
        .request(&RpcRequest::GetScreens {
            task_ids: vec![steward_id.clone()],
        })
        .await
        .unwrap()
    {
        assert!(
            screens[0].scrollback_offset > 0,
            "expected positive scrollback offset after 40 lines in 24-row PTY"
        );
    }

    // 8. Kill worker2 with `--cleanup-worktree`: verify managed worktree directory is removed
    //    AND verify the active `Monitor` (`watch_client`) closes immediately without an event.
    let wt_dir = PathBuf::from(&worker2.cwd);
    client2
        .request(&RpcRequest::KillTask {
            task_id: worker2.id.clone(),
            cleanup_worktree: true,
        })
        .await
        .unwrap();
    assert!(!wt_dir.exists(), "worktree should have been cleaned up");

    // A user-initiated close emits no mailbox event (the steward should not comment on it);
    // the watch stream simply ends because no watched subtask remains.
    let closed_eof = tokio::time::timeout(Duration::from_secs(2), watch_client.next_watch_event())
        .await
        .expect("watch stream must exit 0 immediately when last live subtask is closed")
        .unwrap();
    assert!(closed_eof.is_none());

    // 8. Shutdown daemon cleanly
    client2.request(&RpcRequest::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), daemon_handle)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&base_dir);
}

/// A `status=done` report must not wake the steward while the reporting worker is still printing
/// its trailing output (e.g. Claude Code writing its final answer right after the report tool call).
#[tokio::test]
async fn done_report_wakeup_waits_for_worker_output_to_settle() {
    let base_dir = unique_temp_dir("settle");
    let socket_path = base_dir.join("agstew.sock");
    let daemon_sock = socket_path.clone();
    let daemon_handle = tokio::spawn(async move {
        run_uds_daemon(daemon_sock).await.unwrap();
    });
    for _ in 0..40 {
        if UdsClient::connect(&socket_path).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let mut client = UdsClient::connect(&socket_path).await.unwrap();
    let (group_id, steward_id) = match client
        .request(&RpcRequest::CreateGroup(CreateGroupParams {
            name: "settle".into(),
            root_dir: base_dir.to_string_lossy().to_string(),
            steward_title: None,
            steward_agent: None,
            steward_command: Some(vec!["/bin/sh".into()]),
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::GroupCreated { group } => (group.id, group.steward_id),
        other => panic!("unexpected: {:?}", other),
    };

    // Worker keeps streaming output (simulates an agent still writing its final answer).
    let worker_id = match client
        .request(&RpcRequest::SpawnTask(SpawnTaskParams {
            group_id: Some(group_id.clone()),
            parent_id: Some(steward_id.clone()),
            title: "Chatty".into(),
            summary: None,
            agent: None,
            prompt: None,
            model: None,
            effort: None,
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "while true; do echo tick; sleep 0.2; done".into(),
            ],
            cwd: None,
            worktree: None,
            pin: false,
            placement: None,
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::TaskSpawned { task } => task.id,
        other => panic!("unexpected: {:?}", other),
    };

    let mut watch_client = UdsClient::connect(&socket_path).await.unwrap();
    watch_client
        .start_watch(Some(group_id.clone()), Some(steward_id.clone()))
        .await
        .unwrap();

    client
        .request(&RpcRequest::ReportTask(ReportTaskParams {
            from_task_id: worker_id.clone(),
            to_task_id: None,
            status: Some(TaskStatus::Done),
            message: "final result".into(),
        }))
        .await
        .unwrap();

    // Still printing: the done wake-up is held back.
    assert!(
        tokio::time::timeout(Duration::from_secs(3), watch_client.next_watch_event())
            .await
            .is_err(),
        "done report must not be delivered while the worker is still printing"
    );

    // Once the worker goes away its output has settled and the report arrives (before the exit event).
    client
        .request(&RpcRequest::KillTask {
            task_id: worker_id.clone(),
            cleanup_worktree: false,
        })
        .await
        .unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), watch_client.next_watch_event())
        .await
        .expect("held done report should be delivered after the worker settles")
        .unwrap()
        .unwrap();
    assert_eq!(ev.from_task_id, worker_id);
    assert_eq!(ev.kind, MailboxKind::Report);
    assert_eq!(ev.status, TaskStatus::Done);

    daemon_handle.abort();
}

/// A worker that works for a while and then goes quiet WITHOUT `agstew report` still wakes the
/// steward: `watch` streams `event=status status=idle` (once per busy period).
#[tokio::test]
async fn idle_worker_without_report_emits_status_event() {
    let base_dir = unique_temp_dir("idle");
    let socket_path = base_dir.join("agstew.sock");
    let daemon_sock = socket_path.clone();
    let daemon_handle = tokio::spawn(async move {
        run_uds_daemon(daemon_sock).await.unwrap();
    });
    for _ in 0..40 {
        if UdsClient::connect(&socket_path).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut client = UdsClient::connect(&socket_path).await.unwrap();
    let (group_id, steward_id) = match client
        .request(&RpcRequest::CreateGroup(CreateGroupParams {
            name: "idle".into(),
            root_dir: base_dir.to_string_lossy().to_string(),
            steward_title: None,
            steward_agent: None,
            steward_command: Some(vec!["/bin/sh".into()]),
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::GroupCreated { group } => (group.id, group.steward_id),
        other => panic!("unexpected: {:?}", other),
    };
    // Busy for ~11s (the fallback needs 10s of continuous output), then silent forever (never
    // reports).
    let worker_id = match client
        .request(&RpcRequest::SpawnTask(SpawnTaskParams {
            group_id: Some(group_id.clone()),
            parent_id: Some(steward_id.clone()),
            title: "Forgetful".into(),
            summary: None,
            agent: None,
            prompt: None,
            model: None,
            effort: None,
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                "i=0; while [ $i -lt 44 ]; do echo work $i; sleep 0.25; i=$((i+1)); done; echo FINAL_LINE; sleep 600".into(),
            ],
            cwd: None,
            worktree: None,
            pin: false,
            placement: None,
            rows: Some(24),
            cols: Some(80),
        }))
        .await
        .unwrap()
    {
        RpcResponse::TaskSpawned { task } => task.id,
        other => panic!("unexpected: {:?}", other),
    };
    let mut watch_client = UdsClient::connect(&socket_path).await.unwrap();
    watch_client
        .start_watch(Some(group_id.clone()), Some(steward_id.clone()))
        .await
        .unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(40), watch_client.next_watch_event())
        .await
        .expect("an idle status event should arrive")
        .unwrap()
        .unwrap();
    assert_eq!(ev.from_task_id, worker_id);
    assert_eq!(ev.kind, MailboxKind::Status);
    assert_eq!(ev.status, TaskStatus::Idle);
    assert!(ev.format_plain_line().contains("event=status"), "{}", ev.format_plain_line());
    assert!(ev.body.contains("FINAL_LINE"), "{}", ev.body);
    // Only once per busy period: no second idle event while it stays quiet.
    assert!(
        tokio::time::timeout(Duration::from_secs(7), watch_client.next_watch_event())
            .await
            .is_err(),
        "idle event must not repeat while the worker stays quiet"
    );
    daemon_handle.abort();
}

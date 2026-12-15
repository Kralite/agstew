pub use agstew_core::logging::{append_log, install_panic_hook, LogFileKind};
use agstew_core::StewardEngine;
use agstew_proto::{MailboxMessage, RpcRequest, RpcResponse, SessionEnd};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;

pub fn default_socket_path() -> PathBuf {
    if let Ok(custom) = std::env::var(agstew_proto::ENV_SOCKET) {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    base.join(".agstew").join("agstew.sock")
}

/// How often the reboot snapshot is brought up to date (when something changed).
const SNAPSHOT_PERIOD_MS: u64 = 2_000;

/// Error text of a watch stream whose connection dropped without `WatchEnded`.
pub const WATCH_INTERRUPTED: &str = "watch connection interrupted";

/// Pending live-restart request: which binary to re-exec as.
#[derive(Default)]
struct RestartRequest {
    notify: Notify,
    exe: std::sync::Mutex<Option<PathBuf>>,
}

/// How `agstew stop` / `restart` asked the daemon to go down (see `RpcRequest::StopDaemon`).
#[derive(Default)]
struct StopRequest {
    notify: Notify,
    /// `(restart, discard)`.
    mode: std::sync::Mutex<(bool, bool)>,
}

pub async fn run_uds_daemon(socket_path: PathBuf) -> Result<()> {
    run_uds_daemon_with_resume(socket_path, None, None).await
}

/// The user's settings file, `~/.agstew/settings.json` (the `agstew daemon` keeps its settings
/// there; see [`StewardEngine::use_settings_file`]).
pub fn default_settings_path() -> PathBuf {
    agstew_core::agents::submit::default_home_dir().join(".agstew").join("settings.json")
}

/// What a connect attempt says about the socket file at a path.
#[derive(Debug)]
pub enum SocketProbe {
    /// A daemon accepted the connection.
    Live,
    /// Nothing serves the path: no file (`NotFound`) or a leftover file nobody listens on
    /// (`ConnectionRefused`). Only this case may remove the file and start a daemon.
    Stale(std::io::ErrorKind),
    /// Any other error (`EPERM` / `EACCES` from a sandbox or file mode, ...): the socket may well
    /// belong to a running daemon, so it must be neither removed nor replaced.
    Blocked(std::io::Error),
}

/// Classify a connect error: only `NotFound` and `ConnectionRefused` prove a socket stale.
pub fn classify_connect_error(err: std::io::Error) -> SocketProbe {
    match err.kind() {
        kind @ (std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => {
            SocketProbe::Stale(kind)
        }
        _ => SocketProbe::Blocked(err),
    }
}

/// Try to connect to `socket_path` once (blocking, returns at once for a local socket).
pub fn probe_socket(socket_path: &Path) -> SocketProbe {
    match std::os::unix::net::UnixStream::connect(socket_path) {
        Ok(_) => SocketProbe::Live,
        Err(err) => classify_connect_error(err),
    }
}

/// The error to show when the socket exists but may not be reached.
pub fn blocked_socket_error(socket_path: &Path, err: &std::io::Error) -> anyhow::Error {
    anyhow!(
        "cannot reach the agstew daemon socket at {}: {err}. The socket was left alone and no \
         new daemon was started. If this command runs inside a sandbox (e.g. a Codex CLI \
         session), the sandbox is probably blocking access to the socket: allow `agstew` to \
         run outside it, or check the socket's permissions.",
        socket_path.display()
    )
}

/// Run the daemon; with `resume`, first rebuild state (and re-attach PTYs) from a live-restart
/// hand-off file written by the previous daemon process. With `settings_file` (the real
/// daemon), settings are read from it at start and written to it on every change, and the
/// reboot snapshot is kept in `<socket dir>/state/` (see `agstew_core::reboot`); without, both
/// live in memory only.
pub async fn run_uds_daemon_with_resume(
    socket_path: PathBuf,
    resume: Option<PathBuf>,
    settings_file: Option<PathBuf>,
) -> Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create socket parent dir {:?}", parent))?;
    }

    if socket_path.exists() {
        match probe_socket(&socket_path) {
            SocketProbe::Live => return Ok(()),
            SocketProbe::Stale(_) => {
                let _ = std::fs::remove_file(&socket_path);
            }
            SocketProbe::Blocked(err) => return Err(blocked_socket_error(&socket_path, &err)),
        }
    }

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind Unix Domain Socket at {:?}", socket_path))?;

    install_panic_hook("daemon", socket_path.clone(), None);
    append_log(
        &socket_path,
        LogFileKind::Daemon,
        "INFO",
        &format!("agstew daemon listening on {}", socket_path.display()),
    );

    let engine = StewardEngine::new(socket_path.clone());
    let mut restored = false;
    if let Some(path) = resume {
        let outcome = std::fs::read(&path)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
            .and_then(|h| engine.import_handoff(h));
        let _ = std::fs::remove_file(&path);
        restored = outcome.is_ok();
        let msg = match outcome {
            Ok(()) => "live restart: state and sessions restored".to_string(),
            Err(err) => format!("live restart: could not restore state: {err:#}"),
        };
        append_log(&socket_path, LogFileKind::Daemon, "INFO", &msg);
    }
    let persist_state = settings_file.is_some();
    if let Some(path) = settings_file {
        engine.use_settings_file(path, restored);
    }
    let runtime_dir = engine.runtime_dir();
    if persist_state && !restored {
        // A fresh start (not `agstew reload`): what the previous daemon left becomes restorable
        // (or is archived); never written over.
        use agstew_core::reboot::Rotation;
        let msg = match agstew_core::reboot::rotate_on_start(&runtime_dir) {
            Ok(Rotation::Nothing) => None,
            Ok(Rotation::Empty) => {
                Some("reboot snapshot: the previous daemon had no WorkGroup; nothing to restore".to_string())
            }
            Ok(Rotation::Pending { groups, ended_by, superseded }) => {
                let mut m = format!(
                    "reboot snapshot: {groups} WorkGroup(s) of the previous daemon (ended by: {}) can be restored (`agstew resume`)",
                    serde_json::to_value(ended_by).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
                );
                if let Some(old) = superseded {
                    m.push_str(&format!("; the older saved session, never restored, moved to {}", old.display()));
                }
                Some(m)
            }
            Ok(Rotation::ArchivedIncomplete(to)) => Some(format!(
                "reboot snapshot: screen history without a snapshot; moved to {}",
                to.display()
            )),
            Ok(Rotation::KeptNewer(v)) => Some(format!(
                "reboot snapshot: written by a newer agstew (schema {v}); kept, not restorable by this build"
            )),
            Ok(Rotation::ArchivedCorrupt(to, err)) => Some(format!(
                "reboot snapshot: unreadable ({err}); moved to {}",
                to.display()
            )),
            Err(err) => Some(format!("reboot snapshot: could not check the previous state: {err:#}")),
        };
        if let Some(msg) = msg {
            append_log(&socket_path, LogFileKind::Daemon, "INFO", &msg);
        }
        engine.reserve_pending_ids();
    }
    let writer = std::sync::Arc::new(std::sync::Mutex::new(
        agstew_core::reboot::SnapshotWriter::new(&runtime_dir),
    ));
    let save_snapshot = {
        let writer = Arc::clone(&writer);
        let engine = Arc::clone(&engine);
        let sock = socket_path.clone();
        move |end: Option<SessionEnd>| {
            if !persist_state {
                return;
            }
            let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
            // `Some(end)`: the final save before the daemon goes down.
            let res = match end {
                None => w.save(&engine),
                Some(end) => w.close(&engine, end),
            };
            if let Err(err) = res {
                append_log(&sock, LogFileKind::Daemon, "WARN", &format!("reboot snapshot not saved: {err:#}"));
            }
        }
    };
    if persist_state {
        // Saved a moment after changes, right away when a task / WorkGroup closes.
        let save = save_snapshot.clone();
        let eng = Arc::clone(&engine);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_millis(SNAPSHOT_PERIOD_MS)) => {}
                    _ = eng.persist_requested() => {}
                }
                let save = save.clone();
                let _ = tokio::task::spawn_blocking(move || save(None)).await;
            }
        });
    }
    // The computer shutting down (or a plain `kill`): save the state as it is, then go.
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let shutdown = Arc::new(StopRequest::default());
    let restart = Arc::new(RestartRequest::default());
    // Fallback wake-ups: `event=status status=idle` for workers that stop without reporting.
    {
        let eng = Arc::clone(&engine);
        tokio::spawn(async move {
            let mut tick =
                tokio::time::interval(std::time::Duration::from_millis(agstew_core::engine::STATUS_POLL_MS));
            loop {
                tick.tick().await;
                eng.poll_status_events();
            }
        });
    }
    // Codex stewards: wake them with `codex queue` on their mailbox events.
    {
        let eng = Arc::clone(&engine);
        let mut rx = engine.subscribe_events();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(msg) => eng.codex_wake_on_event(&msg),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    loop {
        tokio::select! {
            _ = restart.notify.notified() => {
                let exe = restart
                    .exe
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .or_else(|| std::env::current_exe().ok());
                let Some(exe) = exe else { continue };
                let err = live_restart_exec(&engine, &socket_path, &exe);
                append_log(
                    &socket_path,
                    LogFileKind::Daemon,
                    "ERROR",
                    &format!("live restart failed, keeping current daemon: {err:#}"),
                );
            }
            _ = sigterm.recv() => {
                save_snapshot(Some(SessionEnd::Signal));
                append_log(&socket_path, LogFileKind::Daemon, "INFO", "agstew daemon terminated by a signal (state saved for `agstew resume`)");
                engine.shutdown_all();
                let _ = std::fs::remove_file(&socket_path);
                break;
            }
            _ = sighup.recv() => {
                save_snapshot(Some(SessionEnd::Signal));
                append_log(&socket_path, LogFileKind::Daemon, "INFO", "agstew daemon hung up (state saved for `agstew resume`)");
                engine.shutdown_all();
                let _ = std::fs::remove_file(&socket_path);
                break;
            }
            _ = shutdown.notify.notified() => {
                let (restart, discard) = *shutdown.mode.lock().unwrap_or_else(|e| e.into_inner());
                let end = if restart { SessionEnd::Restart } else { SessionEnd::Stop };
                append_log(&socket_path, LogFileKind::Daemon, "INFO", &format!(
                    "agstew daemon shutting down ({}{})",
                    if restart { "agstew restart" } else { "agstew stop" },
                    if discard { ", --discard" } else { "" }
                ));
                // Saved as it is: the next daemon offers it (marked as stopped on purpose),
                // unless `--discard` archives it now.
                save_snapshot(Some(end));
                if discard && persist_state {
                    let msg = match agstew_core::reboot::discard_current(&runtime_dir) {
                        Ok(Some(to)) => format!("reboot snapshot discarded (not offered next time): {}", to.display()),
                        Ok(None) => "reboot snapshot: nothing to discard".to_string(),
                        Err(err) => format!("reboot snapshot could not be discarded: {err:#}"),
                    };
                    append_log(&socket_path, LogFileKind::Daemon, "INFO", &msg);
                }
                engine.shutdown_all();
                let _ = std::fs::remove_file(&socket_path);
                break;
            }
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let eng = Arc::clone(&engine);
                        let sd = Arc::clone(&shutdown);
                        let rs = Arc::clone(&restart);
                        tokio::spawn(async move {
                            let _ = handle_client(stream, eng, sd, rs).await;
                        });
                    }
                    Err(_) => continue,
                }
            }
        }
    }

    Ok(())
}

/// Serialize the engine, then `exec` `exe` as `daemon run --resume <file>` in this very process:
/// the pid stays the same, so every pane process remains our child and every PTY master
/// (CLOEXEC cleared) is inherited. Only returns on failure.
fn live_restart_exec(engine: &Arc<StewardEngine>, socket_path: &Path, exe: &Path) -> anyhow::Error {
    use std::os::unix::process::CommandExt;
    let handoff = engine.export_handoff();
    let dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
    let path = dir.join(format!("handoff-{}.json", std::process::id()));
    let write = serde_json::to_vec(&handoff)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(std::fs::write(&path, bytes)?));
    if let Err(err) = write {
        return err.context("failed to write hand-off state");
    }
    append_log(
        socket_path,
        LogFileKind::Daemon,
        "INFO",
        &format!("live restart: exec {}", exe.display()),
    );
    let err = std::process::Command::new(exe)
        .arg("--socket")
        .arg(socket_path)
        .args(["daemon", "run", "--resume"])
        .arg(&path)
        .exec();
    let _ = std::fs::remove_file(&path);
    anyhow::Error::from(err).context(format!("exec {} failed", exe.display()))
}

async fn handle_client(
    stream: UnixStream,
    engine: Arc<StewardEngine>,
    shutdown: Arc<StopRequest>,
    restart: Arc<RestartRequest>,
) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let mut req: RpcRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(err) => {
                let msg = format!("invalid JSON request: {err}");
                append_log(engine.socket_path(), LogFileKind::Daemon, "WARN", &msg);
                send_frame(&mut write_half, &RpcResponse::Error { message: msg }).await?;
                continue;
            }
        };
        // Accept short task ids (`t3`) wherever a full group-scoped id (`g2.t3`) is expected.
        if let Err(msg) =
            req.for_each_task_id(|tid, group| engine.canonical_task_id(tid, group).map(|full| *tid = full))
        {
            send_frame(&mut write_half, &RpcResponse::Error { message: msg }).await?;
            continue;
        }

        if let RpcRequest::WatchEvents {
            group_id,
            target_task_id,
            filter_from_task_id,
            persistent,
        } = req
        {
            let resolved_waiter_tid = engine
                .resolve_default_recipient(target_task_id.as_deref(), group_id.as_deref())
                .ok();
            let _waiter_guard = resolved_waiter_tid
                .as_deref()
                .and_then(|tid| engine.acquire_mailbox_waiter(tid));
            let mut rx = engine.subscribe_events();
            send_frame(&mut write_half, &RpcResponse::WatchStarted).await?;

            // First flush any existing unread messages if target_task_id was specified
            let mut flushed_initial_unread = false;
            if let Some(ref tid) = target_task_id {
                if let Ok(unread) = engine.get_inbox(tid, true) {
                    for msg in unread {
                        if let Some(ref gid) = group_id {
                            if &msg.group_id != gid {
                                continue;
                            }
                        }
                        if let Some(ref from_id) = filter_from_task_id {
                            if &msg.from_task_id != from_id {
                                continue;
                            }
                        }
                        flushed_initial_unread = true;
                        send_frame(&mut write_half, &RpcResponse::WatchEvent { message: msg })
                            .await?;
                    }
                }
            }

            let mut saw_live_worker = false;
            if !persistent
                && engine.check_watch_should_end(
                    group_id.as_deref(),
                    target_task_id.as_deref(),
                    filter_from_task_id.as_deref(),
                    &mut saw_live_worker,
                    flushed_initial_unread,
                )
            {
                let _ = send_frame(&mut write_half, &RpcResponse::WatchEnded).await;
                return Ok(());
            }

            loop {
                let notified = engine.notified();
                tokio::select! {
                    maybe_line = lines.next_line() => {
                        match maybe_line {
                            Ok(Some(_)) => continue,
                            _ => break,
                        }
                    }
                    recv_res = rx.recv() => {
                        match recv_res {
                            Ok(msg) => {
                                if let Some(ref gid) = group_id {
                                    if &msg.group_id != gid {
                                        continue;
                                    }
                                }
                                if let Some(ref tid) = target_task_id {
                                    if &msg.to_task_id != tid {
                                        continue;
                                    }
                                }
                                if let Some(ref from_id) = filter_from_task_id {
                                    if &msg.from_task_id != from_id {
                                        continue;
                                    }
                                }
                                engine.settle_before_delivery(&msg).await;
                                if let Some(ref rtid) = resolved_waiter_tid {
                                    engine.mark_message_read(rtid, msg.seq);
                                }
                                send_frame(&mut write_half, &RpcResponse::WatchEvent { message: msg }).await?;
                                if !persistent
                                    && engine.check_watch_should_end(
                                        group_id.as_deref(),
                                        target_task_id.as_deref(),
                                        filter_from_task_id.as_deref(),
                                        &mut saw_live_worker,
                                        false,
                                    )
                                {
                                    // Events broadcast while this one was being delivered (e.g. the
                                    // final `exited` that arrives during a held `done` report) must
                                    // still be streamed before the watch ends.
                                    while let Ok(msg) = rx.try_recv() {
                                        let match_group = group_id.as_ref().map(|g| g == &msg.group_id).unwrap_or(true);
                                        let match_target = target_task_id.as_ref().map(|t| t == &msg.to_task_id).unwrap_or(true);
                                        let match_from = filter_from_task_id.as_ref().map(|f| f == &msg.from_task_id).unwrap_or(true);
                                        if match_group && match_target && match_from {
                                            engine.settle_before_delivery(&msg).await;
                                            if let Some(ref rtid) = resolved_waiter_tid {
                                                engine.mark_message_read(rtid, msg.seq);
                                            }
                                            send_frame(&mut write_half, &RpcResponse::WatchEvent { message: msg }).await?;
                                        }
                                    }
                                    break;
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = notified => {
                        // Drain any pending broadcast events before checking termination so the final
                        // `[EXITED]` / `[REPORT]` line is never lost when a subtask closes!
                        while let Ok(msg) = rx.try_recv() {
                            let match_group = group_id.as_ref().map(|g| g == &msg.group_id).unwrap_or(true);
                            let match_target = target_task_id.as_ref().map(|t| t == &msg.to_task_id).unwrap_or(true);
                            let match_from = filter_from_task_id.as_ref().map(|f| f == &msg.from_task_id).unwrap_or(true);
                            if match_group && match_target && match_from {
                                engine.settle_before_delivery(&msg).await;
                                if let Some(ref rtid) = resolved_waiter_tid {
                                    engine.mark_message_read(rtid, msg.seq);
                                }
                                send_frame(&mut write_half, &RpcResponse::WatchEvent { message: msg }).await?;
                            }
                        }
                        if !persistent
                            && engine.check_watch_should_end(
                                group_id.as_deref(),
                                target_task_id.as_deref(),
                                filter_from_task_id.as_deref(),
                                &mut saw_live_worker,
                                false,
                            )
                        {
                            break;
                        }
                    }
                }
            }
            // Normal end (not an interrupted connection): tell the client not to reconnect.
            let _ = send_frame(&mut write_half, &RpcResponse::WatchEnded).await;
            return Ok(());
        }

        if let RpcRequest::LiveRestart { exe } = &req {
            if let Ok(mut slot) = restart.exe.lock() {
                *slot = exe.as_ref().map(PathBuf::from).filter(|p| p.exists());
            }
            send_frame(&mut write_half, &RpcResponse::Ok).await?;
            restart.notify.notify_one();
            return Ok(());
        }

        let stop_mode = match req {
            RpcRequest::Shutdown => Some((false, false)),
            RpcRequest::StopDaemon { restart, discard } => Some((restart, discard)),
            _ => None,
        };
        let resp = dispatch_request(&engine, req).await;
        send_frame(&mut write_half, &resp).await?;

        if let Some(mode) = stop_mode {
            *shutdown.mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
            shutdown.notify.notify_waiters();
            return Ok(());
        }
    }

    Ok(())
}

async fn dispatch_request(engine: &Arc<StewardEngine>, req: RpcRequest) -> RpcResponse {
    let result: Result<RpcResponse> = async {
        match req {
            RpcRequest::Ping => Ok(RpcResponse::Pong),
            RpcRequest::GetState { group_id } => Ok(RpcResponse::State {
                groups: engine.get_state(group_id.as_deref()),
                notifications_enabled: engine.notifications_enabled(),
                image_show: engine.image_show(),
                plugins_rev: engine.plugins_rev(),
            }),
            RpcRequest::GetPlugins => {
                let (rev, screen_match, problems) = engine.plugin_rules();
                Ok(RpcResponse::Plugins { rev, screen_match, problems })
            }
            RpcRequest::ReloadPlugins => {
                let (rev, screen_match, problems) = engine.reload_plugins();
                Ok(RpcResponse::Plugins { rev, screen_match, problems })
            }
            RpcRequest::ShowImage { path, from_task_id } => {
                engine.show_image(&path, from_task_id.as_deref())?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::CreateGroup(params) => Ok(RpcResponse::GroupCreated {
                group: engine.create_group(params)?,
            }),
            RpcRequest::RenameGroup { group_id, name } => {
                engine.rename_group(&group_id, name)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::CloseGroup { group_id } => {
                engine.close_group(&group_id)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::ListNotifications {
                group_id,
                include_handled,
            } => Ok(RpcResponse::Notifications {
                notifications: engine.list_notifications(group_id.as_deref(), include_handled)?,
            }),
            RpcRequest::RaiseNotification {
                group_id,
                task_id,
                kind,
                title,
                body,
            } => Ok(RpcResponse::Notifications {
                notifications: vec![engine.raise_notification(
                    group_id.as_deref(),
                    task_id.as_deref(),
                    kind,
                    &title,
                    &body,
                )?],
            }),
            RpcRequest::ResolveNotifications { ids, by, reason } => Ok(RpcResponse::Notifications {
                notifications: engine.resolve_notifications(&ids, by, reason)?,
            }),
            RpcRequest::ReopenNotifications { ids } => Ok(RpcResponse::Notifications {
                notifications: engine.reopen_notifications(&ids)?,
            }),
            RpcRequest::SpawnTask(params) => Ok(RpcResponse::TaskSpawned {
                task: engine.spawn_task(params)?,
            }),
            RpcRequest::UpdateTask(params) => Ok(RpcResponse::TaskUpdated {
                task: engine.update_task(params)?,
            }),
            RpcRequest::ReportTask(params) => Ok(RpcResponse::MessageDelivered {
                message: engine.report_task(params)?,
            }),
            RpcRequest::ReplyTask(params) => Ok(RpcResponse::MessageDelivered {
                message: engine.reply_task(params)?,
            }),
            RpcRequest::GetInbox { task_id, mark_read } => Ok(RpcResponse::Inbox {
                messages: engine.get_inbox(&task_id, mark_read)?,
            }),
            RpcRequest::WaitEvents(params) => Ok(RpcResponse::Inbox {
                messages: engine.wait_events(params).await?,
            }),
            RpcRequest::WatchEvents { .. } => unreachable!("handled in streaming branch"),
            RpcRequest::LiveRestart { .. } => unreachable!("handled in connection loop"),
            RpcRequest::GetLogs { task_id, tail } => {
                let lines = engine.get_logs(&task_id, tail)?;
                Ok(RpcResponse::Logs { task_id, lines })
            }
            RpcRequest::SendInput {
                task_id,
                text,
                press_enter,
                submit_key_override,
                no_report_reminder,
            } => {
                engine.send_input(
                    &task_id,
                    &text,
                    press_enter,
                    submit_key_override.as_deref(),
                    !no_report_reminder,
                )?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::WritePtyRaw { task_id, data } => {
                engine.write_pty_raw(&task_id, &data)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::ResizePty {
                task_id,
                rows,
                cols,
            } => {
                engine.resize_pty(&task_id, rows, cols)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::ScrollPty {
                task_id,
                delta_lines,
            } => {
                engine.scroll_pty(&task_id, delta_lines)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::GetScreens { task_ids } => Ok(RpcResponse::Screens {
                screens: engine.get_screens(&task_ids),
            }),
            RpcRequest::GetSettings => Ok(RpcResponse::Settings {
                settings: engine.get_settings(),
            }),
            RpcRequest::UpdateSettings {
                idle_threshold_ms,
                group_id: _,
                preferred_card_rows: _,
                theme,
                pin_new_tasks,
                blocked_escalation_ms,
                notifications_enabled,
                save_screen_history,
                delegation_reminder,
            } => Ok(RpcResponse::Settings {
                settings: engine.update_settings(agstew_core::engine::SettingsChange {
                    idle_threshold_ms,
                    theme,
                    pin_new_tasks,
                    blocked_escalation_ms,
                    notifications_enabled,
                    save_screen_history,
                    delegation_reminder,
                })?,
            }),
            RpcRequest::SetPin { task_id, pinned } => Ok(RpcResponse::TaskUpdated {
                task: engine.set_pin(&task_id, pinned)?,
            }),
            RpcRequest::SetPreview { group_id, task_id } => {
                let group = engine.set_preview(&group_id, task_id.as_deref())?;
                Ok(RpcResponse::GroupCreated { group })
            }
            RpcRequest::MoveCard {
                group_id,
                task_id,
                target,
            } => {
                let group = engine.move_card(&group_id, &task_id, target)?;
                Ok(RpcResponse::GroupCreated { group })
            }
            RpcRequest::MoveSession {
                group_id,
                task_id,
                target,
            } => {
                let group = engine.move_session(&group_id, &task_id, target)?;
                Ok(RpcResponse::GroupCreated { group })
            }
            RpcRequest::SetSessionWeights {
                group_id,
                col_index,
                weights,
            } => {
                let group = engine.set_session_weights(&group_id, col_index, &weights)?;
                Ok(RpcResponse::GroupCreated { group })
            }
            RpcRequest::WorktreeStatus { task_id } => {
                let (worktree_path, shared, work) = engine.worktree_status(&task_id)?;
                Ok(RpcResponse::WorktreeStatus {
                    worktree_path,
                    shared,
                    work,
                })
            }
            RpcRequest::KillTask {
                task_id,
                cleanup_worktree,
            } => {
                engine.kill_task(&task_id, cleanup_worktree)?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::ListRestorable => {
                let (snapshot, error) = engine.list_restorable();
                Ok(RpcResponse::Restorable { snapshot, error })
            }
            RpcRequest::RestoreSnapshot {
                group_ids,
                task_ids,
                rows,
                cols,
            } => {
                let (groups, notes) = engine.restore_snapshot(group_ids, task_ids, rows, cols)?;
                Ok(RpcResponse::Restored { groups, notes })
            }
            RpcRequest::DiscardRestorable => {
                engine.discard_restorable()?;
                Ok(RpcResponse::Ok)
            }
            RpcRequest::Shutdown | RpcRequest::StopDaemon { .. } => Ok(RpcResponse::Ok),
        }
    }
    .await;

    match result {
        Ok(resp) => resp,
        Err(err) => {
            let message = format!("{err:#}");
            append_log(
                engine.socket_path(),
                LogFileKind::Daemon,
                "WARN",
                &format!("rpc error: {message}"),
            );
            RpcResponse::Error { message }
        }
    }
}

async fn send_frame(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    resp: &RpcResponse,
) -> Result<()> {
    let mut payload = serde_json::to_vec(resp)?;
    payload.push(b'\n');
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reusable async Unix Domain Socket client connection for both TUI and CLI.
pub struct UdsClient {
    reader: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    writer: tokio::net::unix::OwnedWriteHalf,
    /// Group used to expand short task ids (`t3` → `g2.t3`) in outgoing requests that carry no
    /// group of their own; defaults to `$AGSTEW_GROUP_ID` (set inside agstew panes).
    group_hint: Option<String>,
}

impl UdsClient {
    pub async fn connect(socket_path: &Path) -> Result<Self> {
        let stream = UnixStream::connect(socket_path)
            .await
            .with_context(|| format!("failed to connect to agstew daemon at {:?}", socket_path))?;
        let (read_half, write_half) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read_half).lines(),
            writer: write_half,
            group_hint: std::env::var(agstew_proto::ENV_GROUP_ID)
                .ok()
                .filter(|g| !g.trim().is_empty()),
        })
    }

    /// Override the group used to expand short task ids (e.g. from a `-g` flag).
    pub fn set_group_hint(&mut self, group: Option<String>) {
        if group.is_some() {
            self.group_hint = group;
        }
    }

    /// Send an RPC request and return the raw `RpcResponse` (including `RpcResponse::Error`),
    /// failing with `Err` only on transport/socket I/O or JSON framing failure.
    pub async fn request_raw(&mut self, req: &RpcRequest) -> Result<RpcResponse> {
        let mut req = req.clone();
        if let Some(hint) = self.group_hint.clone() {
            let _ = req.for_each_task_id(|tid, own_group| {
                if own_group.is_none() && !tid.contains('.') && !tid.is_empty() {
                    *tid = format!("{hint}.{tid}");
                }
                Ok(())
            });
        }
        let mut payload = serde_json::to_vec(&req)?;
        payload.push(b'\n');
        self.writer.write_all(&payload).await?;
        self.writer.flush().await?;

        let line = self
            .reader
            .next_line()
            .await?
            .ok_or_else(|| anyhow!("daemon closed connection unexpectedly"))?;
        let resp: RpcResponse = serde_json::from_str(&line)?;
        Ok(resp)
    }

    pub async fn request(&mut self, req: &RpcRequest) -> Result<RpcResponse> {
        let resp = self.request_raw(req).await?;
        if let RpcResponse::Error { message } = resp {
            return Err(anyhow!(message));
        }
        Ok(resp)
    }

    pub async fn start_watch(
        &mut self,
        group_id: Option<String>,
        target_task_id: Option<String>,
    ) -> Result<()> {
        self.start_watch_with_options(group_id, target_task_id, None, false)
            .await
    }

    pub async fn start_watch_with_options(
        &mut self,
        group_id: Option<String>,
        target_task_id: Option<String>,
        filter_from_task_id: Option<String>,
        persistent: bool,
    ) -> Result<()> {
        let resp = self
            .request(&RpcRequest::WatchEvents {
                group_id,
                target_task_id,
                filter_from_task_id,
                persistent,
            })
            .await?;
        match resp {
            RpcResponse::WatchStarted => Ok(()),
            other => Err(anyhow!("unexpected watch handshake response: {:?}", other)),
        }
    }

    /// Next watch event; `Ok(None)` once the stream ended normally (`WatchEnded`). A connection
    /// that drops without that frame (daemon live restart / crash) is reported as an error.
    pub async fn next_watch_event(&mut self) -> Result<Option<MailboxMessage>> {
        while let Some(line) = self.reader.next_line().await? {
            if line.trim().is_empty() {
                continue;
            }
            let resp: RpcResponse = serde_json::from_str(&line)?;
            match resp {
                RpcResponse::WatchEvent { message } => return Ok(Some(message)),
                RpcResponse::WatchEnded => return Ok(None),
                RpcResponse::Error { message } => return Err(anyhow!(message)),
                _ => continue,
            }
        }
        Err(anyhow!(WATCH_INTERRUPTED))
    }
}

#[cfg(test)]
mod socket_probe_tests {
    use super::*;
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agstew-probe-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_missing_or_refused_sockets_are_stale() {
        assert!(matches!(classify_connect_error(Error::from(ErrorKind::NotFound)), SocketProbe::Stale(ErrorKind::NotFound)));
        assert!(matches!(
            classify_connect_error(Error::from(ErrorKind::ConnectionRefused)),
            SocketProbe::Stale(ErrorKind::ConnectionRefused)
        ));
        // EPERM (macOS sandbox) and EACCES both map to PermissionDenied.
        for errno in [1 /* EPERM */, 13 /* EACCES */] {
            let err = Error::from_raw_os_error(errno);
            assert!(matches!(classify_connect_error(err), SocketProbe::Blocked(_)), "errno {errno}");
        }
        for kind in [ErrorKind::TimedOut, ErrorKind::Other, ErrorKind::AddrNotAvailable] {
            assert!(matches!(classify_connect_error(Error::from(kind)), SocketProbe::Blocked(_)), "{kind:?}");
        }
    }

    #[test]
    fn probe_tells_live_stale_and_blocked_sockets_apart() {
        let dir = scratch("states");
        let sock = dir.join("d.sock");
        assert!(matches!(probe_socket(&sock), SocketProbe::Stale(ErrorKind::NotFound)));

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert!(matches!(probe_socket(&sock), SocketProbe::Live));
        drop(listener); // the file stays behind, nobody listens: stale
        assert!(sock.exists());
        assert!(matches!(probe_socket(&sock), SocketProbe::Stale(ErrorKind::ConnectionRefused)));

        // A live socket that may not be reached (no search permission on its directory).
        std::fs::remove_file(&sock).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o600)).unwrap();
        let probe = probe_socket(&sock);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        match probe {
            SocketProbe::Blocked(err) => {
                assert_eq!(err.kind(), ErrorKind::PermissionDenied);
                let msg = format!("{:#}", blocked_socket_error(&sock, &err));
                assert!(msg.contains("sandbox") && msg.contains("left alone"), "{msg}");
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The daemon itself refuses to start over a socket it may not reach, and keeps the file.
    #[tokio::test]
    async fn daemon_start_leaves_an_unreachable_socket_alone() {
        let dir = scratch("daemon");
        let sock = dir.join("d.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o000)).unwrap();
        let res = run_uds_daemon_with_resume(sock.clone(), None, None).await;
        let exists = sock.exists();
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err = res.expect_err("must refuse an unreachable socket");
        assert!(format!("{err:#}").contains("sandbox"), "{err:#}");
        assert!(exists, "the socket file must not be removed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

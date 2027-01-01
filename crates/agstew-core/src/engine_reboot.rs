//! The engine's side of restoring after a reboot (see `crate::reboot`): exporting the state the
//! snapshot writer saves, listing what a previous daemon left behind, and restoring it.

use super::*;
use crate::agents::AGENT_SESSION_ENV_VARS;
use crate::presets::default_shell;
use crate::reboot::{
    archive_pending, fresh_agent_prompt, load_pending, origin_text, pending_history,
    pending_history_len, plain_tail, plan_task, snapshot_end, GroupSnapshot, RebootSnapshot, TaskPlan, TaskSnapshot, SNAPSHOT_SCHEMA,
};
use agstew_proto::{RestorableGroup, RestorableSnapshot, RestorableTask, RestoreNote, SessionEnd};
use std::collections::HashSet;

/// Live sessions whose screen history the snapshot writer saves.
pub type HistorySources = Vec<(TaskId, Arc<PtySession>)>;

impl StewardEngine {
    /// `~/.agstew` (the socket's directory): shims, logs, state.
    pub fn runtime_dir(&self) -> PathBuf {
        self.socket_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"))
            .to_path_buf()
    }

    pub(super) fn spawn_extras(&self, replay: Option<(Vec<u8>, String)>) -> SpawnExtras {
        let keep_history = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settings
            .save_screen_history;
        SpawnExtras {
            env_remove: AGENT_SESSION_ENV_VARS.iter().map(|s| s.to_string()).collect(),
            keep_history,
            replay,
        }
    }

    /// Resolves when something asked for the reboot snapshot to be saved right away.
    pub async fn persist_requested(&self) {
        self.persist.notified().await;
    }

    /// The state for `~/.agstew/state/current/` and the sessions whose history to save.
    /// `ended_by`: set by the final save only (how the daemon is going down).
    pub fn export_reboot(&self, ended_by: Option<SessionEnd>) -> (RebootSnapshot, HistorySources) {
        let registry = self.registry();
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let threshold = guard.settings.idle_threshold_ms;
        let mut groups = Vec::new();
        let mut tasks = Vec::new();
        let mut sources = Vec::new();
        for gid in &guard.group_order {
            let Some(g) = guard.groups.get(gid) else { continue };
            groups.push(GroupSnapshot {
                id: g.id.clone(),
                name: g.name.clone(),
                root_dir: Self::group_dir(&guard, g),
                steward_id: g.steward_id.clone(),
                task_order: g.task_order.clone(),
                card_grid: g.card_grid.clone(),
                session_columns: g.session_columns.clone(),
                preview_weight: g.preview_weight,
                created_at_ms: g.created_at_ms,
                task_seq: g.task_seq,
                notifications: g.notifications.clone(),
            });
            for tid in &g.task_order {
                let Some(rec) = guard.tasks.get(tid) else { continue };
                let pinned = is_task_pinned(&g.session_columns, tid);
                let info = Self::snapshot_task_record(rec, pinned, threshold);
                let alive = rec.info.exit_code.is_none();
                // The task's own command is the agent (not one started from its shell). Its
                // `agent_pid` may be set too: a direct launch also passes through the shim.
                let launched_agent = rec
                    .info
                    .agent_id
                    .as_deref()
                    .and_then(|a| registry.resolve(a))
                    .filter(|a| {
                        rec.info.command.first().and_then(|c| Path::new(c).file_name()).is_some_and(|n| {
                            n.to_string_lossy() == a.binary_name()
                        })
                    })
                    .map(|a| a.id().to_string());
                let shell_agent = (rec.agent_pid.is_some() && launched_agent.is_none())
                    .then(|| rec.active_agent_id())
                    .flatten()
                    .filter(|_| alive);
                let foreground = rec.pty.as_ref().filter(|_| alive).and_then(|p| p.foreground_process());
                let (rows, cols) = rec.pty.as_ref().map(|p| p.size()).unwrap_or((24, 80));
                let blocked_question = rec
                    .pending_blocked
                    .as_ref()
                    .map(|p| p.question.clone())
                    .or_else(|| (alive && rec.info.status == TaskStatus::Blocked).then(|| rec.info.summary.clone()));
                tasks.push(TaskSnapshot {
                    info,
                    mailbox: rec.mailbox.iter().filter(|m| !m.read).cloned().collect(),
                    blocked_question,
                    launched_agent,
                    shell_agent,
                    foreground,
                    rows,
                    cols,
                    pid: rec.pty.as_ref().and_then(|p| p.child_pid()).filter(|_| alive),
                    exited_at_ms: (!alive).then_some(rec.exited_at_ms),
                });
                if let Some(p) = rec.pty.as_ref() {
                    sources.push((tid.clone(), Arc::clone(p)));
                }
            }
        }
        let snap = RebootSnapshot {
            schema: SNAPSHOT_SCHEMA,
            agstew_version: agstew_proto::build_version().to_string(),
            saved_at_ms: now_ms(),
            daemon_pid: std::process::id(),
            clean_shutdown: ended_by.is_some_and(SessionEnd::is_deliberate),
            ended_by,
            next_group_num: guard.next_group_num,
            next_seq: guard.next_seq,
            next_notification_id: guard.next_notification_id,
            group_order: guard.group_order.clone(),
            groups,
            tasks,
        };
        (snap, sources)
    }

    /// What the previous daemon left behind, as the restore dialog shows it.
    pub fn list_restorable(&self) -> (Option<RestorableSnapshot>, Option<String>) {
        let rt = self.runtime_dir();
        let snap = match load_pending(&rt) {
            Ok(Some(s)) => s,
            Ok(None) => return (None, None),
            Err(err) => return (None, Some(format!("{err:#}"))),
        };
        let registry = self.registry();
        let extra = self.get_settings().restore_programs;
        let live: HashSet<GroupId> = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .groups
            .keys()
            .cloned()
            .collect();
        let by_id: HashMap<&str, &TaskSnapshot> =
            snap.tasks.iter().map(|t| (t.info.id.as_str(), t)).collect();
        let groups = snap
            .groups
            .iter()
            .map(|g| RestorableGroup {
                id: g.id.clone(),
                name: g.name.clone(),
                dir: g.root_dir.clone(),
                conflict: live.contains(&g.id).then(|| {
                    format!("a WorkGroup {} is open now; close it to restore this one", g.id)
                }),
                tasks: g
                    .task_order
                    .iter()
                    .filter_map(|tid| by_id.get(tid.as_str()))
                    .map(|t| {
                        let (plan, desc) = plan_task(t, &registry, &extra);
                        let agent = t.launched_agent.clone().or_else(|| t.shell_agent.clone());
                        RestorableTask {
                            id: t.info.id.clone(),
                            title: t.info.title.clone(),
                            role: t.info.role,
                            parent_id: t.info.parent_id.clone(),
                            agent_label: agent.map(|a| {
                                registry.resolve(&a).map(|x| x.card_label().to_string()).unwrap_or(a)
                            }),
                            cwd: t.info.cwd.clone(),
                            worktree_path: t.info.worktree_path.clone(),
                            worktree_missing: t
                                .info
                                .worktree_path
                                .as_deref()
                                .is_some_and(|p| !Path::new(p).is_dir()),
                            pinned: t.info.pinned,
                            mode: plan.mode(),
                            plan: desc,
                            history_bytes: pending_history_len(&rt, &t.info.id),
                        }
                    })
                    .collect(),
            })
            .collect();
        let ended_by = snapshot_end(snap.ended_by, snap.clean_shutdown);
        (
            Some(RestorableSnapshot {
                saved_at_ms: snap.saved_at_ms,
                agstew_version: snap.agstew_version,
                groups,
                ended_by,
                origin: origin_text(ended_by, snap.saved_at_ms),
            }),
            None,
        )
    }

    /// Archive the pending snapshot without restoring it. With no WorkGroup open, the group
    /// numbers kept free for it ([`Self::reserve_pending_ids`]) are given back.
    pub fn discard_restorable(&self) -> Result<Option<PathBuf>> {
        let to = archive_pending(&self.runtime_dir(), "declined")?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((before, reserved)) = guard.group_num_reserved.take() {
            if to.is_some() && guard.groups.is_empty() && guard.next_group_num == reserved {
                guard.next_group_num = before;
            }
        }
        Ok(to)
    }

    /// A fresh daemon with a pending snapshot numbers new WorkGroups after the snapshot's, so
    /// that one created meanwhile (the TUI's first group after `Esc`, `agstew group new`)
    /// never takes an id the snapshot needs: `agstew resume` still restores it later.
    pub fn reserve_pending_ids(&self) {
        let Ok(Some(snap)) = load_pending(&self.runtime_dir()) else { return };
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let highest = snap
            .groups
            .iter()
            .filter_map(|g| g.id.strip_prefix('g').and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0);
        let before = guard.next_group_num;
        guard.next_group_num = before.max(snap.next_group_num).max(highest);
        guard.group_num_reserved = Some((before, guard.next_group_num));
    }

    /// Restore the pending snapshot (see [`agstew_proto::RpcRequest::RestoreSnapshot`]).
    pub fn restore_snapshot(
        self: &Arc<Self>,
        group_ids: Option<Vec<GroupId>>,
        task_ids: Option<Vec<TaskId>>,
        rows: Option<u16>,
        cols: Option<u16>,
    ) -> Result<(Vec<WorkGroupInfo>, Vec<String>)> {
        let rt = self.runtime_dir();
        let snap = load_pending(&rt)?.ok_or_else(|| anyhow!("there is no saved session to restore"))?;
        let registry = self.registry();
        let settings = self.get_settings();
        let task_filter: Option<HashSet<TaskId>> = task_ids.map(|v| v.into_iter().collect());
        let group_filter: Option<HashSet<GroupId>> = group_ids.map(|v| v.into_iter().collect());
        let by_id: HashMap<TaskId, TaskSnapshot> =
            snap.tasks.iter().map(|t| (t.info.id.clone(), t.clone())).collect();
        for want in task_filter.iter().flatten() {
            if !by_id.contains_key(want) {
                bail!("task {want} is not in the saved session (`agstew resume --list`)");
            }
        }
        for want in group_filter.iter().flatten() {
            if !snap.groups.iter().any(|g| &g.id == want) {
                bail!("WorkGroup {want} is not in the saved session (`agstew resume --list`)");
            }
        }

        let mut notes = Vec::new();
        let mut restored_ids = Vec::new();
        for g in &snap.groups {
            let picked_tasks: Option<Vec<TaskId>> = task_filter.as_ref().map(|f| {
                g.task_order.iter().filter(|t| f.contains(*t)).cloned().collect()
            });
            let selected = match (&group_filter, &picked_tasks) {
                (Some(gf), _) => gf.contains(&g.id),
                (None, Some(p)) => !p.is_empty(),
                (None, None) => true,
            };
            if !selected {
                continue;
            }
            if self.inner.lock().unwrap_or_else(|e| e.into_inner()).groups.contains_key(&g.id) {
                notes.push(format!("{} \"{}\" not restored: a WorkGroup {} is open now", g.id, g.name, g.id));
                continue;
            }
            let keep: Vec<TaskId> = g
                .task_order
                .iter()
                .filter(|t| {
                    **t == g.steward_id
                        || picked_tasks
                            .as_ref()
                            .filter(|p| !p.is_empty())
                            .is_none_or(|p| p.contains(*t))
                })
                .filter(|t| by_id.contains_key(*t))
                .cloned()
                .collect();
            let end = snapshot_end(snap.ended_by, snap.clean_shutdown);
            match self.restore_group(g, &keep, &by_id, &registry, &settings, (rows, cols), end) {
                Ok(mut n) => {
                    notes.append(&mut n);
                    restored_ids.push(g.id.clone());
                }
                Err(err) => notes.push(format!("{} \"{}\" not restored: {err:#}", g.id, g.name)),
            }
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_group_num = guard.next_group_num.max(snap.next_group_num);
            guard.next_seq = guard.next_seq.max(snap.next_seq);
            guard.next_notification_id = guard.next_notification_id.max(snap.next_notification_id);
        }
        let partial = restored_ids.len() < snap.groups.len()
            || task_filter.is_some();
        // Nothing restored (every group conflicts): keep it for a later `agstew resume`.
        if !restored_ids.is_empty() {
            let why = if restored_ids.is_empty() { "declined" } else if partial { "restored-partly" } else { "restored" };
            if let Some(to) = archive_pending(&rt, why)? {
                if partial {
                    notes.push(format!("what was not restored is kept in {}", to.display()));
                }
            }
        }
        append_log(
            &self.socket_path,
            LogFileKind::Daemon,
            "INFO",
            &format!("restored after reboot: groups={restored_ids:?}"),
        );
        self.persist.notify_one();
        self.notify.notify_waiters();
        let groups = self
            .get_state(None)
            .into_iter()
            .filter(|g| restored_ids.contains(&g.id))
            .collect();
        Ok((groups, notes))
    }

    #[allow(clippy::too_many_arguments)]
    fn restore_group(
        self: &Arc<Self>,
        g: &GroupSnapshot,
        keep: &[TaskId],
        by_id: &HashMap<TaskId, TaskSnapshot>,
        registry: &AgentRegistry,
        settings: &DaemonSettings,
        (rows, cols): (Option<u16>, Option<u16>),
        end: SessionEnd,
    ) -> Result<Vec<String>> {
        let rt = self.runtime_dir();
        let keep_set: HashSet<&TaskId> = keep.iter().collect();
        let mut notes = Vec::new();
        let mut lost = Vec::new();
        let mut records: Vec<(TaskId, TaskRecord)> = Vec::new();
        let group_dir = if Path::new(&g.root_dir).is_dir() {
            g.root_dir.clone()
        } else {
            default_home_dir().to_string_lossy().to_string()
        };

        for tid in keep {
            let t = &by_id[tid];
            // Nearest kept ancestor (Main at the latest).
            let mut parent = t.info.parent_id.clone();
            for _ in 0..64 {
                match parent.as_ref() {
                    Some(p) if keep_set.contains(p) => break,
                    Some(p) => parent = by_id.get(p).and_then(|x| x.info.parent_id.clone()),
                    None => break,
                }
            }
            if t.info.role == TaskRole::Worker && parent.is_none() {
                parent = Some(g.steward_id.clone());
            }
            match self.restore_task(t, parent, &group_dir, registry, settings, &rt, (rows, cols), end) {
                Ok((rec, mut task_notes)) => {
                    lost.append(&mut task_notes);
                    records.push((tid.clone(), rec));
                }
                Err(err) if *tid == g.steward_id => {
                    for (_, rec) in records {
                        if let Some(p) = rec.pty {
                            let _ = p.kill();
                        }
                    }
                    return Err(err.context(format!("could not start its Main {tid}")));
                }
                Err(err) => notes.push(format!("{tid} \"{}\" not restored: {err:#}", t.info.title)),
            }
        }

        let started: HashSet<TaskId> = records.iter().map(|(id, _)| id.clone()).collect();
        let mut card_grid = g.card_grid.clone();
        let mut columns = g.session_columns.clone();
        for tid in &g.task_order {
            if !started.contains(tid) {
                remove_card_keep_preference(&mut card_grid, tid);
                unpin_task(&mut columns, tid);
            }
        }
        for (_, rec) in records.iter_mut() {
            if rec.info.parent_id.as_ref().is_some_and(|p| !started.contains(p)) {
                rec.info.parent_id = Some(g.steward_id.clone());
            }
            rec.info.pinned = is_task_pinned(&columns, &rec.info.id);
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Notification ids are daemon-wide: renumber when this daemon already handed some out.
        let mut notifications = g.notifications.clone();
        if guard.next_notification_id > 0 {
            for n in notifications.iter_mut() {
                guard.next_notification_id += 1;
                n.id = guard.next_notification_id;
            }
        }
        guard.groups.insert(
            g.id.clone(),
            WorkGroupRecord {
                id: g.id.clone(),
                name: g.name.clone(),
                root_dir: group_dir,
                steward_id: g.steward_id.clone(),
                task_order: g.task_order.iter().filter(|t| started.contains(*t)).cloned().collect(),
                card_grid,
                session_columns: columns,
                preview_task_id: None,
                preview_weight: g.preview_weight,
                created_at_ms: g.created_at_ms,
                task_seq: g.task_seq,
                notifications,
            },
        );
        // Tab order of the snapshot among the groups restored so far.
        guard.group_order.push(g.id.clone());
        for (tid, rec) in records {
            guard.tasks.insert(tid, rec);
        }
        if !lost.is_empty() {
            let body = format!(
                "Restored after a restart. Lost with the old processes:\n- {}",
                lost.join("\n- ")
            );
            Self::push_notification(
                &mut guard,
                &g.id,
                &g.steward_id,
                NotificationKind::Info,
                NotificationSource::Steward,
                "Restored after a restart: some state was lost".to_string(),
                body,
            );
        }
        notes.extend(lost);
        Ok(notes)
    }

    /// Start one task of the snapshot. Returns its record and what was lost.
    #[allow(clippy::too_many_arguments)]
    fn restore_task(
        self: &Arc<Self>,
        t: &TaskSnapshot,
        parent_id: Option<TaskId>,
        group_dir: &str,
        registry: &AgentRegistry,
        settings: &DaemonSettings,
        rt: &Path,
        (rows, cols): (Option<u16>, Option<u16>),
        end: SessionEnd,
    ) -> Result<(TaskRecord, Vec<String>)> {
        let tid = t.info.id.clone();
        let gid = t.info.group_id.clone();
        let mut lost = Vec::new();
        let mut info = t.info.clone();
        info.parent_id = parent_id.clone();

        // Working directory: where it was, else its worktree, else the group's.
        if let Some(wt) = info.worktree_path.clone().filter(|p| !Path::new(p).is_dir()) {
            lost.push(format!("{tid}: its worktree {wt} is gone; it starts in {group_dir}"));
            info.worktree_name = None;
            info.worktree_path = None;
        }
        let cwd = [Some(info.cwd.clone()), info.worktree_path.clone(), Some(group_dir.to_string())]
            .into_iter()
            .flatten()
            .find(|d| Path::new(d).is_dir())
            .unwrap_or_else(|| default_home_dir().to_string_lossy().to_string());
        info.cwd = cwd.clone();
        if let Some(q) = t.blocked_question.as_deref() {
            lost.push(format!(
                "{tid}: its `blocked` question was waiting for an answer: {}",
                one_line(q, 160)
            ));
        }

        let (plan, desc) = plan_task(t, registry, &settings.restore_programs);
        let mode = plan.mode();
        let history = settings
            .save_screen_history
            .then(|| pending_history(rt, &tid))
            .flatten()
            .unwrap_or_default();
        let ctx = TaskSessionEnv {
            group_id: gid.clone(),
            task_id: tid.clone(),
            parent_id: parent_id.clone(),
            role: t.info.role,
            socket_path: Some(self.socket_path.clone()),
            cwd: Some(PathBuf::from(&cwd)),
        };
        let banner_head = format!(
            "\x1b[2m── agstew: restored after a restart · {desc} ──\x1b[0m"
        );
        let mut extra_env: Vec<(String, String)> = Vec::new();
        let (command, guide, agent_id, replay) = match &plan {
            TaskPlan::ResumeAgent { agent, session_id } => {
                let adapter = registry.resolve(agent).ok_or_else(|| anyhow!("agent {agent} is not registered"))?;
                let mut lp = adapter
                    .build_resume_launch(&ctx, session_id)?
                    .ok_or_else(|| anyhow!("{agent} cannot resume"))?;
                if settings.auto_approve {
                    adapter.apply_auto_approve(&mut lp);
                }
                if t.info.model.is_some() || t.info.effort.is_some() {
                    adapter.apply_model_effort(
                        &mut lp,
                        t.info.model.as_deref(),
                        t.info.effort.as_deref(),
                    );
                }
                extra_env.extend(lp.extra_envs);
                (lp.command, adapter.render_guide(&ctx), Some(adapter.id().to_string()), None)
            }
            TaskPlan::FreshAgent { agent, reason } => {
                let adapter = registry.resolve(agent).ok_or_else(|| anyhow!("agent {agent} is not registered"))?;
                let prompt = fresh_agent_prompt(t, reason, end, &plain_tail(&history, 20));
                let mut lp = adapter.build_direct_launch(&ctx, Some(&prompt))?;
                if settings.auto_approve {
                    adapter.apply_auto_approve(&mut lp);
                }
                if t.info.model.is_some() || t.info.effort.is_some() {
                    adapter.apply_model_effort(
                        &mut lp,
                        t.info.model.as_deref(),
                        t.info.effort.as_deref(),
                    );
                }
                extra_env.extend(lp.extra_envs);
                lost.push(format!("{tid}: {} could not resume its session ({reason}); it started afresh with the task's context", adapter.card_label()));
                if let Some(id) = lp.session_id.clone() {
                    info.agent_session = Some(AgentSession { agent: adapter.id().to_string(), id });
                }
                let replay = (!history.is_empty()).then(|| (history.clone(), banner_head.clone()));
                (lp.command, adapter.render_guide(&ctx), Some(adapter.id().to_string()), replay)
            }
            TaskPlan::Command { command } => (
                command.clone(),
                crate::agents::generic_coordination_guide(&ctx),
                None,
                Some((history.clone(), banner_head.clone())),
            ),
            TaskPlan::Shell { shell, run, prefill, .. } => {
                let mut shell = shell.clone().unwrap_or_else(|| vec![default_shell()]);
                let name = Path::new(&shell[0])
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut banner = banner_head.clone();
                let plain = shell.len() == 1;
                let zsh = plain && name == "zsh";
                let bash = plain && name == "bash";
                if zsh || bash {
                    if let Some(r) = run {
                        extra_env.push(("AGSTEW_RESTORE_RUN".into(), r.clone()));
                    }
                    if let Some(p) = prefill {
                        extra_env.push(("AGSTEW_RESTORE_PREFILL".into(), p.clone()));
                    }
                    if bash && (run.is_some() || prefill.is_some()) {
                        let rc = crate::shims::ensure_bash_restore_rc(rt)?;
                        shell = vec![shell[0].clone(), "--rcfile".into(), rc.to_string_lossy().to_string(), "-i".into()];
                    }
                } else if let Some(cmd) = run.as_ref().or(prefill.as_ref()) {
                    banner.push_str(&format!(
                        "\r\n\x1b[2magstew: previous command, not run (this shell cannot take it at its prompt): {cmd}\x1b[0m"
                    ));
                }
                (shell, crate::agents::generic_coordination_guide(&ctx), None, Some((history.clone(), banner)))
            }
        };

        let mut envs = self.base_pty_envs(&gid, &tid, parent_id.as_deref(), t.info.role, guide);
        envs.extend(extra_env);
        Self::maybe_inject_zdotdir(&command, &self.socket_path, &mut envs);
        let rows = rows.unwrap_or(t.rows).max(4);
        let cols = cols.unwrap_or(t.cols).max(12);
        let engine_weak = Arc::downgrade(self);
        let exit_tid = tid.clone();
        let pty = PtySession::spawn(
            tid.clone(),
            &command,
            Path::new(&cwd),
            &envs,
            rows,
            cols,
            DEFAULT_LOG_CAPACITY,
            t.info.role == TaskRole::Steward && agent_id.is_none(),
            &self.spawn_extras(replay),
            move |code| {
                if let Some(eng) = engine_weak.upgrade() {
                    eng.on_task_process_exit(&exit_tid, code);
                }
            },
        )?;

        info.command = command;
        info.agent_label = Self::agent_label_for(registry, agent_id.as_deref());
        info.agent_id = agent_id;
        info.status = TaskStatus::Idle;
        info.exit_code = None;
        info.alive = true;
        info.waiting_on_mailbox = false;
        info.unread_count = t.mailbox.len();
        let detail = if lost.is_empty() {
            desc
        } else {
            format!("{desc} · {}", lost.join(" · "))
        };
        info.restored = Some(RestoreNote { at_ms: now_ms(), mode, detail });
        Ok((
            TaskRecord {
                info,
                mailbox: t.mailbox.clone(),
                mailbox_waiters: 0,
                codex_wake_pending_ms: 0,
                explicit_quiet_status_at_ms: now_ms(),
                pty: Some(pty),
                agent_pid: None,
                run_started_ms: 0,
                idle_event_armed: false,
                observed_status: None,
                // The program's first screen is a redraw, not news for Main.
                resized_at_ms: now_ms(),
                running_is_redraw: false,
                pending_blocked: None,
                exited_at_ms: 0,
            },
            lost,
        ))
    }
}

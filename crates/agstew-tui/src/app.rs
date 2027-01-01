use crate::clipboard::{copy_to_system_clipboard, extract_selected_text, PaneSelection};
use crate::keymap::encode_key_to_pty;
use crate::text_input::TextInput;
use crate::render::{
    card_flow, compute_drop_preview, set_theme, th, THEMES, compute_layout_drop, page_position, draw_workspace, group_tab_at, rect_contains, ConfirmCloseTarget, ContextAction,
    ContextMenu, ContextMenuItem, WorktreeClose, DragSource, DropPreview, HitMap, InputMode, NotifPanel, PromptModal,
    ResizeHandle, ResizeKind, RestorePanel,
    RenderView, UiPreferences, AGENT_CHOICES,
};
use agstew_proto::{
    short_task_id,
    CardMoveTarget, CreateGroupParams, Notification, NotificationHandler, NotificationKind,
    ImageShow, RpcRequest, RpcResponse, ScreenSnapshot, SessionMoveTarget,
    SpawnTaskParams, TaskId, TaskRole, UpdateTaskParams, WorkGroupInfo,
};
use agstew_server::{append_log, install_panic_hook, LogFileKind, UdsClient};
use anyhow::Result;
use crossterm::{
    event::{
        self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
};
use ratatui::{
    backend::{Backend, CrosstermBackend, TestBackend},
    buffer::Buffer,
    Terminal,
};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::image_preview::{self, make_picker, ImageOverlay, OverlayInput, OverlaySource, PickerSource};
use crate::inline::{
    decoration::{DrawOutcome, FrameMotion, PictureHit},
    InlineImages,
};
use crate::raw_image::{self, Proof, RawImages, Relocation};
use crate::scroll_region::{self, Shift};
use crate::term;
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;

pub mod headless;

const IDLE_PRESETS_MS: &[u64] = &[800, 1800, 3000, 5000];

pub struct TuiApp {
    socket_path: PathBuf,
    client: UdsClient,
    groups: Vec<WorkGroupInfo>,
    active_group_idx: usize,
    selected_task_id: Option<TaskId>,
    focused_pane_task_id: Option<TaskId>,
    mode: InputMode,
    card_scroll_col: usize,
    /// Session page shown in the lower track.
    session_page: usize,
    screens: HashMap<TaskId, ScreenSnapshot>,
    /// Size this TUI last gave each pane's PTY (sent again only when its pane changes size).
    known_pane_sizes: HashMap<TaskId, (u16, u16)>,
    /// The user acted in this TUI (key, mouse, window resize) since the last refresh: the next
    /// refresh gives every pane's PTY this TUI's pane size again where the daemon reports
    /// another one. Several TUIs share one daemon (and its preview, which is daemon-side
    /// state), and each resizes the PTYs to its own panes; without this the TUI the user is
    /// looking at never took the size back from another one with wider panes, so long lines
    /// ran past its pane borders until its own window changed size.
    reassert_pane_sizes: bool,
    selection: Option<PaneSelection>,
    prefs: UiPreferences,
    last_hit: HitMap,
    drag_source: Option<DragSource>,
    drag_start_pos: Option<(u16, u16)>,
    drop_preview: Option<DropPreview>,
    /// Session border being dragged to resize columns / split panes.
    resize_drag: Option<ResizeHandle>,
    /// The current press may start a move (it began on a card's title); a press elsewhere on a
    /// card is only a click.
    drag_can_move: bool,
    /// `Ctrl-b` was pressed; the next key is a prefix command (`q` / `d` detach).
    prefix_armed: bool,
    modal: Option<PromptModal>,
    context_menu: Option<ContextMenu>,
    status_notice: Option<String>,
    should_quit: bool,
    /// Observer (`agstew screenshot`): no implicit side effects. The TUI normally resizes the
    /// PTYs to its panes and creates a first WorkGroup when there is none; an observer does
    /// neither, so it never disturbs what attached TUIs show.
    passive: bool,
    /// Strict observer: every request that is not [`RpcRequest::is_read_only`] is refused here
    /// (recorded in `refused`) instead of being sent.
    read_only: bool,
    refused: Vec<String>,
    /// Directory for the first WorkGroup, created once the restore dialog is answered without
    /// restoring anything (it is asked before a fresh daemon gets its default group).
    deferred_first_group: Option<String>,
    /// `agstew show` preview on top of everything (see [`crate::image_preview`]).
    image_overlay: Option<ImageOverlay>,
    /// Last `ImageShow::seq` acted on; `None` until the first state (the request the daemon
    /// holds when this TUI attaches is not shown).
    image_seen_seq: Option<u64>,
    /// How to get the image picker; on a real terminal it is made before the first frame when
    /// plugins draw pictures (else when the first image is shown), outside any synchronized update.
    picker_source: PickerSource,
    picker: Option<Picker>,
    /// The picker's cell size follows the window's pixel size (checked when the screen size
    /// changes: font zoom, another display), with the screen size it was last checked at.
    picker_tracks_window: Option<Rect>,
    /// Escape sequence to write before the next frame (kitty image deletion).
    pending_raw_output: String,
    /// The next frame must repaint every cell (an image was on screen).
    needs_full_redraw: bool,
    /// Screen size of the last frame.
    last_screen: Option<Rect>,
    /// Plugin `screen.match` rules and the pictures they put in panes (see [`crate::inline`]).
    inline: InlineImages,
    /// iTerm2 / sixel pictures the terminal shows, written next to ratatui's buffer
    /// (see [`crate::raw_image`]).
    raw_images: RawImages,
    /// Something on screen may have changed: the interactive loop draws a frame only then
    /// (an idle screen writes nothing to the terminal).
    dirty: bool,
    /// Draw again at this time even if nothing else changed (a moved picture settling, the
    /// notification center's ages).
    wake_at: Option<Instant>,
    /// Inline pictures of the last frame (a click on one opens it in the overlay).
    picture_hits: Vec<PictureHit>,
    /// The left button went down on this picture (opened on release if no text was selected).
    picture_press: Option<PictureHit>,
    /// The left button is down (a press was seen and its release not yet).
    left_down: bool,
    /// The left-button release being handled came without a press (see `track_left_button`).
    release_without_press: bool,
    /// When a click / tap on a WorkGroup tab last showed a group (see `TAB_AFTER_TAB_TAP`).
    group_tab_tapped_at: Option<Instant>,
    /// The terminal moves pictures with the text when a region scrolls, and pictures are
    /// written next to the buffer (see [`crate::scroll_region`]).
    scroll_regions: bool,
    /// While [`Self::scroll_regions`]: the last frame's cells before pictures were drawn (to
    /// see how panes moved) and as written (what the terminal shows); `None` after anything
    /// that makes them unknown (clear, resize, resume).
    prev_base: Option<Buffer>,
    prev_shown: Option<Buffer>,
    /// The plugin rules (`plugins_rev`) the last frame was drawn with: a picture the terminal
    /// keeps showing without a placement does not outlive a change of rules.
    drawn_rules_rev: Option<u64>,
    /// When the user last scrolled a pane with the wheel (a picture that moved because of it
    /// settles sooner, see [`crate::inline::decoration::settle_for`]).
    user_scroll_at: Option<Instant>,
}

/// Bytes written straight to the terminal between a frame's rendering and its cells.
pub trait RawWrite {
    fn write_raw(&mut self, s: &str) -> io::Result<()>;
}

impl<W: io::Write> RawWrite for CrosstermBackend<W> {
    fn write_raw(&mut self, s: &str) -> io::Result<()> {
        io::Write::write_all(self, s.as_bytes())
    }
}

impl RawWrite for TestBackend {
    /// The headless TUI never scrolls regions (no terminal behind it).
    fn write_raw(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
}

impl TuiApp {
    pub async fn new(socket_path: PathBuf, client: UdsClient, initial_dir: String) -> Result<Self> {
        Self::with_options(socket_path, client, Some(initial_dir), false, false).await
    }

    /// See the `passive` / `read_only` fields. `initial_dir: None` never creates a WorkGroup.
    async fn with_options(
        socket_path: PathBuf,
        mut client: UdsClient,
        initial_dir: Option<String>,
        passive: bool,
        read_only: bool,
    ) -> Result<Self> {
        let mut prefs = UiPreferences::default();
        if let Ok(RpcResponse::Settings { settings }) =
            client.request_raw(&RpcRequest::GetSettings).await
        {
            prefs.idle_threshold_ms = settings.idle_threshold_ms;
            set_theme(&settings.theme);
            prefs.pin_new_tasks = settings.pin_new_tasks;
            prefs.notifications_enabled = settings.notifications_enabled;
            prefs.save_screen_history = settings.save_screen_history;
            prefs.delegation_reminder = settings.delegation_reminder;
            prefs.steward_picks_model = settings.steward_picks_model;
            prefs.auto_approve = settings.auto_approve;
        }

        let mut groups = Self::fetch_groups(&mut client).await.unwrap_or_default();
        // After a reboot: ask before anything is created (a first WorkGroup would take `g1`).
        let mut restore_modal = None;
        let mut deferred_first_group = None;
        if groups.is_empty() && !read_only && !passive {
            if let Ok(RpcResponse::Restorable { snapshot: Some(snap), .. }) =
                client.request_raw(&RpcRequest::ListRestorable).await
            {
                if !snap.groups.is_empty() {
                    restore_modal = Some(PromptModal::Restore(RestorePanel::new(snap)));
                }
            }
        }
        let initial_dir = if restore_modal.is_some() {
            deferred_first_group = initial_dir;
            None
        } else {
            initial_dir
        };
        if let (true, false, Some(initial_dir)) = (groups.is_empty(), read_only, initial_dir) {
            let default_name = Path::new(&initial_dir)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "default".to_string());
            let _ = client
                .request_raw(&RpcRequest::CreateGroup(CreateGroupParams {
                    name: default_name,
                    root_dir: initial_dir,
                    steward_title: None,
                    steward_agent: None,
                    steward_command: None,
                    rows: Some(24),
                    cols: Some(80),
                }))
                .await;
            groups = Self::fetch_groups(&mut client).await.unwrap_or_default();
        }

        let selected_task_id = groups.first().map(|g| g.steward_id.clone());
        let focused_pane_task_id = selected_task_id.clone();

        Ok(Self {
            socket_path,
            client,
            groups,
            active_group_idx: 0,
            selected_task_id,
            focused_pane_task_id,
            mode: InputMode::Normal,
            card_scroll_col: 0,
            session_page: 0,
            screens: HashMap::new(),
            known_pane_sizes: HashMap::new(),
            reassert_pane_sizes: true,
            selection: None,
            prefs,
            last_hit: HitMap::default(),
            drag_source: None,
            drag_start_pos: None,
            drop_preview: None,
            resize_drag: None,
            drag_can_move: false,
            prefix_armed: false,
            modal: restore_modal,
            context_menu: None,
            status_notice: None,
            should_quit: false,
            passive,
            read_only,
            refused: Vec::new(),
            deferred_first_group,
            image_overlay: None,
            image_seen_seq: None,
            picker_source: PickerSource::Halfblocks,
            picker: None,
            picker_tracks_window: None,
            pending_raw_output: String::new(),
            needs_full_redraw: false,
            last_screen: None,
            inline: InlineImages::default(),
            raw_images: RawImages::default(),
            dirty: true,
            wake_at: None,
            picture_hits: Vec::new(),
            picture_press: None,
            left_down: false,
            release_without_press: false,
            group_tab_tapped_at: None,
            scroll_regions: false,
            prev_base: None,
            prev_shown: None,
            drawn_rules_rev: None,
            user_scroll_at: None,
        })
    }

    async fn fetch_groups(client: &mut UdsClient) -> Result<Vec<WorkGroupInfo>> {
        match client
            .request_raw(&RpcRequest::GetState { group_id: None })
            .await?
        {
            RpcResponse::State { groups, .. } => Ok(groups),
            _ => Ok(Vec::new()),
        }
    }

    /// Crash-proof RPC wrapper:
    /// - Never aborts the TUI on `RpcResponse::Error` (logs to `~/.agstew/logs/tui.log` and shows `status_notice`).
    /// - Automatically attempts UDS socket reconnection if the background daemon restarted.
    async fn rpc(&mut self, req: &RpcRequest) -> Option<RpcResponse> {
        if self.read_only && !req.is_read_only() {
            self.refused.push(format!("{req:?}"));
            return None;
        }
        let first = self.client.request_raw(req).await;
        let resp = match first {
            Ok(r) => r,
            Err(io_err) => {
                append_log(
                    &self.socket_path,
                    LogFileKind::Tui,
                    "WARN",
                    &format!("UDS request failed ({io_err:#}); attempting reconnect"),
                );
                match UdsClient::connect(&self.socket_path).await {
                    Ok(mut fresh) => match fresh.request_raw(req).await {
                        Ok(r) => {
                            self.client = fresh;
                            append_log(
                                &self.socket_path,
                                LogFileKind::Tui,
                                "INFO",
                                "reconnected to agstew daemon",
                            );
                            r
                        }
                        Err(err2) => {
                            self.status_notice =
                                Some(format!("Daemon disconnected: {err2} (retrying; Ctrl-b q to exit)"));
                            return None;
                        }
                    },
                    Err(_) => {
                        self.status_notice =
                            Some("Daemon stopped or unreachable (press q to exit)".to_string());
                        return None;
                    }
                }
            }
        };

        if let RpcResponse::Error { message } = resp {
            append_log(
                &self.socket_path,
                LogFileKind::Tui,
                "WARN",
                &format!("RPC returned error: {message}"),
            );
            self.status_notice = Some(message);
            return None;
        }
        Some(resp)
    }

    async fn prompt_confirm_close_task(&mut self, task_id: &str) {
        let Some(g) = self.active_group().cloned() else {
            return;
        };
        self.context_menu = None;
        if let Some(task) = g.tasks.iter().find(|t| t.id == task_id) {
            if task.role == TaskRole::Steward {
                self.modal = Some(PromptModal::ConfirmClose {
                    target: ConfirmCloseTarget::Group {
                        group_id: g.id,
                        name: g.name,
                    },
                    confirm_focused: true,
                });
            } else {
                let worktree = if task.worktree_path.is_some() {
                    match self
                        .rpc(&RpcRequest::WorktreeStatus {
                            task_id: task.id.clone(),
                        })
                        .await
                    {
                        Some(RpcResponse::WorktreeStatus {
                            worktree_path: Some(_),
                            shared,
                            work,
                        }) => Some(WorktreeClose {
                            name: task.worktree_name.clone().unwrap_or_default(),
                            shared,
                            remove: !shared && work.is_none(),
                            work,
                        }),
                        _ => None,
                    }
                } else {
                    None
                };
                self.modal = Some(PromptModal::ConfirmClose {
                    target: ConfirmCloseTarget::Task {
                        task_id: task.id.clone(),
                        title: task.title.clone(),
                        worktree,
                    },
                    confirm_focused: true,
                });
            }
        }
    }

    fn prompt_confirm_close_group(&mut self, group_id: &str) {
        self.context_menu = None;
        if let Some(g) = self.groups.iter().find(|g| g.id == group_id) {
            self.modal = Some(PromptModal::ConfirmClose {
                target: ConfirmCloseTarget::Group {
                    group_id: g.id.clone(),
                    name: g.name.clone(),
                },
                confirm_focused: true,
            });
        }
    }

    async fn perform_confirmed_close(&mut self, target: ConfirmCloseTarget) -> Result<()> {
        match target {
            ConfirmCloseTarget::Task {
                task_id, worktree, ..
            } => {
                let cleanup_worktree = worktree.is_some_and(|w| w.remove && !w.shared);
                let _ = self
                    .rpc(&RpcRequest::KillTask {
                        task_id,
                        cleanup_worktree,
                    })
                    .await;
                self.refresh_state_and_screens().await?;
            }
            ConfirmCloseTarget::Group { group_id, .. } => {
                if self
                    .rpc(&RpcRequest::CloseGroup { group_id })
                    .await
                    .is_some()
                {
                    self.card_scroll_col = 0;
                    self.session_page = 0;
                    self.selection = None;
                    self.refresh_state_and_screens().await?;
                }
            }
        }
        Ok(())
    }

    fn active_group(&self) -> Option<&WorkGroupInfo> {
        self.groups.get(self.active_group_idx)
    }

    /// Open the notification center on its Open page, first notification selected.
    async fn open_notifications(&mut self) {
        self.context_menu = None;
        self.modal = Some(PromptModal::Notifications(NotifPanel::default()));
        self.rebuild_notif_panel().await;
        self.select_notification(0).await;
    }

    /// Refill the notification center's list from the daemon state (Open page) or from
    /// `ListNotifications` (Handled page), keeping the selection.
    async fn rebuild_notif_panel(&mut self) {
        let Some(PromptModal::Notifications(panel)) = self.modal.as_ref() else {
            return;
        };
        let panel = panel.clone();
        let handled_tab = panel.handled_tab;
        let order: HashMap<String, usize> = self
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| (g.id.clone(), i))
            .collect();
        let mut items: Vec<Notification> = if handled_tab {
            match self
                .rpc(&RpcRequest::ListNotifications {
                    group_id: None,
                    include_handled: true,
                })
                .await
            {
                Some(RpcResponse::Notifications { notifications }) => {
                    notifications.into_iter().filter(|n| !n.is_open()).collect()
                }
                _ => panel.items.clone(),
            }
        } else {
            let mut v: Vec<Notification> = self
                .groups
                .iter()
                .flat_map(|g| g.notifications.iter().filter(|n| n.is_open()).cloned())
                .collect();
            // Handled during this visit: keep them listed (their latest copy if we have one).
            for old in &panel.items {
                if panel.sticky.contains(&old.id) && !v.iter().any(|n| n.id == old.id) {
                    v.push(old.clone());
                }
            }
            v
        };
        let rank = |n: &Notification| order.get(&n.group_id).copied().unwrap_or(usize::MAX);
        if handled_tab {
            items.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then(b.handled_at_ms.cmp(&a.handled_at_ms))
                    .then(b.id.cmp(&a.id))
            });
        } else {
            items.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then((a.kind != NotificationKind::Decision).cmp(&(b.kind != NotificationKind::Decision)))
                    .then(a.id.cmp(&b.id))
            });
        }
        if let Some(PromptModal::Notifications(panel)) = self.modal.as_mut() {
            panel.items = items;
            if panel.selected_index().is_none() {
                panel.selected_id = panel.items.first().map(|n| n.id);
                panel.detail_scroll = 0;
            }
        }
    }

    fn notif_panel(&self) -> Option<&NotifPanel> {
        match self.modal.as_ref() {
            Some(PromptModal::Notifications(p)) => Some(p),
            _ => None,
        }
    }

    /// Select the notification at `idx` (clamped). Opening an open `info` (its full text is now
    /// showing) marks it handled by the user.
    async fn select_notification(&mut self, idx: usize) {
        let Some(PromptModal::Notifications(panel)) = self.modal.as_mut() else {
            return;
        };
        if panel.items.is_empty() {
            panel.selected_id = None;
            return;
        }
        let idx = idx.min(panel.items.len() - 1);
        let n = panel.items[idx].clone();
        if panel.selected_id != Some(n.id) {
            panel.detail_scroll = 0;
        }
        panel.selected_id = Some(n.id);
        // An observer (`agstew screenshot`) is not the user reading it.
        if !panel.handled_tab && n.is_open() && n.kind == NotificationKind::Info && !self.passive {
            self.resolve_notifications_by_user(vec![n.id]).await;
        }
    }

    async fn move_notification_selection(&mut self, delta: isize) {
        let Some(panel) = self.notif_panel() else {
            return;
        };
        if panel.items.is_empty() {
            return;
        }
        let cur = panel.selected_index().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, panel.items.len() as isize - 1) as usize;
        self.select_notification(next).await;
    }

    /// Mark `ids` handled by the user; on the Open page they stay listed (dimmed) until it is left.
    async fn resolve_notifications_by_user(&mut self, ids: Vec<u64>) {
        if ids.is_empty() {
            return;
        }
        let resp = self
            .rpc(&RpcRequest::ResolveNotifications {
                ids: ids.clone(),
                by: NotificationHandler::User,
                reason: None,
            })
            .await;
        self.apply_notification_update(resp, true);
    }

    async fn reopen_notifications(&mut self, ids: Vec<u64>) {
        if ids.is_empty() {
            return;
        }
        let resp = self.rpc(&RpcRequest::ReopenNotifications { ids }).await;
        self.apply_notification_update(resp, false);
    }

    /// Put the daemon's updated copies into the panel and the cached group state, so the tab,
    /// the 🔔 count and the cards change at once.
    fn apply_notification_update(&mut self, resp: Option<RpcResponse>, sticky: bool) {
        let Some(RpcResponse::Notifications { notifications }) = resp else {
            return;
        };
        for n in &notifications {
            if let Some(g) = self.groups.iter_mut().find(|g| g.id == n.group_id) {
                g.notifications.retain(|o| o.id != n.id);
                if n.is_open() {
                    g.notifications.push(n.clone());
                }
            }
        }
        if let Some(PromptModal::Notifications(panel)) = self.modal.as_mut() {
            for n in notifications {
                if sticky && !panel.handled_tab && !panel.sticky.contains(&n.id) {
                    panel.sticky.push(n.id);
                }
                if let Some(slot) = panel.items.iter_mut().find(|o| o.id == n.id) {
                    *slot = n;
                }
            }
        }
    }

    /// Enter on a notification: show its group and task (an info counts as read).
    async fn jump_to_notification(&mut self) {
        let Some(n) = self.notif_panel().and_then(|p| p.selected().cloned()) else {
            return;
        };
        if n.is_open() && n.kind == NotificationKind::Info && !self.passive {
            self.resolve_notifications_by_user(vec![n.id]).await;
        }
        self.modal = None;
        let Some(idx) = self.groups.iter().position(|g| g.id == n.group_id) else {
            self.status_notice = Some(format!("WorkGroup {} is gone", n.group_id));
            return;
        };
        if idx != self.active_group_idx {
            self.active_group_idx = idx;
            self.card_scroll_col = 0;
            self.session_page = 0;
        }
        if !self.groups[idx].tasks.iter().any(|t| t.id == n.task_id) {
            // The task was closed: show its WorkGroup's Main instead.
            self.status_notice = Some(format!("Task {} was closed", n.task_id));
            let main = self.groups[idx].steward_id.clone();
            self.selected_task_id = Some(main.clone());
            let _ = self.activate_or_preview_card(&main).await;
            return;
        }
        self.selected_task_id = Some(n.task_id.clone());
        let _ = self.activate_or_preview_card(&n.task_id).await;
    }

    async fn handle_notifications_key(&mut self, key: KeyEvent) {
        let Some(panel) = self.notif_panel().cloned() else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('m') | KeyCode::F(3) => {
                self.modal = None;
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_notification_selection(-1).await,
            KeyCode::Down | KeyCode::Char('j') => self.move_notification_selection(1).await,
            KeyCode::Home | KeyCode::Char('g') => self.select_notification(0).await,
            KeyCode::End | KeyCode::Char('G') => self.select_notification(usize::MAX).await,
            KeyCode::PageDown | KeyCode::Char('J') => {
                if let Some(PromptModal::Notifications(p)) = self.modal.as_mut() {
                    p.detail_scroll = p.detail_scroll.saturating_add(5);
                }
            }
            KeyCode::PageUp | KeyCode::Char('K') => {
                if let Some(PromptModal::Notifications(p)) = self.modal.as_mut() {
                    p.detail_scroll = p.detail_scroll.saturating_sub(5);
                }
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                self.switch_notification_tab(!panel.handled_tab).await;
            }
            KeyCode::Enter => self.jump_to_notification().await,
            KeyCode::Char(' ') if !panel.handled_tab => {
                if let Some(n) = panel.selected().filter(|n| n.is_open()) {
                    self.resolve_notifications_by_user(vec![n.id]).await;
                }
            }
            KeyCode::Char('a') if !panel.handled_tab => {
                let ids = panel
                    .items
                    .iter()
                    .filter(|n| n.is_open() && n.kind == NotificationKind::Info)
                    .map(|n| n.id)
                    .collect();
                self.resolve_notifications_by_user(ids).await;
            }
            KeyCode::Char('o') => {
                self.set_notifications_enabled(!self.prefs.notifications_enabled).await;
            }
            KeyCode::Char('u') => {
                if let Some(n) = panel.selected().filter(|n| !n.is_open()) {
                    let id = n.id;
                    self.reopen_notifications(vec![id]).await;
                    if let Some(PromptModal::Notifications(p)) = self.modal.as_mut() {
                        p.sticky.retain(|s| *s != id);
                    }
                    if panel.handled_tab {
                        self.status_notice = Some(format!("Reopened #{id}"));
                    }
                }
            }
            _ => {}
        }
    }

    async fn switch_notification_tab(&mut self, handled_tab: bool) {
        if let Some(PromptModal::Notifications(p)) = self.modal.as_mut() {
            *p = NotifPanel {
                handled_tab,
                ..NotifPanel::default()
            };
        }
        self.rebuild_notif_panel().await;
        self.select_notification(0).await;
    }

    async fn handle_notifications_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.last_hit.notif_switch_rect.is_some_and(|r| rect_contains(r, x, y)) {
                    self.set_notifications_enabled(!self.prefs.notifications_enabled).await;
                    return Ok(());
                }
                if let Some(&(handled, _)) = self
                    .last_hit
                    .notif_tab_rects
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    if self.notif_panel().is_some_and(|p| p.handled_tab != handled) {
                        self.switch_notification_tab(handled).await;
                    }
                    return Ok(());
                }
                if let Some(&(id, _)) = self
                    .last_hit
                    .notif_row_rects
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    let Some(panel) = self.notif_panel() else {
                        return Ok(());
                    };
                    let already = panel.selected_id == Some(id);
                    if let Some(idx) = panel.items.iter().position(|n| n.id == id) {
                        if already {
                            // A second click on the selected row goes to its task.
                            self.jump_to_notification().await;
                        } else {
                            self.select_notification(idx).await;
                        }
                    }
                    return Ok(());
                }
                if self
                    .last_hit
                    .notif_popup_rect
                    .is_some_and(|r| !rect_contains(r, x, y))
                {
                    self.modal = None;
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = matches!(mouse.kind, MouseEventKind::ScrollDown);
                let in_detail = self
                    .last_hit
                    .notif_detail_rect
                    .is_some_and(|r| rect_contains(r, x, y));
                if in_detail {
                    if let Some(PromptModal::Notifications(p)) = self.modal.as_mut() {
                        p.detail_scroll = if down {
                            p.detail_scroll.saturating_add(2)
                        } else {
                            p.detail_scroll.saturating_sub(2)
                        };
                    }
                } else {
                    self.move_notification_selection(if down { 1 } else { -1 }).await;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn refresh_state_and_screens(&mut self) -> Result<()> {
        if let Some(RpcResponse::State { groups, notifications_enabled, image_show, plugins_rev }) =
            self.rpc(&RpcRequest::GetState { group_id: None }).await
        {
            self.groups = groups;
            // Follows a change made elsewhere (`agstew notify on|off`, another TUI).
            self.prefs.notifications_enabled = notifications_enabled;
            if plugins_rev == 0 {
                // A daemon older than plugins (no `plugins_rev`, no `GetPlugins`): no rules, and
                // no request it would answer with an error on every refresh.
                if self.inline.rev != Some(0) {
                    self.inline.set_rules(0, &[], Vec::new());
                }
            } else if self.inline.rev != Some(plugins_rev) {
                self.load_plugin_rules().await;
            }
            self.take_image_show(image_show);
        }
        if self.groups.is_empty() {
            self.active_group_idx = 0;
            self.selected_task_id = None;
            self.focused_pane_task_id = None;
            if !self.screens.is_empty() {
                self.screens.clear();
                self.dirty = true;
            }
            return Ok(());
        }
        if self.active_group_idx >= self.groups.len() {
            self.active_group_idx = self.groups.len() - 1;
        }
        if matches!(self.modal, Some(PromptModal::Notifications(_))) {
            self.rebuild_notif_panel().await;
        }

        // An observer leaves the PTYs at the size the user's TUI gave them.
        let panes = if self.passive {
            Vec::new()
        } else {
            self.last_hit.panes.clone()
        };
        let reassert = std::mem::take(&mut self.reassert_pane_sizes);
        for (task_id, rows, cols) in pane_resizes(&panes, &self.known_pane_sizes, &self.screens, reassert) {
            let _ = self
                .rpc(&RpcRequest::ResizePty {
                    task_id: task_id.clone(),
                    rows,
                    cols,
                })
                .await;
            self.known_pane_sizes.insert(task_id, (rows, cols));
        }

        let group = &self.groups[self.active_group_idx];
        if self
            .selected_task_id
            .as_ref()
            .is_none_or(|id| !group.tasks.iter().any(|t| &t.id == id))
        {
            self.selected_task_id = Some(group.steward_id.clone());
        }

        let mut visible_session_ids: Vec<TaskId> = group
            .session_columns
            .iter()
            .flat_map(|c| c.panes.iter().map(|p| p.task_id.clone()))
            .collect();
        if let Some(ref preview_id) = group.preview_task_id {
            if !visible_session_ids.contains(preview_id)
                && group.tasks.iter().any(|t| &t.id == preview_id)
            {
                visible_session_ids.push(preview_id.clone());
            }
        }

        if self
            .focused_pane_task_id
            .as_ref()
            .is_none_or(|id| !visible_session_ids.contains(id))
        {
            self.focused_pane_task_id = visible_session_ids.first().cloned();
            if self.focused_pane_task_id.is_none() && self.mode == InputMode::TerminalFocus {
                self.mode = InputMode::Normal;
            }
        }

        if !visible_session_ids.is_empty() {
            if let Some(RpcResponse::Screens { screens }) = self
                .rpc(&RpcRequest::GetScreens {
                    task_ids: visible_session_ids,
                })
                .await
            {
                let fresh: HashMap<TaskId, ScreenSnapshot> = screens.into_iter().map(|s| (s.task_id.clone(), s)).collect();
                if fresh != self.screens {
                    self.screens = fresh;
                    self.dirty = true;
                }
            }
        } else if !self.screens.is_empty() {
            self.screens.clear();
            self.dirty = true;
        }

        Ok(())
    }

    fn open_settings_modal(&mut self) {
        self.context_menu = None;
        self.modal = Some(PromptModal::Settings { selected_row: 0 });
    }

    fn open_spawn_modal(&mut self, placement: Option<SessionMoveTarget>) {
        self.context_menu = None;
        // The task id (`t3`) already numbers the card, so the default title stays unnumbered.
        self.modal = Some(PromptModal::SpawnTask {
            title: TextInput::new("worker"),
            agent_idx: 0,
            command: TextInput::default(),
            use_worktree: false,
            worktree: TextInput::default(),
            pin: placement.is_some() || self.prefs.pin_new_tasks,
            placement,
            active_field: 0,
        });
    }

    /// "Append as the last column of the page being viewed" (creates a fresh page if the viewer
    /// is on the empty page past the last one).
    fn active_page_append_target(&self) -> SessionMoveTarget {
        SessionMoveTarget::InsertColumnInPage {
            page: self.session_page.min(self.real_page_count()),
            index: usize::MAX,
        }
    }

    fn open_new_group_modal(&mut self) {
        self.context_menu = None;
        self.modal = Some(PromptModal::NewGroup {
            name: TextInput::new(format!("group-{}", self.groups.len() + 1)),
        });
    }

    /// Pin a task as the last column of the page currently shown (not the last page).
    async fn pin_to_active_page(&mut self, task_id: TaskId) {
        let Some(gid) = self.active_group().map(|g| g.id.clone()) else {
            return;
        };
        // May be one past the last page (a fresh empty page): this creates it.
        let page = self.session_page.min(self.real_page_count());
        let _ = self
            .rpc(&RpcRequest::MoveSession {
                group_id: gid,
                task_id,
                target: SessionMoveTarget::InsertColumnInPage {
                    page,
                    index: usize::MAX,
                },
            })
            .await;
    }

    /// Pages that actually hold columns (0 when nothing is pinned).
    fn real_page_count(&self) -> usize {
        self.active_group()
            .map(|g| {
                g.session_columns
                    .iter()
                    .map(|c| c.page as usize + 1)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    fn session_page_count(&self) -> usize {
        self.active_group()
            .map(|g| {
                g.session_columns
                    .iter()
                    .map(|c| c.page as usize + 1)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
            .max(1)
    }

    /// Switch to the page holding global session column `col_idx` (the preview column, at
    /// `col_idx == len`, is shown on whatever page is active).
    fn ensure_session_col_visible(&mut self, col_idx: usize) {
        if let Some(page) = self
            .active_group()
            .and_then(|g| g.session_columns.get(col_idx))
            .map(|c| c.page as usize)
        {
            self.session_page = page;
        }
    }

    fn switch_session_page(&mut self, delta: isize) {
        let n = self.session_page_count() as isize;
        self.session_page = (self.session_page as isize + delta).clamp(0, n - 1) as usize;
    }

    /// Clicking an unpinned task card opens it in the single Temporary Preview Session Pane;
    /// clicking an already-pinned task card jumps straight to its pinned session pane!
    async fn activate_or_preview_card(&mut self, task_id: &str) -> Result<()> {
        let Some(g) = self.active_group().cloned() else {
            return Ok(());
        };
        self.selected_task_id = Some(task_id.to_string());

        if let Some(col_idx) = g
            .session_columns
            .iter()
            .position(|c| c.panes.iter().any(|p| p.task_id == task_id))
        {
            self.focused_pane_task_id = Some(task_id.to_string());
            self.ensure_session_col_visible(col_idx);
            return Ok(());
        }

        // Unpinned card -> display in the Temporary Preview Pane
        if self
            .rpc(&RpcRequest::SetPreview {
                group_id: g.id,
                task_id: Some(task_id.to_string()),
            })
            .await
            .is_some()
        {
            self.refresh_state_and_screens().await?;
            self.focused_pane_task_id = Some(task_id.to_string());
            let preview_col = self
                .active_group()
                .map(|grp| grp.session_columns.len())
                .unwrap_or(0);
            self.ensure_session_col_visible(preview_col);
        }
        Ok(())
    }

    async fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }

        if self.context_menu.is_some() {
            return self.handle_context_menu_key(key).await;
        }

        if self.modal.is_some() {
            return self.handle_modal_key(key).await;
        }

        self.status_notice = None;

        // tmux-style prefix: `Ctrl-b` then `q` (or `d`) detaches, so a stray `q` never quits.
        // Works in both modes; `Ctrl-b Ctrl-b` sends a literal Ctrl-b to the focused terminal.
        if self.prefix_armed {
            self.prefix_armed = false;
            match key.code {
                KeyCode::Char('q') | KeyCode::Char('d') => self.should_quit = true,
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    // `Ctrl-b c` is tmux's "create"; it maps to the new-task command.
                    let cmd = if c == 'c' { 'n' } else { c };
                    if PREFIX_COMMANDS.contains(cmd) {
                        self.run_normal_key(KeyEvent::new(KeyCode::Char(cmd), key.modifiers))
                            .await?;
                    }
                }
                _ if is_prefix_key(&key) && self.mode == InputMode::TerminalFocus => {
                    if let Some(tid) = self.focused_pane_task_id.clone() {
                        let _ = self
                            .rpc(&RpcRequest::WritePtyRaw {
                                task_id: tid,
                                data: vec![0x02],
                            })
                            .await;
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        if is_prefix_key(&key) {
            self.prefix_armed = true;
            self.status_notice = Some(
                "Ctrl-b … c new · x close · r rename · p pin · s/u split · q detach · ? help"
                    .to_string(),
            );
            return Ok(());
        }

        // Cmd+C (Super, reported via the kitty keyboard protocol) or Ctrl+Shift+C copies the
        // active in-pane selection instead of reaching the PTY. Plain Ctrl+C is never intercepted.
        if is_copy_chord(&key) && self.copy_current_selection() {
            return Ok(());
        }

        if self.mode == InputMode::TerminalFocus {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            if ctrl && matches!(key.code, KeyCode::Char('\\') | KeyCode::Char('g')) {
                self.mode = InputMode::Normal;
                return Ok(());
            }
            if shift && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                if let Some(tid) = self.focused_pane_task_id.clone() {
                    let delta = if key.code == KeyCode::PageUp { 12 } else { -12 };
                    let _ = self
                        .rpc(&RpcRequest::ScrollPty {
                            task_id: tid,
                            delta_lines: delta,
                        })
                        .await;
                }
                return Ok(());
            }
            self.selection = None;
            if let Some(tid) = self.focused_pane_task_id.clone() {
                if let Some(bytes) = encode_key_to_pty(key) {
                    let _ = self
                        .rpc(&RpcRequest::WritePtyRaw {
                            task_id: tid,
                            data: bytes,
                        })
                        .await;
                }
            } else {
                self.mode = InputMode::Normal;
            }
            return Ok(());
        }

        // Normal Mode: layout / lifecycle commands only run behind the `Ctrl-b` prefix, so
        // stray typing in Normal mode can't close, move or create anything.
        if let KeyCode::Char(c) = key.code {
            if PREFIX_COMMANDS.contains(c)
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                let shown = if c == 'n' { 'c' } else { c };
                self.status_notice = Some(format!("Use Ctrl-b {shown}"));
                return Ok(());
            }
        }
        self.run_normal_key(key).await
    }

    /// Normal-mode commands. Keys in [`PREFIX_COMMANDS`] only arrive here via `Ctrl-b <key>`.
    async fn run_normal_key(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Esc => {
                self.selection = None;
            }
            KeyCode::Char('?') | KeyCode::F(1) => {
                self.modal = Some(PromptModal::Keybindings);
            }
            KeyCode::Char('S') | KeyCode::F(2) => {
                self.open_settings_modal();
            }
            KeyCode::Char('m') | KeyCode::F(3) => {
                self.open_notifications().await;
            }
            KeyCode::PageUp => {
                if let Some(tid) = self.focused_pane_task_id.clone() {
                    let _ = self
                        .rpc(&RpcRequest::ScrollPty {
                            task_id: tid,
                            delta_lines: 12,
                        })
                        .await;
                }
            }
            KeyCode::PageDown => {
                if let Some(tid) = self.focused_pane_task_id.clone() {
                    let _ = self
                        .rpc(&RpcRequest::ScrollPty {
                            task_id: tid,
                            delta_lines: -12,
                        })
                        .await;
                }
            }
            KeyCode::End => {
                if let Some(tid) = self.focused_pane_task_id.clone() {
                    let _ = self
                        .rpc(&RpcRequest::ScrollPty {
                            task_id: tid,
                            delta_lines: i32::MIN,
                        })
                        .await;
                }
            }
            KeyCode::Tab => {
                // Termius sends a double tap as a Tab keystroke: right after a tap on a group
                // tab it is that gesture, not a request for the next group.
                let double_tap = self.group_tab_tapped_at.take().is_some_and(|t| t.elapsed() < TAB_AFTER_TAB_TAP);
                if !self.groups.is_empty() && !double_tap {
                    self.active_group_idx = (self.active_group_idx + 1) % self.groups.len();
                    self.card_scroll_col = 0;
                    self.session_page = 0;
                }
            }
            KeyCode::BackTab => {
                if !self.groups.is_empty() {
                    self.active_group_idx =
                        (self.active_group_idx + self.groups.len() - 1) % self.groups.len();
                    self.card_scroll_col = 0;
                    self.session_page = 0;
                }
            }
            KeyCode::Char(d @ '1'..='9') => {
                let idx = (d as usize) - ('1' as usize);
                if idx < self.groups.len() {
                    self.active_group_idx = idx;
                    self.card_scroll_col = 0;
                    self.session_page = 0;
                }
            }
            KeyCode::Char('g') => self.open_new_group_modal(),
            KeyCode::Char('G') => {
                if let Some(g) = self.active_group() {
                    self.modal = Some(PromptModal::RenameGroup {
                        group_id: g.id.clone(),
                        buffer: TextInput::new(g.name.clone()),
                    });
                }
            }
            KeyCode::Char('h') | KeyCode::Left => self.move_card_selection(-1, 0),
            KeyCode::Char('l') | KeyCode::Right => self.move_card_selection(1, 0),
            KeyCode::Char('k') | KeyCode::Up => self.move_card_selection(0, -1),
            KeyCode::Char('j') | KeyCode::Down => self.move_card_selection(0, 1),
            KeyCode::Char('H') => self.keyboard_shift_card(-1, 0).await?,
            KeyCode::Char('L') => self.keyboard_shift_card(1, 0).await?,
            KeyCode::Char('K') => self.keyboard_shift_card(0, -1).await?,
            KeyCode::Char('J') => self.keyboard_shift_card(0, 1).await?,
            KeyCode::Char(',') => self.scroll_cards(-1),
            KeyCode::Char('.') => self.scroll_cards(1),
            KeyCode::Char('[') => self.switch_session_page(-1),
            KeyCode::Char(']') => self.switch_session_page(1),
            KeyCode::Char('w') => {
                self.context_menu = None;
                self.modal = Some(PromptModal::PageLayout);
            }
            KeyCode::Char('{') => self.cycle_focused_pane(-1),
            KeyCode::Char('}') => self.cycle_focused_pane(1),
            KeyCode::Char('p') => {
                if let (Some(g), Some(tid)) =
                    (self.active_group().cloned(), self.selected_task_id.clone())
                {
                    let currently_pinned = g
                        .tasks
                        .iter()
                        .find(|t| t.id == tid)
                        .map(|t| t.pinned)
                        .unwrap_or(false);
                    self.execute_context_action(ContextAction::SetPin {
                        task_id: tid,
                        pinned: !currently_pinned,
                    })
                    .await?;
                }
            }
            KeyCode::Char('s') => self.keyboard_split_selected_into_focused_col().await?,
            KeyCode::Char('u') => self.keyboard_unsplit_focused_pane().await?,
            KeyCode::Char('<') => self.keyboard_move_focused_col(-1).await?,
            KeyCode::Char('>') => self.keyboard_move_focused_col(1).await?,
            KeyCode::Char('r') => {
                if let (Some(g), Some(tid)) = (self.active_group(), self.selected_task_id.clone()) {
                    if let Some(task) = g.tasks.iter().find(|t| t.id == tid) {
                        self.modal = Some(PromptModal::RenameTask {
                            task_id: tid,
                            buffer: TextInput::new(task.title.clone()),
                        });
                    }
                }
            }
            KeyCode::Char('n') => {
                self.open_spawn_modal(None);
            }
            KeyCode::Char('x') => {
                if let Some(tid) = self.selected_task_id.clone() {
                    self.prompt_confirm_close_task(&tid).await;
                }
            }
            KeyCode::Enter | KeyCode::Char('i') => {
                if let Some(sel) = self.selected_task_id.clone() {
                    self.activate_or_preview_card(&sel).await?;
                }
                if self.focused_pane_task_id.is_some() {
                    self.mode = InputMode::TerminalFocus;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn handle_modal_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(mut modal) = self.modal.take() else {
            return Ok(());
        };

        if let PromptModal::PageLayout = modal {
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('w') => {
                    return Ok(());
                }
                KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('[') => {
                    self.switch_session_page(-1)
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(']') => {
                    self.switch_session_page(1)
                }
                _ => {}
            }
            self.modal = Some(modal);
            return Ok(());
        }

        if let PromptModal::Restore(mut panel) = modal {
            let rows = panel.rows().len();
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => panel.cursor = panel.cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => panel.cursor = (panel.cursor + 1).min(rows.saturating_sub(1)),
                KeyCode::Char(' ') => panel.toggle(),
                KeyCode::Char('a') => panel.toggle_all(),
                KeyCode::Enter => {
                    if panel.checked.is_empty() {
                        self.status_notice = Some("Nothing checked: Space checks a task, `d` declines".into());
                    } else {
                        self.restore_snapshot(panel.selection()).await;
                        return Ok(());
                    }
                }
                KeyCode::Char('d') => {
                    let _ = self.rpc(&RpcRequest::DiscardRestorable).await;
                    self.status_notice = Some("Not restored: the saved session was archived in ~/.agstew/state/archive/".into());
                    self.create_deferred_first_group().await;
                    return Ok(());
                }
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.status_notice = Some("Not restored now: `agstew resume` restores it later".into());
                    self.create_deferred_first_group().await;
                    return Ok(());
                }
                _ => {}
            }
            self.modal = Some(PromptModal::Restore(panel));
            return Ok(());
        }

        if let PromptModal::Notifications(_) = modal {
            self.modal = Some(modal);
            self.handle_notifications_key(key).await;
            return Ok(());
        }

        if let PromptModal::Keybindings = modal {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::F(1)
            ) {
                return Ok(());
            }
            self.modal = Some(modal);
            return Ok(());
        }

        if let PromptModal::ConfirmClose {
            target,
            mut confirm_focused,
        } = modal
        {
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Char('q') => {
                    return Ok(());
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.perform_confirmed_close(target).await?;
                    return Ok(());
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    let mut target = target;
                    toggle_worktree_removal(&mut target);
                    self.modal = Some(PromptModal::ConfirmClose {
                        target,
                        confirm_focused,
                    });
                    return Ok(());
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    confirm_focused = !confirm_focused;
                    self.modal = Some(PromptModal::ConfirmClose {
                        target,
                        confirm_focused,
                    });
                    return Ok(());
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if confirm_focused {
                        self.perform_confirmed_close(target).await?;
                    }
                    return Ok(());
                }
                _ => {
                    self.modal = Some(PromptModal::ConfirmClose {
                        target,
                        confirm_focused,
                    });
                    return Ok(());
                }
            }
        }

        if let PromptModal::Settings {
            ref mut selected_row,
        } = modal
        {
            match key.code {
                KeyCode::Esc | KeyCode::Char('S') | KeyCode::Char('q') | KeyCode::F(2) => {
                    return Ok(());
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    *selected_row = (*selected_row + SETTINGS_ROWS - 1) % SETTINGS_ROWS;
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    *selected_row = (*selected_row + 1) % SETTINGS_ROWS;
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    self.adjust_setting(*selected_row, -1).await?;
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter | KeyCode::Char(' ') => {
                    self.adjust_setting(*selected_row, 1).await?;
                }
                _ => {}
            }
            self.modal = Some(modal);
            return Ok(());
        }

        // Editing keys (←/→, Home/End, Backspace/Delete, typed chars, Ctrl-A/E/U/K) go to the
        // focused text field first; Enter / Esc / Tab / ↑↓ stay with the modal.
        if let Some(input) = active_text_input(&mut modal) {
            if input.handle_key(&key) {
                self.modal = Some(modal);
                return Ok(());
            }
        }

        match key.code {
            KeyCode::Esc => {
                return Ok(());
            }
            KeyCode::Tab | KeyCode::Down => {
                if let PromptModal::SpawnTask {
                    active_field,
                    use_worktree,
                    ..
                } = &mut modal
                {
                    *active_field = (*active_field + 1) % 6;
                    if *active_field == 4 && !*use_worktree {
                        *active_field = 5;
                    }
                }
                self.modal = Some(modal);
                return Ok(());
            }
            KeyCode::BackTab | KeyCode::Up => {
                if let PromptModal::SpawnTask {
                    active_field,
                    use_worktree,
                    ..
                } = &mut modal
                {
                    *active_field = (*active_field + 5) % 6;
                    if *active_field == 4 && !*use_worktree {
                        *active_field = 3;
                    }
                }
                self.modal = Some(modal);
                return Ok(());
            }
            KeyCode::Left => {
                if let PromptModal::SpawnTask {
                    ref mut agent_idx,
                    active_field: 1,
                    ..
                } = modal
                {
                    *agent_idx = (*agent_idx + AGENT_CHOICES.len() - 1) % AGENT_CHOICES.len();
                }
                self.modal = Some(modal);
                return Ok(());
            }
            KeyCode::Right => {
                if let PromptModal::SpawnTask {
                    ref mut agent_idx,
                    active_field: 1,
                    ..
                } = modal
                {
                    *agent_idx = (*agent_idx + 1) % AGENT_CHOICES.len();
                }
                self.modal = Some(modal);
                return Ok(());
            }
            KeyCode::Enter => {
                match modal {
                    PromptModal::RenameTask { task_id, buffer } => {
                        let trimmed = buffer.trim().to_string();
                        if !trimmed.is_empty() {
                            let _ = self
                                .client
                                .request(&RpcRequest::UpdateTask(UpdateTaskParams {
                                    task_id,
                                    title: Some(trimmed),
                                    status: None,
                                    summary: None,
                                    agent_id: None,
                                    agent_pid: None,
                                    agent_session: None,
                                }))
                                .await;
                        }
                    }
                    PromptModal::RenameGroup { group_id, buffer } => {
                        let trimmed = buffer.trim().to_string();
                        if !trimmed.is_empty() {
                            let _ = self
                                .client
                                .request(&RpcRequest::RenameGroup {
                                    group_id,
                                    name: trimmed,
                                })
                                .await;
                        }
                    }
                    PromptModal::NewGroup { name } => {
                        let name = name.trim().to_string();
                        // Start Main where the current group's Main is (or the TUI launch dir).
                        let root_dir = self
                            .active_group()
                            .map(|g| g.root_dir.clone())
                            .or_else(|| {
                                std::env::current_dir()
                                    .ok()
                                    .map(|p| p.to_string_lossy().to_string())
                            })
                            .unwrap_or_else(|| ".".to_string());
                        if !name.is_empty()
                            && self
                                .rpc(&RpcRequest::CreateGroup(CreateGroupParams {
                                    name,
                                    root_dir,
                                    steward_title: None,
                                    steward_agent: None,
                                    steward_command: None,
                                    rows: Some(24),
                                    cols: Some(80),
                                }))
                                .await
                                .is_some()
                        {
                            self.refresh_state_and_screens().await?;
                            self.active_group_idx = self.groups.len().saturating_sub(1);
                        }
                    }
                    PromptModal::SpawnTask {
                        title,
                        agent_idx,
                        command,
                        use_worktree,
                        worktree,
                        pin,
                        placement,
                        ..
                    } => {
                        if let Some(gid) = self.active_group().map(|g| g.id.clone()) {
                            let agent_choice =
                                AGENT_CHOICES.get(agent_idx).copied().unwrap_or("shell");
                            let (agent_opt, prompt_opt, cmd_vec) = if agent_choice == "shell" {
                                let cv = if command.trim().is_empty() {
                                    Vec::new()
                                } else {
                                    vec![
                                        "/bin/sh".to_string(),
                                        "-lc".to_string(),
                                        command.trim().to_string(),
                                    ]
                                };
                                (None, None, cv)
                            } else {
                                let pr = if command.trim().is_empty() {
                                    None
                                } else {
                                    Some(command.trim().to_string())
                                };
                                (Some(agent_choice.to_string()), pr, Vec::new())
                            };
                            let wt = if !use_worktree || worktree.trim().is_empty() {
                                None
                            } else {
                                Some(worktree.trim().to_string())
                            };
                            let effective_pin = pin || placement.is_some();
                            // Pinned without an explicit spot → the page being viewed.
                            let placement = placement.or_else(|| {
                                effective_pin.then(|| self.active_page_append_target())
                            });
                            if let Some(RpcResponse::TaskSpawned { task }) = self
                                .rpc(&RpcRequest::SpawnTask(SpawnTaskParams {
                                    group_id: Some(gid.clone()),
                                    parent_id: None,
                                    title: if title.trim().is_empty() {
                                        "worker".to_string()
                                    } else {
                                        title.trim().to_string()
                                    },
                                    summary: None,
                                    agent: agent_opt,
                                    prompt: prompt_opt,
                                    model: None,
                                    effort: None,
                                    command: cmd_vec,
                                    cwd: None,
                                    worktree: wt,
                                    pin: effective_pin,
                                    placement,
                                    rows: Some(24),
                                    cols: Some(80),
                                }))
                                .await
                            {
                                self.selected_task_id = Some(task.id.clone());
                                if effective_pin {
                                    self.focused_pane_task_id = Some(task.id);
                                } else {
                                    let _ = self.activate_or_preview_card(&task.id).await;
                                }
                            }
                        }
                    }
                    PromptModal::Keybindings
                    | PromptModal::Notifications(_)
                    | PromptModal::Settings { .. }
                    | PromptModal::ConfirmClose { .. }
                    | PromptModal::Restore(_)
                    | PromptModal::PageLayout => {}
                }
                return Ok(());
            }
            KeyCode::Char(c) => {
                // Text fields were handled above; these are the non-text SpawnTask fields.
                if let PromptModal::SpawnTask {
                    title,
                    agent_idx,
                    use_worktree,
                    worktree,
                    pin,
                    active_field,
                    ..
                } = &mut modal
                {
                    match *active_field {
                        1 if c == ' ' || c == 'l' => {
                            *agent_idx = (*agent_idx + 1) % AGENT_CHOICES.len();
                        }
                        1 if c == 'h' => {
                            *agent_idx =
                                (*agent_idx + AGENT_CHOICES.len() - 1) % AGENT_CHOICES.len();
                        }
                        3 if c == ' ' => {
                            *use_worktree = !*use_worktree;
                            if *use_worktree {
                                if worktree.trim().is_empty() {
                                    worktree.set(worktree_slug(title));
                                }
                                *active_field = 4;
                            }
                        }
                        5 if c == ' ' => *pin = !*pin,
                        _ => {}
                    }
                }
                self.modal = Some(modal);
            }
            _ => {
                self.modal = Some(modal);
            }
        }
        Ok(())
    }

    async fn adjust_setting(&mut self, row: usize, dir: isize) -> Result<()> {
        match row {
            0 => {
                let cur = THEMES.iter().position(|t| t.id == th().id).unwrap_or(0) as isize;
                let next = &THEMES[(cur + dir).rem_euclid(THEMES.len() as isize) as usize];
                set_theme(next.id);
                let _ = self
                    .client
                    .request(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: Some(next.id.to_string()),
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: None,
                        steward_picks_model: None,
                        auto_approve: None,
                    })
                    .await;
            }
            1 => {
                let cur_idx = IDLE_PRESETS_MS
                    .iter()
                    .position(|v| *v == self.prefs.idle_threshold_ms)
                    .unwrap_or(1);
                let next_idx =
                    (cur_idx as isize + dir).rem_euclid(IDLE_PRESETS_MS.len() as isize) as usize;
                let ms = IDLE_PRESETS_MS[next_idx];
                self.prefs.idle_threshold_ms = ms;
                let _ = self
                    .client
                    .request(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: Some(ms),
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: None,
                        steward_picks_model: None,
                        auto_approve: None,
                    })
                    .await;
            }
            2 => {
                self.prefs.mouse_wheel_always_scrollback =
                    !self.prefs.mouse_wheel_always_scrollback;
            }
            3 => {
                self.prefs.auto_copy_selection = !self.prefs.auto_copy_selection;
            }
            4 => {
                self.prefs.pin_new_tasks = !self.prefs.pin_new_tasks;
                let _ = self
                    .client
                    .request(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: Some(self.prefs.pin_new_tasks),
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: None,
                        steward_picks_model: None,
                        auto_approve: None,
                    })
                    .await;
            }
            5 => self.set_notifications_enabled(!self.prefs.notifications_enabled).await,
            6 => {
                let on = !self.prefs.save_screen_history;
                if let Some(RpcResponse::Settings { settings }) = self
                    .rpc(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: Some(on),
                        delegation_reminder: None,
                        steward_picks_model: None,
                        auto_approve: None,
                    })
                    .await
                {
                    self.prefs.save_screen_history = settings.save_screen_history;
                    self.status_notice = Some(if on {
                        "Screen history is saved for a restore after a reboot (~/.agstew/state, 0600)".into()
                    } else {
                        "Screen history is no longer saved; what was saved is deleted".into()
                    });
                }
            }
            7 => {
                let on = !self.prefs.delegation_reminder;
                if let Some(RpcResponse::Settings { settings }) = self
                    .rpc(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: Some(on),
                        steward_picks_model: None,
                        auto_approve: None,
                    })
                    .await
                {
                    self.prefs.delegation_reminder = settings.delegation_reminder;
                    self.status_notice = Some(if settings.delegation_reminder {
                        "Main gets a one-line delegation reminder with every prompt (where its agent has a per-prompt hook)".into()
                    } else {
                        "No per-turn delegation reminder for Main (its guide still has the rule)".into()
                    });
                }
            }
            8 => {
                let on = !self.prefs.steward_picks_model;
                if let Some(RpcResponse::Settings { settings }) = self
                    .rpc(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: None,
                        steward_picks_model: Some(on),
                        auto_approve: None,
                    })
                    .await
                {
                    self.prefs.steward_picks_model = settings.steward_picks_model;
                    self.status_notice = Some(if settings.steward_picks_model {
                        "Main is guided to choose --model and --effort by subtask complexity".into()
                    } else {
                        "Main uses each agent's default model and effort (explicit --model/--effort still work)".into()
                    });
                }
            }
            9 => {
                let on = !self.prefs.auto_approve;
                if let Some(RpcResponse::Settings { settings }) = self
                    .rpc(&RpcRequest::UpdateSettings {
                        idle_threshold_ms: None,
                        group_id: None,
                        preferred_card_rows: None,
                        theme: None,
                        pin_new_tasks: None,
                        blocked_escalation_ms: None,
                        notifications_enabled: None,
                        save_screen_history: None,
                        delegation_reminder: None,
                        steward_picks_model: None,
                        auto_approve: Some(on),
                    })
                    .await
                {
                    self.prefs.auto_approve = settings.auto_approve;
                    self.status_notice = Some(if settings.auto_approve {
                        "Newly spawned agent tasks start in auto-approve mode (agy/claude bypass, codex --dangerously-bypass-approvals-and-sandbox, opencode allow)".into()
                    } else {
                        "Newly spawned agent tasks use each agent's normal approval prompts".into()
                    });
                }
            }
            10 => {
                self.selection = None;
                self.status_notice = Some("Selection cleared".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    /// Turn notifications on or off for everyone (a daemon setting, like the Settings row).
    async fn set_notifications_enabled(&mut self, on: bool) {
        let resp = self
            .rpc(&RpcRequest::UpdateSettings {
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
            })
            .await;
        if let Some(RpcResponse::Settings { settings }) = resp {
            self.prefs.notifications_enabled = settings.notifications_enabled;
            self.status_notice = Some(if settings.notifications_enabled {
                "Notifications on".to_string()
            } else {
                "Notifications off: no new ones, no markers (o in the center, or Settings, turns them on)".to_string()
            });
        }
    }

    /// Mouse handling inside the page layout popup: drag mini panes to rearrange sessions across
    /// pages (drop on the dashed box to create a page); click a page or pane to open it.
    async fn handle_page_layout_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self
                    .last_hit
                    .layout_add_page_rect
                    .is_some_and(|r| rect_contains(r, x, y))
                {
                    // Open a fresh empty page; it becomes real once something is pinned there.
                    self.session_page = self.real_page_count();
                    self.modal = None;
                } else if let Some(p) = self
                    .last_hit
                    .layout_panes
                    .iter()
                    .find(|p| rect_contains(p.rect, x, y))
                    .cloned()
                {
                    self.drag_source = Some(DragSource::SessionPane { task_id: p.task_id });
                    self.drag_start_pos = Some((x, y));
                    self.drop_preview = None;
                } else if let Some(&(page, _)) = self
                    .last_hit
                    .layout_page_rects
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    self.session_page = page;
                    self.modal = None;
                } else if self
                    .last_hit
                    .layout_popup_rect
                    .is_some_and(|r| !rect_contains(r, x, y))
                {
                    self.modal = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let (Some(_), Some((sx, sy)), Some(g)) = (
                    self.drag_source.as_ref(),
                    self.drag_start_pos,
                    self.active_group().cloned(),
                ) {
                    if x.abs_diff(sx) >= 2 || y.abs_diff(sy) >= 1 {
                        self.drop_preview = compute_layout_drop(&self.last_hit, &g, x, y);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let src = self.drag_source.take();
                let moved = self
                    .drag_start_pos
                    .take()
                    .is_some_and(|(sx, sy)| x.abs_diff(sx) >= 2 || y.abs_diff(sy) >= 1);
                let preview = self.drop_preview.take();
                let Some(DragSource::SessionPane { task_id }) = src else {
                    return Ok(());
                };
                match preview {
                    Some(DropPreview::Session { target, .. }) if moved => {
                        if let Some(gid) = self.active_group().map(|g| g.id.clone()) {
                            let _ = self
                                .rpc(&RpcRequest::MoveSession {
                                    group_id: gid,
                                    task_id,
                                    target,
                                })
                                .await;
                            self.refresh_state_and_screens().await?;
                        }
                    }
                    _ if !moved => {
                        // Plain click on a mini pane: open its page and focus it.
                        if let Some(p) = self.last_hit.layout_panes.iter().find(|p| p.task_id == task_id) {
                            self.session_page = p.page;
                        }
                        self.focused_pane_task_id = Some(task_id.clone());
                        self.selected_task_id = Some(task_id);
                        self.modal = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Resize the two session areas separated by `handle` so the border follows the pointer.
    /// Weights are renormalized to a ~10000 total for fine-grained ratios.
    async fn apply_resize_drag(&mut self, handle: ResizeHandle, x: u16, y: u16) {
        let Some(gidx) = self.groups.get(self.active_group_idx).map(|_| self.active_group_idx) else {
            return;
        };
        let (pos, start, total, min) = match handle.kind {
            ResizeKind::Columns { .. } => (
                x,
                handle.first.x,
                handle.first.width + handle.second.width,
                SESSION_MIN_RESIZE_WIDTH,
            ),
            ResizeKind::Panes { .. } => (
                y,
                handle.first.y,
                handle.first.height + handle.second.height,
                SESSION_MIN_RESIZE_HEIGHT,
            ),
        };
        if total < min * 2 {
            return;
        }
        let first_len = (pos + 1).saturating_sub(start).clamp(min, total - min);

        let group = &mut self.groups[gidx];
        let (col_index, weights): (Option<usize>, Vec<u16>) = {
            let (mut ws, a, b, col_index): (Vec<f64>, usize, usize, Option<usize>) = match handle.kind {
                ResizeKind::Columns { left, right } => {
                    // Columns of every page plus a trailing entry for the preview column.
                    let mut ws: Vec<f64> = group
                        .session_columns
                        .iter()
                        .map(|c| c.weight.max(1) as f64)
                        .collect();
                    ws.push(group.preview_weight.max(1) as f64);
                    (ws, left, right, None)
                }
                ResizeKind::Panes { col, upper } => match group.session_columns.get(col) {
                    Some(c) => (
                        c.panes.iter().map(|p| p.weight.max(1) as f64).collect(),
                        upper,
                        upper + 1,
                        Some(col),
                    ),
                    None => return,
                },
            };
            if a >= ws.len() || b >= ws.len() {
                return;
            }
            let pair = ws[a] + ws[b];
            ws[a] = pair * first_len as f64 / total as f64;
            ws[b] = pair - ws[a];
            let sum: f64 = ws.iter().sum();
            let scaled = ws
                .iter()
                .map(|w| ((w * 10_000.0 / sum).round() as u16).clamp(1, 10_000))
                .collect();
            (col_index, scaled)
        };

        // Optimistic local update so the border tracks the pointer without waiting for a refresh.
        match col_index {
            None => {
                for (c, w) in group.session_columns.iter_mut().zip(&weights) {
                    c.weight = *w;
                }
                if let Some(w) = weights.get(group.session_columns.len()) {
                    group.preview_weight = *w;
                }
            }
            Some(ci) => {
                if let Some(c) = group.session_columns.get_mut(ci) {
                    for (p, w) in c.panes.iter_mut().zip(&weights) {
                        p.weight = *w;
                    }
                }
            }
        }
        let group_id = group.id.clone();
        let _ = self
            .client
            .request(&RpcRequest::SetSessionWeights {
                group_id,
                col_index,
                weights,
            })
            .await;
    }

    /// Flat card order of the active group (cards auto-wrap into rows by width).
    fn card_order(&self) -> Vec<TaskId> {
        self.active_group().map(card_flow).unwrap_or_default()
    }

    fn cards_per_row(&self) -> usize {
        self.last_hit.cards_per_row.max(1)
    }

    /// Largest valid card-row scroll offset for the last rendered geometry.
    fn max_card_scroll(&self) -> usize {
        let total_rows = (self.card_order().len() + 1).div_ceil(self.cards_per_row());
        total_rows.saturating_sub(self.last_hit.card_visible_rows.max(1))
    }

    fn scroll_cards(&mut self, delta: isize) {
        let next = (self.card_scroll_col as isize + delta).max(0) as usize;
        self.card_scroll_col = next.min(self.max_card_scroll());
    }

    /// Move the selection through the wrapped card flow: `dx` steps along the order, `dy` jumps a row.
    fn move_card_selection(&mut self, dx: isize, dy: isize) {
        let order = self.card_order();
        if order.is_empty() {
            return;
        }
        let per_row = self.cards_per_row();
        let cur = self
            .selected_task_id
            .as_ref()
            .and_then(|id| order.iter().position(|t| t == id))
            .unwrap_or(0);
        let next = (cur as isize + dx + dy * per_row as isize).clamp(0, order.len() as isize - 1)
            as usize;
        self.selected_task_id = Some(order[next].clone());
        let row = next / per_row;
        let visible = self.last_hit.card_visible_rows.max(1);
        if row < self.card_scroll_col {
            self.card_scroll_col = row;
        } else if row >= self.card_scroll_col + visible {
            self.card_scroll_col = row + 1 - visible;
        }
    }

    /// Shift the selected card along the flat order (`H`/`L` by one, `K`/`J` by one row).
    async fn keyboard_shift_card(&mut self, dx: isize, dy: isize) -> Result<()> {
        let (Some(g), Some(tid)) = (self.active_group().cloned(), self.selected_task_id.clone())
        else {
            return Ok(());
        };
        let order = card_flow(&g);
        let Some(cur) = order.iter().position(|t| t == &tid) else {
            return Ok(());
        };
        let per_row = self.cards_per_row() as isize;
        let dest = (cur as isize + dx + dy * per_row).clamp(0, order.len() as isize - 1) as usize;
        if dest == cur {
            return Ok(());
        }
        // `index` counts positions before removal, so moving forward needs one extra slot.
        let index = if dest > cur { dest + 1 } else { dest };
        let _ = self
            .rpc(&RpcRequest::MoveCard {
                group_id: g.id,
                task_id: tid,
                target: CardMoveTarget::ToRow { row: 0, index },
            })
            .await;
        Ok(())
    }

    fn cycle_focused_pane(&mut self, delta: isize) {
        let Some(g) = self.active_group() else {
            return;
        };
        let mut flat: Vec<(usize, TaskId)> = g
            .session_columns
            .iter()
            .enumerate()
            .flat_map(|(c_idx, col)| col.panes.iter().map(move |p| (c_idx, p.task_id.clone())))
            .collect();
        if let Some(ref pid) = g.preview_task_id {
            if !flat.iter().any(|(_, tid)| tid == pid) {
                flat.push((g.session_columns.len(), pid.clone()));
            }
        }
        if flat.is_empty() {
            return;
        }
        let cur = self
            .focused_pane_task_id
            .as_ref()
            .and_then(|id| flat.iter().position(|(_, t)| t == id))
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(flat.len() as isize) as usize;
        let (col_idx, tid) = flat[next].clone();
        self.focused_pane_task_id = Some(tid.clone());
        self.selected_task_id = Some(tid);
        self.ensure_session_col_visible(col_idx);
    }

    async fn keyboard_split_selected_into_focused_col(&mut self) -> Result<()> {
        let Some(g) = self.active_group().cloned() else {
            return Ok(());
        };
        let Some(sel_id) = self.selected_task_id.clone() else {
            return Ok(());
        };
        if g.session_columns.is_empty() {
            let _ = self
                .rpc(&RpcRequest::SetPin {
                    task_id: sel_id,
                    pinned: true,
                })
                .await;
            return Ok(());
        }

        let target_col = self
            .focused_pane_task_id
            .as_ref()
            .and_then(|fid| {
                g.session_columns
                    .iter()
                    .position(|c| c.panes.iter().any(|p| &p.task_id == fid))
            })
            .unwrap_or(0);

        let final_col = if g.session_columns[target_col]
            .panes
            .iter()
            .all(|p| p.task_id == sel_id)
        {
            if target_col > 0 {
                target_col - 1
            } else if target_col + 1 < g.session_columns.len() {
                target_col + 1
            } else {
                return Ok(());
            }
        } else {
            target_col
        };

        let pane_count = g.session_columns[final_col].panes.len();
        if self
            .rpc(&RpcRequest::MoveSession {
                group_id: g.id,
                task_id: sel_id.clone(),
                target: SessionMoveTarget::SplitInColumn {
                    col_index: final_col,
                    pane_index: pane_count,
                },
            })
            .await
            .is_some()
        {
            self.focused_pane_task_id = Some(sel_id);
        }
        Ok(())
    }

    async fn keyboard_unsplit_focused_pane(&mut self) -> Result<()> {
        let (Some(g), Some(fid)) =
            (self.active_group().cloned(), self.focused_pane_task_id.clone())
        else {
            return Ok(());
        };
        let Some(col_idx) = g
            .session_columns
            .iter()
            .position(|c| c.panes.iter().any(|p| p.task_id == fid))
        else {
            return Ok(());
        };
        if g.session_columns[col_idx].panes.len() <= 1 {
            return Ok(());
        }
        let _ = self
            .rpc(&RpcRequest::MoveSession {
                group_id: g.id,
                task_id: fid,
                target: SessionMoveTarget::InsertColumn {
                    col_index: col_idx + 1,
                },
            })
            .await;
        Ok(())
    }

    async fn keyboard_move_focused_col(&mut self, delta: isize) -> Result<()> {
        let (Some(g), Some(fid)) =
            (self.active_group().cloned(), self.focused_pane_task_id.clone())
        else {
            return Ok(());
        };
        let Some(col_idx) = g
            .session_columns
            .iter()
            .position(|c| c.panes.iter().any(|p| p.task_id == fid))
        else {
            return Ok(());
        };
        let new_col = if delta < 0 {
            col_idx.saturating_sub(1)
        } else {
            (col_idx + 2).min(g.session_columns.len() + 1)
        };
        let _ = self
            .rpc(&RpcRequest::MoveSession {
                group_id: g.id,
                task_id: fid,
                target: SessionMoveTarget::InsertColumn { col_index: new_col },
            })
            .await;
        Ok(())
    }

    async fn handle_context_menu_key(&mut self, key: KeyEvent) -> Result<()> {
        let Some(mut menu) = self.context_menu.take() else {
            return Ok(());
        };
        if menu.items.is_empty() {
            return Ok(());
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                return Ok(());
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                menu.selected = (menu.selected + menu.items.len() - 1) % menu.items.len();
                self.context_menu = Some(menu);
            }
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                menu.selected = (menu.selected + 1) % menu.items.len();
                self.context_menu = Some(menu);
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let action = menu.items[menu.selected].action.clone();
                self.execute_context_action(action).await?;
            }
            _ => {
                self.context_menu = Some(menu);
            }
        }
        Ok(())
    }

    /// Copy the non-empty selection (if any) to the clipboard. Returns `true` when a selection existed.
    fn copy_current_selection(&mut self) -> bool {
        let Some(sel) = self.selection.as_ref().filter(|s| s.is_non_empty()) else {
            return false;
        };
        let text = self
            .screens
            .get(&sel.task_id)
            .map(|screen| extract_selected_text(screen, sel))
            .unwrap_or_default();
        self.status_notice = Some(if text.is_empty() {
            "Nothing to copy".to_string()
        } else if copy_to_system_clipboard(&text) {
            format!("Copied {} chars", text.chars().count())
        } else {
            "Copy failed: no clipboard tool available".to_string()
        });
        true
    }

    async fn execute_context_action(&mut self, action: ContextAction) -> Result<()> {
        self.context_menu = None;
        match action {
            ContextAction::CopySelection => {
                self.copy_current_selection();
            }
            ContextAction::OpenNewSubtaskModal { placement } => {
                self.open_spawn_modal(placement);
            }
            ContextAction::QuickSpawn {
                agent,
                placement,
                promote_preview_task,
            } => {
                if let Some(prev_tid) = promote_preview_task {
                    self.pin_to_active_page(prev_tid).await;
                }
                if let Some(g) = self.active_group().cloned() {
                    let title = agent.clone().unwrap_or_else(|| "worker".to_string());
                    let should_pin = placement.is_some() || self.prefs.pin_new_tasks;
                    let placement =
                        placement.or_else(|| should_pin.then(|| self.active_page_append_target()));
                    if let Some(RpcResponse::TaskSpawned { task }) = self
                        .rpc(&RpcRequest::SpawnTask(SpawnTaskParams {
                            group_id: Some(g.id),
                            parent_id: None,
                            title,
                            summary: None,
                            agent,
                            prompt: None,
                            model: None,
                            effort: None,
                            command: Vec::new(),
                            cwd: None,
                            worktree: None,
                            pin: should_pin,
                            placement: placement.clone(),
                            rows: Some(24),
                            cols: Some(80),
                        }))
                        .await
                    {
                        self.selected_task_id = Some(task.id.clone());
                        if should_pin {
                            self.focused_pane_task_id = Some(task.id.clone());
                            self.mode = InputMode::TerminalFocus;
                            self.refresh_state_and_screens().await?;
                            if let Some(SessionMoveTarget::InsertColumn { col_index }) = placement {
                                self.ensure_session_col_visible(col_index);
                            }
                        } else {
                            self.activate_or_preview_card(&task.id).await?;
                        }
                    }
                }
            }
            ContextAction::PreviewOrFocusTask { task_id } => {
                self.activate_or_preview_card(&task_id).await?;
            }
            ContextAction::SetPin { task_id, pinned } => {
                if pinned {
                    self.pin_to_active_page(task_id.clone()).await;
                } else {
                    let _ = self
                        .client
                        .request(&RpcRequest::SetPin {
                            task_id: task_id.clone(),
                            pinned,
                        })
                        .await;
                }
                if pinned {
                    self.focused_pane_task_id = Some(task_id);
                }
                self.refresh_state_and_screens().await?;
            }
            ContextAction::ClosePreview => {
                if let Some(gid) = self.active_group().map(|g| g.id.clone()) {
                    let _ = self
                        .client
                        .request(&RpcRequest::SetPreview {
                            group_id: gid,
                            task_id: None,
                        })
                        .await;
                    self.refresh_state_and_screens().await?;
                }
            }
            ContextAction::UnsplitPane { task_id, col_index } => {
                if let Some(gid) = self.active_group().map(|g| g.id.clone()) {
                    let _ = self
                        .client
                        .request(&RpcRequest::MoveSession {
                            group_id: gid,
                            task_id: task_id.clone(),
                            target: SessionMoveTarget::InsertColumn {
                                col_index: col_index + 1,
                            },
                        })
                        .await;
                    self.focused_pane_task_id = Some(task_id);
                    self.refresh_state_and_screens().await?;
                }
            }
            ContextAction::RenameTask {
                task_id,
                current_title,
            } => {
                self.modal = Some(PromptModal::RenameTask {
                    task_id,
                    buffer: TextInput::new(current_title),
                });
            }
            ContextAction::CloseTask { task_id } => {
                self.prompt_confirm_close_task(&task_id).await;
            }
            ContextAction::RenameGroup {
                group_id,
                current_name,
            } => {
                self.modal = Some(PromptModal::RenameGroup {
                    group_id,
                    buffer: TextInput::new(current_name),
                });
            }
            ContextAction::CloseGroup { group_id } => {
                self.prompt_confirm_close_group(&group_id);
            }
        }
        Ok(())
    }

    /// Right-click menus: short labels, most-used first, destructive actions last, and nothing a
    /// plain click already does (clicking a card previews / focuses it).
    fn open_context_menu_at(&mut self, x: u16, y: u16) {
        let item = |label: &str, action: ContextAction| ContextMenuItem {
            label: label.to_string(),
            action,
        };

        // 1. WorkGroup tab
        if let Some(tab_idx) = group_tab_at(&self.last_hit, x, y) {
            if let Some(g) = self.groups.get(tab_idx).cloned() {
                self.active_group_idx = tab_idx;
                self.mode = InputMode::Normal;
                self.context_menu = Some(ContextMenu {
                    anchor_x: x,
                    anchor_y: y,
                    title: g.name.clone(),
                    items: vec![
                        item(
                            "New Task…",
                            ContextAction::OpenNewSubtaskModal { placement: None },
                        ),
                        item(
                            "Rename…",
                            ContextAction::RenameGroup {
                                group_id: g.id.clone(),
                                current_name: g.name,
                            },
                        ),
                        item("Close Group", ContextAction::CloseGroup { group_id: g.id }),
                    ],
                    selected: 0,
                });
            }
            return;
        }

        let Some(g) = self.active_group().cloned() else {
            return;
        };

        // 2. `＋ New Task` card: one-click agents first, the full dialog last.
        if let Some(add_rect) = self.last_hit.add_task_card_rect {
            if rect_contains(add_rect, x, y) {
                self.mode = InputMode::Normal;
                let quick = |agent: Option<&str>| ContextAction::QuickSpawn {
                    agent: agent.map(str::to_string),
                    placement: None,
                    promote_preview_task: None,
                };
                self.context_menu = Some(ContextMenu {
                    anchor_x: x,
                    anchor_y: y,
                    title: "New Task".to_string(),
                    items: vec![
                        item("Claude", quick(Some("claude"))),
                        item("Codex", quick(Some("codex"))),
                        item("Antigravity", quick(Some("agy"))),
                        item("OpenCode", quick(Some("opencode"))),
                        item("Shell", quick(None)),
                        item(
                            "Custom…",
                            ContextAction::OpenNewSubtaskModal { placement: None },
                        ),
                    ],
                    selected: 0,
                });
                return;
            }
        }

        let close_item = |task: &agstew_proto::TaskInfo| {
            if task.role == TaskRole::Worker {
                item(
                    "Close",
                    ContextAction::CloseTask {
                        task_id: task.id.clone(),
                    },
                )
            } else {
                item(
                    "Close Group",
                    ContextAction::CloseGroup {
                        group_id: g.id.clone(),
                    },
                )
            }
        };
        let rename_item = |task: &agstew_proto::TaskInfo| {
            item(
                "Rename…",
                ContextAction::RenameTask {
                    task_id: task.id.clone(),
                    current_title: task.title.clone(),
                },
            )
        };

        // 3. Task card
        for card in &self.last_hit.cards {
            if rect_contains(card.rect, x, y) {
                self.mode = InputMode::Normal;
                self.selected_task_id = Some(card.task_id.clone());
                let Some(task) = g.tasks.iter().find(|t| t.id == card.task_id).cloned() else {
                    return;
                };
                let items = vec![
                    item(
                        if task.pinned { "Unpin" } else { "Pin" },
                        ContextAction::SetPin {
                            task_id: task.id.clone(),
                            pinned: !task.pinned,
                        },
                    ),
                    rename_item(&task),
                    close_item(&task),
                ];
                self.context_menu = Some(ContextMenu {
                    anchor_x: x,
                    anchor_y: y,
                    title: format!("{} · {}", short_task_id(&task.id), task.title),
                    items,
                    selected: 0,
                });
                return;
            }
        }

        // 4. Session pane (pinned or temporary preview)
        for pane in &self.last_hit.panes {
            if rect_contains(pane.outer_rect, x, y) {
                self.mode = InputMode::Normal;
                self.focused_pane_task_id = Some(pane.task_id.clone());
                self.selected_task_id = Some(pane.task_id.clone());
                let task = g.tasks.iter().find(|t| t.id == pane.task_id).cloned();

                // Splitting a preview pane promotes it first: it becomes the last column of the
                // active page, so Split Right goes right after it and Split Down splits inside it.
                let active_page = self.session_page.min(self.real_page_count());
                let (page, col_in_page) = if pane.is_preview {
                    let n = g
                        .session_columns
                        .iter()
                        .filter(|c| c.page as usize == active_page)
                        .count();
                    (active_page, n)
                } else {
                    page_position(&g, pane.col_index)
                };
                let target_col = if pane.is_preview {
                    g.session_columns
                        .iter()
                        .filter(|c| c.page as usize <= active_page)
                        .count()
                } else {
                    pane.col_index
                };
                let promote = pane.is_preview.then(|| pane.task_id.clone());

                let mut items = Vec::new();
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|s| s.task_id == pane.task_id && s.is_non_empty())
                {
                    items.push(item("Copy", ContextAction::CopySelection));
                }
                items.push(item(
                    "Split Right",
                    ContextAction::QuickSpawn {
                        agent: None,
                        placement: Some(SessionMoveTarget::InsertColumnInPage {
                            page,
                            index: col_in_page + 1,
                        }),
                        promote_preview_task: promote.clone(),
                    },
                ));
                items.push(item(
                    "Split Down",
                    ContextAction::QuickSpawn {
                        agent: None,
                        placement: Some(SessionMoveTarget::SplitInColumn {
                            col_index: target_col,
                            pane_index: pane.pane_index + 1,
                        }),
                        promote_preview_task: promote,
                    },
                ));
                if pane.is_preview {
                    items.push(item(
                        "Pin",
                        ContextAction::SetPin {
                            task_id: pane.task_id.clone(),
                            pinned: true,
                        },
                    ));
                } else {
                    if g.session_columns
                        .get(pane.col_index)
                        .is_some_and(|c| c.panes.len() > 1)
                    {
                        items.push(item(
                            "Unsplit",
                            ContextAction::UnsplitPane {
                                task_id: pane.task_id.clone(),
                                col_index: pane.col_index,
                            },
                        ));
                    }
                    items.push(item(
                        "Unpin",
                        ContextAction::SetPin {
                            task_id: pane.task_id.clone(),
                            pinned: false,
                        },
                    ));
                }
                if let Some(ref t) = task {
                    items.push(rename_item(t));
                }
                if pane.is_preview {
                    items.push(item("Close Preview", ContextAction::ClosePreview));
                } else if let Some(ref t) = task {
                    items.push(close_item(t));
                }

                let title = match task {
                    Some(t) => format!("{} · {}", short_task_id(&t.id), t.title),
                    None => pane.task_id.clone(),
                };
                self.context_menu = Some(ContextMenu {
                    anchor_x: x,
                    anchor_y: y,
                    title,
                    items,
                    selected: 0,
                });
                break;
            }
        }
    }

    /// Follow the left button across every mouse event (the image overlay's too): a release
    /// without a press is remembered for `handle_mouse`. Touch clients and lossy links can
    /// deliver a tap as its release alone (the press dropped or merged into a scroll gesture).
    fn track_left_button(&mut self, m: &MouseEvent) {
        self.release_without_press = false;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.left_down = true,
            MouseEventKind::Up(MouseButton::Left) => {
                self.release_without_press = !std::mem::replace(&mut self.left_down, false);
            }
            _ => {}
        }
    }

    /// A click (or tap) on WorkGroup tab `idx`: show that group.
    fn show_group_from_tab(&mut self, idx: usize) {
        self.group_tab_tapped_at = Some(Instant::now());
        self.active_group_idx = idx;
        self.mode = InputMode::Normal;
        self.card_scroll_col = 0;
        self.session_page = 0;
        self.selection = None;
    }

    async fn handle_mouse(&mut self, mouse: MouseEvent) -> Result<()> {
        let x = mouse.column;
        let y = mouse.row;

        // Allow top-right menu buttons to toggle even while a modal is open
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            if self.modal.is_none() && self.context_menu.is_none() {
                if let Some(l_rect) = self.last_hit.layout_btn_rect {
                    if rect_contains(l_rect, x, y) {
                        self.modal = Some(PromptModal::PageLayout);
                        return Ok(());
                    }
                }
                if let Some(&(page, _)) = self
                    .last_hit
                    .session_page_tab_rects
                    .iter()
                    .find(|(_, r)| rect_contains(*r, x, y))
                {
                    self.session_page = page;
                    return Ok(());
                }
            }
            if let Some(d_rect) = self.last_hit.detach_btn_rect {
                if rect_contains(d_rect, x, y) {
                    self.should_quit = true;
                    return Ok(());
                }
            }
            if let Some(b_rect) = self.last_hit.bell_btn_rect {
                if rect_contains(b_rect, x, y) {
                    if matches!(self.modal, Some(PromptModal::Notifications(_))) {
                        self.modal = None;
                    } else if self.modal.is_none() || matches!(self.modal, Some(PromptModal::Keybindings | PromptModal::Settings { .. })) {
                        self.open_notifications().await;
                    }
                    return Ok(());
                }
            }
            if let Some(kb_rect) = self.last_hit.keybindings_btn_rect {
                if rect_contains(kb_rect, x, y) {
                    self.context_menu = None;
                    if matches!(self.modal, Some(PromptModal::Keybindings)) {
                        self.modal = None;
                    } else {
                        self.modal = Some(PromptModal::Keybindings);
                    }
                    return Ok(());
                }
            }
            if let Some(st_rect) = self.last_hit.settings_btn_rect {
                if rect_contains(st_rect, x, y) {
                    self.context_menu = None;
                    if matches!(self.modal, Some(PromptModal::Settings { .. })) {
                        self.modal = None;
                    } else {
                        self.open_settings_modal();
                    }
                    return Ok(());
                }
            }
        }

        if matches!(self.modal, Some(PromptModal::PageLayout)) {
            return self.handle_page_layout_mouse(mouse).await;
        }
        if matches!(self.modal, Some(PromptModal::Notifications(_))) {
            return self.handle_notifications_mouse(mouse).await;
        }

        if self.modal.is_some() {
            if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
                if let Some(PromptModal::ConfirmClose { ref target, .. }) = self.modal.clone() {
                    if let Some(c_rect) = self.last_hit.modal_confirm_btn_rect {
                        if rect_contains(c_rect, x, y) {
                            self.modal = None;
                            self.perform_confirmed_close(target.clone()).await?;
                            return Ok(());
                        }
                    }
                    if let Some(t_rect) = self.last_hit.modal_toggle_rect {
                        if rect_contains(t_rect, x, y) {
                            if let Some(PromptModal::ConfirmClose { target, .. }) = self.modal.as_mut() {
                                toggle_worktree_removal(target);
                            }
                            return Ok(());
                        }
                    }
                    if let Some(x_rect) = self.last_hit.modal_cancel_btn_rect {
                        if rect_contains(x_rect, x, y) {
                            self.modal = None;
                            return Ok(());
                        }
                    }
                }
            }
            return Ok(());
        }

        // Handle right-click context menu interactions when open
        if self.context_menu.is_some() {
            match mouse.kind {
                MouseEventKind::Moved => {
                    for (idx, item_rect) in &self.last_hit.context_item_rects {
                        if rect_contains(*item_rect, x, y) {
                            if let Some(ref mut m) = self.context_menu {
                                m.selected = *idx;
                            }
                            break;
                        }
                    }
                    return Ok(());
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let mut picked = None;
                    for (idx, item_rect) in &self.last_hit.context_item_rects {
                        if rect_contains(*item_rect, x, y) {
                            picked = self
                                .context_menu
                                .as_ref()
                                .and_then(|m| m.items.get(*idx))
                                .map(|it| it.action.clone());
                            break;
                        }
                    }
                    if let Some(action) = picked {
                        self.execute_context_action(action).await?;
                        return Ok(());
                    }
                    // Clicked outside the menu: dismiss menu. A tap on a WorkGroup tab also
                    // shows that group (one tap, not one to close the menu and another).
                    self.context_menu = None;
                    if let Some(idx) = group_tab_at(&self.last_hit, x, y) {
                        self.show_group_from_tab(idx);
                    }
                    return Ok(());
                }
                MouseEventKind::Down(MouseButton::Right) => {
                    self.context_menu = None;
                    self.open_context_menu_at(x, y);
                    return Ok(());
                }
                _ => return Ok(()),
            }
        }

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Right) => {
                self.open_context_menu_at(x, y);
                return Ok(());
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // 1. Top tab clicks (with room for a finger: `group_tab_at`)
                if let Some(idx) = group_tab_at(&self.last_hit, x, y) {
                    self.show_group_from_tab(idx);
                    return Ok(());
                }
                if let Some(plus_rect) = self.last_hit.new_tab_rect {
                    if rect_contains(plus_rect, x, y) {
                        self.mode = InputMode::Normal;
                        self.open_new_group_modal();
                        return Ok(());
                    }
                }

                // 2. Upper `+ New Task` empty card click & task card clicks / drag start
                if let Some(add_card_rect) = self.last_hit.add_task_card_rect {
                    if rect_contains(add_card_rect, x, y) {
                        self.mode = InputMode::Normal;
                        self.open_spawn_modal(None);
                        return Ok(());
                    }
                }

                for card in self.last_hit.cards.clone() {
                    if let Some(pin_rect) = card.pin_btn_rect {
                        if rect_contains(pin_rect, x, y) {
                            self.mode = InputMode::Normal;
                            self.selected_task_id = Some(card.task_id.clone());
                            let currently_pinned = self
                                .active_group()
                                .and_then(|g| g.tasks.iter().find(|t| t.id == card.task_id))
                                .map(|t| t.pinned)
                                .unwrap_or(false);
                            self.execute_context_action(ContextAction::SetPin {
                                task_id: card.task_id,
                                pinned: !currently_pinned,
                            })
                            .await?;
                            return Ok(());
                        }
                    }
                    if let Some(cls_rect) = card.close_btn_rect {
                        if rect_contains(cls_rect, x, y) {
                            self.mode = InputMode::Normal;
                            self.selected_task_id = Some(card.task_id.clone());
                            self.prompt_confirm_close_task(&card.task_id).await;
                            return Ok(());
                        }
                    }
                    if rect_contains(card.rect, x, y) {
                        self.mode = InputMode::Normal;
                        self.selected_task_id = Some(card.task_id.clone());
                        self.drag_source = Some(DragSource::Card {
                            task_id: card.task_id.clone(),
                        });
                        // Only the title text is a drag handle; elsewhere the press is a click.
                        self.drag_can_move = card.title_rect.is_some_and(|r| rect_contains(r, x, y));
                        self.drag_start_pos = Some((x, y));
                        self.drop_preview = None;
                        self.selection = None;
                        return Ok(());
                    }
                }

                // 3. Session borders: drag to resize columns / split panes
                if let Some(handle) = self
                    .last_hit
                    .resize_handles
                    .iter()
                    .find(|h| rect_contains(h.rect, x, y))
                    .copied()
                {
                    self.mode = InputMode::Normal;
                    self.selection = None;
                    self.resize_drag = Some(handle);
                    return Ok(());
                }

                // 4. Lower pane header buttons / drag handle vs terminal body text selection
                for pane in self.last_hit.panes.clone() {
                    if let Some(pin_rect) = pane.pin_btn_rect {
                        if rect_contains(pin_rect, x, y) {
                            // Preview → Pin; pinned → Unpin.
                            self.execute_context_action(ContextAction::SetPin {
                                task_id: pane.task_id,
                                pinned: pane.is_preview,
                            })
                            .await?;
                            return Ok(());
                        }
                    }
                    if let Some(cls_rect) = pane.close_btn_rect {
                        if rect_contains(cls_rect, x, y) {
                            if pane.is_preview {
                                self.execute_context_action(ContextAction::ClosePreview)
                                    .await?;
                            } else {
                                self.prompt_confirm_close_task(&pane.task_id).await;
                            }
                            return Ok(());
                        }
                    }
                    if rect_contains(pane.header_rect, x, y) {
                        self.mode = InputMode::Normal;
                        self.focused_pane_task_id = Some(pane.task_id.clone());
                        self.selected_task_id = Some(pane.task_id.clone());
                        if !pane.is_preview {
                            self.drag_source = Some(DragSource::SessionPane {
                                task_id: pane.task_id.clone(),
                            });
                            self.drag_start_pos = Some((x, y));
                            self.drop_preview = None;
                        }
                        return Ok(());
                    }
                    if rect_contains(pane.inner_rect, x, y) {
                        // A click (no text selected by the time the button is released) on an
                        // inline picture opens it in the overlay.
                        self.picture_press = self.picture_hits.iter().find(|p| rect_contains(p.rect, x, y)).cloned();
                        self.focused_pane_task_id = Some(pane.task_id.clone());
                        self.selected_task_id = Some(pane.task_id.clone());
                        self.mode = InputMode::TerminalFocus;
                        let rel_col = x.saturating_sub(pane.inner_rect.x);
                        let rel_row = y.saturating_sub(pane.inner_rect.y);
                        self.selection = Some(PaneSelection {
                            task_id: pane.task_id.clone(),
                            anchor: (rel_col, rel_row),
                            head: (rel_col, rel_row),
                            dragging: true,
                        });
                        self.status_notice = None;
                        return Ok(());
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(handle) = self.resize_drag {
                    self.apply_resize_drag(handle, x, y).await;
                    return Ok(());
                }
                // Active in-pane text selection drag
                if let Some(ref mut sel) = self.selection {
                    if sel.dragging {
                        if let Some(pane) = self
                            .last_hit
                            .panes
                            .iter()
                            .find(|p| p.task_id == sel.task_id)
                        {
                            let clamped_x = x.clamp(
                                pane.inner_rect.x,
                                pane.inner_rect
                                    .x
                                    .saturating_add(pane.inner_rect.width.saturating_sub(1)),
                            );
                            let clamped_y = y.clamp(
                                pane.inner_rect.y,
                                pane.inner_rect
                                    .y
                                    .saturating_add(pane.inner_rect.height.saturating_sub(1)),
                            );
                            sel.head = (
                                clamped_x.saturating_sub(pane.inner_rect.x),
                                clamped_y.saturating_sub(pane.inner_rect.y),
                            );
                        }
                        return Ok(());
                    }
                }

                // Active card / pane-header layout drag
                if let (Some(src), Some((sx, sy)), Some(g)) = (
                    self.drag_source.clone(),
                    self.drag_start_pos,
                    self.active_group().cloned(),
                ) {
                    let movable = match src {
                        DragSource::Card { .. } => self.drag_can_move,
                        // Pane drags only ever start on the title (header_rect).
                        DragSource::SessionPane { .. } => true,
                    };
                    if movable && (x.abs_diff(sx) >= 2 || y.abs_diff(sy) >= 1) {
                        self.drop_preview = compute_drop_preview(&self.last_hit, &g, &src, x, y);
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // A release on a tab whose press never arrived is the tap itself.
                if std::mem::take(&mut self.release_without_press) {
                    if let Some(idx) = group_tab_at(&self.last_hit, x, y) {
                        self.show_group_from_tab(idx);
                        return Ok(());
                    }
                }
                if self.resize_drag.take().is_some() {
                    return Ok(());
                }
                let pressed_picture = self.picture_press.take();
                if let Some(ref mut sel) = self.selection {
                    if sel.dragging {
                        sel.dragging = false;
                        if let Some(pic) = pressed_picture.filter(|p| !sel.is_non_empty() && rect_contains(p.rect, x, y)) {
                            self.selection = None;
                            self.open_image(OverlaySource {
                                path: pic.path,
                                transforms: pic.transform.into_iter().collect(),
                                bg: pic.bg,
                            });
                            return Ok(());
                        }
                        if sel.is_non_empty() && self.prefs.auto_copy_selection {
                            if let Some(screen) = self.screens.get(&sel.task_id) {
                                let text = extract_selected_text(screen, sel);
                                if !text.is_empty() && copy_to_system_clipboard(&text) {
                                    self.status_notice =
                                        Some(format!("Copied {} chars", text.chars().count()));
                                }
                            }
                        } else if !sel.is_non_empty() {
                            self.selection = None;
                        }
                        return Ok(());
                    }
                }

                let src = self.drag_source.take();
                self.drag_start_pos = None;
                let preview = self.drop_preview.take();

                match (src, preview, self.active_group().map(|g| g.id.clone())) {
                    (Some(src), Some(preview), Some(gid)) => {
                        let tid = match src {
                            DragSource::Card { task_id } | DragSource::SessionPane { task_id } => {
                                task_id
                            }
                        };
                        match preview {
                            DropPreview::Card { target, .. } => {
                                let _ = self
                                    .rpc(&RpcRequest::MoveCard {
                                        group_id: gid,
                                        task_id: tid,
                                        target,
                                    })
                                    .await;
                                self.refresh_state_and_screens().await?;
                            }
                            DropPreview::Session { target, .. } => {
                                let _ = self
                                    .rpc(&RpcRequest::MoveSession {
                                        group_id: gid,
                                        task_id: tid.clone(),
                                        target,
                                    })
                                    .await;
                                self.focused_pane_task_id = Some(tid);
                                self.refresh_state_and_screens().await?;
                            }
                        }
                    }
                    // Simple click on a Task Card (without dragging): open in Temporary Preview Pane if unpinned,
                    // or switch to its Pinned Session Pane if already pinned!
                    (Some(DragSource::Card { task_id }), None, Some(_)) => {
                        self.activate_or_preview_card(&task_id).await?;
                        self.refresh_state_and_screens().await?;
                    }
                    _ => {}
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let is_up = matches!(mouse.kind, MouseEventKind::ScrollUp);
                let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);

                if rect_contains(self.last_hit.upper_zone_rect, x, y) {
                    self.scroll_cards(if is_up { -1 } else { 1 });
                    return Ok(());
                }

                // Vertical scroll inside a terminal session pane!
                for pane in self.last_hit.panes.clone() {
                    if rect_contains(pane.outer_rect, x, y) {
                        self.user_scroll_at = Some(Instant::now());
                        let wants_app_mouse = !self.prefs.mouse_wheel_always_scrollback
                            && !shift
                            && self
                                .screens
                                .get(&pane.task_id)
                                .map(|s| s.mouse_protocol)
                                .unwrap_or(false);

                        if wants_app_mouse {
                            let col_1 = x
                                .saturating_sub(pane.inner_rect.x)
                                .saturating_add(1)
                                .max(1);
                            let row_1 = y
                                .saturating_sub(pane.inner_rect.y)
                                .saturating_add(1)
                                .max(1);
                            let btn = if is_up { 64 } else { 65 };
                            let sgr = format!("\x1b[<{btn};{col_1};{row_1}M");
                            let _ = self
                                .rpc(&RpcRequest::WritePtyRaw {
                                    task_id: pane.task_id.clone(),
                                    data: sgr.into_bytes(),
                                })
                                .await;
                        } else {
                            let delta = if is_up { 5 } else { -5 };
                            let _ = self
                                .rpc(&RpcRequest::ScrollPty {
                                    task_id: pane.task_id.clone(),
                                    delta_lines: delta,
                                })
                                .await;
                        }
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl TuiApp {
    /// Snapshot of everything the renderer needs for one frame.
    fn render_view(&self) -> RenderView<'_> {
        RenderView {
            groups: &self.groups,
            active_group_idx: self.active_group_idx,
            selected_task_id: self.selected_task_id.as_deref(),
            focused_pane_task_id: self.focused_pane_task_id.as_deref(),
            mode: self.mode,
            card_scroll_col: self.card_scroll_col,
            session_page: self.session_page,
            screens: &self.screens,
            selection: self.selection.as_ref(),
            prefs: &self.prefs,
            drag_source: self.drag_source.as_ref(),
            drop_preview: self.drop_preview.as_ref(),
            modal: self.modal.as_ref(),
            context_menu: self.context_menu.as_ref(),
            status_notice: self.status_notice.as_deref(),
        }
    }

    /// Fetch the enabled plugins' `screen.match` rules from the daemon.
    async fn load_plugin_rules(&mut self) {
        if let Some(RpcResponse::Plugins { rev, screen_match, problems }) = self.rpc(&RpcRequest::GetPlugins).await {
            for p in &problems {
                append_log(&self.socket_path, LogFileKind::Tui, "WARN", &format!("plugin {p}"));
            }
            self.inline.set_rules(rev, &screen_match, problems);
        }
    }

    /// Whether frames draw plugin pictures (the caller wraps them in a synchronized update).
    fn decorations_active(&self) -> bool {
        self.inline.active() || self.image_overlay.is_some() || self.raw_images.showing()
    }

    /// Draw one frame on any ratatui backend and remember the resulting mouse hit map.
    /// Pictures written next to the buffer (iTerm2, sixel) are queued in `pending_raw_output`,
    /// for the caller to write right after the frame.
    fn draw_frame<B: Backend + RawWrite>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        self.dirty = false;
        self.wake_at = None;
        let size = terminal.size()?;
        let screen = Rect::new(0, 0, size.width, size.height);
        if std::mem::take(&mut self.needs_full_redraw) {
            terminal.clear()?;
            self.forget_screen();
        } else if self.last_screen.is_some_and(|s| s != screen) {
            // ratatui clears the terminal when it sees the new size (in `draw`).
            self.forget_screen();
        }
        self.last_screen = Some(screen);
        if let (Some(overlay), Some(picker)) = (self.image_overlay.as_mut(), self.picker.as_ref()) {
            overlay.refit(picker, screen);
        }
        // The headless TUI has no terminal to ask: its picker can be made here. A real one is
        // made by `ensure_picker` before the frame's synchronized update starts.
        if self.picker_source == PickerSource::Halfblocks {
            self.ensure_picker();
        }
        let before = self.pending_raw_output.len();
        let outcome = self.draw_once(terminal, screen)?;
        if outcome.needs_clear {
            // The pictures were made for another cell size / protocol: start from a clean
            // terminal (rare: font zoom, another display). What the first pass queued is void.
            self.pending_raw_output.truncate(before);
            terminal.clear()?;
            self.forget_screen();
            self.draw_once(terminal, screen)?;
        }
        if matches!(self.modal, Some(PromptModal::Notifications(_))) {
            // "3m ago" ages move on.
            self.wake_after(Instant::now() + Duration::from_secs(1));
        }
        if let Some(at) = self.image_overlay.as_ref().and_then(ImageOverlay::next_wake) {
            self.wake_after(at);
        }
        Ok(())
    }

    /// Draw again at `at` at the latest.
    fn wake_after(&mut self, at: Instant) {
        self.wake_at = Some(self.wake_at.map_or(at, |w| w.min(at)));
    }

    /// Whether the interactive loop must draw a frame now: something changed (input, daemon
    /// state, a picture prepared, …) or a timer is due.
    fn frame_due(&mut self, now: Instant) -> bool {
        // Always polled: they take the pictures their workers finished.
        let pictures = self.inline.poll();
        let overlay = self.image_overlay.as_mut().is_some_and(|o| o.poll(now));
        self.dirty || pictures || overlay || self.needs_full_redraw || self.wake_at.is_some_and(|t| now >= t)
    }

    /// The terminal was cleared outside a frame (resume, re-enter): draw everything again.
    fn terminal_cleared(&mut self) {
        self.forget_screen();
        self.dirty = true;
    }

    /// Nothing the terminal showed is known any more (cleared, resized, resumed).
    fn forget_screen(&mut self) {
        self.raw_images.invalidate();
        self.prev_base = None;
        self.prev_shown = None;
    }

    /// The panes whose content the terminal can scroll this frame, carrying their pictures
    /// (see [`crate::scroll_region`]): same place as in the last frame, no text selection, a
    /// picture written next to the buffer on screen in it, and its rows moved uniformly
    /// (`base`: this frame's cells before pictures).
    fn find_shifts(&self, base: &Buffer, hit: &HitMap, raw: &RawImages) -> Vec<Shift> {
        let (Some(prev), Some(shown)) = (self.prev_base.as_ref(), self.prev_shown.as_ref()) else {
            return Vec::new();
        };
        if prev.area != base.area || shown.area != base.area {
            return Vec::new();
        }
        let all: Vec<Rect> = raw.all_on_screen().collect();
        let mut out = Vec::new();
        for pane in &hit.panes {
            let inner = pane.inner_rect;
            let same_place = self.last_hit.panes.iter().any(|p| p.task_id == pane.task_id && p.inner_rect == inner);
            let selected = self.selection.as_ref().is_some_and(|s| s.task_id == pane.task_id && s.is_non_empty());
            if !same_place || selected || !raw.raw_on_screen().any(|r| r.intersects(inner)) {
                continue;
            }
            // The move found between the last frame and this one, and the moves the pictures'
            // own recorded text shows for those it no longer proves where they are (an app's
            // redraw read in parts: the frame in between shows some rows moved, others not yet;
            // a move found from rows that also match unmoved, blank and placeholder rows next to
            // the rows that moved): the one that proves the most pictures of the pane where the
            // terminal then shows them is taken (the found move on a tie; none if no move proves
            // more than none).
            let pics: Vec<&raw_image::RawImage> = raw.raw().filter(|g| inner.intersection(g.rect) == g.rect).collect();
            // What the text says about a picture once the terminal did `s`.
            let after = |g: &raw_image::RawImage, s: Option<&Shift>| match s.filter(|s| s.region.intersects(g.rect)) {
                None => g.proof(base, inner),
                Some(s) => g.moved_by(s).map_or(Proof::Disproven, |m| m.proof(base, inner)),
            };
            let score = |s: Option<&Shift>| {
                pics.iter().map(|g| after(g, s)).fold((0, 0), |(p, u), v| (p + (v == Proof::Proven) as usize, u + (v == Proof::Unsure) as usize))
            };
            let detected = scroll_region::detect(prev, base, inner, &all);
            let mut best = (detected, score(detected.as_ref()));
            if pics.iter().any(|g| after(g, detected.as_ref()) != Proof::Proven) {
                let none = score(None);
                if none > best.1 {
                    best = (None, none);
                }
                for g in pics.iter().filter(|g| !g.proven(base, inner)) {
                    let Relocation::Moved(s) = g.relocate(base, inner) else { continue };
                    // No other picture cut by the region's edge.
                    if all.iter().any(|r| *r != g.rect && r.intersects(s.region) && s.region.intersection(*r) != *r) {
                        continue;
                    }
                    let v = score(Some(&s));
                    if v > best.1 {
                        best = (Some(s), v);
                    }
                }
            }
            out.extend(best.0);
        }
        out
    }

    fn draw_once<B: Backend + RawWrite>(&mut self, terminal: &mut Terminal<B>, screen: Rect) -> io::Result<DrawOutcome> {
        let mut new_hit = HitMap::default();
        let mut outcome = DrawOutcome::default();
        // Taken out for the frame: the workspace view borrows `self` while the overlay's
        // image state and the inline pictures are updated by rendering.
        let mut overlay = self.image_overlay.take();
        let mut inline = std::mem::take(&mut self.inline);
        let mut raw_images = std::mem::take(&mut self.raw_images);
        let picker = self.picker.clone();
        // Pictures move with the text by scrolling the terminal (see `crate::scroll_region`).
        let scrolling = self.scroll_regions && picker.as_ref().is_some_and(|p| raw_image::is_raw(p.protocol_type()));
        let mut shifts: Vec<Shift> = Vec::new();
        let mut base: Option<Buffer> = None;
        // The frame, drawn as `Terminal::draw` does, but with a place between rendering and the
        // cells being written: a region the terminal scrolls first.
        let rendered = (|| -> io::Result<String> {
            terminal.autoresize()?;
            let mut frame = terminal.get_frame();
            let f = &mut frame;
            let mut view = self.render_view();
            // Under the picture overlay no pane takes keys: no pane cursor blinking over it.
            if overlay.is_some() && view.mode == InputMode::TerminalFocus {
                view.mode = InputMode::Normal;
            }
            new_hit = draw_workspace(f, &view);
            // Pictures are hidden under anything drawn over the panes.
            let mut occluders: Vec<Rect> = Vec::new();
            if overlay.is_some() || view.modal.is_some() || view.drag_source.is_some() {
                occluders.push(screen);
            }
            occluders.extend(new_hit.context_menu_rect);
            if let Some(ind) = view.drop_preview.and_then(|d| d.indicator()) {
                occluders.push(ind.rect);
            }
            if scrolling {
                let b = f.buffer_mut().clone();
                // Anything over the panes (popup, menu, overlay, drag): drawn as usual.
                if occluders.is_empty() {
                    shifts = self.find_shifts(&b, &new_hit, &raw_images);
                }
                base = Some(b);
            }
            raw_images.shift(&shifts);
            // A picture the terminal shows (moved with the text, or what is left of one it scrolled
            // partly out of a pane) stays only while the text proves it is where the text has it,
            // with all its rows in view (`RawImage::proof`: the rows around it are the ones it had
            // when last drawn whole, up to a line that is on screen once), pictures are drawn at
            // all, and nothing is drawn over it: the matcher no longer reports a picture whose
            // placeholder runs out of the pane, or lays it out again when the row above its marker
            // leaves (see `FrameMotion::remnants`). One the text does not prove while the pane's
            // text is still changing, or does not disprove either, is kept as it is for at most
            // `raw_image::HOLD` (a frame read in the middle of an app's redraw). Anything else is
            // erased by `finish` and drawn again from the frame (sent once when its marker places
            // it whole).
            let mut remnants: Vec<raw_image::RawImage> = Vec::new();
            let mut hold_until: Option<Instant> = None;
            let same_rules = inline.has_rules() && inline.rev == self.drawn_rules_rev;
            if let (Some(b), true) = (base.as_ref(), same_rules) {
                let now = Instant::now();
                for g in raw_images.raw() {
                    let Some(pane) = new_hit.panes.iter().map(|p| p.inner_rect).find(|p| p.intersection(g.rect) == g.rect) else { continue };
                    if occluders.iter().any(|o| o.intersects(g.rect)) {
                        continue;
                    }
                    // Not proven while the pane's text is changing, or not disproven either (a
                    // redraw read in parts: the frame in between shows some rows moved, others
                    // not yet): kept as it is for a moment, until the rest of the redraw tells.
                    let changing = || {
                        self.prev_base.as_ref().filter(|p| p.area == b.area).is_none_or(|p| {
                            (pane.top()..pane.bottom()).any(|y| scroll_region::row_hash(p, y, pane.left(), pane.right()) != scroll_region::row_hash(b, y, pane.left(), pane.right()))
                        })
                    };
                    let held = match g.proof(b, pane) {
                        Proof::Proven => None,
                        _ if changing() || g.relocate(b, pane) != Relocation::Lost => Some(g.held.unwrap_or(now)),
                        _ => continue,
                    };
                    if let Some(t) = held {
                        if now >= t + raw_image::HOLD {
                            continue;
                        }
                        hold_until = Some(hold_until.map_or(t + raw_image::HOLD, |w: Instant| w.min(t + raw_image::HOLD)));
                    }
                    let mut g = g.clone();
                    g.held = held;
                    remnants.push(g);
                }
            }
            let motion = FrameMotion {
                shifts: shifts.clone(),
                user_scroll: self.user_scroll_at,
                remnants: remnants
                    .iter()
                    .map(|g| crate::inline::decoration::Remnant { rect: g.rect, top: g.whole.0, moved: g.moved })
                    .collect(),
            };
            outcome = inline.draw(f, &new_hit.panes, &self.screens, &occluders, picker.as_ref(), &motion);
            if let Some(t) = hold_until {
                outcome.wake_at = Some(outcome.wake_at.map_or(t, |w| w.min(t)));
            }
            if let Some(o) = overlay.as_mut() {
                // Headless (no frame loop): take what the worker finished before drawing.
                if self.picker_source == PickerSource::Halfblocks {
                    o.poll(Instant::now());
                }
            }
            let mut images = std::mem::take(&mut outcome.images);
            if let Some(o) = overlay.as_mut() {
                images.extend(o.draw(f));
            }
            for g in remnants {
                if outcome.covers.iter().any(|c| c.intersects(g.rect)) || images.iter().any(|i| i.rect.intersects(g.rect)) {
                    continue;
                }
                raw_image::reserve(f.buffer_mut(), g.rect);
                images.push(g);
            }
            // What goes out next to the buffer, once the frame's cells are written.
            let after = raw_images.finish(f.buffer_mut(), images).0;
            if let Some(b) = base.as_ref() {
                let panes: Vec<Rect> = new_hit.panes.iter().map(|p| p.inner_rect).collect();
                if let Some(t) = raw_images.remember_text(b, &panes, Instant::now()) {
                    outcome.wake_at = Some(outcome.wake_at.map_or(t, |w| w.min(t)));
                }
            }
            Ok(after)
        })();
        self.image_overlay = overlay;
        self.drawn_rules_rev = inline.rev;
        self.inline = inline;
        self.raw_images = raw_images;
        for line in self.inline.take_logs() {
            append_log(&self.socket_path, LogFileKind::Tui, "INFO", &line);
        }
        let after = match rendered {
            Ok(after) => after,
            Err(e) => {
                self.forget_screen();
                return Err(e);
            }
        };
        if let Err(e) = self.present(terminal, &shifts, new_hit.cursor, scrolling.then_some(base).flatten()) {
            // What reached the terminal is unknown: draw everything again next time.
            self.forget_screen();
            self.needs_full_redraw = true;
            return Err(e);
        }
        self.picture_hits = std::mem::take(&mut outcome.pictures);
        self.pending_raw_output.push_str(&after);
        if let Some(at) = outcome.wake_at {
            self.wake_after(at);
        }
        self.last_hit = new_hit;
        Ok(outcome)
    }

    /// Write the rendered frame (the end of `Terminal::draw`): with `shifts`, the terminal first
    /// scrolls those regions, and the cells written are those that differ from what it then
    /// shows (the last frame's cells, scrolled the same way); else ratatui's own diff. `base`
    /// (the frame before pictures) is kept, with the cells written, for the next frame's
    /// comparison.
    fn present<B: Backend + RawWrite>(
        &mut self,
        terminal: &mut Terminal<B>,
        shifts: &[Shift],
        cursor: Option<ratatui::layout::Position>,
        base: Option<Buffer>,
    ) -> io::Result<()> {
        let shown = base.is_some().then(|| terminal.current_buffer_mut().clone());
        match (shifts.is_empty(), self.prev_shown.take(), shown.as_ref()) {
            (false, Some(mut expected), Some(cur)) if expected.area == cur.area => {
                let width = cur.area.width;
                let seq: String = shifts.iter().map(|s| s.sequence(width)).collect();
                terminal.backend_mut().write_raw(&seq)?;
                for s in shifts {
                    s.apply(&mut expected);
                }
                terminal.backend_mut().draw(expected.diff(cur).into_iter())?;
            }
            _ => terminal.flush()?,
        }
        match cursor {
            None => terminal.hide_cursor()?,
            Some(p) => {
                terminal.show_cursor()?;
                terminal.set_cursor_position(p)?;
            }
        }
        self.prev_base = base;
        self.prev_shown = shown;
        terminal.swap_buffers();
        Backend::flush(terminal.backend_mut())
    }

    /// Escape sequences to write to the real terminal before the next frame.
    fn take_raw_output(&mut self) -> String {
        let mut out = std::mem::take(&mut self.pending_raw_output);
        out.push_str(&self.inline.take_raw_output());
        for id in self.image_overlay.as_mut().map(ImageOverlay::take_kitty_deletes).unwrap_or_default() {
            out.push_str(&image_preview::kitty_delete_sequence(id));
        }
        out
    }

    /// Open the overlay for a new `agstew show` request (see `image_seen_seq`).
    fn take_image_show(&mut self, show: Option<ImageShow>) {
        let seq = show.as_ref().map_or(0, |s| s.seq);
        let Some(seen) = self.image_seen_seq else {
            self.image_seen_seq = Some(seq);
            return;
        };
        let Some(show) = show.filter(|s| s.seq > seen) else { return };
        self.image_seen_seq = Some(show.seq);
        let transforms = self.inline.transforms();
        self.open_image(OverlaySource { path: PathBuf::from(show.path), transforms, bg: None });
    }

    /// Make the image picker (asking a real terminal for its graphics protocol and cell size)
    /// once pictures may be drawn: plugins with `screen.match` rules, or a marker on screen.
    /// On a real terminal this runs before a frame's synchronized update: a terminal holds its
    /// answers until such an update ends, so the query would time out (and fall back to half
    /// blocks). Afterwards, keeps the cell size in step with the window's pixel size.
    fn ensure_picker(&mut self) {
        if self.picker.is_none() {
            if !(self.inline.has_rules() || std::mem::take(&mut self.inline.needs_picker)) {
                return;
            }
            self.make_picker();
            self.dirty = true;
            return;
        }
        let Some(checked) = self.picker_tracks_window else { return };
        let Some(screen) = self.last_screen.filter(|s| *s != checked) else { return };
        self.picker_tracks_window = Some(screen);
        let (Some(px), Some(picker)) = (image_preview::window_cell_px(), self.picker.as_mut()) else { return };
        if px != picker.font_size() {
            *picker = image_preview::picker_with(picker.protocol_type(), px);
            self.dirty = true;
            append_log(
                &self.socket_path,
                LogFileKind::Tui,
                "INFO",
                &format!("image cell size now {}x{} px (window size)", px.0, px.1),
            );
        }
    }

    fn make_picker(&mut self) -> &Picker {
        let probe = make_picker(self.picker_source);
        append_log(&self.socket_path, LogFileKind::Tui, "INFO", &probe.describe());
        let (on, why) = match self.picker_source {
            PickerSource::Query => {
                let env = |k: &str| std::env::var(k).ok();
                scroll_region::decide(
                    env(scroll_region::ENV_IMAGE_SCROLL).as_deref(),
                    crate::image_detect::is_tmux(&env),
                    probe.terminal_name.as_deref(),
                    env("TERM_PROGRAM").as_deref(),
                )
            }
            PickerSource::Halfblocks => (false, "headless".to_string()),
        };
        let raw = raw_image::is_raw(probe.picker.protocol_type());
        self.scroll_regions = on && raw;
        let why = if on && !raw {
            format!("{why}, but {} pictures are drawn in the buffer", image_preview::protocol_name(probe.picker.protocol_type()))
        } else {
            why
        };
        append_log(
            &self.socket_path,
            LogFileKind::Tui,
            "INFO",
            &format!("picture scrolling by the terminal {} ({why})", if self.scroll_regions { "on" } else { "off" }),
        );
        let tracks = self.picker_source == PickerSource::Query
            && probe.cell_source != image_preview::ENV_IMAGE_CELL_PX
            && image_preview::window_cell_px() == Some(probe.picker.font_size());
        self.picker_tracks_window = tracks.then(|| self.last_screen.unwrap_or_default());
        self.picker.insert(probe.picker)
    }

    /// Show `src` in the overlay (replacing the one already open).
    fn open_image(&mut self, src: OverlaySource) {
        self.close_image();
        if self.picker.is_none() {
            self.make_picker();
        }
        let Some(picker) = self.picker.as_ref() else { return };
        let (w, h) = crossterm::terminal::size().unwrap_or((120, 40));
        let screen = self.last_screen.unwrap_or(Rect::new(0, 0, w, h));
        let overlay = ImageOverlay::open(picker, src, screen);
        append_log(
            &self.socket_path,
            LogFileKind::Tui,
            "INFO",
            &format!(
                "image preview {} via {}",
                overlay.path.display(),
                image_preview::protocol_name(overlay.protocol)
            ),
        );
        self.image_overlay = Some(overlay);
        self.dirty = true;
    }

    /// Close the overlay and wipe the image from the terminal.
    fn close_image(&mut self) {
        if let Some(o) = self.image_overlay.take() {
            for id in o.kitty_image_ids() {
                self.pending_raw_output.push_str(&image_preview::kitty_delete_sequence(id));
            }
            // Its picture's rectangle is repainted from the next frame (no full clear).
            self.dirty = true;
        }
    }

    /// Refresh daemon state + screens, surfacing failures in the status bar instead of aborting.
    async fn refresh_logging_errors(&mut self) {
        let before = self.view_fingerprint();
        self.refresh_logging_errors_inner().await;
        if self.view_fingerprint() != before {
            self.dirty = true;
        }
    }

    /// A hash of everything a frame shows except the pane screens (compared where they are
    /// fetched): a refresh that changed it marks the screen dirty.
    fn view_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!(
            "{:?}|{}|{:?}|{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}|{}",
            self.groups,
            self.active_group_idx,
            self.selected_task_id,
            self.focused_pane_task_id,
            self.mode,
            self.card_scroll_col,
            self.session_page,
            self.selection,
            self.prefs,
            self.modal,
            self.context_menu,
            self.status_notice,
            self.drag_source,
            self.drop_preview,
            self.image_overlay.is_some(),
            self.inline.rev,
            self.inline.problems.len(),
        )
        .hash(&mut h);
        h.finish()
    }

    async fn refresh_logging_errors_inner(&mut self) {
        if let Err(err) = self.refresh_state_and_screens().await {
            append_log(
                &self.socket_path,
                LogFileKind::Tui,
                "ERROR",
                &format!("refresh error: {err:#}"),
            );
            self.status_notice = Some(format!("Refresh error: {err}"));
        }
    }

    /// Route one terminal input event. Returns `true` when the caller should force a refresh
    /// on the next tick (e.g. after a terminal resize).
    async fn dispatch_event(&mut self, ev: Event) -> bool {
        // Any input may change the screen (hover, focus, a key): draw the next frame.
        self.dirty = true;
        // The user is in this TUI: its pane sizes win over another TUI's (see the field).
        self.reassert_pane_sizes = true;
        if let Event::Mouse(m) = &ev {
            self.track_left_button(m);
        }
        if let Some(overlay) = self.image_overlay.as_mut() {
            // Every key and mouse event goes to the overlay while it is open (zoom, pan,
            // background, close); paste and focus are swallowed.
            let input = match ev {
                Event::Key(k) if k.kind != KeyEventKind::Release => overlay.on_key(k),
                Event::Mouse(m) => overlay.on_mouse(m),
                Event::Resize(_, _) => {
                    self.needs_full_redraw = true;
                    return true;
                }
                _ => OverlayInput::Handled,
            };
            if input == OverlayInput::Close {
                self.close_image();
            }
            return false;
        }
        match ev {
            Event::Key(k) => {
                if let Err(err) = self.handle_key(k).await {
                    append_log(
                        &self.socket_path,
                        LogFileKind::Tui,
                        "ERROR",
                        &format!("key handler error: {err:#}"),
                    );
                    self.status_notice = Some(format!("Error: {err}"));
                }
                let _ = self.refresh_state_and_screens().await;
                false
            }
            Event::Mouse(m) => {
                if let Err(err) = self.handle_mouse(m).await {
                    append_log(
                        &self.socket_path,
                        LogFileKind::Tui,
                        "ERROR",
                        &format!("mouse handler error: {err:#}"),
                    );
                    self.status_notice = Some(format!("Error: {err}"));
                }
                false
            }
            Event::Resize(_, _) => true,
            _ => false,
        }
    }
}

impl TuiApp {
    /// Restore the reboot snapshot (all, or the checked tasks), then show the first group.
    async fn restore_snapshot(&mut self, task_ids: Option<Vec<TaskId>>) {
        let resp = self
            .rpc(&RpcRequest::RestoreSnapshot {
                group_ids: None,
                task_ids,
                rows: None,
                cols: None,
            })
            .await;
        if let Some(RpcResponse::Restored { groups, notes }) = resp {
            let tasks: usize = groups.iter().map(|g| g.tasks.len()).sum();
            let mut msg = format!("Restored {} WorkGroup(s), {tasks} task(s)", groups.len());
            if !notes.is_empty() {
                msg.push_str(&format!(" · {} note(s) on the cards and in the notification center", notes.len()));
            }
            self.status_notice = Some(msg);
        }
        if let Ok(groups) = Self::fetch_groups(&mut self.client).await {
            self.groups = groups;
        }
        if self.groups.is_empty() {
            self.create_deferred_first_group().await;
        } else {
            self.deferred_first_group = None;
            self.active_group_idx = 0;
            self.selected_task_id = self.groups.first().map(|g| g.steward_id.clone());
            self.focused_pane_task_id = self.selected_task_id.clone();
        }
    }

    /// The first WorkGroup a fresh daemon would have had, once the restore dialog is gone.
    async fn create_deferred_first_group(&mut self) {
        let Some(dir) = self.deferred_first_group.take() else { return };
        if !self.groups.is_empty() {
            return;
        }
        let name = Path::new(&dir)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let _ = self
            .rpc(&RpcRequest::CreateGroup(CreateGroupParams {
                name,
                root_dir: dir,
                steward_title: None,
                steward_agent: None,
                steward_command: None,
                rows: Some(24),
                cols: Some(80),
            }))
            .await;
        if let Ok(groups) = Self::fetch_groups(&mut self.client).await {
            self.groups = groups;
        }
        self.active_group_idx = 0;
        self.selected_task_id = self.groups.first().map(|g| g.steward_id.clone());
        self.focused_pane_task_id = self.selected_task_id.clone();
    }
}

pub async fn run_tui(socket_path: &Path, initial_dir: String) -> Result<()> {
    install_panic_hook("tui", socket_path.to_path_buf(), Some(term::restore));
    append_log(
        socket_path,
        LogFileKind::Tui,
        "INFO",
        &format!("attaching TUI to {}", socket_path.display()),
    );

    let client = UdsClient::connect(socket_path).await?;
    let mut app = TuiApp::new(socket_path.to_path_buf(), client, initial_dir).await?;

    // The guard exists before any mode is turned on, so even a failure half-way through `enter`
    // is undone; it also routes SIGHUP / SIGTERM / SIGINT / SIGQUIT / SIGTSTP to this loop.
    let cleanup = term::RestoreGuard::arm();
    term::enter()?;

    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    app.picker_source = PickerSource::Query;

    let tick_rate = Duration::from_millis(40);
    let mut last_refresh = Instant::now() - tick_rate;
    let mut exit_signal = None;

    while !app.should_quit {
        match term::take_pending_signal() {
            Some(sig) if sig == term::SIGTSTP => {
                append_log(socket_path, LogFileKind::Tui, "INFO", "suspended (SIGTSTP)");
                term::suspend();
                term::enter()?;
                terminal.clear()?;
                app.terminal_cleared();
                last_refresh = Instant::now() - tick_rate;
            }
            Some(sig) => {
                exit_signal = Some(sig);
                break;
            }
            None => {}
        }
        if term::take_needs_reenter() {
            term::enter()?;
            terminal.clear()?;
            app.terminal_cleared();
        }

        if last_refresh.elapsed() >= tick_rate {
            app.refresh_logging_errors().await;
            last_refresh = Instant::now();
        }

        // Ask the terminal (once) before the synchronized update below: it would not answer
        // inside one.
        app.ensure_picker();
        // Only draw when something may have changed (input, daemon state, a picture ready, a
        // timer): an idle screen writes nothing.
        if app.frame_due(Instant::now()) {
            // With plugin pictures on screen the frame and the pictures written after it are
            // one synchronized update, so nothing flickers through half-drawn.
            let sync = app.decorations_active();
            let mut raw = app.take_raw_output();
            if sync {
                raw.insert_str(0, SYNC_BEGIN);
            }
            if !raw.is_empty() {
                use std::io::Write as _;
                terminal.backend_mut().write_all(raw.as_bytes())?;
                std::io::Write::flush(terminal.backend_mut())?;
            }
            app.draw_frame(&mut terminal)?;
            let raw = app.take_raw_output();
            if sync || !raw.is_empty() {
                use std::io::Write as _;
                terminal.backend_mut().write_all(raw.as_bytes())?;
                if sync {
                    terminal.backend_mut().write_all(SYNC_END.as_bytes())?;
                }
                std::io::Write::flush(terminal.backend_mut())?;
            }
        }

        if event::poll(Duration::from_millis(16))? && app.dispatch_event(event::read()?).await {
            last_refresh = Instant::now() - tick_rate;
        }
    }

    // Restore before re-raising: the terminal is left as the shell had it.
    drop(terminal);
    drop(cleanup);
    if let Some(sig) = exit_signal {
        append_log(
            socket_path,
            LogFileKind::Tui,
            "INFO",
            &format!("terminal restored, exiting on signal {sig}"),
        );
        term::raise_default(sig);
    }
    append_log(socket_path, LogFileKind::Tui, "INFO", "detached TUI cleanly");
    Ok(())
}

/// A Tab key this soon after a tap on a WorkGroup tab is a touch client's double-tap gesture
/// (Termius: "Double-tap the terminal screen to send a Tab keystroke"), and is ignored.
const TAB_AFTER_TAB_TAP: Duration = Duration::from_millis(500);

/// Synchronized output (DEC mode 2026): terminals that know it show the frame at once.
const SYNC_BEGIN: &str = "\x1b[?2026h";
const SYNC_END: &str = "\x1b[?2026l";

/// Minimum column width / pane height (cells) a border drag can shrink a session area to.
const SESSION_MIN_RESIZE_WIDTH: u16 = crate::render::SESSION_MIN_BOX_WIDTH;
const SESSION_MIN_RESIZE_HEIGHT: u16 = crate::render::SESSION_MIN_BOX_HEIGHT;

/// Rows in the Settings modal (theme, idle timeout, wheel mode, auto-copy, pin new tasks,
/// clear selection).
const SETTINGS_ROWS: usize = 11;

/// Normal-mode keys that change layout or task/group lifecycle; they require the `Ctrl-b` prefix
/// (`n` is also reachable as tmux-style `Ctrl-b c`). `Ctrl-b q` / `d` detach.
const PREFIX_COMMANDS: &str = "nxrpsu<>HJKLgG";

/// The text field that currently has focus in `modal`, if any.
fn active_text_input(modal: &mut PromptModal) -> Option<&mut TextInput> {
    match modal {
        PromptModal::RenameTask { buffer, .. } | PromptModal::RenameGroup { buffer, .. } => {
            Some(buffer)
        }
        PromptModal::NewGroup { name } => Some(name),
        PromptModal::SpawnTask {
            title,
            command,
            worktree,
            active_field,
            ..
        } => match *active_field {
            0 => Some(title),
            2 => Some(command),
            4 => Some(worktree),
            _ => None,
        },
        PromptModal::Keybindings
        | PromptModal::Notifications(_)
        | PromptModal::Settings { .. }
        | PromptModal::ConfirmClose { .. }
        | PromptModal::Restore(_)
        | PromptModal::PageLayout => None,
    }
}

/// Suggested worktree name from a task title: lowercase ASCII, other runs become `-`.
fn worktree_slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "task".to_string()
    } else {
        out
    }
}

/// Flip "also remove worktree" in a close confirmation (only meaningful when it has work).
fn toggle_worktree_removal(target: &mut ConfirmCloseTarget) {
    if let ConfirmCloseTarget::Task {
        worktree: Some(wt), ..
    } = target
    {
        if !wt.shared && wt.work.is_some() {
            wt.remove = !wt.remove;
        }
    }
}

/// The `Ctrl-b` prefix key.
fn is_prefix_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('b') && key.modifiers == KeyModifiers::CONTROL
}

/// `Cmd+C` (reported as SUPER under the kitty keyboard protocol) or `Ctrl+Shift+C`.
fn is_copy_chord(key: &KeyEvent) -> bool {
    let is_c = matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'));
    let m = key.modifiers;
    is_c && (m.contains(KeyModifiers::SUPER)
        || (m.contains(KeyModifiers::CONTROL) && m.contains(KeyModifiers::SHIFT)))
}

/// The `(task, rows, cols)` PTY resizes that make every pane's PTY match the pane's inner size:
/// a pane whose size differs from the one this TUI last sent (`known`), and, when `reassert`,
/// also one whose PTY the daemon reports (`screens`, last fetched) at another size, which is
/// what another TUI with different panes leaves behind. Panes too small to use are skipped.
fn pane_resizes(
    panes: &[crate::render::PaneHitBox],
    known: &HashMap<TaskId, (u16, u16)>,
    screens: &HashMap<TaskId, ScreenSnapshot>,
    reassert: bool,
) -> Vec<(TaskId, u16, u16)> {
    let mut out: Vec<(TaskId, u16, u16)> = Vec::new();
    for pane in panes {
        let size = (pane.inner_rect.height, pane.inner_rect.width);
        if size.0 < 2 || size.1 < 8 || out.iter().any(|(t, ..)| t == &pane.task_id) {
            continue;
        }
        let sent = known.get(&pane.task_id) == Some(&size);
        let daemon_differs = screens
            .get(&pane.task_id)
            .is_some_and(|s| (s.rows, s.cols) != size);
        if !sent || (reassert && daemon_differs) {
            out.push((pane.task_id.clone(), size.0, size.1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(task_id: &str, cols: u16, rows: u16) -> crate::render::PaneHitBox {
        crate::render::PaneHitBox {
            task_id: task_id.into(),
            col_index: 0,
            pane_index: 0,
            is_preview: false,
            outer_rect: Rect::new(0, 0, cols + 2, rows + 2),
            header_rect: Rect::default(),
            inner_rect: Rect::new(1, 1, cols, rows),
            pin_btn_rect: None,
            close_btn_rect: None,
        }
    }

    fn screen(task_id: &str, cols: u16, rows: u16) -> ScreenSnapshot {
        ScreenSnapshot {
            task_id: task_id.into(),
            rows,
            cols,
            cursor_row: 0,
            cursor_col: 0,
            hide_cursor: false,
            scrollback_offset: 0,
            alternate_screen: false,
            mouse_protocol: false,
            lines: Vec::new(),
        }
    }

    #[test]
    fn pane_resizes_follow_pane_changes_and_take_back_a_pty_another_tui_resized() {
        let panes = vec![pane("g1.t1", 113, 40), pane("g1.t4", 77, 40)];
        let mut known = HashMap::new();
        let mut screens = HashMap::new();
        // First frame: every pane is sent.
        assert_eq!(
            pane_resizes(&panes, &known, &screens, false),
            vec![("g1.t1".into(), 40, 113), ("g1.t4".into(), 40, 77)]
        );
        known.insert("g1.t1".to_string(), (40, 113));
        known.insert("g1.t4".to_string(), (40, 77));
        screens.insert("g1.t1".to_string(), screen("g1.t1", 113, 40));
        screens.insert("g1.t4".to_string(), screen("g1.t4", 77, 40));
        // Nothing changed: nothing sent, also when the user acts.
        assert!(pane_resizes(&panes, &known, &screens, true).is_empty());
        // Another TUI (a wider window, Main alone in its row) resized Main to 256 columns.
        screens.insert("g1.t1".to_string(), screen("g1.t1", 256, 60));
        // Left alone while this TUI is idle: two TUIs never fight on their own.
        assert!(pane_resizes(&panes, &known, &screens, false).is_empty());
        // Once the user acts here, Main gets this pane's width back.
        assert_eq!(pane_resizes(&panes, &known, &screens, true), vec![("g1.t1".into(), 40, 113)]);
        // A pane change (preview closed: Main takes the full width) is always sent.
        let wide = vec![pane("g1.t1", 163, 40)];
        assert_eq!(pane_resizes(&wide, &known, &screens, false), vec![("g1.t1".into(), 40, 163)]);
        // Too small to use: skipped.
        assert!(pane_resizes(&[pane("g1.t9", 6, 40)], &known, &screens, true).is_empty());
    }

    #[test]
    fn copy_chord_matches_cmd_c_and_ctrl_shift_c_but_not_ctrl_c() {
        assert!(is_copy_chord(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER)));
        assert!(is_copy_chord(&KeyEvent::new(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
        assert!(!is_copy_chord(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(!is_copy_chord(&KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE)));
    }

    #[test]
    fn prefix_key_is_plain_ctrl_b() {
        assert!(is_prefix_key(&KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        assert!(!is_prefix_key(&KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)));
        assert!(!is_prefix_key(&KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)));
    }
}

use crate::clipboard::{char_display_width, PaneSelection};
use crate::text_input::TextInput;
use agstew_proto::{
    short_task_id,
    CardMoveTarget, Notification, NotificationKind, ScreenSnapshot, SessionMoveTarget, TaskId,
    TaskInfo, TaskRole, TaskStatus,
    TermColor, WorkGroupInfo, CELL_BOLD, CELL_INVERSE, CELL_ITALIC, CELL_UNDERLINE,
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};
use std::collections::HashMap;

/// A TUI color theme: agstew's own borders, titles, buttons and floating surfaces
/// (terminal content inside panes keeps the program's own colors). 256-color palette only, so
/// every theme renders the same in terminals without truecolor.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    /// Focus borders, titles, highlights.
    pub accent: Color,
    /// Selected card / focused pane border.
    pub accent_soft: Color,
    /// Active WorkGroup tab background and steward card border.
    pub tab_bg: Color,
    /// Temporary preview pane accents.
    pub preview: Color,
    pub preview_dim: Color,
    /// Idle borders and secondary text.
    pub muted: Color,
    /// Floating surfaces (popups, menus) and button fill.
    pub surface_bg: Color,
    pub surface_fg: Color,
    pub button_bg: Color,
}

/// Each theme pairs a main hue (borders, titles, active tab) with a contrasting second hue
/// (preview accents, buttons) and neutral grays, instead of tinting everything one color.
pub const THEMES: [Theme; 6] = [
    // Default. Periwinkle blue + amber on slate (cf. modern agent CLIs): blue titles/borders,
    // amber preview accents, slate-violet buttons.
    Theme {
        id: "slate",
        name: "Slate (blue · amber)",
        accent: Color::Indexed(69),
        accent_soft: Color::Indexed(111),
        tab_bg: Color::Indexed(62),
        preview: Color::Indexed(214),
        preview_dim: Color::Indexed(172),
        muted: Color::Indexed(245),
        surface_bg: Color::Indexed(237),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(60),
    },
    // Blue + coral, teal buttons.
    Theme {
        id: "ocean",
        name: "Ocean (blue · coral)",
        accent: Color::Indexed(75),
        accent_soft: Color::Indexed(117),
        tab_bg: Color::Indexed(25),
        preview: Color::Indexed(209),
        preview_dim: Color::Indexed(167),
        muted: Color::Indexed(243),
        surface_bg: Color::Indexed(235),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(30),
    },
    // Purple + mint, slate-blue buttons.
    Theme {
        id: "violet",
        name: "Violet (purple · mint)",
        accent: Color::Indexed(141),
        accent_soft: Color::Indexed(183),
        tab_bg: Color::Indexed(55),
        preview: Color::Indexed(79),
        preview_dim: Color::Indexed(36),
        muted: Color::Indexed(243),
        surface_bg: Color::Indexed(235),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(61),
    },
    // Periwinkle blue + orchid purple, plum buttons.
    Theme {
        id: "dusk",
        name: "Dusk (blue · orchid)",
        accent: Color::Indexed(111),
        accent_soft: Color::Indexed(153),
        tab_bg: Color::Indexed(61),
        preview: Color::Indexed(176),
        preview_dim: Color::Indexed(133),
        muted: Color::Indexed(244),
        surface_bg: Color::Indexed(235),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(96),
    },
    Theme {
        id: "classic",
        name: "Classic (cyan · magenta)",
        accent: Color::Cyan,
        accent_soft: Color::LightCyan,
        tab_bg: Color::Blue,
        preview: Color::LightMagenta,
        preview_dim: Color::Magenta,
        muted: Color::DarkGray,
        surface_bg: Color::Indexed(236),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(239),
    },
    Theme {
        id: "mono",
        name: "Mono",
        accent: Color::Indexed(252),
        accent_soft: Color::Indexed(255),
        tab_bg: Color::Indexed(240),
        preview: Color::Indexed(248),
        preview_dim: Color::Indexed(244),
        muted: Color::Indexed(242),
        surface_bg: Color::Indexed(235),
        surface_fg: Color::Indexed(253),
        button_bg: Color::Indexed(239),
    },
];

static THEME_IDX: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RGB of a terminal color (xterm defaults for named / 256-color indexes).
pub fn color_rgb(c: Color) -> (u8, u8, u8) {
    const BASE: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 0, 0),
        (0, 205, 0),
        (205, 205, 0),
        (0, 0, 238),
        (205, 0, 205),
        (0, 205, 205),
        (229, 229, 229),
        (127, 127, 127),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (92, 92, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    let idx = |i: u8| -> (u8, u8, u8) {
        match i {
            0..=15 => BASE[i as usize],
            16..=231 => {
                let n = i - 16;
                let lv = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                (lv(n / 36), lv((n / 6) % 6), lv(n % 6))
            }
            _ => {
                let g = 8 + (i - 232) * 10;
                (g, g, g)
            }
        }
    };
    match c {
        Color::Black => idx(0),
        Color::Red => idx(1),
        Color::Green => idx(2),
        Color::Yellow => idx(3),
        Color::Blue => idx(4),
        Color::Magenta => idx(5),
        Color::Cyan => idx(6),
        Color::Gray => idx(7),
        Color::DarkGray => idx(8),
        Color::LightRed => idx(9),
        Color::LightGreen => idx(10),
        Color::LightYellow => idx(11),
        Color::LightBlue => idx(12),
        Color::LightMagenta => idx(13),
        Color::LightCyan => idx(14),
        Color::White => idx(15),
        Color::Indexed(i) => idx(i),
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Reset => (200, 200, 200),
    }
}

/// (hue°, saturation, lightness) of an RGB color.
pub fn rgb_to_hsl((r, g, b): (u8, u8, u8)) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h * 60.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to(r1), to(g1), to(b1))
}

/// Nearest xterm-256 color (cube 16..=231 or gray ramp) to an RGB value.
fn nearest_indexed((r, g, b): (u8, u8, u8)) -> Color {
    let dist = |(a, b2, c): (u8, u8, u8)| -> i32 {
        let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2);
        d(a, r) + d(b2, g) + d(c, b)
    };
    (16u8..=255)
        .min_by_key(|&i| dist(color_rgb(Color::Indexed(i))))
        .map(Color::Indexed)
        .unwrap_or(Color::Reset)
}

/// Accent for the Main (steward) window: the theme accent's complement (hue + 180°), kept at a
/// moderate saturation / lightness so it reads on dark and light backgrounds without glare, and
/// quantized to the 256-color palette like every theme color. Greyscale themes get a muted amber.
pub fn steward_accent() -> Color {
    let (h, s, _) = rgb_to_hsl(color_rgb(th().accent));
    if s < 0.15 {
        return Color::Indexed(179);
    }
    // Bright hues (yellow / green) need a lower lightness to stay legible on light backgrounds:
    // take the lightest candidate that has enough contrast on both a dark and a white background.
    let mut fallback = None;
    for l in [0.62, 0.58, 0.54, 0.5, 0.46, 0.42] {
        for sat in [s.clamp(0.45, 0.7), 0.5, 0.4] {
            let c = nearest_indexed(hsl_to_rgb(h + 180.0, sat, l));
            let (_, qs, _) = rgb_to_hsl(color_rgb(c));
            fallback.get_or_insert(c);
            if qs <= 0.8
                && contrast_ratio(c, Color::Rgb(0x1e, 0x20, 0x30)) >= 3.0
                && contrast_ratio(c, Color::Rgb(255, 255, 255)) >= 2.0
            {
                return c;
            }
        }
    }
    fallback.unwrap_or(Color::Indexed(179))
}

/// WCAG contrast ratio between two colors.
pub fn contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        let (r, g, b) = color_rgb(c);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The active theme.
pub fn th() -> &'static Theme {
    &THEMES[THEME_IDX.load(std::sync::atomic::Ordering::Relaxed) % THEMES.len()]
}

/// Activate a theme by id (unknown ids fall back to the default, `slate`).
pub fn set_theme(id: &str) {
    let idx = THEMES.iter().position(|t| t.id == id).unwrap_or(0);
    THEME_IDX.store(idx, std::sync::atomic::Ordering::Relaxed);
}

pub const CARD_MIN_WIDTH: u16 = 28;
pub const SESSION_MIN_COL_WIDTH: u16 = 44;
/// Smallest session column / pane a layout ever produces (also the resize-drag limits).
pub const SESSION_MIN_BOX_WIDTH: u16 = 12;
pub const SESSION_MIN_BOX_HEIGHT: u16 = 4;

/// Split `total` cells by `weights` (ratios), but never hand a box less than `min` cells while
/// there is room for all of them: undersized boxes are raised to `min` and the difference is taken
/// from the others in proportion to their weights. If even `min` each does not fit, split evenly.
pub fn distribute(weights: &[u32], total: u16, min: u16) -> Vec<u16> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let total = total as u32;
    let min = min as u32;
    let even = |total: u32| -> Vec<u16> {
        (0..n as u32)
            .map(|i| (total / n as u32 + u32::from(i < total % n as u32)) as u16)
            .collect()
    };
    if total < min * n as u32 {
        return even(total);
    }
    let mut fixed = vec![false; n];
    loop {
        let free_total = total - min * fixed.iter().filter(|f| **f).count() as u32;
        let wsum: u64 = (0..n).filter(|&i| !fixed[i]).map(|i| weights[i].max(1) as u64).sum();
        // Largest-remainder rounding of the free space over the unfixed boxes.
        let mut sizes = vec![min; n];
        let mut rems = Vec::new();
        let mut used = 0u32;
        for i in (0..n).filter(|&i| !fixed[i]) {
            let exact = free_total as u64 * weights[i].max(1) as u64;
            sizes[i] = (exact / wsum) as u32;
            used += sizes[i];
            rems.push((exact % wsum, i));
        }
        rems.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for (_, i) in rems.iter().take((free_total - used) as usize) {
            sizes[*i] += 1;
        }
        let under: Vec<usize> = (0..n).filter(|&i| !fixed[i] && sizes[i] < min).collect();
        if under.is_empty() {
            return sizes.into_iter().map(|v| v as u16).collect();
        }
        for i in under {
            fixed[i] = true;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    TerminalFocus,
}

#[derive(Debug, Clone)]
pub struct UiPreferences {
    pub idle_threshold_ms: u64,
    pub mouse_wheel_always_scrollback: bool,
    pub auto_copy_selection: bool,
    /// Mirror of `DaemonSettings::pin_new_tasks`.
    pub pin_new_tasks: bool,
    /// Mirror of `DaemonSettings::notifications_enabled`: off hides every marker (tabs, cards,
    /// the bell's count) and shows a muted bell.
    pub notifications_enabled: bool,
    /// Mirror of `DaemonSettings::save_screen_history`.
    pub save_screen_history: bool,
    /// Mirror of `DaemonSettings::delegation_reminder`.
    pub delegation_reminder: bool,
    /// Mirror of `DaemonSettings::steward_picks_model`.
    pub steward_picks_model: bool,
    /// Mirror of `DaemonSettings::auto_approve`.
    pub auto_approve: bool,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            idle_threshold_ms: 1800,
            mouse_wheel_always_scrollback: false,
            auto_copy_selection: true,
            pin_new_tasks: true,
            notifications_enabled: true,
            save_screen_history: true,
            delegation_reminder: true,
            steward_picks_model: true,
            auto_approve: false,
        }
    }
}

pub const AGENT_CHOICES: &[&str] = &["shell", "claude", "agy", "codex", "opencode"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmCloseTarget {
    Task {
        task_id: TaskId,
        title: String,
        /// The task's Git worktree, if it has one.
        worktree: Option<WorktreeClose>,
    },
    Group {
        group_id: String,
        name: String,
    },
}

/// What happens to a task's worktree when the task is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeClose {
    /// Worktree directory name (`.agstew/worktrees/<name>`).
    pub name: String,
    /// Another open task uses it, so it is always kept.
    pub shared: bool,
    /// Unsaved work (changed files / new commits); `None` = clean.
    pub work: Option<String>,
    /// Remove the worktree and its `agstew/<name>` branch on close. Defaults to `true` only
    /// when clean and not shared; toggled with `r` / a click when there is work.
    pub remove: bool,
}

/// State of the notification center popup. `items` is rebuilt by the app on every refresh, in
/// display order (by WorkGroup, decisions first on the Open page).
#[derive(Debug, Clone, Default)]
pub struct NotifPanel {
    /// `false` = Open page, `true` = Handled page.
    pub handled_tab: bool,
    pub selected_id: Option<u64>,
    pub items: Vec<Notification>,
    /// Handled while this Open page was showing: they stay listed (dimmed) until the page is
    /// left, so the list does not jump under the cursor and `u` can undo.
    pub sticky: Vec<u64>,
    /// Scroll offset of the detail (full text) area.
    pub detail_scroll: u16,
}

impl NotifPanel {
    pub fn selected_index(&self) -> Option<usize> {
        let id = self.selected_id?;
        self.items.iter().position(|n| n.id == id)
    }

    pub fn selected(&self) -> Option<&Notification> {
        self.selected_index().map(|i| &self.items[i])
    }
}

#[derive(Debug, Clone)]
pub enum PromptModal {
    Keybindings,
    /// After a reboot: restore the session the previous daemon left (shown at start).
    Restore(RestorePanel),
    /// Notification center (`m` / F3 / click 🔔).
    Notifications(NotifPanel),
    /// Multi-page session layout overview with drag-and-drop arrangement.
    PageLayout,
    Settings {
        selected_row: usize,
    },
    ConfirmClose {
        target: ConfirmCloseTarget,
        confirm_focused: bool,
    },
    RenameTask {
        task_id: TaskId,
        buffer: TextInput,
    },
    RenameGroup {
        group_id: String,
        buffer: TextInput,
    },
    /// New WorkGroup: only a name. Its Main starts in the current group's Main directory (or the
    /// TUI's launch directory) and the group then follows Main wherever it `cd`s.
    NewGroup {
        name: TextInput,
    },
    SpawnTask {
        title: TextInput,
        agent_idx: usize,
        command: TextInput,
        /// Create an isolated Git worktree for the task (field 3, a checkbox).
        use_worktree: bool,
        /// Worktree name (field 4, only reachable when `use_worktree` is checked).
        worktree: TextInput,
        pin: bool,
        placement: Option<SessionMoveTarget>,
        /// 0 title, 1 agent, 2 command/prompt, 3 use-worktree, 4 worktree name, 5 pin.
        active_field: usize,
    },
}

/// The restore dialog: every WorkGroup / task of the saved session, each with a checkbox.
#[derive(Debug, Clone)]
pub struct RestorePanel {
    pub snapshot: agstew_proto::RestorableSnapshot,
    /// Checked task ids (a group is restored with its Main when any of its tasks is checked).
    pub checked: std::collections::HashSet<TaskId>,
    /// Row under the cursor (see [`RestorePanel::rows`]).
    pub cursor: usize,
}

/// One row of the restore dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreRow {
    Group(usize),
    Task(usize, usize),
}

impl RestorePanel {
    pub fn new(snapshot: agstew_proto::RestorableSnapshot) -> Self {
        let checked = snapshot
            .groups
            .iter()
            .filter(|g| g.conflict.is_none())
            .flat_map(|g| g.tasks.iter().map(|t| t.id.clone()))
            .collect();
        Self { snapshot, checked, cursor: 0 }
    }

    pub fn rows(&self) -> Vec<RestoreRow> {
        let mut out = Vec::new();
        for (gi, g) in self.snapshot.groups.iter().enumerate() {
            out.push(RestoreRow::Group(gi));
            for ti in 0..g.tasks.len() {
                out.push(RestoreRow::Task(gi, ti));
            }
        }
        out
    }

    fn group_checked(&self, gi: usize) -> bool {
        self.snapshot.groups[gi].tasks.iter().any(|t| self.checked.contains(&t.id))
    }

    /// Space on the cursor row: a group (or its Main) toggles the whole group; a worker only
    /// itself (checking a worker checks its group's Main too).
    pub fn toggle(&mut self) {
        let Some(row) = self.rows().get(self.cursor).copied() else { return };
        let (gi, ti) = match row {
            RestoreRow::Group(gi) => (gi, None),
            RestoreRow::Task(gi, ti) => (gi, Some(ti)),
        };
        let g = &self.snapshot.groups[gi];
        if g.conflict.is_some() {
            return;
        }
        let main = g.tasks.iter().find(|t| t.role == agstew_proto::TaskRole::Steward).map(|t| t.id.clone());
        match ti.map(|ti| &g.tasks[ti]) {
            Some(t) if t.role != agstew_proto::TaskRole::Steward => {
                if !self.checked.remove(&t.id) {
                    self.checked.insert(t.id.clone());
                    if let Some(m) = main {
                        self.checked.insert(m);
                    }
                }
            }
            _ => {
                let on = !self.group_checked(gi);
                for t in &g.tasks {
                    if on {
                        self.checked.insert(t.id.clone());
                    } else {
                        self.checked.remove(&t.id);
                    }
                }
            }
        }
    }

    /// `a`: everything (that can be restored) or nothing.
    pub fn toggle_all(&mut self) {
        let all = RestorePanel::new(self.snapshot.clone()).checked;
        self.checked = if self.checked == all { Default::default() } else { all };
    }

    /// The `RestoreSnapshot` task filter: `None` restores everything.
    pub fn selection(&self) -> Option<Vec<TaskId>> {
        let total: usize = self.snapshot.groups.iter().map(|g| g.tasks.len()).sum();
        if self.checked.len() == total {
            return None;
        }
        let mut ids: Vec<TaskId> = self.checked.iter().cloned().collect();
        ids.sort();
        Some(ids)
    }

    fn is_checked(&self, row: RestoreRow) -> bool {
        match row {
            RestoreRow::Group(gi) => self.group_checked(gi),
            RestoreRow::Task(gi, ti) => self.checked.contains(&self.snapshot.groups[gi].tasks[ti].id),
        }
    }
}

/// The restore dialog's title: a deliberate stop reads differently from a lost session.
pub fn restore_title(ended_by: agstew_proto::SessionEnd) -> &'static str {
    match ended_by {
        agstew_proto::SessionEnd::Stop => " Restore the session you stopped with `agstew stop`? ",
        agstew_proto::SessionEnd::Restart => " Restore the session you closed with `agstew restart`? ",
        _ => " Restore the session from before the restart? ",
    }
}

fn render_restore(frame: &mut Frame, area: Rect, panel: &RestorePanel) {
    let rows = panel.rows();
    let popup_w = 120.min(area.width.saturating_sub(4));
    let popup_h = (rows.len() as u16 + 8).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_w) / 2,
        y: area.y + area.height.saturating_sub(popup_h) / 2,
        width: popup_w,
        height: popup_h,
    };
    paint_floating_surface(frame, area, popup, true);
    let block = Block::default()
        .borders(Borders::ALL)
        .style(surface_style())
        .border_style(Style::default().fg(th().accent).bg(th().surface_bg))
        .title(Span::styled(
            restore_title(panel.snapshot.ended_by),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let w = inner.width as usize;
    let mut lines = vec![
        Line::from(Span::styled(
            truncate_str(&panel.snapshot.origin, w),
            Style::default().fg(th().accent).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            truncate_str(
                &format!(
                    "agstew {} left these WorkGroups. Agents resume their own sessions; shells replay their screens.",
                    panel.snapshot.agstew_version
                ),
                w,
            ),
            Style::default().fg(th().muted),
        )),
        Line::from(""),
    ];
    // Keep the cursor row visible.
    let list_h = inner.height.saturating_sub(5) as usize;
    let skip = panel.cursor.saturating_sub(list_h.saturating_sub(1));
    for (i, row) in rows.iter().enumerate().skip(skip).take(list_h) {
        let mark = if panel.is_checked(*row) { "[x]" } else { "[ ]" };
        let text = match *row {
            RestoreRow::Group(gi) => {
                let g = &panel.snapshot.groups[gi];
                let mut t = format!("{mark} {}  {}  {}", g.id, g.name, g.dir);
                if let Some(c) = &g.conflict {
                    t = format!("    {}  {}  ({c})", g.id, g.name);
                }
                t
            }
            RestoreRow::Task(gi, ti) => {
                let t = &panel.snapshot.groups[gi].tasks[ti];
                format!(
                    "    {mark} {:<4} {:<22} {:<12} {}{}",
                    short_task_id(&t.id),
                    truncate_str(&t.title, 22),
                    t.agent_label.as_deref().unwrap_or("shell"),
                    t.plan,
                    if t.worktree_missing { "  (worktree gone)" } else { "" }
                )
            }
        };
        let mut style = match row {
            RestoreRow::Group(_) => Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
            RestoreRow::Task(..) => Style::default().fg(Color::Gray),
        };
        if i == panel.cursor {
            style = style.bg(th().accent_soft).fg(Color::Black);
        }
        lines.push(Line::from(Span::styled(truncate_str(&text, w), style)));
    }
    let footer_y = inner.y + inner.height.saturating_sub(1);
    frame.render_widget(Paragraph::new(lines), Rect { height: inner.height.saturating_sub(1), ..inner });
    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate_str(
                "Enter restore checked · Space toggle · a all/none · d don't restore (archive) · Esc later (`agstew resume`)",
                w,
            ),
            Style::default().fg(th().accent),
        )),
        Rect { y: footer_y, height: 1, ..inner },
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextAction {
    /// Copy the current in-pane text selection to the system clipboard.
    CopySelection,
    OpenNewSubtaskModal {
        placement: Option<SessionMoveTarget>,
    },
    QuickSpawn {
        agent: Option<String>,
        placement: Option<SessionMoveTarget>,
        promote_preview_task: Option<TaskId>,
    },
    PreviewOrFocusTask {
        task_id: TaskId,
    },
    SetPin {
        task_id: TaskId,
        pinned: bool,
    },
    ClosePreview,
    UnsplitPane {
        task_id: TaskId,
        col_index: usize,
    },
    RenameTask {
        task_id: TaskId,
        current_title: String,
    },
    CloseTask {
        task_id: TaskId,
    },
    RenameGroup {
        group_id: String,
        current_name: String,
    },
    CloseGroup {
        group_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: ContextAction,
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub anchor_x: u16,
    pub anchor_y: u16,
    pub title: String,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragSource {
    Card { task_id: TaskId },
    SessionPane { task_id: TaskId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropPreview {
    Card {
        target: CardMoveTarget,
        label: String,
        indicator: Option<DropIndicator>,
    },
    Session {
        target: SessionMoveTarget,
        label: String,
        indicator: Option<DropIndicator>,
    },
}

/// A session drawn as a mini box inside the page layout popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutPaneHit {
    pub task_id: TaskId,
    pub page: usize,
    /// Column position within its page.
    pub col_in_page: usize,
    /// Global column index in `session_columns`.
    pub col_index: usize,
    pub pane_index: usize,
    pub rect: Rect,
}

/// Which adjacent pair of session areas a border drag resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeKind {
    /// Border between two adjacent visible session columns (global indices; the temporary
    /// preview column is index `session_columns.len()`).
    Columns { left: usize, right: usize },
    /// Border between panes `upper` and `upper + 1` inside session column `col`.
    Panes { col: usize, upper: usize },
}

/// A draggable border plus the rects of the two areas it separates (captured at render time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeHandle {
    pub kind: ResizeKind,
    pub rect: Rect,
    pub first: Rect,
    pub second: Rect,
}

/// A 1-cell-thick highlighted line showing exactly where a dragged card/pane will land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropIndicator {
    pub rect: Rect,
    pub vertical: bool,
}

impl DropIndicator {
    fn horizontal(x: u16, y: u16, width: u16) -> Option<Self> {
        (width > 0).then_some(Self {
            rect: Rect {
                x,
                y,
                width,
                height: 1,
            },
            vertical: false,
        })
    }

    fn vertical(x: u16, y: u16, height: u16) -> Option<Self> {
        (height > 0).then_some(Self {
            rect: Rect {
                x,
                y,
                width: 1,
                height,
            },
            vertical: true,
        })
    }
}

impl DropPreview {
    pub fn indicator(&self) -> Option<DropIndicator> {
        match self {
            DropPreview::Card { indicator, .. } | DropPreview::Session { indicator, .. } => {
                *indicator
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CardHitBox {
    pub task_id: TaskId,
    pub row: usize,
    pub index: usize,
    pub rect: Rect,
    pub pin_btn_rect: Option<Rect>,
    pub close_btn_rect: Option<Rect>,
    /// Title text of the card: dragging from here reorders it (elsewhere a press only selects).
    pub title_rect: Option<Rect>,
}

#[derive(Debug, Clone)]
pub struct PaneHitBox {
    pub task_id: TaskId,
    pub col_index: usize,
    pub pane_index: usize,
    pub is_preview: bool,
    pub outer_rect: Rect,
    pub header_rect: Rect,
    pub inner_rect: Rect,
    pub pin_btn_rect: Option<Rect>,
    pub close_btn_rect: Option<Rect>,
}

#[derive(Debug, Default, Clone)]
pub struct HitMap {
    /// Where the frame shows the terminal cursor (a focused pane's), if anywhere.
    pub cursor: Option<Position>,
    pub tab_rects: Vec<(usize, Rect)>,
    pub new_tab_rect: Option<Rect>,
    pub keybindings_btn_rect: Option<Rect>,
    /// `🔔 N` in the top bar (opens the notification center).
    pub bell_btn_rect: Option<Rect>,
    /// Notification center: popup, its Open / Handled tabs and its rows (by notification id).
    pub notif_popup_rect: Option<Rect>,
    pub notif_tab_rects: Vec<(bool, Rect)>,
    /// The notification center's on/off switch.
    pub notif_switch_rect: Option<Rect>,
    pub notif_row_rects: Vec<(u64, Rect)>,
    pub notif_list_rect: Option<Rect>,
    pub notif_detail_rect: Option<Rect>,
    /// Top-right icon button that detaches the TUI (same as `q`).
    pub detach_btn_rect: Option<Rect>,
    pub settings_btn_rect: Option<Rect>,
    pub upper_zone_rect: Rect,
    /// Visible card rows as `(absolute_row, rect)`.
    pub row_bands: Vec<(usize, Rect)>,
    /// Cards per visual row in the auto-wrapping card flow (from the last frame).
    pub cards_per_row: usize,
    /// Number of session pages and the page currently shown.
    pub session_page_count: usize,
    pub session_active_page: usize,
    /// Clickable page numbers in the Sessions title.
    pub session_page_tab_rects: Vec<(usize, Rect)>,
    /// `▦ Layout` button in the Sessions title (opens the page layout popup).
    pub layout_btn_rect: Option<Rect>,
    /// Page layout popup: its outer rect, page boxes, mini panes and the dashed "new page" box.
    pub layout_popup_rect: Option<Rect>,
    pub layout_page_rects: Vec<(usize, Rect)>,
    pub layout_panes: Vec<LayoutPaneHit>,
    pub layout_add_page_rect: Option<Rect>,
    /// Draggable borders in the session track (column widths / split pane heights).
    pub resize_handles: Vec<ResizeHandle>,
    /// Number of card rows visible at once (the rest scroll vertically).
    pub card_visible_rows: usize,
    pub cards: Vec<CardHitBox>,
    pub add_task_card_rect: Option<Rect>,
    pub lower_zone_rect: Rect,
    pub session_col_rects: Vec<(usize, Rect)>,
    pub panes: Vec<PaneHitBox>,
    pub context_menu_rect: Option<Rect>,
    pub context_item_rects: Vec<(usize, Rect)>,
    pub modal_confirm_btn_rect: Option<Rect>,
    /// Clickable "also remove worktree" checkbox row in the close confirmation.
    pub modal_toggle_rect: Option<Rect>,
    pub modal_cancel_btn_rect: Option<Rect>,
}

pub struct RenderView<'a> {
    pub groups: &'a [WorkGroupInfo],
    pub active_group_idx: usize,
    pub selected_task_id: Option<&'a str>,
    pub focused_pane_task_id: Option<&'a str>,
    pub mode: InputMode,
    pub card_scroll_col: usize,
    /// Session page shown in the lower track (0-based).
    pub session_page: usize,
    pub screens: &'a HashMap<TaskId, ScreenSnapshot>,
    pub selection: Option<&'a PaneSelection>,
    pub prefs: &'a UiPreferences,
    pub drag_source: Option<&'a DragSource>,
    pub drop_preview: Option<&'a DropPreview>,
    pub modal: Option<&'a PromptModal>,
    pub context_menu: Option<&'a ContextMenu>,
    pub status_notice: Option<&'a str>,
}

pub fn draw_workspace(frame: &mut Frame, view: &RenderView<'_>) -> HitMap {
    let mut hit = HitMap::default();
    let area = frame.area();
    if area.height < 8 || area.width < 30 {
        frame.render_widget(
            Paragraph::new("Window too small (min 30x8)"),
            area,
        );
        return hit;
    }

    let active_group = view.groups.get(view.active_group_idx);
    let card_rows_count = active_group
        .map(|g| {
            card_flow_geometry(card_flow(g).len(), area.width)
                .1
                .min(MAX_CARD_ROWS)
        })
        .unwrap_or(1);
    let desired_upper_h = (card_rows_count as u16 * CARD_HEIGHT + 2)
        .min(area.height.saturating_sub(8))
        .max(7);

    let root_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(desired_upper_h),
            Constraint::Min(6),
            Constraint::Length(1),
        ])
        .split(area);

    render_tab_bar(frame, root_chunks[0], view, &mut hit);

    if let Some(group) = active_group {
        render_upper_cards(frame, root_chunks[1], group, view, &mut hit);
        render_lower_sessions(frame, root_chunks[2], group, view, &mut hit);
    } else {
        frame.render_widget(
            Paragraph::new("No active WorkGroup. Press 'g' to create one.")
                .block(Block::default().borders(Borders::ALL).title(" Tasks ")),
            root_chunks[1],
        );
    }

    render_status_bar(frame, root_chunks[3], active_group, view, &mut hit);

    if let Some(menu) = view.context_menu {
        render_context_menu(frame, area, menu, &mut hit);
    }

    match view.modal {
        Some(PromptModal::PageLayout) => {
            render_page_layout(frame, area, active_group, view, &mut hit);
        }
        Some(PromptModal::Notifications(panel)) => {
            render_notifications(frame, area, panel, view, &mut hit);
        }
        Some(PromptModal::Restore(panel)) => render_restore(frame, area, panel),
        Some(modal) => render_modal(frame, area, modal, view.prefs, &mut hit),
        None => {}
    }

    // Drawn last so the drop line also shows on top of the page layout popup.
    if let Some(ind) = view.drop_preview.and_then(DropPreview::indicator) {
        render_drop_indicator(frame, ind);
    }

    hit
}

/// Marker appended to a group tab's name while it has open `info` notifications (and no open
/// decision, which shows as `!N` instead).
pub const TAB_UNSEEN_DOT: &str = " ●";

/// Top-left brand: `" agstew v<version> "` (this TUI binary's build version), or plain
/// `" agstew "` when the longer label would leave too little room for the group tabs and `[+]`
/// (`tabs_w`, gaps included) within `avail` columns.
pub fn brand_label(avail: u16, tabs_w: u16) -> String {
    let long = format!(" agstew v{} ", agstew_proto::build_version());
    if display_width(&long) as u16 + 1 + tabs_w <= avail {
        long
    } else {
        " agstew ".to_string()
    }
}

/// A group tab's label without the info dot, as `(" <n>:<name>", "[ !decisions] ")`; the dot
/// goes between the two.
fn group_tab_parts(idx: usize, g: &WorkGroupInfo, notifications: bool) -> (String, String) {
    let decisions = if notifications { g.open_decisions() } else { 0 };
    let badge = if decisions > 0 {
        format!(" !{decisions} ")
    } else {
        " ".to_string()
    };
    (format!(" {}:{}", idx + 1, g.name), badge)
}

/// The top bar's notification button: `" 🔔 N "`, `" 🔔 "` with nothing open, or a muted
/// `" 🔕 "` when the user turned notifications off (no count).
pub fn bell_label(groups: &[WorkGroupInfo], notifications: bool) -> String {
    if !notifications {
        return " 🔕 ".to_string();
    }
    let open: usize = groups.iter().map(|g| g.open_infos() + g.open_decisions()).sum();
    if open == 0 {
        " 🔔 ".to_string()
    } else {
        format!(" 🔔 {open} ")
    }
}

fn render_tab_bar(frame: &mut Frame, area: Rect, view: &RenderView<'_>, hit: &mut HitMap) {
    // Icon-only Detach button pinned to the top-right corner (text glyph, filled background).
    let detach_label = " ⎋ ";
    let detach_w = display_width(detach_label) as u16;
    let mut left_limit = area
        .x
        .saturating_add(area.width.saturating_sub(detach_w + 1));
    // Notification bell, left of the detach button.
    let notifications = view.prefs.notifications_enabled;
    let bell = bell_label(view.groups, notifications);
    let bell_w = display_width(&bell) as u16;
    if area.width > detach_w + bell_w + 24 {
        let rect = Rect {
            x: left_limit.saturating_sub(bell_w),
            y: area.y,
            width: bell_w,
            height: 1,
        };
        let any_decision = notifications && view.groups.iter().any(|g| g.open_decisions() > 0);
        let any_open = any_decision || (notifications && view.groups.iter().any(|g| g.open_infos() > 0));
        let style = if any_decision {
            Style::default().fg(Color::White).bg(Color::Red).add_modifier(Modifier::BOLD)
        } else if any_open {
            Style::default().fg(Color::LightRed).bg(th().button_bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th().muted).bg(th().button_bg)
        };
        frame.render_widget(Paragraph::new(Span::styled(bell, style)), rect);
        hit.bell_btn_rect = Some(rect);
        left_limit = rect.x.saturating_sub(1);
    }
    if area.width > detach_w + 20 {
        let rect = Rect {
            x: area.x + area.width - detach_w,
            y: area.y,
            width: detach_w,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                detach_label,
                Style::default()
                    .fg(Color::White)
                    .bg(th().button_bg)
                    .add_modifier(Modifier::BOLD),
            )),
            rect,
        );
        hit.detach_btn_rect = Some(rect);
    }

    let mut spans = Vec::new();
    let mut x_cursor = area.x;

    // Brand with the version only while every group tab and `[+]` still fit beside it.
    let plus_label = " [+] ";
    let tabs_w: u16 = view
        .groups
        .iter()
        .enumerate()
        .map(|(idx, g)| {
            let (name, badge) = group_tab_parts(idx, g, notifications);
            (display_width(&name) + display_width(&badge)) as u16 + 1
        })
        .sum::<u16>()
        + display_width(plus_label) as u16;
    let brand = brand_label(left_limit.saturating_sub(area.x), tabs_w);
    spans.push(Span::styled(
        brand.clone(),
        Style::default()
            .fg(Color::Black)
            .bg(th().accent)
            .add_modifier(Modifier::BOLD),
    ));
    x_cursor += display_width(&brand) as u16;
    spans.push(Span::raw(" "));
    x_cursor += 1;

    for (idx, g) in view.groups.iter().enumerate() {
        let (name, badge) = group_tab_parts(idx, g, notifications);
        let dot_w = display_width(TAB_UNSEEN_DOT) as u16;
        let base_w = (display_width(&name) + display_width(&badge)) as u16;
        // Red dot for open infos (an open decision shows `!N` instead); dropped rather than
        // pushing the group's name off a full tab bar.
        let show_dot = notifications
            && g.open_decisions() == 0
            && g.open_infos() > 0
            && x_cursor + base_w + dot_w <= left_limit;
        let width = base_w + if show_dot { dot_w } else { 0 };
        if x_cursor + width > left_limit {
            break;
        }
        let style = if idx == view.active_group_idx {
            Style::default()
                .fg(Color::White)
                .bg(th().tab_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray).bg(th().muted)
        };
        hit.tab_rects.push((
            idx,
            Rect {
                x: x_cursor,
                y: area.y,
                width,
                height: 1,
            },
        ));
        spans.push(Span::styled(name, style));
        if show_dot {
            // The glyph carries the meaning on its own where colors are unavailable.
            spans.push(Span::styled(
                TAB_UNSEEN_DOT,
                style.fg(Color::LightRed).add_modifier(Modifier::BOLD),
            ));
        }
        if badge.trim().is_empty() {
            spans.push(Span::styled(badge, style));
        } else {
            spans.push(Span::styled(
                badge,
                style.fg(Color::LightRed).add_modifier(Modifier::BOLD),
            ));
        }
        x_cursor += width;
        spans.push(Span::raw(" "));
        x_cursor += 1;
    }

    let plus_w = plus_label.chars().count() as u16;
    if x_cursor + plus_w <= left_limit {
        hit.new_tab_rect = Some(Rect {
            x: x_cursor,
            y: area.y,
            width: plus_w,
            height: 1,
        });
        spans.push(Span::styled(plus_label, Style::default().fg(th().accent)));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect {
            width: left_limit.saturating_sub(area.x),
            ..area
        },
    );
}

fn render_upper_cards(
    frame: &mut Frame,
    area: Rect,
    group: &WorkGroupInfo,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    hit.upper_zone_rect = area;

    let task_map: HashMap<&str, &TaskInfo> =
        group.tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    // One flat card sequence (+ trailing `＋ New Task` card) wrapped row-major by width.
    let order = card_flow(group);
    let slots = order.len() + 1;
    let (per_row, total_rows) = card_flow_geometry(order.len(), area.width);
    let fit_rows = (area.height.saturating_sub(2) / 3).max(1) as usize;
    let visible_rows = total_rows.min(MAX_CARD_ROWS).min(fit_rows).max(1);
    let scroll_row = view
        .card_scroll_col
        .min(total_rows.saturating_sub(visible_rows));
    let end_row = (scroll_row + visible_rows).min(total_rows);
    hit.cards_per_row = per_row;
    hit.card_visible_rows = visible_rows;

    let header_title = if total_rows > visible_rows {
        let up = if scroll_row > 0 { "▲ " } else { "" };
        let down = if end_row < total_rows { " ▼" } else { "" };
        format!(
            " Tasks · {up}rows {}-{}/{total_rows}{down} ",
            scroll_row + 1,
            end_row
        )
    } else {
        " Tasks ".to_string()
    };

    let border_style = if matches!(view.drop_preview, Some(DropPreview::Card { .. })) {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default().fg(th().muted)
    };

    let outer_block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(Span::styled(
            header_title,
            Style::default()
                .fg(th().accent)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let row_constraints: Vec<Constraint> = (0..visible_rows)
        .map(|_| Constraint::Ratio(1, visible_rows as u32))
        .collect();
    let row_rects = Layout::default()
        .direction(Direction::Vertical)
        .constraints(row_constraints)
        .split(inner);
    let col_constraints: Vec<Constraint> = (0..per_row)
        .map(|_| Constraint::Ratio(1, per_row as u32))
        .collect();

    for (vis_r, row_rect) in row_rects.iter().enumerate() {
        let abs_row = scroll_row + vis_r;
        hit.row_bands.push((abs_row, *row_rect));
        let col_rects = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(col_constraints.clone())
            .split(*row_rect);

        for (c, card_rect) in col_rects.iter().enumerate() {
            let flat = abs_row * per_row + c;
            if flat >= slots {
                break;
            }
            if flat == order.len() {
                hit.add_task_card_rect = Some(*card_rect);
                render_plus_card(frame, *card_rect);
                continue;
            }
            let tid = &order[flat];
            let Some(task) = task_map.get(tid.as_str()) else {
                continue;
            };
            let is_preview = group.preview_task_id.as_deref() == Some(tid.as_str());
            let btns = render_single_card(frame, *card_rect, task, is_preview, view);
            hit.cards.push(CardHitBox {
                task_id: tid.clone(),
                row: abs_row,
                index: flat,
                rect: *card_rect,
                pin_btn_rect: btns.pin,
                close_btn_rect: btns.close,
                title_rect: btns.title,
            });
        }
    }
}

/// Full height of a task card, borders included (title, directory, status · agent, summary).
pub const CARD_HEIGHT: u16 = 6;

/// Maximum card rows shown at once; further rows scroll vertically (`,` / `.` / wheel).
pub const MAX_CARD_ROWS: usize = 2;

/// Flat card order of a group (legacy multi-row grids are read row-major).
pub fn card_flow(group: &WorkGroupInfo) -> Vec<TaskId> {
    group.card_grid.rows.iter().flatten().cloned().collect()
}

/// `(cards_per_row, total_rows)` for `n_cards` task cards plus the trailing `＋ New Task` card
/// laid out in a zone `zone_width` columns wide (borders included).
pub fn card_flow_geometry(n_cards: usize, zone_width: u16) -> (usize, usize) {
    let inner_w = zone_width.saturating_sub(2).max(1);
    let per_row = ((inner_w / CARD_MIN_WIDTH) as usize).max(1);
    let slots = n_cards + 1;
    (per_row, slots.div_ceil(per_row).max(1))
}

fn render_plus_card(frame: &mut Frame, rect: Rect) {
    if rect.height == 0 || rect.width < 6 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(th().muted));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let lines = if inner.height >= 2 {
        vec![
            Line::from(Span::styled(
                "＋",
                Style::default()
                    .fg(th().accent)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                truncate_str("New Task", inner.width as usize),
                Style::default().fg(th().muted),
            )),
        ]
    } else {
        vec![Line::from(Span::styled(
            truncate_str("＋ New Task", inner.width as usize),
            Style::default()
                .fg(th().accent)
                .add_modifier(Modifier::BOLD),
        ))]
    };
    // Vertically centred in the content area; with an odd spare row the extra blank goes below
    // (the optical centre sits slightly above the geometric one). The click target stays the
    // whole card (`add_task_card_rect`).
    let top = inner.height.saturating_sub(lines.len() as u16) / 2;
    let area = Rect {
        y: inner.y + top,
        height: (lines.len() as u16).min(inner.height),
        ..inner
    };
    frame.render_widget(
        Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center),
        area,
    );
}

/// Clickable regions inside a task card.
#[derive(Debug, Default, Clone, Copy)]
struct CardButtons {
    pin: Option<Rect>,
    close: Option<Rect>,
    /// Title text: the only place a drag starts reordering the card.
    title: Option<Rect>,
}

fn render_single_card(
    frame: &mut Frame,
    rect: Rect,
    task: &TaskInfo,
    is_preview: bool,
    view: &RenderView<'_>,
) -> CardButtons {
    if rect.height == 0 || rect.width < 6 {
        return CardButtons::default();
    }
    let is_selected = view.selected_task_id == Some(task.id.as_str());
    let is_dragging = matches!(
        view.drag_source,
        Some(DragSource::Card { task_id } | DragSource::SessionPane { task_id }) if task_id == &task.id
    );

    let (status_tag, status_color) = match task.status {
        // Restored after a reboot and not used since: say so instead of a fake state.
        _ if task.restored.is_some() && task.status != TaskStatus::Running => ("↻ RESTORED", Color::Cyan),
        TaskStatus::Running => ("▶ RUN", Color::Green),
        TaskStatus::Idle => ("● IDLE", th().accent),
        TaskStatus::Blocked => ("▲ BLOCK", Color::LightRed),
        TaskStatus::Done => ("✓ DONE", th().tab_bg),
        TaskStatus::Exited => ("✕ EXIT", Color::Gray),
    };

    let border_color = if is_dragging {
        Color::Yellow
    } else if is_selected {
        th().accent_soft
    } else if task.role == TaskRole::Steward {
        steward_accent()
    } else {
        th().muted
    };

    // Clean border with NO title overlaid on the border line
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if is_selected {
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(border_color)
        });

    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height == 0 || inner.width == 0 {
        return CardButtons::default();
    }

    let role_prefix = if task.role == TaskRole::Steward {
        "🏠 "
    } else {
        ""
    };

    // Top-right inside the card: [Pin state: dim ○ unpinned / 🔍 preview / 📌 pinned] and [Close ✕]
    let mut pin_btn_rect = None;
    let mut close_btn_rect = None;
    let right_btns_w: u16 = if inner.width >= 12 { 7 } else { 0 };

    if right_btns_w > 0 {
        let p_rect = Rect {
            x: inner.x + inner.width - 7,
            y: inner.y,
            width: 4,
            height: 1,
        };
        let c_rect = Rect {
            x: inner.x + inner.width - 3,
            y: inner.y,
            width: 3,
            height: 1,
        };

        let (pin_glyph, pin_style) = if task.pinned {
            (
                " 📌 ",
                Style::default()
                    .fg(th().accent)
                    .add_modifier(Modifier::BOLD),
            )
        } else if is_preview {
            (" 🔍 ", Style::default().fg(th().preview))
        } else {
            (" ○  ", Style::default().fg(th().muted))
        };

        frame.render_widget(Paragraph::new(Span::styled(pin_glyph, pin_style)), p_rect);
        frame.render_widget(
            Paragraph::new(Span::styled(
                " ✕ ",
                Style::default().fg(if is_selected {
                    Color::LightRed
                } else {
                    th().muted
                }),
            )),
            c_rect,
        );
        pin_btn_rect = Some(p_rect);
        close_btn_rect = Some(c_rect);
    }

    // Row 1 inside box: Title (its text is also the only drag handle for reordering).
    let mut title_drag_rect = None;
    let mut title_w = inner.width.saturating_sub(right_btns_w) as usize;
    let mut title_x = inner.x;
    // Open notifications about this task: `!` (a decision) or `●` (infos only).
    let marker = view
        .groups
        .get(view.active_group_idx)
        .and_then(|g| g.task_open_kind(&task.id))
        .filter(|_| view.prefs.notifications_enabled);
    if let Some(kind) = marker.filter(|_| title_w > 4) {
        let glyph = if kind == NotificationKind::Decision { "! " } else { "● " };
        frame.render_widget(
            Paragraph::new(Span::styled(
                glyph,
                Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD),
            )),
            Rect { x: title_x, y: inner.y, width: 2, height: 1 },
        );
        title_x += 2;
        title_w -= 2;
    }
    if title_w > 0 {
        let raw_title = format!("{role_prefix}{} · {}", short_task_id(&task.id), task.title);
        let title_rect = Rect {
            x: title_x,
            y: inner.y,
            width: title_w as u16,
            height: 1,
        };
        let shown = truncate_str(&raw_title, title_w);
        title_drag_rect = Some(Rect {
            width: (display_width(&shown) as u16).clamp(1, title_rect.width),
            ..title_rect
        });
        frame.render_widget(
            Paragraph::new(Span::styled(
                shown,
                Style::default()
                    .fg(if is_selected { Color::White } else { Color::Reset })
                    .add_modifier(Modifier::BOLD),
            )),
            title_rect,
        );
    }

    if inner.height == 1 {
        return CardButtons {
            pin: pin_btn_rect,
            close: close_btn_rect,
            title: title_drag_rect,
        };
    }

    let body_rect = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: inner.height - 1,
    };

    if body_rect.height >= 2 {
        // Row 2 inside box: task directory path (+ optional worktree tag), full width.
        let mut spans = Vec::new();
        let mut used = 0usize;
        if let Some(ref wt) = task.worktree_name {
            let wt_badge = format!("⎇ {wt} ");
            used += display_width(&wt_badge);
            spans.push(Span::styled(
                wt_badge,
                Style::default().fg(th().preview_dim),
            ));
        }
        let dir_budget = (inner.width as usize).saturating_sub(used);
        spans.push(Span::styled(
            format_directory_for_card(&task.cwd, dir_budget),
            Style::default().fg(th().muted),
        ));
        let mut lines = vec![Line::from(spans)];

        // Row 3 inside box: Status + agent label (status only for a plain shell task).
        let mut status_spans = vec![Span::styled(
            status_tag,
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        )];
        if let Some(agent) = card_agent_suffix(
            task,
            (inner.width as usize).saturating_sub(display_width(status_tag)),
        ) {
            status_spans.push(Span::styled(agent, Style::default().fg(th().accent)));
        }
        lines.push(Line::from(status_spans));

        // Row 4 inside box: the latest command / activity summary (blank when there is none,
        // so the card keeps its height).
        if body_rect.height >= 3 {
            let summary = match &task.restored {
                Some(note) if task.status != TaskStatus::Running => note.detail.as_str(),
                _ => task.summary.as_str(),
            };
            lines.push(Line::from(Span::styled(
                truncate_str(summary, inner.width as usize),
                Style::default().fg(Color::Gray),
            )));
        }

        frame.render_widget(Paragraph::new(lines), body_rect);
    } else {
        // Compact 2-line fallback when terminal height is tight: Status + Directory Path
        let prefix_w = display_width(status_tag) + 1;
        let dir_budget = (inner.width as usize).saturating_sub(prefix_w);
        let compact_line = Line::from(vec![
            Span::styled(
                status_tag,
                Style::default()
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                format_directory_for_card(&task.cwd, dir_budget),
                Style::default().fg(th().muted),
            ),
        ]);
        frame.render_widget(Paragraph::new(vec![compact_line]), body_rect);
    }

    CardButtons {
        pin: pin_btn_rect,
        close: close_btn_rect,
        title: title_drag_rect,
    }
}

fn render_lower_sessions(
    frame: &mut Frame,
    area: Rect,
    group: &WorkGroupInfo,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    hit.lower_zone_rect = area;

    struct DisplayCol {
        panes: Vec<agstew_proto::PaneSlot>,
        is_preview: bool,
        weight: u16,
    }

    let mut display_cols: Vec<DisplayCol> = group
        .session_columns
        .iter()
        .map(|c| DisplayCol {
            panes: c.panes.clone(),
            is_preview: false,
            weight: c.weight,
        })
        .collect();

    if let Some(ref preview_tid) = group.preview_task_id {
        let already_pinned = group
            .session_columns
            .iter()
            .any(|c| c.panes.iter().any(|p| &p.task_id == preview_tid));
        if !already_pinned && group.tasks.iter().any(|t| &t.id == preview_tid) {
            display_cols.push(DisplayCol {
                panes: vec![agstew_proto::PaneSlot::new(preview_tid.clone())],
                is_preview: true,
                weight: group.preview_weight,
            });
        }
    }

    // One page at a time: the active page's pinned columns (global indices) + the preview column.
    let n_pages = group
        .session_columns
        .iter()
        .map(|c| c.page as usize + 1)
        .max()
        .unwrap_or(0);
    // `active_page == n_pages` is a fresh empty page (from Layout → New page); pinning or
    // dropping a session there creates it for real.
    let active_page = view.session_page.min(n_pages);
    let visible: Vec<usize> = (0..display_cols.len())
        .filter(|&i| {
            group
                .session_columns
                .get(i)
                .is_none_or(|c| c.page as usize == active_page)
        })
        .collect();
    let total_cols = visible.len();
    hit.session_page_count = n_pages.max(1);
    hit.session_active_page = active_page;

    let zone_border_style = if matches!(view.drop_preview, Some(DropPreview::Session { .. })) {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default().fg(th().muted)
    };

    let outer = Block::default()
        .borders(Borders::ALL)
        .border_style(zone_border_style);
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    let tab_pages = if n_pages > 0 && active_page == n_pages {
        n_pages + 1
    } else {
        n_pages
    };
    render_sessions_title(frame, area, tab_pages, active_page, view, hit);

    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if total_cols == 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                if n_pages > 0 && active_page == n_pages {
                    " New empty page: press Ctrl-b p on a task card to pin it here, or drag a session onto this page."
                } else {
                    " Click a task card above to preview its session, or press Ctrl-b p to pin it."
                },
                Style::default().fg(th().muted),
            )),
            inner,
        );
        return;
    }

    let task_map: HashMap<&str, &TaskInfo> =
        group.tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    let col_weights: Vec<u32> = visible.iter().map(|&c| display_cols[c].weight.max(1) as u32).collect();
    let col_constraints: Vec<Constraint> = distribute(&col_weights, inner.width, SESSION_MIN_BOX_WIDTH)
        .into_iter()
        .map(Constraint::Length)
        .collect();
    let col_rects = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(col_constraints)
        .split(inner);

    // Draggable borders between adjacent columns, full height (titles, not borders, move panes).
    for (vis_idx, pair) in col_rects.windows(2).enumerate() {
        let (left, right) = (visible[vis_idx], visible[vis_idx + 1]);
        let (a, b) = (pair[0], pair[1]);
        if a.height > 1 {
            hit.resize_handles.push(ResizeHandle {
                kind: ResizeKind::Columns { left, right },
                rect: Rect {
                    x: a.x + a.width.saturating_sub(1),
                    y: a.y,
                    width: 2,
                    height: a.height,
                },
                first: a,
                second: b,
            });
        }
    }

    for (vis_idx, col_rect) in col_rects.iter().enumerate() {
        let c_idx = visible[vis_idx];
        let Some(col) = display_cols.get(c_idx) else {
            continue;
        };
        hit.session_col_rects.push((c_idx, *col_rect));
        if col.panes.is_empty() {
            continue;
        }

        let pane_weights: Vec<u32> = col.panes.iter().map(|p| p.weight.max(1) as u32).collect();
        let pane_constraints: Vec<Constraint> =
            distribute(&pane_weights, col_rect.height, SESSION_MIN_BOX_HEIGHT)
                .into_iter()
                .map(Constraint::Length)
                .collect();
        let pane_rects = Layout::default()
            .direction(Direction::Vertical)
            .constraints(pane_constraints)
            .split(*col_rect);

        // Draggable border between vertically split panes: the upper pane's bottom border row.
        if !col.is_preview {
            for (p_idx, pair) in pane_rects.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                if a.height == 0 || a.width < 3 {
                    continue;
                }
                hit.resize_handles.push(ResizeHandle {
                    kind: ResizeKind::Panes {
                        col: c_idx,
                        upper: p_idx,
                    },
                    rect: Rect {
                        x: a.x + 1,
                        y: a.y + a.height - 1,
                        width: a.width - 2,
                        height: 1,
                    },
                    first: a,
                    second: b,
                });
            }
        }

        let is_split_col = col.panes.len() > 1;
        for (p_idx, slot) in col.panes.iter().enumerate() {
            let pane_rect = pane_rects[p_idx];
            let is_focused_pane = view.focused_pane_task_id == Some(slot.task_id.as_str());
            let is_live_input = is_focused_pane && view.mode == InputMode::TerminalFocus;
            let screen = view.screens.get(&slot.task_id);
            let scrollback = screen.map(|s| s.scrollback_offset).unwrap_or(0);

            let is_steward = task_map
                .get(slot.task_id.as_str())
                .is_some_and(|t| t.role == TaskRole::Steward);
            let badge = session_badge(col.is_preview, is_steward);
            let title_str = if let Some(t) = task_map.get(slot.task_id.as_str()) {
                let split_suffix = if is_split_col {
                    format!(" [{}/{}]", p_idx + 1, col.panes.len())
                } else {
                    String::new()
                };
                let scroll_suffix = if scrollback > 0 {
                    format!(" [↑{scrollback}]")
                } else {
                    String::new()
                };
                format!(
                    " {badge} {} · {}{}{} ",
                    short_task_id(&t.id),
                    t.title,
                    split_suffix,
                    scroll_suffix
                )
            } else {
                format!(" {badge} {} ", short_task_id(&slot.task_id))
            };

            let border_style = if scrollback > 0 && is_focused_pane {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else if is_live_input {
                Style::default()
                    .fg(Color::LightGreen)
                    .add_modifier(Modifier::BOLD)
            } else if col.is_preview {
                if is_focused_pane {
                    Style::default()
                        .fg(th().preview)
                        .add_modifier(Modifier::ITALIC)
                } else {
                    Style::default().fg(th().preview_dim)
                }
            } else if is_steward {
                // Main gets its own accent (the theme accent's complement) so it stands apart
                // from worker panes; bold when focused.
                let st = Style::default().fg(steward_accent());
                if is_focused_pane {
                    st.add_modifier(Modifier::BOLD)
                } else {
                    st
                }
            } else if is_focused_pane {
                Style::default().fg(th().accent_soft)
            } else {
                Style::default().fg(th().muted)
            };

            // Header buttons (quiet text, no brackets): preview → Pin + ✕ (close preview);
            // pinned → Unpin + ✕ (close task, with confirmation).
            let pin_lbl = if col.is_preview { " Pin " } else { " Unpin " };
            let cls_lbl = " ✕ ";
            let pw = display_width(pin_lbl) as u16;
            let cw = display_width(cls_lbl) as u16;
            let show_btns = pane_rect.width >= pw + cw + 16;
            let right_controls_w: u16 = if show_btns { pw + cw + 2 } else { 0 };
            let title_max_w = pane_rect
                .width
                .saturating_sub(2 + right_controls_w) as usize;

            let shown_title = truncate_str(&title_str, title_max_w);
            let title_cols = display_width(&shown_title) as u16;
            let pane_block = Block::default()
                .borders(Borders::ALL)
                .border_style(border_style)
                .title(Span::styled(shown_title, border_style));
            let pane_inner = pane_block.inner(pane_rect);
            frame.render_widget(pane_block, pane_rect);

            let mut pin_btn_rect = None;
            let mut close_btn_rect = None;
            if show_btns {
                let cx = pane_rect.x + pane_rect.width - 1 - cw;
                let px = cx - 1 - pw;
                let p_rect = Rect {
                    x: px,
                    y: pane_rect.y,
                    width: pw,
                    height: 1,
                };
                let c_rect = Rect {
                    x: cx,
                    y: pane_rect.y,
                    width: cw,
                    height: 1,
                };
                // Low-key neutral text (no fill / accent color) so pane chrome doesn't compete
                // with terminal content.
                let quiet = Style::default().fg(Color::Gray);
                frame.render_widget(Paragraph::new(Span::styled(pin_lbl, quiet)), p_rect);
                frame.render_widget(Paragraph::new(Span::styled(cls_lbl, quiet)), c_rect);
                pin_btn_rect = Some(p_rect);
                close_btn_rect = Some(c_rect);
            }

            hit.panes.push(PaneHitBox {
                task_id: slot.task_id.clone(),
                col_index: c_idx,
                pane_index: p_idx,
                is_preview: col.is_preview,
                outer_rect: pane_rect,
                // Only the title (icon + id + name) moves the pane; the border row around it
                // and the column junctions are left to resizing.
                header_rect: Rect {
                    x: pane_rect.x + 1,
                    y: pane_rect.y,
                    width: title_cols.min(pane_rect.width.saturating_sub(2)),
                    height: 1,
                },
                inner_rect: pane_inner,
                pin_btn_rect,
                close_btn_rect,
            });

            if let Some(scr) = screen {
                let pane_sel = view
                    .selection
                    .filter(|sel| sel.task_id == slot.task_id && sel.is_non_empty());
                if let Some(at) = render_vt100_screen(frame, pane_inner, scr, is_live_input, pane_sel) {
                    hit.cursor = Some(at);
                }
            }
        }
    }
}

/// Session pane header badge: temporary preview → 🔍, steward (home) → 🏠, other pinned → 📌.
fn session_badge(is_preview: bool, is_steward: bool) -> &'static str {
    if is_preview {
        "🔍 Preview"
    } else if is_steward {
        "🏠"
    } else {
        "📌"
    }
}

/// Sessions zone top border: title, clickable page numbers (when >1 page) and the Layout button.
fn render_sessions_title(
    frame: &mut Frame,
    area: Rect,
    n_pages: usize,
    active_page: usize,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    if area.width < 12 {
        return;
    }
    let y = area.y;
    let right = area.x + area.width.saturating_sub(1);
    let mut x = area.x + 1;
    let title = " Sessions ";
    frame.render_widget(
        Paragraph::new(Span::styled(
            title,
            Style::default()
                .fg(th().accent)
                .add_modifier(Modifier::BOLD),
        )),
        Rect { x, y, width: display_width(title) as u16, height: 1 },
    );
    x += display_width(title) as u16 + 1;

    if n_pages > 1 {
        for p in 0..n_pages {
            let label = format!(" {} ", p + 1);
            let w = display_width(&label) as u16;
            if x + w + 1 >= right {
                break;
            }
            let style = if p == active_page {
                Style::default()
                    .fg(Color::Black)
                    .bg(th().accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White).bg(th().button_bg)
            };
            let rect = Rect { x, y, width: w, height: 1 };
            frame.render_widget(Paragraph::new(Span::styled(label, style)), rect);
            hit.session_page_tab_rects.push((p, rect));
            x += w + 1;
        }
    }

    let btn = " ▦ Layout ";
    let bw = display_width(btn) as u16;
    if right > x + bw + 1 {
        let rect = Rect { x: right - bw - 1, y, width: bw, height: 1 };
        let active = matches!(view.modal, Some(PromptModal::PageLayout));
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(th().accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(Color::White)
                .bg(th().button_bg)
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(Span::styled(btn, style)), rect);
        hit.layout_btn_rect = Some(rect);
    }
}

fn render_vt100_screen(
    frame: &mut Frame,
    rect: Rect,
    screen: &ScreenSnapshot,
    show_cursor: bool,
    selection: Option<&PaneSelection>,
) -> Option<Position> {
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    let max_rows = (rect.height as usize).min(screen.lines.len());
    let mut lines = Vec::with_capacity(max_rows);

    for (r_idx, row_runs) in screen.lines.iter().take(max_rows).enumerate() {
        let r_u16 = r_idx as u16;
        let mut spans = Vec::new();
        let mut used_width = 0u16;

        if let Some(sel) = selection {
            // Cell-level highlight pass when text selection is active on this pane
            let mut cur_col = 0u16;
            for run in row_runs {
                if used_width >= rect.width {
                    break;
                }
                let base_style = run_to_style(run);
                for ch in run.text.chars() {
                    let cw = char_display_width(ch);
                    if used_width + cw > rect.width {
                        break;
                    }
                    let st = if sel.contains_cell(r_u16, cur_col) {
                        Style::default()
                            .fg(Color::Black)
                            .bg(th().accent_soft)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        base_style
                    };
                    spans.push(Span::styled(ch.to_string(), st));
                    used_width += cw;
                    cur_col += cw;
                }
            }
        } else {
            for run in row_runs {
                if used_width >= rect.width {
                    break;
                }
                let style = run_to_style(run);
                let remain = (rect.width - used_width) as usize;
                let clipped = clip_str(&run.text, remain);
                used_width = used_width.saturating_add(run.width.min(remain as u16));
                spans.push(Span::styled(clipped, style));
            }
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), rect);

    if show_cursor
        && screen.scrollback_offset == 0
        && !screen.hide_cursor
        && screen.cursor_row < rect.height
        && screen.cursor_col < rect.width
    {
        let at = Position { x: rect.x + screen.cursor_col, y: rect.y + screen.cursor_row };
        frame.set_cursor_position(at);
        return Some(at);
    }
    None
}

fn run_to_style(run: &agstew_proto::ScreenRun) -> Style {
    let mut style = Style::default()
        .fg(map_term_color(run.fg))
        .bg(map_term_color(run.bg));
    if run.flags & CELL_BOLD != 0 {
        style = style.add_modifier(Modifier::BOLD);
    }
    if run.flags & CELL_ITALIC != 0 {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if run.flags & CELL_UNDERLINE != 0 {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if run.flags & CELL_INVERSE != 0 {
        style = style.add_modifier(Modifier::REVERSED);
    }
    style
}

fn render_drop_indicator(frame: &mut Frame, ind: DropIndicator) {
    let area = frame.area();
    let r = ind.rect.intersection(area);
    let style = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let symbol = if ind.vertical { "┃" } else { "━" };
    let buf = frame.buffer_mut();
    for yy in r.y..r.y.saturating_add(r.height) {
        for xx in r.x..r.x.saturating_add(r.width) {
            if let Some(cell) = buf.cell_mut((xx, yy)) {
                cell.set_symbol(symbol).set_style(style);
            }
        }
    }
}

fn render_status_bar(
    frame: &mut Frame,
    area: Rect,
    active_group: Option<&WorkGroupInfo>,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    if let Some(preview) = view.drop_preview {
        let text = match preview {
            DropPreview::Card { label, .. } | DropPreview::Session { label, .. } => {
                format!(" DROP · {label} ")
            }
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                text,
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )),
            area,
        );
        return;
    }

    let (mode_badge, mode_style, right_hint) = match view.mode {
        InputMode::Normal => (
            " NORMAL ",
            Style::default()
                .fg(Color::Black)
                .bg(th().accent)
                .add_modifier(Modifier::BOLD),
            "Ctrl-b q Detach ",
        ),
        InputMode::TerminalFocus => (
            " TERMINAL ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::LightGreen)
                .add_modifier(Modifier::BOLD),
            "Ctrl-\\ Normal ",
        ),
    };

    // Bottom-right clickable buttons (filled background so they read as buttons).
    let buttons = render_status_buttons(frame, area, view, hit);
    let right_w = display_width(right_hint) as u16;
    let (detail, detail_style) = match (view.status_notice, active_group) {
        (Some(notice), _) => (
            StatusDetail::Notice(notice),
            Style::default().fg(Color::Yellow),
        ),
        (None, Some(g)) => (
            StatusDetail::Path(&g.root_dir),
            Style::default().fg(th().muted),
        ),
        (None, None) => (StatusDetail::Notice(""), Style::default()),
    };
    let (detail_text, show_hint) = status_bar_left(
        display_width(mode_badge),
        detail,
        right_w as usize,
        buttons.saturating_sub(area.x) as usize,
    );
    let hint_x = buttons.saturating_sub(right_w + 1).max(area.x);
    let left_w = if show_hint {
        hint_x.saturating_sub(area.x)
    } else {
        buttons.saturating_sub(area.x)
    };

    let mut left_spans = vec![Span::styled(mode_badge, mode_style)];
    if !detail_text.is_empty() {
        left_spans.push(Span::styled(format!("  {detail_text}"), detail_style));
    }

    if left_w > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(left_spans)),
            Rect {
                x: area.x,
                y: area.y,
                width: left_w,
                height: 1,
            },
        );
    }
    if show_hint {
        frame.render_widget(
            Paragraph::new(Span::styled(right_hint, Style::default().fg(th().muted))),
            Rect {
                x: hint_x,
                y: area.y,
                width: right_w,
                height: 1,
            },
        );
    }
}

/// What follows the mode badge in the status bar.
#[derive(Clone, Copy)]
enum StatusDetail<'a> {
    /// The group directory: abbreviated with `~` and cut from the left (`…/parent/dir`), so the
    /// leaf directory stays visible.
    Path(&'a str),
    /// A status message: cut at the end.
    Notice(&'a str),
}

/// Fewest columns the detail gets before the hint is dropped to make room for it.
const STATUS_DETAIL_MIN: usize = 12;

/// Lay out the status bar left of the buttons (`avail` columns): the badge, then two spaces and
/// the detail, then at least one space and the right hint (`hint_w` columns, drawn one column
/// left of the buttons). Priority when narrow: the badge, then the detail (truncated with `…`,
/// keeping at least [`STATUS_DETAIL_MIN`] columns), then the hint. Returns the detail text to
/// draw (possibly empty) and whether the hint is shown. Widths are display columns, so wide
/// glyphs (CJK, emoji) never overlap the hint.
fn status_bar_left(
    badge_w: usize,
    detail: StatusDetail<'_>,
    hint_w: usize,
    avail: usize,
) -> (String, bool) {
    let raw = match detail {
        StatusDetail::Path(p) | StatusDetail::Notice(p) => p,
    };
    let fit = |cols: usize| match detail {
        StatusDetail::Path(p) => format_directory_for_card(p, cols),
        StatusDetail::Notice(n) => truncate_str(n, cols),
    };
    // Columns left for the detail text (after the badge and its two-space gap), given the hint
    // takes `hint_cols` (its own width plus the gap before it and the column before the buttons).
    let room = |hint_cols: usize| avail.saturating_sub(badge_w + 2 + hint_cols);
    let with_hint = hint_w + 2;
    let hint_fits = avail >= badge_w + with_hint;
    if raw.is_empty() {
        return (String::new(), hint_fits);
    }
    let full = fit(usize::MAX);
    if hint_fits && display_width(&full) <= room(with_hint) {
        return (full, true);
    }
    if hint_fits && room(with_hint) >= STATUS_DETAIL_MIN {
        return (fit(room(with_hint)), true);
    }
    // Drop the hint (keeping one column before the buttons); keep the detail only if something
    // readable fits.
    let r = room(1);
    if r >= 4 {
        (fit(r), false)
    } else {
        (String::new(), false)
    }
}

/// Draw the `Shortcuts` / `Settings` buttons right-aligned in the status bar, record their hit
/// rects, and return the x where the buttons start.
fn render_status_buttons(
    frame: &mut Frame,
    area: Rect,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) -> u16 {
    let buttons = [
        (" ? Shortcuts ", matches!(view.modal, Some(PromptModal::Keybindings))),
        (" ⚙ Settings ", matches!(view.modal, Some(PromptModal::Settings { .. }))),
    ];
    let total: u16 = buttons
        .iter()
        .map(|(l, _)| display_width(l) as u16 + 1)
        .sum();
    if area.width < total + 20 {
        return area.x + area.width;
    }
    let mut x = area.x + area.width - total;
    let start = x;
    for (idx, (label, active)) in buttons.iter().enumerate() {
        let w = display_width(label) as u16;
        let rect = Rect {
            x,
            y: area.y,
            width: w,
            height: 1,
        };
        let style = if *active {
            Style::default()
                .fg(Color::Black)
                .bg(th().accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(Color::White)
                .bg(th().button_bg)
                .add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(Span::styled(*label, style)), rect);
        if idx == 0 {
            hit.keybindings_btn_rect = Some(rect);
        } else {
            hit.settings_btn_rect = Some(rect);
        }
        x += w + 1;
    }
    start
}

fn surface_style() -> Style {
    Style::default().bg(th().surface_bg).fg(th().surface_fg)
}

/// Make `popup` read as a floating layer: optionally dim everything behind it, draw a one-cell
/// drop shadow (right + bottom), and clear the popup to the surface background.
fn paint_floating_surface(frame: &mut Frame, area: Rect, popup: Rect, dim_backdrop: bool) {
    let buf = frame.buffer_mut();
    if dim_backdrop {
        for yy in area.y..area.y + area.height {
            for xx in area.x..area.x + area.width {
                if rect_contains(popup, xx, yy) {
                    continue;
                }
                if let Some(cell) = buf.cell_mut((xx, yy)) {
                    // Drop backgrounds too (tabs, badges) so the whole backdrop recedes.
                    cell.set_style(
                        Style::default()
                            .fg(th().muted)
                            .bg(Color::Reset)
                            .add_modifier(Modifier::DIM),
                    );
                }
            }
        }
    }
    let shadow = Style::default().bg(Color::Black).fg(th().muted);
    let right_x = popup.x + popup.width;
    let bottom_y = popup.y + popup.height;
    if right_x < area.x + area.width {
        for yy in popup.y + 1..=bottom_y.min(area.y + area.height - 1) {
            if let Some(cell) = buf.cell_mut((right_x, yy)) {
                cell.set_style(shadow);
            }
        }
    }
    if bottom_y < area.y + area.height {
        for xx in popup.x + 1..=right_x.min(area.x + area.width - 1) {
            if let Some(cell) = buf.cell_mut((xx, bottom_y)) {
                cell.set_style(shadow);
            }
        }
    }
    frame.render_widget(Clear, popup);
    frame.render_widget(Block::default().style(surface_style()), popup);
}

fn render_context_menu(
    frame: &mut Frame,
    area: Rect,
    menu: &ContextMenu,
    hit: &mut HitMap,
) {
    if menu.items.is_empty() {
        return;
    }
    let max_item_len = menu
        .items
        .iter()
        .map(|it| it.label.chars().count())
        .max()
        .unwrap_or(16)
        .max(menu.title.chars().count() + 2);
    let menu_w = ((max_item_len + 6) as u16).min(area.width.saturating_sub(2)).max(18);
    let menu_h = ((menu.items.len() + 2) as u16).min(area.height.saturating_sub(2)).max(3);

    let x = menu
        .anchor_x
        .min(area.x + area.width.saturating_sub(menu_w));
    let y = menu
        .anchor_y
        .min(area.y + area.height.saturating_sub(menu_h));

    let rect = Rect {
        x,
        y,
        width: menu_w,
        height: menu_h,
    };
    hit.context_menu_rect = Some(rect);
    paint_floating_surface(frame, area, rect, false);

    let block = Block::default()
        .borders(Borders::ALL)
        .style(surface_style())
        .border_style(Style::default().fg(th().accent).bg(th().surface_bg))
        .title(Span::styled(
            format!(" {} ", menu.title),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let visible_count = (inner.height as usize).min(menu.items.len());
    let mut lines = Vec::with_capacity(visible_count);
    for (idx, item) in menu.items.iter().take(visible_count).enumerate() {
        let active = idx == menu.selected;
        let prefix = if active { " ▸ " } else { "   " };
        let padded = format!(
            "{prefix}{:<width$}",
            truncate_str(&item.label, inner.width.saturating_sub(3) as usize),
            width = inner.width.saturating_sub(3) as usize
        );
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(th().accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th().surface_fg)
        };
        lines.push(Line::from(Span::styled(padded, style)));
        hit.context_item_rects.push((
            idx,
            Rect {
                x: inner.x,
                y: inner.y + idx as u16,
                width: inner.width,
                height: 1,
            },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Content of the Shortcuts popup (`^B` = the `Ctrl-b` prefix). Rows stay under ~72 columns.
fn keybindings_lines() -> Vec<Line<'static>> {
    let head = |t: &'static str| {
        Line::from(Span::styled(
            t,
            Style::default()
                .fg(th().accent)
                .add_modifier(Modifier::BOLD),
        ))
    };
    let row = |keys: &'static str, what: &'static str| Line::from(format!("  {keys:<22}{what}"));
    vec![
        Line::from(Span::styled(
            "^B = press Ctrl-b, then the key (works in terminal mode too)",
            Style::default().fg(Color::Yellow),
        )),
        Line::from(""),
        head("WorkGroups"),
        row("Tab / S-Tab / 1-9", "Switch WorkGroup"),
        row("^B g / ^B G", "New / Rename WorkGroup"),
        row("? / S  (F1 / F2)", "Shortcuts / Settings"),
        row("m (F3) or click 🔔", "Notifications (● info, !N decisions; o inside: on/off)"),
        row("^B q  or  click ⎋", "Detach (sessions keep running)"),
        Line::from(""),
        head("Task cards"),
        row("h j k l / Arrows", "Select card"),
        row(", / .", "Scroll card rows"),
        row("^B c  or  click +", "New task"),
        row("^B r / ^B p / ^B x", "Rename / Pin-Unpin / Close"),
        row("^B H L / ^B K J", "Move card by one slot / one row"),
        row("Click / Right-click", "Preview or focus / Menu"),
        row("Drag card", "Reorder, or drop into Sessions"),
        Line::from(""),
        head("Sessions"),
        row("Enter / i / Click", "Type into terminal (Ctrl-\\ exits)"),
        row("[ ] / click 1 2 3", "Previous / next session page"),
        row("w  or  ▦ Layout", "Page layout: drag sessions across pages"),
        row("{ }", "Cycle focused pane"),
        row("^B s / ^B u", "Split into column / Unsplit"),
        row("^B < / ^B >", "Move column left / right"),
        row("Wheel / PgUp / PgDn", "Scroll history (Shift+Wheel, End)"),
        row("Drag title bar", "Move / split pane"),
        row("Drag border", "Resize columns / split panes"),
        row("Drag in terminal", "Select text (auto-copies)"),
        row("Cmd+C / C-S-c", "Copy selection (or Right-click)"),
        Line::from(""),
        head("Pictures (plugins, agstew show)"),
        row("Click a picture", "Open it large (drag in it still selects text)"),
        row("Wheel / + - / 0", "Zoom around the pointer / fit again"),
        row("Drag / Arrows", "Pan the zoomed picture"),
        row("b  or  click a button", "Background: transparent / white / black"),
        row("Esc / q / click ✕ or outside", "Close the picture"),
        Line::from(""),
        Line::from(Span::styled(
            "Esc, ? or Enter to close",
            Style::default().fg(th().muted),
        )),
    ]
}

/// "3m ago"-style age of a millisecond timestamp.
pub fn format_age(at_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let s = now.saturating_sub(at_ms) / 1000;
    match s {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

/// The center's key hint; `o` names what it does now (turn notifications off, or on).
fn notif_hint(handled_tab: bool, notifications: bool) -> String {
    let o = if notifications { "o turn off" } else { "o turn on" };
    if handled_tab {
        format!(" ↑↓ select · Enter go to task · u reopen · Tab Open · {o} · Esc")
    } else {
        format!(" ↑↓ select · Enter go to task · Space handled · a all infos handled · Tab Handled · {o} · Esc")
    }
}

/// Notification center: Open / Handled tabs, the list grouped by WorkGroup, and the selected
/// notification's full text below it.
fn render_notifications(
    frame: &mut Frame,
    area: Rect,
    panel: &NotifPanel,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    let popup_w = 104.min(area.width.saturating_sub(4));
    let popup_h = 32.min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_w) / 2,
        y: area.y + area.height.saturating_sub(popup_h) / 2,
        width: popup_w,
        height: popup_h,
    };
    paint_floating_surface(frame, area, popup, true);
    hit.notif_popup_rect = Some(popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .style(surface_style())
        .border_style(Style::default().fg(th().accent).bg(th().surface_bg))
        .title(Span::styled(
            " Notifications ",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 8 || inner.width < 30 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_str("Window too small · Esc", inner.width as usize),
                Style::default().fg(th().muted),
            )),
            inner,
        );
        return;
    }

    // Row 0: the two pages.
    let open_count: usize = view.groups.iter().map(|g| g.open_infos() + g.open_decisions()).sum();
    let mut x = inner.x + 1;
    for (handled, label) in [(false, format!(" Open ({open_count}) ")), (true, " Handled ".to_string())] {
        let w = display_width(&label) as u16;
        let style = if panel.handled_tab == handled {
            Style::default().fg(Color::Black).bg(th().accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th().surface_fg).bg(th().button_bg)
        };
        let r = Rect { x, y: inner.y, width: w, height: 1 };
        frame.render_widget(Paragraph::new(Span::styled(label, style)), r);
        hit.notif_tab_rects.push((handled, r));
        x += w + 1;
    }
    // Right of the pages: the on/off switch (a click flips it, like `o`).
    let notifications = view.prefs.notifications_enabled;
    let switch = if notifications { " 🔔 On " } else { " 🔕 Off " };
    let sw = display_width(switch) as u16;
    if inner.x + inner.width > x + sw + 1 {
        let r = Rect { x: inner.x + inner.width - sw - 1, y: inner.y, width: sw, height: 1 };
        let style = if notifications {
            Style::default().fg(th().surface_fg).bg(th().button_bg)
        } else {
            Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD)
        };
        frame.render_widget(Paragraph::new(Span::styled(switch, style)), r);
        hit.notif_switch_rect = Some(r);
    }
    if !notifications {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate_str(
                    " Notifications are off: nothing new is raised and no markers show. o turns them on.",
                    inner.width as usize,
                ),
                Style::default().fg(Color::Yellow),
            )),
            Rect { y: inner.y + 1, height: 1, ..inner },
        );
    }

    let footer = Rect { y: inner.y + inner.height - 1, height: 1, ..inner };
    frame.render_widget(
        Paragraph::new(Span::styled(
            truncate_str(&notif_hint(panel.handled_tab, notifications), inner.width as usize),
            Style::default().fg(th().muted),
        )),
        footer,
    );

    let body_h = inner.height.saturating_sub(4); // tabs, gap, separator, footer
    let list_h = (body_h * 2 / 5).max(3).min(body_h.saturating_sub(3));
    let list = Rect { x: inner.x, y: inner.y + 2, width: inner.width, height: list_h };
    let sep_y = list.y + list.height;
    let detail = Rect {
        x: inner.x + 1,
        y: sep_y + 1,
        width: inner.width.saturating_sub(2),
        height: (inner.y + inner.height - 1).saturating_sub(sep_y + 1),
    };
    hit.notif_list_rect = Some(list);
    hit.notif_detail_rect = Some(detail);
    frame.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(th().muted),
        )),
        Rect { y: sep_y, height: 1, ..inner },
    );

    if panel.items.is_empty() {
        let msg = if panel.handled_tab {
            "  Nothing handled yet."
        } else {
            "  No open notifications."
        };
        frame.render_widget(
            Paragraph::new(Span::styled(msg, Style::default().fg(th().muted))),
            list,
        );
        return;
    }

    // Rows: a header per WorkGroup, then its notifications.
    enum Row<'a> {
        Group(String),
        Item(&'a Notification),
    }
    let mut rows: Vec<Row> = Vec::new();
    let mut last_group: Option<&str> = None;
    for n in &panel.items {
        if last_group != Some(n.group_id.as_str()) {
            let name = view
                .groups
                .iter()
                .position(|g| g.id == n.group_id)
                .map(|i| format!("{}:{}", i + 1, view.groups[i].name))
                .unwrap_or_else(|| n.group_id.clone());
            rows.push(Row::Group(name));
            last_group = Some(n.group_id.as_str());
        }
        rows.push(Row::Item(n));
    }
    let sel_row = rows
        .iter()
        .position(|r| matches!(r, Row::Item(n) if Some(n.id) == panel.selected_id))
        .unwrap_or(0);
    let visible = list.height as usize;
    let offset = (sel_row + 1).saturating_sub(visible);
    let w = list.width as usize;
    for (i, row) in rows.iter().enumerate().skip(offset).take(visible) {
        let r = Rect { x: list.x, y: list.y + (i - offset) as u16, width: list.width, height: 1 };
        match row {
            Row::Group(name) => {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        truncate_str(&format!(" {name}"), w),
                        Style::default().fg(th().accent).add_modifier(Modifier::BOLD),
                    )),
                    r,
                );
            }
            Row::Item(n) => {
                let selected = Some(n.id) == panel.selected_id;
                let (glyph, kind_style) = match (n.is_open(), n.kind) {
                    (true, NotificationKind::Decision) => ("!", Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD)),
                    (true, NotificationKind::Info) => ("●", Style::default().fg(Color::LightRed)),
                    (false, _) => ("✓", Style::default().fg(th().muted)),
                };
                let right = if panel.handled_tab {
                    let by = n.handled_by.map(|b| b.as_str()).unwrap_or("-");
                    format!(" {by} · {} ", n.handled_at_ms.map(format_age).unwrap_or_default())
                } else {
                    format!(" {} ", format_age(n.created_at_ms))
                };
                let left = format!(
                    "{} {:<8} {} · ",
                    if selected { "▸" } else { " " },
                    n.kind.as_str(),
                    short_task_id(&n.task_id)
                );
                let title_w = w.saturating_sub(display_width(&left) + 2 + display_width(&right));
                let title = truncate_str(&n.title, title_w);
                let pad = w.saturating_sub(display_width(&left) + 2 + display_width(&title) + display_width(&right));
                let base = if selected {
                    Style::default().fg(Color::Black).bg(th().accent)
                } else if !n.is_open() && !panel.handled_tab {
                    Style::default().fg(th().muted).add_modifier(Modifier::DIM)
                } else {
                    Style::default().fg(th().surface_fg)
                };
                let line = Line::from(vec![
                    Span::styled(left, base),
                    Span::styled(format!("{glyph} "), if selected { base.add_modifier(Modifier::BOLD) } else { kind_style }),
                    Span::styled(title, base.add_modifier(if n.is_open() { Modifier::BOLD } else { Modifier::empty() })),
                    Span::styled(" ".repeat(pad), base),
                    Span::styled(right, if selected { base } else { Style::default().fg(th().muted) }),
                ]);
                frame.render_widget(Paragraph::new(line), r);
                hit.notif_row_rects.push((n.id, r));
            }
        }
    }

    // Detail of the selected notification.
    let Some(n) = panel.selected() else {
        return;
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", n.kind.as_str().to_uppercase()),
            Style::default().fg(if n.kind == NotificationKind::Decision { Color::LightRed } else { th().accent }).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "#{} · {} · {} · {} · {}",
                n.id,
                n.task_id,
                if n.task_title.is_empty() { "-" } else { n.task_title.as_str() },
                n.source.as_str().replace('_', " "),
                format_age(n.created_at_ms)
            ),
            Style::default().fg(th().muted),
        ),
    ])];
    if let Some(by) = n.handled_by {
        let mut s = format!(
            "Handled by {} {}",
            by.as_str(),
            n.handled_at_ms.map(format_age).unwrap_or_default()
        );
        if let Some(r) = &n.handled_reason {
            s.push_str(&format!(" — {r}"));
        }
        lines.push(Line::from(Span::styled(s, Style::default().fg(Color::Green))));
    }
    lines.push(Line::from(Span::styled(
        n.title.clone(),
        Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));
    let body = if n.body.trim().is_empty() { "(no details)" } else { n.body.as_str() };
    for l in body.lines() {
        lines.push(Line::from(Span::styled(l.to_string(), Style::default().fg(th().surface_fg))));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((panel.detail_scroll, 0)),
        detail,
    );
}

/// Page layout popup: one box per session page (sessions drawn to scale as mini boxes with
/// their id and title), plus a dashed box on the right for creating a new page.
fn render_page_layout(
    frame: &mut Frame,
    area: Rect,
    group: Option<&WorkGroupInfo>,
    view: &RenderView<'_>,
    hit: &mut HitMap,
) {
    // Compact popup: fixed-size page boxes (shrunk only if they don't fit) + the "new page" box.
    const PAGE_W: u16 = 30;
    const PAGE_H: u16 = 12;
    const ADD_W: u16 = 12;
    const GAP: u16 = 2;
    const HINT: &str = " Drag to rearrange · drop/click ┄ = new page · click a page to open · Esc";
    let n_boxes = group
        .map(|g| {
            g.session_columns
                .iter()
                .map(|c| c.page as usize + 1)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
        .max(1) as u16;
    let max_inner_w = area.width.saturating_sub(6);
    let fit_page_w = (max_inner_w.saturating_sub(ADD_W + GAP * n_boxes + 2) / n_boxes).clamp(14, PAGE_W);
    let content_w = n_boxes * (fit_page_w + GAP) + ADD_W + 2;
    let popup_w = (content_w.max(display_width(HINT) as u16 + 1) + 2).min(area.width);
    let popup_h = (PAGE_H + 5).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(popup_w) / 2,
        y: area.y + area.height.saturating_sub(popup_h) / 2,
        width: popup_w,
        height: popup_h,
    };
    paint_floating_surface(frame, area, popup, true);
    hit.layout_popup_rect = Some(popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .style(surface_style())
        .border_style(Style::default().fg(th().accent).bg(th().surface_bg))
        .title(Span::styled(
            " Session Pages ",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 6 || inner.width < 30 {
        return;
    }
    let footer = Rect {
        y: inner.y + inner.height - 1,
        height: 1,
        ..inner
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            HINT,
            Style::default().fg(th().muted),
        )),
        footer,
    );
    let body = Rect {
        x: inner.x + 1,
        y: inner.y + 1,
        width: inner.width.saturating_sub(2),
        height: inner.height.saturating_sub(3),
    };
    let Some(g) = group else {
        return;
    };
    let task_map: HashMap<&str, &TaskInfo> = g.tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let n_pages = g
        .session_columns
        .iter()
        .map(|c| c.page as usize + 1)
        .max()
        .unwrap_or(0)
        .max(1);
    let active_page = view.session_page.min(n_pages - 1);
    let dragging = match view.drag_source {
        Some(DragSource::SessionPane { task_id }) => Some(task_id.as_str()),
        _ => None,
    };

    let add_w = ADD_W;
    let gap = GAP;
    let page_w = fit_page_w;
    for p in 0..n_pages {
        let rect = Rect {
            x: body.x + p as u16 * (page_w + gap),
            y: body.y,
            width: page_w,
            height: body.height,
        };
        let active = p == active_page;
        let page_block = Block::default()
            .borders(Borders::ALL)
            .border_style(if active {
                Style::default()
                    .fg(th().accent)
                    .bg(th().surface_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray).bg(th().surface_bg)
            })
            .title(Span::styled(
                format!(" Page {} ", p + 1),
                Style::default().fg(if active { th().accent } else { Color::Gray }),
            ));
        let page_inner = page_block.inner(rect);
        frame.render_widget(page_block, rect);
        hit.layout_page_rects.push((p, rect));

        let cols: Vec<(usize, &agstew_proto::SessionColumn)> = g
            .session_columns
            .iter()
            .enumerate()
            .filter(|(_, c)| c.page as usize == p)
            .collect();
        if cols.is_empty() || page_inner.width < 4 || page_inner.height < 3 {
            continue;
        }
        let wsum: u32 = cols.iter().map(|(_, c)| c.weight.max(1) as u32).sum();
        let col_rects = Layout::default()
            .direction(Direction::Horizontal)
            .constraints(
                cols.iter()
                    .map(|(_, c)| Constraint::Ratio(c.weight.max(1) as u32, wsum.max(1)))
                    .collect::<Vec<_>>(),
            )
            .split(page_inner);
        for (ci, ((g_idx, col), col_rect)) in cols.iter().zip(col_rects.iter()).enumerate() {
            let psum: u32 = col.panes.iter().map(|p| p.weight.max(1) as u32).sum();
            let pane_rects = Layout::default()
                .direction(Direction::Vertical)
                .constraints(
                    col.panes
                        .iter()
                        .map(|p| Constraint::Ratio(p.weight.max(1) as u32, psum.max(1)))
                        .collect::<Vec<_>>(),
                )
                .split(*col_rect);
            for (k, (slot, r)) in col.panes.iter().zip(pane_rects.iter()).enumerate() {
                let is_drag = dragging == Some(slot.task_id.as_str());
                let mini = Block::default()
                    .borders(Borders::ALL)
                    .style(Style::default().bg(th().button_bg).fg(Color::White))
                    .border_style(Style::default().bg(th().button_bg).fg(if is_drag {
                        Color::Yellow
                    } else {
                        Color::Gray
                    }));
                let mi = mini.inner(*r);
                frame.render_widget(mini, *r);
                let title = task_map
                    .get(slot.task_id.as_str())
                    .map(|t| t.title.as_str())
                    .unwrap_or("");
                let mut lines = vec![Line::from(Span::styled(
                    short_task_id(&slot.task_id).to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ))];
                if mi.height >= 2 {
                    lines.push(Line::from(truncate_str(title, mi.width as usize)));
                } else {
                    lines[0] = Line::from(truncate_str(
                        &format!("{} · {title}", short_task_id(&slot.task_id)),
                        mi.width as usize,
                    ));
                }
                let text_h = lines.len() as u16;
                let text_rect = Rect {
                    y: mi.y + mi.height.saturating_sub(text_h) / 2,
                    height: text_h.min(mi.height),
                    ..mi
                };
                frame.render_widget(
                    Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center),
                    text_rect,
                );
                hit.layout_panes.push(LayoutPaneHit {
                    task_id: slot.task_id.clone(),
                    page: p,
                    col_in_page: ci,
                    col_index: *g_idx,
                    pane_index: k,
                    rect: *r,
                });
            }
        }
    }

    // Dashed "new page" box.
    let add = Rect {
        x: body.x + n_pages as u16 * (page_w + gap),
        y: body.y,
        width: add_w,
        height: body.height,
    };
    if add.width >= 5 && add.height >= 3 {
        let style = Style::default().fg(th().muted).bg(th().surface_bg);
        let buf = frame.buffer_mut();
        for xx in add.x..add.x + add.width {
            for (yy, sym) in [(add.y, "┄"), (add.y + add.height - 1, "┄")] {
                if let Some(c) = buf.cell_mut((xx, yy)) {
                    c.set_symbol(sym).set_style(style);
                }
            }
        }
        for yy in add.y..add.y + add.height {
            for xx in [add.x, add.x + add.width - 1] {
                if let Some(c) = buf.cell_mut((xx, yy)) {
                    c.set_symbol("┆").set_style(style);
                }
            }
        }
        let mid = Rect {
            x: add.x + 1,
            y: add.y + add.height / 2 - 1,
            width: add.width - 2,
            height: 2,
        };
        frame.render_widget(
            Paragraph::new(vec![Line::from("+"), Line::from("New page")])
                .alignment(ratatui::layout::Alignment::Center)
                .style(Style::default().fg(Color::Gray)),
            mid,
        );
        hit.layout_add_page_rect = Some(add);
    }
}

/// `(page, position within that page)` of global session column `col_index`.
pub fn page_position(group: &WorkGroupInfo, col_index: usize) -> (usize, usize) {
    let page = group
        .session_columns
        .get(col_index)
        .map_or(0, |c| c.page as usize);
    let in_page = group.session_columns[..col_index.min(group.session_columns.len())]
        .iter()
        .filter(|c| c.page as usize == page)
        .count();
    (page, in_page)
}

/// Drop target inside the page layout popup for a dragged session.
pub fn compute_layout_drop(
    hit: &HitMap,
    group: &WorkGroupInfo,
    x: u16,
    y: u16,
) -> Option<DropPreview> {
    let page_count = group
        .session_columns
        .iter()
        .map(|c| c.page as usize + 1)
        .max()
        .unwrap_or(0);
    if let Some(add) = hit.layout_add_page_rect {
        if rect_contains(add, x, y) {
            return Some(DropPreview::Session {
                target: SessionMoveTarget::InsertColumnInPage {
                    page: page_count,
                    index: 0,
                },
                label: format!("New page {}", page_count + 1),
                indicator: DropIndicator::vertical(add.x + 1, add.y + 1, add.height.saturating_sub(2)),
            });
        }
    }
    for p in &hit.layout_panes {
        if !rect_contains(p.rect, x, y) {
            continue;
        }
        let r = p.rect;
        let rel_x = x - r.x;
        let edge = (r.width / 4).max(1);
        if rel_x < edge || rel_x >= r.width.saturating_sub(edge) {
            let after = rel_x >= r.width.saturating_sub(edge);
            let index = p.col_in_page + usize::from(after);
            let line_x = if after { r.x + r.width - 1 } else { r.x };
            return Some(DropPreview::Session {
                target: SessionMoveTarget::InsertColumnInPage {
                    page: p.page,
                    index,
                },
                label: format!("Page {} · column {}", p.page + 1, index + 1),
                indicator: DropIndicator::vertical(line_x, r.y, r.height),
            });
        }
        let lower = y >= r.y + r.height / 2;
        let pane_index = p.pane_index + usize::from(lower);
        let line_y = if lower { r.y + r.height - 1 } else { r.y };
        return Some(DropPreview::Session {
            target: SessionMoveTarget::SplitInColumn {
                col_index: p.col_index,
                pane_index,
            },
            label: format!(
                "Page {} · split {} {}",
                p.page + 1,
                if lower { "below" } else { "above" },
                short_task_id(&p.task_id)
            ),
            indicator: DropIndicator::horizontal(r.x, line_y, r.width),
        });
    }
    for &(page, r) in &hit.layout_page_rects {
        if rect_contains(r, x, y) {
            let in_page: Vec<&LayoutPaneHit> =
                hit.layout_panes.iter().filter(|p| p.page == page).collect();
            let index = in_page.iter().map(|p| p.col_in_page + 1).max().unwrap_or(0);
            let line_x = in_page
                .iter()
                .map(|p| p.rect.x + p.rect.width - 1)
                .max()
                .unwrap_or(r.x + 1);
            return Some(DropPreview::Session {
                target: SessionMoveTarget::InsertColumnInPage { page, index },
                label: format!("End of page {}", page + 1),
                indicator: DropIndicator::vertical(line_x, r.y + 1, r.height.saturating_sub(2)),
            });
        }
    }
    None
}

/// `label` followed by a text field, with a reverse-video cursor when `focused`.
fn labeled_input(label: &str, input: &TextInput, focused: bool) -> Line<'static> {
    let mut spans = vec![Span::raw(label.to_string())];
    spans.extend(input.spans(focused));
    Line::from(spans)
}

fn render_modal(
    frame: &mut Frame,
    area: Rect,
    modal: &PromptModal,
    prefs: &UiPreferences,
    hit: &mut HitMap,
) {
    let (popup_w, popup_h) = match modal {
        PromptModal::Keybindings => {
            // Size the popup to its content so nothing wraps or gets clipped.
            let lines = keybindings_lines();
            let w = lines.iter().map(Line::width).max().unwrap_or(40) as u16 + 4;
            let h = lines.len() as u16 + 2;
            (
                w.min(area.width.saturating_sub(4)),
                h.min(area.height.saturating_sub(2)),
            )
        }
        PromptModal::Settings { .. } => (
            74.min(area.width.saturating_sub(4)),
            16.min(area.height.saturating_sub(2)),
        ),
        PromptModal::ConfirmClose { target, .. } => {
            let extra = match target {
                ConfirmCloseTarget::Task {
                    worktree: Some(wt), ..
                } if wt.work.is_some() && !wt.shared => 2,
                ConfirmCloseTarget::Task {
                    worktree: Some(_), ..
                } => 1,
                _ => 0,
            };
            (
                (if extra > 0 { 78 } else { 58 }).min(area.width.saturating_sub(4)),
                (8 + extra).min(area.height.saturating_sub(2)),
            )
        }
        PromptModal::SpawnTask { .. } => (
            76.min(area.width.saturating_sub(4)),
            13.min(area.height.saturating_sub(2)),
        ),
        _ => (
            64.min(area.width.saturating_sub(4)),
            11.min(area.height.saturating_sub(2)),
        ),
    };

    let popup = Rect {
        x: area.x + (area.width.saturating_sub(popup_w)) / 2,
        y: area.y + (area.height.saturating_sub(popup_h)) / 2,
        width: popup_w,
        height: popup_h,
    };
    paint_floating_surface(frame, area, popup, true);

    if let PromptModal::ConfirmClose {
        target,
        confirm_focused,
    } = modal
    {
        let mut wt_lines: Vec<Line> = Vec::new();
        let (title, prompt_line) = match target {
            ConfirmCloseTarget::Task {
                task_id,
                title,
                worktree,
            } => {
                if let Some(wt) = worktree {
                    let muted = Style::default().fg(th().muted);
                    if wt.shared {
                        wt_lines.push(Line::from(Span::styled(
                            format!("Worktree '{}' is used by another task and will be kept.", wt.name),
                            muted,
                        )));
                    } else if let Some(ref work) = wt.work {
                        wt_lines.push(Line::from(Span::styled(
                            format!("Worktree '{}' has {work}.", wt.name),
                            Style::default().fg(Color::Yellow),
                        )));
                        let bx = if wt.remove { "[x]" } else { "[ ]" };
                        wt_lines.push(Line::from(format!(
                            "{bx} Also remove worktree + branch agstew/{} (discards it)  · r",
                            wt.name
                        )));
                    } else {
                        wt_lines.push(Line::from(Span::styled(
                            format!(
                                "Worktree '{}' has no changes; it and branch agstew/{} will be removed.",
                                wt.name, wt.name
                            ),
                            muted,
                        )));
                    }
                }
                (
                    " Confirm Close Task ",
                    format!("Close subtask \"{} · {title}\"?", short_task_id(task_id)),
                )
            }
            ConfirmCloseTarget::Group { group_id, name } => (
                " Confirm Close WorkGroup ",
                format!("Close WorkGroup \"{name}\" ({group_id}) and all its tasks?"),
            ),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .style(surface_style())
            .border_style(Style::default().fg(Color::LightRed).bg(th().surface_bg))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        if inner.height >= 1 && inner.width >= 10 {
            let toggle_row = wt_lines.len() == 2;
            let mut lines = vec![Line::from(Span::styled(
                truncate_str(&prompt_line, inner.width as usize),
                Style::default().fg(Color::White),
            ))];
            lines.extend(wt_lines);
            if toggle_row {
                hit.modal_toggle_rect = Some(Rect {
                    x: inner.x,
                    y: inner.y + 2,
                    width: inner.width,
                    height: 1,
                });
            }
            lines.push(Line::from(Span::styled(
                "Enter/y: Confirm  |  Esc/n: Cancel  |  ←/→: Switch",
                Style::default().fg(th().muted),
            )));
            frame.render_widget(
                Paragraph::new(lines).wrap(Wrap { trim: false }),
                Rect {
                    x: inner.x,
                    y: inner.y,
                    width: inner.width,
                    height: inner.height.saturating_sub(2).max(1),
                },
            );

            if inner.height >= 4 && inner.width >= 26 {
                let btn_y = inner.y + inner.height - 2;
                let confirm_lbl = "  Confirm  ";
                let cancel_lbl = "  Cancel  ";
                let cw = confirm_lbl.len() as u16;
                let xw = cancel_lbl.len() as u16;
                let total_btn_w = cw + 2 + xw;
                let start_x = inner.x + (inner.width.saturating_sub(total_btn_w)) / 2;

                let confirm_rect = Rect {
                    x: start_x,
                    y: btn_y,
                    width: cw,
                    height: 1,
                };
                let cancel_rect = Rect {
                    x: start_x + cw + 2,
                    y: btn_y,
                    width: xw,
                    height: 1,
                };

                let confirm_style = if *confirm_focused {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::LightRed)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::LightRed).bg(th().button_bg)
                };
                let cancel_style = if !*confirm_focused {
                    Style::default()
                        .fg(Color::Black)
                        .bg(th().accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White).bg(th().button_bg)
                };

                frame.render_widget(
                    Paragraph::new(Span::styled(confirm_lbl, confirm_style)),
                    confirm_rect,
                );
                frame.render_widget(
                    Paragraph::new(Span::styled(cancel_lbl, cancel_style)),
                    cancel_rect,
                );
                hit.modal_confirm_btn_rect = Some(confirm_rect);
                hit.modal_cancel_btn_rect = Some(cancel_rect);
            }
        }
        return;
    }

    let (title, body) = match modal {
        PromptModal::Keybindings => (" Shortcuts ".to_string(), keybindings_lines()),
        PromptModal::Settings { selected_row } => {
            let wheel_mode = if prefs.mouse_wheel_always_scrollback {
                "Always scrollback"
            } else {
                "Auto (Shift = scrollback)"
            };
            let copy_mode = if prefs.auto_copy_selection {
                "Enabled"
            } else {
                "Disabled"
            };
            let rows_items = [
                format!("Theme                              < {} >", th().name),
                format!(
                    "Activity Idle Timeout              < {:.1}s >",
                    prefs.idle_threshold_ms as f64 / 1000.0
                ),
                format!("Mouse Wheel in TUI Apps            < {wheel_mode} >"),
                format!("Auto-Copy Selected Text            < {copy_mode} >"),
                format!(
                    "Pin New Tasks by Default           < {} >",
                    if prefs.pin_new_tasks { "On" } else { "Off" }
                ),
                format!(
                    "Notifications                      < {} >",
                    if prefs.notifications_enabled { "On" } else { "Off" }
                ),
                format!(
                    "Save Screen History (for reboots)  < {} >",
                    if prefs.save_screen_history { "On" } else { "Off" }
                ),
                format!(
                    "Main: Delegation Reminder Per Turn < {} >",
                    if prefs.delegation_reminder { "On" } else { "Off" }
                ),
                format!(
                    "Main: Pick Subtask Model & Effort  < {} >",
                    if prefs.steward_picks_model { "On" } else { "Off" }
                ),
                format!(
                    "Auto-Approve New Agent Tasks       < {} >",
                    if prefs.auto_approve { "On" } else { "Off" }
                ),
                "Clear Active Text Selection        [ Enter ]".to_string(),
            ];

            let mut lines = Vec::with_capacity(rows_items.len() + 3);
            for (idx, item) in rows_items.iter().enumerate() {
                let active = idx == *selected_row;
                let prefix = if active { "▸ " } else { "  " };
                let style = if active {
                    Style::default()
                        .fg(th().accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(format!("{prefix}{item}"), style)));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓: Select  |  ←/→ or Enter: Change  |  Esc: Close",
                Style::default().fg(th().muted),
            )));
            (" Settings ".to_string(), lines)
        }
        PromptModal::RenameTask { task_id, buffer } => (
            format!(" Rename Task ({}) ", short_task_id(task_id)),
            vec![
                labeled_input("Title: ", buffer, true),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter: Save  |  Esc: Cancel",
                    Style::default().fg(Color::Gray),
                )),
            ],
        ),
        PromptModal::RenameGroup { group_id, buffer } => (
            format!(" Rename WorkGroup ({group_id}) "),
            vec![
                labeled_input("Name: ", buffer, true),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter: Save  |  Esc: Cancel",
                    Style::default().fg(Color::Gray),
                )),
            ],
        ),
        PromptModal::NewGroup { name } => (
            " New WorkGroup ".to_string(),
            vec![
                labeled_input("Name: ", name, true),
                Line::from(""),
                Line::from(Span::styled(
                    "The group follows its Main terminal's directory (cd there anytime).",
                    Style::default().fg(th().muted),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "Enter: Create  |  Esc: Cancel",
                    Style::default().fg(Color::Gray),
                )),
            ],
        ),
        PromptModal::SpawnTask {
            title,
            agent_idx,
            command,
            use_worktree,
            worktree,
            pin,
            active_field,
            ..
        } => {
            let agent_name = AGENT_CHOICES.get(*agent_idx).copied().unwrap_or("shell");
            let a_mark = if *active_field == 1 { "  (←/→)" } else { "" };
            let wt_box = if *use_worktree { "[x]" } else { "[ ]" };
            let w_mark = if *active_field == 3 { " ◀" } else { "" };
            let pin_box = if *pin { "[x]" } else { "[ ]" };
            let p_mark = if *active_field == 5 { " ◀" } else { "" };
            let wt_line = if *use_worktree {
                {
                    let mut line = labeled_input("  Name:       ", worktree, *active_field == 4);
                    line.spans.push(Span::styled(
                        "   → branch agstew/<name>",
                        Style::default().fg(th().muted),
                    ));
                    line
                }
            } else {
                Line::from(Span::styled(
                    "  (off: the task shares the group directory)",
                    Style::default().fg(th().muted),
                ))
            };
            let cmd_label = if agent_name == "shell" {
                "Command:"
            } else {
                "Prompt:"
            };
            (
                " New Subtask ".to_string(),
                vec![
                    labeled_input("Title:        ", title, *active_field == 0),
                    Line::from(format!("Agent:        < {agent_name} >{a_mark}")),
                    labeled_input(&format!("{cmd_label:<13} "), command, *active_field == 2),
                    Line::from(format!("Git Worktree: {wt_box} isolated branch + directory{w_mark}")),
                    wt_line,
                    Line::from(format!("Pin Session:  {pin_box}{p_mark}")),
                    Line::from(""),
                    Line::from(Span::styled(
                        "Tab next · ←/→ agent · Space toggle · Enter spawn · Esc cancel",
                        Style::default().fg(Color::Gray),
                    )),
                ],
            )
        }
        PromptModal::ConfirmClose { .. } => unreachable!("handled above"),
        PromptModal::PageLayout => unreachable!("rendered by render_page_layout"),
        PromptModal::Restore(_) => unreachable!("rendered by render_restore"),
        PromptModal::Notifications(_) => unreachable!("rendered by render_notifications"),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .style(surface_style())
        .border_style(Style::default().fg(th().accent).bg(th().surface_bg))
        .title(Span::styled(
            title,
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(
        Paragraph::new(body).wrap(Wrap { trim: false }).block(block),
        popup,
    );
}

/// Fewest columns left after the status tag that still show the agent label (`" · " + 3`).
pub const CARD_AGENT_MIN_WIDTH: usize = 6;

/// Agent label shown after a card's status tag (`" · Claude Code"`): the daemon's human-friendly
/// `agent_label`, else the raw `agent_id`. `None` for a task with no agent (a plain shell) or when
/// fewer than [`CARD_AGENT_MIN_WIDTH`] columns remain, so no dangling separator is drawn.
fn card_agent_suffix(task: &TaskInfo, budget: usize) -> Option<String> {
    if budget < CARD_AGENT_MIN_WIDTH {
        return None;
    }
    let label = task
        .agent_label
        .as_deref()
        .or(task.agent_id.as_deref())
        .map(str::trim)
        .filter(|l| !l.is_empty())?;
    Some(format!(" · {}", truncate_str(label, budget - 3)))
}

fn map_term_color(c: TermColor) -> Color {
    match c {
        TermColor::Default => Color::Reset,
        TermColor::Idx(i) => Color::Indexed(i),
        TermColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn display_width(s: &str) -> usize {
    s.chars().map(|c| char_display_width(c) as usize).sum()
}

/// Hard-clip to `max_cols` display columns without an ellipsis (terminal content: a resize that
/// the PTY hasn't caught up with yet must not paint a column of `…`).
fn clip_str(s: &str, max_cols: usize) -> String {
    let mut used = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = char_display_width(ch) as usize;
        if used + cw > max_cols {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out
}

fn truncate_str(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.to_string();
    }
    if max_cols <= 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let mut used = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = char_display_width(ch) as usize;
        if used + cw > budget {
            break;
        }
        out.push(ch);
        used += cw;
    }
    out.push('…');
    out
}

/// Abbreviate `$HOME` to `~` and left-truncate long directory paths (`…/parent/dir`) so the
/// leaf directory name is always visible on task cards.
fn format_directory_for_card(cwd: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let shortened = match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && cwd.starts_with(&home) => {
            let rest = &cwd[home.len()..];
            if rest.is_empty() {
                "~".to_string()
            } else {
                format!("~{rest}")
            }
        }
        _ => cwd.to_string(),
    };
    if display_width(&shortened) <= max_cols {
        return shortened;
    }
    if max_cols <= 1 {
        return "…".to_string();
    }
    let budget = max_cols - 1;
    let chars: Vec<char> = shortened.chars().collect();
    let mut used = 0usize;
    let mut tail = Vec::new();
    for &ch in chars.iter().rev() {
        let cw = char_display_width(ch) as usize;
        if used + cw > budget {
            break;
        }
        tail.push(ch);
        used += cw;
    }
    tail.reverse();
    let mut out = String::with_capacity(tail.len() + 3);
    out.push('…');
    for ch in tail {
        out.push(ch);
    }
    out
}

pub fn compute_drop_preview(
    hit: &HitMap,
    group: &WorkGroupInfo,
    _source: &DragSource,
    x: u16,
    y: u16,
) -> Option<DropPreview> {
    if rect_contains(hit.upper_zone_rect, x, y) {
        let n_cards = card_flow(group).len();
        for card in &hit.cards {
            if rect_contains(card.rect, x, y) {
                let right_half = x >= card.rect.x + card.rect.width / 2;
                let idx = if right_half {
                    card.index + 1
                } else {
                    card.index
                };
                let line_x = if right_half {
                    card.rect.x + card.rect.width.saturating_sub(1)
                } else {
                    card.rect.x
                };
                return Some(DropPreview::Card {
                    target: CardMoveTarget::ToRow { row: 0, index: idx },
                    label: format!("Position {}", idx.min(n_cards) + 1),
                    indicator: DropIndicator::vertical(line_x, card.rect.y, card.rect.height),
                });
            }
        }
        // Empty space of a row (including the `＋ New Task` slot): after that row's last card.
        for (r_idx, band) in &hit.row_bands {
            if rect_contains(*band, x, y) {
                let per_row = hit.cards_per_row.max(1);
                let idx = ((r_idx + 1) * per_row).min(n_cards);
                let line_x = hit
                    .cards
                    .iter()
                    .filter(|c| c.row == *r_idx)
                    .map(|c| c.rect.x + c.rect.width.saturating_sub(1))
                    .max()
                    .unwrap_or(band.x);
                return Some(DropPreview::Card {
                    target: CardMoveTarget::ToRow { row: 0, index: idx },
                    label: if idx >= n_cards {
                        "Move to end".to_string()
                    } else {
                        format!("Position {}", idx + 1)
                    },
                    indicator: DropIndicator::vertical(line_x, band.y, band.height),
                });
            }
        }
        return None;
    }

    if rect_contains(hit.lower_zone_rect, x, y) {
        let zone = hit.lower_zone_rect;
        let zone_inner_y = zone.y.saturating_add(1);
        let zone_inner_h = zone.height.saturating_sub(2);
        // Full-height column rect for a display column index (falls back to the pane rect).
        let col_rect = |c_idx: usize, fallback: Rect| {
            hit.session_col_rects
                .iter()
                .find(|(i, _)| *i == c_idx)
                .map(|(_, r)| *r)
                .unwrap_or(fallback)
        };

        let active_page = hit.session_active_page;
        let active_len = group
            .session_columns
            .iter()
            .filter(|c| c.page as usize == active_page)
            .count();
        if hit.panes.is_empty() {
            return Some(DropPreview::Session {
                target: SessionMoveTarget::InsertColumnInPage {
                    page: active_page,
                    index: 0,
                },
                label: "Pin to Column 1".to_string(),
                indicator: DropIndicator::vertical(
                    zone.x.saturating_add(1),
                    zone_inner_y,
                    zone_inner_h,
                ),
            });
        }

        for pane in &hit.panes {
            if rect_contains(pane.outer_rect, x, y) {
                let (page, col_in_page) = if pane.is_preview {
                    (active_page, active_len)
                } else {
                    page_position(group, pane.col_index)
                };
                let rel_x = x.saturating_sub(pane.outer_rect.x);
                let w = pane.outer_rect.width.max(1);
                let edge_w = (w / 5).max(3);
                let col_r = col_rect(pane.col_index, pane.outer_rect);
                let col_left = col_r.x;
                let col_right = col_r.x + col_r.width.saturating_sub(1);

                if pane.is_preview {
                    return Some(DropPreview::Session {
                        target: SessionMoveTarget::InsertColumnInPage {
                            page,
                            index: col_in_page,
                        },
                        label: "Pin as new Session Column".to_string(),
                        indicator: DropIndicator::vertical(col_left, col_r.y, col_r.height),
                    });
                }

                if rel_x < edge_w {
                    return Some(DropPreview::Session {
                        target: SessionMoveTarget::InsertColumnInPage {
                            page,
                            index: col_in_page,
                        },
                        label: format!("Insert Column before Col {}", col_in_page + 1),
                        indicator: DropIndicator::vertical(col_left, col_r.y, col_r.height),
                    });
                }
                if rel_x >= w.saturating_sub(edge_w) {
                    return Some(DropPreview::Session {
                        target: SessionMoveTarget::InsertColumnInPage {
                            page,
                            index: col_in_page + 1,
                        },
                        label: format!("Insert Column after Col {}", col_in_page + 1),
                        indicator: DropIndicator::vertical(col_right, col_r.y, col_r.height),
                    });
                }

                let upper_half = y < pane.outer_rect.y + pane.outer_rect.height / 2;
                let p_idx = if upper_half {
                    pane.pane_index
                } else {
                    pane.pane_index + 1
                };
                let pos_word = if upper_half { "Top" } else { "Bottom" };
                let line_y = if upper_half {
                    pane.outer_rect.y
                } else {
                    pane.outer_rect.y + pane.outer_rect.height.saturating_sub(1)
                };
                return Some(DropPreview::Session {
                    target: SessionMoveTarget::SplitInColumn {
                        col_index: pane.col_index,
                        pane_index: p_idx,
                    },
                    label: format!(
                        "Vertical Split ({pos_word}) in Col {} with {}",
                        pane.col_index + 1,
                        short_task_id(&pane.task_id)
                    ),
                    indicator: DropIndicator::horizontal(
                        pane.outer_rect.x,
                        line_y,
                        pane.outer_rect.width,
                    ),
                });
            }
        }

        // Append after the right edge of the last pinned (non-preview) column.
        let line_x = hit
            .panes
            .iter()
            .filter(|p| !p.is_preview)
            .map(|p| {
                let r = col_rect(p.col_index, p.outer_rect);
                r.x + r.width.saturating_sub(1)
            })
            .max()
            .unwrap_or(zone.x.saturating_add(1));
        return Some(DropPreview::Session {
            target: SessionMoveTarget::InsertColumnInPage {
                page: active_page,
                index: active_len,
            },
            label: "Append new Session Column".to_string(),
            indicator: DropIndicator::vertical(line_x, zone_inner_y, zone_inner_h),
        });
    }

    None
}

pub fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x
        && x < r.x.saturating_add(r.width)
        && y >= r.y
        && y < r.y.saturating_add(r.height)
}

/// The WorkGroup tab a press at `x, y` means, with room for a finger: besides the tab's own
/// cells, the one-cell gap right after it and the row just below the bar (the Tasks box's top
/// border, where nothing else can be clicked) count. A touch screen (Termius, Blink) reports a
/// tap at the cell under the finger's centre, often a row too low or between two tabs, and the
/// bar is a single row at the screen's top edge.
pub fn group_tab_at(hit: &HitMap, x: u16, y: u16) -> Option<usize> {
    if let Some(&(idx, _)) = hit.tab_rects.iter().find(|(_, r)| rect_contains(*r, x, y)) {
        return Some(idx);
    }
    let below_bar = |r: Rect| {
        hit.upper_zone_rect.height > 0 && y == hit.upper_zone_rect.y && y == r.y.saturating_add(r.height)
    };
    hit.tab_rects
        .iter()
        .find(|(_, r)| {
            let touch = Rect { width: r.width.saturating_add(1), ..*r };
            rect_contains(touch, x, r.y) && (rect_contains(touch, x, y) || below_bar(*r))
        })
        .map(|&(idx, _)| idx)
}

#[cfg(test)]
static THEME_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    /// The bar as the renderer lays it out: ` agstew ` then ` 1:main ` / ` 2:dev ` with a gap
    /// cell after each, `[+]`, and the Tasks box starting on the next row.
    fn group_bar() -> HitMap {
        HitMap {
            tab_rects: vec![(0, Rect::new(9, 0, 8, 1)), (1, Rect::new(18, 0, 7, 1))],
            new_tab_rect: Some(Rect::new(26, 0, 5, 1)),
            upper_zone_rect: Rect::new(0, 1, 80, 9),
            ..HitMap::default()
        }
    }

    #[test]
    fn group_tab_at_takes_the_tab_its_gap_and_the_row_below() {
        let hit = group_bar();
        // The tab's own cells.
        assert_eq!(group_tab_at(&hit, 9, 0), Some(0));
        assert_eq!(group_tab_at(&hit, 16, 0), Some(0));
        assert_eq!(group_tab_at(&hit, 18, 0), Some(1));
        // The gap cell after a tab belongs to it (between two tabs, and before `[+]`).
        assert_eq!(group_tab_at(&hit, 17, 0), Some(0));
        assert_eq!(group_tab_at(&hit, 25, 0), Some(1));
        // A finger a row too low: the Tasks box border under a tab.
        assert_eq!(group_tab_at(&hit, 12, 1), Some(0));
        assert_eq!(group_tab_at(&hit, 17, 1), Some(0));
        assert_eq!(group_tab_at(&hit, 20, 1), Some(1));
    }

    #[test]
    fn group_tab_at_leaves_everything_else_alone() {
        let hit = group_bar();
        // The brand, `[+]` and the empty bar right of it.
        assert_eq!(group_tab_at(&hit, 3, 0), None);
        assert_eq!(group_tab_at(&hit, 27, 0), None);
        assert_eq!(group_tab_at(&hit, 60, 0), None);
        // Two rows down is a card, never a tab; nor is the border away from the tabs.
        assert_eq!(group_tab_at(&hit, 12, 2), None);
        assert_eq!(group_tab_at(&hit, 3, 1), None);
        assert_eq!(group_tab_at(&hit, 40, 1), None);
        // No Tasks box under the bar (no WorkGroup): no row below.
        let bare = HitMap { upper_zone_rect: Rect::default(), ..group_bar() };
        assert_eq!(group_tab_at(&bare, 12, 1), None);
    }
    use super::*;
    use agstew_proto::{CardGridLayout, PaneSlot, SessionColumn};
    use ratatui::{backend::TestBackend, Terminal};

    fn sample_group() -> WorkGroupInfo {
        WorkGroupInfo {
            id: "g1".into(),
            name: "agstew-dev".into(),
            root_dir: "/tmp".into(),
            steward_id: "t1".into(),
            tasks: vec![
                TaskInfo {
                    id: "t1".into(),
                    group_id: "g1".into(),
                    parent_id: None,
                    role: TaskRole::Steward,
                    title: "Steward".into(),
                    status: TaskStatus::Idle,
                    summary: "Watching events".into(),
                    agent_id: None,
                    agent_label: None,
                    command: vec!["zsh".into()],
                    cwd: "/tmp".into(),
                    worktree_name: None,
                    worktree_path: None,
                    pinned: true,
                    unread_count: 1,
                    alive: true,
                    waiting_on_mailbox: true,
                    exit_code: None,
                    created_at_ms: 0,
                    agent_session: None,
                    restored: None,
                    model: None,
                    effort: None,
                },
                TaskInfo {
                    id: "t2".into(),
                    group_id: "g1".into(),
                    parent_id: Some("t1".into()),
                    role: TaskRole::Worker,
                    title: "API Worker".into(),
                    status: TaskStatus::Running,
                    summary: "Building endpoints".into(),
                    agent_id: Some("claude".into()),
                    agent_label: Some("Claude Code".into()),
                    command: vec!["zsh".into()],
                    cwd: "/tmp".into(),
                    worktree_name: Some("feat-api".into()),
                    worktree_path: Some("/tmp/.agstew/worktrees/feat-api".into()),
                    pinned: true,
                    unread_count: 0,
                    alive: true,
                    waiting_on_mailbox: false,
                    exit_code: None,
                    created_at_ms: 0,
                    agent_session: None,
                    restored: None,
                    model: None,
                    effort: None,
                },
                TaskInfo {
                    id: "t3".into(),
                    group_id: "g1".into(),
                    parent_id: Some("t1".into()),
                    role: TaskRole::Worker,
                    title: "Bench Runner".into(),
                    status: TaskStatus::Running,
                    summary: "Running cargo test".into(),
                    agent_id: None,
                    agent_label: None,
                    command: vec!["zsh".into()],
                    cwd: "/tmp".into(),
                    worktree_name: None,
                    worktree_path: None,
                    pinned: true,
                    unread_count: 0,
                    alive: true,
                    waiting_on_mailbox: false,
                    exit_code: None,
                    created_at_ms: 0,
                    agent_session: None,
                    restored: None,
                    model: None,
                    effort: None,
                },
            ],
            card_grid: CardGridLayout {
                rows: vec![vec!["t1".into(), "t3".into()], vec!["t2".into()]],
                preferred_rows: 2,
            },
            session_columns: vec![
                SessionColumn::new(vec![PaneSlot::new("t1".into())]),
                SessionColumn::new(vec![PaneSlot::new("t2".into()), PaneSlot::new("t3".into())]),
            ],
            preview_task_id: None,
            preview_weight: 100,
            created_at_ms: 0,
            notifications: Vec::new(),
        }
    }

    #[test]
    fn renders_clean_dual_zone_with_menus_and_computes_drag_drop_targets() {
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        let group = sample_group();
        let groups = vec![group.clone()];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();

        let mut hit = HitMap::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: Some("t1"),
                    focused_pane_task_id: Some("t1"),
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                hit = draw_workspace(f, &view);
            })
            .unwrap();

        assert_eq!(hit.cards.len(), 3);
        assert!(hit.cards[0].pin_btn_rect.is_some());
        assert!(hit.cards[0].close_btn_rect.is_some());
        assert!(hit.add_task_card_rect.is_some());
        assert_eq!(hit.panes.len(), 3);
        assert!(hit.keybindings_btn_rect.is_some());
        assert!(hit.settings_btn_rect.is_some());

        // Verify temporary preview pane & right-click context menu rendering
        let mut group_with_preview = group.clone();
        group_with_preview.tasks.push(TaskInfo {
            id: "t4".into(),
            group_id: "g1".into(),
            parent_id: Some("t1".into()),
            role: TaskRole::Worker,
            title: "Unpinned Worker".into(),
            status: TaskStatus::Idle,
            summary: "Ready".into(),
            agent_id: None,
            agent_label: None,
            command: vec!["zsh".into()],
            cwd: "/tmp".into(),
            worktree_name: None,
            worktree_path: None,
            pinned: false,
            unread_count: 0,
            alive: true,
            waiting_on_mailbox: false,
            exit_code: None,
            created_at_ms: 0,
            agent_session: None,
            restored: None,
            model: None,
            effort: None,
        });
        group_with_preview.card_grid.rows[1].push("t4".into());
        group_with_preview.preview_task_id = Some("t4".into());
        let preview_groups = vec![group_with_preview];
        let ctx_menu = ContextMenu {
            anchor_x: 10,
            anchor_y: 10,
            title: "Task t4".into(),
            items: vec![
                ContextMenuItem {
                    label: "Split Right (+ New Task)".into(),
                    action: ContextAction::QuickSpawn {
                        agent: None,
                        placement: Some(SessionMoveTarget::InsertColumn { col_index: 2 }),
                        promote_preview_task: Some("t4".into()),
                    },
                },
                ContextMenuItem {
                    label: "Close Task".into(),
                    action: ContextAction::CloseTask {
                        task_id: "t4".into(),
                    },
                },
            ],
            selected: 0,
        };
        let mut preview_hit = HitMap::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &preview_groups,
                    active_group_idx: 0,
                    selected_task_id: Some("t4"),
                    focused_pane_task_id: Some("t4"),
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: Some(&ctx_menu),
                    status_notice: None,
                };
                preview_hit = draw_workspace(f, &view);
            })
            .unwrap();
        assert!(preview_hit.panes.iter().any(|p| p.task_id == "t4" && p.is_preview));
        // The preview column has a draggable border too (preview = global index len == 2).
        assert!(preview_hit
            .resize_handles
            .iter()
            .any(|h| h.kind == ResizeKind::Columns { left: 1, right: 2 }));
        // Terminal content is hard-clipped, never ellipsized.
        assert_eq!(clip_str("abcdef", 3), "abc");
        assert_eq!(preview_hit.context_item_rects.len(), 2);

        let src = DragSource::Card {
            task_id: "t3".into(),
        };
        // Cards form one flat sequence (t1, t3, t2) wrapped by width; dropping on the right half
        // of the first card inserts after it with a vertical line on its right edge.
        let first = hit.cards.iter().find(|c| c.index == 0).expect("first card");
        assert_eq!(first.task_id, "t1");
        let card_drop = compute_drop_preview(
            &hit,
            &group,
            &src,
            first.rect.x + first.rect.width - 2,
            first.rect.y + 1,
        )
        .unwrap();
        let card_line = card_drop.indicator().expect("card drop shows a line");
        assert!(card_line.vertical);
        assert_eq!(card_line.rect.x, first.rect.x + first.rect.width - 1);
        match card_drop {
            DropPreview::Card { target, .. } => {
                assert_eq!(target, CardMoveTarget::ToRow { row: 0, index: 1 });
            }
            other => panic!("expected card reorder preview, got {:?}", other),
        }
        assert_eq!(card_flow_geometry(3, 2 + CARD_MIN_WIDTH * 4), (4, 1));
        assert_eq!(card_flow_geometry(4, 2 + CARD_MIN_WIDTH * 4), (4, 2));

        let pane1 = &hit.panes[0];
        let mid_x = pane1.outer_rect.x + pane1.outer_rect.width / 2;
        let low_y = pane1.outer_rect.y + (pane1.outer_rect.height * 3) / 4;
        let split_drop = compute_drop_preview(&hit, &group, &src, mid_x, low_y).unwrap();
        // Splitting below pane 1 highlights a horizontal line on its bottom border.
        let split_line = split_drop.indicator().expect("split drop shows a line");
        assert!(!split_line.vertical);
        assert_eq!(
            split_line.rect.y,
            pane1.outer_rect.y + pane1.outer_rect.height - 1
        );
        assert_eq!(split_line.rect.width, pane1.outer_rect.width);

        // Dropping on the left edge of pane 1 inserts a column before it: vertical line at its left edge.
        let edge_drop =
            compute_drop_preview(&hit, &group, &src, pane1.outer_rect.x, low_y).unwrap();
        let edge_line = edge_drop.indicator().expect("column insert shows a line");
        assert!(edge_line.vertical);
        assert_eq!(edge_line.rect.x, pane1.outer_rect.x);

        match split_drop {
            DropPreview::Session { target, .. } => {
                assert_eq!(
                    target,
                    SessionMoveTarget::SplitInColumn {
                        col_index: 0,
                        pane_index: 1,
                    }
                );
            }
            other => panic!("expected session split preview, got {:?}", other),
        }
    }

    #[test]
    fn status_bar_left_truncates_by_priority() {
        let hint = display_width("Ctrl-b q Detach ");
        let path = "/srv/项目/🚀火箭/agstew-工作区";
        // Wide: everything as is.
        let (t, h) = status_bar_left(8, StatusDetail::Path(path), hint, 120);
        assert_eq!((t.as_str(), h), (path, true));
        // Narrower: path cut from the left, keeping the leaf, still a gap before the hint.
        let (t, h) = status_bar_left(8, StatusDetail::Path(path), hint, 50);
        assert!(
            h && t.starts_with('…') && t.ends_with("agstew-工作区"),
            "{t}"
        );
        assert!(8 + 2 + display_width(&t) < 50 - hint - 1, "{t}");
        // Too narrow for both: the hint goes first.
        let (t, h) = status_bar_left(8, StatusDetail::Path(path), hint, 32);
        assert!(
            !h && t.starts_with('…') && display_width(&t) < 32 - 8 - 2,
            "{t}"
        );
        // Nothing readable left for the detail.
        assert_eq!(
            status_bar_left(8, StatusDetail::Path(path), hint, 12),
            (String::new(), false)
        );
        // A notice is cut at its end instead.
        let (t, _) = status_bar_left(
            8,
            StatusDetail::Notice("Daemon stopped or unreachable"),
            hint,
            40,
        );
        assert!(t.starts_with("Daemon") && t.ends_with('…'), "{t}");
    }

    /// The real renderer at several widths, with a wide-glyph path: the path never touches the
    /// `Ctrl-b q Detach` hint (at least one blank column between them).
    #[test]
    fn status_bar_path_never_runs_into_the_hint() {
        let mut g = sample_group();
        g.root_dir = "/srv/项目/🚀火箭/very-long-directory-name/agstew-工作区".into();
        let groups = vec![g];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        for width in [160u16, 120, 100, 90, 80, 70, 60, 50] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal
                .draw(|f| {
                    let view = RenderView {
                        groups: &groups,
                        active_group_idx: 0,
                        selected_task_id: None,
                        focused_pane_task_id: None,
                        mode: InputMode::Normal,
                        card_scroll_col: 0,
                        session_page: 0,
                        screens: &screens,
                        selection: None,
                        prefs: &prefs,
                        drag_source: None,
                        drop_preview: None,
                        modal: None,
                        context_menu: None,
                        status_notice: None,
                    };
                    draw_workspace(f, &view);
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let y = buf.area.height - 1;
            let mut line = String::new();
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                line.push_str(sym);
                x += (display_width(sym) as u16).max(1);
            }
            assert!(line.contains("NORMAL"), "width {width}: {line}");
            assert!(
                line.contains("agstew-工作区") || line.contains('…'),
                "width {width}: {line}"
            );
            if let Some(i) = line.find("Ctrl-b q Detach") {
                assert!(
                    line[..i].ends_with(' '),
                    "width {width}: no gap before the hint: {line:?}"
                );
            }
            let leaf_or_cut = line.contains("agstew-工作区");
            assert!(
                leaf_or_cut || width < 60,
                "width {width}: leaf directory lost: {line:?}"
            );
            if width >= 100 {
                assert!(line.contains("Ctrl-b q Detach"), "width {width}: {line:?}");
            }
        }
    }

    #[test]
    fn shortcuts_popup_fits_its_content_without_wrapping() {
        let backend = TestBackend::new(160, 48);
        let mut terminal = Terminal::new(backend).unwrap();
        let groups = vec![sample_group()];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        let modal = PromptModal::Keybindings;
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: Some(&modal),
                    context_menu: None,
                    status_notice: None,
                };
                draw_workspace(f, &view);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains("Esc, ? or Enter to close"), "footer clipped:\n{text}");
        assert!(text.contains("Resize columns / split panes"));
        // Every row is on one line: the description column is never split mid-phrase.
        assert!(text.contains("Detach (sessions keep running)"));
    }

    #[test]
    fn session_pages_show_one_page_and_layout_popup_targets_pages() {
        let mut group = sample_group();
        // Page 0: t1; page 1: t2 split over t3.
        group.session_columns[1].page = 1;
        let groups = vec![group.clone()];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        let draw = |modal: Option<&PromptModal>, page: usize| {
            let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
            let mut hit = HitMap::default();
            terminal
                .draw(|f| {
                    let view = RenderView {
                        groups: &groups,
                        active_group_idx: 0,
                        selected_task_id: None,
                        focused_pane_task_id: None,
                        mode: InputMode::Normal,
                        card_scroll_col: 0,
                        session_page: page,
                        screens: &screens,
                        selection: None,
                        prefs: &prefs,
                        drag_source: None,
                        drop_preview: None,
                        modal,
                        context_menu: None,
                        status_notice: None,
                    };
                    hit = draw_workspace(f, &view);
                })
                .unwrap();
            hit
        };

        let page0 = draw(None, 0);
        assert_eq!(page0.session_page_count, 2);
        let shown: Vec<&str> = page0.panes.iter().map(|p| p.task_id.as_str()).collect();
        assert_eq!(shown, vec!["t1"]);
        assert_eq!(page0.session_page_tab_rects.len(), 2);
        assert!(page0.layout_btn_rect.is_some());
        let page1 = draw(None, 1);
        let shown: Vec<&str> = page1.panes.iter().map(|p| p.task_id.as_str()).collect();
        assert_eq!(shown, vec!["t2", "t3"]);

        // One past the last page = fresh empty page (Layout → New page): shown with its own tab.
        let fresh = draw(None, 2);
        assert!(fresh.panes.is_empty());
        assert_eq!(fresh.session_active_page, 2);
        assert_eq!(fresh.session_page_tab_rects.len(), 3);

        let modal = PromptModal::PageLayout;
        let hit = draw(Some(&modal), 0);
        assert_eq!(hit.layout_page_rects.len(), 2);
        assert_eq!(hit.layout_panes.len(), 3);
        let add = hit.layout_add_page_rect.expect("dashed new-page box");
        match compute_layout_drop(&hit, &group, add.x + 2, add.y + 2) {
            Some(DropPreview::Session { target, .. }) => assert_eq!(
                target,
                SessionMoveTarget::InsertColumnInPage { page: 2, index: 0 }
            ),
            other => panic!("expected new-page drop, got {other:?}"),
        }
        // Lower half of the mini t2 box -> split below t2 (global column 1).
        let t2 = hit.layout_panes.iter().find(|p| p.task_id == "t2").unwrap();
        let mx = t2.rect.x + t2.rect.width / 2;
        match compute_layout_drop(&hit, &group, mx, t2.rect.y + t2.rect.height - 1) {
            Some(DropPreview::Session { target, indicator, .. }) => {
                assert_eq!(target, SessionMoveTarget::SplitInColumn { col_index: 1, pane_index: 1 });
                assert!(!indicator.unwrap().vertical);
            }
            other => panic!("expected split drop, got {other:?}"),
        }
    }

    #[test]
    fn move_handles_are_titles_and_junctions_only_resize() {
        let groups = vec![sample_group()];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        let mut hit = HitMap::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                hit = draw_workspace(f, &view);
            })
            .unwrap();
        // Pane move handle = title text only, not the whole top border row.
        let p = &hit.panes[0];
        assert_eq!(p.header_rect.x, p.outer_rect.x + 1);
        assert!(p.header_rect.width > 0 && p.header_rect.width < p.outer_rect.width - 2);
        // The column junction is a resize handle on every row, including the title row.
        let junction = hit
            .resize_handles
            .iter()
            .find(|h| matches!(h.kind, ResizeKind::Columns { .. }))
            .expect("junction handle");
        assert_eq!(junction.rect.y, p.outer_rect.y);
        assert!(!rect_contains(p.header_rect, junction.rect.x, junction.rect.y));
        // Card drag handle = its title text, inside the card's first row.
        let c = &hit.cards[0];
        let t = c.title_rect.expect("card title rect");
        assert_eq!(t.y, c.rect.y + 1);
        assert!(t.width < c.rect.width);
        assert!(!rect_contains(t, c.rect.x + 2, c.rect.y + 2));
    }

    fn luminance(c: Color) -> f32 {
        let (r, g, b) = color_rgb(c);
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn steward_accent_is_the_readable_complement_of_each_theme() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for t in THEMES.iter() {
            set_theme(t.id);
            let sa = steward_accent();
            assert_ne!(sa, t.accent, "{}", t.id);
            assert_ne!(sa, t.accent_soft, "{}", t.id);
            assert_ne!(sa, t.muted, "{}", t.id);
            let (ah, asat, _) = rgb_to_hsl(color_rgb(t.accent));
            let (sh, ssat, sl) = rgb_to_hsl(color_rgb(sa));
            if asat >= 0.15 {
                let diff = (sh - ah).rem_euclid(360.0);
                assert!((150.0..=210.0).contains(&diff), "{}: hue {ah}→{sh} not complementary", t.id);
            }
            // Readable on a dark terminal and still visible on a light one, without glare.
            assert!(contrast(sa, Color::Rgb(0x1e, 0x20, 0x30)) >= 3.0, "{}: too dark", t.id);
            assert!(contrast(sa, Color::Rgb(255, 255, 255)) >= 1.8, "{}: too light", t.id);
            assert!(ssat <= 0.85 && (0.4..=0.8).contains(&sl), "{}: s={ssat} l={sl}", t.id);
        }
        set_theme("slate");
    }

    #[test]
    fn steward_pane_border_uses_the_steward_accent() {
        let _guard = THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_theme("slate");
        let groups = vec![sample_group()];
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        let mut hit = HitMap::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                hit = draw_workspace(f, &view);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let corner_fg = |tid: &str| {
            let p = hit.panes.iter().find(|p| p.task_id == tid).unwrap();
            buf[(p.outer_rect.x, p.outer_rect.y + 1)].fg
        };
        assert_eq!(corner_fg("t1"), steward_accent(), "Main pane border");
        assert_ne!(corner_fg("t2"), steward_accent(), "worker pane border");
    }


    #[test]
    fn distribute_respects_ratios_and_minimum_sizes() {
        // Plain ratios, exact total.
        assert_eq!(distribute(&[1, 1, 1], 99, 12), vec![33, 33, 33]);
        assert_eq!(distribute(&[6000, 3000, 1000], 100, 12), vec![59, 29, 12]);
        // A tiny weight is raised to the minimum; the rest keep their 2:1 ratio.
        let v = distribute(&[6000, 3000, 1], 120, 12);
        assert_eq!(v[2], 12);
        assert_eq!(v.iter().map(|&x| x as u32).sum::<u32>(), 120);
        assert!((v[0] as f32 / v[1] as f32 - 2.0).abs() < 0.1, "{v:?}");
        // Not enough room for the minimum: split evenly instead of starving one box.
        assert_eq!(distribute(&[100, 1, 1], 20, 12), vec![7, 7, 6]);
        assert!(distribute(&[], 50, 12).is_empty());
    }

    fn card_text(task: &TaskInfo, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let groups: Vec<WorkGroupInfo> = Vec::new();
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                render_single_card(f, f.area(), task, false, &view);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn cards_show_path_then_status_and_agent_then_latest_command() {
        let mut task = sample_group().tasks[1].clone();
        task.cwd = "/srv/projects/agstew".into();
        task.worktree_name = None;
        task.status = TaskStatus::Idle;
        task.summary = "cargo test --workspace".into();

        // Full card (4 content rows): title / path alone / status · agent / latest command.
        let rows = card_text(&task, 60, CARD_HEIGHT);
        assert!(rows[1].contains("t2 · API Worker"), "{rows:#?}");
        assert_eq!(
            rows[2].trim_matches(['│', ' ']),
            "/srv/projects/agstew",
            "{rows:#?}"
        );
        assert_eq!(
            rows[3].trim_matches(['│', ' ']),
            "● IDLE · Claude Code",
            "{rows:#?}"
        );
        assert_eq!(
            rows[4].trim_matches(['│', ' ']),
            "cargo test --workspace",
            "{rows:#?}"
        );

        // Minimum-width card: the path gets the whole row; a long label and the command truncate.
        task.agent_label = Some("A Very Long Custom Agent Name".into());
        task.cwd = "/srv/projects/some/deeply/nested/agstew".into();
        task.summary = "cargo test --workspace --all-targets".into();
        let rows = card_text(&task, CARD_MIN_WIDTH, CARD_HEIGHT);
        assert!(
            rows[2].contains("agstew") && rows[2].contains('…'),
            "{rows:#?}"
        );
        assert!(rows[3].contains("● IDLE · A Very Long Cust…"), "{rows:#?}");
        assert!(rows[4].contains("cargo test --workspace --…"), "{rows:#?}");

        // No agent (plain shell): only the status, no dangling separator.
        task.agent_label = None;
        task.agent_id = None;
        let rows = card_text(&task, 60, CARD_HEIGHT);
        assert_eq!(rows[3].trim_matches(['│', ' ']), "● IDLE", "{rows:#?}");
        // Unknown label falls back to the raw agent id.
        task.agent_id = Some("mybot".into());
        assert_eq!(card_agent_suffix(&task, 40).as_deref(), Some(" · mybot"));
        // Too little room after the status tag: the label is dropped, not squeezed to `·`.
        assert_eq!(card_agent_suffix(&task, CARD_AGENT_MIN_WIDTH - 1), None);
        let rows = card_text(&task, 10, CARD_HEIGHT);
        assert!(!rows[3].contains('·'), "{rows:#?}");

        // Empty summary: the 4th row stays blank, the card keeps its height.
        task.summary.clear();
        let rows = card_text(&task, 60, CARD_HEIGHT);
        assert_eq!(rows.len(), CARD_HEIGHT as usize);
        assert_eq!(rows[4].trim_matches(['│', ' ']), "", "{rows:#?}");
        assert!(rows[5].starts_with('└'), "{rows:#?}");

        // Short card (3 content rows): the command row is dropped first.
        task.summary = "make".into();
        let rows = card_text(&task, 60, CARD_HEIGHT - 1);
        assert!(
            rows[3].contains("● IDLE · mybot") && !rows.concat().contains("make"),
            "{rows:#?}"
        );
        // Shorter still (2 content rows): the compact status + directory line.
        let rows = card_text(&task, 60, CARD_HEIGHT - 2);
        assert!(
            rows[2].contains("● IDLE") && rows[2].contains("agstew"),
            "{rows:#?}"
        );
    }

    #[test]
    fn card_zone_is_sized_for_four_row_cards() {
        let groups = vec![sample_group()];
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        let mut hit = HitMap::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups: &groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                hit = draw_workspace(f, &view);
            })
            .unwrap();
        assert!(!hit.cards.is_empty());
        for c in &hit.cards {
            assert_eq!(c.rect.height, CARD_HEIGHT, "card {}", c.task_id);
        }
    }

    fn tab_row(groups: &[WorkGroupInfo], width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups,
                    active_group_idx: 0,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal: None,
                    context_menu: None,
                    status_notice: None,
                };
                draw_workspace(f, &view);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.width).map(|x| buf[(x, 0)].symbol()).collect()
    }

    #[test]
    fn brand_shows_the_version_only_when_the_group_tabs_still_fit() {
        let version = format!(" agstew v{} ", agstew_proto::build_version());
        let mut g2 = sample_group();
        g2.id = "g2".into();
        g2.name = "second-group".into();
        let groups = vec![sample_group(), g2];

        // Wide: version shown, every tab and `[+]` still visible.
        let row = tab_row(&groups, 160);
        assert!(row.starts_with(&version), "{row}");
        assert!(
            row.contains(" 1:agstew-dev") && row.contains(" 2:second-group") && row.contains("[+]"),
            "{row}"
        );

        // Narrow: the brand falls back to plain `agstew` instead of pushing tabs off.
        let tabs_w: u16 = groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let (name, badge) = group_tab_parts(i, g, true);
                (display_width(&name) + display_width(&badge)) as u16 + 1
            })
            .sum::<u16>()
            + 5;
        let avail_for_long = version.chars().count() as u16 + 1 + tabs_w;
        // The tab area is the full width minus the Detach button (` ⎋ ` + gap = 4 columns) and
        // the notification bell (` 🔔 ` + gap = 5 columns).
        let row = tab_row(&groups, avail_for_long + 9);
        assert!(row.starts_with(&version) && row.contains("[+]"), "{row}");
        let row = tab_row(&groups, avail_for_long + 8);
        assert!(row.starts_with(" agstew   1:agstew-dev"), "{row}");
        assert!(
            row.contains(" 2:second-group") && row.contains("[+]"),
            "{row}"
        );
        assert_eq!(brand_label(10, 200), " agstew ");
    }

    fn draw_rows(
        groups: &[WorkGroupInfo],
        active: usize,
        width: u16,
    ) -> (Vec<String>, ratatui::buffer::Buffer) {
        draw_rows_with(groups, active, width, None)
    }

    fn draw_rows_with(
        groups: &[WorkGroupInfo],
        active: usize,
        width: u16,
        modal: Option<&PromptModal>,
    ) -> (Vec<String>, ratatui::buffer::Buffer) {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        let screens = HashMap::new();
        let prefs = UiPreferences::default();
        terminal
            .draw(|f| {
                let view = RenderView {
                    groups,
                    active_group_idx: active,
                    selected_task_id: None,
                    focused_pane_task_id: None,
                    mode: InputMode::Normal,
                    card_scroll_col: 0,
                    session_page: 0,
                    screens: &screens,
                    selection: None,
                    prefs: &prefs,
                    drag_source: None,
                    drop_preview: None,
                    modal,
                    context_menu: None,
                    status_notice: None,
                };
                draw_workspace(f, &view);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let rows = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect()
            })
            .collect();
        (rows, buf)
    }

    fn note(id: u64, group: &str, task: &str, kind: NotificationKind, open: bool) -> Notification {
        Notification {
            id,
            group_id: group.into(),
            task_id: task.into(),
            task_title: String::new(),
            kind,
            source: agstew_proto::NotificationSource::Steward,
            title: format!("note {id}"),
            body: format!("body of note {id}\nsecond line"),
            created_at_ms: 0,
            status: if open {
                agstew_proto::NotificationStatus::Open
            } else {
                agstew_proto::NotificationStatus::Handled
            },
            handled_by: (!open).then_some(agstew_proto::NotificationHandler::Steward),
            handled_reason: (!open).then(|| "done by Main".to_string()),
            handled_at_ms: (!open).then_some(0),
        }
    }

    /// The `＋ New Task` card's content is centred vertically in its box at every card height
    /// (4 content rows down to 1), never spilling out of it.
    #[test]
    fn plus_card_content_is_vertically_centred() {
        let render = |h: u16| -> Vec<String> {
            let mut terminal = Terminal::new(TestBackend::new(20, h)).unwrap();
            terminal
                .draw(|f| render_plus_card(f, Rect { x: 0, y: 0, width: 20, height: h }))
                .unwrap();
            let buf = terminal.backend().buffer().clone();
            (0..h)
                .map(|y| (0..20).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
                .collect()
        };
        // (card height, row of `＋`, row of `New Task`); rows 0 and h-1 are the border.
        for (h, plus_row, text_row) in [(6u16, 2usize, 3usize), (5, 1, 2), (4, 1, 2), (3, 1, 1)] {
            let rows = render(h);
            let shown = rows.join("\n");
            assert!(rows[0].starts_with('┌') && rows[h as usize - 1].starts_with('└'), "{shown}");
            assert!(rows[plus_row].contains('＋'), "h={h}: ＋ not on row {plus_row}:\n{shown}");
            assert!(rows[text_row].contains("New Task"), "h={h}: text not on row {text_row}:\n{shown}");
            let content: Vec<usize> = (1..h as usize - 1).filter(|&r| !rows[r].trim_matches(|c| c == '│' || c == ' ').is_empty()).collect();
            let blanks_above = content.first().unwrap() - 1;
            let blanks_below = h as usize - 2 - content.last().unwrap();
            assert!(blanks_above <= blanks_below && blanks_below - blanks_above <= 1, "h={h}: not centred:\n{shown}");
        }
        // Too small to draw anything inside: only the border, nothing overflows.
        assert!(render(2).iter().all(|r| !r.contains('＋')));
    }

    #[test]
    fn group_tabs_bell_and_cards_show_open_notifications() {
        let mut alpha = sample_group();
        alpha.name = "alpha".into();
        // A blocked task alone is no longer a `!N` badge: only decisions are.
        alpha.tasks[1].status = TaskStatus::Blocked;
        let mut beta = sample_group();
        beta.id = "g2".into();
        beta.name = "beta".into();
        let (rows, _) = draw_rows(&[alpha.clone(), beta.clone()], 0, 120);
        assert!(rows[0].contains(" 1:alpha  ") && !rows[0].contains('!'), "{}", rows[0]);
        assert!(rows[0].contains(" 🔔    ⎋ ") && !rows[0].contains('●'), "{}", rows[0]);
        assert!(rows.iter().all(|r| !r.contains('✉')), "{rows:#?}");

        // alpha: a decision on t1 and an info on t2 → `!1` only; beta: an info → `●`, also
        // while beta is the group shown; handled ones count for nothing.
        alpha.notifications = vec![
            note(1, "g1", "t1", NotificationKind::Decision, true),
            note(2, "g1", "t2", NotificationKind::Info, true),
        ];
        beta.notifications = vec![
            note(3, "g2", "t1", NotificationKind::Info, true),
            note(4, "g2", "t1", NotificationKind::Decision, false),
        ];
        let groups = vec![alpha.clone(), beta.clone()];
        for active in [0, 1] {
            let (rows, buf) = draw_rows(&groups, active, 120);
            assert!(
                rows[0].contains(" 1:alpha !1 ") && rows[0].contains(" 2:beta ● "),
                "{}",
                rows[0]
            );
            assert!(!rows[0].contains("alpha ●"), "{}", rows[0]);
            // Cell rows: the wide 🔔 is followed by its blank continuation cell.
            assert!(rows[0].contains(" 🔔  3 "), "{}", rows[0]);
            let byte = rows[0].find(" 2:beta ●").unwrap();
            let col = rows[0][..byte].chars().count() as u16 + " 2:beta ".len() as u16;
            assert_eq!(buf[(col, 0)].symbol(), "●");
            assert_eq!(buf[(col, 0)].fg, Color::LightRed);
        }
        // Cards: `!` for a task with an open decision, `●` for infos only.
        let (rows, _) = draw_rows(&groups, 0, 120);
        let text = rows.join("\n");
        assert!(text.contains("! 🏠  t1 · Steward"), "{text}");
        assert!(text.contains("● t2 · "), "{text}");
        assert!(!text.contains("● t3") && !text.contains("! t3"), "{text}");

        // Narrow bar: the dot is dropped before it can push the group name off.
        let mut shown_without_dot = false;
        let mut shown_with_dot = false;
        for width in 30..70 {
            let (rows, _) = draw_rows(&groups, 0, width);
            if rows[0].contains("●") {
                assert!(rows[0].contains(" 2:beta ● "), "{width}: {}", rows[0]);
                shown_with_dot = true;
            } else if rows[0].contains(" 2:beta ") {
                shown_without_dot = true;
            }
        }
        assert!(shown_without_dot && shown_with_dot);
    }

    #[test]
    fn notification_center_lists_by_group_and_shows_the_selection() {
        let mut alpha = sample_group();
        alpha.name = "alpha".into();
        let mut beta = sample_group();
        beta.id = "g2".into();
        beta.name = "beta".into();
        alpha.notifications = vec![note(2, "g1", "t2", NotificationKind::Info, true)];
        beta.notifications = vec![note(5, "g2", "t1", NotificationKind::Decision, true)];
        let groups = vec![alpha.clone(), beta.clone()];
        let panel = NotifPanel {
            handled_tab: false,
            selected_id: Some(5),
            items: vec![alpha.notifications[0].clone(), beta.notifications[0].clone()],
            sticky: Vec::new(),
            detail_scroll: 0,
        };
        let modal = PromptModal::Notifications(panel.clone());
        let (rows, _) = draw_rows_with(&groups, 0, 120, Some(&modal));
        let text = rows.join("\n");
        for want in [" Notifications ", "Open (2)", " Handled ", "1:alpha", "2:beta", "● note 2", "! note 5", "DECISION", "body of note 5", "second line", "Space handled"] {
            assert!(text.contains(want), "{want:?} missing:\n{text}");
        }
        assert!(!text.contains("body of note 2"), "only the selection's text:\n{text}");
        let a = text.find("1:alpha").unwrap();
        let b = text.find("2:beta").unwrap();
        assert!(a < b, "groups in tab order");

        // Handled page: who handled it and why.
        let handled = PromptModal::Notifications(NotifPanel {
            handled_tab: true,
            selected_id: Some(4),
            items: vec![note(4, "g2", "t1", NotificationKind::Decision, false)],
            ..panel
        });
        let (rows, _) = draw_rows_with(&groups, 0, 120, Some(&handled));
        let text = rows.join("\n");
        assert!(text.contains("Handled by steward") && text.contains("done by Main"), "{text}");
        assert!(text.contains("u reopen") && text.contains("✓ note 4"), "{text}");

        let empty = PromptModal::Notifications(NotifPanel::default());
        let (rows, _) = draw_rows_with(&[sample_group()], 0, 120, Some(&empty));
        assert!(rows.join("\n").contains("No open notifications."));
    }
}

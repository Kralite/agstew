//! Headless TUI driver for end-to-end tests and automation.
//!
//! [`HeadlessTui`] runs the exact same [`TuiApp`] state machine, renderer and input handlers as
//! the interactive `agstew` TUI, but draws into an in-memory `ratatui::backend::TestBackend`
//! instead of a real terminal. Tests attach it to a live daemon socket, feed it key / mouse
//! events, and assert on the rendered character grid, hit map and client-side UI state.
//!
//! It stays a pure protocol client: every action still goes through the daemon over UDS.

use super::TuiApp;
use crate::drive::{Action, Target};
use crate::render::{ContextMenu, HitMap, InputMode, PromptModal};
use crate::snapshot;
use agstew_proto::{ScreenSnapshot, WorkGroupInfo};
use agstew_server::UdsClient;
use anyhow::{anyhow, bail, Result};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{backend::TestBackend, buffer::Buffer, layout::Rect, style::Color, Terminal};
use std::path::Path;
use std::time::{Duration, Instant};

use snapshot::cell_width;

/// How an observer attaches (see [`HeadlessTui::observe`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observe {
    /// Only observe: every request that would change daemon state is refused client-side,
    /// and input events are rejected.
    ReadOnly,
    /// Input actions are sent for real (keys, clicks, …) but the observer still adds no
    /// implicit side effects of its own (no PTY resize, no WorkGroup creation).
    Driven,
}

pub struct HeadlessTui {
    app: TuiApp,
    terminal: Terminal<TestBackend>,
}

impl HeadlessTui {
    /// Attach to a running daemon exactly like `agstew tui --dir <initial_dir>` would
    /// (creating a default WorkGroup when none exists) and render the first frame.
    pub async fn attach(socket_path: &Path, initial_dir: &str, width: u16, height: u16) -> Result<Self> {
        let client = UdsClient::connect(socket_path).await?;
        let app = TuiApp::new(socket_path.to_path_buf(), client, initial_dir.to_string()).await?;
        let terminal = Terminal::new(TestBackend::new(width, height))?;
        let mut me = Self { app, terminal };
        me.tick().await?;
        Ok(me)
    }

    /// Attach as an observer (`agstew screenshot`): unlike [`Self::attach`], never creates a
    /// WorkGroup and never resizes PTYs; in [`Observe::ReadOnly`] mode nothing but read-only
    /// requests ever reaches the daemon.
    pub async fn observe(
        socket_path: &Path,
        mode: Observe,
        width: u16,
        height: u16,
    ) -> Result<Self> {
        let client = UdsClient::connect(socket_path).await?;
        let read_only = mode == Observe::ReadOnly;
        let app =
            TuiApp::with_options(socket_path.to_path_buf(), client, None, true, read_only).await?;
        let terminal = Terminal::new(TestBackend::new(width, height))?;
        let mut me = Self { app, terminal };
        me.tick().await?;
        Ok(me)
    }

    /// Show group `idx` (client-side, like pressing its number), then re-render.
    pub async fn select_group(&mut self, idx: usize) -> Result<()> {
        if idx >= self.app.groups.len() {
            bail!("no WorkGroup #{idx}");
        }
        self.app.active_group_idx = idx;
        self.app.card_scroll_col = 0;
        self.app.session_page = 0;
        self.app.selected_task_id = None;
        self.app.focused_pane_task_id = None;
        self.tick().await
    }

    /// Requests a read-only observer refused to send (each as its `Debug` form).
    pub fn refused_requests(&self) -> &[String] {
        &self.app.refused
    }

    /// The last rendered frame.
    pub fn buffer(&self) -> &Buffer {
        self.terminal.backend().buffer()
    }

    /// Run one scripted action. Waits re-render until the text (dis)appears or `timeout`
    /// passes; the poll interval only paces re-rendering, the condition is what ends the wait.
    pub async fn run_action(&mut self, action: &Action, timeout: Duration) -> Result<()> {
        match action {
            Action::Keys(keys) => {
                for (code, mods) in keys {
                    self.key_mod(*code, *mods).await?;
                }
            }
            Action::Type(text) => self.type_text(text).await?,
            Action::Click(t) => {
                let (x, y) = self.resolve(t)?;
                self.click(x, y).await?;
            }
            Action::RightClick(t) => {
                let (x, y) = self.resolve(t)?;
                self.right_click(x, y).await?;
                self.mouse(
                    MouseEventKind::Up(MouseButton::Right),
                    x,
                    y,
                    KeyModifiers::NONE,
                )
                .await?;
            }
            Action::Drag(a, b) => {
                let (from, to) = (self.resolve(a)?, self.resolve(b)?);
                self.drag(from, to).await?;
            }
            Action::Scroll { up, at } => {
                let (x, y) = self.resolve(at)?;
                let kind = if *up {
                    MouseEventKind::ScrollUp
                } else {
                    MouseEventKind::ScrollDown
                };
                self.mouse(kind, x, y, KeyModifiers::NONE).await?;
            }
            Action::Resize(w, h) => self.resize(*w, *h).await?,
            Action::Wait(text) | Action::WaitGone(text) => {
                let want = matches!(action, Action::Wait(_));
                let deadline = Instant::now() + timeout;
                loop {
                    self.tick().await?;
                    if self.contains(text) == want {
                        break;
                    }
                    if Instant::now() >= deadline {
                        bail!(
                            "timed out after {:.1}s waiting for {:?} to {} the screen",
                            timeout.as_secs_f32(),
                            text,
                            if want { "appear on" } else { "leave" }
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
        Ok(())
    }

    fn resolve(&self, t: &Target) -> Result<(u16, u16)> {
        let (w, h) = self.size();
        match t {
            Target::At(x, y) if *x < w && *y < h => Ok((*x, *y)),
            Target::At(x, y) => bail!("cell {x},{y} is outside the {w}x{h} screen"),
            Target::Text(text) => self.find(text).ok_or_else(|| {
                anyhow!("{text:?} is not on screen (add `wait:{text}` before acting on it)")
            }),
        }
    }

    /// One event-loop iteration without input: refresh daemon state + PTY screens, then draw.
    /// Two passes so PTY resizes triggered by the new layout are reflected in the screens.
    pub async fn tick(&mut self) -> Result<()> {
        for _ in 0..2 {
            self.app.refresh_logging_errors().await;
            self.app.draw_frame(&mut self.terminal)?;
        }
        Ok(())
    }

    /// Feed one raw crossterm event through the real dispatcher, then refresh and redraw.
    pub async fn event(&mut self, ev: Event) -> Result<()> {
        if self.app.read_only && !matches!(ev, Event::Resize(..)) {
            bail!("read-only observer: input actions are not allowed");
        }
        self.app.dispatch_event(ev).await;
        self.tick().await
    }

    pub async fn key(&mut self, code: KeyCode) -> Result<()> {
        self.key_mod(code, KeyModifiers::NONE).await
    }

    pub async fn key_mod(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Result<()> {
        self.event(Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }))
        .await
    }

    /// Type each character of `text` as an individual key press.
    pub async fn type_text(&mut self, text: &str) -> Result<()> {
        for ch in text.chars() {
            let mods = if ch.is_ascii_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            self.key_mod(KeyCode::Char(ch), mods).await?;
        }
        Ok(())
    }

    pub async fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16, modifiers: KeyModifiers) -> Result<()> {
        self.event(Event::Mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers,
        }))
        .await
    }

    /// Left click (press + release) at a cell.
    pub async fn click(&mut self, x: u16, y: u16) -> Result<()> {
        self.mouse(MouseEventKind::Down(MouseButton::Left), x, y, KeyModifiers::NONE)
            .await?;
        self.mouse(MouseEventKind::Up(MouseButton::Left), x, y, KeyModifiers::NONE)
            .await
    }

    pub async fn right_click(&mut self, x: u16, y: u16) -> Result<()> {
        self.mouse(MouseEventKind::Down(MouseButton::Right), x, y, KeyModifiers::NONE)
            .await
    }

    /// Left-button drag from `from` to `to` (press, a few intermediate moves, release).
    pub async fn drag(&mut self, from: (u16, u16), to: (u16, u16)) -> Result<()> {
        self.mouse(MouseEventKind::Down(MouseButton::Left), from.0, from.1, KeyModifiers::NONE)
            .await?;
        let mid = ((from.0 + to.0) / 2, (from.1 + to.1) / 2);
        for (x, y) in [mid, to] {
            self.mouse(MouseEventKind::Drag(MouseButton::Left), x, y, KeyModifiers::NONE)
                .await?;
        }
        self.mouse(MouseEventKind::Up(MouseButton::Left), to.0, to.1, KeyModifiers::NONE)
            .await
    }

    /// Resize the virtual terminal (equivalent to the user resizing their terminal window).
    pub async fn resize(&mut self, width: u16, height: u16) -> Result<()> {
        self.terminal.backend_mut().resize(width, height);
        self.terminal.resize(Rect::new(0, 0, width, height))?;
        self.event(Event::Resize(width, height)).await
    }

    pub fn size(&self) -> (u16, u16) {
        let area = self.terminal.backend().buffer().area;
        (area.width, area.height)
    }

    /// Rendered screen as text lines. Wide glyphs (emoji / CJK) occupy one `char` in the
    /// output even though they cover two terminal cells, so substring assertions read naturally.
    pub fn lines(&self) -> Vec<String> {
        snapshot::buffer_lines(self.terminal.backend().buffer())
    }

    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.lines().iter().any(|l| l.contains(needle))
    }

    /// Terminal cell coordinates `(x, y)` of the first occurrence of `needle`.
    pub fn find(&self, needle: &str) -> Option<(u16, u16)> {
        let buf = self.terminal.backend().buffer();
        let area = buf.area;
        for y in 0..area.height {
            // Map each char of the visual line back to its starting cell column.
            let mut chars: Vec<(u16, String)> = Vec::new();
            let mut x = 0;
            while x < area.width {
                let sym = buf[(x, y)].symbol().to_string();
                let w = cell_width(&sym);
                chars.push((x, sym));
                x += w.max(1);
            }
            let joined: String = chars.iter().map(|(_, s)| s.as_str()).collect();
            if let Some(byte_idx) = joined.find(needle) {
                let mut acc = 0usize;
                for (cx, s) in &chars {
                    if acc >= byte_idx {
                        return Some((*cx, y));
                    }
                    acc += s.len();
                }
            }
        }
        None
    }

    /// Foreground color of a rendered cell (for asserting border / status highlighting).
    pub fn fg_at(&self, x: u16, y: u16) -> Color {
        self.terminal.backend().buffer()[(x, y)].fg
    }

    /// Whether the cell at (x, y) is part of a picture (half blocks paint RGB backgrounds,
    /// which pane text drawn from a vt100 screen of the fake agents never uses).
    ///
    /// The cell right after a wide character does not count: ratatui never sends it (a terminal
    /// covers it with the character), so the in-memory backend keeps what an earlier frame drew
    /// there, e.g. a picture that has since been replaced by CJK text.
    pub fn picture_at(&self, x: u16, y: u16) -> bool {
        let buf = self.terminal.backend().buffer();
        if x > 0 && ratatui::text::Span::raw(buf[(x - 1, y)].symbol()).width() > 1 {
            return false;
        }
        matches!(buf[(x, y)].bg, Color::Rgb(..))
    }

    pub fn hit_map(&self) -> &HitMap {
        &self.app.last_hit
    }

    pub fn groups(&self) -> &[WorkGroupInfo] {
        &self.app.groups
    }

    pub fn active_group(&self) -> Option<&WorkGroupInfo> {
        self.app.active_group()
    }

    pub fn active_group_idx(&self) -> usize {
        self.app.active_group_idx
    }

    pub fn mode(&self) -> InputMode {
        self.app.mode
    }

    pub fn modal(&self) -> Option<&PromptModal> {
        self.app.modal.as_ref()
    }

    pub fn context_menu(&self) -> Option<&ContextMenu> {
        self.app.context_menu.as_ref()
    }

    pub fn selected_task(&self) -> Option<&str> {
        self.app.selected_task_id.as_deref()
    }

    pub fn focused_pane(&self) -> Option<&str> {
        self.app.focused_pane_task_id.as_deref()
    }

    pub fn status_notice(&self) -> Option<&str> {
        self.app.status_notice.as_deref()
    }

    pub fn screen(&self, task_id: &str) -> Option<&ScreenSnapshot> {
        self.app.screens.get(task_id)
    }

    /// The picture overlay (`agstew show`, or a click on an inline picture), when open.
    pub fn image_overlay(&self) -> Option<&crate::image_preview::ImageOverlay> {
        self.app.image_overlay.as_ref()
    }

    /// The text selection in a pane, when there is one.
    pub fn selection(&self) -> Option<&crate::clipboard::PaneSelection> {
        self.app.selection.as_ref()
    }

    pub fn should_quit(&self) -> bool {
        self.app.should_quit
    }

    /// Disable OS clipboard side effects (`pbcopy` / OSC 52) for selection tests.
    pub fn disable_auto_copy(&mut self) {
        self.app.prefs.auto_copy_selection = false;
    }
}

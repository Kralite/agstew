//! Headless TUI driver for end-to-end tests and automation.
//!
//! [`HeadlessTui`] runs the exact same [`TuiApp`] state machine, renderer and input handlers as
//! the interactive `agstew` TUI, but draws into an in-memory `ratatui::backend::TestBackend`
//! instead of a real terminal. Tests attach it to a live daemon socket, feed it key / mouse
//! events, and assert on the rendered character grid, hit map and client-side UI state.
//!
//! It stays a pure protocol client: every action still goes through the daemon over UDS.

use super::TuiApp;
use crate::render::{ContextMenu, HitMap, InputMode, PromptModal};
use agstew_proto::{ScreenSnapshot, WorkGroupInfo};
use agstew_server::UdsClient;
use anyhow::Result;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::{backend::TestBackend, layout::Rect, style::Color, text::Span, Terminal};
use std::path::Path;

/// Display width of a buffer cell symbol, measured exactly like ratatui lays it out.
fn cell_width(sym: &str) -> u16 {
    Span::raw(sym).width() as u16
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
        let buf = self.terminal.backend().buffer();
        let area = buf.area;
        let mut out = Vec::with_capacity(area.height as usize);
        for y in 0..area.height {
            let mut line = String::new();
            let mut x = 0;
            while x < area.width {
                let sym = buf[(x, y)].symbol();
                line.push_str(sym);
                let w = cell_width(sym);
                x += w.max(1);
            }
            out.push(line.trim_end().to_string());
        }
        out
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

    pub fn should_quit(&self) -> bool {
        self.app.should_quit
    }

    /// Disable OS clipboard side effects (`pbcopy` / OSC 52) for selection tests.
    pub fn disable_auto_copy(&mut self) {
        self.app.prefs.auto_copy_selection = false;
    }
}

//! Image preview overlay (`agstew show <file>`).
//!
//! Child panes cannot show images: their output goes through a vt100 screen and is redrawn by
//! ratatui, so inline-image escape sequences are dropped, and their PTYs report no pixel size.
//! The TUI therefore draws the picture itself, on the outer terminal, with
//! [`ratatui_image`]. The graphics protocol and the font's pixel size are found once, when the
//! TUI starts, by [`crate::image_detect`]: one query to the terminal (kitty graphics,
//! `XTVERSION`, sixel in DA1, `CSI 16 t` cell size in device pixels, HiDPI included), then the
//! protocol from the environment (`TERM_PROGRAM=WezTerm` / `iTerm.app` → iTerm2, tmux), else
//! from the terminal's `XTVERSION` name (WezTerm & co. → iTerm2, also over SSH), else from its
//! replies (kitty, sixel), else unicode half blocks. The cell size: `CSI 16 t`, else the window's
//! pixel size, else [`DEFAULT_CELL_PX`].
//! `AGSTEW_IMAGE_PROTOCOL` (`kitty` / `iterm2` / `sixel` / `halfblocks`) overrides the protocol,
//! `AGSTEW_IMAGE_CELL_PX` (`WxH`) the cell size.
//!
//! PNG and JPEG are decoded in process; other formats (SVG…) go through the `transform` helper
//! of an enabled plugin (`inline-image`), asked for the pixel size of the overlay
//! ([`crate::image_load`]).

use crate::image_detect;
use crate::inline::decoration::{self, Prepared};
use crate::raw_image::{self, RawImage};
use agstew_proto::TransformSpec;
use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
    Frame,
};
use ratatui_image::picker::{Picker, ProtocolType};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Kitty image ids of the overlay (apart from the inline pictures').
static NEXT_KITTY_ID: AtomicU32 = AtomicU32::new(0x00A7_0000);
/// Each prepared overlay picture gets its own id ([`RawImage::id`]).
static NEXT_PICTURE: AtomicU64 = AtomicU64::new(1);

/// Environment variable that forces a graphics protocol.
pub const ENV_IMAGE_PROTOCOL: &str = "AGSTEW_IMAGE_PROTOCOL";
/// Environment variable that sets the terminal's cell size in pixels (`WxH`, e.g. `17x34`),
/// for terminals that report none (or a wrong one).
pub const ENV_IMAGE_CELL_PX: &str = "AGSTEW_IMAGE_CELL_PX";
/// Cell size assumed when the terminal reports none: a Retina-sized cell, so that pictures
/// are rendered with enough pixels (a smaller real cell only scales them down).
pub const DEFAULT_CELL_PX: (u16, u16) = (16, 32);
/// Cell size of the headless TUI (half blocks only need about 2 pixels per cell).
const HALFBLOCKS_CELL_PX: (u16, u16) = (10, 20);

/// How the TUI gets its [`Picker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerSource {
    /// A real terminal: query it once, when the TUI starts (outside any synchronized update:
    /// a terminal holds its answers until such an update ends).
    Query,
    /// No terminal to ask (headless TUI): unicode half blocks.
    Halfblocks,
}

/// A picker and how it was found (logged by the TUI).
pub struct PickerProbe {
    pub picker: Picker,
    /// How the protocol was chosen (`AGSTEW_IMAGE_PROTOCOL`, `TERM_PROGRAM=WezTerm`,
    /// `XTVERSION WezTerm …`, `kitty graphics reply`, …).
    pub protocol_source: String,
    /// Where the cell size came from: `AGSTEW_IMAGE_CELL_PX`, `CSI 16t`, `TIOCGWINSZ`,
    /// `default`, `halfblocks`.
    pub cell_source: &'static str,
    /// Time spent asking the terminal.
    pub elapsed: std::time::Duration,
}

impl PickerProbe {
    pub fn describe(&self) -> String {
        let (w, h) = self.picker.font_size();
        format!(
            "image protocol {} ({}), cell {w}x{h} px ({}), terminal asked in {:.1} ms",
            protocol_name(self.picker.protocol_type()),
            self.protocol_source,
            self.cell_source,
            self.elapsed.as_secs_f64() * 1000.0
        )
    }
}

/// `WxH` (pixels, both > 0).
pub fn parse_cell_px(s: &str) -> Option<(u16, u16)> {
    let (w, h) = s.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

/// The cell size from the window's pixel size (`TIOCGWINSZ`), when the terminal fills it in.
pub fn window_cell_px() -> Option<(u16, u16)> {
    let ws = crossterm::terminal::window_size().ok()?;
    if ws.width == 0 || ws.height == 0 || ws.columns == 0 || ws.rows == 0 {
        return None;
    }
    Some((ws.width / ws.columns, ws.height / ws.rows)).filter(|(w, h)| *w > 0 && *h > 0)
}

/// The cell size to use: the environment override, else the terminal's answer to `CSI 16t`,
/// else the window's pixel size, else `fallback`.
pub fn resolve_cell_px(
    env: Option<&str>,
    queried: Option<(u16, u16)>,
    window: Option<(u16, u16)>,
    fallback: ((u16, u16), &'static str),
) -> ((u16, u16), &'static str) {
    if let Some(px) = env.and_then(parse_cell_px) {
        return (px, ENV_IMAGE_CELL_PX);
    }
    if let Some(px) = queried.filter(|(w, h)| *w > 0 && *h > 0) {
        return (px, "CSI 16t");
    }
    if let Some(px) = window {
        return (px, "TIOCGWINSZ");
    }
    fallback
}

/// A picker for `protocol` with `cell` pixel cells.
pub fn picker_with(protocol: ProtocolType, cell: (u16, u16)) -> Picker {
    #[allow(deprecated)] // the only constructor that takes a cell size
    let mut picker = Picker::from_fontsize(cell);
    picker.set_protocol_type(protocol);
    picker
}

fn forced_protocol() -> Option<ProtocolType> {
    match std::env::var(ENV_IMAGE_PROTOCOL).ok()?.to_ascii_lowercase().as_str() {
        "kitty" => Some(ProtocolType::Kitty),
        "iterm2" | "iterm" => Some(ProtocolType::Iterm2),
        "sixel" => Some(ProtocolType::Sixel),
        "halfblocks" | "blocks" => Some(ProtocolType::Halfblocks),
        _ => None,
    }
}

/// Build the picker: query the terminal (or not), choose the protocol
/// ([`image_detect::decide`]: `AGSTEW_IMAGE_PROTOCOL` first) and resolve the cell size
/// (`AGSTEW_IMAGE_CELL_PX` first).
pub fn make_picker(source: PickerSource) -> PickerProbe {
    let env = |k: &str| std::env::var(k).ok();
    let env_cell = env(ENV_IMAGE_CELL_PX);
    let t0 = std::time::Instant::now();
    let (protocol, protocol_source, queried, window, fallback) = match source {
        PickerSource::Query => {
            let replies = image_detect::query_terminal(image_detect::is_tmux(&env));
            let (protocol, why) =
                image_detect::decide(forced_protocol(), image_detect::env_protocol(&env), replies.as_ref());
            let queried = replies.and_then(|r| r.cell);
            (protocol, why, queried, window_cell_px(), (DEFAULT_CELL_PX, "default"))
        }
        PickerSource::Halfblocks => {
            let (protocol, why) = match forced_protocol() {
                Some(p) => (p, ENV_IMAGE_PROTOCOL.to_string()),
                None => (ProtocolType::Halfblocks, "headless".to_string()),
            };
            (protocol, why, None, None, (HALFBLOCKS_CELL_PX, "halfblocks"))
        }
    };
    let elapsed = t0.elapsed();
    let (cell, cell_source) = resolve_cell_px(env_cell.as_deref(), queried, window, fallback);
    let picker = picker_with(protocol, cell);
    PickerProbe { picker, protocol_source, cell_source, elapsed }
}

pub fn protocol_name(p: ProtocolType) -> &'static str {
    match p {
        ProtocolType::Halfblocks => "halfblocks",
        ProtocolType::Sixel => "sixel",
        ProtocolType::Kitty => "kitty",
        ProtocolType::Iterm2 => "iterm2",
    }
}

/// The open preview overlay.
pub struct ImageOverlay {
    pub path: PathBuf,
    pub title: String,
    /// The picture fitted to the overlay (or why it could not be shown), drawn like an inline
    /// picture: iTerm2 / sixel next to ratatui's buffer, sent once ([`crate::raw_image`]).
    state: std::result::Result<Prepared, String>,
    /// Cells of the image area it was prepared for (prepared again when the overlay changes size).
    prepared_for: (u16, u16),
    /// Id of the prepared picture.
    picture: u64,
    kitty_id: Option<u32>,
    transforms: Vec<TransformSpec>,
    pub protocol: ProtocolType,
}

/// Outer rectangle of the overlay: about 80% of the screen, centered.
pub fn overlay_rect(area: Rect) -> Rect {
    let w = (area.width as u32 * 4 / 5).max(20).min(area.width as u32) as u16;
    let h = (area.height as u32 * 4 / 5).max(6).min(area.height as u32) as u16;
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

/// The image area inside the overlay's border.
fn inner_rect(area: Rect) -> Rect {
    Block::default().borders(Borders::ALL).inner(overlay_rect(area))
}

impl ImageOverlay {
    /// Load `path` for a screen of `screen` cells.
    pub fn open(picker: &Picker, path: PathBuf, screen: Rect, transforms: &[TransformSpec]) -> Self {
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let mut me = Self {
            path,
            title,
            state: Err(String::new()),
            prepared_for: (0, 0),
            picture: 0,
            kitty_id: None,
            transforms: transforms.to_vec(),
            protocol: picker.protocol_type(),
        };
        me.load(picker, screen);
        me
    }

    /// Prepare the picture for the image area of `screen` (the transform, when there is one, is
    /// asked for the area's real pixel size); returns the kitty image to delete, if any.
    fn load(&mut self, picker: &Picker, screen: Rect) -> Option<u32> {
        let inner = inner_rect(screen);
        let cells = (inner.width.max(1), inner.height.max(1));
        let old = self.kitty_id.take();
        self.kitty_id = (picker.protocol_type() == ProtocolType::Kitty).then(|| NEXT_KITTY_ID.fetch_add(1, Ordering::Relaxed));
        self.prepared_for = cells;
        self.picture = NEXT_PICTURE.fetch_add(1, Ordering::Relaxed);
        self.state = decoration::prepare(picker, &self.path, &self.transforms, None, cells, self.kitty_id).map(|(p, _)| p);
        old
    }

    /// Prepare the picture again when the overlay changed size (terminal resize); returns the
    /// kitty image to delete, if any.
    pub fn refit(&mut self, picker: &Picker, screen: Rect) -> Option<u32> {
        let inner = inner_rect(screen);
        if (inner.width.max(1), inner.height.max(1)) != self.prepared_for {
            return self.load(picker, screen);
        }
        None
    }

    /// The kitty image id to delete when the overlay closes.
    pub fn kitty_image_id(&self) -> Option<u32> {
        self.kitty_id
    }

    /// Draw the overlay on top of whatever the frame already holds; returns its picture when it
    /// is written next to the buffer (or tracked: kitty).
    pub fn draw(&mut self, f: &mut Frame<'_>) -> Option<RawImage> {
        let outer = overlay_rect(f.area());
        f.render_widget(Clear, outer);
        let title = format!(" {} ", self.title);
        let hint = format!(" Esc/q close · {} ", protocol_name(self.protocol));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan))
            .title(Line::from(title).style(Style::default().add_modifier(Modifier::BOLD)))
            .title_bottom(Line::from(hint).alignment(Alignment::Right));
        let inner = block.inner(outer);
        f.render_widget(block, outer);
        match &self.state {
            Ok(prep) => {
                let size = prep.area;
                let area = Rect {
                    x: inner.x + inner.width.saturating_sub(size.width) / 2,
                    y: inner.y + inner.height.saturating_sub(size.height) / 2,
                    width: size.width.min(inner.width),
                    height: size.height.min(inner.height),
                };
                prep.draw(f, area, raw_image::id_of(&("overlay", self.picture)))
            }
            Err(msg) => {
                let p = Paragraph::new(format!("Cannot show {}:\n{msg}", self.path.display()))
                    .style(Style::default().fg(Color::Red))
                    .wrap(ratatui::widgets::Wrap { trim: false });
                f.render_widget(p, inner);
                None
            }
        }
    }
}

/// Escape sequence that deletes a kitty image and frees its data.
pub fn kitty_delete_sequence(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_size_comes_from_env_then_query_then_window_then_default() {
        let fb = (DEFAULT_CELL_PX, "default");
        assert_eq!(parse_cell_px("17x34"), Some((17, 34)));
        assert_eq!(parse_cell_px(" 8 X 16 "), Some((8, 16)));
        assert_eq!(parse_cell_px("0x16"), None);
        assert_eq!(parse_cell_px("big"), None);
        assert_eq!(resolve_cell_px(Some("9x18"), Some((17, 34)), Some((8, 16)), fb), ((9, 18), ENV_IMAGE_CELL_PX));
        assert_eq!(resolve_cell_px(Some("junk"), Some((17, 34)), Some((8, 16)), fb), ((17, 34), "CSI 16t"));
        assert_eq!(resolve_cell_px(None, Some((0, 0)), Some((8, 16)), fb), ((8, 16), "TIOCGWINSZ"));
        assert_eq!(resolve_cell_px(None, None, None, fb), ((16, 32), "default"));
        let p = picker_with(ProtocolType::Iterm2, (17, 34));
        assert_eq!((p.protocol_type(), p.font_size()), (ProtocolType::Iterm2, (17, 34)));
    }

    #[test]
    fn overlay_is_centered_and_about_eighty_percent() {
        let r = overlay_rect(Rect::new(0, 0, 100, 50));
        assert_eq!(r, Rect::new(10, 5, 80, 40));
    }
}

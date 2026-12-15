//! Image preview overlay (`agstew show <file>`).
//!
//! Child panes cannot show images: their output goes through a vt100 screen and is redrawn by
//! ratatui, so inline-image escape sequences are dropped, and their PTYs report no pixel size.
//! The TUI therefore draws the picture itself, on the outer terminal, with
//! [`ratatui_image`]: the graphics protocol and the font's pixel size come from
//! [`Picker::from_query_stdio`] (environment first: `TERM_PROGRAM=WezTerm` / `iTerm.app` →
//! iTerm2, tmux; then terminal queries: kitty graphics, sixel in DA1, `CSI 16 t` cell size),
//! falling back to unicode half blocks when nothing answers. `AGSTEW_IMAGE_PROTOCOL`
//! (`kitty` / `iterm2` / `sixel` / `halfblocks`) overrides the protocol.
//!
//! PNG and JPEG are decoded in process; other formats (SVG…) go through the `transform` helper
//! of an enabled plugin (`inline-image`), asked for the pixel size of the overlay
//! ([`crate::image_load`]).

use crate::image_load;
use agstew_proto::TransformSpec;
use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
    Frame,
};
use ratatui_image::{
    picker::{Picker, ProtocolType},
    protocol::{StatefulProtocol, StatefulProtocolType},
    FilterType, Resize, StatefulImage,
};
use std::path::PathBuf;

/// Environment variable that forces a graphics protocol.
pub const ENV_IMAGE_PROTOCOL: &str = "AGSTEW_IMAGE_PROTOCOL";

/// How the TUI gets its [`Picker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerSource {
    /// A real terminal: query it (once, when the first image is shown).
    Query,
    /// No terminal to ask (headless TUI): unicode half blocks.
    Halfblocks,
}

/// Build the picker: query the terminal (or not), then apply `AGSTEW_IMAGE_PROTOCOL`.
pub fn make_picker(source: PickerSource) -> Picker {
    let mut picker = match source {
        PickerSource::Query => Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks()),
        PickerSource::Halfblocks => Picker::halfblocks(),
    };
    if let Ok(forced) = std::env::var(ENV_IMAGE_PROTOCOL) {
        let proto = match forced.to_ascii_lowercase().as_str() {
            "kitty" => Some(ProtocolType::Kitty),
            "iterm2" | "iterm" => Some(ProtocolType::Iterm2),
            "sixel" => Some(ProtocolType::Sixel),
            "halfblocks" | "blocks" => Some(ProtocolType::Halfblocks),
            _ => None,
        };
        if let Some(p) = proto {
            picker.set_protocol_type(p);
        }
    }
    picker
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
    /// The decoded image (or why it could not be shown).
    state: std::result::Result<StatefulProtocol, String>,
    /// Pixel box a transformed image was made for (made again when the overlay changes size).
    transformed_box: Option<(u32, u32)>,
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

fn pixel_box(picker: &Picker, inner: Rect) -> (u32, u32) {
    let (fw, fh) = picker.font_size();
    (
        (inner.width as u32 * fw as u32).max(1),
        (inner.height as u32 * fh as u32).max(1),
    )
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
            transformed_box: None,
            transforms: transforms.to_vec(),
            protocol: picker.protocol_type(),
        };
        me.load(picker, screen);
        me
    }

    fn load(&mut self, picker: &Picker, screen: Rect) {
        let px = pixel_box(picker, inner_rect(screen));
        self.transformed_box = image_load::pick_transform(&self.path, &self.transforms).map(|_| px);
        self.state = image_load::load(&self.path, &self.transforms, px)
            .map(|img| picker.new_resize_protocol(img))
            .map_err(|e| format!("{e:#}"));
    }

    /// Transform the image again when the overlay's pixel box changed (terminal resize).
    pub fn refit(&mut self, picker: &Picker, screen: Rect) {
        if let Some(old) = self.transformed_box {
            if old != pixel_box(picker, inner_rect(screen)) {
                self.load(picker, screen);
            }
        }
    }

    /// The kitty image id to delete when the overlay closes.
    pub fn kitty_image_id(&self) -> Option<u32> {
        match self.state.as_ref().ok()?.protocol_type() {
            StatefulProtocolType::Kitty(k) => Some(k.unique_id),
            _ => None,
        }
    }

    /// Draw the overlay on top of whatever the frame already holds.
    pub fn draw(&mut self, f: &mut Frame<'_>) {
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
        match self.state.as_mut() {
            Ok(proto) => {
                let resize = Resize::Fit(Some(FilterType::Triangle));
                let size = proto.size_for(resize.clone(), inner);
                let area = Rect {
                    x: inner.x + inner.width.saturating_sub(size.width) / 2,
                    y: inner.y + inner.height.saturating_sub(size.height) / 2,
                    width: size.width.min(inner.width),
                    height: size.height.min(inner.height),
                };
                f.render_stateful_widget(StatefulImage::default().resize(resize), area, proto);
            }
            Err(msg) => {
                let p = Paragraph::new(format!("Cannot show {}:\n{msg}", self.path.display()))
                    .style(Style::default().fg(Color::Red))
                    .wrap(ratatui::widgets::Wrap { trim: false });
                f.render_widget(p, inner);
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
    fn overlay_is_centered_and_about_eighty_percent() {
        let r = overlay_rect(Rect::new(0, 0, 100, 50));
        assert_eq!(r, Rect::new(10, 5, 80, 40));
    }
}

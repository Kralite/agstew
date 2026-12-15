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
//! SVG is rendered in-process with `resvg` (system fonts through `fontdb`, so CJK text works),
//! at the pixel size of the overlay, on a white page.

use anyhow::{anyhow, bail, Context, Result};
use image::{DynamicImage, RgbaImage};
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
use resvg::{tiny_skia, usvg};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// File extensions `agstew show` accepts (lowercase).
pub const SUPPORTED_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg", "svgz"];

/// Largest side (pixels) an SVG is rasterized to.
const SVG_MAX_SIDE: u32 = 4096;

/// Environment variable that forces a graphics protocol.
pub const ENV_IMAGE_PROTOCOL: &str = "AGSTEW_IMAGE_PROTOCOL";

fn is_svg(path: &Path) -> bool {
    matches!(extension(path).as_deref(), Some("svg" | "svgz"))
}

fn extension(path: &Path) -> Option<String> {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// Refuse a path `agstew show` cannot display (missing, a directory, unknown extension).
pub fn check_supported(path: &Path) -> Result<()> {
    let meta = std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a file", path.display());
    }
    match extension(path) {
        Some(ext) if SUPPORTED_EXTENSIONS.contains(&ext.as_str()) => Ok(()),
        _ => bail!(
            "unsupported image type: {} (supported: {})",
            path.display(),
            SUPPORTED_EXTENSIONS.join(", ")
        ),
    }
}

/// System fonts, loaded once per process (takes a moment).
fn font_db() -> Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        // Generic families map to fonts that also cover CJK, when the system has one; any other
        // missing glyph is found by usvg's per-character fallback over every loaded face.
        let has = |name: &str| {
            db.faces().any(|f| f.families.iter().any(|(n, _)| n == name))
        };
        let cjk_sans = [
            "PingFang SC",
            "Hiragino Sans GB",
            "Heiti SC",
            "STHeiti",
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
            "Microsoft YaHei",
        ]
        .into_iter()
        .find(|n| has(n));
        let cjk_serif = ["Songti SC", "STSong", "Noto Serif CJK SC", "Source Han Serif SC"]
            .into_iter()
            .find(|n| has(n));
        if let Some(sans) = cjk_sans {
            db.set_sans_serif_family(sans);
        }
        if let Some(serif) = cjk_serif.or(cjk_sans) {
            db.set_serif_family(serif);
        }
        Arc::new(db)
    })
    .clone()
}

/// Rasterize an SVG so that it fits `max_px` (keeping its aspect ratio, scaling up or down),
/// on a white page.
pub fn render_svg(data: &[u8], resources_dir: Option<&Path>, max_px: (u32, u32)) -> Result<RgbaImage> {
    let opt = usvg::Options {
        resources_dir: resources_dir.map(Path::to_path_buf),
        font_family: "sans-serif".to_string(),
        ..usvg::Options::default()
    };
    let db = font_db();
    let resolver = usvg::FontdbResolver::new(move || db);
    let resolvers = usvg::Resolvers {
        font: &resolver,
        ..usvg::Resolvers::default()
    };
    let tree = usvg::Tree::from_data(data, &opt, &resolvers).map_err(|e| anyhow!("invalid SVG: {e}"))?;
    let size = tree.size();
    let (w, h) = (size.width().max(1.0), size.height().max(1.0));
    let box_w = max_px.0.clamp(1, SVG_MAX_SIDE) as f32;
    let box_h = max_px.1.clamp(1, SVG_MAX_SIDE) as f32;
    let scale = (box_w / w).min(box_h / h);
    let pw = ((w * scale).round() as u32).clamp(1, SVG_MAX_SIDE);
    let ph = ((h * scale).round() as u32).clamp(1, SVG_MAX_SIDE);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| anyhow!("SVG too large"))?;
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // The page is opaque, so premultiplied and straight RGBA are the same bytes.
    RgbaImage::from_raw(pw, ph, pixmap.take()).ok_or_else(|| anyhow!("SVG raster size mismatch"))
}

/// Decode an image file; an SVG is rasterized to fit `max_px`.
pub fn load_image(path: &Path, max_px: (u32, u32)) -> Result<DynamicImage> {
    check_supported(path)?;
    if is_svg(path) {
        let data = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        return Ok(DynamicImage::ImageRgba8(render_svg(&data, path.parent(), max_px)?));
    }
    image::ImageReader::open(path)
        .with_context(|| format!("cannot open {}", path.display()))?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("cannot decode {}", path.display()))
}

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
    /// Pixel box the current SVG raster was made for (re-rendered when the overlay changes size).
    svg_box: Option<(u32, u32)>,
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
    pub fn open(picker: &Picker, path: PathBuf, screen: Rect) -> Self {
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let mut me = Self {
            path,
            title,
            state: Err(String::new()),
            svg_box: None,
            protocol: picker.protocol_type(),
        };
        me.load(picker, screen);
        me
    }

    fn load(&mut self, picker: &Picker, screen: Rect) {
        let px = pixel_box(picker, inner_rect(screen));
        self.svg_box = is_svg(&self.path).then_some(px);
        self.state = load_image(&self.path, px)
            .map(|img| picker.new_resize_protocol(img))
            .map_err(|e| format!("{e:#}"));
    }

    /// Re-rasterize an SVG when the overlay's pixel box changed (terminal resize).
    pub fn refit(&mut self, picker: &Picker, screen: Rect) {
        if let Some(old) = self.svg_box {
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
    fn svg_renders_to_the_box_keeping_aspect() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#ff0000"/></svg>"##;
        let img = render_svg(svg, None, (400, 400)).unwrap();
        assert_eq!((img.width(), img.height()), (400, 200));
        assert_eq!(img.get_pixel(10, 10).0, [255, 0, 0, 255]);
    }

    #[test]
    fn svg_cjk_text_draws_glyphs() {
        // Skip on systems without any CJK font.
        let db = font_db();
        let cjk = db.faces().any(|f| f.families.iter().any(|(n, _)| {
            ["PingFang SC", "Hiragino Sans GB", "STHeiti", "Heiti SC", "Noto Sans CJK SC"].contains(&n.as_str())
        }));
        if !cjk {
            return;
        }
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"60\"><text x=\"10\" y=\"45\" font-size=\"40\" font-family=\"sans-serif\">中文</text></svg>";
        let img = render_svg(svg.as_bytes(), None, (200, 60)).unwrap();
        let dark = img.pixels().filter(|p| p.0[0] < 128).count();
        assert!(dark > 50, "no glyph pixels drawn ({dark})");
    }

    #[test]
    fn unsupported_and_missing_files_are_refused() {
        assert!(check_supported(Path::new("/nonexistent/x.png")).is_err());
        let dir = std::env::temp_dir().join(format!("agstew-img-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("a.txt");
        std::fs::write(&txt, "x").unwrap();
        assert!(check_supported(&txt).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_is_centered_and_about_eighty_percent() {
        let r = overlay_rect(Rect::new(0, 0, 100, 50));
        assert_eq!(r, Rect::new(10, 5, 80, 40));
    }
}

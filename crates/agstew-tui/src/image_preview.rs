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

use crate::inline::decoration::{self, Prepared};
use crate::raw_image::{self, RawImage};
use crate::{image_detect, image_load};
use agstew_proto::TransformSpec;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use image::DynamicImage;
use ratatui::{
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::Line,
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
    Frame,
};
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::FilterType;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    /// The terminal's name from `XTVERSION`, when it answered one.
    pub terminal_name: Option<String>,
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
    let mut terminal_name = None;
    let (protocol, protocol_source, queried, window, fallback) = match source {
        PickerSource::Query => {
            let replies = image_detect::query_terminal(image_detect::is_tmux(&env));
            let (protocol, why) =
                image_detect::decide(forced_protocol(), image_detect::env_protocol(&env), replies.as_ref());
            terminal_name = replies.as_ref().and_then(|r| r.xtversion.clone());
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
    PickerProbe { picker, protocol_source, cell_source, elapsed, terminal_name }
}

pub fn protocol_name(p: ProtocolType) -> &'static str {
    match p {
        ProtocolType::Halfblocks => "halfblocks",
        ProtocolType::Sixel => "sixel",
        ProtocolType::Kitty => "kitty",
        ProtocolType::Iterm2 => "iterm2",
    }
}

/// Largest zoom, relative to the picture fitted in the overlay (100%).
pub const ZOOM_MAX: f64 = 16.0;
/// Zoom factor of one wheel tick (two-finger trackpad scroll) or `+` / `-`.
pub const ZOOM_STEP: f64 = 1.25;
/// Cap on the source rasterised for a converted format (SVG… through a plugin `transform`):
/// its long side (the inline-image helper's own limit) and its pixel count (64 MB of RGBA).
/// A zoom beyond it upscales the cap-sized raster.
pub const RASTER_MAX_SIDE: u32 = 4096;
pub const RASTER_MAX_PIXELS: u64 = 16_000_000;
/// A zoom / pan is rendered once it has stopped changing for this long (a wheel or drag burst
/// sends one picture, not one per event); until then the previous picture stays.
pub const VIEW_SETTLE: Duration = Duration::from_millis(120);

/// Background behind a picture's transparency in the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// The terminal's own background shows through.
    Transparent,
    White,
    Black,
    /// The marker's `bg=` when it is neither white nor black.
    Marker([u8; 3]),
}

impl Backdrop {
    /// The marker's `bg=` (else transparent).
    pub fn from_marker(bg: Option<[u8; 3]>) -> Self {
        match bg {
            None => Self::Transparent,
            Some([255, 255, 255]) => Self::White,
            Some([0, 0, 0]) => Self::Black,
            Some(c) => Self::Marker(c),
        }
    }

    pub fn rgb(self) -> Option<[u8; 3]> {
        match self {
            Self::Transparent => None,
            Self::White => Some([255, 255, 255]),
            Self::Black => Some([0, 0, 0]),
            Self::Marker(c) => Some(c),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Transparent => "transparent".into(),
            Self::White => "white".into(),
            Self::Black => "black".into(),
            Self::Marker(c) => agstew_proto::bg_hex(c),
        }
    }
}

/// What part of the picture the overlay shows: `zoom` 1 is the whole picture fitted in the
/// image area; `cx`, `cy` the visible center, as fractions of the picture's width / height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub zoom: f64,
    pub cx: f64,
    pub cy: f64,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, cx: 0.5, cy: 0.5 }
    }
}

/// The visible part of the picture for a view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Visible part, as fractions of the picture (left, top, width, height).
    pub x0: f64,
    pub y0: f64,
    pub w: f64,
    pub h: f64,
    /// Size of the whole picture at this zoom (area pixels).
    pub full: (f64, f64),
    /// Size of what is drawn (pixels, at most the area), centered in the area.
    pub out: (u32, u32),
}

/// The window of `view` for a picture shown `fit` pixels large at zoom 1 in an `area`-pixel
/// image area, and the view with its zoom and center clamped (the picture never leaves an empty
/// margin on a side it could fill).
pub fn window(fit: (f64, f64), area: (u32, u32), view: View) -> (Window, View) {
    let zoom = view.zoom.clamp(1.0, ZOOM_MAX);
    let full = (fit.0.max(1.0) * zoom, fit.1.max(1.0) * zoom);
    let w = (area.0 as f64 / full.0).min(1.0);
    let h = (area.1 as f64 / full.1).min(1.0);
    let cx = view.cx.clamp(w / 2.0, 1.0 - w / 2.0);
    let cy = view.cy.clamp(h / 2.0, 1.0 - h / 2.0);
    let out = (
        ((w * full.0).round() as u32).clamp(1, area.0.max(1)),
        ((h * full.1).round() as u32).clamp(1, area.1.max(1)),
    );
    (Window { x0: cx - w / 2.0, y0: cy - h / 2.0, w, h, full, out }, View { zoom, cx, cy })
}

/// Zoom to `zoom`, keeping the point of the picture under `pointer` (area pixels) where it is.
pub fn zoom_at(fit: (f64, f64), area: (u32, u32), view: View, zoom: f64, pointer: (f64, f64)) -> View {
    let (win, view) = window(fit, area, view);
    let left = (area.0 as f64 - win.out.0 as f64) / 2.0;
    let top = (area.1 as f64 - win.out.1 as f64) / 2.0;
    let u = win.x0 + ((pointer.0 - left) / win.full.0).clamp(0.0, win.w);
    let v = win.y0 + ((pointer.1 - top) / win.full.1).clamp(0.0, win.h);
    let (next, _) = window(fit, area, View { zoom, ..view });
    let left = (area.0 as f64 - next.out.0 as f64) / 2.0;
    let top = (area.1 as f64 - next.out.1 as f64) / 2.0;
    let cx = u - (pointer.0 - left) / next.full.0 + next.w / 2.0;
    let cy = v - (pointer.1 - top) / next.full.1 + next.h / 2.0;
    window(fit, area, View { zoom, cx, cy }).1
}

/// Move the picture by `d` area pixels (a drag to the right shows more of its left side).
pub fn pan(fit: (f64, f64), area: (u32, u32), view: View, d: (f64, f64)) -> View {
    let (win, view) = window(fit, area, view);
    window(fit, area, View { cx: view.cx - d.0 / win.full.0, cy: view.cy - d.1 / win.full.1, ..view }).1
}

/// Pixel box to rasterise a converted picture in for `zoom`: the area times the next power of
/// two at or above the zoom (one raster per 2x step, not per wheel tick), capped at
/// [`RASTER_MAX_SIDE`] / [`RASTER_MAX_PIXELS`].
pub fn raster_box(area: (u32, u32), zoom: f64) -> (u32, u32) {
    let step = zoom.clamp(1.0, ZOOM_MAX).log2().ceil().exp2();
    let (w, h) = (area.0.max(1) as f64 * step, area.1.max(1) as f64 * step);
    let side = (RASTER_MAX_SIDE as f64 / w.max(h)).min(1.0);
    let pixels = (RASTER_MAX_PIXELS as f64 / (w * h)).sqrt().min(1.0);
    let k = side.min(pixels);
    (((w * k).floor() as u32).max(1), ((h * k).floor() as u32).max(1))
}

/// What the overlay shows: a file, with the transforms that may convert it and the
/// background its marker asked for.
#[derive(Debug, Clone)]
pub struct OverlaySource {
    pub path: PathBuf,
    pub transforms: Vec<TransformSpec>,
    pub bg: Option<[u8; 3]>,
}

/// One picture to render on the worker.
struct Job {
    seq: u64,
    path: PathBuf,
    transforms: Vec<TransformSpec>,
    backdrop: Option<[u8; 3]>,
    view: View,
    cells: (u16, u16),
    picker: Picker,
    kitty_id: Option<u32>,
}

/// A rendered view.
struct Rendered {
    seq: u64,
    result: Result<Shown, String>,
}

/// The picture on screen and what it shows.
struct Shown {
    prepared: Prepared,
    /// The whole picture's size at zoom 1 (area pixels).
    fit: (f64, f64),
    /// The view it was rendered for (clamped).
    view: View,
    kitty_id: Option<u32>,
    /// Id for [`RawImage`] (one per rendered picture).
    id: u64,
}

/// The source the worker keeps between renders: (file, mtime, raster box) and the image.
type SourceCache = Option<((PathBuf, Option<std::time::SystemTime>, (u32, u32)), Arc<DynamicImage>)>;

fn render(job: &Job, cache: &mut SourceCache) -> Result<Shown, String> {
    let cell_px = job.picker.font_size();
    let area = decoration::box_px(job.cells, cell_px);
    let mtime = std::fs::metadata(&job.path).ok().and_then(|m| m.modified().ok());
    let converted = image_load::pick_transform(&job.path, &job.transforms).is_some();
    // A native file is decoded once at its full resolution; a converted one is rasterised
    // again (by its plugin) at the zoom's size.
    let raster = if converted { raster_box(area, job.view.zoom) } else { (0, 0) };
    let key = (job.path.clone(), mtime, raster);
    let src = match cache {
        Some((k, img)) if *k == key => img.clone(),
        _ => {
            let ask = if converted { raster } else { area };
            let (img, _) = image_load::load_timed(&job.path, &job.transforms, ask, None).map_err(|e| format!("{e:#}"))?;
            let img = Arc::new(img);
            *cache = Some((key, img.clone()));
            img
        }
    };
    let (sw, sh) = (src.width().max(1) as f64, src.height().max(1) as f64);
    // Zoom 1: the whole picture fitted (a native one never scaled up, as inline).
    let mut k = (area.0 as f64 / sw).min(area.1 as f64 / sh);
    if !converted {
        k = k.min(1.0);
    }
    let fit = (sw * k, sh * k);
    let (win, view) = window(fit, area, job.view);
    // Crop the visible part from the full-resolution source, scale it to its screen size.
    let x = ((win.x0 * sw).floor() as u32).min(src.width().saturating_sub(1));
    let y = ((win.y0 * sh).floor() as u32).min(src.height().saturating_sub(1));
    let cw = ((win.w * sw).round() as u32).clamp(1, src.width() - x);
    let ch = ((win.h * sh).round() as u32).clamp(1, src.height() - y);
    let crop = if (x, y, cw, ch) == (0, 0, src.width(), src.height()) { (*src).clone() } else { src.crop_imm(x, y, cw, ch) };
    let out = win.out;
    let filter = if out.0 >= cw * 2 { FilterType::Nearest } else { FilterType::CatmullRom };
    let img = if (cw, ch) == out { crop } else { crop.resize_exact(out.0, out.1, filter) };
    let img = image_load::apply_bg(img, job.backdrop);
    let cells = (
        (out.0.div_ceil(cell_px.0.max(1) as u32) as u16).clamp(1, job.cells.0.max(1)),
        (out.1.div_ceil(cell_px.1.max(1) as u32) as u16).clamp(1, job.cells.1.max(1)),
    );
    let prepared = decoration::encode_cells(&job.picker, img, cells, job.kitty_id)?;
    Ok(Shown { prepared, fit, view, kitty_id: job.kitty_id, id: NEXT_PICTURE.fetch_add(1, Ordering::Relaxed) })
}

/// What the overlay did with an input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayInput {
    /// Close it.
    Close,
    Handled,
}

/// Rectangles of the last frame (clicks).
#[derive(Debug, Default, Clone)]
struct Hits {
    outer: Rect,
    /// Where the picture is drawn (inside the border, above the button row).
    area: Rect,
    close: Rect,
    buttons: Vec<(Rect, Backdrop)>,
}

/// The open picture overlay (`agstew show`, or a click on an inline picture): zoom (wheel,
/// `+` / `-`), pan (drag, arrows), background buttons. Rendering runs on a worker thread that
/// only renders the latest request; the picture is drawn like an inline one (iTerm2 / sixel
/// next to ratatui's buffer, sent once, [`crate::raw_image`]).
pub struct ImageOverlay {
    pub path: PathBuf,
    pub title: String,
    pub protocol: ProtocolType,
    transforms: Vec<TransformSpec>,
    picker: Picker,
    /// Backgrounds the buttons offer (the marker's own colour too when it has one).
    backdrops: Vec<Backdrop>,
    pub backdrop: Backdrop,
    /// The view asked for (what the next render shows).
    pub view: View,
    /// The picture on screen (the previous view until the next one is ready).
    shown: Option<Shown>,
    error: Option<String>,
    /// Cells of the image area.
    cells: (u16, u16),
    /// Last render asked for, the last one received, and the view change not asked for yet
    /// (rendered when it settles).
    requested: u64,
    received: u64,
    pending_since: Option<Instant>,
    jobs: Sender<Job>,
    done: Receiver<Rendered>,
    /// Left button pressed on the picture: where, and the view then.
    drag: Option<((u16, u16), View)>,
    hits: Hits,
    /// Kitty images to delete (replaced pictures).
    kitty_deletes: Vec<u32>,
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

/// The picture's area: inside the border, above the button row.
fn image_area(screen: Rect) -> Rect {
    let inner = Block::default().borders(Borders::ALL).inner(overlay_rect(screen));
    Rect { height: inner.height.saturating_sub(1).max(1), ..inner }
}

fn spawn_worker() -> (Sender<Job>, Receiver<Rendered>) {
    let (jobs_tx, jobs_rx) = std::sync::mpsc::channel::<Job>();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut cache: SourceCache = None;
        while let Ok(mut job) = jobs_rx.recv() {
            // Only the latest request is rendered.
            while let Ok(newer) = jobs_rx.try_recv() {
                job = newer;
            }
            let result = render(&job, &mut cache);
            if done_tx.send(Rendered { seq: job.seq, result }).is_err() {
                break;
            }
        }
    });
    (jobs_tx, done_rx)
}

impl ImageOverlay {
    /// Open `src` for a screen of `screen` cells (the first render starts at once).
    pub fn open(picker: &Picker, src: OverlaySource, screen: Rect) -> Self {
        let title = src
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| src.path.display().to_string());
        let backdrop = Backdrop::from_marker(src.bg);
        let mut backdrops = vec![Backdrop::Transparent, Backdrop::White, Backdrop::Black];
        if let Backdrop::Marker(_) = backdrop {
            backdrops.push(backdrop);
        }
        let (jobs, done) = spawn_worker();
        let area = image_area(screen);
        let mut me = Self {
            path: src.path,
            title,
            protocol: picker.protocol_type(),
            transforms: src.transforms,
            picker: picker.clone(),
            backdrops,
            backdrop,
            view: View::default(),
            shown: None,
            error: None,
            cells: (area.width, area.height),
            requested: 0,
            received: 0,
            pending_since: None,
            jobs,
            done,
            drag: None,
            hits: Hits::default(),
            kitty_deletes: Vec::new(),
        };
        me.request();
        me
    }

    /// Ask the worker for the current view now.
    fn request(&mut self) {
        self.pending_since = None;
        self.requested += 1;
        let kitty_id = (self.picker.protocol_type() == ProtocolType::Kitty).then(|| NEXT_KITTY_ID.fetch_add(1, Ordering::Relaxed));
        let _ = self.jobs.send(Job {
            seq: self.requested,
            path: self.path.clone(),
            transforms: self.transforms.clone(),
            backdrop: self.backdrop.rgb(),
            view: self.view,
            cells: self.cells,
            picker: self.picker.clone(),
            kitty_id,
        });
    }

    /// The view changed: render it once it stops changing ([`VIEW_SETTLE`]).
    fn view_changed(&mut self, view: View) {
        if view != self.view {
            self.view = view;
            self.pending_since = Some(Instant::now());
        }
    }

    /// Take a finished render and start a settled one: `true` when the overlay must be drawn
    /// again.
    pub fn poll(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.pending_since.is_some_and(|t| now >= t + VIEW_SETTLE) {
            self.request();
        }
        while let Ok(r) = self.done.try_recv() {
            // An older view (another one was asked for since) is dropped: only the latest is sent.
            if r.seq != self.requested {
                continue;
            }
            self.received = r.seq;
            match r.result {
                Ok(shown) => {
                    if let Some(id) = self.shown.as_ref().and_then(|s| s.kitty_id) {
                        self.kitty_deletes.push(id);
                    }
                    self.shown = Some(shown);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
            changed = true;
        }
        changed
    }

    /// When [`Self::poll`] has something to do without input (a view settling).
    pub fn next_wake(&self) -> Option<Instant> {
        self.pending_since.map(|t| t + VIEW_SETTLE)
    }

    /// Whether a render is still to come (asked for, or waiting for the view to settle).
    pub fn rendering(&self) -> bool {
        self.pending_since.is_some() || self.received != self.requested
    }

    /// Render again when the screen (image area) or the picker (cell size) changed.
    pub fn refit(&mut self, picker: &Picker, screen: Rect) {
        let area = image_area(screen);
        let cells = (area.width, area.height);
        let new_picker = picker.font_size() != self.picker.font_size() || picker.protocol_type() != self.picker.protocol_type();
        if cells != self.cells || new_picker {
            self.cells = cells;
            if new_picker {
                self.picker = picker.clone();
                self.protocol = picker.protocol_type();
            }
            self.request();
        }
    }

    /// Kitty images to delete: replaced pictures.
    pub fn take_kitty_deletes(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.kitty_deletes)
    }

    /// Every kitty image to delete when the overlay closes.
    pub fn kitty_image_ids(&self) -> Vec<u32> {
        self.kitty_deletes.iter().copied().chain(self.shown.as_ref().and_then(|s| s.kitty_id)).collect()
    }

    /// The view of the picture on screen (`None` before the first render).
    pub fn shown_view(&self) -> Option<View> {
        self.shown.as_ref().map(|s| s.view)
    }

    /// Size (cells) of the picture on screen.
    pub fn shown_cells(&self) -> Option<(u16, u16)> {
        self.shown.as_ref().map(|s| (s.prepared.area.width, s.prepared.area.height))
    }

    /// Zoom (percent of the fitted picture) asked for.
    pub fn zoom_percent(&self) -> u32 {
        (self.view.zoom * 100.0).round() as u32
    }

    fn area_px(&self) -> (u32, u32) {
        decoration::box_px(self.cells, self.picker.font_size())
    }

    /// Zoom by `factor` around `pointer` (area pixels; the center when `None`).
    fn zoom_by(&mut self, factor: f64, pointer: Option<(f64, f64)>) {
        let Some(fit) = self.shown.as_ref().map(|s| s.fit) else { return };
        let area = self.area_px();
        let pointer = pointer.unwrap_or((area.0 as f64 / 2.0, area.1 as f64 / 2.0));
        let zoom = (self.view.zoom * factor).clamp(1.0, ZOOM_MAX);
        let view = zoom_at(fit, area, self.view, zoom, pointer);
        self.view_changed(view);
    }

    fn pan_by(&mut self, d: (f64, f64)) {
        let Some(fit) = self.shown.as_ref().map(|s| s.fit) else { return };
        let view = pan(fit, self.area_px(), self.view, d);
        self.view_changed(view);
    }

    fn set_backdrop(&mut self, b: Backdrop) {
        if b != self.backdrop {
            self.backdrop = b;
            self.request();
        }
    }

    /// A key while the overlay is open.
    pub fn on_key(&mut self, k: KeyEvent) -> OverlayInput {
        let (w, h) = self.area_px();
        let step = (w as f64 / 8.0, h as f64 / 8.0);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => return OverlayInput::Close,
            KeyCode::Char('c') if k.modifiers == KeyModifiers::CONTROL => return OverlayInput::Close,
            KeyCode::Char('+') | KeyCode::Char('=') => self.zoom_by(ZOOM_STEP, None),
            KeyCode::Char('-') | KeyCode::Char('_') => self.zoom_by(1.0 / ZOOM_STEP, None),
            KeyCode::Char('0') => self.view_changed(View::default()),
            KeyCode::Left => self.pan_by((step.0, 0.0)),
            KeyCode::Right => self.pan_by((-step.0, 0.0)),
            KeyCode::Up => self.pan_by((0.0, step.1)),
            KeyCode::Down => self.pan_by((0.0, -step.1)),
            KeyCode::Char('b') => {
                let i = self.backdrops.iter().position(|b| *b == self.backdrop).unwrap_or(0);
                let next = self.backdrops[(i + 1) % self.backdrops.len()];
                self.set_backdrop(next);
            }
            _ => {}
        }
        OverlayInput::Handled
    }

    /// A mouse event while the overlay is open (all of them go to it).
    pub fn on_mouse(&mut self, m: MouseEvent) -> OverlayInput {
        let (x, y) = (m.column, m.row);
        let inside = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        let (cw, ch) = self.picker.font_size();
        let pointer = (
            (x.saturating_sub(self.hits.area.x) as f64 + 0.5) * cw as f64,
            (y.saturating_sub(self.hits.area.y) as f64 + 0.5) * ch as f64,
        );
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if inside(self.hits.close) || !inside(self.hits.outer) {
                    return OverlayInput::Close;
                }
                if let Some(&(_, b)) = self.hits.buttons.iter().find(|(r, _)| inside(*r)) {
                    self.set_backdrop(b);
                } else if inside(self.hits.area) {
                    self.drag = Some(((x, y), self.view));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let (Some(((x0, y0), v0)), Some(fit)) = (self.drag, self.shown.as_ref().map(|s| s.fit)) {
                    let d = ((x as f64 - x0 as f64) * cw as f64, (y as f64 - y0 as f64) * ch as f64);
                    let view = pan(fit, self.area_px(), v0, d);
                    self.view_changed(view);
                }
            }
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::ScrollUp if inside(self.hits.outer) => self.zoom_by(ZOOM_STEP, Some(pointer)),
            MouseEventKind::ScrollDown if inside(self.hits.outer) => self.zoom_by(1.0 / ZOOM_STEP, Some(pointer)),
            MouseEventKind::ScrollLeft if inside(self.hits.outer) => self.pan_by((cw as f64 * 4.0, 0.0)),
            MouseEventKind::ScrollRight if inside(self.hits.outer) => self.pan_by((-(cw as f64) * 4.0, 0.0)),
            _ => {}
        }
        OverlayInput::Handled
    }

    /// Draw the overlay on top of whatever the frame already holds; returns its picture when it
    /// is written next to the buffer (or tracked: kitty).
    pub fn draw(&mut self, f: &mut Frame<'_>) -> Option<RawImage> {
        let outer = overlay_rect(f.area());
        f.render_widget(Clear, outer);
        let title = format!(" {} ", self.title);
        let hint = format!(
            " wheel/+/- zoom · drag/arrows pan · 0 fit · b background · Esc/q close · {} ",
            protocol_name(self.protocol)
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(Color::Cyan))
            .title(Line::from(title).style(Style::default().add_modifier(Modifier::BOLD)))
            .title_bottom(Line::from(hint).alignment(Alignment::Right));
        let inner = block.inner(outer);
        f.render_widget(block, outer);
        let close = Rect { x: outer.right().saturating_sub(5), y: outer.y, width: 3.min(outer.width), height: 1 };
        f.render_widget(Paragraph::new("[✕]").style(Style::default().fg(Color::LightRed).add_modifier(Modifier::BOLD)), close);
        let area = Rect { height: inner.height.saturating_sub(1).max(1), ..inner };
        let bar = Rect { y: inner.bottom().saturating_sub(1), height: 1, ..inner };
        // Background buttons (the active one highlighted) and the zoom.
        let mut buttons = Vec::new();
        let mut x = bar.x;
        for b in self.backdrops.clone() {
            let label = format!(" {} ", b.label());
            let w = (label.chars().count() as u16).min(bar.right().saturating_sub(x));
            if w == 0 {
                break;
            }
            let r = Rect { x, y: bar.y, width: w, height: 1 };
            let style = if b == self.backdrop {
                Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray).bg(Color::DarkGray)
            };
            f.render_widget(Paragraph::new(label).style(style), r);
            buttons.push((r, b));
            x = x.saturating_add(w + 1);
        }
        let busy = if self.rendering() { "…" } else { "" };
        let zoom = format!("zoom {}%{busy}", self.zoom_percent());
        let zw = zoom.chars().count() as u16;
        if bar.right() >= x + zw {
            f.render_widget(Paragraph::new(zoom).alignment(Alignment::Right), Rect { x, width: bar.right() - x, ..bar });
        }
        self.hits = Hits { outer, area, close, buttons };
        if let Some(e) = &self.error {
            let p = Paragraph::new(format!("Cannot show {}:\n{e}", self.path.display()))
                .style(Style::default().fg(Color::Red))
                .wrap(ratatui::widgets::Wrap { trim: false });
            f.render_widget(p, area);
            return None;
        }
        let Some(shown) = &self.shown else {
            f.render_widget(
                Paragraph::new(format!("⧗ loading {}…", self.title)).style(Style::default().fg(Color::DarkGray)),
                area,
            );
            return None;
        };
        let size = shown.prepared.area;
        let at = Rect {
            x: area.x + area.width.saturating_sub(size.width) / 2,
            y: area.y + area.height.saturating_sub(size.height) / 2,
            width: size.width.min(area.width),
            height: size.height.min(area.height),
        };
        shown.prepared.draw(f, at, raw_image::id_of(&("overlay", shown.id)))
    }
}

/// Escape sequence that deletes a kitty image and frees its data.
pub fn kitty_delete_sequence(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inline::decoration::Drawn;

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

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn window_clamps_the_view_to_the_picture() {
        // A 400x200 px picture in an 800x600 px area: zoom 1 shows it all, centered.
        let (w, v) = window((400.0, 200.0), (800, 600), View::default());
        assert_eq!((w.out, w.w, w.h), ((400, 200), 1.0, 1.0));
        assert_eq!(v, View::default());
        // Zoom 4: 1600x800 px, half the width and 3/4 of the height visible; the center can not
        // go past the edges.
        let (w, v) = window((400.0, 200.0), (800, 600), View { zoom: 4.0, cx: 0.0, cy: 1.0 });
        assert_eq!(w.out, (800, 600));
        assert!(close(w.w, 0.5) && close(w.h, 0.75));
        assert!(close(v.cx, 0.25) && close(v.cy, 0.625), "{v:?}");
        // Zoom is kept between 1 and ZOOM_MAX.
        assert_eq!(window((10.0, 10.0), (10, 10), View { zoom: 0.2, ..View::default() }).1.zoom, 1.0);
        assert_eq!(window((10.0, 10.0), (10, 10), View { zoom: 99.0, ..View::default() }).1.zoom, ZOOM_MAX);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer() {
        let (fit, area) = ((800.0, 600.0), (800, 600));
        // The point at (200, 150) px of the area is (0.25, 0.25) of the picture.
        let v = zoom_at(fit, area, View::default(), 2.0, (200.0, 150.0));
        let (w, _) = window(fit, area, v);
        let u = w.x0 + 200.0 / w.full.0;
        let t = w.y0 + 150.0 / w.full.1;
        assert!(close(u, 0.25) && close(t, 0.25), "{v:?} {u} {t}");
        // Zooming back out to 1 returns to the whole picture.
        assert_eq!(zoom_at(fit, area, v, 1.0, (10.0, 10.0)), View::default());
    }

    #[test]
    fn pan_moves_the_visible_part_and_stops_at_the_edges() {
        let (fit, area) = ((800.0, 600.0), (800, 600));
        let v = View { zoom: 2.0, ..View::default() };
        // Dragging 160 px to the right shows more of the left: center 0.5 - 160/1600.
        let p = pan(fit, area, v, (160.0, 0.0));
        assert!(close(p.cx, 0.4) && close(p.cy, 0.5), "{p:?}");
        let far = pan(fit, area, v, (100_000.0, -100_000.0));
        assert!(close(far.cx, 0.25) && close(far.cy, 0.75), "{far:?}");
        // At zoom 1 there is nothing to pan.
        assert_eq!(pan(fit, area, View::default(), (50.0, 50.0)), View::default());
    }

    #[test]
    fn converted_pictures_are_rasterised_per_power_of_two_and_capped() {
        assert_eq!(raster_box((1000, 500), 1.0), (1000, 500));
        assert_eq!(raster_box((1000, 500), 1.25), (2000, 1000));
        assert_eq!(raster_box((1000, 500), 2.0), (2000, 1000));
        // 8x would be 8000x4000: the long side is capped at 4096.
        assert_eq!(raster_box((1000, 500), 7.0), (4096, 2048));
        // A square area is capped by the pixel count (16 Mpx) first.
        let (w, h) = raster_box((3000, 3000), 2.0);
        assert!(w as u64 * h as u64 <= RASTER_MAX_PIXELS && w == h && w >= 3990, "{w}x{h}");
    }

    fn wait_rendered(o: &mut ImageOverlay) {
        for _ in 0..500 {
            o.poll(Instant::now());
            if !o.rendering() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("never rendered");
    }

    fn png(name: &str, w: u32, h: u32) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agstew-overlay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        image::RgbaImage::from_fn(w, h, |x, _| image::Rgba([(x % 256) as u8, 0, 0, 128])).save(&p).unwrap();
        p
    }

    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
        MouseEvent { kind, column: x, row: y, modifiers: KeyModifiers::NONE }
    }

    fn frame(o: &mut ImageOverlay, t: &mut ratatui::Terminal<ratatui::backend::TestBackend>) -> Option<RawImage> {
        let mut img = None;
        t.draw(|f| img = o.draw(f)).unwrap();
        img
    }

    #[test]
    fn overlay_zooms_from_the_full_resolution_source_and_renders_only_the_settled_view() {
        // A 1600x800 picture, 10x20 px cells, 100x30 screen: the image area is 78x21 cells
        // (780x420 px), so zoom 1 shows it 780x390 px (20 rows; sent at its own size, not padded
        // with transparent pixels to 780x400).
        let p = png("big.png", 1600, 800);
        let picker = picker_with(ProtocolType::Iterm2, (10, 20));
        let screen = Rect::new(0, 0, 100, 30);
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let mut o = ImageOverlay::open(&picker, OverlaySource { path: p.clone(), transforms: vec![], bg: None }, screen);
        wait_rendered(&mut o);
        let img = frame(&mut o, &mut t).expect("iterm2 picture");
        assert!(img.payload.as_deref().unwrap().contains("width=780px;height=390px"));
        assert_eq!((img.rect.width, img.rect.height), (78, 20));
        assert_eq!(o.zoom_percent(), 100);
        // Five wheel ticks over the picture: the view follows at once, one render once it settles.
        let area = o.hits.area;
        for _ in 0..5 {
            assert_eq!(o.on_mouse(mouse(MouseEventKind::ScrollUp, area.x + 10, area.y + 5)), OverlayInput::Handled);
        }
        assert_eq!(o.zoom_percent(), 305);
        assert!(o.rendering() && o.next_wake().is_some());
        let before = o.requested;
        o.poll(Instant::now());
        assert_eq!(o.requested, before, "nothing rendered while the wheel still turns");
        std::thread::sleep(VIEW_SETTLE + Duration::from_millis(10));
        wait_rendered(&mut o);
        assert_eq!(o.requested, before + 1, "one render for the whole burst");
        let img = frame(&mut o, &mut t).expect("zoomed picture");
        // The crop fills the area (780x420 px), at the area's own pixel size: never a small
        // bitmap scaled up by the terminal.
        assert!(img.payload.as_deref().unwrap().contains("width=780px;height=420px"));
        let v = o.shown_view().unwrap();
        assert!(v.zoom > 3.0 && v.cx < 0.5 && v.cy < 0.5, "zoomed toward the top-left pointer: {v:?}");
        // Drag to the left: the view moves right.
        o.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), area.x + 40, area.y + 10));
        o.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), area.x + 20, area.y + 10));
        o.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), area.x + 20, area.y + 10));
        assert!(o.view.cx > v.cx, "{:?} {v:?}", o.view);
        // Keys: 0 fits again.
        o.on_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
        assert_eq!(o.view, View::default());
        assert_eq!(o.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), OverlayInput::Close);
    }

    #[test]
    fn background_buttons_and_close() {
        let p = png("bg.png", 40, 20);
        let picker = picker_with(ProtocolType::Halfblocks, (10, 20));
        let screen = Rect::new(0, 0, 100, 30);
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let mut o = ImageOverlay::open(&picker, OverlaySource { path: p.clone(), transforms: vec![], bg: Some([0x23, 0x21, 0x36]) }, screen);
        // The marker's background is the default, with its own button.
        assert_eq!(o.backdrop, Backdrop::Marker([0x23, 0x21, 0x36]));
        wait_rendered(&mut o);
        assert!(frame(&mut o, &mut t).is_none(), "half blocks are drawn in the buffer");
        let buttons = o.hits.buttons.clone();
        assert_eq!(buttons.iter().map(|(_, b)| b.label()).collect::<Vec<_>>(), ["transparent", "white", "black", "#232136"]);
        let (white, _) = buttons[1];
        o.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), white.x, white.y));
        assert_eq!(o.backdrop, Backdrop::White);
        assert!(o.rendering(), "rendered again at once");
        wait_rendered(&mut o);
        frame(&mut o, &mut t);
        // The active button is highlighted.
        assert_eq!(t.backend().buffer()[(white.x + 1, white.y)].bg, Color::Cyan);
        // `b` cycles.
        o.on_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(o.backdrop, Backdrop::Black);
        // The close button, and a click outside, close it; a click on the picture does not.
        let area = o.hits.area;
        assert_eq!(o.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), area.x + 1, area.y + 1)), OverlayInput::Handled);
        let c = o.hits.close;
        assert_eq!(o.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), c.x + 1, c.y)), OverlayInput::Close);
        assert_eq!(o.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0)), OverlayInput::Close);
    }

    #[test]
    fn white_and_black_backgrounds_fill_the_transparency() {
        let p = png("alpha.png", 20, 20);
        let picker = picker_with(ProtocolType::Iterm2, (10, 20));
        // Half-transparent red over white: green 255 * 127/255; over black: 0.
        for (b, want) in [(Backdrop::White, 127u8), (Backdrop::Black, 0u8)] {
            let job = Job {
                seq: 1,
                path: p.clone(),
                transforms: vec![],
                backdrop: b.rgb(),
                view: View::default(),
                cells: (10, 10),
                picker: picker.clone(),
                kitty_id: None,
            };
            let shown = render(&job, &mut None).unwrap();
            let Drawn::Raw(seq) = &shown.prepared.drawn else { panic!() };
            // Decode the PNG back from the iTerm2 sequence and check the green channel (the
            // source has none: only the background gives it).
            let b64 = seq.rsplit(':').next().unwrap().trim_end_matches('\x07');
            let bytes = base64_decode(b64);
            let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
            let px = img.get_pixel(5, 5);
            assert_eq!(px.0[3], 255, "{b:?}: opaque");
            assert_eq!(px.0[1], want, "{b:?}: {px:?}");
        }
    }

    #[test]
    fn zooming_a_converted_picture_rasterises_it_again_at_the_zoomed_size() {
        let dir = std::env::temp_dir().join(format!("agstew-overlay-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let svg = dir.join("d.svg");
        std::fs::write(&svg, "<svg/>").unwrap();
        let raster = png("raster.png", 3120, 1680);
        let log = dir.join("requests.log");
        let helper = dir.join("helper.sh");
        std::fs::write(&helper, format!("#!/bin/sh\ncat >> '{}'\necho >> '{}'\necho '{{\"output\":\"{}\"}}'\n", log.display(), log.display(), raster.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let spec = TransformSpec {
            exec: helper.display().to_string(),
            args: vec![],
            when: Some("ext == svg".into()),
            timeout_ms: 5000,
            cache_dir: dir.join("cache").display().to_string(),
        };
        let picker = picker_with(ProtocolType::Iterm2, (10, 20));
        let job = |zoom: f64| Job {
            seq: 1,
            path: svg.clone(),
            transforms: vec![spec.clone()],
            backdrop: None,
            view: View { zoom, ..View::default() },
            cells: (78, 21),
            picker: picker.clone(),
            kitty_id: None,
        };
        let mut cache = None;
        let requests = || std::fs::read_to_string(&log).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(String::from).collect::<Vec<_>>();
        render(&job(1.0), &mut cache).unwrap();
        render(&job(1.2), &mut cache).unwrap();
        render(&job(3.0), &mut cache).unwrap();
        render(&job(3.9), &mut cache).unwrap();
        let r = requests();
        // Zoom 1: the image area (780x420 px); 1.2 -> 2x; 3 and 3.9 -> 4x, asked once.
        assert_eq!(r.len(), 3, "{r:?}");
        assert!(r[0].contains("\"width_px\":780") && r[0].contains("\"height_px\":420"), "{}", r[0]);
        assert!(r[1].contains("\"width_px\":1560") && r[1].contains("\"height_px\":840"), "{}", r[1]);
        assert!(r[2].contains("\"width_px\":3120") && r[2].contains("\"height_px\":1680"), "{}", r[2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_draws_with_every_protocol() {
        let p = png("proto.png", 60, 40);
        let screen = Rect::new(0, 0, 100, 30);
        for proto in [ProtocolType::Iterm2, ProtocolType::Sixel, ProtocolType::Kitty, ProtocolType::Halfblocks] {
            let picker = picker_with(proto, (10, 20));
            let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
            let mut o = ImageOverlay::open(&picker, OverlaySource { path: p.clone(), transforms: vec![], bg: None }, screen);
            wait_rendered(&mut o);
            let img = frame(&mut o, &mut t);
            match proto {
                ProtocolType::Iterm2 => assert!(img.unwrap().payload.unwrap().contains("\x1b]1337;File=")),
                ProtocolType::Sixel => assert!(img.unwrap().payload.unwrap().contains("\x1bP")),
                ProtocolType::Kitty => {
                    assert!(img.unwrap().payload.is_none(), "kitty is drawn in the buffer");
                    assert_eq!(o.kitty_image_ids().len(), 1);
                    // Zoomed: a new image; the old one is deleted.
                    o.on_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
                    std::thread::sleep(VIEW_SETTLE + Duration::from_millis(10));
                    wait_rendered(&mut o);
                    assert_eq!(o.take_kitty_deletes().len(), 1);
                }
                ProtocolType::Halfblocks => {
                    assert!(img.is_none());
                    let buf = t.backend().buffer();
                    assert!(buf.content().iter().any(|c| matches!(c.bg, Color::Rgb(..))), "half blocks drawn");
                }
            }
        }
    }

    fn base64_decode(s: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        let bytes: Vec<u8> = s.bytes().filter(|c| *c != b'=').collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(4) {
            let mut n = 0u32;
            for (i, c) in chunk.iter().enumerate() {
                n |= (val(*c) as u32) << (18 - 6 * i);
            }
            for i in 0..chunk.len().saturating_sub(1) {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }

    #[test]
    fn overlay_is_centered_and_about_eighty_percent() {
        let r = overlay_rect(Rect::new(0, 0, 100, 50));
        assert_eq!(r, Rect::new(10, 5, 80, 40));
    }
}

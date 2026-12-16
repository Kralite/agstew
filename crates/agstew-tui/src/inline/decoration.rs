//! Host primitive: draw an image file inside a rectangle of the screen, on top of a pane.
//!
//! Independent of how the rectangle was found (see [`super::matcher`]): it takes
//! [`Placement`]s for the frame and the rectangles covered by popups, and
//! - blanks the whole rectangle (the marker text under it never shows), then draws the picture
//!   from its top-left corner, or a one-line notice while it loads or when it failed;
//! - prepares each picture once per (file, mtime, cells, background) on a worker thread: the plugin's
//!   `transform` (asked for the rectangle's real pixel size: cells x the terminal's cell size,
//!   HiDPI included) or a native decode ([`crate::image_load`]), a high-quality scale-down (never
//!   up) to fit, padding to whole cells (so ratatui-image never rescales it), and the encoded
//!   [`ratatui_image`] protocol; the result is cached (least recently used dropped);
//! - iTerm2 / sixel: reserves the picture's cells (blank, `skip`) and hands its escape sequence
//!   to the caller as a [`RawImage`], written next to ratatui's buffer, once while it stays in
//!   place ([`crate::raw_image`]); kitty / half blocks: draws it in the buffer (kitty ones are
//!   reported too, so the rectangle they leave is repainted);
//! - holds back an iTerm2 / sixel picture while it moves (a pane streaming output, a scroll):
//!   its area stays blank until it has stayed in one place for [`SETTLE`] ([`USER_SETTLE`]
//!   after the user's own wheel scroll, [`settle_for`]), then it is sent once, at full quality
//!   ([`DrawOutcome::wake_at`] says when to draw again); a picture the terminal itself moved
//!   with the text ([`crate::scroll_region`], [`FrameMotion::shifts`]) has not moved for this:
//!   it is not held back and not sent again;
//! - skips a placement that intersects an occluder (popup, menu, preview overlay);
//! - deletes a kitty image that is no longer shown from the terminal (encoded again when it
//!   returns).

use super::matcher::CellArea;
use crate::image_load;
use crate::raw_image::{self, RawImage};
use crate::scroll_region::Shift;
use agstew_proto::TransformSpec;
use image::{DynamicImage, GenericImageView, RgbaImage};
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::Span,
    widgets::{Clear, Paragraph},
    Frame,
};
use ratatui_image::{
    picker::{Picker, ProtocolType},
    protocol::{kitty::Kitty, Protocol},
    FilterType, Image, Resize,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Most prepared pictures kept (encoded protocols; kitty ones only while shown).
const MAX_ENTRIES: usize = 24;

/// How long an iTerm2 / sixel picture must stay in one place before it is sent after a move.
/// The TUI fetches pane screens every 40 ms and a wheel scroll or streamed output moves text in
/// bursts closer than that: three refreshes without a move (120 ms) means the motion stopped,
/// and is still short enough to read as immediate. While it moves, its area stays blank: no
/// payload goes out per frame.
pub const SETTLE: Duration = Duration::from_millis(120);

/// The hold after a move that the user's own wheel scroll caused: the TUI knows when the gesture
/// stopped (the last wheel event), and the screen after it arrives within a refresh, so the
/// picture goes out about this long after the last event instead of after [`SETTLE`].
pub const USER_SETTLE: Duration = Duration::from_millis(55);

/// A move this soon after a wheel event counts as caused by it (the pane's next screen, or the
/// app's redraw for a wheel event forwarded to it, arrives within a refresh or two).
pub const USER_SCROLL_WINDOW: Duration = Duration::from_millis(150);

/// How long a picture that moved at `moved` is held back before it is sent: [`USER_SETTLE`] when
/// the move followed the user's own scroll input at `user_scroll` (within
/// [`USER_SCROLL_WINDOW`]), else [`SETTLE`] (streamed output: one refresh without a move does
/// not mean the stream stopped).
pub fn settle_for(moved: Instant, user_scroll: Option<Instant>) -> Duration {
    match user_scroll {
        Some(u) if moved >= u && moved.duration_since(u) <= USER_SCROLL_WINDOW => USER_SETTLE,
        _ => SETTLE,
    }
}

/// How the screen moved under this frame's pictures.
#[derive(Debug, Clone, Default)]
pub struct FrameMotion {
    /// Regions the terminal scrolled before this frame's cells ([`crate::scroll_region`]).
    pub shifts: Vec<Shift>,
    /// When the user last scrolled with the wheel (over a pane).
    pub user_scroll: Option<Instant>,
    /// Pictures the terminal shows and keeps showing this frame (moved with the text, or what is
    /// left of one it scrolled partly out of a pane), proven where the text has them.
    pub remnants: Vec<Remnant>,
}

/// A picture the terminal shows that this frame keeps ([`FrameMotion::remnants`]).
///
/// A placement over it that is not that picture, whole, at the same place (the matcher lays a
/// picture out again, one row lower, when the label row above its marker leaves the pane) is
/// not drawn while the picture moves (it would be sent again on every pause of a scroll), nor
/// before it is prepared: what the terminal shows stays. Once neither has moved for the settle
/// time and it is ready, the placement is drawn (sent once): the screen at rest is what a full
/// redraw shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remnant {
    /// Visible rectangle.
    pub rect: Rect,
    /// The whole picture's top row.
    pub top: i32,
    /// When the terminal last moved it with the text.
    pub moved: Option<Instant>,
}

/// Decorators made so far (each one's pictures get their own ids).
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// One image to draw this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Absolute screen rectangle (cells) blanked under the picture (the marker text).
    pub rect: Rect,
    /// Where the picture goes (inside `rect`): drawn from its top-left corner.
    pub picture: Rect,
    /// Plugin that asked for it (badges name it).
    pub plugin: String,
    pub path: PathBuf,
    pub transform: Option<TransformSpec>,
    /// Background the picture is composited over (`None`: its own transparency).
    pub bg: Option<[u8; 3]>,
    /// Show this one-line notice (badge) instead of the picture; `path` is not read.
    pub notice: Option<String>,
}

impl Placement {
    /// A placement blanking the pane-relative `cover` and drawing in `picture`, in a pane whose
    /// content starts at `origin`.
    pub fn in_pane(
        origin: Rect,
        cover: CellArea,
        picture: CellArea,
        plugin: String,
        path: PathBuf,
        transform: Option<TransformSpec>,
        bg: Option<[u8; 3]>,
    ) -> Self {
        let abs = |a: CellArea| Rect { x: origin.x + a.col, y: origin.y + a.row, width: a.width, height: a.height };
        Self {
            rect: abs(cover),
            picture: abs(picture).intersection(abs(cover)),
            plugin,
            path,
            transform,
            bg,
            notice: None,
        }
    }

    /// The same area showing a notice instead of a picture.
    pub fn with_notice(mut self, text: String) -> Self {
        self.notice = Some(text);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    path: PathBuf,
    mtime: Option<SystemTime>,
    cols: u16,
    rows: u16,
    bg: Option<[u8; 3]>,
}

/// A picture fitted into a box of cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fit {
    /// Size of the scaled picture (pixels).
    pub px: (u32, u32),
    /// Cells it takes (its pixels padded up to whole cells).
    pub cells: (u16, u16),
}

/// Pixel size of `cells` cells of `cell_px` pixels.
pub fn box_px(cells: (u16, u16), cell_px: (u16, u16)) -> (u32, u32) {
    (
        (cells.0 as u32 * cell_px.0.max(1) as u32).max(1),
        (cells.1 as u32 * cell_px.1.max(1) as u32).max(1),
    )
}

/// Fit an `img`-pixel picture into `cells` cells of `cell_px` pixels: aspect kept, scaled down
/// to fit, never up.
pub fn fit(img: (u32, u32), cells: (u16, u16), cell_px: (u16, u16)) -> Fit {
    let (bw, bh) = box_px(cells, cell_px);
    let (iw, ih) = (img.0.max(1) as f64, img.1.max(1) as f64);
    let scale = (bw as f64 / iw).min(bh as f64 / ih).min(1.0);
    let px = (((iw * scale).floor() as u32).clamp(1, bw), ((ih * scale).floor() as u32).clamp(1, bh));
    let (fw, fh) = (cell_px.0.max(1) as u32, cell_px.1.max(1) as u32);
    let cells = (
        (px.0.div_ceil(fw) as u16).clamp(1, cells.0.max(1)),
        (px.1.div_ceil(fh) as u16).clamp(1, cells.1.max(1)),
    );
    Fit { px, cells }
}

/// How a picture was prepared (logged by the TUI).
#[derive(Debug, Clone)]
pub struct PrepareStats {
    pub transform: Option<Duration>,
    pub decode: Duration,
    pub scale: Duration,
    pub encode: Duration,
    pub source_px: (u32, u32),
    pub box_px: (u32, u32),
    pub fit: Fit,
    /// How the payload was encoded (our own iTerm2 payload).
    pub encoding: Option<String>,
}

/// A picture encoded for the terminal.
pub enum Drawn {
    /// Drawn in ratatui's buffer (kitty placeholders, half blocks).
    Buffer(Protocol),
    /// Written next to the buffer: the escape sequence (iTerm2, sixel; see [`crate::raw_image`]).
    Raw(Arc<str>),
}

/// A prepared picture: the cells it takes (from 0,0) and how it is drawn.
pub struct Prepared {
    pub area: Rect,
    pub drawn: Drawn,
    /// How the payload was encoded, when it is our own ([`crate::iterm2_payload`]).
    pub encoding: Option<String>,
}

impl Prepared {
    fn new(proto: Protocol) -> Self {
        let area = proto.area();
        match raw_image::payload_of(&proto) {
            Some(seq) => Self { area, drawn: Drawn::Raw(seq), encoding: None },
            None => Self { area, drawn: Drawn::Buffer(proto), encoding: None },
        }
    }

    /// Draw at `at` (top-left, clipped to it): a buffer picture is rendered into the frame;
    /// a raw one reserves its cells and is returned, to be written after the frame. A kitty
    /// picture is returned too (without a payload) so the rectangle it leaves is repainted.
    pub fn draw(&self, f: &mut Frame<'_>, at: Rect, id: u64) -> Option<RawImage> {
        let rect = Rect { width: self.area.width.min(at.width), height: self.area.height.min(at.height), ..at };
        match &self.drawn {
            Drawn::Raw(seq) => {
                raw_image::reserve(f.buffer_mut(), rect);
                Some(RawImage::new(rect, id, Some(seq.clone())))
            }
            Drawn::Buffer(proto) => {
                f.render_widget(Image::new(proto), rect);
                matches!(proto, Protocol::Kitty(_)).then(|| RawImage::new(rect, id, None))
            }
        }
    }
}

/// Load `path` for `cells` cells and encode it for `picker`'s protocol (worker thread).
pub fn prepare(
    picker: &Picker,
    path: &Path,
    transforms: &[TransformSpec],
    bg: Option<[u8; 3]>,
    cells: (u16, u16),
    kitty_id: Option<u32>,
) -> Result<(Prepared, PrepareStats), String> {
    let cell_px = picker.font_size();
    let bpx = box_px(cells, cell_px);
    let (img, times) = image_load::load_timed(path, transforms, bpx, bg).map_err(|e| format!("{e:#}"))?;
    let source_px = img.dimensions();
    let t0 = Instant::now();
    let f = fit(source_px, cells, cell_px);
    let scaled = if f.px == source_px { img } else { img.resize_exact(f.px.0, f.px.1, FilterType::CatmullRom) };
    let scale = t0.elapsed();
    let t0 = Instant::now();
    let proto = encode_cells(picker, scaled, f.cells, kitty_id)?;
    let stats = PrepareStats {
        transform: times.transform,
        decode: times.decode,
        scale,
        encode: t0.elapsed(),
        source_px,
        box_px: bpx,
        fit: f,
        encoding: proto.encoding.clone(),
    };
    Ok((proto, stats))
}

/// Encode `img` (already at its final pixel size, at most `cells` cells of the picker's size) for
/// `picker`'s protocol. iTerm2 (8 bits per channel): our own lossless payload at the picture's
/// own pixel size ([`crate::iterm2_payload`]). Otherwise padded (transparent) to whole cells from
/// its top-left corner, so ratatui-image sends it as it is, never rescaled.
pub fn encode_cells(picker: &Picker, img: DynamicImage, cells: (u16, u16), kitty_id: Option<u32>) -> Result<Prepared, String> {
    let area = Rect { x: 0, y: 0, width: cells.0, height: cells.1 };
    if picker.protocol_type() == ProtocolType::Iterm2 && kitty_id.is_none() && crate::iterm2_payload::supported(&img) {
        let tmux = crate::image_detect::is_tmux(&|k: &str| std::env::var(k).ok());
        let e = crate::iterm2_payload::encode(&img, tmux)?;
        let encoding = format!("{}, PNG {} B, payload {} B", e.kind, e.png_len, e.payload.len());
        return Ok(Prepared { area, drawn: Drawn::Raw(Arc::from(e.payload)), encoding: Some(encoding) });
    }
    let cell_px = picker.font_size();
    let canvas_px = box_px(cells, cell_px);
    let canvas = if canvas_px == img.dimensions() {
        img
    } else {
        let mut c = RgbaImage::new(canvas_px.0, canvas_px.1);
        image::imageops::overlay(&mut c, &img.to_rgba8(), 0, 0);
        DynamicImage::ImageRgba8(c)
    };
    let proto = match kitty_id {
        Some(id) => Kitty::new(canvas, area, id, false).map(Protocol::Kitty),
        None => picker.new_protocol(canvas, area, Resize::Fit(None)),
    }
    .map_err(|e| format!("cannot encode image: {e}"))?;
    Ok(Prepared::new(proto))
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

impl PrepareStats {
    /// One log line.
    pub fn describe(&self, path: &Path, cells: (u16, u16), total: Duration) -> String {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let transform = match self.transform {
            Some(d) => format!("transform {} -> ", ms(d)),
            None => String::new(),
        };
        format!(
            "inline image {name} in {}x{} cells ({}x{} px box): {transform}{}x{} px, decode {}, scale {} to {}x{} px ({}x{} cells), encode {}{}; ready after {}",
            cells.0,
            cells.1,
            self.box_px.0,
            self.box_px.1,
            self.source_px.0,
            self.source_px.1,
            ms(self.decode),
            ms(self.scale),
            self.fit.px.0,
            self.fit.px.1,
            self.fit.cells.0,
            self.fit.cells.1,
            ms(self.encode),
            self.encoding.as_ref().map(|e| format!(" ({e})")).unwrap_or_default(),
            ms(total),
        )
    }
}

enum Slot {
    Pending,
    Ready { proto: Prepared, kitty_id: Option<u32> },
    Failed(String),
}

struct Done {
    key: Key,
    result: Result<(Prepared, PrepareStats), String>,
    kitty_id: Option<u32>,
    started: Instant,
}

/// What the caller must do after the frame.
#[derive(Debug, Default, Clone)]
pub struct DrawOutcome {
    /// The pictures were made for another picker (cell size, protocol): clear the terminal and
    /// draw again.
    pub needs_clear: bool,
    /// An image is still loading (the frame after it is ready shows it).
    pub loading: bool,
    /// Draw again at this time (a picture that moved is shown once it has settled).
    pub wake_at: Option<Instant>,
    /// Pictures to write after the frame / track ([`crate::raw_image::RawImages::finish`]).
    pub images: Vec<RawImage>,
    /// Pictures on screen (drawn, or held back while moving), for clicks.
    pub pictures: Vec<PictureHit>,
    /// Rectangles the placements blanked (marker and placeholder), whatever they show.
    pub covers: Vec<Rect>,
}

/// A picture on screen that a click opens in the zoomable overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureHit {
    /// Its cells.
    pub rect: Rect,
    pub path: PathBuf,
    pub transform: Option<TransformSpec>,
    /// Background the marker asked for.
    pub bg: Option<[u8; 3]>,
}

pub struct ImageDecorator {
    picker: Picker,
    /// Prepared pictures and the frame each was last used in.
    entries: HashMap<Key, (Slot, u64)>,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    /// What the previous frame drew: (rect drawn, picture).
    shown: HashSet<(Rect, Key)>,
    /// Where each placement of a picture was last frame (top to bottom), and when it last moved
    /// (`None`: never, since it appeared).
    places: HashMap<Key, Vec<(Rect, Option<Instant>)>>,
    /// Ids of this decorator's pictures ([`raw_image::id_of`] of it and the key).
    generation: u64,
    raw_output: String,
    logs: Vec<String>,
    frame_no: u64,
    next_kitty_id: u32,
}

impl ImageDecorator {
    pub fn new(picker: Picker) -> Self {
        let (done_tx, done_rx) = channel();
        Self {
            picker,
            entries: HashMap::new(),
            done_tx,
            done_rx,
            shown: HashSet::new(),
            places: HashMap::new(),
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            raw_output: String::new(),
            logs: Vec::new(),
            frame_no: 0,
            next_kitty_id: 0x00A6_0000,
        }
    }

    pub fn protocol(&self) -> ProtocolType {
        self.picker.protocol_type()
    }

    /// Whether this decorator draws with `picker`'s protocol and cell size.
    pub fn uses(&self, picker: &Picker) -> bool {
        self.picker.protocol_type() == picker.protocol_type() && self.picker.font_size() == picker.font_size()
    }

    /// Escape sequences to write before the next frame (kitty deletions).
    pub fn take_raw_output(&mut self) -> String {
        std::mem::take(&mut self.raw_output)
    }

    /// Log lines (how each picture was prepared) for the TUI log.
    pub fn take_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    /// Whether anything was drawn in the last frame.
    pub fn showing(&self) -> bool {
        !self.shown.is_empty()
    }

    /// Delete every kitty image this decorator sent (it is being replaced).
    pub fn forget_all(&mut self) {
        for (_, (slot, _)) in self.entries.drain() {
            if let Slot::Ready { kitty_id: Some(id), .. } = slot {
                self.raw_output.push_str(&crate::image_preview::kitty_delete_sequence(id));
            }
        }
        self.shown.clear();
    }

    /// Start preparing `key` on a worker thread.
    fn request(&mut self, key: Key, transform: Option<TransformSpec>) {
        self.entries.insert(key.clone(), (Slot::Pending, self.frame_no));
        let kitty_id = (self.picker.protocol_type() == ProtocolType::Kitty).then(|| {
            self.next_kitty_id = self.next_kitty_id.wrapping_add(1);
            self.next_kitty_id
        });
        let tx = self.done_tx.clone();
        let picker = self.picker.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let transforms: Vec<TransformSpec> = transform.into_iter().collect();
            let result = prepare(&picker, &key.path, &transforms, key.bg, (key.cols, key.rows), kitty_id);
            let _ = tx.send(Done { key, result, kitty_id, started });
        });
    }

    /// Take the pictures the worker finished: `true` when there was one (the next frame shows
    /// it, or its error).
    pub fn poll(&mut self) -> bool {
        self.collect_done()
    }

    fn collect_done(&mut self) -> bool {
        let mut any = false;
        while let Ok(done) = self.done_rx.try_recv() {
            any = true;
            let slot = match done.result {
                Ok((proto, stats)) => {
                    let line = stats.describe(&done.key.path, (done.key.cols, done.key.rows), done.started.elapsed());
                    self.logs.push(line);
                    Slot::Ready { proto, kitty_id: done.kitty_id }
                }
                Err(e) => {
                    self.logs.push(format!("inline image {}: {e}", done.key.path.display()));
                    Slot::Failed(e)
                }
            };
            self.entries.insert(done.key, (slot, self.frame_no));
        }
        any
    }

    /// Drop the least recently used entries past [`MAX_ENTRIES`] (never one still loading).
    fn evict(&mut self) {
        if self.entries.len() <= MAX_ENTRIES {
            return;
        }
        let mut by_age: Vec<(u64, Key)> = self
            .entries
            .iter()
            .filter(|(_, (s, _))| !matches!(s, Slot::Pending))
            .map(|(k, (_, used))| (*used, k.clone()))
            .collect();
        by_age.sort_by_key(|(u, _)| *u);
        let extra = self.entries.len() - MAX_ENTRIES;
        for (_, k) in by_age.into_iter().take(extra) {
            if let Some((Slot::Ready { kitty_id: Some(id), .. }, _)) = self.entries.remove(&k) {
                self.raw_output.push_str(&crate::image_preview::kitty_delete_sequence(id));
            }
        }
    }

    /// Draw `placements` (skipping those that intersect an occluder) on top of the frame.
    pub fn draw(&mut self, f: &mut Frame<'_>, placements: &[Placement], occluders: &[Rect], motion: &FrameMotion) -> DrawOutcome {
        self.frame_no += 1;
        self.collect_done();
        let now = Instant::now();
        let raw = raw_image::is_raw(self.picker.protocol_type());
        let mut out = DrawOutcome::default();
        let mut now_shown = HashSet::new();
        let mut now_places: HashMap<Key, Vec<(Rect, Option<Instant>)>> = HashMap::new();
        let mut prev_places = std::mem::take(&mut self.places);
        let screen = f.area();
        for p in placements {
            let cover = p.rect.intersection(screen);
            let rect = p.picture.intersection(cover);
            if cover != p.rect || rect != p.picture || rect.width == 0 || rect.height == 0 {
                continue;
            }
            if occluders.iter().any(|o| o.intersects(cover)) {
                continue;
            }
            // The marker and the placeholder never show through.
            f.render_widget(Clear, cover);
            if let Some(text) = &p.notice {
                out.covers.push(cover);
                badge(f, rect, &format!("{}: {text}", p.plugin));
                continue;
            }
            let remnant =
                motion.remnants.iter().find(|g| g.rect.intersects(rect) && (g.top, g.rect.x) != (rect.y as i32, rect.x)).copied();
            let mtime = match std::fs::metadata(&p.path) {
                Ok(m) if m.is_file() => m.modified().ok(),
                _ if remnant.is_some() => None,
                _ => {
                    out.covers.push(cover);
                    badge(f, rect, &format!("{}: image not found: {}", p.plugin, p.path.display()));
                    continue;
                }
            };
            let key = Key { path: p.path.clone(), mtime, cols: rect.width, rows: rect.height, bg: p.bg };
            let frame_no = self.frame_no;
            if !self.entries.contains_key(&key) && (remnant.is_none() || mtime.is_some()) {
                self.request(key.clone(), p.transform.clone());
            }
            // Where this placement was: at the same place, else where the terminal moved it
            // from with the text, else the next placement of the same picture (top to bottom).
            let carried = |was: Rect| {
                (was.x, was.width, was.height) == (rect.x, rect.width, rect.height)
                    && motion.shifts.iter().any(|s| s.carry(was) == Some(rect.y as i32))
            };
            let was = prev_places.get_mut(&key).and_then(|l| {
                let i = l
                    .iter()
                    .position(|(r, _)| *r == rect)
                    .or_else(|| l.iter().position(|(r, _)| carried(*r)))
                    .or_else(|| (!l.is_empty()).then_some(0))?;
                Some(l.remove(i))
            });
            let mut place = was.unwrap_or((rect, None));
            if place.0 != rect {
                // Moved by the terminal with the text: where the terminal shows it now.
                place = (rect, if carried(place.0) { place.1 } else { Some(now) });
            }
            now_places.entry(key.clone()).or_default().push(place);
            if let Some(g) = remnant {
                // What the terminal shows stays while it or this placement moves, and until this
                // one is ready (see `Remnant`).
                let ready = matches!(self.entries.get(&key), Some((Slot::Ready { .. }, _)));
                let until = [g.moved, place.1]
                    .into_iter()
                    .flatten()
                    .map(|m| m + settle_for(m, motion.user_scroll))
                    .filter(|t| *t > now)
                    .max();
                if !ready || until.is_some() || mtime.is_none() {
                    if let Some(t) = until {
                        out.wake_at = Some(out.wake_at.map_or(t, |w| w.min(t)));
                    }
                    // Still opens in the overlay when clicked.
                    out.pictures.push(PictureHit { rect: g.rect, path: p.path.clone(), transform: p.transform.clone(), bg: p.bg });
                    continue;
                }
            }
            out.covers.push(cover);
            let Some((slot, used)) = self.entries.get_mut(&key) else { continue };
            match slot {
                Slot::Pending => {
                    loading(f, rect, &p.path);
                    out.loading = true;
                }
                Slot::Failed(e) => {
                    *used = frame_no;
                    badge(f, rect, &format!("{}: {e}", p.plugin));
                }
                Slot::Ready { proto, .. } => {
                    *used = frame_no;
                    let a = proto.area;
                    let at = Rect { width: a.width.min(rect.width), height: a.height.min(rect.height), ..rect };
                    out.pictures.push(PictureHit { rect: at, path: p.path.clone(), transform: p.transform.clone(), bg: p.bg });
                    // Moving: blank until it has stayed put for SETTLE (one send, not one per frame).
                    if let Some(moved) = place.1.filter(|_| raw) {
                        let settled_at = moved + settle_for(moved, motion.user_scroll);
                        if now < settled_at {
                            out.wake_at = Some(out.wake_at.map_or(settled_at, |w| w.min(settled_at)));
                            continue;
                        }
                    }
                    let id = raw_image::id_of(&(self.generation, &key));
                    let drawn = proto.draw(f, rect, id);
                    out.images.extend(drawn);
                    now_shown.insert((at, key));
                }
            }
        }
        if self.picker.protocol_type() == ProtocolType::Kitty {
            // A kitty image no longer shown is deleted from the terminal (and its entry with it).
            let keep: HashSet<&Key> = now_shown.iter().map(|(_, k)| k).collect();
            let gone: Vec<Key> = self
                .entries
                .iter()
                .filter(|(k, (s, _))| matches!(s, Slot::Ready { .. }) && !keep.contains(k))
                .map(|(k, _)| k.clone())
                .collect();
            for k in gone {
                if let Some((Slot::Ready { kitty_id: Some(id), .. }, _)) = self.entries.remove(&k) {
                    self.raw_output.push_str(&crate::image_preview::kitty_delete_sequence(id));
                }
            }
        }
        self.evict();
        self.shown = now_shown;
        self.places = now_places;
        out
    }
}

/// A one-line notice in the top row of `rect` (an image that cannot be shown).
fn badge(f: &mut Frame<'_>, rect: Rect, msg: &str) {
    notice(f, rect, &format!("⚠ {msg}"), Color::LightRed);
}

/// The one-line notice while a picture is prepared.
fn loading(f: &mut Frame<'_>, rect: Rect, path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    notice(f, rect, &format!("⧗ loading {name}…"), Color::DarkGray);
}

fn notice(f: &mut Frame<'_>, rect: Rect, text: &str, color: Color) {
    let line = Rect { height: 1, ..rect };
    f.render_widget(Paragraph::new(Span::styled(text.to_string(), Style::default().fg(color))), line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn png(dir: &std::path::Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 255, 255])).save(&p).unwrap();
        p
    }

    fn draw(d: &mut ImageDecorator, t: &mut Terminal<TestBackend>, pl: &[Placement], occ: &[Rect]) -> DrawOutcome {
        let mut out = DrawOutcome::default();
        t.draw(|f| out = d.draw(f, pl, occ, &FrameMotion::default())).unwrap();
        out
    }

    /// Like [`draw`], with the frame's buffer as the decorator left it (skip flags included).
    fn draw_buf(d: &mut ImageDecorator, t: &mut Terminal<TestBackend>, pl: &[Placement]) -> (DrawOutcome, ratatui::buffer::Buffer) {
        let mut out = DrawOutcome::default();
        let mut buf = ratatui::buffer::Buffer::empty(Rect::default());
        t.draw(|f| {
            out = d.draw(f, pl, &[], &FrameMotion::default());
            buf = f.buffer_mut().clone();
        })
        .unwrap();
        (out, buf)
    }

    fn settle(d: &mut ImageDecorator, t: &mut Terminal<TestBackend>, pl: &[Placement]) -> DrawOutcome {
        for _ in 0..200 {
            let o = draw(d, t, pl, &[]);
            if !o.loading {
                return o;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("image never loaded");
    }

    #[test]
    fn draws_fitted_images_skips_occluded_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 40, 20);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut d = ImageDecorator::new(Picker::halfblocks());
        let place = Placement {
            rect: Rect::new(2, 2, 26, 5),
            picture: Rect::new(2, 2, 26, 5),
            plugin: "p".into(),
            path: p.clone(),
            transform: None,
            bg: None,
            notice: None,
        };
        settle(&mut d, &mut t, std::slice::from_ref(&place));
        assert!(d.showing());
        // Half blocks fill cells inside the rect only.
        let buf = t.backend().buffer().clone();
        let painted = |x: u16, y: u16| buf[(x, y)].symbol() != " " || buf[(x, y)].bg != Color::Reset;
        assert!(painted(2, 2));
        assert!(!painted(1, 2));
        // Occluded: not drawn.
        draw(&mut d, &mut t, std::slice::from_ref(&place), &[Rect::new(0, 0, 5, 5)]);
        assert!(!d.showing());
        // A missing file / unsupported type shows a badge.
        let missing = Placement { path: dir.join("nope.png"), ..place.clone() };
        draw(&mut d, &mut t, &[missing], &[]);
        let row: String = (2..29).map(|x| t.backend().buffer()[(x, 2)].symbol().to_string()).collect();
        assert!(row.contains("image not found"), "{row}");
        let svg = dir.join("x.svg");
        std::fs::write(&svg, "<svg/>").unwrap();
        let unsupported = Placement { path: svg, ..place.clone() };
        settle(&mut d, &mut t, &[unsupported]);
        let row: String = (2..29).map(|x| t.backend().buffer()[(x, 2)].symbol().to_string()).collect();
        assert!(row.contains("cannot show .svg"), "{row}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn iterm2_pictures_are_raw_and_held_back_while_they_move() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-mv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 8, 8);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Iterm2);
        let mut d = ImageDecorator::new(picker);
        let at = |y| Placement { rect: Rect::new(0, y, 10, 3), picture: Rect::new(0, y, 10, 3), plugin: "p".into(), path: p.clone(), transform: None, bg: None, notice: None };
        let first = settle(&mut d, &mut t, &[at(1)]);
        // Shown at once where it first appears: reserved cells, the sequence handed over.
        assert!(!first.needs_clear && first.wake_at.is_none());
        assert_eq!(first.images.len(), 1);
        let img = &first.images[0];
        assert!(img.payload.as_deref().is_some_and(|s| s.contains("\x1b]1337;File=")));
        let (same, buf) = draw_buf(&mut d, &mut t, &[at(1)]);
        assert!(buf[(0, 1)].skip, "cells reserved");
        assert!(buf.content().iter().all(|c| c.symbol().len() <= 4), "no payload in the buffer");
        assert_eq!(same.images[0].id, img.id, "same picture, same id");
        // Moved: blank (nothing handed over) until it stays put for SETTLE.
        let (moved, buf) = draw_buf(&mut d, &mut t, &[at(2)]);
        assert!(moved.images.is_empty(), "held back while moving");
        assert!(!buf[(0, 2)].skip && buf[(0, 2)].symbol() == " ", "its area is plain blank cells meanwhile");
        let wake = moved.wake_at.expect("a time to draw again");
        assert!(wake > Instant::now() && wake <= Instant::now() + SETTLE);
        assert!(!moved.needs_clear, "no full clear on a move");
        let still_moving = draw(&mut d, &mut t, &[at(3)], &[]);
        assert!(still_moving.images.is_empty() && still_moving.wake_at.is_some());
        std::thread::sleep(SETTLE + Duration::from_millis(20));
        let settled = draw(&mut d, &mut t, &[at(3)], &[]);
        assert_eq!(settled.images.len(), 1, "sent once it settled");
        assert_eq!((settled.images[0].rect.x, settled.images[0].rect.y), (0, 3), "at its new place");
        assert!(settled.wake_at.is_none());
        // Gone: nothing handed over (the caller repaints its rectangle).
        assert!(draw(&mut d, &mut t, &[], &[]).images.is_empty());
        // Half blocks: drawn in the buffer, never held back.
        let mut d = ImageDecorator::new(Picker::halfblocks());
        settle(&mut d, &mut t, &[at(1)]);
        let o = draw(&mut d, &mut t, &[at(2)], &[]);
        assert!(o.images.is_empty() && o.wake_at.is_none() && d.showing());
        // Kitty: tracked (no payload), the image is deleted from the terminal when no longer shown.
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        let mut d = ImageDecorator::new(picker);
        let o = settle(&mut d, &mut t, &[at(1)]);
        assert!(o.images.len() == 1 && o.images[0].payload.is_none());
        let o = draw(&mut d, &mut t, &[at(2)], &[]);
        assert!(o.images.len() == 1 && o.wake_at.is_none(), "kitty placeholders are not held back");
        assert!(d.take_raw_output().is_empty());
        draw(&mut d, &mut t, &[], &[]);
        assert!(d.take_raw_output().contains("a=d,d=I"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_the_terminal_scrolled_with_the_text_is_not_held_back() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-carry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 8, 8);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut d = ImageDecorator::new(crate::image_preview::picker_with(ProtocolType::Iterm2, (10, 20)));
        let at = |y| Placement { rect: Rect::new(0, y, 10, 2), picture: Rect::new(0, y, 10, 2), plugin: "p".into(), path: p.clone(), transform: None, bg: None, notice: None };
        let first = settle(&mut d, &mut t, &[at(6)]);
        let id = first.images[0].id;
        let pane = Rect::new(0, 0, 30, 12);
        let mut out = DrawOutcome::default();
        // Up 2 rows (SU), then down 3 (SD): drawn at once at its new place each time, same id.
        for (k, y) in [(2i16, 4u16), (-3, 7)] {
            let motion = FrameMotion { shifts: vec![Shift { region: pane, k }], ..Default::default() };
            t.draw(|f| out = d.draw(f, &[at(y)], &[], &motion)).unwrap();
            assert_eq!(out.images.len(), 1, "not held back");
            assert_eq!((out.images[0].rect.y, out.images[0].id), (y, id));
            assert!(out.wake_at.is_none());
        }
        // A move the terminal did not make (wrong distance, or another region): held back.
        let motion = FrameMotion { shifts: vec![Shift { region: pane, k: 1 }], ..Default::default() };
        t.draw(|f| out = d.draw(f, &[at(9)], &[], &motion)).unwrap();
        assert!(out.images.is_empty() && out.wake_at.is_some());
        // What is left of a picture scrolled partly out of the pane (top row 3, whole from row
        // 2), just moved by the terminal: a placement laid out again over it (the label row
        // above its marker left) is not drawn while it moves, nor before it is prepared ...
        let moving = FrameMotion { remnants: vec![Remnant { rect: Rect::new(0, 3, 8, 1), top: 2, moved: Some(Instant::now()) }], ..Default::default() };
        let mut buf = ratatui::buffer::Buffer::empty(Rect::default());
        let smaller = Placement { rect: Rect::new(0, 3, 10, 1), picture: Rect::new(0, 3, 10, 1), ..at(3) };
        let mut draw_smaller = |d: &mut ImageDecorator, t: &mut Terminal<TestBackend>, m: &FrameMotion| {
            let mut out = DrawOutcome::default();
            t.draw(|f| {
                out = d.draw(f, std::slice::from_ref(&smaller), &[], m);
                buf = f.buffer_mut().clone();
            })
            .unwrap();
            (out, buf.clone())
        };
        let (out, buf) = draw_smaller(&mut d, &mut t, &moving);
        assert!(out.images.is_empty() && out.covers.is_empty(), "{out:?}");
        assert!(out.wake_at.is_some_and(|w| w > Instant::now()), "drawn again once it settled: {out:?}");
        assert!(!buf[(0, 3)].skip, "its cells are left to the caller");
        assert_eq!(out.pictures.len(), 1, "it still opens on a click");
        // ... once neither moved for the settle time and it is prepared, it is drawn (sent once):
        // the screen at rest is what a full redraw shows.
        let still = FrameMotion { remnants: vec![Remnant { moved: Some(Instant::now() - SETTLE * 2), ..moving.remnants[0] }], ..Default::default() };
        let mut drawn = None;
        for _ in 0..200 {
            let (out, _) = draw_smaller(&mut d, &mut t, &still);
            if !out.images.is_empty() {
                drawn = Some(out);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut out = drawn.expect("the placement is drawn at rest");
        assert_eq!((out.images[0].rect.y, out.covers.clone()), (3, vec![Rect::new(0, 3, 10, 1)]));
        // The picture whole again where the remnant's picture is: drawn at once, moving or not.
        t.draw(|f| out = d.draw(f, &[at(2)], &[], &moving)).unwrap();
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.covers, vec![Rect::new(0, 2, 10, 2)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_move_after_the_users_wheel_settles_sooner() {
        let t0 = Instant::now();
        assert_eq!(settle_for(t0, None), SETTLE, "streamed output");
        assert_eq!(settle_for(t0 + Duration::from_millis(10), Some(t0)), USER_SETTLE);
        assert_eq!(settle_for(t0 + USER_SCROLL_WINDOW, Some(t0)), USER_SETTLE);
        assert_eq!(settle_for(t0 + USER_SCROLL_WINDOW + Duration::from_millis(1), Some(t0)), SETTLE, "long after the wheel");
        assert_eq!(settle_for(t0, Some(t0 + Duration::from_millis(5))), SETTLE, "moved before the wheel event");
        assert!(USER_SETTLE >= Duration::from_millis(50) && USER_SETTLE <= Duration::from_millis(60));
        // In the decorator: held for USER_SETTLE after a move that follows a wheel event.
        let dir = std::env::temp_dir().join(format!("agstew-deco-wheel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 8, 8);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut d = ImageDecorator::new(crate::image_preview::picker_with(ProtocolType::Iterm2, (10, 20)));
        let at = |y| Placement { rect: Rect::new(0, y, 10, 2), picture: Rect::new(0, y, 10, 2), plugin: "p".into(), path: p.clone(), transform: None, bg: None, notice: None };
        settle(&mut d, &mut t, &[at(1)]);
        let motion = FrameMotion { user_scroll: Some(Instant::now()), ..Default::default() };
        let mut out = DrawOutcome::default();
        let before = Instant::now();
        t.draw(|f| out = d.draw(f, &[at(4)], &[], &motion)).unwrap();
        let wake = out.wake_at.expect("held back");
        assert!(wake <= Instant::now() + USER_SETTLE && wake >= before + USER_SETTLE, "wakes after USER_SETTLE");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_identical_markers_are_two_pictures_each_tracked_on_its_own() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-two-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 8, 8);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut d = ImageDecorator::new(crate::image_preview::picker_with(ProtocolType::Iterm2, (10, 20)));
        let at = |y| Placement { rect: Rect::new(0, y, 10, 2), picture: Rect::new(0, y, 10, 2), plugin: "p".into(), path: p.clone(), transform: None, bg: None, notice: None };
        let o = settle(&mut d, &mut t, &[at(0), at(5)]);
        assert_eq!(o.images.len(), 2);
        // Only the second one moves: the first stays shown.
        let o = draw(&mut d, &mut t, &[at(0), at(6)], &[]);
        assert_eq!(o.images.len(), 1);
        assert_eq!(o.images[0].rect.y, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fit_scales_down_only_and_pads_to_whole_cells() {
        // Retina WezTerm: 17x34 px cells. An 800x360 picture in 54x12 cells (918x408 px).
        assert_eq!(box_px((54, 12), (17, 34)), (918, 408));
        let f = fit((800, 360), (54, 12), (17, 34));
        assert_eq!(f, Fit { px: (800, 360), cells: (48, 11) }, "never scaled up");
        // A box smaller than the picture: scaled down, aspect kept.
        let f = fit((1600, 720), (54, 12), (17, 34));
        assert_eq!(f.px, (906, 408));
        assert_eq!(f.cells, (54, 12));
        // Width-bound.
        let f = fit((2000, 100), (10, 10), (10, 20));
        assert_eq!(f, Fit { px: (100, 5), cells: (10, 1) });
        // Degenerate inputs stay at least one pixel / cell.
        assert_eq!(fit((0, 0), (0, 0), (0, 0)), Fit { px: (1, 1), cells: (1, 1) });
    }

    #[test]
    fn iterm2_picture_is_encoded_at_the_cells_real_pixel_size() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-px-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "big.png", 2000, 1000);
        let picker = crate::image_preview::picker_with(ProtocolType::Iterm2, (17, 34));
        let (proto, stats) = prepare(&picker, &p, &[], None, (40, 10), None).unwrap();
        // 40x10 cells of 17x34 px = 680x340 px: the picture is scaled down to it (not to 10x20
        // px cells) and sent at that size.
        assert_eq!(stats.box_px, (680, 340));
        assert_eq!(stats.fit, Fit { px: (680, 340), cells: (40, 10) });
        assert_eq!(proto.area, Rect::new(0, 0, 40, 10));
        let Drawn::Raw(seq) = &proto.drawn else { panic!("not written next to the buffer") };
        assert!(seq.contains("width=680px;height=340px"), "{}", &seq[..seq.len().min(200)]);
        let line = stats.describe(&p, (40, 10), Duration::from_millis(5));
        assert!(line.contains("680x340 px box") && line.contains("2000x1000 px"), "{line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marker_cells_are_blank_while_loading_and_after() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-blank-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 20, 10);
        let mut t = Terminal::new(TestBackend::new(30, 8)).unwrap();
        let mut d = ImageDecorator::new(Picker::halfblocks());
        let place = Placement { rect: Rect::new(0, 1, 30, 5), picture: Rect::new(0, 1, 29, 5), plugin: "p".into(), path: p.clone(), transform: None, bg: None, notice: None };
        let text = |t: &Terminal<TestBackend>, y: u16| -> String {
            (0..30).map(|x| t.backend().buffer()[(x, y)].symbol().to_string()).collect()
        };
        // The frame under the decoration holds the marker text; the decoration blanks it.
        let frame = |f: &mut Frame<'_>, d: &mut ImageDecorator| {
            for y in 0..8 {
                f.render_widget(Paragraph::new("agstew-img ⟪agstew:img /x rows=3⟫"), Rect::new(0, y, 30, 1));
            }
            d.draw(f, std::slice::from_ref(&place), &[], &FrameMotion::default())
        };
        let mut out = DrawOutcome::default();
        t.draw(|f| out = frame(f, &mut d)).unwrap();
        assert!(out.loading);
        assert!(text(&t, 1).contains("loading a.png"), "{}", text(&t, 1));
        for y in 2..6 {
            assert_eq!(text(&t, y).trim(), "", "row {y} not blanked");
        }
        assert!(text(&t, 0).contains("agstew-img"), "outside the rect");
        for _ in 0..200 {
            t.draw(|f| out = frame(f, &mut d)).unwrap();
            if !out.loading {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(d.showing());
        for y in 1..6 {
            assert!(!text(&t, y).contains("agstew"), "marker visible on row {y}: {}", text(&t, y));
        }
        assert!(d.take_logs().iter().any(|l| l.contains("inline image a.png")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn background_is_part_of_the_cache_key() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-bg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 20, 10);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut d = ImageDecorator::new(Picker::halfblocks());
        let place = |bg| Placement {
            rect: Rect::new(0, 0, 10, 3),
            picture: Rect::new(0, 0, 10, 3),
            plugin: "p".into(),
            path: p.clone(),
            transform: None,
            bg,
            notice: None,
        };
        settle(&mut d, &mut t, &[place(None)]);
        settle(&mut d, &mut t, &[place(Some([255, 255, 255]))]);
        settle(&mut d, &mut t, &[place(Some([0x23, 0x21, 0x36]))]);
        settle(&mut d, &mut t, &[place(None)]);
        let mut bgs: Vec<_> = d.entries.keys().map(|k| k.bg).collect();
        bgs.sort();
        assert_eq!(bgs, vec![None, Some([0x23, 0x21, 0x36]), Some([255, 255, 255])]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

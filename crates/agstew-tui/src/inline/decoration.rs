//! Host primitive: draw an image file inside a rectangle of the screen, on top of a pane.
//!
//! Independent of how the rectangle was found (see [`super::matcher`]): it takes
//! [`Placement`]s for the frame and the rectangles covered by popups, and
//! - loads each image once per (path, mtime, pixel size) on a worker thread, through the
//!   plugin's `transform` when it applies ([`crate::image_load`]); a failure shows a one-line
//!   badge in the placeholder instead of the image;
//! - fits it into the rectangle (aspect kept, left / top aligned, never scaled up) with a fixed
//!   [`ratatui_image`] protocol (cached per image and cell size) whose cells are marked `skip`,
//!   so ratatui's diff never paints over the picture while it stays in place;
//! - skips a placement that intersects an occluder (popup, menu, preview overlay);
//! - reports when a picture shown in the previous frame moved or disappeared: the terminal
//!   still has it (iTerm2 / sixel pixels, kitty placeholders) under cells ratatui believes
//!   unchanged, so the caller clears and repaints the whole screen (inside a synchronized
//!   update). A kitty image that is no longer shown is also deleted from the terminal.

use super::matcher::CellArea;
use crate::image_load;
use agstew_proto::TransformSpec;
use image::DynamicImage;
use ratatui::{
    layout::Rect,
    style::{Color, Style},
    text::Span,
    widgets::Paragraph,
    Frame,
};
use ratatui_image::{
    picker::{Picker, ProtocolType},
    protocol::{kitty::Kitty, Protocol},
    FilterType, Image, Resize,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::SystemTime;

/// Most decoded images kept.
const MAX_IMAGES: usize = 32;

/// One image to draw this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Absolute screen rectangle (cells).
    pub rect: Rect,
    /// Plugin that asked for it (badges name it).
    pub plugin: String,
    pub path: PathBuf,
    pub transform: Option<TransformSpec>,
}

impl Placement {
    /// A placement for a pane-relative `area` of a pane whose content starts at `origin`.
    pub fn in_pane(origin: Rect, area: CellArea, plugin: String, path: PathBuf, transform: Option<TransformSpec>) -> Self {
        Self {
            rect: Rect { x: origin.x + area.col, y: origin.y + area.row, width: area.width, height: area.height },
            plugin,
            path,
            transform,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ImgKey {
    path: PathBuf,
    mtime: Option<SystemTime>,
    px: (u32, u32),
}

enum Slot {
    Pending,
    Ready(Arc<DynamicImage>),
    Failed(String),
}

/// What the caller must do after the frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DrawOutcome {
    /// A picture of the previous frame moved or went away: clear the terminal and draw again.
    pub needs_clear: bool,
    /// An image is still loading: draw again soon.
    pub loading: bool,
}

pub struct ImageDecorator {
    picker: Picker,
    images: HashMap<ImgKey, (Slot, u64)>,
    protocols: HashMap<(ImgKey, u16, u16), (Protocol, Option<u32>)>,
    done_tx: Sender<(ImgKey, Result<DynamicImage, String>)>,
    done_rx: Receiver<(ImgKey, Result<DynamicImage, String>)>,
    /// What the previous frame drew: (rect drawn, image identity).
    shown: HashSet<(Rect, ImgKey, u16, u16)>,
    raw_output: String,
    frame_no: u64,
    next_kitty_id: u32,
}

impl ImageDecorator {
    pub fn new(picker: Picker) -> Self {
        let (done_tx, done_rx) = channel();
        Self {
            picker,
            images: HashMap::new(),
            protocols: HashMap::new(),
            done_tx,
            done_rx,
            shown: HashSet::new(),
            raw_output: String::new(),
            frame_no: 0,
            next_kitty_id: 0x00A6_0000,
        }
    }

    pub fn protocol(&self) -> ProtocolType {
        self.picker.protocol_type()
    }

    /// Escape sequences to write before the next frame (kitty deletions).
    pub fn take_raw_output(&mut self) -> String {
        std::mem::take(&mut self.raw_output)
    }

    /// Whether anything was drawn in the last frame.
    pub fn showing(&self) -> bool {
        !self.shown.is_empty()
    }

    fn px_box(&self, rect: Rect) -> (u32, u32) {
        let (fw, fh) = self.picker.font_size();
        ((rect.width as u32 * fw as u32).max(1), (rect.height as u32 * fh as u32).max(1))
    }

    /// Start loading `key` on a worker thread.
    fn request(&mut self, key: ImgKey, transform: Option<TransformSpec>) {
        self.images.insert(key.clone(), (Slot::Pending, self.frame_no));
        let tx = self.done_tx.clone();
        std::thread::spawn(move || {
            let transforms: Vec<TransformSpec> = transform.into_iter().collect();
            let r = image_load::load(&key.path, &transforms, key.px).map_err(|e| format!("{e:#}"));
            let _ = tx.send((key, r));
        });
    }

    fn collect_done(&mut self) {
        while let Ok((key, r)) = self.done_rx.try_recv() {
            let slot = match r {
                Ok(img) => Slot::Ready(Arc::new(img)),
                Err(e) => Slot::Failed(e),
            };
            self.images.insert(key, (slot, self.frame_no));
        }
        if self.images.len() > MAX_IMAGES {
            let mut by_age: Vec<(u64, ImgKey)> = self
                .images
                .iter()
                .filter(|(_, (s, _))| !matches!(s, Slot::Pending))
                .map(|(k, (_, used))| (*used, k.clone()))
                .collect();
            by_age.sort_by_key(|(u, _)| *u);
            for (_, k) in by_age.into_iter().take(self.images.len() - MAX_IMAGES) {
                self.images.remove(&k);
            }
        }
    }

    /// A protocol drawing `img` fitted into `cols` x `rows` cells.
    fn make_protocol(&mut self, img: &DynamicImage, cols: u16, rows: u16) -> Option<(Protocol, Option<u32>)> {
        let (fw, fh) = self.picker.font_size();
        let (fw, fh) = (fw.max(1) as f64, fh.max(1) as f64);
        let (bw, bh) = (cols as f64 * fw, rows as f64 * fh);
        let (iw, ih) = (img.width().max(1) as f64, img.height().max(1) as f64);
        let scale = (bw / iw).min(bh / ih).min(1.0);
        let (pw, ph) = (((iw * scale).floor() as u32).max(1), ((ih * scale).floor() as u32).max(1));
        let resized = if (pw, ph) == (img.width(), img.height()) {
            img.clone()
        } else {
            img.resize_exact(pw, ph, FilterType::Triangle)
        };
        let area = Rect {
            x: 0,
            y: 0,
            width: ((pw as f64 / fw).ceil() as u16).clamp(1, cols),
            height: ((ph as f64 / fh).ceil() as u16).clamp(1, rows),
        };
        if self.picker.protocol_type() == ProtocolType::Kitty {
            self.next_kitty_id = self.next_kitty_id.wrapping_add(1);
            let id = self.next_kitty_id;
            return Kitty::new(resized, area, id, false).ok().map(|k| (Protocol::Kitty(k), Some(id)));
        }
        self.picker.new_protocol(resized, area, Resize::Fit(None)).ok().map(|p| (p, None))
    }

    /// Draw `placements` (skipping those that intersect an occluder) on top of the frame.
    pub fn draw(&mut self, f: &mut Frame<'_>, placements: &[Placement], occluders: &[Rect]) -> DrawOutcome {
        self.frame_no += 1;
        self.collect_done();
        let mut out = DrawOutcome::default();
        let mut now_shown = HashSet::new();
        let screen = f.area();
        for p in placements {
            let rect = p.rect.intersection(screen);
            if rect != p.rect || rect.width == 0 || rect.height == 0 {
                continue;
            }
            if occluders.iter().any(|o| o.intersects(rect)) {
                continue;
            }
            let mtime = match std::fs::metadata(&p.path) {
                Ok(m) if m.is_file() => m.modified().ok(),
                _ => {
                    badge(f, rect, &format!("{}: image not found: {}", p.plugin, p.path.display()));
                    continue;
                }
            };
            let key = ImgKey { path: p.path.clone(), mtime, px: self.px_box(rect) };
            let img = match self.images.get_mut(&key) {
                None => {
                    self.request(key, p.transform.clone());
                    out.loading = true;
                    continue;
                }
                Some((Slot::Pending, _)) => {
                    out.loading = true;
                    continue;
                }
                Some((Slot::Failed(e), used)) => {
                    *used = self.frame_no;
                    let msg = format!("{}: {e}", p.plugin);
                    badge(f, rect, &msg);
                    continue;
                }
                Some((Slot::Ready(img), used)) => {
                    *used = self.frame_no;
                    img.clone()
                }
            };
            let pkey = (key.clone(), rect.width, rect.height);
            if !self.protocols.contains_key(&pkey) {
                match self.make_protocol(&img, rect.width, rect.height) {
                    Some(proto) => {
                        self.protocols.insert(pkey.clone(), proto);
                    }
                    None => {
                        badge(f, rect, &format!("{}: cannot encode image", p.plugin));
                        continue;
                    }
                }
            }
            let (proto, _) = &self.protocols[&pkey];
            let a = proto.area();
            let draw = Rect { x: rect.x, y: rect.y, width: a.width.min(rect.width), height: a.height.min(rect.height) };
            f.render_widget(Image::new(proto), draw);
            now_shown.insert((draw, key, rect.width, rect.height));
        }
        let halfblocks = self.picker.protocol_type() == ProtocolType::Halfblocks;
        out.needs_clear = !halfblocks && self.shown.iter().any(|s| !now_shown.contains(s));
        // Protocols not drawn this frame are dropped (a kitty image is deleted from the terminal).
        let used: HashSet<(ImgKey, u16, u16)> = now_shown.iter().map(|(_, k, w, h)| (k.clone(), *w, *h)).collect();
        let stale: Vec<_> = self.protocols.keys().filter(|k| !used.contains(*k)).cloned().collect();
        for k in stale {
            if let Some((_, Some(id))) = self.protocols.remove(&k) {
                self.raw_output.push_str(&crate::image_preview::kitty_delete_sequence(id));
            }
        }
        self.shown = now_shown;
        out
    }
}

/// A one-line notice in the top row of `rect` (an image that cannot be shown).
fn badge(f: &mut Frame<'_>, rect: Rect, msg: &str) {
    let line = Rect { height: 1, ..rect };
    let text: String = format!("⚠ {msg}");
    f.render_widget(
        Paragraph::new(Span::styled(text, Style::default().fg(Color::LightRed))),
        line,
    );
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
        t.draw(|f| out = d.draw(f, pl, occ)).unwrap();
        out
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
            plugin: "p".into(),
            path: p.clone(),
            transform: None,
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
    fn moving_an_image_asks_for_a_clear_except_with_half_blocks() {
        let dir = std::env::temp_dir().join(format!("agstew-deco-mv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = png(&dir, "a.png", 8, 8);
        let mut t = Terminal::new(TestBackend::new(30, 12)).unwrap();
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Iterm2);
        let mut d = ImageDecorator::new(picker);
        let at = |y| Placement { rect: Rect::new(0, y, 10, 3), plugin: "p".into(), path: p.clone(), transform: None };
        let first = settle(&mut d, &mut t, &[at(1)]);
        assert!(!first.needs_clear, "nothing shown before");
        assert!(!draw(&mut d, &mut t, &[at(1)], &[]).needs_clear, "same place");
        assert!(draw(&mut d, &mut t, &[at(2)], &[]).needs_clear, "moved");
        assert!(draw(&mut d, &mut t, &[], &[]).needs_clear, "gone");
        assert!(!draw(&mut d, &mut t, &[], &[]).needs_clear);
        // Kitty: the image is deleted from the terminal when it is no longer shown.
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        let mut d = ImageDecorator::new(picker);
        settle(&mut d, &mut t, &[at(1)]);
        assert!(d.take_raw_output().is_empty());
        draw(&mut d, &mut t, &[], &[]);
        assert!(d.take_raw_output().contains("a=d,d=I"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

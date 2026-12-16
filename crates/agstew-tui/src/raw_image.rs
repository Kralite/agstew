//! Pictures written to the terminal next to ratatui's buffer, not in it (iTerm2, sixel).
//!
//! `ratatui_image` draws an iTerm2 or sixel picture by putting its whole escape sequence
//! (hundreds of KB of base64) into the symbol of one buffer cell. ratatui's diff takes that
//! symbol's length as its width, so every cell after it (row-major order) is sent again on every
//! frame, and so is any later picture, in full. Over SSH that is megabytes per second for a
//! still screen.
//!
//! Here a picture's cells are reserved instead (blank, `skip`: ratatui never writes them, and
//! they stay one column wide), and the picture is written after the frame ([`RawImages::finish`]):
//! cursor to its top-left corner, the rectangle erased (`ECH` per row), the sequence, cursor
//! back (`DECSC` / `DECRC`). [`RawImages`] remembers what the terminal shows (rectangle and
//! picture id) and sends a picture again only when it is not there yet: first shown, moved, a
//! new id (file, size, background, cell size), the terminal cleared or resized
//! ([`RawImages::invalidate`]), or after something else covered its cells. A rectangle a picture
//! left (moved, gone, covered) is repainted from the frame's buffer: erased, then its cells
//! drawn again, so the old pixels never stay behind and the rest of the screen is untouched.
//!
//! Pictures drawn in the buffer (kitty placeholders) are tracked too (`payload: None`), only
//! so that their rectangle is repainted the same way when they leave it.

use crate::scroll_region::Shift;
use crate::snapshot::cell_width;
use ratatui::{
    backend::{Backend, CrosstermBackend},
    buffer::{Buffer, Cell},
    layout::Rect,
};
use ratatui_image::{picker::ProtocolType, protocol::Protocol};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Whether pictures of `protocol` are written next to the buffer (one-cell protocols).
pub fn is_raw(protocol: ProtocolType) -> bool {
    matches!(protocol, ProtocolType::Iterm2 | ProtocolType::Sixel)
}

/// The escape sequence that draws `proto` at the cursor (iTerm2, sixel); `None` for the
/// protocols drawn in the buffer (kitty, half blocks).
pub fn payload_of(proto: &Protocol) -> Option<Arc<str>> {
    if !matches!(proto, Protocol::ITerm2(_) | Protocol::Sixel(_)) {
        return None;
    }
    let area = proto.area();
    let area = Rect { x: 0, y: 0, width: area.width.max(1), height: area.height.max(1) };
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(ratatui_image::Image::new(proto), area, &mut buf);
    let seq = buf[(0, 0)].symbol();
    (seq.len() > 1).then(|| Arc::from(seq))
}

/// A stable id for anything hashable (a picture's cache key, a generation).
pub fn id_of(v: &impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// One picture of the frame.
#[derive(Debug, Clone)]
pub struct RawImage {
    /// Screen rectangle it covers (its visible part when it is clipped).
    pub rect: Rect,
    /// What is drawn (same id at the same place: nothing to send).
    pub id: u64,
    /// Sequence to write (iTerm2, sixel); `None`: drawn in the buffer, only tracked.
    pub payload: Option<Arc<str>>,
    /// Rows of the whole picture: top row (may be above the screen) and height. Differs from
    /// `rect` only for a picture the terminal scrolled partly out of a pane
    /// ([`crate::scroll_region`]): what is left of it stays, it is never sent like that.
    pub whole: (i32, u16),
}

impl RawImage {
    /// A whole picture at `rect`.
    pub fn new(rect: Rect, id: u64, payload: Option<Arc<str>>) -> Self {
        Self { rect, id, payload, whole: (rect.y as i32, rect.height) }
    }

    /// Whether only part of it is on screen (scrolled out of a pane by the terminal).
    pub fn clipped(&self) -> bool {
        self.whole != (self.rect.y as i32, self.rect.height)
    }

    fn same(&self, other: &RawImage) -> bool {
        self.rect == other.rect && self.id == other.id && self.whole == other.whole
    }
}

/// Blank the cells of `rect` and keep ratatui off them: the picture written there after the frame
/// stays as it is.
pub fn reserve(buf: &mut Buffer, rect: Rect) {
    let rect = rect.intersection(buf.area);
    for y in rect.top()..rect.bottom() {
        for x in rect.left()..rect.right() {
            let cell = &mut buf[(x, y)];
            cell.reset();
            cell.set_skip(true);
        }
    }
}

fn all_reserved(buf: &Buffer, rect: Rect) -> bool {
    let r = rect.intersection(buf.area);
    r == rect && (r.top()..r.bottom()).all(|y| (r.left()..r.right()).all(|x| buf[(x, y)].skip))
}

/// What a frame wrote next to the buffer (for logs and tests).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FinishStats {
    /// Pictures sent.
    pub sent: usize,
    /// Rectangles repainted because a picture left them.
    pub repainted: usize,
}

/// What the terminal shows outside ratatui's buffer.
#[derive(Debug, Default)]
pub struct RawImages {
    /// The pictures on screen (payloads kept: a clipped one is never sent again, but whether it
    /// is raw matters).
    on_screen: Vec<RawImage>,
    /// Rectangles whose terminal content is unknown after a scroll (a picture cut by a region's
    /// edge): repainted by the next [`Self::finish`].
    stale: Vec<Rect>,
    /// Pictures sent since this was made (logs, tests).
    pub total_sent: u64,
}

impl RawImages {
    /// The terminal was cleared (or resized, resumed): nothing it showed is there any more.
    pub fn invalidate(&mut self) {
        self.on_screen.clear();
        self.stale.clear();
    }

    /// Whether a picture is (believed) on screen.
    pub fn showing(&self) -> bool {
        !self.on_screen.is_empty()
    }

    /// The visible rectangles of the pictures written next to the buffer (iTerm2, sixel) that
    /// are on screen.
    pub fn raw_on_screen(&self) -> impl Iterator<Item = Rect> + '_ {
        self.on_screen.iter().filter(|s| s.payload.is_some()).map(|s| s.rect)
    }

    /// Every picture on screen (visible rectangles), raw or drawn in the buffer.
    pub fn all_on_screen(&self) -> impl Iterator<Item = Rect> + '_ {
        self.on_screen.iter().map(|s| s.rect)
    }

    /// Pictures on screen only in part (scrolled partly out of a pane by the terminal).
    pub fn clipped(&self) -> impl Iterator<Item = &RawImage> + '_ {
        self.on_screen.iter().filter(|s| s.clipped())
    }

    /// The pictures written next to the buffer that are on screen (whole or clipped).
    pub fn raw(&self) -> impl Iterator<Item = &RawImage> + '_ {
        self.on_screen.iter().filter(|s| s.payload.is_some())
    }

    /// The terminal scrolled `shifts` (written before this frame's cells): the pictures inside a
    /// region moved with it, clipped at its edge (a picture that left it is gone). A picture
    /// that a region's edge cut (the caller avoids that) is forgotten and its rectangles are
    /// repainted by the next [`Self::finish`].
    pub fn shift(&mut self, shifts: &[Shift]) {
        let mut kept = Vec::with_capacity(self.on_screen.len());
        for mut s in std::mem::take(&mut self.on_screen) {
            let Some(sh) = shifts.iter().find(|sh| sh.region.intersects(s.rect)) else {
                kept.push(s);
                continue;
            };
            if sh.carry(s.rect).is_none() {
                self.stale.push(s.rect);
                let part = s.rect.intersection(sh.region);
                if let Some((t, b)) = sh.visible_after(part.top(), part.bottom()) {
                    self.stale.push(Rect { y: t, height: b - t, ..part });
                }
                continue;
            }
            let Some((t, b)) = sh.visible_after(s.rect.top(), s.rect.bottom()) else { continue };
            s.whole.0 -= sh.k as i32;
            s.rect = Rect { y: t, height: b - t, ..s.rect };
            kept.push(s);
        }
        self.on_screen = kept;
    }

    /// The bytes to write right after ratatui wrote the frame `buf` (inside the same
    /// synchronized update): rectangles pictures left, repainted from `buf`, then the pictures
    /// of `frame` the terminal does not show yet. A picture whose cells something else covered
    /// in `buf` (not reserved) is not sent, and its old rectangle is repainted. A clipped
    /// picture of `frame` (see [`RawImage::whole`]) is only kept when the terminal shows exactly
    /// that; it is never sent.
    pub fn finish(&mut self, buf: &Buffer, frame: Vec<RawImage>) -> (String, FinishStats) {
        let mut out = String::new();
        let mut stats = FinishStats::default();
        let (mut frame, orphans): (Vec<RawImage>, Vec<RawImage>) = frame
            .into_iter()
            .filter(|r| r.payload.is_none() || all_reserved(buf, r.rect))
            .partition(|r| !r.clipped() || self.on_screen.iter().any(|s| s.same(r)));
        // A clipped picture the terminal does not show (never expected): its reserved cells
        // would stay as they are on screen; draw them blank.
        for o in &orphans {
            repaint_cells(buf, o.rect, true, &mut out);
            stats.repainted += 1;
        }
        let sends: Vec<Rect> = frame
            .iter()
            .filter(|f| f.payload.is_some() && !self.on_screen.iter().any(|s| s.same(f)))
            .map(|f| f.rect)
            .collect();
        let stale = std::mem::take(&mut self.stale);
        let left = self.on_screen.iter().filter(|s| !frame.iter().any(|f| f.same(s))).map(|s| s.rect);
        for rect in stale.into_iter().chain(left) {
            // Replaced by a picture that erases its rectangle itself.
            if sends.iter().any(|r| r.intersection(rect) == rect) {
                continue;
            }
            repaint(buf, rect, &mut out);
            stats.repainted += 1;
        }
        for f in &frame {
            let Some(payload) = &f.payload else { continue };
            if self.on_screen.iter().any(|s| s.same(f)) {
                continue;
            }
            send(f.rect, payload, &mut out);
            stats.sent += 1;
        }
        self.total_sent += stats.sent as u64;
        frame.retain(|f| f.rect.width > 0 && f.rect.height > 0);
        self.on_screen = frame;
        (out, stats)
    }
}

/// Cursor to `(x, y)` (0-based).
fn cup(out: &mut String, x: u16, y: u16) {
    let _ = write!(out, "\x1b[{};{}H", y as u32 + 1, x as u32 + 1);
}

/// Erase `rect` (its pixels and text), then draw `payload` from its top-left corner; the cursor
/// and its attributes are left as they were.
fn send(rect: Rect, payload: &str, out: &mut String) {
    out.push_str("\x1b7");
    for y in rect.top()..rect.bottom() {
        cup(out, rect.x, y);
        let _ = write!(out, "\x1b[{}X", rect.width);
    }
    cup(out, rect.x, rect.y);
    out.push_str(payload);
    out.push_str("\x1b8");
}

/// Erase what the terminal shows in `rect` and draw the cells `buf` has there again. Reserved
/// (`skip`) cells are left alone: they belong to a picture of this frame.
fn repaint(buf: &Buffer, rect: Rect, out: &mut String) {
    repaint_cells(buf, rect, false, out)
}

/// [`repaint`]; with `all`, reserved cells too.
fn repaint_cells(buf: &Buffer, rect: Rect, all: bool, out: &mut String) {
    let rect = rect.intersection(buf.area);
    let mut cells: Vec<(u16, u16, &Cell)> = Vec::new();
    let skip = |x: u16, y: u16| !all && buf[(x, y)].skip;
    out.push_str("\x1b7");
    for y in rect.top()..rect.bottom() {
        let mut x = rect.left();
        while x < rect.right() {
            if skip(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < rect.right() && !skip(x, y) {
                x += 1;
            }
            cup(out, start, y);
            let _ = write!(out, "\x1b[{}X", x - start);
            // The run's cells; the cells a wide glyph covers are not drawn over it.
            let mut cx = start;
            while cx < x {
                let cell = &buf[(cx, y)];
                cells.push((cx, y, cell));
                cx += cell_width(cell.symbol()).max(1);
            }
        }
    }
    let mut bytes: Vec<u8> = Vec::new();
    {
        let mut backend = CrosstermBackend::new(&mut bytes);
        let _ = backend.draw(cells.into_iter());
        let _ = Backend::flush(&mut backend);
    }
    out.push_str(&String::from_utf8_lossy(&bytes));
    out.push_str("\x1b8");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn img(rect: Rect, id: u64) -> RawImage {
        RawImage::new(rect, id, Some(Arc::from(format!("<pic{id}>").as_str())))
    }

    /// A 20x8 frame with `pics` reserved and "x" everywhere else.
    fn frame(pics: &[Rect]) -> Buffer {
        let mut buf = Buffer::filled(Rect::new(0, 0, 20, 8), Cell::new("x"));
        for r in pics {
            reserve(&mut buf, *r);
        }
        buf
    }

    fn sends(out: &str) -> Vec<String> {
        out.match_indices("<pic").map(|(i, _)| out[i..].split('>').next().unwrap().to_string() + ">").collect()
    }

    #[test]
    fn a_picture_is_sent_once_while_it_stays() {
        let mut r = RawImages::default();
        let a = Rect::new(2, 1, 5, 3);
        let (out, st) = r.finish(&frame(&[a]), vec![img(a, 1)]);
        assert_eq!(sends(&out), vec!["<pic1>"]);
        assert_eq!(st, FinishStats { sent: 1, repainted: 0 });
        // Erased first (one ECH per row), at its top-left corner, cursor saved and restored.
        assert!(out.starts_with("\x1b7\x1b[2;3H\x1b[5X\x1b[3;3H\x1b[5X\x1b[4;3H\x1b[5X\x1b[2;3H<pic1>\x1b8"), "{out:?}");
        for _ in 0..3 {
            let (out, st) = r.finish(&frame(&[a]), vec![img(a, 1)]);
            assert_eq!((out.as_str(), st), ("", FinishStats::default()), "nothing new");
        }
        assert_eq!(r.total_sent, 1);
    }

    #[test]
    fn two_pictures_are_sent_once_each() {
        let mut r = RawImages::default();
        let (a, b) = (Rect::new(0, 0, 4, 2), Rect::new(0, 4, 4, 2));
        let (out, _) = r.finish(&frame(&[a, b]), vec![img(a, 1), img(b, 2)]);
        assert_eq!(sends(&out), vec!["<pic1>", "<pic2>"]);
        let (out, _) = r.finish(&frame(&[a, b]), vec![img(a, 1), img(b, 2)]);
        assert!(out.is_empty());
        // Only the one that changed (a new file / size / background: a new id) goes out.
        let (out, st) = r.finish(&frame(&[a, b]), vec![img(a, 1), img(b, 3)]);
        assert_eq!(sends(&out), vec!["<pic3>"]);
        assert_eq!(st.repainted, 0, "the new picture erases its own rectangle");
    }

    #[test]
    fn a_moved_picture_is_sent_at_its_new_place_and_its_old_place_repainted() {
        let mut r = RawImages::default();
        let (a, b) = (Rect::new(1, 1, 3, 2), Rect::new(1, 2, 3, 2));
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        let (out, st) = r.finish(&frame(&[b]), vec![img(b, 1)]);
        assert_eq!(st, FinishStats { sent: 1, repainted: 1 });
        // Old rectangle: row 1 (its own row) erased and redrawn; row 2 is the new picture's.
        let repaint_at = out.find("\x1b[2;2H\x1b[3X").expect("old row erased");
        let send_at = out[..out.find("<pic1>").unwrap()].rfind("\x1b7").unwrap();
        assert!(!out[..send_at].contains("\x1b[3;2H"), "the new picture's row is not repainted: {out:?}");
        assert!(out[repaint_at..].contains("xxx"), "cells drawn again: {out:?}");
        assert!(repaint_at < out.find("<pic1>").unwrap(), "repaint before the picture");
        assert!(!out.contains("\x1b[2J"), "no full clear");
    }

    #[test]
    fn a_picture_that_leaves_or_is_covered_is_erased_and_comes_back_once() {
        let mut r = RawImages::default();
        let a = Rect::new(0, 0, 4, 2);
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        // Gone: its rectangle is repainted from the buffer.
        let (out, st) = r.finish(&frame(&[]), vec![]);
        assert_eq!(st, FinishStats { sent: 0, repainted: 1 });
        assert!(out.contains("\x1b[1;1H\x1b[4X") && out.contains("xxxx"), "{out:?}");
        assert!(!r.showing());
        // Back: sent again.
        let (out, _) = r.finish(&frame(&[a]), vec![img(a, 1)]);
        assert_eq!(sends(&out), vec!["<pic1>"]);
        // Something drew over one of its cells (a popup): not sent, the rectangle repainted.
        let mut covered = frame(&[a]);
        covered[(1, 1)] = Cell::new("#");
        let (out, st) = r.finish(&covered, vec![img(a, 1)]);
        assert_eq!(st, FinishStats { sent: 0, repainted: 1 });
        assert!(out.contains('#'));
        // Uncovered again: sent once.
        let (out, _) = r.finish(&frame(&[a]), vec![img(a, 1)]);
        assert_eq!(sends(&out), vec!["<pic1>"]);
        let (out, _) = r.finish(&frame(&[a]), vec![img(a, 1)]);
        assert!(out.is_empty());
    }

    #[test]
    fn after_a_clear_every_picture_is_sent_again() {
        let mut r = RawImages::default();
        let (a, b) = (Rect::new(0, 0, 4, 2), Rect::new(5, 0, 4, 2));
        r.finish(&frame(&[a, b]), vec![img(a, 1), img(b, 2)]);
        r.invalidate();
        let (out, st) = r.finish(&frame(&[a, b]), vec![img(a, 1), img(b, 2)]);
        assert_eq!(sends(&out), vec!["<pic1>", "<pic2>"]);
        assert_eq!(st.repainted, 0, "a cleared terminal needs no erasing");
    }

    #[test]
    fn buffer_pictures_are_tracked_but_never_sent() {
        let mut r = RawImages::default();
        let a = Rect::new(0, 0, 4, 2);
        let kitty = RawImage::new(a, 9, None);
        // A kitty picture's cells hold placeholders (not reserved): tracked as it is.
        let (out, _) = r.finish(&frame(&[]), vec![kitty.clone()]);
        assert!(out.is_empty());
        assert!(r.showing());
        let (out, _) = r.finish(&frame(&[]), vec![kitty]);
        assert!(out.is_empty());
        // Gone: repainted like any other.
        let (out, st) = r.finish(&frame(&[]), vec![]);
        assert_eq!(st.repainted, 1);
        assert!(out.contains("\x1b[1;1H\x1b[4X"));
    }

    fn shift(region: Rect, k: i16) -> Shift {
        Shift { region, k }
    }

    #[test]
    fn a_picture_the_terminal_scrolled_is_on_screen_at_its_new_place() {
        let mut r = RawImages::default();
        let a = Rect::new(2, 4, 5, 2);
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        r.shift(&[shift(Rect::new(0, 0, 20, 8), 3)]);
        let moved = Rect::new(2, 1, 5, 2);
        let (out, st) = r.finish(&frame(&[moved]), vec![img(moved, 1)]);
        assert_eq!((out.as_str(), st), ("", FinishStats::default()), "neither sent nor repainted");
        // A picture outside the region does not move.
        let (b, c) = (Rect::new(0, 0, 4, 2), Rect::new(0, 4, 4, 2));
        let mut r = RawImages::default();
        r.finish(&frame(&[b, c]), vec![img(b, 1), img(c, 2)]);
        r.shift(&[shift(Rect::new(0, 3, 20, 5), 1)]);
        let c2 = Rect::new(0, 3, 4, 2);
        let (out, st) = r.finish(&frame(&[b, c2]), vec![img(b, 1), img(c2, 2)]);
        assert_eq!((out.as_str(), st.sent), ("", 0));
    }

    #[test]
    fn a_picture_scrolled_partly_out_stays_clipped_and_is_sent_whole_when_back() {
        let region = Rect::new(0, 0, 20, 8);
        let mut r = RawImages::default();
        let a = Rect::new(2, 1, 5, 3);
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        r.shift(&[shift(region, 2)]);
        let ghost = r.clipped().next().expect("clipped").clone();
        assert_eq!((ghost.rect, ghost.whole), (Rect::new(2, 0, 5, 2), (-1, 3)));
        // Kept as it is (the caller reserves its cells): nothing sent, nothing erased.
        let (out, st) = r.finish(&frame(&[ghost.rect]), vec![ghost.clone()]);
        assert_eq!((out.as_str(), st), ("", FinishStats::default()));
        // Scrolled further: what is left moves on, then it is gone.
        r.shift(&[shift(region, 1)]);
        let ghost = r.clipped().next().expect("clipped").clone();
        assert_eq!((ghost.rect, ghost.whole), (Rect::new(2, 0, 5, 1), (-2, 3)));
        r.finish(&frame(&[ghost.rect]), vec![ghost.clone()]);
        // Back down by 2 (the rows that left the region are gone in the terminal): what is left
        // moves down, the picture is whole again in the frame and sent whole, over the remnant.
        r.shift(&[shift(region, -2)]);
        let rest = r.clipped().next().expect("still a remnant").clone();
        assert_eq!((rest.rect, rest.whole), (Rect::new(2, 2, 5, 1), (0, 3)));
        let whole = Rect::new(2, 0, 5, 3);
        let (out, st) = r.finish(&frame(&[whole]), vec![img(whole, 1)]);
        assert_eq!(sends(&out), vec!["<pic1>"]);
        assert_eq!(st, FinishStats { sent: 1, repainted: 0 }, "the send erases the remnant");
        let (out, _) = r.finish(&frame(&[whole]), vec![img(whole, 1)]);
        assert!(out.is_empty());
        // Scrolled entirely out in one step: forgotten, nothing to repaint.
        r.shift(&[shift(region, 5)]);
        assert!(!r.showing());
    }

    #[test]
    fn a_clipped_picture_that_is_covered_or_unknown_is_erased() {
        let region = Rect::new(0, 0, 20, 8);
        let mut r = RawImages::default();
        let a = Rect::new(2, 1, 5, 3);
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        r.shift(&[shift(region, 2)]);
        // Not kept by the frame (a popup, or the text under it changed): repainted from the frame.
        let (out, st) = r.finish(&frame(&[]), vec![]);
        assert_eq!(st, FinishStats { sent: 0, repainted: 1 });
        assert!(out.contains("\x1b[1;3H\x1b[5X") && out.contains("xxxxx"), "{out:?}");
        assert!(!r.showing());
        // A clipped picture the terminal does not show is never sent: its cells are drawn blank.
        let mut unknown = img(Rect::new(0, 0, 4, 1), 7);
        unknown.whole = (-2, 3);
        let (out, st) = r.finish(&frame(&[unknown.rect]), vec![unknown]);
        assert_eq!((sends(&out).len(), st.repainted), (0, 1));
        assert!(out.contains("\x1b[1;1H\x1b[4X"), "{out:?}");
        assert!(!r.showing());
    }

    #[test]
    fn a_picture_cut_by_a_region_edge_is_forgotten_and_repainted() {
        let mut r = RawImages::default();
        let a = Rect::new(0, 2, 4, 4);
        r.finish(&frame(&[a]), vec![img(a, 1)]);
        // The region covers rows 0-3 only: rows 2-3 of the picture moved up by one, 4-5 stayed.
        r.shift(&[shift(Rect::new(0, 0, 20, 4), 1)]);
        assert!(!r.showing());
        let (out, st) = r.finish(&frame(&[]), vec![]);
        assert_eq!(st.repainted, 2, "its old rectangle and the part that moved");
        assert!(out.contains("\x1b[2;1H\x1b[4X") && out.contains("\x1b[3;1H\x1b[4X"), "{out:?}");
    }

    #[test]
    fn repaint_keeps_styles_and_wide_glyphs_and_skips_reserved_cells() {
        let mut buf = frame(&[Rect::new(3, 0, 2, 1)]);
        buf[(0, 0)] = Cell::new("界");
        buf[(1, 0)] = Cell::new(" ");
        buf[(2, 0)].set_fg(Color::Red);
        let mut out = String::new();
        repaint(&buf, Rect::new(0, 0, 6, 1), &mut out);
        // Two runs: cells 0-2, then 5 (3-4 are reserved for a picture).
        assert!(out.contains("\x1b[1;1H\x1b[3X") && out.contains("\x1b[1;6H\x1b[1X"), "{out:?}");
        assert!(out.contains("界x") || out.contains("界\x1b"), "the wide glyph's second cell is not drawn: {out:?}");
        assert!(out.contains("\x1b[38;5;9m") || out.contains("\x1b[31m") || out.contains("38;5;1"), "style kept: {out:?}");
    }

    #[test]
    fn iterm2_payload_is_the_whole_sequence_of_one_cell() {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(20, 40, image::Rgba([1, 2, 3, 255])));
        let picker = crate::image_preview::picker_with(ProtocolType::Iterm2, (10, 20));
        let proto = picker.new_protocol(img, Rect::new(0, 0, 2, 2), ratatui_image::Resize::Fit(None)).unwrap();
        let p = payload_of(&proto).expect("iterm2 payload");
        assert!(p.contains("\x1b]1337;File=inline=1;") && p.contains("width=20px;height=40px"), "{}", &p[..80]);
        assert!(payload_of(&ratatui_image::picker::Picker::halfblocks().new_protocol(
            image::DynamicImage::new_rgba8(4, 4),
            Rect::new(0, 0, 2, 2),
            ratatui_image::Resize::Fit(None)
        ).unwrap()).is_none());
    }
}

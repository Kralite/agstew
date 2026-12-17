//! Terminal-side scrolling of a pane's rectangle, so that pictures written next to ratatui's
//! buffer ([`crate::raw_image`]: iTerm2, sixel) move with the text instead of being blanked and
//! sent again.
//!
//! A terminal that keeps such a picture as slices attached to cells (WezTerm) moves those cells
//! when a region scrolls: top/bottom margins (`DECSTBM`), left/right margins (`DECSLRM`, only in
//! `DECLRMM` mode, `CSI ? 69 h`) and `SU` / `SD` (`CSI n S` / `CSI n T`). Rows that leave the
//! region are discarded, so a picture scrolled half out of a pane is clipped at its edge.
//!
//! Per frame and pane ([`detect`]): the pane's rows (before pictures are drawn) are compared with
//! the previous frame's; when a run of rows (with a row of unique content in it) moved by the
//! same `k` rows and every picture on screen in the pane lies inside (or wholly outside) the rows
//! that moved, the TUI writes [`Shift::sequence`] before the frame's cells, models the result in
//! its copy of what the terminal shows ([`Shift::apply`]) and writes only the cells that differ
//! from it. Anything else falls back to drawing the frame as usual (pictures that moved are held
//! back and sent again). The move taken is the one that proves the most pictures of the pane where
//! the terminal then shows them: the one found, none, or the move a picture's own recorded text
//! shows ([`crate::raw_image::RawImage::relocate`]: an app's redraw read in parts, the frame in
//! between moved only some rows). Whatever the detection decided, a picture the terminal shows
//! without its marker placing it this frame is kept only while the pane's text proves where it is
//! ([`crate::raw_image::RawImage::proof`]; for a moment while the text is still changing);
//! otherwise it is erased and sent again once whole.
//!
//! The margins and `DECLRMM` are reset at the end of the same sequence (and by
//! [`crate::term::restore_sequence`]). `DECLRMM` changes the meaning of `CSI s` (it sets the
//! left/right margins instead of saving the cursor): the TUI saves the cursor with `ESC 7` /
//! `ESC 8` only.
//!
//! Which terminals do it: [`decide`] (WezTerm by its `XTVERSION` name or `TERM_PROGRAM`, off
//! elsewhere until tested; `AGSTEW_IMAGE_SCROLL=1` / `0` forces it).

use ratatui::{
    buffer::{Buffer, Cell},
    layout::Rect,
};
use std::hash::{Hash, Hasher};

/// Environment variable forcing terminal-side scrolling of pictures on (`1`, `on`, `yes`,
/// `true`) or off (`0`, `off`, `no`, `false`).
pub const ENV_IMAGE_SCROLL: &str = "AGSTEW_IMAGE_SCROLL";

/// One region of the screen the terminal scrolls by `k` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shift {
    /// The rectangle scrolled (a pane's columns, some of its rows).
    pub region: Rect,
    /// Rows the content moves: `> 0` up (`SU`, new rows at the bottom), `< 0` down (`SD`, new
    /// rows at the top). Never 0, and `|k|` is less than the region's height.
    pub k: i16,
}

fn inside(outer: Rect, r: Rect) -> bool {
    r.width > 0
        && r.height > 0
        && r.x >= outer.x
        && r.y >= outer.y
        && r.right() <= outer.right()
        && r.bottom() <= outer.bottom()
}

impl Shift {
    /// The top row a rectangle lying inside the region has after the shift (it may now reach
    /// outside the region, even above the screen); `None` when it does not lie inside.
    pub fn carry(&self, r: Rect) -> Option<i32> {
        inside(self.region, r).then(|| r.y as i32 - self.k as i32)
    }

    /// The rows of the region still showing what was in `rows` (screen rows `[top, bottom)`,
    /// inside the region) after the shift; `None` when it all left the region.
    pub fn visible_after(&self, top: u16, bottom: u16) -> Option<(u16, u16)> {
        let (t, b) = (top as i32 - self.k as i32, bottom as i32 - self.k as i32);
        let (t, b) = (t.max(self.region.y as i32), b.min(self.region.bottom() as i32));
        (t < b).then_some((t as u16, b as u16))
    }

    /// The bytes that make the terminal scroll the region (cursor and attributes saved and
    /// restored with `ESC 7` / `ESC 8`; margins and `DECLRMM` reset at the end). `screen_width`
    /// is the terminal's width in columns.
    pub fn sequence(&self, screen_width: u16) -> String {
        let r = self.region;
        let dir = if self.k > 0 { 'S' } else { 'T' };
        format!(
            "\x1b7\x1b[0m\x1b[?69h\x1b[{};{}r\x1b[{};{}s\x1b[{};{}H\x1b[{}{dir}{}\x1b8",
            r.y as u32 + 1,
            r.bottom(),
            r.x as u32 + 1,
            r.right(),
            r.y as u32 + 1,
            r.x as u32 + 1,
            self.k.unsigned_abs(),
            reset_sequence(screen_width),
        )
    }

    /// Do to `buf` (a copy of what the terminal shows) what [`Self::sequence`] does to the
    /// terminal: the region's rows move by `k`, the rows it uncovers are blank.
    pub fn apply(&self, buf: &mut Buffer) {
        let r = self.region.intersection(buf.area);
        if r.height == 0 || self.k == 0 {
            return;
        }
        let k = self.k.unsigned_abs().min(r.height);
        let row = |buf: &Buffer, y: u16| -> Vec<Cell> { (r.left()..r.right()).map(|x| buf[(x, y)].clone()).collect() };
        let put = |buf: &mut Buffer, y: u16, cells: Vec<Cell>| {
            for (x, c) in (r.left()..r.right()).zip(cells) {
                buf[(x, y)] = c;
            }
        };
        let blank = vec![Cell::EMPTY; r.width as usize];
        if self.k > 0 {
            for y in r.top()..r.bottom() - k {
                let cells = row(buf, y + k);
                put(buf, y, cells);
            }
            for y in r.bottom() - k..r.bottom() {
                put(buf, y, blank.clone());
            }
        } else {
            for y in (r.top() + k..r.bottom()).rev() {
                let cells = row(buf, y - k);
                put(buf, y, cells);
            }
            for y in r.top()..r.top() + k {
                put(buf, y, blank.clone());
            }
        }
    }
}

/// Margins back to the whole screen, `DECLRMM` off (in this order: `CSI l;r s` only sets the
/// margins while `DECLRMM` is on), top/bottom margins reset.
pub fn reset_sequence(screen_width: u16) -> String {
    format!("\x1b[1;{}s\x1b[?69l\x1b[r", screen_width.max(1))
}

/// A hash of the cells of row `y`, columns `[x0, x1)`.
pub fn row_hash(buf: &Buffer, y: u16, x0: u16, x1: u16) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for x in x0..x1 {
        buf[(x, y)].hash(&mut h);
    }
    h.finish()
}

/// How the content of `pane` moved between two frames (`prev`, `cur`: the frames' cells before
/// pictures were drawn), when the terminal can move the `pictures` on screen in it (their
/// visible rectangles) with the text: the longest run of rows that all moved by the same `k`,
/// grown by the `|k|` rows that scroll in, such that every picture lies inside it or wholly
/// outside it, and at least one inside. `None` when nothing moved, when nothing moved
/// uniformly, or when a picture would be cut by the region's edge.
///
/// Only a row whose content is unique in the pane, before and after, tells where it moved to:
/// a run counts when it holds one. Rows that repeat (blank lines, the placeholder rows under a
/// picture, two identical blocks) match at several distances; a run of them alone (the rows
/// under a picture compared one row up) is never taken for a move, and the rows under a picture
/// that did not change say nothing about whether the text around it moved.
pub fn detect(prev: &Buffer, cur: &Buffer, pane: Rect, pictures: &[Rect]) -> Option<Shift> {
    // DECSLRM ignores margins less than two columns apart (the whole width would scroll).
    if prev.area != cur.area || pane.intersection(cur.area) != pane || pane.height < 2 || pane.width < 2 {
        return None;
    }
    let pictures: Vec<Rect> = pictures.iter().copied().filter(|p| p.intersects(pane)).collect();
    if pictures.is_empty() || pictures.iter().any(|p| !inside(pane, *p)) {
        return None;
    }
    let h = pane.height as i32;
    let (x0, x1) = (pane.left(), pane.right());
    let old: Vec<u64> = (pane.top()..pane.bottom()).map(|y| row_hash(prev, y, x0, x1)).collect();
    let new: Vec<u64> = (pane.top()..pane.bottom()).map(|y| row_hash(cur, y, x0, x1)).collect();
    if old == new {
        return None;
    }
    let blank = {
        let mut b = Buffer::empty(Rect::new(0, 0, pane.width, 1));
        b.reset();
        row_hash(&b, 0, 0, pane.width)
    };
    let mut seen: std::collections::HashMap<u64, (u32, u32)> = std::collections::HashMap::new();
    for (o, n) in old.iter().zip(&new) {
        seen.entry(*o).or_default().0 += 1;
        seen.entry(*n).or_default().1 += 1;
    }
    let unique = |v: u64| v != blank && seen.get(&v) == Some(&(1, 1));
    // Every run of rows that moved by the same `k`, with a unique row in it: (k, first row, end).
    let mut runs: Vec<(i32, i32, i32)> = Vec::new();
    for step in 1..h {
        for k in [step, -step] {
            let (lo, hi) = ((-k).max(0), (h - k).min(h));
            let mut a = lo;
            while a < hi {
                if new[a as usize] != old[(a + k) as usize] {
                    a += 1;
                    continue;
                }
                let mut e = a;
                let mut anchored = false;
                while e < hi && new[e as usize] == old[(e + k) as usize] {
                    anchored |= unique(new[e as usize]);
                    e += 1;
                }
                if anchored {
                    runs.push((k, a, e));
                }
                a = e;
            }
        }
    }
    // How the content moved: the longest run (the smaller move on a tie).
    let k = runs.iter().max_by_key(|(k, a, e)| (e - a, -k.abs()))?.0;
    // The region: that move's run carrying a picture still (partly) in view after it, with no
    // picture cut by its edge; the longest such.
    runs.iter()
        .filter(|r| r.0 == k)
        .filter_map(|&(k, a, e)| {
            let (top, bottom) = (a.min(a + k), e.max(e + k));
            let region = Rect { x: pane.x, y: pane.y + top as u16, width: pane.width, height: (bottom - top) as u16 };
            let shift = Shift { region, k: k as i16 };
            let carried = pictures
                .iter()
                .any(|p| inside(region, *p) && shift.visible_after(p.top(), p.bottom()).is_some());
            let cut = pictures.iter().any(|p| p.intersects(region) && !inside(region, *p));
            (carried && !cut && k.abs() < region.height as i32).then_some((e - a, shift))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, s)| s)
}

/// Whether to scroll pictures with the terminal, and why (logged). `env_override`: the value of
/// [`ENV_IMAGE_SCROLL`]; `xtversion`: the terminal's `XTVERSION` name; `term_program`:
/// `TERM_PROGRAM`.
pub fn decide(env_override: Option<&str>, tmux: bool, xtversion: Option<&str>, term_program: Option<&str>) -> (bool, String) {
    match env_override.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "on" | "yes" | "true") => return (true, format!("{ENV_IMAGE_SCROLL}={v}")),
        Some(v) if matches!(v.as_str(), "0" | "off" | "no" | "false") => return (false, format!("{ENV_IMAGE_SCROLL}={v}")),
        _ => {}
    }
    if tmux {
        return (false, "inside tmux".into());
    }
    if let Some(name) = xtversion {
        let first = name.split([' ', '(']).next().unwrap_or("").to_ascii_lowercase();
        if first == "wezterm" {
            return (true, format!("XTVERSION {name}"));
        }
    }
    if let Some(tp) = term_program.filter(|t| t.contains("WezTerm")) {
        return (true, format!("TERM_PROGRAM={tp}"));
    }
    let name = xtversion.or(term_program).unwrap_or("unknown terminal");
    (false, format!("{name} not known to move pictures with scrolled text"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    /// A `w`x`rows.len()` buffer with one line of text per row.
    fn buf(w: u16, rows: &[&str]) -> Buffer {
        let mut b = Buffer::empty(Rect::new(0, 0, w, rows.len() as u16));
        for (y, r) in rows.iter().enumerate() {
            b.set_string(0, y as u16, r, ratatui::style::Style::default());
        }
        b
    }

    fn lines(n: usize, from: usize) -> Vec<String> {
        (from..from + n).map(|i| format!("line {i}")).collect()
    }

    fn refs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    #[test]
    fn a_uniform_scroll_up_is_found_with_its_new_rows() {
        let prev = buf(20, &refs(&lines(10, 0)));
        let cur = buf(20, &refs(&lines(10, 3)));
        let pane = Rect::new(0, 0, 20, 10);
        // A picture over rows 4-5 (it moves to 1-2).
        let s = detect(&prev, &cur, pane, &[Rect::new(2, 4, 5, 2)]).expect("shift");
        assert_eq!(s, Shift { region: pane, k: 3 });
        assert_eq!(s.carry(Rect::new(2, 4, 5, 2)), Some(1));
        // A picture partly above the region top after the move: clipped.
        assert_eq!(s.carry(Rect::new(2, 1, 5, 3)), Some(-2));
        assert_eq!(s.visible_after(1, 4), Some((0, 1)));
        assert_eq!(s.visible_after(1, 3), None, "scrolled out");
    }

    #[test]
    fn a_scroll_down_is_found_too() {
        let prev = buf(20, &refs(&lines(10, 5)));
        let cur = buf(20, &refs(&lines(10, 3)));
        let pane = Rect::new(0, 0, 20, 10);
        let s = detect(&prev, &cur, pane, &[Rect::new(0, 2, 4, 2)]).expect("shift");
        assert_eq!(s, Shift { region: pane, k: -2 });
        assert_eq!(s.carry(Rect::new(0, 2, 4, 2)), Some(4));
        assert_eq!(s.visible_after(8, 10), None, "left at the bottom");
        assert_eq!(s.visible_after(7, 10), Some((9, 10)));
    }

    #[test]
    fn only_the_rows_that_moved_scroll_under_a_fixed_input_box() {
        // Rows 0-6 stream (one line up), rows 7-9 are a fixed input box.
        let mut p = lines(7, 0);
        p.extend(["──────".to_string(), "> type here".to_string(), "status".to_string()]);
        let mut c = lines(7, 1);
        c.extend(["──────".to_string(), "> type here".to_string(), "status".to_string()]);
        let pane = Rect::new(3, 2, 20, 10);
        let mut prev = Buffer::empty(Rect::new(0, 0, 30, 14));
        let mut cur = Buffer::empty(Rect::new(0, 0, 30, 14));
        for (y, (a, b)) in p.iter().zip(&c).enumerate() {
            prev.set_string(3, 2 + y as u16, a, ratatui::style::Style::default());
            cur.set_string(3, 2 + y as u16, b, ratatui::style::Style::default());
        }
        let s = detect(&prev, &cur, pane, &[Rect::new(5, 4, 4, 2)]).expect("shift");
        assert_eq!(s, Shift { region: Rect::new(3, 2, 20, 7), k: 1 });
        // A picture across the moving rows and the fixed box: cut by the edge, no shift.
        assert_eq!(detect(&prev, &cur, pane, &[Rect::new(5, 7, 4, 3)]), None);
    }

    #[test]
    fn nothing_when_the_rows_under_the_pictures_did_not_change_or_moved_unevenly() {
        let rows = lines(10, 0);
        let prev = buf(20, &refs(&rows));
        let pane = Rect::new(0, 0, 20, 10);
        let pic = [Rect::new(0, 2, 4, 2)];
        // Same rows (text below the picture changed only).
        let mut same = rows.clone();
        same[8] = "changed".into();
        assert_eq!(detect(&prev, &buf(20, &refs(&same)), pane, &pic), None);
        // Every row different: no shift.
        let other: Vec<String> = (0..10).map(|i| format!("other {i}")).collect();
        assert_eq!(detect(&prev, &buf(20, &refs(&other)), pane, &pic), None);
        // The rest moved, but the rows under the picture were replaced: the picture's rows are
        // cut by the only region that moved.
        let mut replaced = lines(10, 1);
        replaced[1] = "x".into();
        replaced[2] = "y".into();
        assert_eq!(detect(&prev, &buf(20, &refs(&replaced)), pane, &pic), None);
        // Moved so far that the picture leaves the pane at once: nothing gained.
        assert_eq!(detect(&prev, &buf(20, &refs(&lines(10, 5))), pane, &pic), None);
        // Blank rows alone never count as a move.
        let blank = buf(20, &[""; 10]);
        let mut one = vec![""; 10];
        one[9] = "x";
        assert_eq!(detect(&blank, &buf(20, &one), pane, &pic), None);
        // No picture in the pane, or a size change: nothing.
        let moved = buf(20, &refs(&lines(10, 1)));
        assert_eq!(detect(&prev, &moved, pane, &[]), None);
        assert_eq!(detect(&prev, &buf(21, &refs(&lines(10, 1))), pane, &pic), None);
    }

    #[test]
    fn repeated_content_does_not_fake_a_move() {
        // Two identical marker blocks; everything moves up one row and the only picture (the
        // top row of the first block) leaves: the second block also matches 6 rows lower, in
        // a shorter run, which must not be taken for a move down.
        let block = |n: &str| vec!["marker".to_string(), String::new(), String::new(), String::new(), String::new(), "after".to_string(), n.to_string()];
        let mut prev = block("label");
        prev.extend(block("9"));
        prev.extend(lines(12, 1));
        let cur: Vec<String> = prev[1..].iter().cloned().chain(["new".to_string()]).collect();
        let (p, c) = (buf(20, &refs(&prev[..26])), buf(20, &refs(&cur[..26])));
        let pane = Rect::new(0, 0, 20, 26);
        assert_eq!(detect(&p, &c, pane, &[Rect::new(0, 0, 8, 1)]), None, "the picture leaves: nothing to carry");
        // With the second block's picture on screen the real move (up 1) is found.
        assert_eq!(detect(&p, &c, pane, &[Rect::new(0, 0, 8, 1), Rect::new(0, 7, 8, 2)]), Some(Shift { region: pane, k: 1 }));
    }

    #[test]
    fn a_move_is_found_when_the_rows_under_a_picture_look_the_same() {
        // What is left of a picture cut at the pane's top (rows 0-3) lies over blank placeholder
        // rows, and the block has more placeholder rows below it: one row up, the rows under it
        // are blank again, but the text below moved: the shift is found and carries it.
        let mut prev: Vec<String> = vec![String::new(); 6];
        prev.extend(["after".to_string()]);
        prev.extend(lines(5, 0));
        let cur: Vec<String> = prev[1..].iter().cloned().chain(["line 5".to_string()]).collect();
        let pane = Rect::new(0, 0, 20, 12);
        let s = detect(&buf(20, &refs(&prev)), &buf(20, &refs(&cur)), pane, &[Rect::new(0, 0, 8, 4)]).expect("shift");
        assert_eq!(s, Shift { region: pane, k: 1 });
        // Back down (into the scrollback) by 2: found too.
        let down: Vec<String> = [String::new(), String::new()].into_iter().chain(prev[..10].iter().cloned()).collect();
        let s = detect(&buf(20, &refs(&prev)), &buf(20, &refs(&down)), pane, &[Rect::new(0, 0, 8, 4)]).expect("shift");
        assert_eq!(s.k, -2);
    }

    #[test]
    fn repeated_rows_alone_are_no_move() {
        // A picture over 6 identical placeholder rows; only the line below it changes (text
        // streamed in place). Its rows match their neighbours one row up or down, but no row
        // with unique content moved: no shift (it used to take the rows under the picture,
        // moved by one, for a scroll of the picture's own rows).
        let mut prev: Vec<String> = lines(2, 0);
        prev.extend(vec!["⠀".to_string(); 6]);
        prev.extend(["after".to_string(), "typing".to_string()]);
        let mut cur = prev.clone();
        cur[9] = "typing more".into();
        let pane = Rect::new(0, 0, 20, 10);
        assert_eq!(detect(&buf(20, &refs(&prev)), &buf(20, &refs(&cur)), pane, &[Rect::new(0, 2, 8, 6)]), None);
        // A big move (8 rows of a 10-row pane) next to a long run of identical rows: the move of
        // the unique rows wins, not the placeholder rows matched one row off.
        let mut prev: Vec<String> = vec!["⠀".to_string(); 7];
        prev.extend(lines(3, 0));
        let cur: Vec<String> = prev[8..].iter().cloned().chain(lines(8, 10)).collect();
        assert_eq!(detect(&buf(20, &refs(&prev)), &buf(20, &refs(&cur)), pane, &[Rect::new(0, 0, 8, 7)]), None, "the picture leaves: nothing to carry");
        let s = detect(&buf(20, &refs(&prev)), &buf(20, &refs(&cur)), pane, &[Rect::new(0, 7, 8, 2)]);
        assert_eq!(s, Some(Shift { region: pane, k: 8 }));
    }

    #[test]
    fn styles_count_as_content() {
        let prev = buf(20, &refs(&lines(10, 0)));
        let mut cur = buf(20, &refs(&lines(10, 1)));
        // A highlight (selection) that stays in place on rows 3-4 breaks the run there.
        for y in 3..5 {
            for x in 0..20 {
                cur[(x, y)].set_bg(Color::Blue);
            }
        }
        let s = detect(&prev, &cur, Rect::new(0, 0, 20, 10), &[Rect::new(0, 6, 4, 2)]).expect("below the highlight");
        assert_eq!(s.region, Rect::new(0, 5, 20, 5));
        assert_eq!(detect(&prev, &cur, Rect::new(0, 0, 20, 10), &[Rect::new(0, 2, 4, 3)]), None);
    }

    #[test]
    fn apply_moves_rows_and_blanks_the_new_ones() {
        let mut b = buf(6, &["aaaaaa", "bbbbbb", "cccccc", "dddddd"]);
        b[(1, 1)].set_skip(true);
        Shift { region: Rect::new(1, 1, 3, 3), k: 1 }.apply(&mut b);
        let text: Vec<String> = (0..4).map(|y| (0..6).map(|x| b[(x, y)].symbol().to_string()).collect()).collect();
        assert_eq!(text, vec!["aaaaaa", "bcccbb", "cdddcc", "d   dd"]);
        assert!(!b[(1, 1)].skip, "the moved cell's flags move with it");
        let mut b = buf(4, &["aaaa", "bbbb", "cccc"]);
        b[(0, 0)].set_skip(true);
        Shift { region: Rect::new(0, 0, 4, 3), k: -2 }.apply(&mut b);
        let text: Vec<String> = (0..3).map(|y| (0..4).map(|x| b[(x, y)].symbol().to_string()).collect()).collect();
        assert_eq!(text, vec!["    ", "    ", "aaaa"]);
        assert!(b[(0, 2)].skip);
    }

    #[test]
    fn the_sequence_sets_margins_scrolls_and_resets_everything() {
        let s = Shift { region: Rect::new(4, 2, 30, 10), k: 3 };
        assert_eq!(
            s.sequence(120),
            "\x1b7\x1b[0m\x1b[?69h\x1b[3;12r\x1b[5;34s\x1b[3;5H\x1b[3S\x1b[1;120s\x1b[?69l\x1b[r\x1b8"
        );
        let down = Shift { k: -1, ..s }.sequence(120);
        assert!(down.contains("\x1b[1T"), "{down:?}");
        // Margins reset while DECLRMM is still on, then DECLRMM off, then top/bottom.
        let tail = reset_sequence(80);
        assert!(tail.find("\x1b[1;80s").unwrap() < tail.find("\x1b[?69l").unwrap());
        assert!(tail.find("\x1b[?69l").unwrap() < tail.find("\x1b[r").unwrap());
        // `CSI s` never saves the cursor here: ESC 7 / ESC 8 do.
        assert!(s.sequence(120).starts_with("\x1b7") && s.sequence(120).ends_with("\x1b8"));
    }

    #[test]
    fn on_for_wezterm_off_elsewhere_with_an_override() {
        assert!(decide(None, false, Some("WezTerm 20240203-110809-5046fc22"), None).0);
        assert_eq!(decide(None, false, None, Some("WezTerm")), (true, "TERM_PROGRAM=WezTerm".into()));
        assert!(!decide(None, false, Some("kitty(0.35.2)"), None).0);
        assert!(!decide(None, false, None, Some("iTerm.app")).0);
        let (on, why) = decide(None, false, None, None);
        assert!(!on && why.contains("unknown terminal"), "{why}");
        assert_eq!(decide(None, true, Some("WezTerm x"), None), (false, "inside tmux".into()));
        assert_eq!(decide(Some("1"), false, None, Some("iTerm.app")), (true, "AGSTEW_IMAGE_SCROLL=1".into()));
        assert_eq!(decide(Some("off"), false, Some("WezTerm x"), None), (false, "AGSTEW_IMAGE_SCROLL=off".into()));
        assert!(decide(Some("maybe"), false, Some("WezTerm x"), None).0, "an unknown value is ignored");
    }
}

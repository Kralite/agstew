//! A small model of the terminal the TUI writes to, for the pty tests: text per cell and the
//! iTerm2 pictures (`OSC 1337 ; File=`) as slices attached to cells, the way WezTerm keeps them.
//! It knows what the TUI and ratatui write: cursor moves (`CUP`, `CUU`/`CUD`/`CUF`/`CUB`,
//! `CHA`), `ECH`, `ED`, `EL`, `DECSC`/`DECRC` (`ESC 7` / `ESC 8`), scroll margins (`DECSTBM`,
//! `DECSLRM` while `DECLRMM` `?69` is on) with `SU` / `SD` (cells and their picture slices move
//! within the margins, rows that leave are dropped, new rows are blank), the alternate screen
//! (`?1049`); other sequences (SGR, modes, queries, kitty graphics, DCS) are skipped.
//! A printed character or an erase drops the picture slice of its cell.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

/// One picture slice: which picture (a hash of its payload) and which cell of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slice {
    pub pic: u64,
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub ch: String,
    pub img: Option<Slice>,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { ch: " ".into(), img: None }
    }
}

/// Where a picture shows: its whole size (cells), and its top-left corner as the visible slices
/// place it (the row may be above the visible part: a clipped picture).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub pic: u64,
    pub x: i32,
    pub y: i32,
    pub cols: u16,
    pub rows: u16,
    /// Visible cells.
    pub cells: usize,
    /// Every visible slice sits where the corner says (no torn or smeared picture).
    pub consistent: bool,
    /// Screen rows with a visible slice: first and last + 1.
    pub shown: (u16, u16),
}

impl Picture {
    /// Whether every cell of it is on screen.
    pub fn whole(&self) -> bool {
        self.cells == self.cols as usize * self.rows as usize
    }
}

pub struct Screen {
    pub w: u16,
    pub h: u16,
    cells: Vec<Vec<Cell>>,
    main: Option<Vec<Vec<Cell>>>,
    x: u16,
    y: u16,
    saved: (u16, u16),
    top: u16,
    bot: u16,
    left: u16,
    right: u16,
    lrmm: bool,
    cell_px: (u32, u32),
    /// Pictures written so far (whole size by id).
    sizes: BTreeMap<u64, (u16, u16)>,
    /// Bytes of an unfinished sequence carried to the next [`Self::feed`].
    pending: Vec<u8>,
    /// Sequences seen (for assertions): scroll steps up / down.
    pub scrolled: (usize, usize),
}

impl Screen {
    pub fn new(w: u16, h: u16, cell_px: (u32, u32)) -> Self {
        Screen {
            w,
            h,
            cells: vec![vec![Cell::default(); w as usize]; h as usize],
            main: None,
            x: 0,
            y: 0,
            saved: (0, 0),
            top: 0,
            bot: h - 1,
            left: 0,
            right: w - 1,
            lrmm: false,
            cell_px,
            sizes: BTreeMap::new(),
            pending: Vec::new(),
            scrolled: (0, 0),
        }
    }

    /// The text of each row (trailing blanks trimmed; a wide glyph is one char).
    pub fn text(&self) -> Vec<String> {
        self.cells.iter().map(|r| r.iter().map(|c| c.ch.as_str()).collect::<String>().trim_end().to_string()).collect()
    }

    pub fn cell(&self, x: u16, y: u16) -> &Cell {
        &self.cells[y as usize][x as usize]
    }

    /// The pictures on screen.
    pub fn pictures(&self) -> Vec<Picture> {
        let mut by: BTreeMap<u64, Picture> = BTreeMap::new();
        for (y, row) in self.cells.iter().enumerate() {
            for (x, c) in row.iter().enumerate() {
                let Some(s) = c.img else { continue };
                let (cols, rows) = self.sizes.get(&s.pic).copied().unwrap_or((0, 0));
                let (ox, oy) = (x as i32 - s.col as i32, y as i32 - s.row as i32);
                let y = y as u16;
                let p = by
                    .entry(s.pic)
                    .or_insert(Picture { pic: s.pic, x: ox, y: oy, cols, rows, cells: 0, consistent: true, shown: (y, y + 1) });
                p.cells += 1;
                p.consistent &= (p.x, p.y) == (ox, oy);
                p.shown = (p.shown.0.min(y), p.shown.1.max(y + 1));
            }
        }
        by.into_values().collect()
    }

    fn blank_row(&self) -> Vec<Cell> {
        vec![Cell::default(); self.w as usize]
    }

    fn erase(&mut self, x0: u16, x1: u16, y: u16) {
        for x in x0..x1.min(self.w) {
            self.cells[y as usize][x as usize] = Cell::default();
        }
    }

    /// Scroll the margins up (`n > 0`) or down.
    fn scroll(&mut self, n: i32) {
        let (t, b, l, r) = (self.top as usize, self.bot as usize, self.left as usize, self.right as usize);
        if t >= b || l > r {
            return;
        }
        let rows: Vec<Vec<Cell>> = (t..=b).map(|y| self.cells[y][l..=r].to_vec()).collect();
        let hgt = rows.len() as i32;
        for (i, y) in (t..=b).enumerate() {
            let from = i as i32 + n;
            let row = if (0..hgt).contains(&from) { rows[from as usize].clone() } else { vec![Cell::default(); r - l + 1] };
            self.cells[y][l..=r].clone_from_slice(&row);
        }
        if n > 0 {
            self.scrolled.0 += 1;
        } else {
            self.scrolled.1 += 1;
        }
    }

    fn put(&mut self, ch: char) {
        let s = ch.to_string();
        let width = agstew_tui::snapshot::cell_width(&s).max(1);
        if self.x >= self.w {
            self.x = self.w - 1;
        }
        let (x, y) = (self.x as usize, self.y as usize);
        self.cells[y][x] = Cell { ch: s, img: None };
        if width == 2 && x + 1 < self.w as usize {
            self.cells[y][x + 1] = Cell { ch: String::new(), img: None };
        }
        self.x = (self.x + width).min(self.w);
    }

    fn picture(&mut self, osc: &str) {
        let Some(rest) = osc.strip_prefix("1337;File=") else { return };
        let (args, data) = rest.split_once(':').unwrap_or((rest, ""));
        let px = |key: &str| -> Option<u32> {
            args.split(';').find_map(|a| a.strip_prefix(key)).and_then(|v| v.strip_suffix("px")).and_then(|v| v.parse().ok())
        };
        let (Some(wpx), Some(hpx)) = (px("width="), px("height=")) else { return };
        let cols = wpx.div_ceil(self.cell_px.0) as u16;
        let rows = hpx.div_ceil(self.cell_px.1) as u16;
        let mut hsh = std::collections::hash_map::DefaultHasher::new();
        data.hash(&mut hsh);
        let pic = hsh.finish();
        self.sizes.insert(pic, (cols, rows));
        for r in 0..rows {
            for c in 0..cols {
                let (x, y) = (self.x + c, self.y + r);
                if x < self.w && y < self.h {
                    self.cells[y as usize][x as usize].img = Some(Slice { pic, row: r, col: c });
                }
            }
        }
    }

    fn csi(&mut self, prefix: Option<u8>, params: &str, fin: u8) {
        let nums: Vec<u16> = params.split(';').map(|p| p.parse().unwrap_or(0)).collect();
        let n = |i: usize, d: u16| nums.get(i).copied().filter(|v| *v > 0).unwrap_or(d);
        match (prefix, fin) {
            (None, b'H') | (None, b'f') => {
                self.y = (n(0, 1) - 1).min(self.h - 1);
                self.x = (n(1, 1) - 1).min(self.w - 1);
            }
            (None, b'A') => self.y = self.y.saturating_sub(n(0, 1)),
            (None, b'B') => self.y = (self.y + n(0, 1)).min(self.h - 1),
            (None, b'C') => self.x = (self.x + n(0, 1)).min(self.w - 1),
            (None, b'D') => self.x = self.x.saturating_sub(n(0, 1)),
            (None, b'G') => self.x = (n(0, 1) - 1).min(self.w - 1),
            (None, b'X') => {
                let (x, y) = (self.x, self.y);
                self.erase(x, x + n(0, 1), y);
            }
            (None, b'K') => {
                let (x, y) = (self.x, self.y);
                match nums[0] {
                    1 => self.erase(0, x + 1, y),
                    2 => self.erase(0, self.w, y),
                    _ => self.erase(x, self.w, y),
                }
            }
            (None, b'J') => match nums[0] {
                2 | 3 => {
                    for y in 0..self.h {
                        self.erase(0, self.w, y);
                    }
                }
                _ => {
                    let (x, y) = (self.x, self.y);
                    self.erase(x, self.w, y);
                    for yy in y + 1..self.h {
                        self.erase(0, self.w, yy);
                    }
                }
            },
            (None, b'r') => {
                let (t, b) = (n(0, 1) - 1, n(1, self.h) - 1);
                if t < b && b < self.h {
                    (self.top, self.bot) = (t, b);
                } else {
                    (self.top, self.bot) = (0, self.h - 1);
                }
                (self.x, self.y) = (0, 0);
            }
            (None, b's') if self.lrmm => {
                let (l, r) = (n(0, 1) - 1, n(1, self.w) - 1);
                if l < r && r < self.w {
                    (self.left, self.right) = (l, r);
                    (self.x, self.y) = (0, 0);
                }
            }
            (None, b's') => self.saved = (self.x, self.y),
            (None, b'u') => (self.x, self.y) = self.saved,
            (None, b'S') => self.scroll(n(0, 1) as i32),
            (None, b'T') => self.scroll(-(n(0, 1) as i32)),
            (Some(b'?'), b'h') | (Some(b'?'), b'l') => {
                let on = fin == b'h';
                for m in &nums {
                    match m {
                        69 => {
                            self.lrmm = on;
                            if !on {
                                (self.left, self.right) = (0, self.w - 1);
                            }
                        }
                        1049 if on && self.main.is_none() => {
                            let blank = vec![self.blank_row(); self.h as usize];
                            self.main = Some(std::mem::replace(&mut self.cells, blank));
                        }
                        1049 if !on => {
                            if let Some(m) = self.main.take() {
                                self.cells = m;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Feed bytes written to the terminal.
    pub fn feed(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            match b {
                0x1b => {
                    let Some(&k) = data.get(i + 1) else { break };
                    match k {
                        b'[' => {
                            let mut j = i + 2;
                            let prefix = data.get(j).copied().filter(|c| matches!(c, b'?' | b'>' | b'<' | b'='));
                            if prefix.is_some() {
                                j += 1;
                            }
                            let start = j;
                            while j < data.len() && (0x20..0x40).contains(&data[j]) {
                                j += 1;
                            }
                            let Some(&fin) = data.get(j) else { break };
                            let params = String::from_utf8_lossy(&data[start..j]).into_owned();
                            self.csi(prefix, &params, fin);
                            i = j + 1;
                        }
                        b']' | b'P' | b'_' => {
                            // OSC (BEL or ST), DCS / APC (ST).
                            let mut j = i + 2;
                            let end = loop {
                                if j >= data.len() {
                                    break None;
                                }
                                if data[j] == 0x07 && k == b']' {
                                    break Some((j, j + 1));
                                }
                                if data[j] == 0x1b && data.get(j + 1) == Some(&b'\\') {
                                    break Some((j, j + 2));
                                }
                                if data[j] == 0x1b && j + 1 >= data.len() {
                                    break None;
                                }
                                j += 1;
                            };
                            let Some((body_end, next)) = end else { break };
                            if k == b']' {
                                let body = String::from_utf8_lossy(&data[i + 2..body_end]).into_owned();
                                self.picture(&body);
                            }
                            i = next;
                        }
                        b'7' => {
                            self.saved = (self.x, self.y);
                            i += 2;
                        }
                        b'8' => {
                            (self.x, self.y) = self.saved;
                            i += 2;
                        }
                        b'(' | b')' => i += 3,
                        _ => i += 2,
                    }
                }
                b'\r' => {
                    self.x = 0;
                    i += 1;
                }
                b'\n' => {
                    if self.y == self.bot {
                        self.scroll(1);
                    } else {
                        self.y = (self.y + 1).min(self.h - 1);
                    }
                    i += 1;
                }
                0x08 => {
                    self.x = self.x.saturating_sub(1);
                    i += 1;
                }
                0x00..=0x1f | 0x7f => i += 1,
                _ => {
                    let len = match b {
                        0xf0..=0xff => 4,
                        0xe0..=0xef => 3,
                        0xc0..=0xdf => 2,
                        _ => 1,
                    };
                    if i + len > data.len() {
                        break;
                    }
                    if let Ok(s) = std::str::from_utf8(&data[i..i + len]) {
                        for ch in s.chars() {
                            self.put(ch);
                        }
                    }
                    i += len;
                }
            }
        }
        self.pending = data[i..].to_vec();
    }
}


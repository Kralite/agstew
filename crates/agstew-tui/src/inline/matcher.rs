//! `screen.match`: find plugin markers in the visible text of a pane.
//!
//! Pure function of (rules, pane text): no drawing, no files, no terminal. It returns
//! [`ScreenHit`]s, the small structure the host's decoration layer ([`super::decoration`])
//! consumes, so that this part can later move out of the host (plugins) without touching how
//! images are drawn.
//!
//! A hit is a regex match that starts on a row (a marker the agent's renderer wrapped over up
//! to [`SCREEN_MATCH_MAX_JOIN`] rows is joined first, continuation rows without their leading
//! blanks), followed by `rows` placeholder rows that are entirely visible and blank from the
//! marker's column to the right edge. The area is those rows, from the marker's column to the
//! pane's right edge minus one column. The marker rows, and a row right above them whose text
//! is the rule's `hide_above`, are covered too: [`ScreenHit::cover`] is what the host draws over
//! (the marker never shows, whether the picture is ready or not). Anything else (placeholder cut by the pane's bottom,
//! marker scrolled off the top, text in the placeholder) is no hit.

use agstew_proto::{ScreenMatchRule, ScreenSnapshot, TransformSpec, SCREEN_MATCH_MAX_JOIN};
use crate::clipboard::char_display_width;
use regex_lite::{Captures, Regex};
use std::path::PathBuf;

/// Largest placeholder height a marker may ask for.
pub const MAX_ROWS: u16 = 200;

/// A rule ready to run.
pub struct CompiledRule {
    pub rule: ScreenMatchRule,
    re: Regex,
}

/// Compile rules; a rule whose regex does not compile is dropped with a message.
pub fn compile(rules: &[ScreenMatchRule]) -> (Vec<CompiledRule>, Vec<String>) {
    let mut ok = Vec::new();
    let mut errs = Vec::new();
    for r in rules {
        match Regex::new(&r.regex) {
            Ok(re) => ok.push(CompiledRule { rule: r.clone(), re }),
            Err(e) => errs.push(format!("{}: bad regex /{}/: {e}", r.plugin, r.regex)),
        }
    }
    (ok, errs)
}

/// A rectangle of pane cells (relative to the pane's top-left cell).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellArea {
    pub row: u16,
    pub col: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    /// Draw the image file at `path` in the area (via `transform` when it applies).
    Image { path: PathBuf, transform: Option<TransformSpec> },
}

/// A marker found on screen: what to do, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenHit {
    pub plugin: String,
    /// Rows the marker itself takes (first, last).
    pub marker_rows: (u16, u16),
    /// The placeholder area under the marker.
    pub area: CellArea,
    /// What the host blanks: the placeholder plus the marker rows (and the `hide_above` row
    /// right above them), from the leftmost of their first columns to the pane's right edge.
    pub cover: CellArea,
    /// Where the picture goes: the cover without the pane's last column.
    pub picture: CellArea,
    pub action: HitAction,
}

/// One screen row as text, with the display column each char starts at.
#[derive(Debug, Clone, Default)]
pub struct RowText {
    pub text: String,
    /// `(byte offset, column)` for every char of `text`.
    cols: Vec<(usize, u16)>,
    /// Column after the last char.
    end: u16,
}

impl RowText {
    pub fn from_chars(chars: impl IntoIterator<Item = (char, u16)>) -> Self {
        let mut row = RowText::default();
        let mut col = 0u16;
        for (ch, width) in chars {
            row.cols.push((row.text.len(), col));
            row.text.push(ch);
            col = col.saturating_add(width);
        }
        row.end = col;
        row
    }

    /// Plain ASCII-width text (tests).
    pub fn plain(s: &str) -> Self {
        Self::from_chars(s.chars().map(|c| (c, 1)))
    }

    /// Column of the char at byte offset `off` (end of row past the last char).
    fn col_at(&self, off: usize) -> u16 {
        match self.cols.binary_search_by_key(&off, |(o, _)| *o) {
            Ok(i) => self.cols[i].1,
            Err(i) => self.cols.get(i).map_or(self.end, |c| c.1),
        }
    }

    /// Column of the first non-blank char.
    fn first_text_col(&self) -> Option<u16> {
        self.cols
            .iter()
            .find(|(o, _)| self.text[*o..].chars().next().is_some_and(|c| !c.is_whitespace()))
            .map(|(_, c)| *c)
    }

    /// Whether every char from column `col` on is blank.
    fn blank_from(&self, col: u16) -> bool {
        self.cols
            .iter()
            .filter(|(_, c)| *c >= col)
            .all(|(o, _)| self.text[*o..].chars().next().is_some_and(char::is_whitespace))
    }
}

/// The rows of a screen snapshot, as the TUI draws them.
pub fn snapshot_rows(screen: &ScreenSnapshot) -> Vec<RowText> {
    screen
        .lines
        .iter()
        .map(|runs| {
            RowText::from_chars(runs.iter().flat_map(|run| {
                run.text.chars().map(|c| (c, char_display_width(c)))
            }))
        })
        .collect()
}

fn expand(template: &str, caps: &Captures<'_>) -> String {
    let mut out = String::new();
    caps.expand(template, &mut out);
    out
}

/// Find the hits of `rules` on a pane showing `rows` (only the first `vis_rows` rows and
/// `vis_cols` columns are visible).
pub fn scan(rules: &[CompiledRule], rows: &[RowText], vis_rows: u16, vis_cols: u16) -> Vec<ScreenHit> {
    let n = rows.len().min(vis_rows as usize);
    let mut hits = Vec::new();
    let mut r = 0usize;
    'rows: while r < n {
        for cr in rules {
            if let Some(hit) = match_at(cr, rows, r, n, vis_cols) {
                r = (hit.area.row + hit.area.height) as usize;
                hits.push(hit);
                continue 'rows;
            }
        }
        r += 1;
    }
    hits
}

fn match_at(cr: &CompiledRule, rows: &[RowText], r: usize, n: usize, vis_cols: u16) -> Option<ScreenHit> {
    let first = rows[r].text.trim_end();
    let mut joined = first.to_string();
    for k in 0..SCREEN_MATCH_MAX_JOIN {
        if k > 0 {
            if r + k >= n {
                return None;
            }
            joined.push_str(rows[r + k].text.trim());
        }
        let Some(caps) = cr.re.captures(&joined) else { continue };
        let m = caps.get(0)?;
        if m.start() >= first.len() {
            // Starts on a later row: found when the scan gets there.
            return None;
        }
        let col = rows[r].col_at(m.start());
        let path = PathBuf::from(expand(&cr.rule.path, &caps));
        let height: u16 = expand(&cr.rule.rows, &caps).trim().parse().ok()?;
        if !path.is_absolute() || height == 0 || height > MAX_ROWS {
            return None;
        }
        let top = r + k + 1;
        let bottom = top + height as usize; // exclusive
        if bottom > n {
            return None; // not entirely visible
        }
        if !(top..bottom).all(|i| rows[i].blank_from(col)) {
            return None;
        }
        let width = vis_cols.saturating_sub(col).saturating_sub(1);
        if width == 0 {
            return None;
        }
        // Cover the marker rows (continuations from their first char) and the label above.
        let label = cr
            .rule
            .hide_above
            .as_deref()
            .filter(|h| r > 0 && rows[r - 1].text.trim() == *h)
            .map(|_| r - 1);
        let cover_top = label.unwrap_or(r);
        let cover_col = label
            .into_iter()
            .chain(r + 1..=r + k)
            .filter_map(|i| rows[i].first_text_col())
            .fold(col, u16::min);
        let cover = CellArea {
            row: cover_top as u16,
            col: cover_col,
            width: vis_cols.saturating_sub(cover_col),
            height: (bottom - cover_top) as u16,
        };
        let picture = CellArea { width: cover.width.saturating_sub(1), ..cover };
        return Some(ScreenHit {
            plugin: cr.rule.plugin.clone(),
            marker_rows: (r as u16, (r + k) as u16),
            area: CellArea { row: top as u16, col, width, height },
            cover,
            picture,
            action: match cr.rule.action.as_str() {
                "image" => HitAction::Image { path, transform: cr.rule.transform.clone() },
                _ => return None,
            },
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regex of the inline-image plugin's manifest.
    fn plugin_regex() -> String {
        let manifest = include_str!("../../../../plugins/inline-image/plugin.toml");
        let line = manifest.lines().find(|l| l.starts_with("regex = '")).unwrap();
        line.trim_start_matches("regex = '").trim_end_matches('\'').to_string()
    }

    fn rule() -> Vec<CompiledRule> {
        compile(&[ScreenMatchRule {
            plugin: "inline-image".into(),
            regex: plugin_regex(),
            action: "image".into(),
            path: "$1".into(),
            rows: "$2".into(),
            transform: None,
            hide_above: Some("agstew-img".into()),
        }])
        .0
    }

    fn rows(lines: &[&str]) -> Vec<RowText> {
        lines.iter().map(|l| RowText::plain(l)).collect()
    }

    #[test]
    fn marker_with_blank_placeholder_is_a_hit() {
        let screen = rows(&[
            "⏺ Here is the diagram:",
            "",
            "  ⟪agstew:img /tmp/a.svg rows=3⟫",
            "",
            "   ",
            "",
            "  After.",
        ]);
        let hits = scan(&rule(), &screen, 7, 40);
        assert_eq!(hits.len(), 1);
        let h = &hits[0];
        assert_eq!(h.marker_rows, (2, 2));
        assert_eq!(h.area, CellArea { row: 3, col: 2, width: 37, height: 3 });
        // No label above: the cover is the marker row and the placeholder.
        assert_eq!(h.cover, CellArea { row: 2, col: 2, width: 38, height: 4 });
        assert_eq!(h.picture, CellArea { row: 2, col: 2, width: 37, height: 4 });
        assert_eq!(h.action, HitAction::Image { path: "/tmp/a.svg".into(), transform: None });
    }

    #[test]
    fn partially_visible_or_filled_placeholders_are_not_hits() {
        let screen = rows(&["⟪agstew:img /tmp/a.svg rows=3⟫", "", ""]);
        assert!(scan(&rule(), &screen, 3, 40).is_empty(), "placeholder cut by the bottom");
        let screen = rows(&["⟪agstew:img /tmp/a.svg rows=2⟫", "", "text"]);
        assert!(scan(&rule(), &screen, 3, 40).is_empty(), "text inside the placeholder");
        let screen = rows(&["⟪agstew:img <path> rows=1⟫", ""]);
        assert!(scan(&rule(), &screen, 2, 40).is_empty(), "not an absolute path");
        // Only the visible rows count.
        let screen = rows(&["⟪agstew:img /a.png rows=1⟫", "", ""]);
        assert_eq!(scan(&rule(), &screen, 2, 40).len(), 1);
        assert!(scan(&rule(), &screen, 1, 40).is_empty());
    }

    #[test]
    fn wrapped_marker_is_joined() {
        let screen = rows(&[
            "  ⟪agstew:img /very/long/pa",
            "  th/demo.svg rows=2⟫",
            "",
            "",
        ]);
        let hits = scan(&rule(), &screen, 4, 30);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].marker_rows, (0, 1));
        assert_eq!(hits[0].area, CellArea { row: 2, col: 2, width: 27, height: 2 });
        assert_eq!(hits[0].cover, CellArea { row: 0, col: 2, width: 28, height: 4 });
        assert_eq!(
            hits[0].action,
            HitAction::Image { path: "/very/long/path/demo.svg".into(), transform: None }
        );
    }

    #[test]
    fn label_row_and_wrapped_marker_rows_are_covered() {
        // Claude Code: the fence's language on a row of its own, then the marker wrapped over
        // two rows (the continuation starts further left), then the placeholder.
        let screen = rows(&[
            "⏺ Diagram:",
            "",
            "   agstew-img ",
            "   ⟪agstew:img /very/long/pa",
            "  th/demo.svg rows=2⟫",
            "",
            "",
            "after",
        ]);
        let hits = scan(&rule(), &screen, 8, 30);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].marker_rows, (3, 4));
        assert_eq!(hits[0].area, CellArea { row: 5, col: 3, width: 26, height: 2 });
        assert_eq!(hits[0].cover, CellArea { row: 2, col: 2, width: 28, height: 5 });
        assert_eq!(hits[0].picture, CellArea { row: 2, col: 2, width: 27, height: 5 });
        // Only an exact label right above the marker is hidden.
        for above in ["agstew-img extra", "", "```agstew-img"] {
            let screen = rows(&[above, "⟪agstew:img /a.png rows=1⟫", ""]);
            let hits = scan(&rule(), &screen, 3, 30);
            assert_eq!(hits[0].cover, CellArea { row: 1, col: 0, width: 30, height: 2 }, "{above:?}");
        }
        let screen = rows(&["agstew-img", "", "⟪agstew:img /a.png rows=1⟫", ""]);
        assert_eq!(scan(&rule(), &screen, 4, 30)[0].cover.row, 2, "a blank row in between");
    }

    #[test]
    fn columns_count_wide_chars() {
        let row = RowText::from_chars("图 ⟪agstew:img /a.png rows=1⟫".chars().map(|c| (c, if c == '图' { 2 } else { 1 })));
        let hits = scan(&rule(), &[row, RowText::plain("")], 2, 40);
        assert_eq!(hits[0].area.col, 3);
    }

    #[test]
    fn two_markers_on_one_screen() {
        let screen = rows(&["⟪agstew:img /a.png rows=1⟫", "", "⟪agstew:img /b.png rows=1⟫", ""]);
        let hits = scan(&rule(), &screen, 4, 20);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].area.row, 3);
    }
}

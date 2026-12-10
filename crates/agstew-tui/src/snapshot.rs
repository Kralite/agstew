//! Turn a rendered ratatui [`Buffer`] (one TUI frame) into plain text, ANSI or SVG.
//!
//! Shared by `agstew screenshot`, [`crate::HeadlessTui`] and the README screenshot example, so
//! every capture is the real renderer's output cell for cell.

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui::text::Span;
use std::fmt::Write as _;

const CELL_W: f32 = 8.4;
const CELL_H: f32 = 18.0;
const DEFAULT_FG: &str = "#d4d4dc";
const DEFAULT_BG: &str = "#1e2030";

/// Display width of a buffer cell symbol, measured exactly like ratatui lays it out.
pub fn cell_width(sym: &str) -> u16 {
    Span::raw(sym).width() as u16
}

/// The frame as text lines (trailing blanks trimmed). A wide glyph (emoji / CJK) is one `char`
/// although it covers two cells, so the text reads naturally and substring searches work.
pub fn buffer_lines(buf: &Buffer) -> Vec<String> {
    let area = buf.area;
    let mut out = Vec::with_capacity(area.height as usize);
    for y in 0..area.height {
        let mut line = String::new();
        let mut x = 0;
        while x < area.width {
            let sym = buf[(x, y)].symbol();
            line.push_str(sym);
            x += cell_width(sym).max(1);
        }
        out.push(line.trim_end().to_string());
    }
    out
}

/// The frame as plain text, one line per terminal row, ending with a newline.
pub fn buffer_to_text(buf: &Buffer) -> String {
    let mut s = buffer_lines(buf).join("\n");
    s.push('\n');
    s
}

fn sgr_color(c: Color, fg: bool) -> Option<String> {
    let base = if fg { 30 } else { 40 };
    Some(match c {
        Color::Reset => return None,
        Color::Black => format!("{}", base),
        Color::Red => format!("{}", base + 1),
        Color::Green => format!("{}", base + 2),
        Color::Yellow => format!("{}", base + 3),
        Color::Blue => format!("{}", base + 4),
        Color::Magenta => format!("{}", base + 5),
        Color::Cyan => format!("{}", base + 6),
        Color::Gray => format!("{}", base + 7),
        Color::DarkGray => format!("{}", base + 60),
        Color::LightRed => format!("{}", base + 61),
        Color::LightGreen => format!("{}", base + 62),
        Color::LightYellow => format!("{}", base + 63),
        Color::LightBlue => format!("{}", base + 64),
        Color::LightMagenta => format!("{}", base + 65),
        Color::LightCyan => format!("{}", base + 66),
        Color::White => format!("{}", base + 67),
        Color::Indexed(i) => format!("{};5;{i}", base + 8),
        Color::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", base + 8),
    })
}

/// The frame with SGR colour / attribute escapes (for `cat` in a terminal, or to assert on
/// colours). Each row starts from and ends with a reset.
pub fn buffer_to_ansi(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        let mut last: Option<String> = None;
        let mut x = 0;
        while x < area.width {
            let cell = &buf[(x, y)];
            let mut codes = vec!["0".to_string()];
            for (m, code) in [
                (Modifier::BOLD, "1"),
                (Modifier::DIM, "2"),
                (Modifier::ITALIC, "3"),
                (Modifier::UNDERLINED, "4"),
                (Modifier::REVERSED, "7"),
                (Modifier::CROSSED_OUT, "9"),
            ] {
                if cell.modifier.contains(m) {
                    codes.push(code.to_string());
                }
            }
            codes.extend(sgr_color(cell.fg, true));
            codes.extend(sgr_color(cell.bg, false));
            let sgr = format!("\x1b[{}m", codes.join(";"));
            if last.as_deref() != Some(sgr.as_str()) {
                out.push_str(&sgr);
                last = Some(sgr);
            }
            let sym = cell.symbol();
            out.push_str(sym);
            x += cell_width(sym).max(1);
        }
        out.push_str("\x1b[0m\n");
    }
    out
}

fn idx_to_hex(i: u8) -> String {
    const BASE: [&str; 16] = [
        "#1e2030", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2", "#c8ccd4",
        "#5c6370", "#ff7b86", "#b5e48c", "#ffd479", "#82c4ff", "#e0a0ff", "#7fdbe6", "#ffffff",
    ];
    match i {
        0..=15 => BASE[i as usize].to_string(),
        16..=231 => {
            let n = i - 16;
            let lv = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            format!(
                "#{:02x}{:02x}{:02x}",
                lv(n / 36),
                lv((n / 6) % 6),
                lv(n % 6)
            )
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            format!("#{g:02x}{g:02x}{g:02x}")
        }
    }
}

fn color_hex(c: Color, fallback: &str) -> String {
    match c {
        Color::Reset => fallback.to_string(),
        Color::Black => idx_to_hex(0),
        Color::Red => idx_to_hex(1),
        Color::Green => idx_to_hex(2),
        Color::Yellow => idx_to_hex(3),
        Color::Blue => idx_to_hex(4),
        Color::Magenta => idx_to_hex(5),
        Color::Cyan => idx_to_hex(6),
        Color::Gray => idx_to_hex(7),
        Color::DarkGray => idx_to_hex(8),
        Color::LightRed => idx_to_hex(9),
        Color::LightGreen => idx_to_hex(10),
        Color::LightYellow => idx_to_hex(11),
        Color::LightBlue => idx_to_hex(12),
        Color::LightMagenta => idx_to_hex(13),
        Color::LightCyan => idx_to_hex(14),
        Color::White => idx_to_hex(15),
        Color::Indexed(i) => idx_to_hex(i),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Write a ratatui buffer as an SVG "screenshot" with a window frame.
pub fn buffer_to_svg(buf: &Buffer, title: &str) -> String {
    let (w, h) = (buf.area.width, buf.area.height);
    let bar = 28.0;
    let (pw, ph) = (w as f32 * CELL_W + 24.0, h as f32 * CELL_H + bar + 16.0);
    let mut svg = String::new();
    let _ = write!(
        svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{pw:.0}" height="{ph:.0}" viewBox="0 0 {pw:.0} {ph:.0}" font-family="SF Mono, Menlo, Consolas, 'DejaVu Sans Mono', monospace" font-size="14">
<rect width="100%" height="100%" rx="10" fill="{DEFAULT_BG}"/>
<rect width="100%" height="{bar}" rx="10" fill="#2a2c3d"/><rect y="18" width="100%" height="10" fill="#2a2c3d"/>
<circle cx="18" cy="14" r="6" fill="#ff5f57"/><circle cx="38" cy="14" r="6" fill="#febc2e"/><circle cx="58" cy="14" r="6" fill="#28c840"/>
<text x="{cx:.0}" y="19" fill="#9aa0b4" font-size="13" text-anchor="middle">{title}</text>
<g transform="translate(12 {oy:.0})">
"##,
        cx = pw / 2.0,
        oy = bar + 6.0,
        title = esc(title)
    );
    // Backgrounds (merged horizontally per row).
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let cell = &buf[(x, y)];
            let rev = cell.modifier.contains(Modifier::REVERSED);
            let bg = if rev {
                color_hex(cell.fg, DEFAULT_FG)
            } else {
                color_hex(cell.bg, DEFAULT_BG)
            };
            let mut run = 1;
            while x + run < w {
                let c = &buf[(x + run, y)];
                let r2 = c.modifier.contains(Modifier::REVERSED);
                let b2 = if r2 {
                    color_hex(c.fg, DEFAULT_FG)
                } else {
                    color_hex(c.bg, DEFAULT_BG)
                };
                if b2 != bg {
                    break;
                }
                run += 1;
            }
            if bg != DEFAULT_BG {
                let _ = writeln!(
                    svg,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" fill="{bg}"/>"#,
                    x as f32 * CELL_W,
                    y as f32 * CELL_H,
                    run as f32 * CELL_W + 0.3,
                    CELL_H + 0.6
                );
            }
            x += run;
        }
    }
    // Glyphs, one per cell so wide chars and box drawing stay on the grid.
    for y in 0..h {
        for x in 0..w {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            if sym.trim().is_empty() {
                continue;
            }
            let rev = cell.modifier.contains(Modifier::REVERSED);
            let fg = if rev {
                color_hex(cell.bg, DEFAULT_BG)
            } else {
                color_hex(cell.fg, DEFAULT_FG)
            };
            let bold = cell.modifier.contains(Modifier::BOLD);
            let dim = cell.modifier.contains(Modifier::DIM);
            if let Some(path) = box_path(sym, x as f32 * CELL_W, y as f32 * CELL_H) {
                let heavy = matches!(sym, "┃" | "━");
                let _ = writeln!(
                    svg,
                    r#"<path d="{path}" stroke="{fg}" stroke-width="{}" fill="none"{}/>"#,
                    if heavy { 2.4 } else { 1.2 },
                    if dim { r#" opacity="0.6""# } else { "" }
                );
                continue;
            }
            let _ = writeln!(
                svg,
                r#"<text x="{:.1}" y="{:.1}" fill="{fg}"{}{}>{}</text>"#,
                x as f32 * CELL_W,
                y as f32 * CELL_H + 13.5,
                if bold { r#" font-weight="bold""# } else { "" },
                if dim { r#" opacity="0.6""# } else { "" },
                esc(sym)
            );
        }
    }
    svg.push_str("</g>\n</svg>\n");
    svg
}

/// Box-drawing glyphs as grid-aligned line segments, so borders stay continuous whatever the
/// viewer's font metrics are.
fn box_path(sym: &str, x: f32, y: f32) -> Option<String> {
    let (cx, cy) = (x + CELL_W / 2.0, y + CELL_H / 2.0);
    let (l, r, t, b) = (x, x + CELL_W, y, y + CELL_H);
    let h = format!("M{l:.1} {cy:.1}H{r:.1}");
    let v = format!("M{cx:.1} {t:.1}V{b:.1}");
    Some(match sym {
        "─" | "━" => h,
        "│" | "┃" => v,
        "┌" => format!("M{r:.1} {cy:.1}H{cx:.1}V{b:.1}"),
        "┐" => format!("M{l:.1} {cy:.1}H{cx:.1}V{b:.1}"),
        "└" => format!("M{r:.1} {cy:.1}H{cx:.1}V{t:.1}"),
        "┘" => format!("M{l:.1} {cy:.1}H{cx:.1}V{t:.1}"),
        "├" => format!("{v}M{cx:.1} {cy:.1}H{r:.1}"),
        "┤" => format!("{v}M{cx:.1} {cy:.1}H{l:.1}"),
        "┬" => format!("{h}M{cx:.1} {cy:.1}V{b:.1}"),
        "┴" => format!("{h}M{cx:.1} {cy:.1}V{t:.1}"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    fn sample() -> Buffer {
        let mut b = Buffer::empty(Rect::new(0, 0, 12, 2));
        b.set_string(0, 0, "a<b 🏠 x", Style::default());
        b.set_string(
            0,
            1,
            "●",
            Style::default()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
        );
        b
    }

    #[test]
    fn text_keeps_wide_glyphs_as_one_char_and_trims() {
        assert_eq!(
            buffer_lines(&sample()),
            vec!["a<b 🏠 x".to_string(), "●".to_string()]
        );
        assert_eq!(buffer_to_text(&sample()), "a<b 🏠 x\n●\n");
    }

    #[test]
    fn ansi_carries_colour_and_attributes() {
        let a = buffer_to_ansi(&sample());
        assert!(a.contains("\x1b[0;1;91m●"), "{a:?}");
        assert_eq!(a.matches('\n').count(), 2);
        assert!(a.ends_with("\x1b[0m\n"));
    }

    #[test]
    fn svg_escapes_text_and_title() {
        let svg = buffer_to_svg(&sample(), "a & <b>");
        assert!(svg.starts_with("<svg ") && svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("a &amp; &lt;b&gt;") && svg.contains(">&lt;</text>"));
        assert!(
            svg.contains(r##"fill="#ff7b86" font-weight="bold">●</text>"##),
            "{svg}"
        );
    }
}

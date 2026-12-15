//! `agstew-inline-image`: helper of the agstew `inline-image` plugin (see `docs/plugins.md`).
//!
//! - `agstew-inline-image transform`: the plugin's `transform` (called by the agstew TUI):
//!   reads `{"input", "width_px", "height_px", "cache_dir"}` (and an optional `"bg"`) on stdin,
//!   writes a PNG that fits the box into `cache_dir` and prints `{"output": "<png>"}` (or
//!   `{"error": "..."}`). SVG / SVGZ are rendered with resvg and the system fonts (CJK
//!   included); GIF (first frame), WebP, PNG and JPEG are decoded and scaled down to fit. The
//!   picture keeps its own transparency (an SVG without a background rectangle is transparent),
//!   unless `bg` (`#rrggbb`, `white`, `black`, `transparent`) asks for a background colour.
//! - `agstew-inline-image block <file> [--rows N] [--bg COLOUR]` (as `agstew inline-image
//!   block …`): print the marker block an agent puts in its reply so that agstew draws the
//!   picture there.

use anyhow::{anyhow, bail, Context, Result};
use image::{DynamicImage, RgbaImage};
use resvg::{tiny_skia, usvg};
use serde::Deserialize;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Largest side (pixels) of an output PNG.
const MAX_SIDE: u32 = 4096;
/// Placeholder rows when `block` is not given `--rows`.
const DEFAULT_ROWS: u32 = 12;

const USAGE: &str = "\
agstew-inline-image: helper of the agstew inline-image plugin

Usage:
  agstew inline-image block <image file> [--rows N] [--bg COLOUR]
      Print the marker block to put in a reply: agstew draws the picture over its N
      placeholder rows (default 12), each holding one U+2800 (braille blank, looks empty;
      plain empty rows get squeezed by some renderers). The file must stay where it is
      (absolute path).
      Without --bg the picture keeps its own transparency (the terminal's background shows
      through); --bg white|black|#rrggbb|#rgb|transparent puts it on that colour.
  agstew-inline-image transform
      (called by agstew) JSON {\"input\",\"width_px\",\"height_px\",\"cache_dir\"[,\"bg\"]}
      on stdin, JSON {\"output\": \"<png>\"} or {\"error\": \"...\"} on stdout.

Examples:
  agstew inline-image block /tmp/diagram.svg --rows 14
  agstew inline-image block /tmp/diagram.svg --bg white

Supported: .svg .svgz (system fonts, CJK included), .gif .webp .png .jpg .jpeg";

#[derive(Deserialize)]
struct Request {
    input: PathBuf,
    width_px: u32,
    height_px: u32,
    cache_dir: PathBuf,
    /// Background colour (absent: keep the picture's transparency).
    #[serde(default)]
    bg: Option<String>,
}

/// Parse a background colour: `transparent` / `none` / empty → `None`, `white`, `black`,
/// `#rgb`, `#rrggbb` → `Some([r, g, b])`.
fn parse_bg(s: &str) -> Result<Option<[u8; 3]>> {
    let v = s.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "transparent" | "none" => return Ok(None),
        "white" => return Ok(Some([255, 255, 255])),
        "black" => return Ok(Some([0, 0, 0])),
        _ => {}
    }
    let hex = v
        .strip_prefix('#')
        .filter(|h| (h.len() == 3 || h.len() == 6) && h.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| anyhow!("bg must be transparent, white, black, #rgb or #rrggbb: {s}"))?;
    let digit = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).unwrap_or(0);
    Ok(Some(if hex.len() == 3 {
        [digit(0, 1) * 17, digit(1, 1) * 17, digit(2, 1) * 17]
    } else {
        [digit(0, 2), digit(2, 2), digit(4, 2)]
    }))
}

/// The marker's spelling of a colour (`#rrggbb`), or `None` for transparent.
fn bg_arg(s: &str) -> Result<Option<String>> {
    Ok(parse_bg(s)?.map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])))
}

/// Composite straight-alpha `img` over the opaque colour `bg`.
fn composite(img: &mut RgbaImage, bg: [u8; 3]) {
    for p in img.pixels_mut() {
        let a = p.0[3] as u32;
        for i in 0..3 {
            p.0[i] = ((p.0[i] as u32 * a + bg[i] as u32 * (255 - a) + 127) / 255) as u8;
        }
        p.0[3] = 255;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("transform") => {
            let reply = match transform() {
                Ok(out) => serde_json::json!({ "output": out }),
                Err(e) => serde_json::json!({ "error": format!("{e:#}") }),
            };
            println!("{reply}");
            0
        }
        Some("block") => match block(&args[1..]) {
            Ok(text) => {
                print!("{text}");
                0
            }
            Err(e) => {
                eprintln!("agstew inline-image: {e:#}");
                2
            }
        },
        Some("-h" | "--help" | "help") | None => {
            println!("{USAGE}");
            0
        }
        Some(other) => {
            eprintln!("agstew inline-image: unknown command `{other}`\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

/// The marker block for `path` (see the plugin's guide text).
fn block(args: &[String]) -> Result<String> {
    let mut file = None;
    let mut rows = DEFAULT_ROWS;
    let mut bg = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--rows" => {
                rows = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .filter(|n| (1..=60).contains(n))
                    .ok_or_else(|| anyhow!("--rows takes a number from 1 to 60"))?;
            }
            "--bg" => {
                let v = it.next().ok_or_else(|| anyhow!("--bg takes a colour"))?;
                bg = bg_arg(v)?;
            }
            _ if file.is_none() => file = Some(PathBuf::from(a)),
            _ => bail!("unexpected argument `{a}`"),
        }
    }
    let file = file.ok_or_else(|| anyhow!("missing image file\n\n{USAGE}"))?;
    let path = std::path::absolute(&file)?;
    if !path.is_file() {
        bail!("{} is not a file", path.display());
    }
    let shown = path.to_string_lossy();
    if shown.chars().any(char::is_whitespace) {
        bail!("the path may not contain spaces: {shown}");
    }
    let bg = bg.map(|c| format!(" bg={c}")).unwrap_or_default();
    let mut s = format!("```agstew-img\n⟪agstew:img {shown} rows={rows}{bg}⟫\n");
    // U+2800 (braille blank) on each placeholder row: it looks empty, but renderers do not
    // squeeze it away like runs of empty lines (Claude Code does).
    for _ in 0..rows {
        s.push_str("\u{2800}\n");
    }
    s.push_str("```\n");
    Ok(s)
}

fn transform() -> Result<PathBuf> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let req: Request = serde_json::from_str(&input).context("bad request")?;
    transform_request(&req)
}

fn transform_request(req: &Request) -> Result<PathBuf> {
    let meta = std::fs::metadata(&req.input).with_context(|| format!("cannot read {}", req.input.display()))?;
    let w = req.width_px.clamp(1, MAX_SIDE);
    let h = req.height_px.clamp(1, MAX_SIDE);
    let bg = parse_bg(req.bg.as_deref().unwrap_or(""))?;
    std::fs::create_dir_all(&req.cache_dir)?;
    let out = req.cache_dir.join(cache_name(&req.input, meta.modified().ok(), (w, h), bg));
    if out.is_file() {
        return Ok(out);
    }
    let ext = req
        .input
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let img = match ext.as_str() {
        "svg" | "svgz" => {
            let data = std::fs::read(&req.input)?;
            DynamicImage::ImageRgba8(render_svg(&data, req.input.parent(), (w, h), bg)?)
        }
        "gif" | "webp" | "png" | "jpg" | "jpeg" => {
            let img = image::ImageReader::open(&req.input)?
                .with_guessed_format()?
                .decode()
                .with_context(|| format!("cannot decode {}", req.input.display()))?;
            let img = if img.width() > w || img.height() > h {
                img.resize(w, h, image::imageops::FilterType::Lanczos3)
            } else {
                img
            };
            match bg {
                Some(c) if img.color().has_alpha() => {
                    let mut rgba = img.into_rgba8();
                    composite(&mut rgba, c);
                    DynamicImage::ImageRgba8(rgba)
                }
                _ => img,
            }
        }
        other => bail!("inline-image cannot convert .{other} files"),
    };
    // Written under a temporary name, then renamed: a reader never sees half a file.
    let tmp = out.with_extension(format!("{}.tmp", std::process::id()));
    img.save_with_format(&tmp, image::ImageFormat::Png)?;
    std::fs::rename(&tmp, &out)?;
    Ok(out)
}

/// Cache file name of one output: per (file, mtime, size, background), so a marker asked again
/// gets the same PNG, and another background another one.
fn cache_name(input: &Path, mtime: Option<std::time::SystemTime>, px: (u32, u32), bg: Option<[u8; 3]>) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    input.hash(&mut hasher);
    mtime.hash(&mut hasher);
    px.hash(&mut hasher);
    bg.hash(&mut hasher);
    format!("{:016x}.png", hasher.finish())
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

/// Rasterize an SVG so that it fits `max_px` (keeping its aspect ratio, scaling up or down):
/// transparent where the SVG draws nothing, or on the colour `bg`.
pub fn render_svg(
    data: &[u8],
    resources_dir: Option<&Path>,
    max_px: (u32, u32),
    bg: Option<[u8; 3]>,
) -> Result<RgbaImage> {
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
    let box_w = max_px.0.clamp(1, MAX_SIDE) as f32;
    let box_h = max_px.1.clamp(1, MAX_SIDE) as f32;
    let scale = (box_w / w).min(box_h / h);
    let pw = ((w * scale).round() as u32).clamp(1, MAX_SIDE);
    let ph = ((h * scale).round() as u32).clamp(1, MAX_SIDE);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| anyhow!("SVG too large"))?;
    if let Some([r, g, b]) = bg {
        pixmap.fill(tiny_skia::Color::from_rgba8(r, g, b, 255));
    }
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // tiny-skia keeps premultiplied RGBA; PNG wants straight alpha (the same bytes when opaque).
    let mut straight = Vec::with_capacity((pw * ph * 4) as usize);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        straight.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    RgbaImage::from_raw(pw, ph, straight).ok_or_else(|| anyhow!("SVG raster size mismatch"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_renders_to_the_box_keeping_aspect() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100"><rect width="200" height="100" fill="#ff0000"/></svg>"##;
        let img = render_svg(svg, None, (400, 400), None).unwrap();
        assert_eq!((img.width(), img.height()), (400, 200));
        assert_eq!(img.get_pixel(10, 10).0, [255, 0, 0, 255]);
    }

    #[test]
    fn svg_cjk_text_draws_glyphs() {
        // Skip on systems without any CJK font.
        let db = font_db();
        let cjk = db.faces().any(|f| {
            f.families.iter().any(|(n, _)| {
                ["PingFang SC", "Hiragino Sans GB", "STHeiti", "Heiti SC", "Noto Sans CJK SC"].contains(&n.as_str())
            })
        });
        if !cjk {
            return;
        }
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"60\"><text x=\"10\" y=\"45\" font-size=\"40\" font-family=\"sans-serif\">中文</text></svg>";
        let img = render_svg(svg.as_bytes(), None, (200, 60), Some([255, 255, 255])).unwrap();
        let dark = img.pixels().filter(|p| p.0[0] < 128).count();
        assert!(dark > 50, "no glyph pixels drawn ({dark})");
    }

    #[test]
    fn block_prints_marker_and_placeholder_rows() {
        let f = std::env::temp_dir().join(format!("agstew-ii-{}.svg", std::process::id()));
        std::fs::write(&f, "<svg/>").unwrap();
        let s = block(&[f.to_string_lossy().to_string(), "--rows".into(), "3".into()]).unwrap();
        assert_eq!(s, format!("```agstew-img\n⟪agstew:img {} rows=3⟫\n⠀\n⠀\n⠀\n```\n", f.display()));
        let s = block(&[f.to_string_lossy().to_string(), "--bg".into(), "#232136".into(), "--rows".into(), "1".into()]).unwrap();
        assert_eq!(s, format!("```agstew-img\n⟪agstew:img {} rows=1 bg=#232136⟫\n⠀\n```\n", f.display()));
        let s = block(&[f.to_string_lossy().to_string(), "--bg".into(), "White".into(), "--rows".into(), "1".into()]).unwrap();
        assert!(s.contains(" rows=1 bg=#ffffff⟫"), "{s}");
        let s = block(&[f.to_string_lossy().to_string(), "--bg".into(), "transparent".into()]).unwrap();
        assert!(s.contains(" rows=12⟫"), "{s}");
        assert!(block(&[f.to_string_lossy().to_string(), "--bg".into(), "pink".into()]).is_err());
        assert!(block(&["/nonexistent.svg".into()]).is_err());
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn svg_without_background_stays_transparent_and_bg_fills_it() {
        // Half-transparent red square in the middle of an empty page.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect x="25" y="25" width="50" height="50" fill="#ff0000" fill-opacity="0.5"/></svg>"##;
        let img = render_svg(svg, None, (100, 100), None).unwrap();
        assert_eq!(img.get_pixel(5, 5).0[3], 0, "no page is painted");
        let mid = img.get_pixel(50, 50).0;
        assert!(mid[0] >= 250 && mid[1] == 0 && (126..=129).contains(&mid[3]), "straight alpha: {mid:?}");
        let on = render_svg(svg, None, (100, 100), Some([0x23, 0x21, 0x36])).unwrap();
        assert_eq!(on.get_pixel(5, 5).0, [0x23, 0x21, 0x36, 255]);
        let mid = on.get_pixel(50, 50).0;
        assert_eq!(mid[3], 255);
        assert!((140..=146).contains(&mid[0]), "{mid:?}");
        // An SVG with its own background keeps it either way.
        let white = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#fff"/></svg>"##;
        assert_eq!(render_svg(white, None, (10, 10), None).unwrap().get_pixel(1, 1).0, [255, 255, 255, 255]);
    }

    #[test]
    fn bg_parses_and_composites() {
        assert_eq!(parse_bg("").unwrap(), None);
        assert_eq!(parse_bg("transparent").unwrap(), None);
        assert_eq!(parse_bg("White").unwrap(), Some([255, 255, 255]));
        assert_eq!(parse_bg("#232136").unwrap(), Some([0x23, 0x21, 0x36]));
        assert_eq!(parse_bg("#abc").unwrap(), Some([0xaa, 0xbb, 0xcc]));
        assert!(parse_bg("pink").is_err() && parse_bg("#12").is_err());
        assert_eq!(bg_arg("WHITE").unwrap().as_deref(), Some("#ffffff"));
        assert_eq!(bg_arg("transparent").unwrap(), None);
        let mut img = RgbaImage::from_pixel(1, 1, image::Rgba([255, 255, 255, 0]));
        composite(&mut img, [1, 2, 3]);
        assert_eq!(img.get_pixel(0, 0).0, [1, 2, 3, 255]);
    }

    #[test]
    fn cache_name_depends_on_the_background() {
        let p = Path::new("/a.svg");
        let none = cache_name(p, None, (10, 10), None);
        let white = cache_name(p, None, (10, 10), Some([255, 255, 255]));
        let dark = cache_name(p, None, (10, 10), Some([0x23, 0x21, 0x36]));
        assert_ne!(none, white);
        assert_ne!(white, dark);
        assert_eq!(none, cache_name(p, None, (10, 10), None));
    }

    #[test]
    fn transform_keeps_png_alpha_unless_bg_is_given() {
        let d = std::env::temp_dir().join(format!("agstew-ii-tf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let input = d.join("t.webp");
        RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 0])).save(&input).unwrap();
        let run = |bg: Option<&str>| {
            let req = Request { input: input.clone(), width_px: 8, height_px: 8, cache_dir: d.join("c"), bg: bg.map(String::from) };
            image::open(transform_request(&req).unwrap()).unwrap().to_rgba8()
        };
        assert_eq!(run(None).get_pixel(0, 0).0[3], 0);
        assert_eq!(run(Some("#000000")).get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(run(Some("white")).get_pixel(0, 0).0, [255, 255, 255, 255]);
        let _ = std::fs::remove_dir_all(&d);
    }
}

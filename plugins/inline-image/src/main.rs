//! `agstew-inline-image`: helper of the agstew `inline-image` plugin (see `docs/plugins.md`).
//!
//! - `agstew-inline-image transform`: the plugin's `transform` (called by the agstew TUI):
//!   reads `{"input", "width_px", "height_px", "cache_dir"}` on stdin, writes a PNG that fits
//!   the box into `cache_dir` and prints `{"output": "<png>"}` (or `{"error": "..."}`).
//!   SVG / SVGZ are rendered with resvg and the system fonts (CJK included) on a white page;
//!   GIF (first frame), WebP, PNG and JPEG are decoded and scaled down to fit.
//! - `agstew-inline-image block <file> [--rows N]` (as `agstew inline-image block …`): print
//!   the marker block an agent puts in its reply so that agstew draws the picture there.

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
  agstew inline-image block <image file> [--rows N]
      Print the marker block to put in a reply: agstew draws the picture over its N blank
      placeholder rows (default 12). The file must stay where it is (absolute path).
  agstew-inline-image transform
      (called by agstew) JSON {\"input\",\"width_px\",\"height_px\",\"cache_dir\"} on stdin,
      JSON {\"output\": \"<png>\"} or {\"error\": \"...\"} on stdout.

Supported: .svg .svgz (system fonts, CJK included), .gif .webp .png .jpg .jpeg";

#[derive(Deserialize)]
struct Request {
    input: PathBuf,
    width_px: u32,
    height_px: u32,
    cache_dir: PathBuf,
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
    let mut s = format!("```agstew-img\n⟪agstew:img {shown} rows={rows}⟫\n");
    for _ in 0..rows {
        s.push('\n');
    }
    s.push_str("```\n");
    Ok(s)
}

fn transform() -> Result<PathBuf> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let req: Request = serde_json::from_str(&input).context("bad request")?;
    let meta = std::fs::metadata(&req.input).with_context(|| format!("cannot read {}", req.input.display()))?;
    let w = req.width_px.clamp(1, MAX_SIDE);
    let h = req.height_px.clamp(1, MAX_SIDE);
    // One output per (file, mtime, size): asked again, the same PNG is answered.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    req.input.hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    (w, h).hash(&mut hasher);
    std::fs::create_dir_all(&req.cache_dir)?;
    let out = req.cache_dir.join(format!("{:016x}.png", hasher.finish()));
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
            DynamicImage::ImageRgba8(render_svg(&data, req.input.parent(), (w, h))?)
        }
        "gif" | "webp" | "png" | "jpg" | "jpeg" => {
            let img = image::ImageReader::open(&req.input)?
                .with_guessed_format()?
                .decode()
                .with_context(|| format!("cannot decode {}", req.input.display()))?;
            if img.width() > w || img.height() > h {
                img.resize(w, h, image::imageops::FilterType::Lanczos3)
            } else {
                img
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
    let box_w = max_px.0.clamp(1, MAX_SIDE) as f32;
    let box_h = max_px.1.clamp(1, MAX_SIDE) as f32;
    let scale = (box_w / w).min(box_h / h);
    let pw = ((w * scale).round() as u32).clamp(1, MAX_SIDE);
    let ph = ((h * scale).round() as u32).clamp(1, MAX_SIDE);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or_else(|| anyhow!("SVG too large"))?;
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // The page is opaque, so premultiplied and straight RGBA are the same bytes.
    RgbaImage::from_raw(pw, ph, pixmap.take()).ok_or_else(|| anyhow!("SVG raster size mismatch"))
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
        let cjk = db.faces().any(|f| {
            f.families.iter().any(|(n, _)| {
                ["PingFang SC", "Hiragino Sans GB", "STHeiti", "Heiti SC", "Noto Sans CJK SC"].contains(&n.as_str())
            })
        });
        if !cjk {
            return;
        }
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"60\"><text x=\"10\" y=\"45\" font-size=\"40\" font-family=\"sans-serif\">中文</text></svg>";
        let img = render_svg(svg.as_bytes(), None, (200, 60)).unwrap();
        let dark = img.pixels().filter(|p| p.0[0] < 128).count();
        assert!(dark > 50, "no glyph pixels drawn ({dark})");
    }

    #[test]
    fn block_prints_marker_and_placeholder_rows() {
        let f = std::env::temp_dir().join(format!("agstew-ii-{}.svg", std::process::id()));
        std::fs::write(&f, "<svg/>").unwrap();
        let s = block(&[f.to_string_lossy().to_string(), "--rows".into(), "3".into()]).unwrap();
        assert_eq!(s, format!("```agstew-img\n⟪agstew:img {} rows=3⟫\n\n\n\n```\n", f.display()));
        assert!(block(&["/nonexistent.svg".into()]).is_err());
        let _ = std::fs::remove_file(&f);
    }
}

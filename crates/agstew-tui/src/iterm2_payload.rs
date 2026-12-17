//! Our own iTerm2 inline-image payload (`OSC 1337 ; File=`), smaller than `ratatui-image`'s and
//! pixel-identical to it.
//!
//! `ratatui-image` writes the picture as an RGBA PNG with `image`'s fastest compression (fdeflate),
//! padded with transparent pixels to whole cells. Here, losslessly:
//! - no padding: the picture is sent at its own pixel size (`width=` / `height=` in pixels, so the
//!   terminal shows it at exactly that size from the same top-left cell; the cells after its last
//!   pixel show the background, as the transparent padding did);
//! - RGB when every pixel is opaque, RGBA otherwise;
//! - an indexed PNG (1, 2, 4 or 8 bits, with a `tRNS` chunk when some colour is not opaque) only
//!   when the picture has at most 256 distinct colours (RGBA counted): never a quantised palette;
//! - zlib level 9 (`flate2`), adaptive row filters for true colour and none for a palette.
//!
//! It runs on the worker thread that prepares the picture. Every payload decodes to exactly the
//! source pixels (tested). Pictures that are not 8 bits per channel keep `ratatui-image`'s
//! encoding.

use image::{DynamicImage, RgbaImage};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How a picture was encoded (logged with the picture).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    /// The escape sequence (OSC 1337), ready to write at the picture's top-left cell.
    pub payload: String,
    /// PNG bytes (before base64).
    pub png_len: usize,
    /// `rgb`, `rgba`, `indexed N-bit (C colours)`.
    pub kind: String,
    pub took: Duration,
}

/// Whether `img` can go through [`encode`] without changing a pixel (8 bits per channel).
pub fn supported(img: &DynamicImage) -> bool {
    matches!(
        img,
        DynamicImage::ImageRgba8(_) | DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_) | DynamicImage::ImageLumaA8(_)
    )
}

/// The smallest lossless PNG of `img` this module makes, and what it is.
pub fn png(img: &RgbaImage) -> Result<(Vec<u8>, String), String> {
    let (w, h) = img.dimensions();
    let px = img.as_raw();
    let pixels: &[[u8; 4]] = px.as_chunks::<4>().0;
    let opaque = pixels.iter().all(|p| p[3] == 255);
    // Distinct colours, up to 256.
    let mut index: HashMap<[u8; 4], u8> = HashMap::new();
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut fits = true;
    for &c in pixels {
        if let std::collections::hash_map::Entry::Vacant(slot) = index.entry(c) {
            if palette.len() == 256 {
                fits = false;
                break;
            }
            slot.insert(palette.len() as u8);
            palette.push(c);
        }
    }
    let mut out = Vec::new();
    let kind;
    {
        let mut enc = ::png::Encoder::new(&mut out, w, h);
        enc.set_deflate_compression(::png::DeflateCompression::Level(9));
        let data: Vec<u8> = if fits {
            let bits: u8 = match palette.len() {
                0..=2 => 1,
                3..=4 => 2,
                5..=16 => 4,
                _ => 8,
            };
            enc.set_color(::png::ColorType::Indexed);
            enc.set_depth(match bits {
                1 => ::png::BitDepth::One,
                2 => ::png::BitDepth::Two,
                4 => ::png::BitDepth::Four,
                _ => ::png::BitDepth::Eight,
            });
            enc.set_palette(palette.iter().flat_map(|c| [c[0], c[1], c[2]]).collect::<Vec<u8>>());
            if !opaque {
                // Alphas up to the last colour that is not opaque (the rest default to 255).
                let last = palette.iter().rposition(|c| c[3] != 255).map_or(0, |i| i + 1);
                enc.set_trns(palette[..last].iter().map(|c| c[3]).collect::<Vec<u8>>());
            }
            // Palette images compress best without row filters.
            enc.set_filter(::png::Filter::NoFilter);
            kind = format!("indexed {bits}-bit ({} colours)", palette.len());
            pack(img, &index, bits)
        } else if opaque {
            enc.set_color(::png::ColorType::Rgb);
            enc.set_depth(::png::BitDepth::Eight);
            enc.set_filter(::png::Filter::Adaptive);
            kind = "rgb".to_string();
            pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
        } else {
            enc.set_color(::png::ColorType::Rgba);
            enc.set_depth(::png::BitDepth::Eight);
            enc.set_filter(::png::Filter::Adaptive);
            kind = "rgba".to_string();
            px.to_vec()
        };
        let mut writer = enc.write_header().map_err(|e| format!("cannot encode PNG: {e}"))?;
        writer.write_image_data(&data).map_err(|e| format!("cannot encode PNG: {e}"))?;
        writer.finish().map_err(|e| format!("cannot encode PNG: {e}"))?;
    }
    Ok((out, kind))
}

/// Palette indices of `img`, `bits` per pixel, each row starting on a byte.
fn pack(img: &RgbaImage, index: &HashMap<[u8; 4], u8>, bits: u8) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let row_bytes = (w as usize * bits as usize).div_ceil(8);
    let mut out = Vec::with_capacity(row_bytes * h as usize);
    for y in 0..h {
        let (mut acc, mut n) = (0u16, 0u8);
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            acc = (acc << bits) | index[&p] as u16;
            n += bits;
            if n == 8 {
                out.push(acc as u8);
                (acc, n) = (0, 0);
            }
        }
        if n > 0 {
            out.push((acc << (8 - n)) as u8);
        }
    }
    out
}

/// The iTerm2 sequence for `img` (at its own pixel size), wrapped for tmux passthrough when
/// `tmux`.
pub fn encode(img: &DynamicImage, tmux: bool) -> Result<Encoded, String> {
    let t0 = Instant::now();
    let rgba = img.to_rgba8();
    let (png, kind) = png(&rgba)?;
    let data = base64_simd::STANDARD.encode_to_string(&png);
    let (start, esc, end) = ratatui_image::picker::cap_parser::Parser::escape_tmux(tmux);
    let payload = format!(
        "{start}{esc}]1337;File=inline=1;size={};width={}px;height={}px;doNotMoveCursor=1:{data}\x07{end}",
        png.len(),
        rgba.width(),
        rgba.height(),
    );
    Ok(Encoded { payload, png_len: png.len(), kind, took: t0.elapsed() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    /// The PNG inside a payload, decoded back to RGBA, and the size the payload says.
    fn decode(payload: &str) -> (RgbaImage, (u32, u32)) {
        let args = payload.split("File=").nth(1).unwrap();
        let (args, data) = args.split_once(':').unwrap();
        let data = data.trim_end_matches('\x07');
        let png = base64_simd::STANDARD.decode_to_vec(data.as_bytes()).unwrap();
        let px = |k: &str| -> u32 {
            args.split(';').find_map(|a| a.strip_prefix(k)).unwrap().trim_end_matches("px").parse().unwrap()
        };
        let size: usize = args.split(';').find_map(|a| a.strip_prefix("size=")).unwrap().parse().unwrap();
        assert_eq!(size, png.len(), "size= is the PNG's length");
        (image::load_from_memory(&png).unwrap().to_rgba8(), (px("width="), px("height=")))
    }

    fn lossless(img: RgbaImage, want_kind: &str) -> Encoded {
        let e = encode(&DynamicImage::ImageRgba8(img.clone()), false).unwrap();
        let (back, size) = decode(&e.payload);
        assert_eq!(size, img.dimensions(), "shown at its own pixel size");
        assert_eq!(back.dimensions(), img.dimensions());
        assert!(back.as_raw() == img.as_raw(), "{}: pixels differ after decoding", e.kind);
        assert!(e.kind.starts_with(want_kind), "{} is not {want_kind}", e.kind);
        e
    }

    /// A smooth gradient with more than 256 colours (like an anti-aliased raster).
    fn gradient(w: u32, h: u32, alpha: impl Fn(u32, u32) -> u8) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, ((x + y) % 256) as u8, alpha(x, y)]))
    }

    #[test]
    fn every_payload_decodes_to_the_source_pixels() {
        // Opaque, many colours: RGB.
        lossless(gradient(97, 61, |_, _| 255), "rgb");
        // Some transparency, many colours: RGBA, transparent pixels kept exactly.
        lossless(gradient(97, 61, |x, _| if x < 10 { 0 } else if x < 20 { 128 } else { 255 }), "rgba");
        // Few colours: palettes of each bit depth, opaque and not, odd widths (row padding).
        let two = RgbaImage::from_fn(13, 7, |x, y| if (x + y) % 2 == 0 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 255, 255]) });
        lossless(two, "indexed 1-bit (2 colours)");
        let four = RgbaImage::from_fn(11, 5, |x, _| Rgba([(x % 4) as u8 * 60, 0, 0, if x % 4 == 3 { 0 } else { 255 }]));
        lossless(four, "indexed 2-bit (4 colours)");
        let sixteen = RgbaImage::from_fn(17, 9, |x, y| Rgba([((x + y) % 16) as u8 * 16, 1, 2, 255]));
        lossless(sixteen, "indexed 4-bit (16 colours)");
        let many = RgbaImage::from_fn(16, 16, |x, y| Rgba([(x * 16 + y) as u8, 7, 9, if x + y == 0 { 77 } else { 255 }]));
        lossless(many, "indexed 8-bit (256 colours)");
        // 257 colours: never a palette.
        let over = RgbaImage::from_fn(257, 2, |x, _| Rgba([(x % 256) as u8, (x / 256) as u8, 0, 255]));
        lossless(over, "rgb");
        // One pixel, fully transparent.
        lossless(RgbaImage::from_pixel(1, 1, Rgba([0, 0, 0, 0])), "indexed 1-bit");
        // Grey and grey+alpha sources (8-bit) are supported; 16-bit ones are not.
        assert!(supported(&DynamicImage::ImageLuma8(image::GrayImage::new(2, 2))));
        assert!(!supported(&DynamicImage::ImageRgba16(image::ImageBuffer::new(2, 2))));
    }

    #[test]
    fn smaller_than_ratatui_images_payload_and_wrapped_for_tmux() {
        let img = gradient(400, 200, |_, _| 255);
        let ours = lossless(img.clone(), "rgb");
        let picker = crate::image_preview::picker_with(ratatui_image::picker::ProtocolType::Iterm2, (10, 20));
        let proto = picker
            .new_protocol(DynamicImage::ImageRgba8(img), ratatui::layout::Rect::new(0, 0, 40, 10), ratatui_image::Resize::Fit(None))
            .unwrap();
        let theirs = crate::raw_image::payload_of(&proto).unwrap();
        assert!(ours.payload.len() < theirs.len(), "ours {} vs ratatui-image {}", ours.payload.len(), theirs.len());
        let tmux = encode(&DynamicImage::ImageRgba8(gradient(4, 4, |_, _| 255)), true).unwrap();
        assert!(tmux.payload.starts_with("\x1bPtmux;\x1b\x1b]1337;File=") && tmux.payload.ends_with("\x07\x1b\\"), "{:?}", &tmux.payload[..40]);
    }

    /// Sizes and times on a real picture (run by hand: `AGSTEW_MEASURE_PNG=<file> cargo test
    /// --release -p agstew-tui measure_payload -- --ignored --nocapture`; with
    /// `AGSTEW_MEASURE_OUT=<prefix>` both payloads are written to `<prefix>.before` / `.ours`).
    #[test]
    #[ignore]
    fn measure_payload() {
        let Ok(path) = std::env::var("AGSTEW_MEASURE_PNG") else { return };
        let img = image::open(&path).unwrap();
        let (w, h) = (img.width(), img.height());
        // ratatui-image's payload, padded to whole 17x34 px cells as the TUI did.
        let (cw, ch) = (w.div_ceil(17), h.div_ceil(34));
        let mut canvas = RgbaImage::new(cw * 17, ch * 34);
        image::imageops::overlay(&mut canvas, &img.to_rgba8(), 0, 0);
        let picker = crate::image_preview::picker_with(ratatui_image::picker::ProtocolType::Iterm2, (17, 34));
        let t0 = Instant::now();
        let proto = picker
            .new_protocol(DynamicImage::ImageRgba8(canvas), ratatui::layout::Rect::new(0, 0, cw as u16, ch as u16), ratatui_image::Resize::Fit(None))
            .unwrap();
        let before = crate::raw_image::payload_of(&proto).unwrap();
        let before_t = t0.elapsed();
        let ours = lossless(img.to_rgba8(), "");
        if let Ok(out) = std::env::var("AGSTEW_MEASURE_OUT") {
            std::fs::write(format!("{out}.before"), before.as_bytes()).unwrap();
            std::fs::write(format!("{out}.ours"), ours.payload.as_bytes()).unwrap();
        }
        println!(
            "{path}: {w}x{h} px; ratatui-image (padded {}x{} px, RGBA, fdeflate fast): {} B in {:.1} ms; ours ({}): PNG {} B, payload {} B in {:.1} ms ({:.1}% smaller)",
            cw * 17,
            ch * 34,
            before.len(),
            before_t.as_secs_f64() * 1000.0,
            ours.kind,
            ours.png_len,
            ours.payload.len(),
            ours.took.as_secs_f64() * 1000.0,
            100.0 * (1.0 - ours.payload.len() as f64 / before.len() as f64)
        );
    }
}

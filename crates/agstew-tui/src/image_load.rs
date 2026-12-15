//! Loading an image file for display: PNG and JPEG are decoded in process; any other file goes
//! through a plugin `transform` helper that writes a PNG (see `docs/plugins.md`):
//! JSON `{"input", "width_px", "height_px", "cache_dir"}` on its stdin, JSON `{"output": png}`
//! (or `{"error": "..."}`) on its stdout, killed after its `timeout_ms`.

use agstew_proto::{transform_applies, TransformSpec};
use anyhow::{anyhow, bail, Context, Result};
use image::DynamicImage;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Extensions the host decodes itself.
pub const NATIVE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg"];

pub fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_native(path: &Path) -> bool {
    NATIVE_EXTENSIONS.contains(&extension(path).as_str())
}

/// The first transform whose `when` applies to `path`.
pub fn pick_transform<'a>(path: &Path, transforms: &'a [TransformSpec]) -> Option<&'a TransformSpec> {
    let ext = extension(path);
    transforms.iter().find(|t| transform_applies(t.when.as_deref(), &ext))
}

/// Whether `path` can be shown: decoded natively or through one of `transforms`.
pub fn can_load(path: &Path, transforms: &[TransformSpec]) -> bool {
    pick_transform(path, transforms).is_some() || is_native(path)
}

fn unsupported(path: &Path) -> anyhow::Error {
    anyhow!(
        "cannot show .{} files: agstew decodes PNG and JPEG; other formats need a plugin that converts them (e.g. inline-image for SVG: `agstew plugin list`)",
        extension(path)
    )
}

/// Run a transform helper for `input` at `px` pixels; the PNG it wrote.
pub fn run_transform(spec: &TransformSpec, input: &Path, px: (u32, u32)) -> Result<PathBuf> {
    let _ = std::fs::create_dir_all(&spec.cache_dir);
    let request = serde_json::json!({
        "input": input,
        "width_px": px.0,
        "height_px": px.1,
        "cache_dir": spec.cache_dir,
    });
    let mut child = Command::new(&spec.exec)
        .args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {}", spec.exec))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.to_string().as_bytes());
    }
    // Read stdout / stderr on threads so a chatty helper cannot block on a full pipe.
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let err_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.take(4096).read_to_string(&mut s);
        }
        s
    });
    let deadline = Instant::now() + Duration::from_millis(spec.timeout_ms);
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("helper timed out after {} ms", spec.timeout_ms);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    let reply: serde_json::Value = serde_json::from_str(stdout.trim()).map_err(|_| {
        let why = stderr.lines().last().unwrap_or("").trim().to_string();
        anyhow!("helper exited with {status} without a JSON answer{}", if why.is_empty() { String::new() } else { format!(": {why}") })
    })?;
    if let Some(e) = reply.get("error").and_then(|v| v.as_str()) {
        bail!("{e}");
    }
    let output = reply
        .get("output")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("helper answer has no \"output\""))?;
    let output = PathBuf::from(output);
    if !output.is_absolute() || extension(&output) != "png" {
        bail!("helper output must be an absolute .png path: {}", output.display());
    }
    Ok(output)
}

/// Decode a PNG / JPEG file.
pub fn decode_native(path: &Path) -> Result<DynamicImage> {
    image::ImageReader::open(path)
        .with_context(|| format!("cannot open {}", path.display()))?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("cannot decode {}", path.display()))
}

/// How long the steps of [`load_timed`] took.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoadTimes {
    /// The transform helper (`None`: decoded natively).
    pub transform: Option<Duration>,
    pub decode: Duration,
}

/// Load `path` for a box of `px` pixels: through the first applicable transform, else
/// natively. Only local files: nothing is fetched.
pub fn load(path: &Path, transforms: &[TransformSpec], px: (u32, u32)) -> Result<DynamicImage> {
    load_timed(path, transforms, px).map(|(img, _)| img)
}

/// [`load`], with the time each step took.
pub fn load_timed(path: &Path, transforms: &[TransformSpec], px: (u32, u32)) -> Result<(DynamicImage, LoadTimes)> {
    let meta = std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a file", path.display());
    }
    let mut times = LoadTimes::default();
    let file = if let Some(t) = pick_transform(path, transforms) {
        let t0 = Instant::now();
        let png = run_transform(t, path, px)?;
        times.transform = Some(t0.elapsed());
        png
    } else if is_native(path) {
        path.to_path_buf()
    } else {
        return Err(unsupported(path));
    };
    let t0 = Instant::now();
    let img = decode_native(&file)?;
    times.decode = t0.elapsed();
    Ok((img, times))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("agstew-imgload-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn script(dir: &Path, body: &str) -> String {
        let p = dir.join("helper.sh");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p.to_string_lossy().to_string()
    }

    fn spec(exec: String, dir: &Path, timeout_ms: u64) -> TransformSpec {
        TransformSpec {
            exec,
            args: vec![],
            when: Some("ext != png".into()),
            timeout_ms,
            cache_dir: dir.join("cache").to_string_lossy().to_string(),
        }
    }

    #[test]
    fn transform_output_is_decoded_and_failures_degrade_to_errors() {
        let d = tmp("tf");
        let png = d.join("out.png");
        image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255])).save(&png).unwrap();
        let svg = d.join("a.svg");
        std::fs::write(&svg, "<svg/>").unwrap();
        // Success: reads the request, answers with the PNG.
        let ok = script(&d, &format!("cat > {}/req.json; echo '{{\"output\":\"{}\"}}'", d.display(), png.display()));
        let img = load(&svg, &[spec(ok, &d, 5000)], (100, 50)).unwrap();
        assert_eq!((img.width(), img.height()), (4, 2));
        let req = std::fs::read_to_string(d.join("req.json")).unwrap();
        assert!(req.contains("\"width_px\":100") && req.contains("a.svg"), "{req}");
        // The helper's own error.
        let e = script(&d, "echo '{\"error\":\"bad svg\"}'");
        assert_eq!(load(&svg, &[spec(e, &d, 5000)], (1, 1)).unwrap_err().to_string(), "bad svg");
        // Crash without an answer.
        let crash = script(&d, "echo boom >&2; exit 3");
        let msg = load(&svg, &[spec(crash, &d, 5000)], (1, 1)).unwrap_err().to_string();
        assert!(msg.contains("without a JSON answer") && msg.contains("boom"), "{msg}");
        // Timeout.
        let slow = script(&d, "sleep 5");
        let t0 = Instant::now();
        let msg = load(&svg, &[spec(slow, &d, 200)], (1, 1)).unwrap_err().to_string();
        assert!(msg.contains("timed out"), "{msg}");
        assert!(t0.elapsed() < Duration::from_secs(3));
        // No transform: SVG is refused with a hint, PNG is decoded natively.
        assert!(load(&svg, &[], (1, 1)).unwrap_err().to_string().contains("plugin"));
        assert!(load(&png, &[], (1, 1)).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }
}

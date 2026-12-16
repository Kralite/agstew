pub mod env;
pub mod fake_agent;
pub mod runner;
pub mod vt;

pub use env::{As, E2e, BUILTIN_AGENTS, CUSTOM_AGENT, SUBMIT_PROFILE};

/// Identity helper: run a CLI call as task `task` of group `group` (as if typed inside its pane).
pub fn as_task<'a>(group: &'a str, task: &'a str, parent: Option<&'a str>) -> As<'a> {
    As { group, task, parent }
}

/// Write a `w` x `h` PNG whose rows alternate red / blue (half blocks draw it with `▀`).
pub fn write_png(path: &std::path::Path, w: u32, h: u32) {
    let img = image::RgbaImage::from_fn(w, h, |_, y| {
        if y % 2 == 0 {
            image::Rgba([220, 38, 38, 255])
        } else {
            image::Rgba([37, 99, 235, 255])
        }
    });
    img.save(path).unwrap();
}

/// A plugin source directory `<root>/plugin-src/<name>` with `manifest` (its helper paths are
/// relative to the directory) and an executable `bin/helper` running `helper_body` (sh).
pub fn write_plugin(e: &E2e, name: &str, manifest: &str, helper_body: &str) -> std::path::PathBuf {
    let dir = e.root.join("plugin-src").join(name);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("plugin.toml"), manifest).unwrap();
    let helper = dir.join("bin/helper");
    std::fs::write(&helper, format!("#!/bin/sh\n{helper_body}\n")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

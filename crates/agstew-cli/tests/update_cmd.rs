//! `agstew update` (self-upgrade) and the `update` → `card` compatibility forwarding, run against
//! the real binary with a local fake release (file:// URLs), fully offline.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("agstew-upd-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(bin: &Path, home: &Path, args: &[&str], envs: &[(&str, String)]) -> Output {
    let mut c = Command::new(bin);
    c.env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("AGSTEW_NO_AUTO_SETUP", "1")
        .args(args);
    for (k, v) in envs {
        c.env(k, v);
    }
    c.output().unwrap()
}

fn text(o: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&o.stdout).to_string(),
        String::from_utf8_lossy(&o.stderr).to_string(),
    )
}

fn target() -> String {
    let arch = std::env::consts::ARCH;
    let os = if cfg!(target_os = "macos") { "apple-darwin" } else { "unknown-linux-gnu" };
    format!("{arch}-{os}")
}

/// A fake release `tag` whose binary is a script printing `agstew <version>`; returns
/// (api json url, download base url).
fn fake_release(root: &Path, tag: &str, good_checksum: bool) -> (String, String) {
    let version = tag.trim_start_matches('v');
    let pkg = format!("agstew-cli-{}", target());
    let stage = root.join("stage").join(&pkg);
    std::fs::create_dir_all(&stage).unwrap();
    let script = stage.join("agstew");
    std::fs::write(&script, format!("#!/bin/sh\necho \"agstew {version}\"\n")).unwrap();
    Command::new("chmod").arg("755").arg(&script).status().unwrap();
    let dl = root.join("dl").join(tag);
    std::fs::create_dir_all(&dl).unwrap();
    let archive = dl.join(format!("{pkg}.tar.xz"));
    assert!(Command::new("tar")
        .arg("-cJf")
        .arg(&archive)
        .arg("-C")
        .arg(root.join("stage"))
        .arg(&pkg)
        .status()
        .unwrap()
        .success());
    let sum = Command::new("shasum").args(["-a", "256"]).arg(&archive).output().unwrap();
    let mut hash = String::from_utf8_lossy(&sum.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    if !good_checksum {
        hash = "0".repeat(64);
    }
    std::fs::write(dl.join(format!("{pkg}.tar.xz.sha256")), format!("{hash}  {pkg}.tar.xz\n")).unwrap();
    let api = root.join("latest.json");
    std::fs::write(&api, format!("{{\"tag_name\":\"{tag}\"}}")).unwrap();
    (
        format!("file://{}", api.display()),
        format!("file://{}", root.join("dl").display()),
    )
}

fn copy_bin(dir: &Path) -> PathBuf {
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin = bin_dir.join("agstew");
    std::fs::copy(env!("CARGO_BIN_EXE_agstew"), &bin).unwrap();
    bin
}

#[test]
fn update_with_card_flags_is_forwarded_to_card_not_upgrade() {
    let d = tmp("compat");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_agstew"));
    let sock = d.join("s.sock").display().to_string();
    // If `update` tried to upgrade, this unreachable endpoint would make it fail loudly.
    let envs = [("AGSTEW_UPDATE_API", "file:///nonexistent/latest.json".to_string())];
    let o = run(&bin, &d, &["--socket", &sock, "group", "new", "--name", "g"], &envs);
    assert!(o.status.success(), "{:?}", text(&o));
    let o = run(&bin, &d, &["--socket", &sock, "update", "--task", "g1.t1", "--summary", "via old name"], &envs);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}\n{err}");
    assert!(err.contains("renamed to `agstew card`"), "{err}");
    assert!(!out.contains("up to date") && !err.contains("download failed"), "{out}{err}");
    let o = run(&bin, &d, &["--socket", &sock, "status", "g1.t1"], &envs);
    assert!(text(&o).0.contains("summary=\"via old name\""), "{:?}", text(&o));
    // `--flag=value` form is recognized too.
    let o = run(&bin, &d, &["--socket", &sock, "update", "--task=g1.t1", "--status=idle"], &envs);
    assert!(o.status.success() && text(&o).1.contains("agstew card"), "{:?}", text(&o));
    let _ = run(&bin, &d, &["--socket", &sock, "stop"], &envs);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn update_reports_up_to_date_and_check_changes_nothing() {
    let d = tmp("uptodate");
    let bin = copy_bin(&d);
    let (api, dl) = fake_release(&d, "v0.0.1", true);
    let envs = [("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)];
    let o = run(&bin, &d, &["update", "--no-reload"], &envs);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    assert!(out.contains("is up to date (latest release: v0.0.1)"), "{out}");

    let (api, dl) = fake_release(&tmp("check"), "v9.9.9", true);
    let o = run(&bin, &d, &["update", "--check"], &[("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)]);
    let out = text(&o).0;
    assert!(out.contains("→ 9.9.9 available"), "{out}");
    let v = run(&bin, &d, &["--version"], &[]);
    assert!(text(&v).0.contains(env!("CARGO_PKG_VERSION")), "--check must not replace the binary");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn update_installs_newer_release_and_keeps_install_on_failure() {
    // Failure first: bad checksum → error, binary untouched.
    let d = tmp("fail");
    let bin = copy_bin(&d);
    let (api, dl) = fake_release(&d, "v9.9.9", false);
    let o = run(&bin, &d, &["update", "--no-reload"], &[("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)]);
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert!(err.contains("checksum mismatch") && err.contains("not changed"), "{err}");
    let v = text(&run(&bin, &d, &["--version"], &[])).0;
    assert!(v.contains(env!("CARGO_PKG_VERSION")), "binary must be untouched: {v}");
    assert!(!bin.parent().unwrap().join(".agstew.update.tmp").exists());
    let _ = std::fs::remove_dir_all(&d);

    // Success: binary replaced by the release's.
    let d = tmp("ok");
    let bin = copy_bin(&d);
    let (api, dl) = fake_release(&d, "v9.9.9", true);
    let o = run(&bin, &d, &["update", "--no-reload"], &[("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)]);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    assert!(out.contains(&format!("agstew {} → 9.9.9 available", env!("CARGO_PKG_VERSION"))), "{out}");
    assert!(out.contains("installed agstew") && out.contains("→ 9.9.9"), "{out}");
    let v = Command::new(&bin).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&v.stdout).trim(), "agstew 9.9.9");
    let _ = std::fs::remove_dir_all(&d);
}

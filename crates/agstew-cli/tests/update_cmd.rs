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

/// A private copy of the binary (`agstew update` replaces it). `cp` writes it, not this process:
/// a write fd opened here is inherited by every child another test thread forks until that child
/// execs, and executing the copy while any process holds such an fd fails with ETXTBSY
/// ("Text file busy") on Linux. `cp` has exited, its fd closed, before the copy is run.
fn copy_bin(dir: &Path) -> PathBuf {
    let bin_dir = dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let bin = bin_dir.join("agstew");
    let st = Command::new("cp").arg(env!("CARGO_BIN_EXE_agstew")).arg(&bin).status().unwrap();
    assert!(st.success(), "cp agstew: {st}");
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
    if env!("AGSTEW_BUILD_VERSION").contains("-dev.") {
        // This test binary is a local development build (`build.rs`): said so.
        assert!(out.contains("is a local development build") && out.contains("(v0.0.1) is not newer"), "{out}");
    } else {
        assert!(out.contains("is up to date (latest release: v0.0.1)"), "{out}");
    }

    let (api, dl) = fake_release(&tmp("check"), "v9.9.9", true);
    let o = run(&bin, &d, &["update", "--check"], &[("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)]);
    let out = text(&o).0;
    assert!(out.contains("→ 9.9.9 available"), "{out}");
    let v = run(&bin, &d, &["--version"], &[]);
    assert!(text(&v).0.contains(env!("AGSTEW_BUILD_VERSION")), "--check must not replace the binary");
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
    assert!(v.contains(env!("AGSTEW_BUILD_VERSION")), "binary must be untouched: {v}");
    assert!(!bin.parent().unwrap().join(".agstew.update.tmp").exists());
    let _ = std::fs::remove_dir_all(&d);

    // Success: binary replaced by the release's.
    let d = tmp("ok");
    let bin = copy_bin(&d);
    let (api, dl) = fake_release(&d, "v9.9.9", true);
    let o = run(&bin, &d, &["update", "--no-reload"], &[("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl)]);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    assert!(out.contains(&format!("agstew {} ", env!("AGSTEW_BUILD_VERSION"))) && out.contains("→ 9.9.9 available"), "{out}");
    assert!(out.contains("installed agstew") && out.contains("→ 9.9.9"), "{out}");
    let v = Command::new(&bin).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&v.stdout).trim(), "agstew 9.9.9");
    let _ = std::fs::remove_dir_all(&d);
}

/// `--version` reports the build version (`build.rs`): the `Cargo.toml` version on a release
/// tag or without git, else `<next>-dev.<n>+g<sha>[.dirty]`.
#[test]
fn version_is_the_build_version() {
    let d = tmp("version");
    let v = text(&run(&PathBuf::from(env!("CARGO_BIN_EXE_agstew")), &d, &["--version"], &[])).0;
    let v = v.trim().strip_prefix("agstew ").unwrap_or_else(|| panic!("{v}")).to_string();
    assert_eq!(v, env!("AGSTEW_BUILD_VERSION"));
    if v != env!("CARGO_PKG_VERSION") {
        let (pre, meta) = v.split_once('+').unwrap_or_else(|| panic!("dev version without +g<sha>: {v}"));
        let (core, n) = pre.split_once("-dev.").unwrap_or_else(|| panic!("{v}"));
        assert!(n.parse::<u64>().is_ok_and(|n| n > 0), "{v}");
        assert_eq!(core.split('.').filter(|p| p.parse::<u64>().is_ok()).count(), 3, "{v}");
        let sha = meta.strip_prefix('g').unwrap().trim_end_matches(".dirty");
        assert!(sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit()), "{v}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// On a local development build (`0.1.6-dev.N+g<sha>`): the release it leads to is an
/// upgrade, the previous release is not, and the messages say it is a development build.
#[test]
fn update_on_a_dev_build_compares_as_semver() {
    let d = tmp("dev");
    let bin = copy_bin(&d);
    let dev = "0.1.6-dev.12+g32d6278".to_string();

    let (api, dl) = fake_release(&d, "v0.1.5", true);
    let envs = [("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl), ("AGSTEW_UPDATE_CURRENT", dev.clone())];
    let (out, err) = text(&run(&bin, &d, &["update", "--check"], &envs));
    assert!(out.contains("0.1.6-dev.12+g32d6278 is a local development build"), "{out}{err}");
    assert!(out.contains("(v0.1.5) is not newer") && !out.contains("available"), "{out}");

    let d2 = tmp("dev-next");
    let (api, dl) = fake_release(&d2, "v0.1.6", true);
    let envs = [("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl), ("AGSTEW_UPDATE_CURRENT", dev.clone())];
    let (out, err) = text(&run(&bin, &d, &["update", "--check"], &envs));
    assert!(out.contains("agstew 0.1.6-dev.12+g32d6278 (local development build) → 0.1.6 available"), "{out}{err}");
    // And it installs it.
    let o = run(&bin, &d, &["update", "--no-reload"], &envs);
    let (out, err) = text(&o);
    assert!(o.status.success() && out.contains("installed agstew 0.1.6-dev.12+g32d6278 → 0.1.6"), "{out}{err}");
    assert_eq!(text(&run(&bin, &d, &["--version"], &[])).0.trim(), "agstew 0.1.6");

    // A release build is told plainly.
    let (api, dl) = fake_release(&tmp("rel"), "v0.1.5", true);
    let envs = [("AGSTEW_UPDATE_API", api), ("AGSTEW_UPDATE_DOWNLOAD", dl), ("AGSTEW_UPDATE_CURRENT", "0.1.5".to_string())];
    let out = text(&run(&PathBuf::from(env!("CARGO_BIN_EXE_agstew")), &d, &["update", "--check"], &envs)).0;
    assert!(out.contains("agstew 0.1.5 is up to date (latest release: v0.1.5)") && !out.contains("development"), "{out}");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&d2);
}

/// A tiny local HTTP/1.1 server (never GitHub): `routes` maps a path to a raw response head +
/// body; every request's head is recorded so tests can check which headers were sent.
struct MockHttp {
    base: String,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl MockHttp {
    fn start(routes: Vec<(&'static str, String)>) -> Self {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push(head);
                let resp = routes
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map(|(_, r)| r.clone())
                    .unwrap_or_else(|| {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into()
                    });
                let mut s = stream;
                let _ = s.write_all(resp.as_bytes());
            }
        });
        MockHttp { base, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn http(status: &str, headers: &[String], body: &str) -> String {
    let mut r = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for h in headers {
        r.push_str(h);
        r.push_str("\r\n");
    }
    r.push_str("\r\n");
    r.push_str(body);
    r
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The 403 GitHub sends once the anonymous quota is gone.
fn rate_limited_api() -> String {
    http(
        "403 Forbidden",
        &[
            "x-ratelimit-limit: 60".into(),
            "x-ratelimit-remaining: 0".into(),
            format!("x-ratelimit-reset: {}", now_secs() + 1800),
        ],
        r#"{"message":"API rate limit exceeded for 203.0.113.7.","documentation_url":"https://docs.github.com"}"#,
    )
}

const TOKEN: &str = "ghp_TESTTOKENshouldneverleak123";

#[test]
fn rate_limited_api_falls_back_to_the_release_page_redirect() {
    let d = tmp("fallback");
    let bin = copy_bin(&d);
    let (_, dl) = fake_release(&d, "v9.9.9", true);
    let tag_url = "/Kralite/agstew/releases/tag/v9.9.9";
    let srv = MockHttp::start(vec![
        ("/api/latest", rate_limited_api()),
        (
            "/releases/latest",
            http("302 Found", &[format!("Location: {tag_url}")], ""),
        ),
    ]);
    let envs = [
        ("AGSTEW_UPDATE_API", srv.url("/api/latest")),
        ("AGSTEW_UPDATE_LATEST_URL", srv.url("/releases/latest")),
        ("AGSTEW_UPDATE_DOWNLOAD", dl),
        // Set, but this API is not api.github.com, so the token must never be sent.
        ("GH_TOKEN", TOKEN.to_string()),
        ("GITHUB_TOKEN", TOKEN.to_string()),
    ];
    let o = run(&bin, &d, &["update", "--no-reload"], &envs);
    let (out, err) = text(&o);
    assert!(o.status.success(), "{out}{err}");
    assert!(
        err.contains("API lookup failed (HTTP 403 rate limit exceeded, resets at"),
        "{err}"
    );
    assert!(
        err.contains(&format!("trying {}", srv.url("/releases/latest"))),
        "{err}"
    );
    assert!(
        out.contains("→ 9.9.9 available") && out.contains("installed agstew"),
        "{out}"
    );
    let v = Command::new(&bin).arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&v.stdout).trim(), "agstew 9.9.9");

    let reqs = srv.requests();
    let paths: Vec<_> = reqs
        .iter()
        .map(|r| r.lines().next().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        paths,
        ["GET /api/latest HTTP/1.1", "GET /releases/latest HTTP/1.1"],
        "the redirect is read, not followed"
    );
    for r in &reqs {
        assert!(
            !r.to_ascii_lowercase().contains("authorization") && !r.contains(TOKEN),
            "token leaked: {r}"
        );
    }
    assert!(!out.contains(TOKEN) && !err.contains(TOKEN));
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn rate_limit_on_both_paths_explains_the_reset_and_how_to_get_around_it() {
    let d = tmp("bothlimited");
    let bin = copy_bin(&d);
    let srv = MockHttp::start(vec![
        ("/api/latest", rate_limited_api()),
        (
            "/releases/latest",
            http(
                "429 Too Many Requests",
                &["Retry-After: 120".into()],
                "slow down",
            ),
        ),
    ]);
    let envs = [
        ("AGSTEW_UPDATE_API", srv.url("/api/latest")),
        ("AGSTEW_UPDATE_LATEST_URL", srv.url("/releases/latest")),
        ("GH_TOKEN", TOKEN.to_string()),
    ];
    let o = run(&bin, &d, &["update", "--check"], &envs);
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert!(
        err.contains("could not determine the latest agstew release"),
        "{err}"
    );
    assert!(
        err.contains("HTTP 403 rate limit exceeded, resets at") && err.contains("(in ~30 min)"),
        "{err}"
    );
    assert!(
        err.contains("HTTP 429 rate limit exceeded, retry after 120s"),
        "{err}"
    );
    assert!(
        // GH_TOKEN is set, but this API is not api.github.com, so it was withheld (and said so).
        err.contains("only sent to https://api.github.com/") && err.contains("HTTPS_PROXY"),
        "{err}"
    );
    assert!(
        !err.contains("(56)") && !err.contains(TOKEN),
        "no raw curl error, no token: {err}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn unreachable_endpoints_report_a_network_problem_not_a_rate_limit() {
    let d = tmp("offline");
    let bin = copy_bin(&d);
    // A port that was just free: connections are refused (curl 7). A test running in parallel can
    // get the same port and reset the connection (curl 56), still a network error.
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let envs = [
        ("AGSTEW_UPDATE_API", format!("{dead}/api/latest")),
        (
            "AGSTEW_UPDATE_LATEST_URL",
            format!("{dead}/releases/latest"),
        ),
    ];
    let o = run(&bin, &d, &["update", "--check"], &envs);
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert_eq!(
        err.matches("): network error: curl: (").count(),
        2,
        "{err}"
    );
    assert!(
        err.contains("could not be reached") && err.contains("proxy"),
        "{err}"
    );
    assert!(!err.contains("rate limit"), "{err}");
    let _ = std::fs::remove_dir_all(&d);
}

/// A `curl` first on `PATH` that behaves like macOS 27's `/usr/bin/curl` 8.14 with `--retry`
/// on a failed connect: `curl: (7) …` on stderr, `%{http_code}` 000, no output file, but exit 0.
/// `file://` requests go to the real curl. Returns the `PATH` to use.
fn fake_curl_exiting_0_on_failure(dir: &Path) -> String {
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("curl");
    std::fs::write(
        &script,
        r#"#!/bin/sh
w=0
for a in "$@"; do
  case "$a" in
    http://*|https://*) url="$a" ;;
    -w) w=1 ;;
  esac
done
if [ -z "$url" ]; then exec /usr/bin/curl "$@"; fi
echo "curl: (7) Failed to connect to 127.0.0.1 port 1 after 0 ms: Could not connect to server" >&2
if [ "$w" = 1 ]; then printf '000\n\n%s' "$url"; fi
exit 0
"#,
    )
    .unwrap();
    Command::new("chmod").arg("755").arg(&script).status().unwrap();
    format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display())
}

#[test]
fn curl_exiting_0_after_a_failed_connect_is_a_network_error() {
    let d = tmp("curl0");
    let bin = copy_bin(&d);
    let path = fake_curl_exiting_0_on_failure(&d);
    // Release lookup: both endpoints "refused", curl exits 0 with http_code 000.
    let envs = [
        ("PATH", path.clone()),
        ("AGSTEW_UPDATE_API", "http://127.0.0.1:1/api/latest".to_string()),
        ("AGSTEW_UPDATE_LATEST_URL", "http://127.0.0.1:1/releases/latest".to_string()),
    ];
    let o = run(&bin, &d, &["update", "--check"], &envs);
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert_eq!(err.matches("): network error: curl: (7)").count(), 2, "{err}");
    assert!(err.contains("could not be reached") && err.contains("proxy"), "{err}");
    assert!(
        !err.contains("HTTP 200") && !err.contains("could not parse") && !err.contains("rate limit"),
        "{err}"
    );

    // Download: the lookup works (file://), the archive download "fails" with exit 0 and no file.
    let (api, _) = fake_release(&d, "v9.9.9", true);
    let envs = [
        ("PATH", path),
        ("AGSTEW_UPDATE_API", api),
        ("AGSTEW_UPDATE_DOWNLOAD", "http://127.0.0.1:1/dl".to_string()),
    ];
    let o = run(&bin, &d, &["update", "--no-reload"], &envs);
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert!(
        err.contains("download failed: http://127.0.0.1:1/dl/v9.9.9/") && err.contains("curl: (7)"),
        "{err}"
    );
    assert!(!err.contains("checksum"), "{err}");
    let v = text(&run(&bin, &d, &["--version"], &[])).0;
    assert!(v.contains(env!("AGSTEW_BUILD_VERSION")), "binary must be untouched: {v}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn overridden_api_does_not_fall_back_unless_a_release_page_is_given() {
    let d = tmp("nofallback");
    let bin = copy_bin(&d);
    let srv = MockHttp::start(vec![("/api/latest", rate_limited_api())]);
    let o = run(
        &bin,
        &d,
        &["update", "--check"],
        &[("AGSTEW_UPDATE_API", srv.url("/api/latest"))],
    );
    let (out, err) = text(&o);
    assert!(!o.status.success(), "{out}{err}");
    assert!(
        err.contains("HTTP 403 rate limit exceeded")
            && err.contains("set AGSTEW_UPDATE_LATEST_URL"),
        "{err}"
    );
    assert_eq!(
        srv.requests().len(),
        1,
        "only the overridden API is queried: {:?}",
        srv.requests()
    );

    // A release page that does not redirect to a tag is reported as such.
    let srv = MockHttp::start(vec![
        (
            "/api/latest",
            http("500 Internal Server Error", &[], "{\"message\":\"boom\"}"),
        ),
        (
            "/releases/latest",
            http("200 OK", &[], "<html>no tag here</html>"),
        ),
    ]);
    let envs = [
        ("AGSTEW_UPDATE_API", srv.url("/api/latest")),
        ("AGSTEW_UPDATE_LATEST_URL", srv.url("/releases/latest")),
    ];
    let o = run(&bin, &d, &["update", "--check"], &envs);
    let err = text(&o).1;
    assert!(!o.status.success(), "{err}");
    assert!(
        err.contains("HTTP 500: boom")
            && err.contains("did not redirect to a /releases/tag/<tag> URL"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// Regression for the "Text file busy" flake: tests run as threads of one process, and a child
/// forked by one thread holds every fd the process had open until it execs. Here children stay
/// between fork and exec for 100 ms each, so a write fd left open by `copy_bin` while one of them
/// forked would still be held when the copy is executed: ETXTBSY on Linux, every time.
#[test]
fn copied_binary_runs_while_other_threads_fork() {
    use std::os::unix::process::CommandExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let d = tmp("forking");
    let stop = Arc::new(AtomicBool::new(false));
    let forkers: Vec<_> = (0..4)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut c = Command::new("/bin/true");
                    // SAFETY: only sleeps, which is async-signal-safe, before exec.
                    unsafe {
                        c.pre_exec(|| {
                            std::thread::sleep(Duration::from_millis(100));
                            Ok(())
                        });
                    }
                    let _ = c.status();
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(50));
    let mut results = Vec::new();
    for i in 0..6 {
        let home = d.join(format!("h{i}"));
        let bin = copy_bin(&home);
        results.push(Command::new(&bin).arg("-V").output().map(|o| o.status.success()));
    }
    stop.store(true, Ordering::Relaxed);
    for f in forkers {
        f.join().unwrap();
    }
    for (i, r) in results.iter().enumerate() {
        assert!(matches!(r, Ok(true)), "copy {i} did not run: {r:?}");
    }
    let _ = std::fs::remove_dir_all(&d);
}

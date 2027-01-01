//! Hermetic per-test `agstew` environment.
//!
//! Every [`E2e`] gets its own temp root with an isolated `$HOME` (so the default runtime dir
//! `~/.agstew`, socket, shims, logs, agent keybinding configs and `~/.gemini` hooks are all
//! private), a scrubbed process environment (no leaked `AGSTEW_*` from a developer running the
//! suite inside an agstew pane), fake agent binaries on `PATH`, and its own background daemon.
//! On panic, `Drop` dumps daemon state, every task's terminal tail and the daemon log, and keeps
//! the directory for post-mortem inspection.

use super::fake_agent;
use agstew_proto::{MailboxMessage, TaskInfo, WorkGroupInfo};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const AGSTEW: &str = env!("CARGO_BIN_EXE_agstew");
pub const TIMEOUT: Duration = Duration::from_secs(25);

/// Built-in agents plus the declarative custom adapter every environment registers.
pub const BUILTIN_AGENTS: [&str; 4] = ["claude", "agy", "codex", "opencode"];
pub const CUSTOM_AGENT: &str = "mybot";

/// Per-agent submit-key profile written into the isolated `$HOME`:
/// `(agent, config file relative to $HOME, file content, key spec agstew should detect, expected PTY bytes as hex)`.
/// The expected bytes are hard-coded here (not computed with agstew's encoder) so the suite
/// independently verifies config discovery + key encoding end to end.
pub const SUBMIT_PROFILE: &[(&str, &str, &str, &str, &str)] = &[
    (
        "claude",
        ".claude/keybindings.json",
        r#"{"bindings":[{"context":"Chat","bindings":{"enter":"chat:newline","cmd+enter":"chat:submit"}}]}"#,
        "cmd+enter",
        "1b5b31333b3975",
    ),
    (
        "codex",
        ".codex/config.toml",
        "[tui.keymap.composer]\nsubmit = \"ctrl-enter\"\n",
        "ctrl-enter",
        "1b5b31333b3575",
    ),
    (
        "agy",
        ".gemini/antigravity-cli/keybindings.json",
        // What a user who moved submit off Enter has in the real file: agy's submit action is
        // `cli.enter`, and Enter itself only inserts a newline.
        r#"{"cli.enter":["alt+enter"],"prompt.insert_newline":["enter","shift+enter","ctrl+j"]}"#,
        "alt+enter",
        "1b5b31333b3375",
    ),
    (
        "opencode",
        ".config/opencode/tui.json",
        r#"{"keybinds":{"input_submit":"ctrl+x ctrl+s"}}"#,
        "ctrl+x ctrl+s",
        "1813",
    ),
];

static SEQ: AtomicU64 = AtomicU64::new(0);

pub struct Builder {
    name: String,
    submit_profile: bool,
    extra_env: Vec<(String, String)>,
    git_repo: bool,
}

impl Builder {
    /// Skip writing per-agent keybinding configs (all agents then submit with plain Enter).
    pub fn default_keys(mut self) -> Self {
        self.submit_profile = false;
        self
    }

    pub fn env(mut self, k: &str, v: &str) -> Self {
        self.extra_env.push((k.to_string(), v.to_string()));
        self
    }

    /// Initialize the project dir as a git repo with one commit (for worktree tests).
    pub fn git_repo(mut self) -> Self {
        self.git_repo = true;
        self
    }

    pub fn build(self) -> E2e {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let raw = PathBuf::from("/tmp").join(format!("agstew-e2e-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).unwrap();
        let root = raw.canonicalize().unwrap();
        let home = root.join("home");
        let project = root.join("project");
        let bin_dir = root.join("bin");
        let record_dir = root.join("records");
        for d in [&home, &project, &bin_dir, &record_dir] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Fake agent executables under their real names; they re-exec this test binary.
        let exe = std::env::current_exe().unwrap();
        for agent in BUILTIN_AGENTS.iter().chain([&CUSTOM_AGENT]) {
            write_executable(
                &bin_dir.join(agent),
                &format!(
                    "#!/bin/sh\nexec \"{}\" {} {agent} \"$@\"\n",
                    exe.display(),
                    fake_agent::FLAG
                ),
            );
        }

        // Declarative custom agent registered through `~/.agstew/agents/<id>.json`.
        let agents_dir = home.join(".agstew/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join(format!("{CUSTOM_AGENT}.json")),
            r#"{"id":"mybot","display_name":"Custom Bot CLI","binary":"mybot","aliases":["mb"],
                "system_prompt_flag":"--sys-ctx","prompt_flag":"--prompt","passthrough_subcommands":["auth"],
                "session_id_env":"MYBOT_SESSION","resume_args":["--resume-session","{session_id}"]}"#,
        )
        .unwrap();

        let agstew_dir = Path::new(AGSTEW).parent().unwrap();
        let mut envs: Vec<(String, String)> = vec![
            ("HOME".into(), home.display().to_string()),
            (
                "PATH".into(),
                format!(
                    "{}:{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    bin_dir.display(),
                    agstew_dir.display()
                ),
            ),
            ("SHELL".into(), "/bin/sh".into()),
            ("TERM".into(), "xterm-256color".into()),
            ("LANG".into(), "en_US.UTF-8".into()),
            ("USER".into(), "agstew-e2e".into()),
            ("TMPDIR".into(), std::env::temp_dir().display().to_string()),
            ("AGSTEW_E2E_RECORD_DIR".into(), record_dir.display().to_string()),
            // Keep ~/.gemini hooks under each test's control (no first-launch auto setup).
            ("AGSTEW_NO_AUTO_SETUP".into(), "1".into()),
            // Fake agents run sent text as commands; keep it verbatim (no report reminder).
            ("AGSTEW_NO_REPORT_REMINDER".into(), "1".into()),
        ];
        if self.submit_profile {
            for (agent, rel, content, _, hex) in SUBMIT_PROFILE {
                let p = home.join(rel);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, content).unwrap();
                envs.push((
                    format!("AGSTEW_E2E_SUBMIT_HEX_{}", agent.to_ascii_uppercase()),
                    (*hex).to_string(),
                ));
            }
        }
        envs.extend(self.extra_env);

        let env = E2e {
            name: self.name,
            root,
            home: home.clone(),
            project,
            record_dir,
            envs,
            sock: home.join(".agstew/agstew.sock"),
        };
        if self.git_repo {
            for args in [
                vec!["init", "-q", "-b", "main"],
                vec!["config", "user.email", "e2e@agstew.local"],
                vec!["config", "user.name", "agstew-e2e"],
            ] {
                env.git(&args);
            }
            std::fs::write(env.project.join("README.md"), "e2e\n").unwrap();
            env.git(&["add", "."]);
            env.git(&["commit", "-q", "-m", "init"]);
        }
        env
    }
}

/// Write an executable script through a child `sh`, never through a write fd of this process:
/// such an fd is inherited by every child another test thread forks until that child execs, and
/// executing the script while any process holds it fails with ETXTBSY ("Text file busy") on
/// Linux. The child has exited, its fd closed, before anything runs the script.
fn write_executable(path: &Path, body: &str) {
    use std::io::Write;
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
    let st = child.wait().unwrap();
    assert!(st.success(), "write {}: {st}", path.display());
}

pub struct E2e {
    pub name: String,
    pub root: PathBuf,
    pub home: PathBuf,
    /// Default WorkGroup root directory.
    pub project: PathBuf,
    pub record_dir: PathBuf,
    /// Default socket path (`$HOME/.agstew/agstew.sock`, i.e. no `--socket` needed).
    pub sock: PathBuf,
    envs: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    fn from(o: Output) -> Self {
        Self {
            code: o.status.code(),
            stdout: String::from_utf8_lossy(&o.stdout).to_string(),
            stderr: String::from_utf8_lossy(&o.stderr).to_string(),
        }
    }
}

/// Identity a CLI call runs under, mimicking the `AGSTEW_*` variables injected into a pane.
#[derive(Clone, Copy)]
pub struct As<'a> {
    pub group: &'a str,
    pub task: &'a str,
    pub parent: Option<&'a str>,
}

impl E2e {
    pub fn builder(name: &str) -> Builder {
        Builder {
            name: name.to_string(),
            submit_profile: true,
            extra_env: Vec::new(),
            git_repo: false,
        }
    }

    pub fn new(name: &str) -> Self {
        Self::builder(name).build()
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.home.join(".agstew")
    }

    pub fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.project)
            .env("HOME", &self.home)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    /// `agstew` command with the hermetic environment applied (cwd = project dir).
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(AGSTEW);
        c.env_clear().current_dir(&self.project).stdin(Stdio::null());
        for (k, v) in &self.envs {
            c.env(k, v);
        }
        c
    }

    fn cmd_as(&self, who: Option<As<'_>>) -> Command {
        let mut c = self.cmd();
        if let Some(w) = who {
            c.env("AGSTEW_GROUP_ID", w.group).env("AGSTEW_TASK_ID", w.task);
            if let Some(p) = w.parent {
                c.env("AGSTEW_PARENT_ID", p);
            }
        }
        c
    }

    pub fn run(&self, args: &[&str]) -> Out {
        self.run_as(None, args)
    }

    pub fn run_as(&self, who: Option<As<'_>>, args: &[&str]) -> Out {
        Out::from(self.cmd_as(who).args(args).output().expect("spawn agstew"))
    }

    /// Run `agstew <args>` and require exit 0; returns stdout.
    pub fn ok(&self, args: &[&str]) -> String {
        self.ok_as(None, args)
    }

    pub fn ok_as(&self, who: Option<As<'_>>, args: &[&str]) -> String {
        let out = self.run_as(who, args);
        assert_eq!(
            out.code,
            Some(0),
            "`agstew {}` failed\nstdout: {}\nstderr: {}",
            args.join(" "),
            out.stdout,
            out.stderr
        );
        out.stdout
    }

    /// Run `agstew <args>` and require a non-zero exit; returns stdout+stderr.
    pub fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_ne!(out.code, Some(0), "`agstew {}` unexpectedly succeeded: {}", args.join(" "), out.stdout);
        format!("{}{}", out.stdout, out.stderr)
    }

    /// Start a long-running `agstew` command (e.g. `watch`, `wait`) and stream its stdout lines.
    pub fn spawn_bg(&self, who: Option<As<'_>>, args: &[&str]) -> Bg {
        let mut child = self
            .cmd_as(who)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn background agstew");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let stdout = child.stdout.take().unwrap();
        let sink = Arc::clone(&lines);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        Bg {
            child,
            lines,
            desc: args.join(" "),
        }
    }

    /// Create a WorkGroup; returns `(group_id, steward_id)`.
    pub fn group_new(&self, name: &str, agent: Option<&str>, cmd: &[&str]) -> (String, String) {
        let mut args = vec!["group", "new", "--name", name, "--json"];
        let dir = self.project.display().to_string();
        args.extend(["--dir", dir.as_str()]);
        if let Some(a) = agent {
            args.extend(["--agent", a]);
        }
        if !cmd.is_empty() {
            args.push("--");
            args.extend(cmd);
        }
        let g: WorkGroupInfo = serde_json::from_str(&self.ok(&args)).expect("group json");
        (g.id, g.steward_id)
    }

    /// `agstew spawn ... --json` under an identity; returns the spawned task.
    pub fn spawn(&self, who: Option<As<'_>>, args: &[&str]) -> TaskInfo {
        let mut full = vec!["spawn", "--json"];
        full.extend(args);
        serde_json::from_str(&self.ok_as(who, &full)).expect("spawn json")
    }

    pub fn state(&self) -> Vec<WorkGroupInfo> {
        serde_json::from_str(&self.ok(&["status", "--json"])).expect("status json")
    }

    pub fn group(&self, gid: &str) -> WorkGroupInfo {
        self.state()
            .into_iter()
            .find(|g| g.id == gid)
            .unwrap_or_else(|| panic!("group {gid} not found"))
    }

    /// One raw RPC to the daemon (what a TUI sends). Call from sync code only.
    pub fn rpc(&self, req: agstew_proto::RpcRequest) -> agstew_proto::RpcResponse {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut c = agstew_server::UdsClient::connect(&self.sock).await.unwrap();
            c.request(&req).await.unwrap()
        })
    }

    /// Notifications of `gid` (open ones unless `include_handled`), via `agstew notify list --json`.
    pub fn notifications(&self, gid: &str, include_handled: bool) -> Vec<agstew_proto::Notification> {
        let mut args = vec!["notify", "list", "-g", gid, "--json"];
        if include_handled {
            args.push("--handled");
        }
        serde_json::from_str(&self.ok(&args)).expect("notify list --json")
    }

    /// How long a `blocked` question may go unanswered before it becomes a decision.
    pub fn set_blocked_escalation(&self, ms: u64) {
        let resp = self.rpc(agstew_proto::RpcRequest::UpdateSettings {
            idle_threshold_ms: None,
            group_id: None,
            preferred_card_rows: None,
            theme: None,
            pin_new_tasks: None,
            blocked_escalation_ms: Some(ms),
            notifications_enabled: None,
            save_screen_history: None,
            delegation_reminder: None,
            steward_picks_model: None,
            auto_approve: None,
        });
        assert!(matches!(resp, agstew_proto::RpcResponse::Settings { .. }), "{resp:?}");
    }

    pub fn task(&self, tid: &str) -> TaskInfo {
        serde_json::from_str(&self.ok(&["status", tid, "--json"])).expect("task json")
    }

    /// Unread messages of a task without marking them read.
    pub fn peek(&self, tid: &str) -> Vec<MailboxMessage> {
        serde_json::from_str(&self.ok(&["inbox", "--task", tid, "--peek", "--json"])).expect("inbox json")
    }

    pub fn logs(&self, tid: &str) -> String {
        self.ok(&["logs", tid, "--tail", "500"])
    }

    /// Poll a task's ANSI-stripped terminal log until it contains `needle`.
    pub fn wait_log(&self, tid: &str, needle: &str) -> String {
        let mut last = String::new();
        let ok = poll(TIMEOUT, || {
            let out = self.run(&["logs", tid, "--tail", "500"]);
            last = out.stdout;
            last.contains(needle)
        });
        assert!(ok, "[{}] timed out waiting for {needle:?} in logs of {tid}:\n{last}", self.name);
        last
    }


    pub fn wait_until(&self, what: &str, mut cond: impl FnMut() -> bool) {
        assert!(poll(TIMEOUT, &mut cond), "[{}] timed out waiting until {what}", self.name);
    }

    pub fn wait_task(&self, tid: &str, what: &str, mut cond: impl FnMut(&TaskInfo) -> bool) -> TaskInfo {
        let mut last = None;
        let ok = poll(TIMEOUT, || {
            let t = self.task(tid);
            let hit = cond(&t);
            last = Some(t);
            hit
        });
        assert!(ok, "[{}] timed out waiting for {tid}: {what}; last = {last:#?}", self.name);
        last.unwrap()
    }

    /// Recorded launches of a (fake) agent binary, oldest first.
    pub fn invocations(&self, agent: &str) -> Vec<serde_json::Value> {
        let mut recs: Vec<(std::time::SystemTime, serde_json::Value)> = std::fs::read_dir(&self.record_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|e| {
                let raw = std::fs::read_to_string(e.path()).ok()?;
                let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
                if v["agent"] != agent {
                    return None;
                }
                Some((e.metadata().ok()?.modified().ok()?, v))
            })
            .collect();
        recs.sort_by_key(|(t, _)| *t);
        recs.into_iter().map(|(_, v)| v).collect()
    }

    pub fn invocation_for(&self, agent: &str, task: &str) -> serde_json::Value {
        let mut found = None;
        self.wait_until(&format!("{agent} launched in {task}"), || {
            found = self
                .invocations(agent)
                .into_iter()
                .find(|v| v["task_id"] == task);
            found.is_some()
        });
        found.unwrap()
    }

    /// Write a helper script (e.g. an agent `@on-wake` handler) and return its path.
    pub fn script(&self, name: &str, body: &str) -> String {
        let dir = self.root.join("scripts");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        write_executable(&p, &format!("#!/bin/sh\n{body}\n"));
        p.display().to_string()
    }

    /// Send a message to an interactive (fake) agent with its auto-detected submit key.
    pub fn send(&self, tid: &str, text: &str) {
        self.ok(&["send", tid, text]);
    }

    fn dump_diagnostics(&self) {
        eprintln!("\n======== agstew e2e diagnostics [{}] root={} ========", self.name, self.root.display());
        let st = self.run(&["status"]);
        eprintln!("---- agstew status ----\n{}{}", st.stdout, st.stderr);
        if let Ok(groups) = serde_json::from_str::<Vec<WorkGroupInfo>>(&self.run(&["status", "--json"]).stdout) {
            for t in groups.iter().flat_map(|g| g.tasks.iter()) {
                let peek = self.run(&["inbox", "--task", &t.id, "--peek"]);
                eprintln!("---- inbox {} (peek) ----\n{}", t.id, peek.stdout);
                let logs = self.run(&["logs", &t.id, "--tail", "60"]);
                eprintln!("---- logs {} ({}) ----\n{}", t.id, t.title, logs.stdout);
            }
        }
        let d = self.run(&["logs", "--daemon", "-n", "40"]);
        eprintln!("---- daemon log ----\n{}", d.stdout);
        eprintln!("======== kept {} for inspection ========\n", self.root.display());
    }
}

impl Drop for E2e {
    fn drop(&mut self) {
        let panicking = std::thread::panicking();
        if panicking {
            self.dump_diagnostics();
        }
        let _ = self.cmd().arg("stop").stdout(Stdio::null()).stderr(Stdio::null()).status();
        if !panicking {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Background `agstew` process with captured stdout lines.
pub struct Bg {
    child: Child,
    lines: Arc<Mutex<Vec<String>>>,
    desc: String,
}

impl Bg {
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Wait until some stdout line contains `needle`; returns that line.
    pub fn wait_line(&self, needle: &str) -> String {
        let mut hit = None;
        let ok = poll(TIMEOUT, || {
            hit = self.lines().into_iter().find(|l| l.contains(needle));
            hit.is_some()
        });
        assert!(ok, "`agstew {}` never printed {needle:?}; got {:#?}", self.desc, self.lines());
        hit.unwrap()
    }

    /// Wait for the process to exit; returns its exit code.
    pub fn wait_exit(&mut self) -> Option<i32> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                std::thread::sleep(Duration::from_millis(50)); // let the reader drain
                return st.code();
            }
            assert!(Instant::now() < deadline, "`agstew {}` did not exit; output {:#?}", self.desc, self.lines());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Assert the process is still running after `dur`.
    pub fn assert_running_for(&mut self, dur: Duration) {
        std::thread::sleep(dur);
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "`agstew {}` exited unexpectedly; output {:#?}",
            self.desc,
            self.lines()
        );
    }
}

impl Drop for Bg {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn poll(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

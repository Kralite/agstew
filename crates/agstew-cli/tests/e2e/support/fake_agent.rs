//! Scripted stand-in for the real `claude` / `agy` / `codex` / `opencode` (and custom) CLI agents.
//!
//! The e2e test binary re-executes itself as a fake agent (`<test-exe> --agstew-fake-agent <id> ...`)
//! through small wrapper scripts placed on `PATH` under the real binary names. It reproduces the
//! *observable contract* each agent has with `agstew`, without any LLM:
//!
//! * **Launch contract** – every invocation (argv + relevant env such as `OPENCODE_CONFIG_CONTENT`)
//!   is recorded as JSON under `$AGSTEW_E2E_RECORD_DIR`, so tests can verify direct-launch and
//!   in-pane-shim context injection.
//! * **Interactive composer** – stdin is switched to non-canonical mode and bytes are buffered like
//!   a chat composer. A message is submitted *only* when the agent's configured submit key bytes
//!   arrive (`$AGSTEW_E2E_SUBMIT_HEX_<AGENT>`, default `\r`); a bare `\r` that is not the submit
//!   key is a composer newline. This proves `agstew send` / `reply` picked the right key.
//! * **Agent "brain"** – a submitted message (or the initial `--prompt`) is a *turn*: each line
//!   (lines may also be joined with ` ;; ` so a whole turn fits in one `--prompt` argument) is
//!   either a shell command run as a tool call (stdout lands in the PTY) or an `@directive`:
//!   - `@monitor <cmd>`    Claude Code `Monitor`: background stream, every stdout line wakes the agent.
//!   - `@background <cmd>` Antigravity Background Task: wakes once when `<cmd>` exits (Reactive Wakeup).
//!   - `@block <cmd>`      blocking tool call (codex / opencode `agstew wait --any`): its stdout is
//!     handled as a wakeup *within the current turn*.
//!   - `@on-wake <cmd>`    what the agent "thinks" on wakeup: `<cmd>` runs with `$AGSTEW_E2E_EVENT`;
//!     its stdout lines beginning with `@` are executed as directives (e.g. re-arm).
//!   - `@altscreen <text>` / `@mainscreen` enter/leave alternate screen + mouse reporting
//!     (`<text>` is drawn as `>> <text>` so it is distinguishable from the SUBMIT echo).
//!   - `@spam <n>`         print n numbered lines (scrollback tests).
//!   - `@print <text>`, `@sleep <ms>`, `@exit <code>`.
//! * **`codex queue`** – `codex queue --thread <id> --message <text>` (codex-cli >= 0.177) as a
//!   separate process: each call is appended to `$AGSTEW_E2E_RECORD_DIR/codex-queue.jsonl` (argv,
//!   shim guard) and, when accepted, dropped into `codex-queue/<thread>/`, where the running fake
//!   codex with that thread id picks it up as a new turn (`WAKE via=queue: <message>`), like the
//!   real one starting a turn for a queued message. `$AGSTEW_E2E_CODEX_QUEUE` picks the installed
//!   codex: unset = an older codex without the subcommand (`queue --help` prints the main help),
//!   `ok` = queue works, `fail` = `queue --help` works but every queue call exits 1.
//!
//! Every observable step prints a `[fake:<id>] ...` marker which tests read via `agstew logs`.

use std::io::{IsTerminal, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

pub const FLAG: &str = "--agstew-fake-agent";

enum Ev {
    Input(Vec<u8>),
    Eof,
    Wake { via: &'static str, payload: String },
    MonitorClosed(i32),
}

struct Agent {
    id: String,
    submit: Vec<u8>,
    buffer: Vec<u8>,
    turn: usize,
    on_wake: Option<String>,
    exit_code: Option<i32>,
    children: Vec<u32>,
    tx: Sender<Ev>,
    tty: bool,
}

const VALUE_FLAGS: &[&str] = &[
    "--append-system-prompt",
    "--settings",
    "--add-dir",
    "-c",
    "-m",
    "--model",
    "--effort",
    "--variant",
    "--prompt",
    "--prompt-interactive",
    "--system-prompt",
    "--sys-ctx",
    "--session-id",
    "--resume",
    "--conversation",
    "--resume-session",
];

/// Each agent's way of naming the session it resumes, and the variable through which it tells
/// the commands it runs its session id (the real agents' contract; `opencode` has none).
fn session_contract(agent: &str, args: &[String]) -> Option<(&'static str, Option<String>)> {
    let after = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
    match agent {
        "claude" => Some(("CLAUDE_CODE_SESSION_ID", after("--resume").or_else(|| after("--session-id")))),
        "codex" => Some(("CODEX_THREAD_ID", after("resume"))),
        "agy" => Some(("ANTIGRAVITY_CONVERSATION_ID", after("--conversation"))),
        "mybot" => Some(("MYBOT_SESSION", after("--resume-session"))),
        _ => None,
    }
}
const PASSTHROUGH: &[&str] = &["--help", "-h", "--version", "-V", "mcp", "auth", "login", "logout", "models", "config"];

fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn record_invocation(agent: &str, args: &[String]) {
    let Ok(dir) = std::env::var("AGSTEW_E2E_RECORD_DIR") else {
        return;
    };
    let env = |k: &str| std::env::var(k).ok();
    let rec = serde_json::json!({
        "agent": agent,
        "args": args,
        "task_id": env("AGSTEW_TASK_ID"),
        "parent_id": env("AGSTEW_PARENT_ID"),
        "group_id": env("AGSTEW_GROUP_ID"),
        "role": env("AGSTEW_ROLE"),
        "opencode_config": env("OPENCODE_CONFIG_CONTENT"),
        "shim_guard": env(&format!("AGSTEW_SHIM_INJECTED_{}", agent.to_ascii_uppercase())),
        "cwd": std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string()),
    });
    let name = format!(
        "{}-{}-{}.json",
        env("AGSTEW_TASK_ID").unwrap_or_else(|| "notask".into()),
        agent,
        std::process::id()
    );
    let _ = std::fs::write(std::path::Path::new(&dir).join(name), rec.to_string());
}

/// Extract the initial user prompt from the agent's argv the way the real CLI would see it.
fn initial_prompt(args: &[String]) -> Option<String> {
    let mut i = 0;
    let mut positional = None;
    while i < args.len() {
        let a = args[i].as_str();
        if VALUE_FLAGS.contains(&a) {
            if matches!(a, "--prompt" | "--prompt-interactive") {
                if let Some(v) = args.get(i + 1) {
                    // `agy` without the SessionStart hook gets "<guide>\n\nTask:\n<prompt>".
                    let p = v.rsplit_once("\n\nTask:\n").map(|(_, t)| t).unwrap_or(v);
                    return Some(p.to_string());
                }
            }
            i += 2;
            continue;
        }
        if a == "resume" && positional.is_none() {
            // `codex resume <id>`: a subcommand, not the prompt.
            i += 2;
            continue;
        }
        if positional.is_none() && !a.starts_with('-') {
            positional = Some(a.to_string());
        }
        i += 1;
    }
    positional
}

/// `codex queue ...` (see the module docs).
fn codex_queue(args: &[String]) -> i32 {
    let mode = std::env::var("AGSTEW_E2E_CODEX_QUEUE").unwrap_or_default();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        if mode.is_empty() {
            // An older codex takes `queue` for a prompt and prints its main help.
            println!("Usage: codex [OPTIONS] [PROMPT]");
        } else {
            println!("Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>");
        }
        return 0;
    }
    let after = |flag: &str| args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
    let (thread, message) = (after("--thread").unwrap_or_default(), after("--message").unwrap_or_default());
    let Ok(dir) = std::env::var("AGSTEW_E2E_RECORD_DIR") else {
        return 2;
    };
    let rec = serde_json::json!({
        "args": args,
        "thread": thread,
        "message": message,
        "mode": mode,
        "shim_guard": std::env::var("AGSTEW_SHIM_INJECTED_CODEX").ok(),
        "task_id": std::env::var("AGSTEW_TASK_ID").ok(),
    });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::path::Path::new(&dir).join("codex-queue.jsonl"))
    {
        let _ = writeln!(f, "{rec}");
    }
    match mode.as_str() {
        "ok" => {
            let qdir = std::path::Path::new(&dir).join("codex-queue").join(&thread);
            let _ = std::fs::create_dir_all(&qdir);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp = qdir.join(format!(".{nanos}.tmp"));
            let _ = std::fs::write(&tmp, &message);
            let _ = std::fs::rename(&tmp, qdir.join(format!("{nanos:024}.msg")));
            println!("queued");
            0
        }
        "fail" => {
            eprintln!("Error: fake codex queue failure");
            1
        }
        _ => 2,
    }
}

pub fn run(agent: &str, args: &[String]) -> i32 {
    if agent == "codex" && args.first().map(String::as_str) == Some("queue") {
        return codex_queue(args);
    }
    record_invocation(agent, args);
    let tag = format!("[fake:{agent}]");
    // Like the real agent: the commands it runs (tool calls) see its session id.
    let session = session_contract(agent, args).map(|(var, resumed)| {
        let id = resumed.unwrap_or_else(|| format!("fake-{agent}-{}", std::process::id()));
        std::env::set_var(var, &id);
        id
    });

    if args.first().is_some_and(|a| PASSTHROUGH.contains(&a.as_str()))
        || args.iter().any(|a| matches!(a.as_str(), "--help" | "-h" | "--version" | "-V"))
    {
        println!("{tag} PASSTHROUGH {}", args.join(" "));
        return 0;
    }

    let submit = std::env::var(format!("AGSTEW_E2E_SUBMIT_HEX_{}", agent.to_ascii_uppercase()))
        .ok()
        .and_then(|h| parse_hex(&h))
        .unwrap_or_else(|| b"\r".to_vec());

    let tty = std::io::stdin().is_terminal();
    if tty {
        // Raw-ish composer: byte-at-a-time, no echo, keep `\r` distinct from `\n`, let ^S/^V through.
        let _ = Command::new("stty")
            .args(["-icanon", "-echo", "-icrnl", "-ixon", "-iexten", "min", "1", "time", "0"])
            .stdin(Stdio::inherit())
            .status();
    }

    let (tx, rx) = channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 512];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(Ev::Eof);
                        break;
                    }
                    Ok(n) => {
                        if tx.send(Ev::Input(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }

    let mut me = Agent {
        id: agent.to_string(),
        submit,
        buffer: Vec::new(),
        turn: 0,
        on_wake: None,
        exit_code: None,
        children: Vec::new(),
        tx,
        tty,
    };
    if let Some(id) = &session {
        me.say(&format!("SESSION {id}"));
        if agent == "codex" {
            watch_codex_queue(id, me.tx.clone());
        }
    }
    me.say(&format!(
        "READY task={} role={} parent={}",
        std::env::var("AGSTEW_TASK_ID").unwrap_or_default(),
        std::env::var("AGSTEW_ROLE").unwrap_or_default(),
        std::env::var("AGSTEW_PARENT_ID").unwrap_or_default(),
    ));

    if let Some(p) = initial_prompt(args) {
        me.run_turn(&p);
    }
    me.event_loop(rx)
}

/// Messages `codex queue` left for thread `id` become wakeups (new turns), oldest first.
fn watch_codex_queue(id: &str, tx: Sender<Ev>) {
    let Ok(dir) = std::env::var("AGSTEW_E2E_RECORD_DIR") else {
        return;
    };
    let qdir = std::path::Path::new(&dir).join("codex-queue").join(id);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        let Ok(rd) = std::fs::read_dir(&qdir) else {
            continue;
        };
        let mut files: Vec<_> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "msg"))
            .collect();
        files.sort();
        for f in files {
            let payload = std::fs::read_to_string(&f).unwrap_or_default();
            let _ = std::fs::remove_file(&f);
            if tx.send(Ev::Wake { via: "queue", payload }).is_err() {
                return;
            }
        }
    });
}

impl Agent {
    fn say(&self, msg: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "[fake:{}] {msg}", self.id);
        let _ = out.flush();
    }

    fn finish(&mut self, code: i32) -> ! {
        for pid in self.children.drain(..) {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
        self.say(&format!("EXIT code={code}"));
        if self.tty {
            let _ = Command::new("stty").arg("sane").stdin(Stdio::inherit()).status();
        }
        std::process::exit(code);
    }

    fn event_loop(&mut self, rx: Receiver<Ev>) -> i32 {
        if let Some(code) = self.exit_code {
            self.finish(code);
        }
        while let Ok(ev) = rx.recv() {
            match ev {
                Ev::Input(bytes) => self.on_input(&bytes),
                Ev::Eof => self.finish(0),
                Ev::Wake { via, payload } => self.on_wake(via, &payload),
                Ev::MonitorClosed(code) => self.say(&format!("MONITOR_CLOSED code={code}")),
            }
            if let Some(code) = self.exit_code {
                self.finish(code);
            }
        }
        0
    }

    fn on_input(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if b == 0x7f || b == 0x08 {
                self.buffer.pop();
                continue;
            }
            self.buffer.push(b);
            if self.buffer.ends_with(&self.submit) {
                let msg_len = self.buffer.len() - self.submit.len();
                let raw: Vec<u8> = self.buffer.drain(..).take(msg_len).collect();
                let msg = String::from_utf8_lossy(&raw).replace('\r', "\n");
                self.say(&format!("SUBMIT: {}", msg.replace('\n', "⏎")));
                self.run_turn(&msg);
                if self.exit_code.is_some() {
                    return;
                }
            } else if b == b'\r' {
                self.say("NEWLINE (composer; not the submit key)");
            }
        }
    }

    fn on_wake(&mut self, via: &'static str, payload: &str) {
        let first = payload.lines().next().unwrap_or("").trim();
        self.say(&format!("WAKE via={via}: {first}"));
        let Some(handler) = self.on_wake.clone() else {
            return;
        };
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(&handler)
            .env("AGSTEW_E2E_EVENT", payload)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output();
        let Ok(out) = out else {
            self.say("WAKE_HANDLER_FAILED");
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut directives = Vec::new();
        for line in text.lines() {
            if line.trim_start().starts_with('@') {
                directives.push(line.trim().to_string());
            } else if !line.trim().is_empty() {
                println!("{line}");
            }
        }
        if !directives.is_empty() {
            self.run_turn(&directives.join("\n"));
        }
    }

    fn run_turn(&mut self, text: &str) {
        self.turn += 1;
        let n = self.turn;
        self.say(&format!("TURN {n} BEGIN"));
        for line in text.lines().flat_map(|l| l.split(" ;; ")) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix('@') {
                let (cmd, arg) = rest.split_once(' ').unwrap_or((rest, ""));
                self.directive(cmd, arg.trim());
            } else {
                let status = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(line)
                    .stdin(Stdio::null())
                    .status();
                let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
                self.say(&format!("TOOL exit={code}"));
            }
            if self.exit_code.is_some() {
                break;
            }
        }
        self.say(&format!("TURN {n} END"));
    }

    fn directive(&mut self, cmd: &str, arg: &str) {
        match cmd {
            "exit" => self.exit_code = Some(arg.parse().unwrap_or(0)),
            "print" => println!("{arg}"),
            "sleep" => std::thread::sleep(Duration::from_millis(arg.parse().unwrap_or(100))),
            "spam" => {
                for i in 1..=arg.parse::<usize>().unwrap_or(10) {
                    println!("SPAM_LINE_{i:03}");
                }
            }
            "on-wake" => {
                self.on_wake = Some(arg.to_string());
                self.say("ON_WAKE_SET");
            }
            "altscreen" => {
                print!("\x1b[?1049h\x1b[?1000h\x1b[2J\x1b[H>> {arg}\r\n");
                let _ = std::io::stdout().flush();
            }
            "mainscreen" => {
                print!("\x1b[?1000l\x1b[?1049l");
                let _ = std::io::stdout().flush();
            }
            "monitor" | "background" => self.spawn_watcher(cmd == "monitor", arg),
            "block" => {
                self.say("BLOCKING_WAIT");
                let out = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(arg)
                    .stdin(Stdio::null())
                    .stderr(Stdio::inherit())
                    .output();
                let payload = out
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string())
                    .unwrap_or_default();
                self.on_wake("blocking", &payload);
            }
            other => self.say(&format!("UNKNOWN_DIRECTIVE {other}")),
        }
    }

    fn spawn_watcher(&mut self, streaming: bool, cmd: &str) {
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg(cmd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn();
        let Ok(mut child) = child else {
            self.say("WATCHER_SPAWN_FAILED");
            return;
        };
        self.children.push(child.id());
        let tx = self.tx.clone();
        let mut stdout = child.stdout.take().expect("piped stdout");
        if streaming {
            self.say("MONITOR_ARMED");
            std::thread::spawn(move || {
                let mut pending = Vec::new();
                let mut buf = [0u8; 1024];
                while let Ok(n) = stdout.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = pending.drain(..=pos).collect();
                        let payload = String::from_utf8_lossy(&line).trim_end().to_string();
                        let _ = tx.send(Ev::Wake { via: "monitor", payload });
                    }
                }
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
                let _ = tx.send(Ev::MonitorClosed(code));
            });
        } else {
            self.say("BACKGROUND_ARMED");
            std::thread::spawn(move || {
                let mut out = String::new();
                let _ = stdout.read_to_string(&mut out);
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
                let payload = format!("{}\n[background exit={code}]", out.trim_end());
                let _ = tx.send(Ev::Wake { via: "background", payload });
            });
        }
    }
}

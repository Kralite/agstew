//! Per-agent adapter matrix for `claude`, `agy`, `codex`, `opencode` and a declarative custom
//! agent (`mybot`): direct launch, in-pane PATH shim, context injection (exactly once), agent
//! registration, passthrough subcommands and submit-key discovery / encoding.

use crate::support::{as_task, runner::Test, As, E2e, BUILTIN_AGENTS, CUSTOM_AGENT, SUBMIT_PROFILE};
use serde_json::Value;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "agents";
        direct_launch_injects_context_exactly_once_per_agent,
        steward_of_every_agent_type_gets_the_steward_guide,
        in_pane_shim_injects_registers_agent_and_adapts_submit_key,
        shim_passthrough_commands_are_untouched,
        submit_keys_are_discovered_from_each_agent_config,
        submit_key_env_and_json_overrides,
        agy_prompt_is_bare_once_session_hook_is_installed,
        first_launch_auto_registers_the_agy_hook,
        card_labels_are_friendly_names_with_custom_id_fallback,
        spawn_command_without_prompt_runs_the_command,
        spawn_without_agent_prompt_or_command_starts_a_shell,
        spawn_agent_shell_without_prompt_starts_a_shell,
        spawn_explicit_agent_wins_over_the_parent_agent,
        spawn_prompt_without_agent_inherits_the_parent_agent,
        spawn_prompt_that_a_shell_would_drop_is_refused_without_leftovers,
    ]
}

fn all_agents() -> Vec<&'static str> {
    let mut v = BUILTIN_AGENTS.to_vec();
    v.push(CUSTOM_AGENT);
    v
}

/// Human-friendly card label every adapter reports (`TaskInfo::agent_label`).
fn card_label(agent: &str) -> &'static str {
    match agent {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "agy" => "Antigravity",
        "opencode" => "OpenCode",
        CUSTOM_AGENT => "Custom Bot CLI", // its JSON `display_name`
        other => panic!("no card label for {other}"),
    }
}

fn args_of(inv: &Value) -> Vec<String> {
    inv["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

fn value_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn count(args: &[String], pred: impl Fn(&str) -> bool) -> usize {
    args.iter().filter(|a| pred(a)).count()
}

/// Assert the agent-specific coordination context is present exactly once for `task`.
fn assert_injected(e: &E2e, agent: &str, inv: &Value, task: &str, role_marker: &str) {
    let args = args_of(inv);
    let rt = e.runtime_dir().display().to_string();
    match agent {
        "claude" => {
            assert_eq!(count(&args, |a| a == "--append-system-prompt"), 1, "claude args {args:?}");
            let guide = value_after(&args, "--append-system-prompt").unwrap();
            assert!(guide.contains(role_marker) && guide.contains(&format!("task={task}")), "{guide}");
        }
        "agy" => {
            let pairs = args.windows(2).filter(|w| w[0] == "--add-dir" && w[1] == rt).count();
            assert_eq!(pairs, 1, "agy must get `--add-dir <runtime dir>` once: {args:?}");
        }
        "codex" => {
            assert_eq!(count(&args, |a| a.starts_with("developer_instructions=")), 1, "{args:?}");
            let di = args.iter().find(|a| a.starts_with("developer_instructions=")).unwrap();
            assert!(di.contains(role_marker) && di.contains(&format!("task={task}")), "{di}");
        }
        "opencode" => {
            let cfg: Value = serde_json::from_str(inv["opencode_config"].as_str().expect("OPENCODE_CONFIG_CONTENT")).unwrap();
            let instr = cfg["instructions"].as_array().unwrap();
            assert_eq!(instr.len(), 1, "instructions merged exactly once: {cfg}");
            let path = instr[0].as_str().unwrap();
            assert_eq!(path, format!("{rt}/context/{task}-opencode.md"));
            let body = std::fs::read_to_string(path).unwrap();
            assert!(body.contains(role_marker) && body.contains(&format!("`task={task}`")), "{body}");
        }
        _ => {
            assert_eq!(count(&args, |a| a == "--sys-ctx"), 1, "custom args {args:?}");
            let guide = value_after(&args, "--sys-ctx").unwrap();
            assert!(guide.contains(role_marker) && guide.contains(&format!("task={task}")), "{guide}");
        }
    }
}

fn worker_marker(agent: &str) -> String {
    match agent {
        "opencode" => "Worker Coordination Protocol (OpenCode)".into(),
        "claude" | "agy" | "codex" => format!("[agstew worker · {agent}]"),
        _ => "[agstew worker]".into(),
    }
}

fn steward_marker(agent: &str) -> String {
    match agent {
        "opencode" => "Steward Coordination Protocol (OpenCode)".into(),
        "claude" | "agy" | "codex" => format!("[agstew steward · {agent}]"),
        _ => "[agstew steward]".into(),
    }
}

pub fn direct_launch_injects_context_exactly_once_per_agent() {
    let e = E2e::new("direct-launch");
    let (g, s) = e.group_new("direct", None, &["/bin/sh"]);
    for agent in all_agents() {
        let up = agent.to_ascii_uppercase();
        let t = e.spawn(
            Some(as_task(&g, &s, None)),
            &["-t", agent, "--agent", agent, "--prompt", &format!("@print HELLO_FROM_{up}")],
        );
        assert_eq!(t.agent_id.as_deref(), Some(agent));
        assert_eq!(t.agent_label.as_deref(), Some(card_label(agent)));
        assert_eq!(t.parent_id.as_deref(), Some(s.as_str()));
        e.wait_log(&t.id, &format!("\nHELLO_FROM_{up}"));
        let inv = e.invocation_for(agent, &t.id);
        assert_eq!(inv["role"], "worker");
        assert_eq!(inv["parent_id"], s.as_str());
        assert_eq!(inv["group_id"], g.as_str());
        assert_injected(&e, agent, &inv, &t.id, &worker_marker(agent));
        if agent == "agy" {
            // Without the SessionStart hook installed, the guide rides along in the first prompt.
            let p = value_after(&args_of(&inv), "--prompt-interactive").unwrap().to_string();
            assert!(p.contains(&worker_marker("agy")) && p.ends_with("Task:\n@print HELLO_FROM_AGY"), "{p}");
        }
        if agent == CUSTOM_AGENT {
            assert_eq!(value_after(&args_of(&inv), "--prompt"), Some("@print HELLO_FROM_MYBOT"));
        }
        assert!(e.ok(&["status", &t.id]).contains(&format!("agent={agent}\t")));
    }
}

pub fn steward_of_every_agent_type_gets_the_steward_guide() {
    let e = E2e::new("steward-agents");
    for agent in all_agents() {
        let (g, s) = e.group_new(&format!("{agent}-group"), Some(agent), &[]);
        e.wait_log(&s, &format!("[fake:{agent}] READY task={s} role=steward"));
        let inv = e.invocation_for(agent, &s);
        assert_eq!(inv["role"], "steward");
        assert!(inv["parent_id"].is_null());
        assert_eq!(inv["group_id"], g.as_str());
        if agent == "agy" {
            // agy has no system-prompt flag: steward context comes from the SessionStart hook.
            assert_eq!(args_of(&inv), vec!["--add-dir".to_string(), e.runtime_dir().display().to_string()]);
        } else {
            assert_injected(&e, agent, &inv, &s, &steward_marker(agent));
        }
        assert_eq!(e.task(&s).agent_id.as_deref(), Some(agent));
    }
}

pub fn in_pane_shim_injects_registers_agent_and_adapts_submit_key() {
    let e = E2e::new("shim");
    let (g, s) = e.group_new("shim", None, &["/bin/sh"]);
    for agent in all_agents() {
        let up = agent.to_ascii_uppercase();
        let w = e.spawn(
            Some(as_task(&g, &s, None)),
            &["-t", &format!("{agent} shell"), "--", "/bin/sh"],
        );
        assert_eq!(
            (w.agent_id.as_deref(), w.agent_label.as_deref()),
            (None, None)
        );
        // The user types the agent's real command name in a plain shell pane.
        e.send(&w.id, &format!("{agent} '@print SHIM_OK_{up}'"));
        e.wait_log(&w.id, &format!("\nSHIM_OK_{up}"));
        let inv = e.invocation_for(agent, &w.id);
        assert_eq!(inv["shim_guard"], "1", "{agent} must be launched through the in-pane shim");
        assert_injected(&e, agent, &inv, &w.id, &worker_marker(agent));

        // The shim registers the foreground agent so `send` switches to that agent's submit key.
        let reg = e.wait_task(&w.id, "shim registers agent id", |t| {
            t.agent_id.as_deref() == Some(agent)
        });
        assert_eq!(
            reg.agent_label.as_deref(),
            Some(card_label(agent)),
            "card label follows the shim registration"
        );
        e.send(&w.id, &format!("@print FOLLOWUP_{up}"));
        e.wait_log(&w.id, &format!("[fake:{agent}] SUBMIT: @print FOLLOWUP_{up}"));
        e.wait_log(&w.id, &format!("\nFOLLOWUP_{up}"));
        e.send(&w.id, "@exit 0");
        e.wait_log(&w.id, &format!("[fake:{agent}] EXIT code=0"));

        // Back at the shell prompt the registration has expired, so `send` uses plain Enter again.
        let back = e.wait_task(&w.id, "agent registration expires on exit", |t| {
            t.agent_id.is_none()
        });
        assert_eq!(
            back.agent_label, None,
            "card falls back to Shell once the agent exits"
        );
        e.send(&w.id, &format!("echo BACK_IN_SHELL_{up}"));
        e.wait_log(&w.id, &format!("\nBACK_IN_SHELL_{up}"));
    }
}

pub fn shim_passthrough_commands_are_untouched() {
    let e = E2e::new("passthrough");
    let (g, s) = e.group_new("pt", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "pt", "--", "/bin/sh"]);
    e.send(&w.id, "claude --help; codex mcp list; opencode auth login; mybot auth; agy --version; echo PT_DONE");
    e.wait_log(&w.id, "\nPT_DONE");
    for (agent, expected) in [
        ("claude", vec!["--help"]),
        ("codex", vec!["mcp", "list"]),
        ("opencode", vec!["auth", "login"]),
        ("mybot", vec!["auth"]),
        ("agy", vec!["--version"]),
    ] {
        let inv = e.invocation_for(agent, &w.id);
        assert_eq!(args_of(&inv), expected, "{agent} passthrough must not inject anything");
        assert!(inv["opencode_config"].is_null());
    }
    assert_eq!(e.task(&w.id).agent_id, None, "management subcommands must not register an agent");
}

pub fn submit_keys_are_discovered_from_each_agent_config() {
    let e = E2e::new("submit-keys");
    let infos: Vec<Value> = serde_json::from_str(&e.ok(&["agents", "--json"])).unwrap();
    let key_of = |id: &str| infos.iter().find(|i| i["id"] == id).map(|i| i["submit_key"].as_str().unwrap().to_string());
    for (agent, _, _, spec, _) in SUBMIT_PROFILE {
        assert_eq!(key_of(agent).as_deref(), Some(*spec), "agents --json submit_key for {agent}");
    }
    assert_eq!(key_of(CUSTOM_AGENT).as_deref(), Some("enter"));
    let text = e.ok(&["agents"]);
    assert!(text.contains("mybot\t[custom]") && text.contains("claude\t[builtin]"), "{text}");
    assert!(text.contains("submit_key=\"ctrl+x ctrl+s\""), "{text}");

    let (g, s) = e.group_new("keys", None, &["/bin/sh"]);
    for agent in all_agents() {
        let up = agent.to_ascii_uppercase();
        let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", agent, "--agent", agent]);
        e.wait_log(&t.id, &format!("[fake:{agent}] READY"));
        e.send(&t.id, &format!("@print KEYED_{up}"));
        e.wait_log(&t.id, &format!("\nKEYED_{up}"));
        if agent == CUSTOM_AGENT {
            continue;
        }
        // A plain Enter is just a composer newline for agents that rebound submit…
        e.ok(&["send", &t.id, "--submit-key", "enter", &format!("@print WRONG_KEY_{up}")]);
        e.wait_log(&t.id, &format!("[fake:{agent}] NEWLINE"));
        assert!(!e.logs(&t.id).contains(&format!("\nWRONG_KEY_{up}")), "Enter must not submit for {agent}");
        // …and an empty `send` delivers just the configured submit key, flushing the composer.
        e.ok(&["send", &t.id, ""]);
        e.wait_log(&t.id, &format!("\nWRONG_KEY_{up}"));
    }
    // Explicit chord override reaches the agent verbatim.
    let oc = e.spawn(Some(as_task(&g, &s, None)), &["-t", "oc2", "--agent", "opencode"]);
    e.wait_log(&oc.id, "[fake:opencode] READY");
    e.ok(&["send", &oc.id, "--submit-key", "ctrl+x ctrl+s", "@print CHORD_OK"]);
    e.wait_log(&oc.id, "\nCHORD_OK");
}

pub fn submit_key_env_and_json_overrides() {
    let e = E2e::builder("submit-overrides")
        .default_keys()
        .env("AGSTEW_SUBMIT_KEY_CODEX", "ctrl+enter")
        .env("AGSTEW_E2E_SUBMIT_HEX_CODEX", "1b5b31333b3575")
        .env("AGSTEW_E2E_SUBMIT_HEX_CLAUDE", "1b5b31333b3275")
        .build();
    std::fs::write(e.runtime_dir().join("submit_keys.json"), r#"{"claude":"shift+enter"}"#).unwrap();

    let infos: Vec<Value> = serde_json::from_str(&e.ok(&["agents", "--json"])).unwrap();
    let key_of = |id: &str| infos.iter().find(|i| i["id"] == id).unwrap()["submit_key"].as_str().unwrap().to_string();
    assert_eq!(key_of("codex"), "ctrl+enter", "$AGSTEW_SUBMIT_KEY_CODEX wins");
    assert_eq!(key_of("claude"), "shift+enter", "~/.agstew/submit_keys.json wins over defaults");
    assert_eq!(key_of("agy"), "enter");
    assert_eq!(key_of("opencode"), "enter");

    let (g, s) = e.group_new("ov", None, &["/bin/sh"]);
    for agent in ["claude", "codex", "agy"] {
        let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", agent, "--agent", agent]);
        e.wait_log(&t.id, &format!("[fake:{agent}] READY"));
        e.send(&t.id, "@print OVERRIDE_OK");
        e.wait_log(&t.id, "\nOVERRIDE_OK");
    }
}

pub fn agy_prompt_is_bare_once_session_hook_is_installed() {
    let e = E2e::new("agy-hook");
    let out = e.ok(&["install", "--bin-dir", e.root.join("ibin").to_str().unwrap()]);
    assert!(out.contains(".gemini/config/hooks.json"), "{out}");

    let (g, s) = e.group_new("agy", None, &["/bin/sh"]);
    let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", "agy", "--agent", "agy", "--prompt", "@print BARE_PROMPT"]);
    e.wait_log(&t.id, "\nBARE_PROMPT");
    let inv = e.invocation_for("agy", &t.id);
    assert_eq!(value_after(&args_of(&inv), "--prompt-interactive"), Some("@print BARE_PROMPT"));

    // What the installed hook returns when agy starts inside this pane.
    e.send(&t.id, "agstew hook session-start");
    let logs = e.wait_log(&t.id, "injectSteps");
    assert!(logs.contains(&format!("[agstew worker · agy] group={g} task={} parent={s}", t.id)), "{logs}");
}

/// First launch (daemon auto-start) registers the agy SessionStart hook when `~/.gemini` exists,
/// keeps existing user hooks, is idempotent, and is skipped without `~/.gemini` or with
/// `AGSTEW_NO_AUTO_SETUP=1`. It never touches agy's settings.json (permissions): that is
/// `agstew install`'s job only.
pub fn first_launch_auto_registers_the_agy_hook() {
    let e = E2e::builder("auto-setup").env("AGSTEW_NO_AUTO_SETUP", "0").build();
    let hooks = e.home.join(".gemini/config/hooks.json");
    std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    std::fs::write(&hooks, r#"{"user-hook":{"SessionStart":[{"type":"command","command":"echo hi"}]}}"#).unwrap();
    // agy's permissions are never changed by first launch: the `command(agstew)` allow rule for
    // its terminal sandbox comes only from an explicit `agstew install`.
    let settings = e.home.join(".gemini/antigravity-cli/settings.json");
    let settings_before = r#"{"model":"m","permissions":{"deny":["command(sudo)"]}}"#;
    std::fs::write(&settings, settings_before).unwrap();

    let (g, s) = e.group_new("agy", None, &["/bin/sh"]);
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        settings_before,
        "first launch must not add agy's allow rule"
    );
    let raw = std::fs::read_to_string(&hooks).unwrap();
    let merged: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(merged["user-hook"]["SessionStart"][0]["command"], "echo hi", "user hook kept: {raw}");
    let cmd = merged["agstew-session-context"]["SessionStart"][0]["command"].as_str().unwrap_or_default();
    assert!(cmd.ends_with("\" hook session-start"), "agstew hook registered: {raw}");

    // With the hook in place, agy launches get a bare prompt (the guide comes from the hook).
    let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", "agy", "--agent", "agy", "--prompt", "@print AUTO_BARE"]);
    e.wait_log(&t.id, "\nAUTO_BARE");
    let inv = e.invocation_for("agy", &t.id);
    assert_eq!(value_after(&args_of(&inv), "--prompt-interactive"), Some("@print AUTO_BARE"));

    // A second first-launch leaves the file byte-for-byte unchanged.
    e.ok(&["stop"]);
    e.ok(&["start", "--no-tui"]);
    assert_eq!(std::fs::read_to_string(&hooks).unwrap(), raw, "auto setup must be idempotent");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), settings_before, "still no allow rule");
    // agy installed but never configured (no settings.json yet): first launch does not create it.
    e.ok(&["stop"]);
    std::fs::remove_file(&settings).unwrap();
    std::fs::remove_file(&hooks).unwrap();
    e.ok(&["start", "--no-tui"]);
    assert!(hooks.exists(), "the hook is registered again");
    assert!(!settings.exists(), "first launch must not create agy's settings.json");

    // No ~/.gemini (no agy config written) -> nothing is created.
    let bare = E2e::builder("auto-setup-none").default_keys().env("AGSTEW_NO_AUTO_SETUP", "0").build();
    bare.ok(&["start", "--no-tui"]);
    assert!(!bare.home.join(".gemini").exists(), "auto setup must not create ~/.gemini");

    // Opt-out: ~/.gemini exists (agy keybindings profile) but the hook is not registered.
    let off = E2e::new("auto-setup-off");
    assert!(off.home.join(".gemini").is_dir());
    off.ok(&["start", "--no-tui"]);
    assert!(!off.home.join(".gemini/config/hooks.json").exists(), "AGSTEW_NO_AUTO_SETUP=1 must skip auto setup");
    assert!(!off.home.join(".gemini/antigravity-cli/settings.json").exists(), "... and agy's settings");
}

/// Card labels: built-ins show their short name, a custom adapter its `display_name`, a custom
/// adapter without one (or a blank one) its id, an unknown id itself; clearing removes it.
pub fn card_labels_are_friendly_names_with_custom_id_fallback() {
    let e = E2e::new("card-labels");
    let agents_dir = e.home.join(".agstew/agents");
    std::fs::write(
        agents_dir.join("nolabel.json"),
        r#"{"id":"nolabel","binary":"nolabel"}"#,
    )
    .unwrap();
    std::fs::write(
        agents_dir.join("blank.json"),
        r#"{"id":"blank","display_name":"  ","binary":"blank"}"#,
    )
    .unwrap();
    let (g, s) = e.group_new("labels", Some("claude"), &[]);
    let steward = e.task(&s);
    assert_eq!(steward.agent_label.as_deref(), Some("Claude Code"));
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "plain", "--", "/bin/sh"],
    );
    assert_eq!(w.agent_label, None);

    let register = |agent_id: &str| -> agstew_proto::TaskInfo {
        let req = agstew_proto::RpcRequest::UpdateTask(agstew_proto::UpdateTaskParams {
            task_id: w.id.clone(),
            title: None,
            status: None,
            summary: None,
            agent_id: Some(agent_id.to_string()),
            agent_pid: None,
            agent_session: None,
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut c = agstew_server::UdsClient::connect(&e.sock).await.unwrap();
            match c.request(&req).await.unwrap() {
                agstew_proto::RpcResponse::TaskUpdated { task } => task,
                other => panic!("{other:?}"),
            }
        })
    };
    for (id, label) in [
        ("codex", Some("Codex")),
        ("mb", Some("Custom Bot CLI")), // alias resolves to the adapter id
        ("nolabel", Some("nolabel")),
        ("blank", Some("blank")),
        ("ghost", Some("ghost")),
        ("", None),
    ] {
        let t = register(id);
        assert_eq!(t.agent_label.as_deref(), label, "label for {id:?}");
        assert_eq!(
            e.task(&w.id).agent_label.as_deref(),
            label,
            "snapshot label for {id:?}"
        );
    }
    assert_eq!(e.task(&w.id).agent_id, None);
    let t = register("mb");
    assert_eq!(t.agent_id.as_deref(), Some(CUSTOM_AGENT));
}

// --- `agstew spawn`: which process runs (`--agent` / `--prompt` / `-- <cmd>`) ---------------

/// Plain-text `spawn` output (no `--json`): the line now names the agent that actually runs.
fn spawn_line(e: &E2e, who: As<'_>, args: &[&str]) -> String {
    let mut full = vec!["spawn"];
    full.extend(args);
    let out = e.ok_as(Some(who), &full);
    assert!(out.starts_with("spawned task="), "{out}");
    out
}

fn spawn_fails(e: &E2e, who: As<'_>, args: &[&str]) -> String {
    let mut full = vec!["spawn"];
    full.extend(args);
    let out = e.run_as(Some(who), &full);
    assert_ne!(out.code, Some(0), "`agstew {}` must fail: {}", full.join(" "), out.stdout);
    assert!(out.stdout.trim().is_empty(), "nothing may be spawned: {}", out.stdout);
    out.stderr
}

/// The error every refused `--prompt` explains itself with.
fn assert_prompt_error(err: &str) {
    assert!(err.contains("--prompt needs an agent adapter"), "{err}");
    assert!(err.contains("`--agent <id>`") && err.contains("claude"), "names the agents: {err}");
    assert!(err.contains("drop --prompt") && err.contains("`-- <cmd>`"), "{err}");
}

/// Matrix 1: `-- <cmd>` without a prompt runs the command as given, even under an agent parent
/// (no agent is inherited without a prompt).
pub fn spawn_command_without_prompt_runs_the_command() {
    let e = E2e::new("spawn-cmd");
    let (g, s) = e.group_new("cmd", Some("claude"), &[]);
    e.wait_log(&s, "[fake:claude] READY");
    let who = as_task(&g, &s, None);
    let t = e.spawn(Some(who), &["-t", "cmd", "--", "/bin/sh", "-c", "echo CMD_RAN; sleep 30"]);
    assert_eq!(t.command, vec!["/bin/sh", "-c", "echo CMD_RAN; sleep 30"]);
    assert_eq!(t.agent_id, None);
    e.wait_log(&t.id, "CMD_RAN");
    let line = spawn_line(&e, who, &["-t", "cmd2", "--", "/bin/sh", "-c", "sleep 30"]);
    assert!(line.contains(" agent=shell cwd="), "{line}");
    // An empty or blank --prompt counts as no prompt: the command still runs.
    let blank = e.spawn(Some(who), &["-t", "blank", "--prompt", "  ", "--", "/bin/sh", "-c", "sleep 30"]);
    assert_eq!(blank.command[0], "/bin/sh");
}

/// Matrix 2: no `--agent`, `--prompt` or command starts an interactive shell (`$SHELL`), under an
/// agent parent as under a shell one (Main spawning a shell; the TUI's plain terminal).
pub fn spawn_without_agent_prompt_or_command_starts_a_shell() {
    let e = E2e::new("spawn-shell");
    let (g, s) = e.group_new("sh", Some("claude"), &[]);
    e.wait_log(&s, "[fake:claude] READY");
    let who = as_task(&g, &s, None);
    let t = e.spawn(Some(who), &["-t", "sh"]);
    assert_eq!(t.command, vec!["/bin/sh"], "the scrubbed env's $SHELL");
    assert_eq!(t.agent_id, None);
    e.send(&t.id, "echo SHELL_$((40+2))");
    e.wait_log(&t.id, "SHELL_42");
    assert!(spawn_line(&e, who, &["-t", "sh2"]).contains(" agent=shell cwd="));
    // A blank --prompt is no prompt: still a shell, not an error.
    let blank = e.spawn(Some(who), &["-t", "blank", "--prompt", ""]);
    assert_eq!((blank.command[0].as_str(), blank.agent_id), ("/bin/sh", None));

    let (g2, s2) = e.group_new("sh-parent", None, &["/bin/sh"]);
    let t2 = e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "sh"]);
    assert_eq!((t2.command[0].as_str(), t2.agent_id), ("/bin/sh", None));
}

/// Matrix 3: `--agent shell` (and its aliases) without a prompt starts a shell, even under an
/// agent parent.
pub fn spawn_agent_shell_without_prompt_starts_a_shell() {
    let e = E2e::new("spawn-agent-shell");
    let (g, s) = e.group_new("as", Some("codex"), &[]);
    e.wait_log(&s, "[fake:codex] READY");
    let who = as_task(&g, &s, None);
    for alias in ["shell", "sh", "bash", "zsh", "SHELL"] {
        let t = e.spawn(Some(who), &["-t", alias, "--agent", alias]);
        assert_eq!((t.command[0].as_str(), t.agent_id), ("/bin/sh", None), "--agent {alias}");
    }
    assert!(spawn_line(&e, who, &["-t", "s", "--agent", "shell"]).contains(" agent=shell cwd="));
}

/// Matrix 4: an explicit `--agent` always wins over the parent's agent (with and without a
/// prompt), from a shell parent and from an agent parent.
pub fn spawn_explicit_agent_wins_over_the_parent_agent() {
    let e = E2e::new("spawn-explicit");
    let (g, s) = e.group_new("ex", Some("claude"), &[]);
    e.wait_log(&s, "[fake:claude] READY");
    let who = as_task(&g, &s, None);
    let t = e.spawn(Some(who), &["-t", "x", "--agent", "codex", "--prompt", "@print EXPLICIT_CODEX"]);
    assert_eq!(t.agent_id.as_deref(), Some("codex"));
    assert_eq!(t.command[0], "codex");
    e.wait_log(&t.id, "\nEXPLICIT_CODEX");
    let line = spawn_line(&e, who, &["-t", "y", "--agent", "opencode", "--prompt", "@print OC"]);
    assert!(line.contains(" agent=opencode cwd="), "{line}");

    let (g2, s2) = e.group_new("ex-sh", None, &["/bin/sh"]);
    let t2 = e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "x", "--agent", "agy", "--prompt", "@print EXPLICIT_AGY"]);
    assert_eq!(t2.agent_id.as_deref(), Some("agy"));
    e.wait_log(&t2.id, "\nEXPLICIT_AGY");
}

/// Matrix 5: `--prompt` without `--agent` (and without a command) runs the parent's own agent:
/// the steward's ($AGSTEW_TASK_ID), a worker's (nested spawn), or the one `--parent` names.
pub fn spawn_prompt_without_agent_inherits_the_parent_agent() {
    let e = E2e::new("spawn-inherit");
    let (g, s) = e.group_new("in", Some("claude"), &[]);
    e.wait_log(&s, "[fake:claude] READY");
    let steward = as_task(&g, &s, None);
    let t = e.spawn(Some(steward), &["-t", "inherit", "--prompt", "@print INHERITED_CLAUDE"]);
    assert_eq!(t.agent_id.as_deref(), Some("claude"));
    assert_eq!(t.parent_id.as_deref(), Some(s.as_str()));
    assert_eq!(t.command[0], "claude");
    e.wait_log(&t.id, "\nINHERITED_CLAUDE");
    // It is a real worker launch: the worker guide is injected for the inherited agent.
    let inv = e.invocation_for("claude", &t.id);
    assert_eq!(inv["role"], "worker");
    let line = spawn_line(&e, steward, &["-t", "inherit2", "--prompt", "@print X"]);
    assert!(line.contains(" agent=claude cwd="), "{line}");

    // A codex worker spawning with only --prompt gets a codex sub-subtask.
    let w = e.spawn(Some(steward), &["-t", "codex worker", "--agent", "codex"]);
    e.wait_log(&w.id, "[fake:codex] READY");
    let worker = as_task(&g, &w.id, Some(&s));
    let sub = e.spawn(Some(worker), &["-t", "sub", "--prompt", "@print INHERITED_CODEX"]);
    assert_eq!((sub.agent_id.as_deref(), sub.parent_id.as_deref()), (Some("codex"), Some(w.id.as_str())));
    e.wait_log(&sub.id, "\nINHERITED_CODEX");

    // `--parent` picks whose agent is inherited (here the codex worker, called from the steward).
    let via = e.spawn(Some(steward), &["-t", "via", "--parent", &w.id, "--prompt", "@print VIA_PARENT"]);
    assert_eq!(via.agent_id.as_deref(), Some("codex"));
    e.wait_log(&via.id, "\nVIA_PARENT");

    // Outside any pane (no $AGSTEW_TASK_ID) the parent is the group's steward.
    let out = e.ok(&["spawn", "--json", "-g", &g, "-t", "outside", "--prompt", "@print OUTSIDE"]);
    let outside: agstew_proto::TaskInfo = serde_json::from_str(&out).unwrap();
    assert_eq!((outside.agent_id.as_deref(), outside.parent_id.as_deref()), (Some("claude"), Some(s.as_str())));
}

/// Matrix 6: a non-empty `--prompt` is never silently dropped. With `--agent shell` (or an
/// alias), with `-- <cmd>`, or without `--agent` under a parent that runs a plain shell, spawn
/// fails with a clear error, leaves no task behind and does not use up a task number.
pub fn spawn_prompt_that_a_shell_would_drop_is_refused_without_leftovers() {
    let e = E2e::new("spawn-refuse");
    let (g, s) = e.group_new("rf", None, &["/bin/sh"]);
    let shell_steward = as_task(&g, &s, None);
    let (g2, s2) = e.group_new("rf-agent", Some("claude"), &[]);
    e.wait_log(&s2, "[fake:claude] READY");
    let agent_steward = as_task(&g2, &s2, None);
    let ids = |gid: &str| -> Vec<String> { e.group(gid).tasks.into_iter().map(|t| t.id).collect() };
    let (before, before2) = (ids(&g), ids(&g2));

    // Explicit shell + prompt (even under an agent parent).
    for alias in ["shell", "sh", "bash", "zsh"] {
        let err = spawn_fails(&e, agent_steward, &["-t", "x", "--agent", alias, "--prompt", "do it"]);
        assert!(err.contains(&format!("--agent {alias} starts a plain shell, which would ignore --prompt")), "{err}");
        assert_prompt_error(&err);
    }
    // A command + prompt, with or without --agent.
    for args in [
        &["-t", "x", "--prompt", "do it", "--", "/bin/sh", "-c", "true"][..],
        &["-t", "x", "--agent", "claude", "--prompt", "do it", "--", "/bin/sh"],
    ] {
        let err = spawn_fails(&e, agent_steward, args);
        assert!(err.contains("--prompt cannot be combined with an explicit command"), "{err}");
        assert_prompt_error(&err);
    }
    let err = spawn_fails(&e, shell_steward, &["-t", "x", "--prompt", "do it", "--", "/bin/sh"]);
    assert!(err.contains("cannot be combined"), "{err}");
    // No --agent while the parent runs a plain shell: from inside its pane, via --parent, and
    // from outside (the steward is the default parent).
    let err = spawn_fails(&e, shell_steward, &["-t", "x", "--prompt", "do it"]);
    assert!(
        err.contains(&format!("inherit the agent of its parent task {s}, but {s} runs a plain shell (no agent)")),
        "{err}"
    );
    assert_prompt_error(&err);
    let shell_worker = e.spawn(Some(agent_steward), &["-t", "shell worker"]);
    let err = spawn_fails(&e, agent_steward, &["-t", "x", "--parent", &shell_worker.id, "--prompt", "do it"]);
    assert!(err.contains(&format!("parent task {}", shell_worker.id)), "{err}");
    let out = e.run(&["spawn", "-g", &g, "-t", "x", "--prompt", "do it"]);
    assert_ne!(out.code, Some(0));
    assert_prompt_error(&out.stderr);

    // Nothing was created, and no task number was used up: the next spawn gets the next number
    // (the steward is `.t1`, so the first subtask is `.t2`).
    let mut expected2 = before2.clone();
    expected2.push(shell_worker.id.clone());
    assert_eq!(ids(&g), before, "no task left behind in {g}");
    assert_eq!(ids(&g2), expected2, "no task left behind in {g2}");
    assert_eq!(shell_worker.id, format!("{g2}.t2"), "refused spawns must not advance task_seq");
    let next = e.spawn(Some(shell_steward), &["-t", "next", "--", "/bin/sh", "-c", "sleep 30"]);
    assert_eq!(next.id, format!("{g}.t2"), "refused spawns must not advance task_seq");
    let next2 = e.spawn(Some(agent_steward), &["-t", "next", "--prompt", "@print OK"]);
    assert_eq!(next2.id, format!("{g2}.t3"));
    // The daemon is still serving.
    assert_eq!(e.task(&next.id).status, agstew_proto::TaskStatus::Running);
}

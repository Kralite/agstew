//! Per-agent adapter matrix for `claude`, `agy`, `codex`, `opencode` and a declarative custom
//! agent (`mybot`): direct launch, in-pane PATH shim, context injection (exactly once), agent
//! registration, passthrough subcommands and submit-key discovery / encoding.

use crate::support::{as_task, runner::Test, E2e, BUILTIN_AGENTS, CUSTOM_AGENT, SUBMIT_PROFILE};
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

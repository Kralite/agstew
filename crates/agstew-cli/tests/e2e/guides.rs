//! Injected guides and the worker-reporting safety nets: Monitor call spelled out for Claude,
//! report-first worker guide, `agstew card` naming, idle status events, the `send` reminder and
//! the Claude resume hook.

use crate::support::{as_task, runner::Test, E2e, BUILTIN_AGENTS};
use serde_json::Value;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "guides";
        guides_spell_out_monitor_call_card_and_report_first,
        watch_streams_idle_status_when_a_worker_forgets_to_report,
        send_appends_report_reminder_for_agent_workers_only,
        claude_resume_gets_the_guide_through_a_session_start_hook,
        steward_guides_carry_the_delegation_rule_workers_do_not,
        claude_main_gets_a_per_prompt_delegation_reminder_workers_do_not,
        opencode_main_gets_the_reminder_through_a_launch_only_plugin,
        worker_guides_keep_long_waits_in_the_background,
        steward_guides_explain_how_spawn_picks_the_agent,
        steward_guides_use_native_ask_human_tool_on_subtask_block,
        auto_approve_setting_applies_to_newly_spawned_agents,
        steward_picks_model_setting_and_spawn_model_effort_flags,
    ]
}

/// `agstew context --agent <a>` as a given role/identity.
fn context(e: &E2e, agent: &str, group: &str, task: &str, parent: Option<&str>) -> String {
    let mut c = e.cmd();
    c.env("AGSTEW_GROUP_ID", group)
        .env("AGSTEW_TASK_ID", task)
        .env("AGSTEW_ROLE", if parent.is_some() { "worker" } else { "steward" });
    if let Some(p) = parent {
        c.env("AGSTEW_PARENT_ID", p);
    }
    let out = c.args(["context", "--agent", agent]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

pub fn guides_spell_out_monitor_call_card_and_report_first() {
    let e = E2e::new("guides");
    let (g, s) = e.group_new("guides", None, &["/bin/sh"]);

    // Claude steward: Monitor is deferred and has required params — the call is spelled out.
    let steward = context(&e, "claude", &g, &s, None);
    for needle in [
        "ToolSearch with query \"select:Monitor\"",
        "command=\"agstew watch\"",
        "description=\"agstew subtask reports\"",
        "timeout_ms=1800000",
        "event=status status=idle",
    ] {
        assert!(steward.contains(needle), "steward guide lacks {needle:?}:\n{steward}");
    }

    for agent in BUILTIN_AGENTS.iter().copied().chain(["shell"]) {
        let worker = context(&e, agent, &g, "g1.t9", Some(&s));
        // Reporting completion is the first, emphasized instruction (before any other step).
        let lines: Vec<&str> = worker.lines().collect();
        let report = lines
            .iter()
            .position(|l| l.contains("IMPORTANT") && l.contains("agstew report --status done"))
            .unwrap_or_else(|| panic!("{agent}: no emphasized report rule:\n{worker}"));
        let card = lines
            .iter()
            .position(|l| l.contains("agstew card --status"))
            .unwrap_or_else(|| panic!("{agent}: no card step:\n{worker}"));
        assert!(report < card, "{agent}: report rule must come first:\n{worker}");
        assert!(worker.contains("including follow-up instructions"), "{agent}:\n{worker}");
        // …and card updates use the renamed command.
        assert!(worker.contains("agstew card"), "{agent}:\n{worker}");
        assert!(!worker.contains("agstew update"), "{agent} still says `agstew update`:\n{worker}");
    }
}

pub fn watch_streams_idle_status_when_a_worker_forgets_to_report() {
    let e = E2e::new("idle-event");
    let (g, s) = e.group_new("idle", None, &["/bin/sh"]);
    let watch = e.spawn_bg(Some(as_task(&g, &s, None)), &["watch", "--persistent"]);
    // Works for ~11s (the fallback needs 10s of continuous output), prints a final line, then
    // goes silent without `agstew report`.
    let w = e.spawn(
        Some(as_task(&g, &s, None)),
        &[
            "-t",
            "forgetful",
            "--",
            "/bin/sh",
            "-c",
            "i=0; while [ $i -lt 44 ]; do echo step $i; sleep 0.25; i=$((i+1)); done; echo IDLE_FINAL; sleep 600",
        ],
    );
    let line = watch.wait_line("event=status");
    assert!(line.contains(&format!("from={}", w.id)), "{line}");
    assert!(line.contains("status=idle") && line.contains("IDLE_FINAL"), "{line}");
    e.ok(&["kill", &w.id]);
}

pub fn send_appends_report_reminder_for_agent_workers_only() {
    // The suite disables the reminder by default (fake agents run sent text as commands).
    let e = E2e::builder("send-reminder")
        .env("AGSTEW_NO_REPORT_REMINDER", "0")
        .build();
    let (g, s) = e.group_new("rem", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "agent", "--", "/bin/sh"]);
    e.send(&w.id, "claude '@print CLAUDE_UP'");
    e.wait_log(&w.id, "\nCLAUDE_UP");
    e.wait_task(&w.id, "claude registered", |t| t.agent_id.as_deref() == Some("claude"));

    // Follow-up to an agent worker carries the reminder…
    e.send(&w.id, "@print FOLLOWUP_ONE");
    e.wait_log(
        &w.id,
        "SUBMIT: @print FOLLOWUP_ONE (agstew: when this is done, run `agstew report --status done",
    );
    // …but not with --no-reminder, nor for slash commands.
    e.ok(&["send", &w.id, "@print FOLLOWUP_TWO", "--no-reminder"]);
    let log = e.wait_log(&w.id, "SUBMIT: @print FOLLOWUP_TWO");
    let two = log.lines().find(|l| l.contains("SUBMIT: @print FOLLOWUP_TWO")).unwrap();
    assert!(!two.contains("agstew report"), "{two}");
    e.send(&w.id, "/compact");
    let log = e.wait_log(&w.id, "SUBMIT: /compact");
    let compact = log.lines().find(|l| l.contains("SUBMIT: /compact")).unwrap();
    assert!(compact.trim_end().ends_with("SUBMIT: /compact"), "{compact}");

    // A plain shell worker (no agent) never gets it.
    let sh = e.spawn(Some(as_task(&g, &s, None)), &["-t", "shell", "--", "/bin/sh"]);
    e.send(&sh.id, "echo PLAIN_SHELL_OK");
    let log = e.wait_log(&sh.id, "\nPLAIN_SHELL_OK");
    assert!(!log.contains("agstew report"), "{log}");
}

pub fn claude_resume_gets_the_guide_through_a_session_start_hook() {
    let e = E2e::new("claude-resume");
    let (g, s) = e.group_new("resume", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "resumed", "--", "/bin/sh"]);
    // `--continue` resumes the last conversation.
    e.send(&w.id, "claude --continue '@print RESUMED_OK'");
    e.wait_log(&w.id, "\nRESUMED_OK");
    let inv = e.invocation_for("claude", &w.id);
    let args: Vec<String> = inv["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    assert!(args.iter().any(|a| a == "--append-system-prompt"), "{args:?}");
    // A resumed conversation ignores --append-system-prompt, so a resume-only SessionStart
    // hook (passed via --settings, no global config change) re-injects the guide.
    let settings = args
        .iter()
        .position(|a| a == "--settings")
        .and_then(|i| args.get(i + 1))
        .expect("--settings with the resume hook");
    let v: Value = serde_json::from_str(settings).unwrap();
    let hook = &v["hooks"]["SessionStart"][0];
    // Every session start reports Claude's session id (to resume it after a reboot); only a
    // resume needs the guide again.
    assert_eq!(hook["matcher"], "startup|resume|clear|compact");
    let cmd = hook["hooks"][0]["command"].as_str().unwrap();
    assert!(cmd.ends_with("hook session-start --agent claude"), "{cmd}");

    // The hook prints the guide as Claude `additionalContext` inside the pane, `{}` outside.
    let mut c = e.cmd();
    c.env("AGSTEW_GROUP_ID", &g)
        .env("AGSTEW_TASK_ID", &w.id)
        .env("AGSTEW_PARENT_ID", &s)
        .env("AGSTEW_ROLE", "worker");
    let out = c.args(["hook", "session-start", "--agent", "claude"]).output().unwrap();
    let j: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(j["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let ctx = j["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.contains("[agstew worker · claude]") && ctx.contains(&w.id), "{ctx}");
    assert_eq!(e.ok(&["hook", "session-start", "--agent", "claude"]).trim(), "{}");

    // Claude's stdin: a new conversation (`startup`, `clear`, ...) records its id and adds
    // nothing; `resume` records it and adds the guide.
    let hook_with = |input: &str| -> Value {
        use std::io::Write;
        let mut c = e.cmd();
        c.env("AGSTEW_GROUP_ID", &g)
            .env("AGSTEW_TASK_ID", &w.id)
            .env("AGSTEW_PARENT_ID", &s)
            .env("AGSTEW_ROLE", "worker")
            .env("AGSTEW_SOCKET", &e.sock)
            .args(["hook", "session-start", "--agent", "claude"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let j = hook_with(r#"{"session_id":"11111111-aaaa","source":"startup","hook_event_name":"SessionStart"}"#);
    assert_eq!(j, serde_json::json!({}));
    let t = e.wait_task(&w.id, "session id recorded", |t| t.agent_session.is_some());
    assert_eq!(t.agent_session.unwrap().id, "11111111-aaaa");
    let j = hook_with(r#"{"session_id":"22222222-bbbb","source":"resume"}"#);
    assert!(j["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains(&w.id));
    e.wait_task(&w.id, "resumed id recorded", |t| t.agent_session.as_ref().is_some_and(|s| s.id == "22222222-bbbb"));
}

pub fn steward_guides_carry_the_delegation_rule_workers_do_not() {
    let e = E2e::new("delegation-rule");
    let (g, s) = e.group_new("deleg", None, &["/bin/sh"]);
    for agent in BUILTIN_AGENTS.iter().copied().chain(["shell"]) {
        let steward = context(&e, agent, &g, &s, None);
        let rule_at = steward
            .find("Delegation first: you are the coordinator.")
            .unwrap_or_else(|| panic!("{agent} steward guide lacks the delegation rule:\n{steward}"));
        for needle in [
            "Before acting on a request, and again whenever the work turns out bigger than it looked, decide whether to spawn.",
            "it will take more than about 3 tool calls",
            "it repeats over a list of items (files, documents, links, PRs, hosts), however simple each one is",
            "it has two or more independent parts",
            "it changes the system (installs, uninstalls, upgrades)",
            "This applies equally to non-code work: lookups, reading or extracting from documents, research, writing.",
            "Keep your own scouting to 1–2 calls that size the job; once it shows a list or more work than that, stop and spawn with what you found (paths, ids), even if you have already started.",
            "Do it yourself only for a single short answer, or a step that strictly needs the previous result in your own context.",
            "Right after spawning, tell the user what you spawned.",
            "Your own part is splitting the work, combining the results and making the judgment calls.",
            "run it as a subtask with `-- <cmd>`",
            "`--agent ...`",
            "`--worktree <name>` whenever subtasks may edit the same files",
            "Split by independently checkable deliverables",
            "A subtask sees only its `--prompt`",
            "do not redo delegated work, but spot-check results that matter",
        ] {
            assert!(steward.contains(needle), "{agent}: missing {needle:?}");
        }
        // The old, vaguer wording is gone.
        assert!(!steward.contains("only when it takes just a few steps"), "{agent}: old rule left");
        // First in the guide: on the first instruction line (right after the header / context
        // line), before the spawn command and everything else.
        let line = steward[..rule_at].matches('\n').count();
        assert!(line <= 2, "{agent}: rule must come first (line {line}):\n{steward}");
        let spawn_at = steward.find("Spawn subtasks").expect("spawn instruction");
        assert!(rule_at < spawn_at, "{agent}: rule must precede the spawn instruction");
        for later in ["agstew status", "Completion rule"] {
            assert!(rule_at < steward.find(later).unwrap(), "{agent}: rule must precede {later:?}");
        }
        if agent == "claude" {
            assert!(rule_at < steward.find("Monitor").unwrap(), "claude: rule before Monitor");
        }
        assert!(!steward.to_lowercase().contains("at most"), "{agent}: no subtask limit");
        // How to put a decision in front of the user (stewards only).
        assert!(
            steward.contains("agstew notify raise --kind decision \"<one-line question>\"")
                && steward.contains("agstew notify ack <id> --reason")
                && steward.contains("`agstew notify list` shows the ids")
                && steward.contains("so do not raise those again")
                && steward.contains(
                    "If the user has turned notifications off, `raise` fails with \"not raised: the user turned notifications off\": then ask only in the chat."
                ),
            "{agent} steward guide lacks the notification sentence:\n{steward}"
        );
        let worker = context(&e, agent, &g, "g1.t9", Some(&s));
        assert!(!worker.contains("Delegation first"), "{agent} worker guide must not carry it");
        assert!(!worker.contains("[agstew] Main:"), "{agent} worker guide must not carry the reminder");
        assert!(!worker.contains("agstew notify"), "{agent} worker guide must not carry it");
    }
}

const REMINDER: &str = "[agstew] Main: spawn if this takes more than ~3 tool calls, repeats over a list, has independent parts or changes the system — code or not; scout with 1–2 calls at most, then delegate.";

/// Main's Claude gets a `UserPromptSubmit` hook (session `--settings`, no global config) that
/// adds one reminder line to every prompt; a worker's Claude has no such hook, and the hook
/// command itself prints nothing for a worker, outside agstew, or with the setting off.
pub fn claude_main_gets_a_per_prompt_delegation_reminder_workers_do_not() {
    let e = E2e::new("turn-reminder");
    let (g, s) = e.group_new("remind", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "worker", "--", "/bin/sh"]);
    e.send(&s, "claude '@print MAIN_UP'");
    e.wait_log(&s, "\nMAIN_UP");
    e.send(&w.id, "claude '@print WORKER_UP'");
    e.wait_log(&w.id, "\nWORKER_UP");
    let settings_of = |task: &str| -> Value {
        let inv = e.invocation_for("claude", task);
        let args: Vec<String> =
            inv["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
        let raw = args
            .iter()
            .position(|a| a == "--settings")
            .and_then(|i| args.get(i + 1))
            .unwrap_or_else(|| panic!("{task}: no --settings in {args:?}"));
        serde_json::from_str(raw).unwrap()
    };
    let main = settings_of(&s);
    let ups = &main["hooks"]["UserPromptSubmit"];
    assert_eq!(ups.as_array().map(Vec::len), Some(1), "[launch/main] one UserPromptSubmit entry: {main}");
    let cmd = ups[0]["hooks"][0]["command"].as_str().unwrap();
    assert!(cmd.ends_with("hook user-prompt-submit --agent claude"), "{cmd}");
    assert!(main["hooks"]["SessionStart"].is_array(), "[launch/main] SessionStart kept: {main}");
    let worker = settings_of(&w.id);
    assert!(worker["hooks"].get("UserPromptSubmit").is_none(), "[launch/worker] no reminder hook: {worker}");
    assert!(worker["hooks"]["SessionStart"].is_array(), "[launch/worker] SessionStart kept: {worker}");

    // The hook command, fed Claude's stdin like Claude does.
    let hook = |task: Option<(&str, Option<&str>)>, sock: &std::path::Path| -> String {
        use std::io::Write;
        let mut c = e.cmd();
        if let Some((tid, parent)) = task {
            c.env("AGSTEW_GROUP_ID", &g)
                .env("AGSTEW_TASK_ID", tid)
                .env("AGSTEW_ROLE", if parent.is_some() { "worker" } else { "steward" });
            if let Some(p) = parent {
                c.env("AGSTEW_PARENT_ID", p);
            }
        }
        c.env("AGSTEW_SOCKET", sock)
            .args(["hook", "user-prompt-submit", "--agent", "claude"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"session_id":"x","hook_event_name":"UserPromptSubmit","prompt":"uninstall foo"}"#)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "hook must never fail");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let sock = e.sock.clone();
    let out = hook(Some((&s, None)), &sock);
    assert_eq!(out.lines().count(), 1, "[hook/main] exactly one line: {out:?}");
    let j: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(j["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    assert_eq!(j["hookSpecificOutput"]["additionalContext"], REMINDER, "[hook/main]");
    // The same line every turn: it does not grow.
    assert_eq!(hook(Some((&s, None)), &sock), out, "[hook/main] does not accumulate");
    assert_eq!(hook(Some((&w.id, Some(&s))), &sock), "", "[hook/worker] nothing");
    assert_eq!(hook(None, &sock), "", "[hook/outside] nothing");

    // Off (TUI Settings / settings.json): nothing, and the choice is kept in settings.json.
    let set = |on: bool| {
        let resp = e.rpc(agstew_proto::RpcRequest::UpdateSettings {
            idle_threshold_ms: None,
            group_id: None,
            preferred_card_rows: None,
            theme: None,
            pin_new_tasks: None,
            blocked_escalation_ms: None,
            notifications_enabled: None,
            save_screen_history: None,
            delegation_reminder: Some(on),
            steward_picks_model: None,
            auto_approve: None,
        });
        match resp {
            agstew_proto::RpcResponse::Settings { settings } => assert_eq!(settings.delegation_reminder, on),
            other => panic!("{other:?}"),
        }
    };
    set(false);
    assert_eq!(hook(Some((&s, None)), &sock), "", "[hook/off] nothing");
    let file: Value =
        serde_json::from_slice(&std::fs::read(e.home.join(".agstew/settings.json")).unwrap()).unwrap();
    assert_eq!(file["delegation_reminder"], false, "[settings.json] off persisted: {file}");
    // Without a reachable daemon the hook reads that socket's settings file: settings.json next
    // to a socket outside ~/.agstew (never ~/.agstew/settings.json, the default socket's own),
    // else defaults to on.
    let gone = e.root.join("no-daemon.sock");
    assert_eq!(hook(Some((&s, None)), &gone), out, "[hook/no-daemon] ~/.agstew/settings.json is not this socket's");
    std::fs::write(e.root.join("settings.json"), r#"{"delegation_reminder":false}"#).unwrap();
    assert_eq!(hook(Some((&s, None)), &gone), "", "[hook/no-daemon] its settings.json says off");
    set(true);
    assert_eq!(hook(Some((&s, None)), &sock), out, "[hook/on again]");
    std::fs::remove_file(e.root.join("settings.json")).unwrap();
    assert_eq!(hook(Some((&s, None)), &gone), out, "[hook/no-daemon] default on");
}

/// OpenCode: Main's launch config (`OPENCODE_CONFIG_CONTENT`, never opencode's own config
/// directories) adds an agstew plugin under `<runtime>/context/`; a worker's does not. Run under
/// node with opencode's plugin hook contract, the plugin adds the reminder to the system prompt
/// once per request in Main's pane, nothing in a worker's or with the setting off.
pub fn opencode_main_gets_the_reminder_through_a_launch_only_plugin() {
    let e = E2e::new("opencode-reminder");
    let (g, s) = e.group_new("oc", None, &["/bin/sh"]);
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "worker", "--", "/bin/sh"]);
    e.send(&s, "OPENCODE_CONFIG_CONTENT='{\"plugin\":[\"user-plugin\"]}' opencode '@print OC_MAIN'");
    e.wait_log(&s, "\nOC_MAIN");
    e.send(&w.id, "opencode '@print OC_WORKER'");
    e.wait_log(&w.id, "\nOC_WORKER");
    let cfg = |task: &str| -> Value {
        let inv = e.invocation_for("opencode", task);
        serde_json::from_str(inv["opencode_config"].as_str().expect("OPENCODE_CONFIG_CONTENT")).unwrap()
    };
    let plugin_path = e.runtime_dir().join("context/agstew-opencode-delegation-reminder.js");
    let plugin_url = format!("file://{}", plugin_path.display());
    let main = cfg(&s);
    assert_eq!(
        main["plugin"],
        serde_json::json!(["user-plugin", plugin_url]),
        "[launch/main] the user's plugins kept, ours added once: {main}"
    );
    assert!(main["instructions"].is_array(), "[launch/main] guide kept: {main}");
    let worker = cfg(&w.id);
    assert!(worker.get("plugin").is_none(), "[launch/worker] no reminder plugin: {worker}");
    let src = std::fs::read_to_string(&plugin_path).unwrap();
    assert!(src.contains("\"chat.message\"") && src.contains("\"experimental.chat.system.transform\""), "{src}");
    assert!(src.contains("hook\", \"user-prompt-submit\", \"--agent\", \"opencode\""), "{src}");
    // Nothing written to opencode's own (global or project) config directories: the global one
    // holds only the suite's seeded `tui.json`, the others do not exist.
    let global: Vec<String> = std::fs::read_dir(e.home.join(".config/opencode"))
        .map(|d| d.flatten().map(|f| f.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    assert!(global.iter().all(|f| f == "tui.json"), "~/.config/opencode touched: {global:?}");
    for dir in [e.home.join(".opencode"), e.project.join(".opencode")] {
        assert!(!dir.exists(), "{} must not be created", dir.display());
    }

    // The hook command the plugin runs: the plain line for Main, nothing for a worker.
    let as_role = |c: &mut std::process::Command, task: &str, parent: Option<&str>| {
        c.env("AGSTEW_GROUP_ID", &g)
            .env("AGSTEW_TASK_ID", task)
            .env("AGSTEW_ROLE", if parent.is_some() { "worker" } else { "steward" });
        if let Some(p) = parent {
            c.env("AGSTEW_PARENT_ID", p);
        }
    };
    let hook = |task: &str, parent: Option<&str>| -> String {
        let mut c = e.cmd();
        as_role(&mut c, task, parent);
        let out = c.args(["hook", "user-prompt-submit", "--agent", "opencode"]).output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert_eq!(hook(&s, None), format!("{REMINDER}\n"), "[hook/main]");
    assert_eq!(hook(&w.id, Some(&s)), "", "[hook/worker]");

    // The plugin itself, driven the way opencode calls its hooks (needs node on PATH).
    let node = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p).map(|d| d.join("node")).find(|f| f.is_file())
    });
    let Some(node) = node else {
        eprintln!("opencode_main_gets_the_reminder_through_a_launch_only_plugin: node not on PATH, plugin run skipped");
        return;
    };
    let driver = e.script(
        "drive-plugin.mjs",
        r#"const mod = await import(process.argv[2]);
const hooks = await Object.values(mod)[0]({});
const turn = async (sid) => {
  await hooks["chat.message"]({ sessionID: sid }, { message: {}, parts: [] });
  const a = { system: ["base"] }, b = { system: ["base"] };
  await hooks["experimental.chat.system.transform"]({ sessionID: sid }, a);
  await hooks["experimental.chat.system.transform"]({ sessionID: sid }, a);
  await hooks["experimental.chat.system.transform"]({ sessionID: sid }, b);
  return [a.system, b.system];
};
console.log(JSON.stringify([await turn("s1"), await turn("s1")]));
"#,
    );
    let drive = |task: &str, parent: Option<&str>| -> Value {
        let mut c = std::process::Command::new(&node);
        c.env_clear();
        for (k, v) in e.cmd().get_envs() {
            if let Some(v) = v {
                c.env(k, v);
            }
        }
        as_role(&mut c, task, parent);
        let out = c.arg(&driver).arg(&plugin_url).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let once = serde_json::json!(["base", REMINDER]);
    // One line per request, the same on every turn (never accumulates).
    assert_eq!(drive(&s, None), serde_json::json!([[once, once], [once, once]]), "[plugin/main]");
    let none = serde_json::json!(["base"]);
    assert_eq!(drive(&w.id, Some(&s)), serde_json::json!([[none, none], [none, none]]), "[plugin/worker]");
    let resp = e.rpc(agstew_proto::RpcRequest::UpdateSettings {
        idle_threshold_ms: None,
        group_id: None,
        preferred_card_rows: None,
        theme: None,
        pin_new_tasks: None,
        blocked_escalation_ms: None,
        notifications_enabled: None,
        save_screen_history: None,
        delegation_reminder: Some(false),
        steward_picks_model: None,
        auto_approve: None,
    });
    assert!(matches!(resp, agstew_proto::RpcResponse::Settings { .. }), "{resp:?}");
    assert_eq!(drive(&s, None), serde_json::json!([[none, none], [none, none]]), "[plugin/off]");
}

/// Every worker guide carries the long-wait rule, worded with what its agent really has; the
/// steward guide only says workers already have it. The agstew route (a subtask's `exited`
/// event with its code, in the spawning worker's inbox) works as the guide says.
pub fn worker_guides_keep_long_waits_in_the_background() {
    let e = E2e::new("long-wait");
    let (g, s) = e.group_new("lw", None, &["/bin/sh"]);
    let common = [
        "Long waits (CI runs, release pipelines, builds or test suites that take minutes) must not block you:",
        "Cover both success and failure end states, and keep working or report in the meantime; if you report before the result, say what is still pending.",
    ];
    for agent in BUILTIN_AGENTS.iter().copied().chain(["shell"]) {
        let worker = context(&e, agent, &g, "g1.t9", Some(&s));
        for needle in common {
            assert!(worker.contains(needle), "{agent} worker: missing {needle:?}:\n{worker}");
        }
        let (own, not): (&[&str], &[&str]) = match agent {
            "claude" => (
                &["Bash tool's `run_in_background: true`", "`Monitor`", "select:Monitor"],
                &["Background Task", "agstew spawn --title"],
            ),
            "agy" => (
                &[
                    "Antigravity Background Task (`run_command` with `WaitMsBeforeAsync: 500`)",
                    "Reactive Wakeup",
                    // agy's terminal sandbox blocks the daemon socket.
                    "0. Antigravity's terminal sandbox blocks agstew's daemon socket",
                    "run EVERY `agstew` command with `run_command` and `BypassSandbox: true`, from the first try",
                    "(`WaitMsBeforeAsync: 500`, `BypassSandbox: true`)",
                ],
                &["run_in_background", "agstew spawn --title"],
            ),
            _ => (
                &["agstew spawn --title \"<what>\" -- sh -c '<cmd>'", "`event=exited` (with the exit code)", "`agstew inbox`"],
                &["run_in_background", "Background Task", "Monitor"],
            ),
        };
        for needle in own {
            assert!(worker.contains(needle), "{agent} worker: missing {needle:?}:\n{worker}");
        }
        for needle in not {
            assert!(!worker.contains(needle), "{agent} worker must not mention {needle:?}:\n{worker}");
        }
        // Still after the report-first rule.
        assert!(worker.find("IMPORTANT").unwrap() < worker.find("Long waits").unwrap(), "{agent}");
        let steward = context(&e, agent, &g, &s, None);
        assert!(!steward.contains("Long waits (CI runs"), "{agent} steward must not carry the worker rule");
        assert!(
            steward.contains("workers' own guides already tell them to keep long waits in the background, so you need not repeat that"),
            "{agent} steward lacks the long-wait note:\n{steward}"
        );
    }

    // The agstew route: a worker's own subtask exits non-zero; the worker's inbox says so.
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "worker", "--", "/bin/sh"]);
    let long = e.spawn(Some(as_task(&g, &w.id, Some(&s))), &["-t", "ci", "--", "sh", "-c", "sleep 0.3; exit 3"]);
    assert_eq!(long.parent_id.as_deref(), Some(w.id.as_str()));
    e.wait_until("exited event in the worker's inbox", || {
        e.peek(&w.id).iter().any(|m| m.from_task_id == long.id && format!("{m:?}").contains("code 3"))
    });
}

/// Every steward guide (each agent, and the generic one a shell Main gets) states, right after
/// the spawn command, what `--prompt` without `--agent` runs and when a prompt is refused, so
/// Main never relies on a prompt a plain shell would drop.
pub fn steward_guides_explain_how_spawn_picks_the_agent() {
    let e = E2e::new("spawn-rule");
    let (g, s) = e.group_new("spawn-rule", None, &["/bin/sh"]);
    for agent in BUILTIN_AGENTS.iter().copied().chain(["shell"]) {
        let steward = context(&e, agent, &g, &s, None);
        let spawn_at = steward
            .find("[--worktree <name>] [-- <cmd>]`. Without `--agent`")
            .unwrap_or_else(|| panic!("{agent}: the rule must follow the spawn command:\n{steward}"));
        let rule = &steward[spawn_at..];
        for needle in [
            "Without `--agent`, a subtask spawned with `--prompt` runs the agent you are running yourself (its parent's).",
            "A `--prompt` needs an agent: a spawn that would start a plain shell with it (`--agent shell`, a `-- <cmd>`, or no `--agent` while you run in a plain shell) is refused with an error and creates nothing",
            "for a command, pass `-- <cmd>` without `--prompt`",
            "names the `agent=` that runs",
        ] {
            assert!(rule.contains(needle), "{agent}: missing {needle:?}");
        }
    }
}

/// Every steward guide tells Main how to interactively ask the user when a subtask is blocked on
/// a user decision: each built-in agent names its verified native multiple-choice tool (with a
/// numbered-options chat fallback), while custom/shell stewards present numbered options in chat,
/// all alongside `agstew notify raise --kind decision` and forwarding via `agstew reply <id>`.
pub fn steward_guides_use_native_ask_human_tool_on_subtask_block() {
    let e = E2e::new("ask-human-guide");
    let (g, s) = e.group_new("ask-human", None, &["/bin/sh"]);

    // Register a custom declarative agent in the hermetic HOME to verify custom fallback too.
    let custom_dir = e.home.join(".agstew/agents");
    std::fs::create_dir_all(&custom_dir).unwrap();
    std::fs::write(
        custom_dir.join("myagent.json"),
        r#"{"id":"myagent","binary":"myagent"}"#,
    )
    .unwrap();

    let native_tools = [
        ("agy", "ask_question"),
        ("claude", "AskUserQuestion"),
        ("codex", "request_user_input"),
        ("opencode", "question"),
    ];

    for (agent, tool) in native_tools {
        let steward = context(&e, agent, &g, &s, None);
        for needle in [
            "Blocked subtasks needing a user decision:",
            "status=blocked",
            "agstew notify raise --kind decision",
            &format!("invoke your native `{tool}` tool with concrete multiple-choice options"),
            &format!("fall back to clear numbered options in chat if `{tool}` is unavailable"),
            "agstew reply <id>",
        ] {
            assert!(steward.contains(needle), "{agent} steward missing {needle:?}:\n{steward}");
        }
        for (_, other_tool) in native_tools.iter().filter(|(id, _)| *id != agent) {
            assert!(
                !steward.contains(&format!("`{other_tool}`")),
                "{agent} steward must not mention {other_tool:?}:\n{steward}"
            );
        }
        let worker = context(&e, agent, &g, "g1.t9", Some(&s));
        assert!(
            !worker.contains("Blocked subtasks needing a user decision"),
            "{agent} worker must not carry the steward ask-human rule:\n{worker}"
        );
    }

    for fallback in ["shell", "myagent"] {
        let steward = context(&e, fallback, &g, &s, None);
        for needle in [
            "Blocked subtasks needing a user decision:",
            "agstew notify raise --kind decision",
            "present clear numbered options in chat",
            "agstew reply <id>",
        ] {
            assert!(steward.contains(needle), "{fallback} steward missing {needle:?}:\n{steward}");
        }
        for (_, tool) in native_tools {
            assert!(
                !steward.contains(&format!("`{tool}`")),
                "{fallback} steward must not mention vendor tool {tool:?}:\n{steward}"
            );
        }
        let worker = context(&e, fallback, &g, "g1.t9", Some(&s));
        assert!(
            !worker.contains("Blocked subtasks needing a user decision"),
            "{fallback} worker must not carry the steward ask-human rule:\n{worker}"
        );
    }
}

/// Enabling `auto_approve` injects each agent's auto-approve flag / config on newly spawned
/// tasks (agy/claude `--dangerously-skip-permissions`, codex `--dangerously-bypass-approvals-and-sandbox`,
/// opencode `permission: "allow"`) and persists in `settings.json`; off by default.
pub fn auto_approve_setting_applies_to_newly_spawned_agents() {
    let e = E2e::new("auto-approve");
    let (g, s) = e.group_new("aa", None, &["/bin/sh"]);

    let set = |on: bool| {
        let resp = e.rpc(agstew_proto::RpcRequest::UpdateSettings {
            idle_threshold_ms: None,
            group_id: None,
            preferred_card_rows: None,
            theme: None,
            pin_new_tasks: None,
            blocked_escalation_ms: None,
            notifications_enabled: None,
            save_screen_history: None,
            delegation_reminder: None,
            steward_picks_model: None,
            auto_approve: Some(on),
        });
        match resp {
            agstew_proto::RpcResponse::Settings { settings } => assert_eq!(settings.auto_approve, on),
            other => panic!("{other:?}"),
        }
    };

    // Off by default: spawning claude/codex/agy/opencode does not pass auto-approve flags.
    let c_off = e.spawn(Some(as_task(&g, &s, None)), &["-t", "c-off", "--agent", "claude", "--prompt", "@print C_OFF"]);
    e.wait_log(&c_off.id, "C_OFF");
    let inv = e.invocation_for("claude", &c_off.id);
    let args: Vec<&str> = inv["args"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(!args.contains(&"--dangerously-skip-permissions"), "[off/claude] {args:?}");

    // Turn on and verify all four built-in agents.
    set(true);
    let file: Value =
        serde_json::from_slice(&std::fs::read(e.home.join(".agstew/settings.json")).unwrap()).unwrap();
    assert_eq!(file["auto_approve"], true, "[settings.json] persisted: {file}");

    for (agent, expected_flag) in [
        ("agy", "--dangerously-skip-permissions"),
        ("claude", "--dangerously-skip-permissions"),
        ("codex", "--dangerously-bypass-approvals-and-sandbox"),
    ] {
        let marker = format!("AA_{}", agent.to_ascii_uppercase());
        let t = e.spawn(
            Some(as_task(&g, &s, None)),
            &["-t", agent, "--agent", agent, "--prompt", &format!("@print {marker}")],
        );
        e.wait_log(&t.id, &marker);
        let inv = e.invocation_for(agent, &t.id);
        let args: Vec<&str> = inv["args"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        assert!(args.contains(&expected_flag), "[on/{agent}] missing {expected_flag} in {args:?}");
    }

    let oc = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "opencode", "--agent", "opencode", "--prompt", "@print AA_OPENCODE"],
    );
    e.wait_log(&oc.id, "AA_OPENCODE");
    let oc_inv = e.invocation_for("opencode", &oc.id);
    let cfg: Value = serde_json::from_str(oc_inv["opencode_config"].as_str().expect("OPENCODE_CONFIG_CONTENT")).unwrap();
    assert_eq!(cfg["permission"], "allow", "[on/opencode] {cfg}");
    assert!(cfg["instructions"].is_array(), "[on/opencode] guide preserved: {cfg}");
}

/// `steward_picks_model` is on by default: Main's guide includes model/effort sizing guidance
/// (workers never get it), toggling it off removes that guidance and persists in `settings.json`,
/// and explicit `--model`/`--effort` flags on `agstew spawn` always work across all four built-in
/// agents (while failing cleanly for plain shells / `-- <cmd>`).
pub fn steward_picks_model_setting_and_spawn_model_effort_flags() {
    let e = E2e::new("steward-picks-model");
    let (g, s) = e.group_new("spm", None, &["/bin/sh"]);

    // Default ON: Steward guide has model & effort sizing; worker guide does not.
    let steward_ctx = context(&e, "claude", &g, &s, None);
    assert!(
        steward_ctx.contains("Model & effort sizing:") && steward_ctx.contains("[--model <model>] [--effort <level>]"),
        "[default/steward] missing model/effort guidance:\n{steward_ctx}"
    );
    let worker_ctx = context(&e, "claude", &g, "g1.t99", Some(&s));
    assert!(
        !worker_ctx.contains("Model & effort sizing:"),
        "[default/worker] worker must not get steward model sizing:\n{worker_ctx}"
    );

    // Toggle off via RPC -> persisted to settings.json -> omitted from Steward guide.
    let resp = e.rpc(agstew_proto::RpcRequest::UpdateSettings {
        idle_threshold_ms: None,
        group_id: None,
        preferred_card_rows: None,
        theme: None,
        pin_new_tasks: None,
        blocked_escalation_ms: None,
        notifications_enabled: None,
        save_screen_history: None,
        delegation_reminder: None,
        steward_picks_model: Some(false),
        auto_approve: None,
    });
    match resp {
        agstew_proto::RpcResponse::Settings { settings } => assert!(!settings.steward_picks_model),
        other => panic!("{other:?}"),
    }
    let file: Value =
        serde_json::from_slice(&std::fs::read(e.home.join(".agstew/settings.json")).unwrap()).unwrap();
    assert_eq!(file["steward_picks_model"], false, "[settings.json] persisted: {file}");

    let steward_off = context(&e, "claude", &g, &s, None);
    assert!(
        !steward_off.contains("Model & effort sizing:"),
        "[off/steward] model/effort sizing should be omitted when off:\n{steward_off}"
    );

    // Explicit --model / --effort still work even when steward_picks_model is off.
    for (agent, model, effort) in [
        ("claude", "sonnet", "low"),
        ("agy", "gemini-4-neon-low", "medium"),
        ("codex", "gpt-6.3-astra", "high"),
        ("opencode", "anthropic/claude-sonnet", "high"),
    ] {
        let marker = format!("ME_{}", agent.to_ascii_uppercase());
        let t = e.spawn(
            Some(as_task(&g, &s, None)),
            &[
                "-t",
                agent,
                "--agent",
                agent,
                "--model",
                model,
                "--effort",
                effort,
                "--prompt",
                &format!("@print {marker}"),
            ],
        );
        assert_eq!(t.model.as_deref(), Some(model), "[{agent}] TaskInfo.model");
        assert_eq!(t.effort.as_deref(), Some(effort), "[{agent}] TaskInfo.effort");
        e.wait_log(&t.id, &marker);
        let inv = e.invocation_for(agent, &t.id);
        let args: Vec<&str> = inv["args"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
        match agent {
            "claude" | "agy" => {
                assert!(args.windows(2).any(|w| w == ["--model", model]), "[{agent}] {args:?}");
                assert!(args.windows(2).any(|w| w == ["--effort", effort]), "[{agent}] {args:?}");
            }
            "codex" => {
                assert!(args.windows(2).any(|w| w == ["-m", model]), "[codex] {args:?}");
                let has_effort = args
                    .windows(2)
                    .any(|w| w == ["-c", &format!("model_reasoning_effort=\"{effort}\"")] || w == ["--effort", effort]);
                assert!(has_effort, "[codex] {args:?}");
            }
            "opencode" => {
                assert!(args.windows(2).any(|w| w == ["--model", model]), "[opencode] {args:?}");
            }
            _ => unreachable!(),
        }
    }

    // Plain shell and `-- <cmd>` refuse --model / --effort and create no task.
    let task_count = || match e.rpc(agstew_proto::RpcRequest::GetState {
        group_id: Some(g.clone()),
    }) {
        agstew_proto::RpcResponse::State { groups, .. } => {
            groups.first().map(|grp| grp.tasks.len()).unwrap_or(0)
        }
        other => panic!("{other:?}"),
    };
    let before = task_count();
    for bad in [
        &["spawn", "-g", g.as_str(), "-t", "bad1", "--agent", "shell", "--model", "sonnet"][..],
        &["spawn", "-g", g.as_str(), "-t", "bad2", "--effort", "low", "--", "/bin/echo", "hi"][..],
    ] {
        let out = e.cmd().args(bad).output().unwrap();
        assert!(!out.status.success(), "[bad] expected failure for {bad:?}");
    }
    assert_eq!(task_count(), before, "[bad] refused spawns must not create tasks");
}

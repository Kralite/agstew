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
            .find("When to spawn vs. do it yourself")
            .unwrap_or_else(|| panic!("{agent} steward guide lacks the delegation rule:\n{steward}"));
        for needle in [
            "assess before you start. If the task holds two or more pieces of work that do not depend on each other, or you expect to keep working yourself for more than a few minutes in a row, spawn subtasks to run in parallel by default",
            "keep to splitting the work, combining the results and making the judgment calls yourself",
            "right after spawning, tell the user what you spawned",
            "Do it yourself only when it takes just a few steps, or when each step strictly depends on the result of the one before",
            "Split by independently checkable deliverables",
            "A subtask sees only its `--prompt`",
            "`--worktree <name>` whenever subtasks may edit the same files",
        ] {
            assert!(steward.contains(needle), "{agent}: missing {needle:?}");
        }
        // Placed with (before) the spawn instruction, and no concurrency cap is imposed.
        let spawn_at = steward.find("Spawn subtasks").expect("spawn instruction");
        assert!(rule_at < spawn_at, "{agent}: rule must precede the spawn instruction");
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
        assert!(!worker.contains("When to spawn vs. do it yourself"), "{agent} worker guide must not carry it");
        assert!(!worker.contains("agstew notify"), "{agent} worker guide must not carry it");
    }
}

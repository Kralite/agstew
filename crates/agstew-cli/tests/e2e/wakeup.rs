//! Cross-agent wakeup: one agent type orchestrating another, each steward using its own native
//! wakeup mechanism as instructed by its injected guide:
//!
//! | steward  | wakeup mechanism                                   | worker   |
//! |----------|----------------------------------------------------|----------|
//! | claude   | `Monitor` streaming `agstew watch`                 | agy      |
//! | agy      | Background Task `agstew wait --any` (re-armed)     | codex    |
//! | codex    | blocking `agstew wait --any --timeout` loop        | opencode |
//! | opencode | blocking `agstew wait --any --timeout` loop        | claude   |
//!
//! The ring puts every built-in agent in both roles. Each scenario: the user asks the steward to
//! delegate; the steward spawns the worker (`--agent W --prompt`), the worker reports `blocked`
//! and parks in `agstew wait`; the steward wakes, checks `waiting_mailbox`, `reply`s through the
//! mailbox; the worker resumes and reports `done`; the steward wakes again, `send`s a follow-up
//! (encoded with the *worker's* submit key) and asks it to exit; the steward finally wakes on the
//! exit event (Claude's Monitor additionally closes by itself).

use crate::support::{as_task, runner::Test, E2e, BUILTIN_AGENTS, CUSTOM_AGENT};
use agstew_proto::TaskStatus;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "wakeup";
        claude_steward_monitors_agy_worker,
        agy_steward_background_task_wakes_on_codex_worker,
        codex_steward_blocking_wait_loop_drives_opencode_worker,
        opencode_steward_blocking_wait_loop_drives_claude_worker,
        direct_send_full_mesh_between_all_agents,
        reply_auto_forward_uses_the_target_agents_submit_key,
    ]
}

fn wake_via(steward: &str) -> &'static str {
    match steward {
        "claude" => "monitor",
        "agy" => "background",
        _ => "blocking",
    }
}

fn delegation_scenario(steward: &str, worker: &str) {
    let e = E2e::new(&format!("wake-{steward}-{worker}"));
    let (g, s) = e.group_new(&format!("{steward}-lead"), Some(steward), &[]);
    e.wait_log(&s, &format!("[fake:{steward}] READY task={s} role=steward"));

    let worker_script = e.script(
        "worker.sh",
        r#"agstew update --status working --summary "analyzing options"
agstew report --status blocked "Q from $AGSTEW_TASK_ID: option A or B?"
ANSWER=$(agstew wait --timeout 60)
echo "GOT_ANSWER: $ANSWER"
agstew report --status done "finished with $(printf '%s' "$ANSWER" | sed 's/.*| //')""#,
    );

    // The steward's "reasoning" on wakeup. Before replying it checks `waiting_mailbox=true`
    // exactly as its injected guide instructs (avoids racing the worker's `agstew wait`).
    let rearm = match steward {
        "agy" => "@background agstew wait --any",
        "claude" => "",
        _ => "@block agstew wait --any --timeout 60",
    };
    let handler = e.script(
        "steward-wake.sh",
        &format!(
            r#"printf '%s\n' "$AGSTEW_E2E_EVENT" | while IFS= read -r line; do
  from=$(printf '%s' "$line" | sed -n 's/.*from=\([a-z0-9.]*\)(.*/\1/p')
  case "$line" in
    *event=report*status=blocked*)
      i=0; until agstew status "$from" | grep -q 'waiting_mailbox=true'; do i=$((i+1)); [ $i -gt 200 ] && break; sleep 0.05; done
      agstew reply "$from" "Use option B" >/dev/null && echo "STEWARD_REPLIED $from" ;;
    *event=report*status=done*)
      echo "STEWARD_SAW_DONE $from"
      agstew send "$from" "@print FOLLOWUP_OK" >/dev/null
      agstew send "$from" "@exit 0" >/dev/null ;;
    *event=exited*) echo "STEWARD_SAW_EXIT $from" ;;
  esac
done
case "$AGSTEW_E2E_EVENT" in *event=exited*) ;; *) [ -n "{rearm}" ] && echo "{rearm}" ;; esac"#
        ),
    );

    let spawn = format!(r#"agstew spawn -t "{worker} worker" --agent {worker} --prompt "sh {worker_script}""#);
    let turn = match steward {
        "claude" => format!("@on-wake sh {handler}\n@monitor agstew watch\n{spawn}"),
        "agy" => format!("@on-wake sh {handler}\n{spawn}\n@background agstew wait --any"),
        _ => format!("@on-wake sh {handler}\n{spawn}\n@block agstew wait --any --timeout 60"),
    };
    // The user types the delegation request into the steward (with the steward's submit key).
    e.send(&s, &turn);

    let steward_logs = e.wait_log(&s, "STEWARD_SAW_EXIT ");
    let wt = e
        .group(&g)
        .tasks
        .into_iter()
        .find(|t| t.title == format!("{worker} worker"))
        .expect("worker task spawned by the steward");
    let w = wt.id.as_str();
    assert_eq!(wt.agent_id.as_deref(), Some(worker));
    assert_eq!(wt.parent_id.as_deref(), Some(s.as_str()));

    for needle in [
        format!("STEWARD_REPLIED {w}"),
        format!("STEWARD_SAW_DONE {w}"),
        format!("STEWARD_SAW_EXIT {w}"),
        format!("[fake:{steward}] WAKE via={}", wake_via(steward)),
    ] {
        assert!(steward_logs.contains(&needle), "steward log missing {needle:?}:\n{steward_logs}");
    }
    if steward == "claude" {
        // `agstew watch` exits by itself once the last worker is gone → Monitor closes in lockstep.
        e.wait_log(&s, "[fake:claude] MONITOR_CLOSED code=0");
    }

    let wl = e.logs(w);
    assert!(wl.contains("GOT_ANSWER: [seq="), "worker resumed via mailbox:\n{wl}");
    assert!(wl.contains(&format!("event=reply from={s}")) && wl.contains("| Use option B"), "{wl}");
    assert!(!wl.contains(&format!("[fake:{worker}] SUBMIT: Use option B")), "reply must not be typed into the PTY");
    assert!(wl.contains(&format!("[fake:{worker}] SUBMIT: @print FOLLOWUP_OK")), "follow-up via worker's key:\n{wl}");
    assert!(wl.contains("\nFOLLOWUP_OK"));
    assert!(wl.contains(&format!("[fake:{worker}] EXIT code=0")));

    let inv = e.invocation_for(worker, w);
    assert_eq!((inv["role"].as_str(), inv["parent_id"].as_str()), (Some("worker"), Some(s.as_str())));
    let done = e.wait_task(w, "worker exited", |t| !t.alive);
    assert_eq!((done.status, done.exit_code), (TaskStatus::Done, Some(0)));
    assert_eq!(done.agent_id.as_deref(), Some(worker));
    assert!(e.peek(&s).is_empty(), "steward consumed every event: {:#?}", e.peek(&s));
}

pub fn claude_steward_monitors_agy_worker() {
    delegation_scenario("claude", "agy");
}

pub fn agy_steward_background_task_wakes_on_codex_worker() {
    delegation_scenario("agy", "codex");
}

pub fn codex_steward_blocking_wait_loop_drives_opencode_worker() {
    delegation_scenario("codex", "opencode");
}

pub fn opencode_steward_blocking_wait_loop_drives_claude_worker() {
    delegation_scenario("opencode", "claude");
}

/// Every agent sends a direct message (`agstew send`) to every other agent's PTY from inside its
/// own turn. Each delivery must use the *receiver's* submit key (cmd+enter, meta+enter,
/// ctrl+enter, `ctrl+x ctrl+s` chord, plain Enter) — a wrong key would leave it unsubmitted.
pub fn direct_send_full_mesh_between_all_agents() {
    let e = E2e::new("send-mesh");
    let (g, s) = e.group_new("mesh", None, &["/bin/sh"]);
    let mut agents: Vec<(&str, String)> = Vec::new();
    for agent in BUILTIN_AGENTS.iter().copied().chain([CUSTOM_AGENT]) {
        let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", agent, "--agent", agent]);
        e.wait_log(&t.id, &format!("[fake:{agent}] READY"));
        agents.push((agent, t.id));
    }
    for (from, from_id) in &agents {
        let turn: Vec<String> = agents
            .iter()
            .filter(|(to, _)| to != from)
            .map(|(to, to_id)| format!(r#"agstew send {to_id} "@print MESH_{from}_TO_{to}""#))
            .collect();
        // All senders fire concurrently: deliveries into the same PTY must not interleave.
        e.send(from_id, &turn.join("\n"));
    }
    for (to, to_id) in &agents {
        let logs = e.wait_log(to_id, &format!("[fake:{to}] TURN {} END", 1 + agents.len() - 1));
        for (from, _) in agents.iter().filter(|(f, _)| f != to) {
            assert!(logs.contains(&format!("\nMESH_{from}_TO_{to}")), "{from} → {to} not delivered:\n{logs}");
        }
        assert!(!logs.contains("NEWLINE"), "{to} received a non-submit Enter:\n{logs}");
    }
}

/// `reply` to a live agent that is *not* waiting on its mailbox falls back to typing into its
/// PTY — and must then use that agent's submit key, just like `send`.
pub fn reply_auto_forward_uses_the_target_agents_submit_key() {
    let e = E2e::new("reply-fwd");
    let (g, s) = e.group_new("fwd", Some("agy"), &[]);
    for agent in ["claude", "opencode"] {
        let t = e.spawn(Some(as_task(&g, &s, None)), &["-t", agent, "--agent", agent]);
        e.wait_log(&t.id, &format!("[fake:{agent}] READY"));
        let out = e.ok_as(Some(as_task(&g, &s, None)), &["reply", &t.id, "@print FORWARDED_REPLY"]);
        assert!(out.contains("auto-delivered to PTY stdin"), "{out}");
        e.wait_log(&t.id, &format!("[fake:{agent}] SUBMIT: @print FORWARDED_REPLY"));
        e.wait_log(&t.id, "\nFORWARDED_REPLY");
    }
}

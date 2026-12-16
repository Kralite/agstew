//! Codex steward wakeup through `codex queue`: the daemon pushes one `[agstew event] ...` line
//! into the steward's thread on a mailbox event (the Codex counterpart of Claude Code's
//! `Monitor` on `agstew watch`), coalesced until the steward reads its inbox, with the real
//! binary and no `-c` overrides; the steward guide says so only when the installed codex has
//! `queue`. The fake codex's `queue` subcommand (`$AGSTEW_E2E_CODEX_QUEUE`) records every call.

use crate::support::{as_task, runner::Test, E2e};
use serde_json::Value;
use std::time::Duration;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "codex_queue";
        codex_steward_is_woken_by_queue_and_wakes_coalesce,
        codex_queue_failure_falls_back_and_is_logged,
        codex_without_queue_keeps_the_wait_guide_and_never_queues,
        queue_wake_switched_off_keeps_the_wait_guide,
        codex_queue_through_the_shim_gets_no_overrides,
    ]
}

const QUEUE_STEP: &str = "Wakeups are automatic";
const WAIT_STEP: &str = "agstew wait --any --timeout 300";
const PLAIN_RULE: &str = agstew_core::agents::codex::PLAIN_AGSTEW_COMMANDS_RULE;

fn queue_calls(e: &E2e) -> Vec<Value> {
    std::fs::read_to_string(e.record_dir.join("codex-queue.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn daemon_log(e: &E2e) -> String {
    std::fs::read_to_string(e.runtime_dir().join("logs/daemon.log")).unwrap_or_default()
}

/// The guide the steward's direct launch carried (`-c developer_instructions=<json>`).
fn launch_guide(e: &E2e, s: &str) -> String {
    let inv = e.invocation_for("codex", s);
    let args: Vec<String> = serde_json::from_value(inv["args"].clone()).unwrap();
    let raw = args
        .iter()
        .find_map(|a| a.strip_prefix("developer_instructions="))
        .expect("codex launched with developer_instructions");
    serde_json::from_str(raw).unwrap()
}

/// `agstew context --agent codex` as the steward.
fn context_guide(e: &E2e, g: &str, s: &str) -> String {
    let out = e
        .cmd()
        .env("AGSTEW_GROUP_ID", g)
        .env("AGSTEW_TASK_ID", s)
        .env("AGSTEW_ROLE", "steward")
        .args(["context", "--agent", "codex"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A codex steward that ran `agstew status` (so the daemon knows its thread id) and whose
/// "reasoning" on a queued wakeup is `handler`. Returns `(group, steward, thread id)`.
fn codex_steward(e: &E2e, handler: &str) -> (String, String, String) {
    let (g, s) = e.group_new("cq", Some("codex"), &[]);
    e.wait_log(&s, &format!("[fake:codex] READY task={s} role=steward"));
    e.send(&s, &format!("@on-wake sh {handler}\nagstew status >/dev/null"));
    let t = e.wait_task(&s, "thread id known", |t| t.agent_session.is_some());
    let sess = t.agent_session.unwrap();
    assert_eq!(sess.agent, "codex");
    (g, s, sess.id)
}

/// A shell worker of `s` that reports `blocked` twice in a row and `done`, then waits for the
/// file `go` before exiting (code 0).
fn reporting_worker(e: &E2e, g: &str, s: &str, go: &str) -> String {
    let script = e.script(
        "reporter.sh",
        &format!(
            "agstew report --status running \"step one\"\nagstew report --status running \"step two\"\nagstew report --status done \"all done\"\nwhile [ ! -f {go} ]; do sleep 0.1; done"
        ),
    );
    e.spawn(Some(as_task(g, s, None)), &["-t", "reporter", "--", "/bin/sh", &script]).id
}

pub fn codex_steward_is_woken_by_queue_and_wakes_coalesce() {
    let e = E2e::builder("cq-wake").env("AGSTEW_E2E_CODEX_QUEUE", "ok").build();
    // First wake: the steward stays "busy" (does not read its inbox). Later wakes: it reads.
    let first = e.root.join("first-wake-seen");
    let handler = e.script(
        "wake.sh",
        &format!(
            "if [ -f {f} ]; then agstew inbox >/dev/null && echo INBOX_READ; else touch {f}; echo FIRST_WAKE_BUSY; fi",
            f = first.display()
        ),
    );
    let (g, s, thread) = codex_steward(&e, &handler);

    // The guide (direct launch and `agstew context`) says wakeups are pushed.
    for guide in [launch_guide(&e, &s), context_guide(&e, &g, &s)] {
        assert!(guide.contains(QUEUE_STEP) && guide.contains("`[agstew event]`"), "{guide}");
        assert!(!guide.contains(WAIT_STEP), "{guide}");
        assert!(guide.contains(&format!("\n6. {PLAIN_RULE}")), "{guide}");
    }

    let go = e.root.join("go");
    let w = reporting_worker(&e, &g, &s, &go.display().to_string());
    // Three reports arrive; only one wake is pushed (the steward has not read its inbox).
    e.wait_until("three reports in the steward's mailbox", || e.peek(&s).len() >= 3);
    e.wait_log(&s, "[fake:codex] WAKE via=queue: [agstew event]");
    e.wait_log(&s, "FIRST_WAKE_BUSY");
    std::thread::sleep(Duration::from_millis(1500));
    let calls = queue_calls(&e);
    assert_eq!(calls.len(), 1, "coalesced to one push: {calls:#?}");
    let c = &calls[0];
    assert_eq!(c["thread"], thread.as_str());
    let msg = c["message"].as_str().unwrap();
    assert!(msg.starts_with(&format!("[agstew event] {w} (reporter) report status=running: step one")), "{msg}");
    assert!(msg.contains("`agstew inbox`") && !msg.contains('\n'), "{msg}");
    // The real binary, no `-c developer_instructions` override, not through the shim, no `--resume`.
    let args: Vec<String> = serde_json::from_value(c["args"].clone()).unwrap();
    assert_eq!(args, ["queue", "--thread", thread.as_str(), "--message", msg]);
    assert!(c["shim_guard"].is_null(), "{c}");
    assert!(daemon_log(&e).contains(&format!("codex wake queued for {s}")), "{}", daemon_log(&e));

    // The steward reads its inbox: the next event pushes again.
    e.send(&s, "agstew inbox >/dev/null");
    e.wait_until("inbox read", || e.peek(&s).is_empty());
    std::fs::write(&go, "").unwrap();
    e.wait_until("a second push for the exit event", || queue_calls(&e).len() == 2);
    let second = queue_calls(&e)[1]["message"].as_str().unwrap().to_string();
    assert!(second.starts_with(&format!("[agstew event] {w} (reporter) exited")), "{second}");
    e.wait_log(&s, "INBOX_READ");
    e.wait_until("exit event consumed by the woken turn", || e.peek(&s).is_empty());
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(queue_calls(&e).len(), 2, "{:#?}", queue_calls(&e));
}

pub fn codex_queue_failure_falls_back_and_is_logged() {
    let e = E2e::builder("cq-fail").env("AGSTEW_E2E_CODEX_QUEUE", "fail").build();
    let handler = e.script("wake.sh", "echo SHOULD_NOT_WAKE");
    let (g, s, _) = codex_steward(&e, &handler);
    // `queue --help` works, so the guide promises pushed wakeups ...
    assert!(context_guide(&e, &g, &s).contains(QUEUE_STEP));
    let w = e.spawn(Some(as_task(&g, &s, None)), &["-t", "w", "--", "/bin/sh", "-c", "agstew report --status running one; sleep 30"]).id;
    // ... but the queue call fails: logged, the event stays unread in the mailbox, and the
    // failed push does not hold back the next event's push.
    e.wait_until("failure logged", || daemon_log(&e).contains(&format!("codex wake for {s} not sent")));
    assert!(daemon_log(&e).contains("exited with"), "{}", daemon_log(&e));
    assert!(e.peek(&s).iter().any(|m| m.from_task_id == w), "{:#?}", e.peek(&s));
    assert_eq!(queue_calls(&e).len(), 1);
    e.spawn(Some(as_task(&g, &s, None)), &["-t", "w2", "--", "/bin/sh", "-c", "agstew report --status running two; sleep 30"]);
    e.wait_until("second attempt for the next event", || queue_calls(&e).len() >= 2);
    assert!(!e.logs(&s).contains("SHOULD_NOT_WAKE"));
}

pub fn codex_without_queue_keeps_the_wait_guide_and_never_queues() {
    // No `AGSTEW_E2E_CODEX_QUEUE`: an older codex whose `queue --help` is its main help.
    let e = E2e::new("cq-missing");
    let handler = e.script("wake.sh", "echo SHOULD_NOT_WAKE");
    let (g, s, _) = codex_steward(&e, &handler);
    for guide in [launch_guide(&e, &s), context_guide(&e, &g, &s)] {
        assert!(guide.contains(WAIT_STEP), "{guide}");
        assert!(!guide.contains(QUEUE_STEP) && !guide.contains("[agstew event]"), "{guide}");
        assert!(guide.contains(&format!("\n6. {PLAIN_RULE}")), "{guide}");
    }
    e.spawn(Some(as_task(&g, &s, None)), &["-t", "w", "--", "/bin/sh", "-c", "agstew report --status running one"]);
    e.wait_until("fallback logged", || daemon_log(&e).contains("has no `queue` subcommand"));
    assert!(queue_calls(&e).is_empty(), "{:#?}", queue_calls(&e));
    assert!(!e.peek(&s).is_empty(), "the event waits in the mailbox");
}

pub fn queue_wake_switched_off_keeps_the_wait_guide() {
    let e = E2e::builder("cq-off")
        .env("AGSTEW_E2E_CODEX_QUEUE", "ok")
        .env("AGSTEW_CODEX_QUEUE_WAKE", "0")
        .build();
    let handler = e.script("wake.sh", "echo SHOULD_NOT_WAKE");
    let (g, s, _) = codex_steward(&e, &handler);
    assert!(launch_guide(&e, &s).contains(WAIT_STEP));
    assert!(!context_guide(&e, &g, &s).contains(QUEUE_STEP));
    e.spawn(Some(as_task(&g, &s, None)), &["-t", "w", "--", "/bin/sh", "-c", "agstew report --status running one"]);
    e.wait_until("report delivered", || !e.peek(&s).is_empty());
    std::thread::sleep(Duration::from_millis(800));
    assert!(queue_calls(&e).is_empty(), "{:#?}", queue_calls(&e));
}

pub fn codex_queue_through_the_shim_gets_no_overrides() {
    let e = E2e::builder("cq-shim").env("AGSTEW_E2E_CODEX_QUEUE", "ok").build();
    let (g, s) = e.group_new("shim", None, &["/bin/sh"]);
    // `codex queue` typed in a pane goes through the codex shim: a passthrough subcommand, so
    // no `-c developer_instructions` (codex refuses to queue with config overrides).
    let t = e.spawn(
        Some(as_task(&g, &s, None)),
        &["-t", "q", "--", "/bin/sh", "-c", "codex queue --thread T-9 --message via-shim"],
    );
    e.wait_until("queue call recorded", || !queue_calls(&e).is_empty());
    let c = &queue_calls(&e)[0];
    let args: Vec<String> = serde_json::from_value(c["args"].clone()).unwrap();
    assert_eq!(args, ["queue", "--thread", "T-9", "--message", "via-shim"]);
    assert_eq!(c["task_id"], t.id.as_str());
    // Passthrough: not registered as the pane's foreground agent.
    let info = e.wait_task(&t.id, "exited", |t| !t.alive);
    assert_ne!(info.agent_id.as_deref(), Some("codex"));
}

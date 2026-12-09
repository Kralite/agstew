//! Multi-level delegation and peer-to-peer wakeups:
//! subtask → sub-subtask chains, sibling ↔ sibling wakeups, `wait --all` scoping and
//! cross-WorkGroup isolation.

use crate::support::{as_task, runner::Test, E2e};
use agstew_proto::TaskStatus;
use std::time::Duration;

pub fn tests() -> Vec<Test> {
    crate::e2e_tests![
        "nested";
        three_level_chain_routes_every_event_to_the_direct_parent,
        sibling_wakes_sibling_via_mailbox_and_direct_send,
        wait_all_is_scoped_to_the_callers_own_children,
        workgroups_are_isolated,
        orphaned_subtasks_fall_back_to_nearest_live_ancestor,
    ]
}

/// claude steward (Monitor) → codex child (blocking wait loop) → opencode grandchild.
/// The grandchild's blocked question is answered by the *child*, not the steward; the steward
/// only ever sees its direct child's events, and its Monitor closes once the whole tree is done.
pub fn three_level_chain_routes_every_event_to_the_direct_parent() {
    let e = E2e::new("chain");
    let (g, s) = e.group_new("chain", Some("claude"), &[]);
    e.wait_log(&s, "[fake:claude] READY");
    let flags = e.root.join("flags");
    std::fs::create_dir_all(&flags).unwrap();
    let flags = flags.display().to_string();

    let gc_script = e.script(
        "grandchild.sh",
        r#"agstew report --status blocked "GC_QUESTION: which schema?"
ANSWER=$(agstew wait --timeout 60)
echo "GC_GOT: $ANSWER"
agstew report --status done "GC_RESULT: schema v2 migrated""#,
    );
    let gc_prompt = e.root.join("gc.prompt");
    std::fs::write(&gc_prompt, format!("sh {gc_script} ;; @exit 0")).unwrap();

    let child_wake = e.script(
        "child-wake.sh",
        &format!(
            r#"printf '%s\n' "$AGSTEW_E2E_EVENT" | while IFS= read -r line; do
  from=$(printf '%s' "$line" | sed -n 's/.*from=\([a-z0-9.]*\)(.*/\1/p')
  case "$line" in
    *event=report*status=blocked*)
      i=0; until agstew status "$from" | grep -q 'waiting_mailbox=true'; do i=$((i+1)); [ $i -gt 200 ] && break; sleep 0.05; done
      agstew reply "$from" "CHILD_DECISION: use v2" >/dev/null && echo "CHILD_REPLIED $from" ;;
    *event=report*status=done*) echo "CHILD_SAW_GC_DONE $from"; touch {flags}/gc_done ;;
    *event=exited*) echo "CHILD_SAW_GC_EXIT $from"; touch {flags}/gc_exit ;;
  esac
done
if [ -f {flags}/gc_done ] && [ -f {flags}/gc_exit ]; then
  agstew report --status done "CHILD_RESULT: grandchild finished" >/dev/null
  echo "@exit 0"
else
  echo "@block agstew wait --any --timeout 60"
fi"#
        ),
    );
    let child_prompt = e.root.join("child.prompt");
    std::fs::write(
        &child_prompt,
        format!(
            r#"@on-wake sh {child_wake} ;; agstew spawn -t grandchild --agent opencode --prompt "$(cat {})" ;; @block agstew wait --any --timeout 60"#,
            gc_prompt.display()
        ),
    )
    .unwrap();

    let steward_wake = e.script(
        "steward-wake.sh",
        r#"printf '%s\n' "$AGSTEW_E2E_EVENT" | while IFS= read -r line; do
  case "$line" in
    *event=report*status=done*) echo "STEWARD_SAW: $line" ;;
    *event=exited*) echo "STEWARD_SAW: $line" ;;
    *) echo "STEWARD_SAW_OTHER: $line" ;;
  esac
done"#,
    );
    e.send(
        &s,
        &format!(
            "@on-wake sh {steward_wake}\n@monitor agstew watch\nagstew spawn -t child --agent codex --prompt \"$(cat {})\"",
            child_prompt.display()
        ),
    );

    let st_logs = e.wait_log(&s, "[fake:claude] MONITOR_CLOSED code=0");
    let tasks = e.group(&g).tasks;
    let child = tasks.iter().find(|t| t.title == "child").expect("child");
    let gc = tasks.iter().find(|t| t.title == "grandchild").expect("grandchild");
    assert_eq!(child.parent_id.as_deref(), Some(s.as_str()));
    assert_eq!(gc.parent_id.as_deref(), Some(child.id.as_str()), "grandchild's parent is the spawning child");
    assert_eq!(e.invocation_for("opencode", &gc.id)["parent_id"], child.id.as_str());

    // Grandchild ↔ child conversation.
    let gc_logs = e.logs(&gc.id);
    assert!(gc_logs.contains(&format!("event=reply from={}(child)", child.id)) && gc_logs.contains("CHILD_DECISION: use v2"), "{gc_logs}");
    let child_logs = e.logs(&child.id);
    for n in [
        format!("CHILD_REPLIED {}", gc.id),
        format!("CHILD_SAW_GC_DONE {}", gc.id),
        format!("CHILD_SAW_GC_EXIT {}", gc.id),
        "[fake:codex] WAKE via=blocking".to_string(),
    ] {
        assert!(child_logs.contains(&n), "child log missing {n:?}:\n{child_logs}");
    }

    // Child → steward, and nothing from the grandchild ever reaches the steward.
    assert!(st_logs.contains("STEWARD_SAW: [seq=") && st_logs.contains("CHILD_RESULT: grandchild finished"), "{st_logs}");
    assert!(st_logs.contains(&format!("event=exited from={}(child)", child.id)), "{st_logs}");
    assert!(!st_logs.contains("GC_QUESTION") && !st_logs.contains("GC_RESULT"), "grandchild events leaked to steward:\n{st_logs}");
    assert!(!st_logs.contains(&format!("from={}(", gc.id)), "{st_logs}");
    assert!(!st_logs.contains("STEWARD_SAW_OTHER"), "{st_logs}");

    for t in [&s, &child.id, &gc.id] {
        assert!(e.peek(t).is_empty(), "{t} inbox not drained: {:#?}", e.peek(t));
    }
    assert_eq!(e.task(&gc.id).status, TaskStatus::Done);
    assert_eq!(e.task(&child.id).status, TaskStatus::Done);
}

/// Two workers talk directly: B (claude) reports `--to` A; A (agy, Background Task armed) wakes,
/// then answers by `send`ing into B's PTY with B's submit key. The steward is never involved.
pub fn sibling_wakes_sibling_via_mailbox_and_direct_send() {
    let e = E2e::new("siblings");
    let (g, s) = e.group_new("sib", None, &["/bin/sh"]);
    let a = e.spawn(Some(as_task(&g, &s, None)), &["-t", "A", "--agent", "agy"]);
    let b = e.spawn(Some(as_task(&g, &s, None)), &["-t", "B", "--agent", "claude"]);
    e.wait_log(&a.id, "[fake:agy] READY");
    e.wait_log(&b.id, "[fake:claude] READY");

    let a_wake = e.script(
        "a-wake.sh",
        r#"from=$(printf '%s' "$AGSTEW_E2E_EVENT" | head -n1 | sed -n 's/.*from=\([a-z0-9.]*\)(.*/\1/p')
echo "A_WOKE_BY $from"
agstew send "$from" "@print ACK_FROM_A" >/dev/null"#,
    );
    e.send(&a.id, &format!("@on-wake sh {a_wake}\n@background agstew wait --any"));
    e.wait_log(&a.id, "[fake:agy] BACKGROUND_ARMED");
    e.wait_task(&a.id, "A parked in wait", |t| t.waiting_on_mailbox);

    e.send(&b.id, &format!("agstew report --to {} \"hello A, B here\"", a.id));
    let al = e.wait_log(&a.id, &format!("A_WOKE_BY {}", b.id));
    assert!(al.contains("[fake:agy] WAKE via=background: [seq=") && al.contains("hello A, B here"), "{al}");
    e.wait_log(&b.id, "[fake:claude] SUBMIT: @print ACK_FROM_A");
    e.wait_log(&b.id, "\nACK_FROM_A");
    assert!(e.peek(&s).is_empty(), "steward must not see sibling traffic");
    assert!(e.peek(&a.id).is_empty());
}

pub fn wait_all_is_scoped_to_the_callers_own_children() {
    let e = E2e::new("wait-scope");
    let (g, s) = e.group_new("scope", None, &["/bin/sh"]);
    let m = e.spawn(Some(as_task(&g, &s, None)), &["-t", "manager", "--", "/bin/sh"]);
    e.spawn(Some(as_task(&g, &s, None)), &["-t", "unrelated", "--", "/bin/sh", "-c", "sleep 60"]);

    // Spawning from inside a worker pane makes that worker the parent.
    let mid = as_task(&g, &m.id, Some(&s));
    let c1 = e.spawn(Some(mid), &["-t", "c1", "--", "/bin/sh", "-c", "sleep 0.3"]);
    let c2 = e.spawn(Some(mid), &["-t", "c2", "--", "/bin/sh", "-c", "sleep 0.8; exit 4"]);
    assert_eq!(c1.parent_id.as_deref(), Some(m.id.as_str()));
    assert_eq!(c2.parent_id.as_deref(), Some(m.id.as_str()));

    let out = e.ok_as(Some(mid), &["wait", "--all", "--timeout", "20"]);
    assert!(out.contains(&format!("from={}(c1)", c1.id)) && out.contains(&format!("from={}(c2)", c2.id)), "{out}");
    assert!(e.peek(&s).is_empty(), "children's exit events go to their parent, not the steward");

    // The steward's own `--all` still waits on the unrelated long-running worker.
    let mut bg = e.spawn_bg(Some(as_task(&g, &s, None)), &["wait", "--all", "--timeout", "20"]);
    bg.assert_running_for(Duration::from_millis(500));
}

pub fn workgroups_are_isolated() {
    let e = E2e::new("isolation");
    let (g1, s1) = e.group_new("one", None, &["/bin/sh"]);
    let (g2, s2) = e.group_new("two", None, &["/bin/sh"]);
    let w1 = e.spawn(Some(as_task(&g1, &s1, None)), &["-t", "w1", "--", "/bin/sh"]);
    let w2 = e.spawn(Some(as_task(&g2, &s2, None)), &["-t", "w2", "--", "/bin/sh"]);
    assert_eq!((w1.group_id.as_str(), w2.group_id.as_str()), (g1.as_str(), g2.as_str()));

    let mut watch1 = e.spawn_bg(Some(as_task(&g1, &s1, None)), &["watch"]);
    e.wait_task(&s1, "g1 watcher attached", |t| t.waiting_on_mailbox);
    // A worker spawned from inside a g2 pane (no explicit -g) lands in g2.
    e.send(&w2.id, "agstew spawn -t nested-in-two -- /bin/sh -c 'sleep 30'; agstew report 'g2 news'");
    e.wait_until("g2 steward got its report", || e.peek(&s2).iter().any(|m| m.body == "g2 news"));
    assert!(e.group(&g2).tasks.iter().any(|t| t.title == "nested-in-two"));
    assert!(e.group(&g1).tasks.iter().all(|t| t.title != "nested-in-two"));
    watch1.assert_running_for(Duration::from_millis(300));
    assert!(watch1.lines().is_empty(), "g1 watch saw g2 traffic: {:#?}", watch1.lines());

    e.ok_as(Some(as_task(&g1, &w1.id, Some(&s1))), &["report", "g1 news"]);
    watch1.wait_line("g1 news");
    let st = e.ok(&["status", "-g", &g2]);
    assert!(st.contains("group=g2") && !st.contains("group=g1"));
}

/// The steward is the final fallback: when a middle task is closed or exits, its subtasks'
/// reports and exit events go to the nearest live ancestor instead of being lost.
pub fn orphaned_subtasks_fall_back_to_nearest_live_ancestor() {
    let e = E2e::new("orphans");
    let (g, s) = e.group_new("orphans", None, &["/bin/sh"]);
    let st = as_task(&g, &s, None);

    // 1. Middle task closed by the user: its child is re-parented and keeps reporting.
    let mid = e.spawn(Some(st), &["-t", "mid", "--", "/bin/sh"]).id;
    let child = e.spawn(Some(as_task(&g, &mid, Some(&s))), &["-t", "child", "--", "/bin/sh"]).id;
    assert_eq!(e.task(&child).parent_id.as_deref(), Some(mid.as_str()));
    e.ok(&["kill", &mid]);
    assert_eq!(e.task(&child).parent_id.as_deref(), Some(s.as_str()), "child adopted by the steward");
    // From inside the child's pane ($AGSTEW_PARENT_ID still names the closed task).
    e.send(&child, "agstew report 'orphan report'");
    e.wait_until("steward got the orphan's report", || e.peek(&s).iter().any(|m| m.body == "orphan report"));
    e.send(&child, "exit 3");
    e.wait_until("steward got the orphan's exit", || {
        e.peek(&s).iter().any(|m| m.from_task_id == child && m.body == "Process exited with code 3")
    });

    // 2. Middle task whose process exited on its own: three levels deep, the grandchild's
    //    events skip the two exited ancestors and reach the steward.
    let m1 = e.spawn(Some(st), &["-t", "m1", "--", "/bin/sh"]).id;
    let m2 = e.spawn(Some(as_task(&g, &m1, Some(&s))), &["-t", "m2", "--", "/bin/sh"]).id;
    let leaf = e.spawn(Some(as_task(&g, &m2, Some(&m1))), &["-t", "leaf", "--", "/bin/sh"]).id;
    e.send(&m2, "exit 0");
    e.wait_task(&m2, "m2 exited", |t| !t.alive);
    e.ok_as(Some(as_task(&g, &leaf, Some(&m2))), &["report", "to the live parent"]);
    assert!(e.peek(&m1).iter().any(|m| m.body == "to the live parent"), "m1 is the nearest live ancestor");
    e.send(&m1, "exit 0");
    e.wait_task(&m1, "m1 exited", |t| !t.alive);
    e.ok_as(Some(as_task(&g, &leaf, Some(&m2))), &["report", "to the steward"]);
    assert!(e.peek(&s).iter().any(|m| m.body == "to the steward"));
    // An explicit --to is still honoured verbatim.
    assert!(e.fails(&["report", "--task", &leaf, "--to", &mid, "x"]).contains("not found"));
}

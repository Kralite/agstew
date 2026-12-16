//! agstew end-to-end suite (single harness-less binary).
//!
//! Layers covered:
//! - `lifecycle`: daemon bootstrap / restart / stop / detach persistence, groups, install, hooks,
//!   `--help` contract, error paths.
//! - `mailbox`: report / reply / inbox / wait / watch / send / logs / status semantics.
//! - `agents`: per-agent (claude, agy, codex, opencode, custom) launch + shim context injection
//!   and submit-key adaptation.
//! - `wakeup`: cross-agent wakeup, each agent as steward waking on a worker of another agent
//!   through its native mechanism (Monitor / Background Task / blocking wait); direct-send mesh.
//! - `codex_queue`: a Codex steward woken by `[agstew event]` pushes through `codex queue`
//!   (coalesced, override-free, guide text and fallback with and without the subcommand).
//! - `nested`: subtask → sub-subtask chains, sibling-to-sibling wakeup, routing isolation.
//! - `layout`: card order / session columns / splits / weights / worktree via CLI.
//! - `tui`: the real TUI rendered headlessly against a live daemon: display + interactions.
//! - `tap`: touch-style taps on the WorkGroup tabs (row below, gap, jitter, release only, X10),
//!   headless and as raw bytes on a pty.
//! - `terminal`: the interactive TUI on a real pty restores every terminal mode on detach and
//!   on SIGHUP / SIGTERM / SIGINT / SIGQUIT / SIGTSTP.
//! - `screenshot`: `agstew screenshot` read-only contract and input-driving actions.
//! - `reboot`: restore after a reboot (SIGKILL of the daemon and every session), `agstew resume`.
//! - `single_instance`: one daemon per socket directory (`daemon.lock`): unreachable sockets,
//!   concurrent starts, reload hand-over, the pane rule, `stop --force`, superseded daemons.
//! - `prefs`: `agstew prefs` files (global + per project) and their injection into every guide.
//! - `plugins`: `agstew plugin …`, plugin guide text, plugin commands, refused manifests (the
//!   pictures plugins draw in panes are in `tui`).
//!
//! See `docs/testing.md` for the design.
//!
//! Run: `cargo test -p agstew-cli --test e2e [-- <filter>]`.

mod support;

mod agents;
mod codex_queue;
mod guides;
mod layout;
mod lifecycle;
mod mailbox;
mod nested;
mod notify;
mod plugins;
mod prefs;
mod reboot;
mod screenshot;
mod single_instance;
mod tap;
mod terminal;
mod tui;
mod wakeup;

fn main() {
    // The in-process TUI reports the same version as the `agstew` binary under test.
    agstew_proto::set_build_version(env!("AGSTEW_BUILD_VERSION"));
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(support::fake_agent::FLAG) {
        let agent = args.get(2).cloned().unwrap_or_else(|| "unknown".into());
        std::process::exit(support::fake_agent::run(&agent, &args[3..]));
    }

    let mut tests = Vec::new();
    tests.extend(lifecycle::tests());
    tests.extend(mailbox::tests());
    tests.extend(notify::tests());
    tests.extend(agents::tests());
    tests.extend(guides::tests());
    tests.extend(prefs::tests());
    tests.extend(plugins::tests());
    tests.extend(wakeup::tests());
    tests.extend(codex_queue::tests());
    tests.extend(nested::tests());
    tests.extend(layout::tests());
    tests.extend(tui::tests());
    tests.extend(terminal::tests());
    tests.extend(tap::tests());
    tests.extend(screenshot::tests());
    tests.extend(reboot::tests());
    tests.extend(single_instance::tests());
    support::runner::run(tests);
}

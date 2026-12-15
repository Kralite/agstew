# End-to-End Test System (`agstew`)

English | [简体中文](./testing_zh.md)

This document describes how `agstew` is tested end to end: a hermetic per-test environment, scripted stand-ins for the four built-in CLI agents, a cross-agent wake-up matrix, and a headless driver for the real TUI.

---

## 1. Layers

| Layer | Location | What it proves |
|---|---|---|
| Unit tests | `crates/*/src/**` (`#[cfg(test)]`) | Pure logic: layout math, ANSI stripping, key encoding, config parsing, rendering of a fixed state |
| Protocol e2e | `crates/agstew-server/tests/e2e_coordination.rs` | In-process daemon + `UdsClient`: RPC semantics without the CLI |
| **System e2e** | `crates/agstew-cli/tests/e2e/` | The real `agstew` binary, a real background daemon, real PTYs, fake agents and the real TUI |

Run everything with the standard gate (see `AGENTS.md`), or only the system suite:

```bash
cargo test -p agstew-cli --test e2e                     # all system e2e tests
cargo test -p agstew-cli --test e2e -- wakeup           # substring filter
cargo test -p agstew-cli --test e2e -- --exact tui::detach_and_reattach_restore_the_same_workspace
cargo test -p agstew-cli --test e2e -- --list
cargo test -p agstew-cli --test e2e -- --test-threads 1 # serial (also honours $RUST_TEST_THREADS)
```

The full suite takes about 15 seconds.

---

## 2. Hermetic environment (`support/env.rs`)

Each test builds its own `E2e` environment:

- **Isolated `$HOME`** under `/tmp/agstew-e2e-<pid>-<n>/home`. The daemon therefore uses the *default* runtime layout (`~/.agstew/agstew.sock`, `shims/`, `logs/`, `context/`, `agents/`), and nothing from the developer's real `~/.claude`, `~/.codex`, `~/.gemini` or `~/.config/opencode` can leak in.
- **Scrubbed process environment** (`env_clear`): `SHELL=/bin/sh`, a minimal `PATH`, `AGSTEW_NO_AUTO_SETUP=1` (tests opt back in explicitly) and no inherited `AGSTEW_*`, so the suite behaves the same when run from inside an agstew pane.
- **Fake agents on `PATH`** under the real names `claude`, `agy`, `codex`, `opencode` and the custom `mybot` (registered through `~/.agstew/agents/mybot.json`).
- **Per-agent submit-key profile** written into the isolated home, so every agent uses a different, non-default submit key and `agstew send` / `reply` must discover each one:

  | Agent | Config file | Key | Expected PTY bytes |
  |---|---|---|---|
  | `claude` | `~/.claude/keybindings.json` | `cmd+enter` | `ESC [13;9u` |
  | `codex` | `~/.codex/config.toml` | `ctrl-enter` | `ESC [13;5u` |
  | `agy` | `~/.gemini/antigravity-cli/keybindings.json` (`cli.enter`) | `alt+enter` | `ESC [13;3u` |
  | `opencode` | `~/.config/opencode/tui.json` | `ctrl+x ctrl+s` (chord) | `0x18 0x13` |
  | `mybot` | — | `enter` | `\r` |

  The expected bytes are hard-coded in the harness rather than computed with agstew's encoder, so discovery and encoding are verified independently.
- Helpers for CLI calls under a pane identity (`ok_as(as_task(g, t, parent), ...)`), background `watch` / `wait` processes (`spawn_bg`), JSON state (`state`, `task`, `peek`), log polling (`wait_log`) and recorded agent launches (`invocations`).
- **Failure diagnostics**: when a test panics, `Drop` prints `agstew status`, every task's unread inbox and terminal tail, and the daemon log, then keeps the temp directory for inspection. On success the daemon is stopped and the directory removed.

---

## 3. Fake agents (`support/fake_agent.rs`)

The e2e binary uses `harness = false` and re-executes itself as a fake agent (`<test-exe> --agstew-fake-agent <id> ...`), so no Python, Node or real agent CLI is needed. The fake reproduces each agent's observable contract with agstew:

- **Launch record**: argv plus relevant env (`OPENCODE_CONFIG_CONTENT`, `AGSTEW_SHIM_INJECTED_*`, `AGSTEW_*`) is written as JSON for every launch, which is how context injection is asserted.
- **Composer**: stdin is switched to byte-at-a-time mode. A message is submitted only when the agent's configured submit bytes arrive. A bare Enter that is not the submit key is a composer newline (`[fake:<id>] NEWLINE`).
- **Scripted turns**: a submitted message (or the initial `--prompt`) is a turn. Each line, or each segment separated by ` ;; `, is either a shell command (a tool call whose output appears in the PTY) or a directive:

  | Directive | Models |
  |---|---|
  | `@monitor <cmd>` | Claude Code `Monitor`: every stdout line of `<cmd>` (e.g. `agstew watch`) wakes the agent |
  | `@background <cmd>` | Antigravity Background Task: one wake-up when `<cmd>` (e.g. `agstew wait --any`) exits |
  | `@block <cmd>` | Codex / OpenCode blocking tool call: the output becomes a wake-up within the current turn |
  | `@on-wake <cmd>` | The agent's "reasoning": `<cmd>` runs with `$AGSTEW_E2E_EVENT`; any `@...` lines it prints run as directives (e.g. re-arm) |
  | `@altscreen <t>` / `@mainscreen` | Full-screen TUI apps (alternate screen + mouse reporting) |
  | `@spam <n>`, `@print <t>`, `@sleep <ms>`, `@exit <code>` | Output volume, markers, timing, exit |

- **Session ids**: like the real agents, the fake exports its session id to the commands it runs (`CLAUDE_CODE_SESSION_ID` from `--session-id` / `--resume`, `CODEX_THREAD_ID` from `resume <id>`, `ANTIGRAVITY_CONVERSATION_ID` from `--conversation`, the custom agent's `MYBOT_SESSION` from `--resume-session`, otherwise a fresh `fake-<agent>-<pid>`) and prints `SESSION <id>`; OpenCode exports none.
- **`codex queue`**: the fake codex also has the `queue` subcommand. Each call (argv, shim guard) is appended to `records/codex-queue.jsonl`; an accepted message is dropped into `records/codex-queue/<thread>/`, and the running fake codex with that thread id takes it as a new turn (`WAKE via=queue: <message>`, then its `@on-wake` handler). `$AGSTEW_E2E_CODEX_QUEUE` picks the installed codex: unset, an older codex without the subcommand (`queue --help` prints its main help, so the daemon's probe fails); `ok`, queueing works; `fail`, `queue --help` works but every call exits 1.
- Every step prints a `[fake:<id>] ...` marker (`READY`, `SUBMIT:`, `TURN n BEGIN/END`, `WAKE via=...`, `MONITOR_CLOSED`, `EXIT`) that tests read through `agstew logs`.

---

## 4. Suites and coverage

| Suite | Coverage |
|---|---|
| `lifecycle` | Daemon auto-start, `start`, a stale socket replaced but an unreachable one (permission denied) never removed or replaced, `daemon status`, `stop`, `restart` (fresh state); **live `reload`** keeping the same task processes, PTY output, input with each agent's submit key, mailboxes, layout, a pre-reload `watch` and exit-code delivery; detach persistence; group new/list/rename/close; error paths (unknown agent, bad status, killing the steward, writing to exited tasks); the `--help` contract for every subcommand (AGENTS.md rule 6); `install` into an isolated home (binary, `.zshrc`, non-destructive and idempotent `hooks.json` merge, agy's `command(agstew)` sandbox allow rule merged into its `settings.json`, shims, zdotdir); pane environment (`AGSTEW_*`, shims first on `PATH`), `hook session-start` and `context` inside and outside panes; diagnostic logs. `tests/update_cmd.rs` covers `agstew update` (self-upgrade from a fake `file://` release: up to date, `--check`, install, a bad checksum leaving the install untouched; against a local mock HTTP server, never GitHub: a rate-limited API falling back to the release-page redirect without leaking `GH_TOKEN`, rate-limit and network-failure error messages, no fallback for an overridden `AGSTEW_UPDATE_API` unless `AGSTEW_UPDATE_LATEST_URL` is set) and the legacy `agstew update --summary …` forwarding to `agstew card` |
| `mailbox` | `report` routing to the parent or `--to`, unread counters, `inbox` peek vs. read; `wait --any / --from / --all / --timeout`; `watch` streaming, initial unread flush, auto-exit with the last worker, `--from`, `--persistent`, `--json`; `reply` through the mailbox when `waiting_mailbox=true` vs. auto-forward into the PTY; `send` with `--no-enter` / `--submit-key`; exit events (done vs. exited, silent user kill); ANSI-stripped logs; RUN → IDLE activity detection and sticky `blocked` / `done` |
| `notify` | The notification center end to end. **Sources**: a `done` report to Main and a non-zero exit before `done` raise an info (title, body, task, counts, card marker), while plain and periodic output, running → idle, progress and `working` reports, `card`, `send`, `reply`, reports to a non-Main parent, exit 0 and kill raise nothing (checked step by step, and the `agstew screenshot` tab shows no marker); a `blocked` question answered in time raises nothing and one left past the threshold becomes a decision, settled by a late reply and reopenable; redraws after a resize or `reload` raise nothing. **CLI**: `notify raise / list / ack / reopen` with env defaults, `-g`, `--all-groups`, `--handled`, the `--json` fields, `--by` / `--reason` (steward without a reason is refused), and every error (unknown id, already handled, reopening an open one, a mixed batch) exiting 1 without changes. **Lifecycle**: kill settles a task's notifications with a reason, closing a group deletes them. **Idle fallback**: a byte, a 3 s burst and periodic ticks send no `event=status`, 10 s of output does. **Switch**: `notify status` / `on` / `off` (text and JSON), off keeps the open ones (listed, `list` starts with `notifications: off`, capture shows `🔕` and no marker), `raise` refused with exit 1 and a clear error, nothing raised while off (done report, failed exit, blocked questions asked before or while off), on again catches nothing up and notifies new events, `~/.agstew/settings.json` written, kept across `reload` and a daemon restart. **Old builds** (`AGSTEW_E2E_OLD_BINS=<bin>[:<bin>]`, skipped when unset): reload old → new → old → new keeps sessions, starts with an empty list and does not crash; the switch set to off stays off through the old build |
| `agents` | For `claude`, `agy`, `codex`, `opencode` and the custom agent: direct launch (`--agent --prompt`) and in-pane shim launch inject context **exactly once** with the right role and parent; stewards get the steward guide; the shim registers the foreground agent so later `send`s switch to its key; passthrough subcommands are untouched and do not register; submit-key discovery from each config file, `$AGSTEW_SUBMIT_KEY_<AGENT>` and `~/.agstew/submit_keys.json`; `agy` prompt becomes bare once its SessionStart hook is installed; first-launch auto setup registers that hook when `~/.gemini` exists (keeping user hooks, idempotent) but never writes or creates agy's `~/.gemini/antigravity-cli/settings.json` (its `command(agstew)` allow rule comes only from `agstew install`), and skips the hook without `~/.gemini` or with `AGSTEW_NO_AUTO_SETUP=1` |
| `wakeup` | **Cross-agent delegation ring**: claude → agy (Monitor + `watch`), agy → codex (Background Task `wait --any`, re-armed), codex → opencode and opencode → claude (blocking `wait` loop). Each steward spawns a worker of another agent type, wakes on its `blocked` report, checks `waiting_mailbox`, replies through the mailbox, wakes on `done`, sends a follow-up with the **worker's** submit key, and wakes on the exit; Claude's Monitor closes by itself. Plus a **direct-send full mesh** (every agent `send`s to every other agent concurrently) and `reply` auto-forward using the target's key |
| `codex_queue` | Codex steward wakeup through `codex queue`: a report pushes one `[agstew event]` line into the steward's thread (the fake starts a turn), with the real binary and exactly `queue --thread <id> --message <text>` (no `-c`, not through the shim, no `--resume`); three quick reports cause one push until the steward reads its inbox, then the exit event pushes again; a failing `queue` is logged, the event stays in the mailbox and the next event retries; without the subcommand or with `AGSTEW_CODEX_QUEUE_WAKE=0` the guide (direct launch and `agstew context`) keeps `agstew wait --any --timeout 300` and nothing is queued; `codex queue` typed in a pane passes through the shim without overrides |
| `nested` | Three-level chain (claude → codex → opencode): the grandchild's question is answered by the child, every event goes to the direct parent, and nothing from the grandchild reaches the steward; sibling → sibling wake-up (mailbox `--to` wakes an armed Background Task, which answers with a direct `send`); `wait --all` scoped to the caller's own children; WorkGroup isolation; orphaned subtasks (closed or exited parent) fall back to the nearest live ancestor, ultimately the steward |
| `layout` | `spawn` pin defaults (inside a task → unpinned, outside → "Pin New Tasks by Default", `--pin` / `--no-pin`), group directory following Main's live cwd, card order (append, `--index`, `--last`), pin / unpin, vertical split and unsplit, session pages (create, move, dense numbering), column and pane weights, default sizes of dropped boxes (copy the narrowest / shortest sibling, others keep their ratios, never below the minimum size), cleanup after kill, opt-in Git worktrees (branch, cwd, `.git/info/exclude`, `--cleanup-worktree` removing dir + branch, never removing a worktree another task still uses, error outside a repository) |
| `prefs` | `agstew prefs` without a daemon: `show` (both layers, one layer, `--json` fields), `path` (project by default, `--global`, nothing created), `append` (list items, files created under `~/.agstew/`, nothing in the project), `set` (argument and stdin, `.bak`), `edit` (`$EDITOR`, a failing editor is an error), `clear` (`.bak`, idempotent), `list`, `-C`, usage errors. Subdirectories and linked worktrees share their repository's project, plain directories are their own. Injection: every adapter's worker guide (direct launch) carries global then project preferences with the precedence / no-permission note and no other project's file; a worktree task gets its main repository's; an agent started through the shim after `cd` gets that directory's; stewards of every agent (and agy's `context`) are also told to `agstew prefs append`; no preferences → a one-line note; a reload keeps the files. Oversized files: the warning on `set`, `show`'s note, and the guide cut at a line end near 8 KiB with a note |
| `guides` | The injected guides agents act on verbatim: Claude's Monitor call spelled out (ToolSearch `select:Monitor`, `description`, `timeout_ms`), the worker "report done" rule first and emphasized for every agent, `agstew card` (never the old `agstew update`), the steward delegation rule present for stewards only; `watch` streaming `event=status status=idle` when a worker goes quiet without reporting; `send` appending the report reminder for agent workers only (not with `--no-reminder`, `/slash` commands or plain shells); Claude `--resume` / `--continue` getting the guide through the `--settings` SessionStart hook and `hook session-start --agent claude` output (stdin `source=startup` records the session id and adds nothing, `resume` records it and adds the guide) |
| `tui` | The real `TuiApp` attached headlessly (see below): the versioned brand (`agstew v<version>`), tab badges (no `✉N`); the notification center (tab `●` / `!N` and their priority, the `🔔 N` count across groups, card markers, entering a group clearing nothing; `m` / `🔔` open and close, ↑↓, `Enter` going to the task, an info handled by viewing or going to it but a decision not, `Space`, `a` for infos only, the Handled page with handler and reason, `u`; row clicks and the wheel; long text scrolling and small terminals; two TUIs and the CLI staying in sync, and a closed task's notification leading to Main; the on/off switch in Settings, `o` and the center's switch button with its key hint, every marker hidden and a muted `🔕` that still opens the center, the TUI following `agstew notify on|off`), cards (role icon, worktree badge, status, summary), live session content from fake agents, PTYs resized to their pane, live updates; preview / pin / split / unsplit / unpin by click and keyboard; terminal focus with modified Enter reaching the agent; New Task / rename / settings / shortcuts / confirm-close modals, the `Ctrl-b` prefix and group tabs; right-click menus and quick spawn; dragging cards, pane headers and column borders; detach / re-attach; window too small, resize, scrollback and alternate-screen apps; session pages (`[` / `]`), Unpin / ✕ pane buttons, the shared theme and "Pin New Tasks by Default" settings, the worktree checkbox in the New Task dialog, the close dialog's worktree handling (clean → removed, unsaved work → kept unless ticked); text fields editing at the cursor (←/→, Home/End, Backspace/Delete); only titles start a move while borders / junctions only resize; the Main window's own complementary border accent; the status-bar directory cut with `…` (CJK / emoji path) and never running into the key hint at any width; `agstew show` image preview overlay (half blocks headless: file-name title and protocol hint, keys and clicks swallowed, Esc / q close it, a TUI attaching later does not replay it, missing / unsupported files refused by the CLI (SVG without a plugin that converts it too), an undecodable file's error in the overlay); plugin inline images: a `screen.match` marker printed in a pane draws a picture over its blank placeholder (PNG natively, SVG through the plugin's transform: one JSON request with the pixel box, then cached), left-aligned and never past the placeholder, moving with the text when the pane scrolls, hidden under a popup and back after it, gone when the text is cleared or the plugin disabled, a helper error as a badge, `agstew show` converting SVG with the same transform; attached to a daemon older than plugins (a proxy that drops `plugins_rev` and refuses `GetPlugins`), the TUI never asks for plugin rules and shows no error |
| `reboot` | Restore after a reboot, simulated by SIGKILL of the daemon and of every session's process group (pids from `state/current/snapshot.json`). Two groups with claude / codex / agy / custom / opencode workers, a worktree task, a nested task, pins, a split, a second page, weights and card order: `start --no-tui` only hints, `resume --list` / `--json` show every group, task and plan, `resume` without a TTY needs `--yes`; after it ids, titles, parents, pins, cards and layout are equal, every task is marked restored, claude / codex / agy / custom are relaunched with their own session id (`--resume`, `resume`, `--conversation`, `--resume-session`) and the guide, opencode starts afresh with the task's context, shells replay their history (0600 files in 0700 dirs), the worktree task is back in it, the mark clears on use, new ids continue after the old ones, the snapshot is archived. zsh and bash: `less` reopened (showing the file's new content, after the replayed screen), `sleep N` not run (zsh: at the prompt, Enter runs it; bash: printed). Closed tasks and groups are not offered, `--discard` archives, nothing is offered after `stop` / `restart`, `--task` restores only Main and that task. A reload keeps saving (history from before and after, including output printed right before it); a corrupt snapshot is archived and logged, a newer schema is refused and kept. The headless TUI asks before creating a group (Space unchecks, Enter restores, `d` declines and creates the first group) |
| `single_instance` | One daemon per socket directory (`daemon.lock`): a running daemon whose socket is unreachable (chmod 000) refuses a second `daemon run` naming its pid, `daemon status` says `running but unreachable`, plain `stop` refuses, `stop --force` refuses a lock file naming another process and otherwise stops it (final snapshot saved); four concurrent `daemon run` on an empty directory leave one (the others exit 0); `agstew status` in a loop during three `reload`s is always answered, with one daemon, the same pid and sessions kept; a reload onto a build without the listener hand-over (a wrapper whose `daemon run --help` lacks the marker) keeps lock and sessions; in a pane (`AGSTEW_TASK_ID` + `AGSTEW_SOCKET` = target) a missing or stale socket is an error and nothing starts, another socket starts normally and keeps `settings.json` next to it; an auto-started daemon leads its own session (`setsid`) and its panes carry none of the caller's `AGSTEW_*`, `CODEX_SANDBOX*` or agent session ids (the guide's daemon rule does reach them); `restart` with a slow final snapshot (`AGSTEW_E2E_SLOW_FINAL_SNAPSHOT_MS`) waits for the lock and the new socket survives; a superseded daemon (socket and lock file deleted, a new daemon started) writes neither settings nor snapshots and its `SIGTERM` leaves the new socket alone; `agstew show` never starts a daemon and says why it cannot reach one (none running, a pane of this socket, an unreachable socket whose daemon holds the lock, its pid named) |
| `screenshot` | `agstew screenshot` run as a binary. **Read-only contract**: after captures at other sizes, of another group (id, name, tab number, `$AGSTEW_GROUP_ID`), as text / ANSI / SVG file and with `resize:` / `wait:` actions, the layout, pins, preview, unread counters, Main's unread report, every notification (a capture never marks one handled, read-only, driven or with the center open) and every PTY size are unchanged; it never starts a daemon or creates the default group. **Driving**: `key:?` + `wait:` captures the Shortcuts dialog, `rclick:@text` a card's context menu, `key:Enter` + `type:` + `wait:` runs a real command in a pane (seen in `logs`) without resizing its PTY, `--script` files with comments and `wait-gone:`, a timed-out wait exits 1 with the last frame on stderr, unknown text targets and bad syntax fail clearly |
| `terminal` | The interactive TUI (`agstew tui`) as the session leader of a real pty: `Ctrl-b q`, `SIGHUP`, `SIGTERM`, `SIGINT`, `SIGQUIT` each write the bytes that turn off mouse reporting (`?1000/1002/1003/1015/1006`), the alternate screen, the kitty keyboard flags and the hidden cursor, with nothing turned on again afterwards; a signal is re-raised (the exit status names it, `tui.log` records it) and the daemon keeps running; `SIGTSTP` restores and stops the process, `SIGCONT` turns every mode on again and redraws, and a later detach restores again; `agstew show` on the real TUI: cell-size query answered like a terminal, the picture sent once as iTerm2 under `TERM_PROGRAM=WezTerm` or as kitty when the terminal answers the kitty query, Esc repaints the screen (kitty: explicit delete) and nothing is drawn again; a plugin marker in a pane: the cell-size query asked only when the first marker shows up, the picture sent once while it stays in place, and when the text scrolls the screen cleared and the picture sent again at its new place, all inside one synchronized update |
| `plugins` | `agstew plugin install / enable / disable / list [--json] / remove` with isolated `HOME`: installed disabled with its declarations printed, unknown mount points reported, the daemon rescanning after each change (`GetPlugins` rules and `plugins_rev`); `[[guide]]` text only in the guides of the roles / agents it names; `agstew <command>` forwarding arguments and exit status, a disabled plugin's command explained; refused: plugin api 2 (at install and when placed by hand: listed as not loadable, cannot be enabled), a missing helper; a bad regex or unknown action only drops that declaration |

---

## 5. Headless TUI driver (`agstew_tui::HeadlessTui`)

`crates/agstew-tui/src/app/headless.rs` wraps the production `TuiApp` (same state machine, renderer and input handlers as `run_tui`) around ratatui's in-memory `TestBackend`. It stays a pure protocol client:

```rust
let mut t = HeadlessTui::attach(&socket, project_dir, 160, 48).await?;
t.key_mod(KeyCode::Char('b'), KeyModifiers::CONTROL).await?; // Ctrl-b prefix
t.key(KeyCode::Char('n')).await?;                            // New Task dialog
t.click(x, y).await?; t.right_click(x, y).await?; t.drag(from, to).await?;
t.resize(120, 40).await?;
assert!(t.contains("🔍 Preview t2 · alpha"));
let (x, y) = t.find("t3 · bravo").unwrap();
let panes = &t.hit_map().panes; // the same hit map the mouse handler uses
```

Text extraction measures glyphs exactly like ratatui, so wide characters (emoji, CJK) appear as a single `char` in `lines()` / `text()` and substring assertions read naturally. `run_tui` and `HeadlessTui` share `TuiApp::draw_frame` and `TuiApp::dispatch_event`, so the headless path cannot drift from the interactive one.

The same driver backs `agstew screenshot` (`HeadlessTui::observe`), so smoke tests of a real binary need no tmux:

```bash
export AGSTEW_SOCKET=$TMP/agstew.sock                     # isolated daemon
agstew screenshot -g g2 --size 120x36                     # read-only: text frame of group g2
agstew screenshot -f ansi | grep -c $'\e\[[0-9;]*91m'     # colours (e.g. a red notification dot)
agstew screenshot 'key:?' 'wait:Switch WorkGroup' -f svg -o shortcuts.svg
agstew screenshot key:Enter 'type:echo hi' key:Enter wait:hi   # real input into the focused pane
```

Without input actions a capture is strictly read-only: `Observe::ReadOnly` refuses every request that is not `RpcRequest::is_read_only` before it leaves the client (the CLI fails if one was attempted), and an observer never resizes PTYs or creates a WorkGroup, even when driven. Frames are converted by `agstew_tui::snapshot` (`buffer_to_text` / `buffer_to_ansi` / `buffer_to_svg`), which the README screenshot example uses too; actions are parsed by `agstew_tui::drive` (see `agstew screenshot --help`).

---

## 6. Writing a new e2e test

**Rule (see `AGENTS.md`): every code change — bug fix or feature — comes with its e2e tests.** Add tests that cover the new behavior or reproduce the fixed bug (fail before, pass after), and update existing tests whose expectations the change alters. Unit tests alone are not enough when the behavior is observable through the CLI, the daemon or the TUI.

1. Add a `pub fn` to the matching suite file and list it in that file's `e2e_tests!["suite"; ...]`.
2. Start with `let e = E2e::new("short-name");` (use `E2e::builder(..)` for `.git_repo()`, `.default_keys()` or extra env).
3. Drive the product the way a user or agent would: CLI calls (`e.ok`, `e.ok_as`), keystrokes into agents (`e.send`), or the headless TUI.
4. Wait on observable state (`wait_log`, `wait_task`, `wait_until`, `Bg::wait_line`); never use fixed sleeps for correctness.
5. Prefer asserting on structured state (`status --json`, `inbox --peek --json`) and use `[fake:<id>]` markers for agent-side behaviour.
6. Never write a file from the test process and then execute it (a script, a copy of `agstew`): tests run as threads of one process, a child another thread forks holds the write fd until it execs, and on Linux executing the file meanwhile fails with ETXTBSY ("Text file busy"), now and then. Use `E2e::script` (or `write_executable`), which write through a child `sh`, or copy with a child `cp` as `copy_bin` in `tests/update_cmd.rs` does; `copied_binary_runs_while_other_threads_fork` is the regression test.

---

## 7. Continuous integration (`.github/workflows/ci.yml`, `ci-macos.yml`)

CI runs `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` (unit tests and this e2e suite), then `scripts/test-scripts.sh`, on **Ubuntu** (`CI`) and **macOS** (`CI (macOS)`), for every pull request and every push to `main`. A new push to a PR cancels that PR's unfinished runs; runs on `main` never cancel each other. Check that the latest `main` commit is green on both before tagging a release.

**macOS on the maintainer's Mac (opt-in, per PR).** GitHub's macOS runners can queue for a long time. On a Mac, `scripts/ci-local.sh` runs the same three commands and the script tests for the committed `HEAD`; once the commit is pushed, running it again posts a `macos (local)` commit status on it, labels the PR `macos-local` and re-runs the PR's `CI (macOS)` run, which then skips (shown grey, not as a failure). A merge into `main` of such an up-to-date PR head skips GitHub's macOS run as well. Only people with write access can label or post statuses. Steps and rules: [AGENTS.md §3](../AGENTS.md#3-ci-releases-and-local-macos-runs).

**Script tests (`scripts/test-scripts.sh`).** The maintainer scripts (`ci-local.sh`, `release-macos.sh`) must end every failure with a non-zero exit status. The test runs shellcheck (required on Ubuntu with `--strict`) and a syntax check with every bash at hand. It also checks `release-macos.sh`'s exit guard: under macOS's `/bin/bash` 3.2, a fatal error raised inside a `cmd || ...` list exits 0 when an EXIT trap is set, which is how staging v0.1.4 once stopped silently. On macOS it also runs each `release-macos.sh` subcommand and `ci-local.sh` with `/bin/bash` against a fake `gh`: GitHub unreachable, a commit not pushed yet, a CI run that will not stop, and a normal run. It is offline and touches nothing outside a temporary directory.

**Build versions.** Local builds report a SemVer pre-release with build metadata, e.g. `agstew 0.1.6-dev.12+g32d6278` (12 commits after `v0.1.5`; `.dirty` with uncommitted changes to tracked files); a build exactly on a release tag, without git or from the source tarball reports the plain `Cargo.toml` version. `crates/agstew-cli/build.rs` computes it (`AGSTEW_BUILD_VERSION` overrides it) and both the binary and the e2e suite read it (`env!("AGSTEW_BUILD_VERSION")`): `update_cmd::version_is_the_build_version` checks the format, the TUI test checks the top bar shows the same version, and `update_cmd::update_on_a_dev_build_compares_as_semver` checks `agstew update` on a development build (`AGSTEW_UPDATE_CURRENT` sets the version it compares). Details: [AGENTS.md §3](../AGENTS.md#build-versions).

Releases are built by `.github/workflows/release.yml` (cargo-dist, builds in `release-build.yml`), started by hand: `gh workflow run release.yml --ref vX.Y.Z -f tag=vX.Y.Z` builds all four targets on GitHub; `scripts/release-macos.sh stage|publish` is the opt-in path with the macOS archives built on a Mac, and `scripts/release-macos.sh verify <tag>` checks any release (checksums, archive contents, binaries, installer, `agstew update` from the previous release). See [AGENTS.md §3](../AGENTS.md#3-ci-releases-and-local-macos-runs).

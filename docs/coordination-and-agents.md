# Steward–Worker Coordination Protocol and Multi-Vendor Agent Extension Architecture

English | [简体中文](./coordination-and-agents_zh.md)

This document describes `agstew`'s **plain-text event mailbox protocol**, its **single-binary dynamic context injection** mechanism, the 4 built-in adapters for mainstream agents (`claude`, `agy`, `codex`, `opencode`), and how to add support for new agents.

---

## 1. Plain-Text Event Mailbox

When a worker calls `agstew report` or its child process exits, the Daemon **never automatically forces characters into the steward's PTY `stdin`** (which could interrupt the user's typing or accidentally trigger an interactive TUI menu). Instead, it writes a structured message to the target task's **plain-text event mailbox** and broadcasts it on the event bus; the steward then actively consumes it through its own mechanism:

- **Streaming single-line wakeup via `agstew watch` (for Claude Code `Monitor`; lifecycle strictly bound to workers)**
  - Each new report or child process exit prints a single line of plain text to `stdout` and flushes it immediately. `Monitor` then asynchronously interrupts and wakes the steward; the rest of the time it never blocks normal conversation between the user and the steward.
  - The injected guide spells out the exact call, because `Monitor` is a Claude Code deferred tool with required parameters: first `ToolSearch` with query `"select:Monitor"`, then `Monitor` with `command="agstew watch"`, `description="agstew subtask reports"`, `timeout_ms=1800000` (the 30-minute maximum; the steward re-arms it if subtasks are still active when it expires).
  - **Exits automatically when workers are closed**: once all watched workers in the group have exited or been closed from the UI/CLI (`Close` / `agstew kill`), the Daemon ends the `watch` stream immediately, so the `agstew watch` process exits right away with `exit 0`, which in turn closes Claude Code's background `Monitor` (no lingering 30-minute timeout wait; pass `--persistent` if you want to watch indefinitely). A child process that **exits naturally** pushes an `exited` event; a worker **closed by the user** writes nothing to the mailbox and pushes no event, so the steward is not woken up just to comment on the closure (only the line marking the end of `Monitor` remains).
- **Safety nets for a worker that forgets to report**: (1) the worker guide puts the "end every task — including later follow-ups — with `agstew report --status done`" rule first and marks it IMPORTANT; (2) `agstew send` to an agent worker appends a one-line reminder to run `agstew report --status done` (skipped for `/slash` and `!shell` inputs, text that already mentions `agstew report`, `--no-reminder`, or `AGSTEW_NO_REPORT_REMINDER=1`); (3) when a worker that kept producing output for at least 10 seconds in one running stretch then goes quiet without reporting, the daemon emits `event=status status=idle` (once per busy period, to the nearest live ancestor) with the last output line, so `watch` / `wait` still wake the steward, which then checks `agstew logs <id> --tail 80`. The stretch runs from the first output to the last one; pauses shorter than the idle threshold do not break it, and redraws after a resize or `agstew reload` never count. A single byte, a short burst or small periodic output (a clock, a progress ticker) therefore does not wake the steward.
- **Claude sessions without the guide in the system prompt** (`--resume` / `--continue`, background jobs): Claude Code ignores `--append-system-prompt` for a resumed conversation, and when it turns a session into a background job it relaunches its own binary (`--fork-session --resume <transcript>`, not through the pane shim) with the `--settings` hooks and the pane's environment but without `--append-system-prompt`. So the pane shim (and a direct launch) also passes `--settings` with a SessionStart hook, with no matcher so that it runs for every `source`, that runs `agstew hook session-start --agent claude`. The hook records the session id and returns the guide as `additionalContext` for every `source` except `startup`: `resume`, `fork` (the background-job relaunch), `clear`, `compact`, an unknown source and a missing one. Only a `startup` process is one agstew launched with the guide in its system prompt; neither its environment (inherited, `AGSTEW_SHIM_INJECTED_CLAUDE=1` included) nor anything else tells a relaunch apart, so after a `/clear` or a compaction in a shim-launched process the guide appears twice, which is harmless. Nothing is written to the user's Claude config.
- **When Main spawns subtasks** (the steward guide, every agent; it is the guide's first instruction): *Delegation first*. Main decides whether to spawn before acting on a request **and again whenever the work turns out bigger than it looked**. It spawns by default when any of these holds: more than about 3 tool calls; a list of items to go through (files, documents, links, PRs, hosts), however simple each one is; two or more independent parts; more than a few minutes of its own work; or a change to the system (installs, uninstalls, upgrades). This applies equally to non-code work (lookups, reading or extracting from documents, research, writing). Its own scouting is 1–2 calls that size the job; once those show a list or more work, it stops and spawns with what it found (paths, ids), even if it has already started. It does the work itself only for a single short answer or a step that strictly needs the previous result in its own context, and tells the user right away what it spawned. Worker guides do not carry this rule.
- **Which process a spawned subtask runs** (`agstew spawn`; the steward guides and the generic guide carry the rule after the spawn command): `-- <cmd>` runs the command as given; an explicit `--agent <id>` always wins; `--prompt` without `--agent` runs the agent the parent task is running now (`--parent`, else `$AGSTEW_TASK_ID`, else the group's steward), so Main can delegate to its own kind of agent without naming it; nothing at all (or `--agent shell`) starts an interactive `$SHELL`, as Main and the TUI's new plain terminal do. A non-empty `--prompt` is never dropped silently: with `--agent shell|sh|bash|zsh`, with `-- <cmd>`, or without `--agent` while the parent runs a plain shell, the daemon refuses the spawn before it takes a task number, so nothing is left behind, and the error says that `--prompt` needs an agent adapter (`--agent <id>`, listing the registered ones) or to drop `--prompt` for a shell or a `-- <cmd>`. An empty or blank `--prompt` counts as no prompt. The output line names the agent that actually runs: `spawned task=<id> group=<id> title="..." worktree=<name|-> agent=<id|shell> cwd=<dir>` (`--json` has it as `agent_id`).
- **Long waits stay in the background** (every worker guide; the steward guide only notes that workers already have it, so Main need not repeat it in `--prompt`): CI runs, release pipelines, and builds or test suites that take minutes must not block a worker. It covers both success and failure end states, keeps working or reports in the meantime, and a report sent before the result says what is still pending. The wording follows each agent's real facility: Claude Code, the Bash tool's `run_in_background: true` or `Monitor` on a command that prints a line for every end state; `agy`, an Antigravity Background Task (`run_command`, `WaitMsBeforeAsync: 500`) with Reactive Wakeup; Codex, OpenCode, custom agents and plain shells, agstew itself: the command runs as the worker's own subtask (`agstew spawn --title "<what>" -- sh -c '<cmd>'`), whose `event=exited` (with the exit code) reaches the worker through `agstew inbox`, or `agstew wait --any --timeout 300` once nothing else is left.
- **Per-turn reminder for Main** (setting `delegation_reminder`, on by default): a rule injected once at session start fades in a long conversation, so where the agent has a per-prompt hook, each prompt the user sends Main also gets one line of context: `` [agstew] Main: delegate with `agstew spawn` (a subtask in its own pane, not your built-in subagent tool) if this takes more than ~3 tool calls, repeats over a list, has independent parts or changes the system — code or not; scout with 1–2 calls at most. No agstew guide in your context? Run `agstew context --agent <agent>`. `` (`<agent>` is `claude` or `opencode`). It stands on its own: if Main has lost the guide, the line still names the command to use and how to print the guide again It is added per prompt (never accumulated in the prompt), only for Main, never for workers. **Claude Code**: Main's `--settings` (the same session-scoped JSON as the SessionStart hook, nothing written to the user's Claude config) registers a `UserPromptSubmit` hook running `agstew hook user-prompt-submit --agent claude`; it prints `{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"<line>"}}` in Main's pane and nothing for a worker, outside agstew, or with the setting off. The hook asks the running daemon for the setting (200 ms at most), falling back to `~/.agstew/settings.json`, then to on. Turn it off in Settings (*Main: Delegation Reminder Per Turn*) or with `"delegation_reminder": false` in `~/.agstew/settings.json` (read when the daemon starts). **OpenCode**: an agstew plugin passed only in Main's launch config (see §3). `agy` and `codex`: not supported, see the table in §3.
- **`done` reports are delivered after output settles**: interactive agents (Claude Code in particular) often keep streaming a final answer after calling the `agstew report --status done` tool. To keep the steward from summarizing before the worker's final output is complete, `watch` / `wait` hold `status=done` reports until the sender's PTY has been silent for an idle threshold (up to 60s, `DONE_SETTLE_MAX_MS`) before delivering them; `blocked`, ordinary reports, `reply`, and `exited` events are still delivered immediately. The injected coordination prompt also establishes a convention: a worker must make `report --status done "<full final result>"` its **last step**, with the complete result in the message body, and use only `agstew card` for progress updates; the steward treats a worker as finished only on `status=done` or `exited`, and must confirm with `agstew status` that all dispatched workers are done before summarizing.
- **One-shot exit wakeup via `agstew wait --any` (for Antigravity `agy` Background Task)**
  - `agy` uses `run_command` (with `WaitMsBeforeAsync: 500` and `BypassSandbox: true`, see below) to park `agstew wait --any` in the background task bar and ends the current turn normally. When any event arrives, the command prints plain text and exits with `exit 0`, directly triggering `agy`'s **Reactive Wakeup** (if active workers remain afterward, just park another one).
  - When a worker is blocked and needs guidance from the steward, it runs `agstew report --status blocked "<question>"` and then likewise parks itself with `agstew wait`; the steward calls `agstew reply <task-id> "<answer>"` to wake the worker directly through the mailbox alone.
  - **agy's terminal sandbox and the agstew socket**: in agy's `auto` mode (its default since 1.5.7) and with `enableTerminalSandbox`, every command agy runs is inside a macOS Seatbelt sandbox (Linux: namespaces). Verified on agy 1.5.30: `connect()` to the agstew socket fails with `EPERM` there, although `--add-dir <socket dir>` makes that directory writable (creating, binding and unlinking a socket file in it all work, which is why an agstew before 0.1.8 replaced the live socket from inside the sandbox). agy has no rule that changes what the sandbox allows for one command; a command leaves the sandbox only when the model asks for it with `run_command`'s `BypassSandbox: true`, and agy then asks the user, unless a `command(...)` allow rule in `permissions.allow` of `~/.gemini/antigravity-cli/settings.json` covers the command line (in `auto` mode agy also lets commands it judges reversible through, such as `agstew status`, but not `agstew report`). agstew therefore does two things:
    1. The agy guides start with item 0: run every `agstew` command with `BypassSandbox: true` from the first try, as a plain command line of its own, including the Background Task that runs `agstew wait`.
    2. Only `agstew install` (unless `--skip-agy-hook`; when `~/.gemini/antigravity-cli` exists) adds `"command(agstew)"` to `permissions.allow` in that `settings.json`, keeping everything else in the file; a file that is not plain JSON is left alone (`agstew install` prints what to add). It is the same rule agy itself writes when you pick "always allow for commands that start with 'agstew' (Persist to settings.json)" in its prompt. `agstew` can already make the daemon run any command, so the rule adds no new reach; every other command stays sandboxed. Remove the line to get the prompts back. First launch never writes this file (it only registers the hook): without the rule nothing breaks, agy just asks you to approve each `agstew` command run outside the sandbox (you can also pick "always allow" there yourself); `agstew --help` and `agstew install --help` point to `agstew install`.
    - agy matches the rule word by word against every command of the line. Covered (no prompt): `agstew ...`, `agstew a && agstew b`, `cd <dir> && agstew ...`, `VAR=x agstew ...`. Not covered (agy asks): a pipe or `;` / `&&` with another program (`agstew status | head`, `echo hi && agstew ...`), `$(...)` inside the arguments, an absolute path to the binary. A `--settings` flag is not used for this: its `permissions` replace the user's lists for the session instead of adding to them.
- **Pushed wakeup via `codex queue` (for a Codex steward)**
  - Codex has no `Monitor`: a background command does not wake the model and hooks cannot start a turn. Since codex-cli 0.177 (verified on 0.177.4), `codex queue --thread <id> --message <text>` can: an idle, loaded thread starts a new turn with the message within about 2 s, a busy one runs it as its own turn afterwards. When the daemon delivers a mailbox event (`report`, `exited`, `status idle`, `reply`) to a live steward whose foreground agent is `codex` and whose thread id it knows, it runs that command with one line beginning with `[agstew event]` (sender, kind, status, the first 120 characters of the body, and "run `agstew inbox` and `agstew status`"). The steward guide then says: run `agstew status` once at the start (so agstew learns `CODEX_THREAD_ID`), end the turn after spawning, never run `agstew wait` / `agstew watch` or poll, and on an `[agstew event]` message run `agstew inbox` and `agstew status`.
  - **Coalesced**: after a push, no further push for that steward until it reads its mailbox (`agstew inbox`, `wait`, `watch`), or 10 minutes have passed, so several reports cause one turn. Nothing is pushed while the steward is itself blocked in `agstew wait` / `watch` (that call delivers the event).
  - **Real binary, no overrides**: the daemon runs the first `codex` on its `PATH` that is not an agstew shim (a wrapper script that sets `CODEX_HOME` is used as is), with only `queue --thread --message`: no `-c` (codex refuses to queue with configuration overrides, which is also why `queue` is a passthrough subcommand of the pane shim) and never `--resume`. The call runs on its own thread, killed after 15 s; the daemon never waits for it.
  - **Only when supported, otherwise unchanged**: `codex queue --help` must describe `--thread` and `--message` (an older codex prints its main help with exit 0); the result is cached per binary for 10 minutes. Without it, or with `AGSTEW_CODEX_QUEUE_WAKE=0` in the daemon's environment, the steward guide keeps `agstew wait --any --timeout 300` and nothing is pushed. When the thread id is not known yet or the call fails (non-zero exit, timeout), the event simply stays in the mailbox and `~/.agstew/logs/daemon.log` says why (`codex wake for <task> not sent (...)`); a failed push does not hold back the next one.
  - **Stewards only**: Codex workers keep `agstew report --status blocked` + `agstew wait` (a reply reaches the waiting worker through the mailbox; a worker at its prompt gets it typed in, as before).
  - **Codex's sandbox and the agstew socket**: with Codex's default `workspace-write` sandbox (no network) every connect to the agstew socket fails with `EPERM`, wherever the socket lives, so a Codex steward could neither report its thread id nor read its inbox. The narrowest fix, verified on 0.177.4, is one line in `$CODEX_HOME/rules/default.rules`: `prefix_rule(pattern=["agstew"], decision="allow")`. Commands starting with `agstew` then run outside the sandbox without asking (`agstew` can already make the daemon run any command, so this adds no new reach); everything else stays sandboxed. Codex applies the rule only to plain commands: one `agstew ...` call, or several joined with `&&`, with no pipes and no `\"` escapes inside quotes. Anything else stays in the sandbox and fails with `cannot reach the agstew daemon socket` (it never removes the socket or starts a second daemon). The Codex guides say so in the last item of their numbered list. Turning off the sandbox or enabling `sandbox_workspace_write.network_access` also works, but opens far more than agstew.
  - **Any sandbox (Codex, `agy`, ...) and the daemon**: inside an agstew pane (`$AGSTEW_TASK_ID` set) a command whose `$AGSTEW_SOCKET` is the target socket never starts a daemon: that pane's daemon must be running, so `cannot reach the agstew daemon socket` there means something blocks the socket (`agy`'s sandbox lets `unlink` and `bind` through but makes `connect` fail with `EPERM`). The daemon itself holds `<socket dir>/daemon.lock`, so even an explicit `agstew daemon run` in a sandbox is refused with the running daemon's pid. Every guide (all adapters and the generic one) ends with the same rule: on that error do not run `agstew start` / `restart` / `stop` / `daemon run` or delete the socket or `daemon.lock`; tell the user, quoting the error, so they can let `agstew` run outside the sandbox. See [architecture.md](./architecture.md#single-instance-daemonlock).
  - Known limits: Codex unloads a thread about 60 s after its last client (the TUI) leaves; a message queued then waits until the thread is loaded again (agstew never passes `--resume`). Starting a turn for an idle thread is observed behaviour of 0.177.4, not documented by Codex.
- **Lightweight plain-text inspection**
  - Prefer structured status: `agstew status` and `agstew inbox` (plain text on the order of tens of bytes).
  - Fallback tail logs: `agstew logs <task-id> --tail 30` (reads clean plain text with ANSI escape sequences stripped; suited to ordinary shell build/test tasks that never call `report` themselves).
- **Downstream dispatch decision (`reply` via mailbox vs. `send` to the terminal)**:
  - `agstew status` explicitly prints each worker's `alive` (whether the process is alive) and `waiting_mailbox` (whether it is parked in `agstew wait`, or has reported `blocked` and is about to wait, i.e. is awaiting an answer):
    1. **`waiting_mailbox=true`**: the worker is blocked waiting for guidance; the steward should call `agstew reply <task-id> "<answer>"` to wake it via the mailbox. A reply to a worker that reported `blocked` always goes to its mailbox, even if it has not reached `agstew wait` yet; the later `wait` returns it immediately.
    2. **`alive=true` and `waiting_mailbox=false`**: an interactive worker (e.g. `agy` / `claude` / `codex` / `opencode` sitting at the input prompt after finishing its previous task, or one still running, where the sub-agent's own mechanism decides whether to steer or queue the new instruction); the steward should call `agstew send <task-id> "<new task>"` to submit directly to its terminal.
       - **Adaptive submit-key resolution (supports custom shortcuts such as `cmd+enter`)**: `agstew` not only records the task's active `agent_id` when the pane Shim launches an agent (the registration expires automatically when that agent process exits, so the pane is treated as a plain shell again), but also, when running `agstew send` (and the automatic fallback forwarding of `reply`), uses the matching `AgentAdapter` to read the local keybinding config (Claude Code `~/.claude/keybindings.json`, Codex `~/.codex/config.toml`, OpenCode `~/.config/opencode/tui.json`, Antigravity `~/.gemini/antigravity-cli/keybindings.json` (the keys bound to `cli.enter`, agy's submit action, or to `vim.insert.submit` in vim mode: when Enter is rebound to `prompt.insert_newline`, a bare Enter would only add a line to the input box), or the env var `$AGSTEW_SUBMIT_KEY_<AGENT>` / `~/.agstew/submit_keys.json`). It sends the configured submit key (e.g. `cmd+enter` → Kitty CSI-u `\x1b[13;9u`, `ctrl+enter` → `\x1b[13;5u`, multi-step chords like `ctrl+x ctrl+s`) in a separate frame from the message body. `--submit-key <key>` can also override it explicitly.
    3. **`alive=false`**: the one-shot command's child process has exited; call `agstew spawn` to launch a new worker.
- **Hybrid real-time status awareness (protocol reports + PTY output activity)**:
  - Beyond explicit `agstew card` / `agstew report` (e.g. `blocked` / `done`) and process exit-code detection, the Daemon tracks each PTY's output-activity timestamp in real time: whether steward or worker, as long as it is thinking (refreshing a terminal spinner) or running a command that keeps producing output, its card status automatically switches to `RUNNING`; once the terminal has been silent beyond a threshold (default `1.8s`, adjustable live from the TUI `Settings` menu) it falls back to `IDLE` (or keeps an already reported `DONE` / `BLOCKED`).

### Notifications for the user

Mailboxes are for agents; **notifications** are for you. The daemon keeps them per WorkGroup, and the TUI shows them as tab and card markers (`●` / `!N`), the `🔔 N` bell and the notification center (see [tui-and-layout.md](./tui-and-layout.md)). There are two kinds: an **info** (something finished or failed; it counts as handled once you have seen it) and a **decision** (something waits for your answer; it is only handled explicitly). Only these raise one:

| Source | Notification |
|---|---|
| A subtask's `agstew report --status done` reaching the group's Main | info: title = the report's first line (at most 120 characters), body = the full report |
| A subtask's `agstew report --status blocked` to Main still unanswered after 10 minutes (daemon setting `blocked_escalation_ms`; `0` turns it off) | decision with the question |
| A task, Main included, exiting with a non-zero code without having reported `done` | info `Exited with code N` with the last 8 lines of output |
| Main's `agstew notify raise` | info or decision |

Nothing else raises a notification: progress reports, reports between subtasks, `agstew card`, `send`, `reply`, terminal output, running ↔ idle, a normal exit (code 0), closing a task, redraws after a resize or `agstew reload`, and `agstew screenshot`.

A blocked question stops waiting once it is answered: `agstew reply`, `agstew send` (or typing Enter into the task), a new report, the task leaving `blocked`, or its exit. If it had already become a decision, the daemon marks that decision handled by `steward`, with the answer as the reason. Closing a task marks its open notifications handled with the reason `<task> was closed`; closing a WorkGroup deletes its notifications. Every handled notification can be reopened. Each group keeps its last 100 handled notifications; open ones are never dropped. Notifications survive detach and `agstew reload`. After an upgrade from a build without notifications the list starts empty; reloading onto such an older build drops the notifications (sessions are kept).

The CLI (`agstew notify --help` lists every option):

```bash
agstew notify list [-g <group> | --all-groups] [--handled] [--json]      # default: $AGSTEW_GROUP_ID, else every group
agstew notify raise [-k info|decision] [--task <id>] "<title>" ["<details>"]
                                       # the task defaults to $AGSTEW_TASK_ID, else the group's Main
agstew notify ack <id>... [--by user|steward] [--reason "<why>"]
                                       # alias of `resolve`; inside a task --by defaults to steward, which needs --reason
agstew notify reopen <id>...
agstew notify status | on | off [--json]   # the switch below
```

**Turning notifications off.** One switch for every WorkGroup, on by default: `agstew notify off` / `on`, the TUI's Settings row *Notifications*, or `o` in the notification center. While it is off:
- no source in the table above raises anything; a blocked question asked before or while off never escalates later, and turning notifications on does not catch up on what happened in between;
- `agstew notify raise` fails with exit code 1 and `not raised: the user turned notifications off (…); tell the user in the chat instead`, and the steward guide tells Main to ask only in the chat then;
- the notifications already open are kept, not cleared. The TUI hides their markers and shows a muted `🔕`; the center still lists them and they can still be handled. They show again once notifications are on, because they are still unanswered. Clearing them would have marked undecided decisions handled on the user's behalf;
- `agstew notify status` prints `notifications: off …` (`--json`: `{"enabled": false, "open": N}`) and `agstew notify list` starts with a `notifications: off` line (its `--json` output is unchanged).

The switch is a daemon setting kept in `~/.agstew/settings.json` (with the TUI's other daemon settings: theme, idle threshold, pin default), so it survives `agstew reload`, a daemon restart and upgrades; a reload through an older build that does not know it keeps it too.

An unknown id, an id that is already handled (`ack`) or still open (`reopen`) fails with exit code 1 and changes nothing, for the whole batch. The steward guide tells Main to raise a decision when the user has to decide something and to `ack` it with a reason once it is settled; done reports, unanswered questions and failed exits notify by themselves, so Main does not repeat them.

### Environment Variables Injected into Managed Terminals
Every PTY managed by `agstew` automatically receives the following context variables (CLI subcommands read them as defaults):
- `AGSTEW_SOCKET`: path of the current Daemon's Unix Domain Socket
- `AGSTEW_GROUP_ID`: ID of the owning group (e.g. `g1`)
- `AGSTEW_TASK_ID`: current task ID (e.g. `g1.t1`)
- `AGSTEW_PARENT_ID`: parent task ID (workers only)
- `AGSTEW_ROLE`: `steward` (the coordinating main task) or `worker` (a subtask)

**Task IDs are group-scoped**: every WorkGroup numbers its tasks from `t1` (the main task), and the full ID is `<group>.t<n>` (e.g. `g2.t3`), so IDs never collide across groups. The TUI shows the short form (`t3`). Every CLI command and RPC also accepts the short form: it is expanded with the command's own group, then `$AGSTEW_GROUP_ID` (set inside agstew panes), then a unique match across groups; a short ID that exists in several groups is rejected with a hint to pass the full ID or `-g`.

**Pinning of spawned subtasks**: a subtask spawned from inside a task (an agent running `agstew spawn`, i.e. `$AGSTEW_TASK_ID` is set) stays **unpinned** by default, so it doesn't take over the user's session area; it appears as a card and can be previewed by clicking it. Tasks the user spawns from an outside terminal follow the TUI's "Pin New Tasks by Default" setting (on by default). `--pin` / `--no-pin` override either default.

---

## 2. Single-Binary Dynamic Context Injection (No External Skills)

All coordination instruction templates are compiled directly into the `agstew` binary and stay in sync automatically as the binary is upgraded. No external static `SKILL.md` files are generated (so the global `/skills` list stays clean, and docs can never drift out of sync with the binary version). No setup command is required: the shell installer puts `agstew` on the `PATH`, and the rest happens automatically (the optional `agstew install` re-does it explicitly):

1. **On the global `PATH`**: the shell installer places `agstew` in `~/.local/bin` (`agstew install` can copy it elsewhere with `--bin-dir`).
2. **In-Pane PATH Shim**:
   - The Daemon puts `~/.agstew/shims` first on the `PATH` only inside managed terminals (together with `~/.agstew/zdotdir`, which keeps `shims` first even after an interactive `zsh` has run the user's `~/.zshrc`); ordinary terminals on the host are completely unaffected.
   - When the user types an agent command in a pane, `agstew shim <bin>` follows the matching `AgentAdapter`'s rules to append session-level system prompt arguments (or runtime config env vars) and `exec`s into the real process; `--help`, `--version`, and management subcommands such as `mcp` / `auth` are passed through unchanged.
3. **Conditional `SessionStart` hook (for `agy`, which has no command-line system prompt flag)**:
   - Interactive `agy` offers no command-line flag like `--append-system-prompt`, so on first launch (when `~/.gemini` exists, unless `AGSTEW_NO_AUTO_SETUP=1`; or explicitly via `agstew install`) agstew non-destructively merges an `agstew-session-context` hook into `~/.gemini/config/hooks.json` that calls `agstew hook session-start`.
   - When `agy` runs in a terminal outside `agstew`, `$AGSTEW_TASK_ID` is absent, so the hook just returns `{}` (zero context injected, zero tokens spent); when `agy` runs inside an `agstew` pane, the hook returns `injectSteps.systemMessage`, silently injecting the current identity and coordination conventions.

4. **Your preferences (`agstew prefs`)**: every guide ends with the user's local preferences that apply to the task: the global file, then the file of the task's project. They are free-form Markdown kept under `~/.agstew/`, never in a repository (nothing to commit or gitignore):

   | Layer | File |
   |---|---|
   | global | `~/.agstew/preferences.md` |
   | project | `~/.agstew/projects/<name>-<hash>/preferences.md` (a `root` file next to it records the project path) |

   - **Project**: the Git repository root of the task's directory; a linked worktree (such as one from `agstew spawn --worktree`) belongs to its main repository, a submodule is its own project, and outside Git the directory itself is the project. The directory is where the agent starts: the task's directory for a direct launch, the pane's current directory for an agent started in a shell (shim) or by the `SessionStart` hook.
   - **How agents read them**: the guide labels them as the user's preferences on this machine, which take precedence over the default practices described in the repository's docs but are not a permission grant (anything that needs approval still does). Each file adds at most 8 KiB; the rest is cut with a note pointing to `agstew prefs show`.
   - **When**: they are read when the agent starts. Tasks already running keep their guide; every guide says `agstew prefs show` prints the current preferences, and `agstew context` renders the guide again. With no preferences, the guide says so in one line.
   - **Recording**: Main's guide tells it to record a lasting preference the user states ("from now on…") with `agstew prefs append` (this project, or `--global`) and to tell the user.
   - **Independent of the daemon**: the files are not daemon state, so `agstew reload`, upgrades and rollbacks never touch them; the `agstew prefs` commands work without a daemon.
   - **No secrets**: agents see the text, so do not put tokens, passwords or keys in it.

   ```bash
   agstew prefs show [--global | --project] [-C <dir>] [--json]   # default: what applies here (global, then project)
   agstew prefs path [--global | --project] [-C <dir>]            # the file, whether or not it exists (default: project)
   agstew prefs append [--global] "<preference>"                  # a one-line text becomes a `- ` list item; `-` reads stdin
   agstew prefs set [--global] "<markdown>" | -                   # replace; the previous text is kept in preferences.md.bak
   agstew prefs edit [--global]                                   # $VISUAL / $EDITOR (default vi)
   agstew prefs clear [--global]                                  # delete (kept in .bak)
   agstew prefs list                                              # every preferences file
   ```

5. **Plugin guide text**: after the preferences come the `[[guide]]` fragments of the enabled plugins ([plugins](./plugins.md)) that target the task's role and agent, each framed by `<<< plugin <name> … >>>`. They are read when the guide is generated, like the preferences; the inline-image plugin uses this to tell agents its marker format.

---

## 3. Built-In Adapter Matrix for 4 Mainstream Agents

Run `agstew agents` to list all registered adapters along with local binary detection results:

| Agent ID | Binary | Recommended Wakeup | Silent Context Injection |
|---|---|---|---|
| `claude` | `claude` | `Monitor` tool runs `agstew watch` as a background stream | Pane Shim appends `--append-system-prompt "<guide>"` plus `--settings` hooks (SessionStart; for Main also the per-turn `UserPromptSubmit` reminder) |
| `agy` | `agy` | Background Task (`WaitMsBeforeAsync: 500`, `BypassSandbox: true`) runs `agstew wait --any` | Conditional `SessionStart` hook injects a hidden `systemMessage` + pane Shim adds `--add-dir ~/.agstew` + `command(agstew)` allow rule in agy's `settings.json` for its terminal sandbox (added by `agstew install`) |
| `codex` | `codex` | Steward: `[agstew event]` messages pushed with `codex queue` (codex-cli ≥ 0.177); otherwise, and for workers, `agstew wait --any` / `agstew inbox` | Pane Shim appends `-c developer_instructions="<guide>"` |
| `opencode` | `opencode` | `agstew wait --any` / `agstew inbox` | Pane Shim generates `~/.agstew/context/<task>-opencode.md` on the fly and non-destructively merges it into `"instructions"` in `OPENCODE_CONFIG_CONTENT` (for Main also the per-turn reminder `"plugin"`) |

**Per-turn delegation reminder for Main** (`delegation_reminder`, see §1): which agents get it.

| Agent | Per-prompt hook | Reminder | Why |
|---|---|---|---|
| `claude` | `UserPromptSubmit` (`additionalContext`), session `--settings` | yes | supported per launch, nothing written to the user's config |
| `codex` | `UserPromptSubmit` (accepted via `-c hooks.UserPromptSubmit=...`) | no | hooks not marked trusted are skipped unless Codex runs with `--dangerously-bypass-hook-trust`, which agstew will not pass for the user |
| `agy` | `PreInvocation` (every model call), `injectSteps` | no | only from the global `~/.gemini/config/hooks.json` or a trusted workspace `.agents/hooks.json`, and injected steps stay in the conversation, so the line would pile up turn after turn |
| `opencode` | plugin hooks `chat.message` (each user message) + `experimental.chat.system.transform` (each model request) | yes | for Main the pane shim / direct launch writes `<runtime>/context/agstew-opencode-delegation-reminder.js` and adds it to the `"plugin"` array of this launch's `OPENCODE_CONFIG_CONTENT` (the user's own plugins kept; nothing written to opencode's config directories). On each user message the plugin runs `agstew hook user-prompt-submit --agent opencode` (the plain line for Main while the setting is on, nothing otherwise) and appends that line to the system prompt of the turn's model requests; the system prompt is rebuilt per request, so it never accumulates. `system.transform` is marked experimental by opencode |

**Restore after a reboot** (`agstew resume`, see [architecture](./architecture.md#restore-after-a-reboot-reboot-snapshot)): each adapter says how its session is learned and resumed (`AgentAdapter::session_id_env`, `resume_args`, `build_resume_launch`; the `resume` column of `agstew agents`).

| Agent | Session id learned from | Resumed with | Notes |
|---|---|---|---|
| `claude` | `--session-id <uuid>` chosen at launch; `SessionStart` hook stdin (`session_id`, on every start, also after `/clear`, `/compact` and a background-job fork, whose new id replaces the old one); `CLAUDE_CODE_SESSION_ID` in tool calls | `claude --append-system-prompt <guide> --settings <hook> --resume <id>` | the hook re-adds the guide for every `source` but `startup` |
| `codex` | `CODEX_THREAD_ID` in tool calls | `codex -c developer_instructions=<guide> resume <id>` | the variable is not documented by Codex; seen in codex-cli 0.169 |
| `agy` | `ANTIGRAVITY_CONVERSATION_ID` in tool calls | `agy … --conversation <id>` | the variable is not documented; seen in the current `agy` |
| `opencode` | — (no documented way for a running TUI to tell its session) | started afresh with the task's title, summary and last output | `opencode --session <id>` exists, but the id is unknown |
| custom | the variable named by `session_id_env` | the agent's direct launch + `resume_args` (`{session_id}` replaced) | without both: started afresh |

The id is known only once the agent ran a command (any `agstew` call reports it); an agent that never did starts afresh after a reboot. The daemon removes these variables from every pane's environment.

---

## 4. Two Ways to Add a New Agent

### Option 1: Declarative JSON Extension (No Recompilation)
Create a config file at `~/.agstew/agents/<id>.json`; the Daemon and CLI load it automatically and generate the corresponding pane `PATH` Shim:

```json
{
  "id": "myagent",
  "display_name": "My Custom Agent",
  "binary": "myagent",
  "aliases": ["ma"],
  "system_prompt_flag": "--system-prompt",
  "system_prompt_env": null,
  "prompt_flag": "--prompt",
  "submit_key": "enter",
  "extra_args": [],
  "passthrough_subcommands": ["auth", "config", "mcp"],
  "session_id_env": "MYAGENT_SESSION_ID",
  "resume_args": ["--resume", "{session_id}"]
}
```

Only `id` and `binary` are required; `session_id_env` (the variable through which the agent tells the commands it runs its session id) and `resume_args` (what resumes that session; `{session_id}` is replaced) let `agstew resume` bring its sessions back after a reboot — without them a restored task starts the agent afresh with the task's context; `display_name` is the name task cards show for the agent (defaults to `id`); `submit_key` (e.g. `cmd+enter`, default `enter`) is the key `agstew send` uses to submit. Afterward, `agstew agents` shows `myagent [custom]`, and you can use `agstew spawn --agent myagent ...` or simply type `myagent` in a pane.

### Option 2: Compile-Time Rust `AgentAdapter` Plugin
1. Add `<vendor>.rs` under `crates/agstew-core/src/agents/` and implement the `AgentAdapter` trait (defining `id`, `display_name`, `binary_name`, `wakeup_strategy`, `injection_strategy`, `render_guide`, `build_direct_launch`, `prepare_shim_exec`, and optionally `card_label` (the short name on task cards, defaulting to `display_name`), `session_id_env` / `resume_args` / `build_resume_launch` (restore after a reboot), `aliases`, `passthrough_subcommands`, `resolve_submit_key`, `install_host_hooks` and `render_hook_output`).
2. Register `Arc::new(<vendor>::VendorAdapter)` in `AgentRegistry::builtin_only()`.
3. No changes are needed in the protocol layer (`agstew-proto`), TUI (`agstew-tui`), CLI (`agstew-cli`), or the Shim dispatch layer.

# agstew — Agent Steward

English | [简体中文](./README_zh.md)

`agstew` (**Ag**ent **Stew**ard) is a terminal workspace for running several CLI coding agents side by side — **Claude Code, Antigravity (`agy`), Codex and OpenCode** (plus plain shells) — with one **Main** agent that delegates work to subtasks and gets woken up when they report back.

It is a persistent multiplexer like `tmux` (sessions live in a background daemon; detach and re-attach at will) combined with a small **plain-text coordination protocol**: subtasks report through mailboxes, the Main agent is woken through each agent's native mechanism, and nothing is ever typed into a terminal behind your back.

![agstew workspace: WorkGroup tabs shop-api and web-ui, each with a red dot for an open notification, and the notification bell in the top-right corner; task cards (title / directory / status · agent / latest activity) for Main (Claude Code) and subtasks running Claude Code, a plain shell, Codex and Antigravity, one with the worktree marker ⎇ api-refactor; below, the Main session spawning subtasks and handling their reports next to a column split between two subtask sessions](./docs/images/overview.svg)

*The screenshot shows one WorkGroup (`shop-api`) next to a second tab (`web-ui`); both tabs carry a red dot because each has an open notification (a finished subtask), and the `🔔` in the top-right corner counts them. Main (`t1`, Claude Code) has spawned subtasks on different agents, one of them in its own worktree. Their cards sit above the live sessions; Main's session shows `agstew watch` delivering a `done` and a `blocked` report and Main answering with `agstew reply`.*

---

## Features

- **Runs in the background** — every terminal, screen, layout and mailbox lives in a background daemon, not in the TUI. Detaching the TUI (`Ctrl-b q`) or closing the terminal window leaves agents running; `agstew` re-attaches to the same state later, and several TUIs can be attached at once.
- **One Main agent, many sub-agents** — each WorkGroup has a Main task (the steward) that delegates to any number of subtasks (workers). Subtasks report back to the task that spawned them, so one Main agent can drive several agents working in parallel.
- **Multiple agents supported** — Claude Code, Antigravity (`agy`), Codex and OpenCode have built-in adapters, any command or plain shell can run as a task, and other CLI agents are added with a JSON file under `~/.agstew/agents/` without recompiling.
- **Agents spawn tasks themselves** — an agent started inside agstew is given the coordination guide automatically, so it can split work and start subtasks with `agstew spawn` (choosing the agent, prompt and an optional worktree) without you creating them by hand.
- **Communication between tasks** — subtasks send progress, blocking questions and final results to their parent's mailbox with `agstew report`; the parent is woken through the agent's own mechanism (`agstew watch` / `agstew wait`) and answers with `agstew reply` or `agstew send`. Nothing is typed into a terminal behind your back.
- **Notification center** — what needs you is collected in one place (`🔔`, `m`): finished work and failed exits arrive as *infos* (a red `●` on the tab and card), questions left waiting and decisions Main asks of you as *decisions* (`!N`). Terminal noise never raises one, and Enter takes you straight to the task.
- **Multiple workspaces** — each WorkGroup is a separate tab with its own Main task, subtasks, layout and working directory, so unrelated projects or streams of work run side by side in one daemon.
- **One view of tasks and sessions** — the upper zone shows a card per task (title; working directory; status and agent; latest command or activity); the lower zone shows the live terminals of those tasks. Clicking a card previews or focuses its terminal, so task state and output are never in separate places.
- **Flexible layout** — sessions are arranged in columns that can be split vertically, resized by dragging borders and spread over several pages; cards and panes are rearranged by drag and drop, from the page layout popup, or with `agstew layout`.
- **Git worktrees** — a task can get its own `agstew/<name>` branch and worktree directory (a checkbox in the TUI, or `--worktree` on the CLI), so parallel agents do not edit the same checkout. Clean worktrees are removed when the task closes.
- **Hot upgrade** — `agstew update` downloads a new release and switches the running daemon onto it in the same process (`agstew reload` does the same for a binary you installed yourself); every terminal, agent and layout keeps running across the upgrade.
- **Restore after a reboot** — the daemon keeps a snapshot of its WorkGroups, tasks, layout and screens. After a restart of the computer (or a crash), `agstew` asks whether to restore them: ids, cards and layout come back, Claude Code, Codex and `agy` resume their own sessions, and shells replay their screen history and reopen `vim` / `less` / `htop`-like programs (anything else is only typed at the prompt, never run).
- **Your preferences, on your machine** — `agstew prefs append "..."` records how you want agents to work (globally or per project, kept under `~/.agstew/`, never in the repository); every task agstew starts gets them in its guide, and Main records new ones when you say "from now on…".
- **One-step install** — a single shell command installs a prebuilt binary; shims, context injection and the `agy` hook are set up on first launch, with no configuration files to write.

---

## Concepts

```text
daemon (socket ~/.agstew/agstew.sock)
└── WorkGroup g1 "my-project"                 ← a tab in the TUI
    ├── task g1.t1  Main (steward)            ← a card; runs one session (PTY)
    │   ├── task g1.t2  worker                ← reports to g1.t1
    │   └── task g1.t3  worker
    │       └── task g1.t4  worker            ← reports to g1.t3
    └── session pages                         ← how pinned sessions are laid out
        ├── page 1: column [t1] | column [t2 / t3]
        └── page 2: column [t4]
```

In the screenshot at the top, each tab is a WorkGroup, each card a task and each pane in the `Sessions` zone a session; the page layout popup under [Sessions and layout](#sessions-and-layout) shows the pages of a WorkGroup.

- **Daemon (service)** — the background process (`agstew daemon run`) that owns all state: every task's PTY and screen, the plain-text output logs, the task tree, mailboxes, layout and settings. The TUI and every CLI command are clients that talk to it over a Unix socket (`~/.agstew/agstew.sock` by default). It starts automatically when `agstew` or any command that needs it runs; a leftover socket file nobody listens on is replaced, but a socket the command may not reach (permission denied, e.g. from a sandbox around the agent) is left alone and the command fails with an error instead of starting a second daemon. It does not exit when the TUI detaches or the terminal closes, and keeps running until `agstew stop` (or until the machine restarts). When the daemon stops, every session ends; the next start offers the WorkGroups back (`agstew resume`, the TUI asks) unless you stopped it with `agstew stop --discard`. `agstew reload` replaces its binary without stopping it, keeping all state.
- **WorkGroup** — a unit of work shown as one tab. A WorkGroup has a Main task, any number of subtasks, its own card order and session layout; it has an id (`g1`, `g2`, …) and numbers its tasks from `t1`. It has no fixed directory: it follows the live working directory of its Main terminal, and new subtasks and worktrees start there. Closing the Main task closes the whole WorkGroup.
- **Task** — one unit of execution inside a WorkGroup, shown as a card. The first task, `t1`, is **Main** (role `steward`); every other task is a subtask (role `worker`) with a parent that receives its reports. Subtasks can spawn their own subtasks, so the tasks form a tree; when a task closes, its children are re-attached to the nearest live ancestor. Ids are group-scoped (`g2.t3`, short form `t3`). A task has a title, a status (`running`, `idle`, `blocked`, `done`, `exited`), a summary, an agent label, a working directory, an optional worktree and a mailbox.
- **Session** — the live terminal of a task: a native PTY running a shell, an agent or a command, with its screen, a 5000-line scrollback and a plain-text log ring read by `agstew logs`. Each task has exactly one session, and it keeps running whether or not it is on screen. In the lower zone a session is shown as a pane when the task is **pinned** (a persistent column or split pane) or **previewed** (the single temporary `🔍 Preview` pane opened by clicking an unpinned card).
- **Page** — one screen of the lower session zone of a WorkGroup. Pinned sessions are arranged in columns, a column can hold several vertically split panes, and every column belongs to one page. Only one page is shown at a time and its columns fill the full width (there is no horizontal scrolling); `[` / `]` and the page numbers in the `Sessions` title switch pages; the page layout popup (`w`) and `agstew layout move-session --page` move sessions between pages. Pages are numbered from 1 in the UI (0-based on the CLI). A page exists only while it holds sessions: when its last session is unpinned, closed or moved away, the daemon removes it and renumbers the pages after it. If you are viewing that page, the TUI keeps showing it empty, with its page number, until you switch to another page. Likewise, the blank page opened from the dashed box in the page layout popup exists only in that TUI view; pinning a task or dropping a session there creates it, and switching away without doing so discards it.

---

## Install

Prebuilt binaries for macOS (Apple Silicon / Intel) and Linux (x86_64 / ARM64):

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Kralite/agstew/releases/latest/download/agstew-cli-installer.sh | sh
```

That's all: the installer puts `agstew` in `~/.local/bin` and adds it to your `PATH`, and the first launch sets up everything else (pane shims, and the `agy` hook if you use agy). If you use agy, also run `agstew install` once: it lets agy run `agstew` outside its terminal sandbox without asking you each time (agy's sandbox blocks the daemon socket). Open a new terminal and run `agstew agents` to see which agents were detected. You also need the agent CLIs you want to use (`claude`, `codex`, `agy`, `opencode`) on your `PATH`.

## Quick start

```bash
cd ~/code/my-project
agstew            # starts the daemon and opens the TUI; the Main pane is a shell
claude            # run your agent in the Main pane — it receives the coordination guide automatically
```

Then just ask Main for parallel work, e.g. *"Split this refactor into an API task and a test task and run them in parallel."* Main spawns subtasks (`agstew spawn --agent claude --prompt …`), arms `agstew watch`, and is woken when they report `done` — it waits until a subtask's output has settled before summarizing.

You can also create tasks yourself: click the `＋` card (or `Ctrl-b c`), right-click it for one-click Claude / Codex / Antigravity / OpenCode / Shell tasks, or run `agstew spawn` from another terminal.

### Essential keys

| Keys | Action |
|---|---|
| Click a card / `Enter` | Preview or focus its session; click inside a pane to type into it (`Ctrl-\` leaves) |
| `Ctrl-b c` / `x` / `r` / `p` | New task / close / rename / pin-unpin (prefix: press `Ctrl-b`, then the key) |
| `Ctrl-b s` / `u`, `Ctrl-b <` / `>` | Split into the focused column / unsplit, move a column |
| `[` `]`, `w` | Previous / next session page, page layout popup |
| Drag card / pane title / border | Reorder, move or split a session, resize columns and panes |
| `Cmd+C` or right-click → Copy | Copy selected text (selection also auto-copies) |
| `m` or click `🔔` | Notification center: `Enter` goes to the task, `Space` marks handled |
| `?` / `S` | Shortcuts / Settings (theme, idle timeout, pin defaults…) |
| `Ctrl-b q` or `⎋` | Detach — everything keeps running in the daemon |

The full reference is in [docs/tui-and-layout.md](./docs/tui-and-layout.md).

### Updating agstew

```bash
agstew update              # download the latest release, verify its SHA-256, swap the binary, hot-reload the daemon
agstew update --check      # only show "current → latest" (or "up to date")
```

`agstew update` keeps every session alive (it reloads the running daemon onto the new binary) and never touches the current install if a download, checksum or self-test fails. Re-running the installer followed by `agstew reload` does the same thing by hand.

To find the latest release it asks the GitHub API first and, if that fails, reads the tag from the redirect of `https://github.com/Kralite/agstew/releases/latest`. The anonymous API allows only 60 requests per hour per IP (shared NAT and office networks run out quickly); set `GH_TOKEN` or `GITHUB_TOKEN` to any GitHub token to use your own quota. The token is sent only to `api.github.com` and never printed. If both lookups fail, the error says whether GitHub is rate-limiting you (and when the limit resets) or the network is unreachable, and what to do (token, proxy via `HTTPS_PROXY`). See `agstew update --help` for the endpoint overrides.

`agstew start` / `stop` / `restart` are the usual lifecycle trio; `stop` and `restart` (= stop + start) close every session, which the next start offers back (labelled as stopped by you; `--discard` keeps nothing). A daemon older than the hot-reload feature needs one `agstew restart`.

---

## Functionality

### Tasks and WorkGroups

- Create a WorkGroup from the `[+]` tab, `Ctrl-b g` or `agstew group new --name <n> [--agent <id>]`; rename and close it from the tab's right-click menu, `Ctrl-b G` or `agstew group rename` / `close`.
- Create a task from the `＋ New Task` card or `Ctrl-b c` (title, agent, launch command or prompt, Git worktree, pin), with one click from the card's right-click menu (Claude, Codex, Antigravity, OpenCode, Shell), with `Split Right` / `Split Down` on a pane, or with `agstew spawn`.
- Rename (`Ctrl-b r`, `agstew card --title`), close (`Ctrl-b x`, `✕`, `agstew kill`) and reorder tasks (drag a card, `Ctrl-b H/L/K/J`, `agstew layout move-card`).
- Each task card has four lines: the title with its pin and close buttons; the live working directory (with a `⎇ <name>` marker for a task in its own worktree); the status followed by the running agent, e.g. `● IDLE · Claude Code` (the agent is detected even when you start it by typing its command in a shell; a plain shell shows only the status); and the latest command or activity, i.e. the task's summary: its launch command at first, then the latest `agstew card --summary`, `report` message or line sent with `agstew send`. Status switches between `RUNNING` and `IDLE` from terminal activity (idle threshold configurable) and to `BLOCKED` / `DONE` / `EXITED` from reports and exit codes.

### Coordination between agents

- **Report**: `agstew report [-s working|blocked|done] "<msg>"` writes to the parent's mailbox; `agstew card --summary` updates the card without waking anyone.
- **Wake-up**: `agstew watch` streams one line per event (used by Claude Code's `Monitor`; it exits by itself when the watched subtasks are gone); `agstew wait --any` blocks until the next event (used by `agy`'s Background Task); a Codex steward is woken by an `[agstew event]` message the daemon pushes into its session with `codex queue` (codex-cli 0.177 or later, otherwise it uses `agstew wait --any`). `done` reports are delivered only after the worker's output has settled, so the steward does not summarize a half-written answer.
- **Answer and follow up**: `agstew reply <id> "<msg>"` answers a blocked subtask through its mailbox; `agstew send <id> "<text>"` types into a live task and presses the agent's configured submit key (read from its keybinding config, e.g. `cmd+enter`). When a blocked subtask needs a user decision, Main's guide instructs it to raise a decision notification and ask the user interactively via its native multiple-choice tool (`ask_question`, `AskUserQuestion`, `request_user_input`, or `question`, falling back to numbered options in chat) before forwarding the answer with `agstew reply <id>`.
- **Inspect**: `agstew status` (status, `alive`, `waiting_mailbox` per task), `agstew inbox` (unread messages), `agstew logs <id> --tail N` (ANSI-stripped output).
- **Safety nets**: a worker that produced output for 10 seconds or more and then goes quiet without reporting produces an `event=status status=idle` event (a single byte, a short burst or a periodic ticker does not); `agstew send` to an agent worker appends a reminder to report when done.

### Notifications

- Notifications are what the user has to look at, kept apart from the agents' mailboxes. An **info** is raised when a subtask's `done` report reaches Main or a task exits with a non-zero code before reporting done; a **decision** when a `blocked` question to Main stays unanswered for 10 minutes, or when Main runs `agstew notify raise --kind decision`. Nothing else raises one: progress reports, terminal output, idle/running changes, normal exits, redraws and reloads stay quiet.
- The tab shows `●` for open infos and `!N` for N open decisions, the task's card shows the same marker, and the `🔔 N` bell left of `⎋` counts every group. Switching to a group does not clear them.
- The notification center (`m`, `F3` or click `🔔`) groups open notifications by WorkGroup with decisions first and shows the selected one in full. `Enter` goes to the task, `Space` marks it handled, `a` marks every info handled, `Tab` shows the Handled page (who handled it and why), `u` reopens. An info counts as handled once you have selected it; a decision only when you say so.
- Answering a blocked question (`reply`, `send`), closing a task or closing a group settles its notifications automatically, with the reason recorded and a way to reopen.
- **Too much?** Turn notifications off: Settings → *Notifications*, `o` in the center, or `agstew notify off`. Nothing new is raised and no markers show (a muted `🔕` stays); the open ones are kept for when you turn them back on, and Main is told to ask in chat instead. The switch is kept in `~/.agstew/settings.json`.
- `agstew notify list` / `raise` / `ack` / `reopen` do the same from the CLI (`--json` for scripts); Main's injected guide uses `raise` and `ack`. Details: [docs/coordination-and-agents.md](./docs/coordination-and-agents.md#notifications-for-the-user).

![Notification center: the Open page lists shop-api's decision "Ship the order API refactor behind a feature flag?" (selected, from t2) above an info "README updated" from t4, then web-ui's info "Dark mode shipped"; below, the decision's full text with its two options; the tab bar shows shop-api !1 and web-ui ●](./docs/images/notifications.svg)

### Sessions and layout

- Pin and unpin sessions (`📌` / `○` button on the card, `Ctrl-b p`, `agstew pin` / `unpin`); preview an unpinned task by clicking its card.
- Split a column vertically (`Ctrl-b s`, drag a pane title onto another pane's top or bottom half), unsplit (`Ctrl-b u`), move columns (`Ctrl-b <` / `>`, drag), resize columns and panes by dragging their borders (`agstew layout resize`).
- Switch pages with `[` / `]` or the page numbers, and move sessions between pages or onto a new page in the page layout popup (`w`).
- Type into a session after clicking it or pressing `Enter` (`Ctrl-\` leaves); keys including `Cmd+Enter` / `Ctrl+Enter` are passed through. Scroll the history with the wheel or `PgUp` / `PgDn`; select text with the mouse to copy it (also over SSH, via OSC 52).
- Every layout and lifecycle command sits behind the `Ctrl-b` prefix, so stray typing cannot close or move anything. Right-click menus on tabs, cards and panes offer the common actions.

| Page layout popup | Right-click menu on a session pane (Violet theme) |
|---|---|
| ![Page layout popup: page 1 holds the Main session; page 2 holds a column split between t2 and t3 and a second column with t4; sessions are dragged between pages or onto a new page](./docs/images/page-layout.svg) | ![Right-click menu on the Main session pane with Copy, Split Right, Split Down, Unpin, Rename and Close Group](./docs/images/context-menu.svg) |

### Git worktrees

- Tick **Git Worktree** in the new-task panel or pass `agstew spawn --worktree <name>` to run the task in `<repo>/.agstew/worktrees/<name>` on branch `agstew/<name>` (an existing worktree or branch of that name is reused).
- `.agstew/` is added to `.git/info/exclude`; files listed in a `.worktreeinclude` at the repo root (e.g. `.env`) are copied into new worktrees.
- Closing a task removes a clean worktree and its branch; one with changes is kept unless you choose to remove it (`agstew kill <id> --cleanup-worktree` on the CLI). A worktree shared with another open task is always kept.

![New Subtask panel: title "checkout flow", agent claude, a prompt, the Git Worktree checkbox ticked with name checkout-flow and the hint "branch agstew/<name>", and Pin Session ticked](./docs/images/new-task.svg)

### Daemon, upgrade and diagnostics

- `agstew` / `agstew tui` opens or re-attaches the TUI (starting the daemon if needed); `Ctrl-b q` or `⎋` detaches.
- `agstew start` / `stop` / `restart` manage the daemon; `stop` and `restart` close every session.
- `agstew update [--check]` downloads the latest release, verifies its checksum and hot-reloads the daemon; `agstew reload` hot-reloads onto an already installed binary. Both keep every session.
- `agstew logs --daemon` / `--tui` / `--crash` read the diagnostic logs under `~/.agstew/logs/`.
- The TUI restores the terminal however it ends (detach, errors, `SIGHUP` / `SIGTERM` / `SIGINT` / `SIGQUIT`, `SIGTSTP`). Only `kill -9` or a dropped ssh connection can leave a terminal reporting mouse motion (`35;22;2M…` at the prompt); run `reset` there ([details](./docs/tui-and-layout.md#terminal-modes-and-restoring-them)).
- **Restore after a reboot**: the daemon saves its state to `~/.agstew/state/current/` a moment after each change (WorkGroups, tasks, cards, pages, columns, splits and sizes, pins, unread mail, notifications, each agent's session id, each shell's foreground program and directory, and up to 2 MiB of screen history per session, 64 MiB in all). When the daemon ended (a reboot, a crash, a kill, or `agstew stop` / `restart`), the next `agstew` asks first, saying how and when it ended: check or uncheck groups and tasks (`Space`, `a`), `Enter` restores, `d` declines (the snapshot is archived, never deleted), `Esc` decides later. `agstew resume [--list] [--json] [--yes] [-g <group>] [--task <id>]` / `agstew resume --discard` do the same from the command line; `agstew start --no-tui` only prints a hint.
  - Restored tasks keep their ids, titles, parents, cards and places in the layout and show `↻ RESTORED` until used. An agent task resumes its own session (`claude --resume`, `codex resume`, `agy --conversation`, a custom agent's `resume_args`), guide injected as usual; an agent that cannot (OpenCode, or no session id was seen) starts afresh with the task's title, summary and last output. A shell replays its screen (display only), starts in its last directory and reopens a viewer/monitor (`vim`, `nvim`, `less`, `man`, `htop`, `top`, `btop`, `tail -f`, `ssh host`, a bare REPL, plus `restore_programs` in `~/.agstew/settings.json`); any other command is put at the prompt (zsh) or into the history and printed (bash), never run.
  - Lost with the old processes, and said so on the card and in the notification center: `blocked` questions waiting for an answer and running `wait` / `watch` calls. A worktree that no longer exists is noted and the task starts in its group's directory.
  - After `agstew stop` / `restart` the session is offered too, marked "You stopped it with `agstew stop` at <time>" rather than as a crash; `agstew stop --discard` / `restart --discard` archive it instead (nothing is offered). A new daemon never writes over the previous snapshot: one still pending is archived as `superseded`. `agstew reload` / `update` keep the live sessions. Files are `0600` in `0700` directories; screen history may contain secrets: turn it off in Settings (*Save Screen History*) or with `"save_screen_history": false`, and remove old snapshots under `~/.agstew/state/archive/`.
- `agstew screenshot` renders what the TUI shows, without a terminal, as text, ANSI or SVG (`-f`, `-o`, `-g`, `--size`). Without actions it is strictly read-only (no input, layout, focus or resize changes, and nothing it shows is marked handled). With input actions (`key:C-b c`, `type:…`, `click:@text`, `rclick:…`, `drag:…`, `wait:<text>`, or a `--script` file) it drives the TUI for real, so dialogs and menus can be captured; point it at an isolated daemon (`--socket`) for anything you do not want to happen. It never starts a daemon.

### Agents and configuration

| Agent | Wake-up mechanism | Context injection | Restore after a reboot |
|---|---|---|---|
| `claude` | `Monitor` streaming `agstew watch` | `--append-system-prompt` via pane shim | `--resume <session id>` |
| `agy` | Background Task on `agstew wait --any` | `SessionStart` hook | `--conversation <id>` |
| `codex` | Main: `codex queue` push (≥ 0.177), else `agstew wait --any` / `inbox` | `-c developer_instructions=…` via pane shim | `codex resume <id>` |
| `opencode` | `agstew wait --any` / `inbox` | `OPENCODE_CONFIG_CONTENT` instructions | started afresh with the task's context |
| custom | — | `~/.agstew/agents/<id>.json` | `resume_args` + `session_id_env`, else afresh |

- `agstew agents` lists the registered adapters and whether each binary was found; `agstew context` prints the guide injected into the current pane.
- **Preferences** (`agstew prefs show | path | edit | set | append | clear | list`): free-form Markdown in `~/.agstew/preferences.md` (global) and `~/.agstew/projects/<name>-<hash>/preferences.md` (per project: the Git repository root, a worktree counting as its main repository, else the directory). They are added to the guide of every task agstew launches, Main and subtasks, as the user's preferences on this machine: they take precedence over a repository's default practices but grant no permissions. Up to 8 KiB per file; tasks already running can read them with `agstew prefs show`. Do not store secrets there. Details: [docs/coordination-and-agents.md](./docs/coordination-and-agents.md#2-single-binary-dynamic-context-injection-no-external-skills).
- The coordination guide is injected only inside agstew panes (PATH shim / `SessionStart` hook); the same agents started in other terminals are unaffected.
- **Settings** (`S`): color theme (six themes), idle threshold, mouse-wheel policy for TUI apps in panes, auto-copy on select, whether new tasks are pinned by default, notifications, whether screen history is saved for a restore after a reboot, Main's per-turn delegation reminder, **Main: Pick Subtask Model & Effort** (on by default: guides Main to pass `--model` and `--effort` sized to each subtask's complexity; explicit flags always work even when off), and auto-approve for newly spawned agent tasks. Everything but the wheel and copy policies is stored in the daemon (`~/.agstew/settings.json`) and shared by all TUIs.
- **Files and environment**: `~/.agstew/preferences.md` and `~/.agstew/projects/*/preferences.md` (your preferences), `~/.agstew/agents/<id>.json` (custom agents), `~/.agstew/submit_keys.json` or `AGSTEW_SUBMIT_KEY_<AGENT>` (submit keys), `.worktreeinclude` (worktree files), `AGSTEW_NO_AUTO_SETUP=1` (skip the automatic `agy` hook; agy's `command(agstew)` permission rule is only ever added by `agstew install`), `AGSTEW_NO_REPORT_REMINDER=1` (no reminder on `send`), `GH_TOKEN` / `GITHUB_TOKEN` (GitHub quota for `agstew update`).

### CLI reference

Task ids are group-scoped (`g2.t3`); the short form `t3` works everywhere inside a pane or with `-g`. Run `agstew <command> --help` for every option and example.

| Command | Description |
|---|---|
| `agstew` / `agstew tui` | Open or re-attach the TUI |
| `agstew start` / `stop` / `restart` | Start / stop / stop + start the daemon (stop and restart close every session) |
| `agstew reload` | Hot-reload onto the installed binary, keeping every session |
| `agstew resume [--list] [--json] [--yes] [-g <group>] [--task <id>]` / `--discard` | After a reboot: list, restore (all or some) or archive the session the old daemon left |
| `agstew update [--check]` | Self-upgrade to the latest release and hot-reload the daemon |
| `agstew group list` / `new --name <n> [--agent <id>]` / `rename` / `close` | Manage WorkGroup tabs; a new group follows its Main terminal's directory |
| `agstew spawn -t "..." [--agent <id>] [--model <m>] [--effort <lvl>] [--prompt "..."] [--worktree <name>] [--pin\|--no-pin] [-- <cmd>]` | Spawn a subtask (unpinned when spawned from inside a task); `--prompt` without `--agent` runs the parent's agent, and `--prompt`/`--model`/`--effort` are refused for a plain shell or `-- <cmd>`; `--model`/`--effort` map to each agent's flags (effort flags & levels discovered dynamically from `<agent> --help`); the output names the `agent=` that runs |
| `agstew report [-s working\|blocked\|done] "<msg>"` | Report to the parent's mailbox |
| `agstew card [--title …] [--status …] [--summary …]` | Edit a task card (formerly `agstew update`, which still forwards card flags) |
| `agstew watch` / `agstew wait --any` | Stream events (Claude `Monitor`) / block until the next event (`agy` Background Task) |
| `agstew status` / `inbox` / `logs <id> --tail 30` | Plain-text status, unread mail, ANSI-stripped output tail |
| `agstew screenshot [-g <group>] [-f text\|ansi\|svg] [-o <file>] [ACTION…]` | Capture the TUI without a terminal: read-only by default; actions (`key:C-b c`, `click:@text`, `wait:<text>` …) drive it for real to capture dialogs and menus |
| `agstew reply <id> "<msg>"` / `send <id> "<text>"` | Answer a blocked subtask / type into a live task and submit |
| `agstew notify list` / `raise [-k decision] "<title>" ["<details>"]` / `ack <id> [--reason …]` / `reopen <id>` / `on` / `off` / `status` | List, raise, mark handled and reopen notifications for the user; turn them on or off |
| `agstew pin` / `unpin` / `layout move-card\|move-session\|resize` / `kill <id>` | Session and layout control, close a subtask |
| `agstew prefs show` / `append [--global] "..."` / `set` / `edit` / `clear` / `path` / `list` | Your preferences for agents (global / this project), added to every new task's guide |
| `agstew plugin list` / `install <dir> [--enable]` / `enable` / `disable` / `remove` | Optional plugins in `~/.agstew/plugins` (e.g. inline-image: pictures inside agent replies); see [docs/plugins.md](./docs/plugins.md) |
| `agstew show <file>` | Show an image in a preview overlay of the attached TUI (PNG / JPEG; SVG and others with a plugin) |
| `agstew agents` / `context` / `install` | List adapters, print the injected guide, optional manual install |
| `agstew logs --daemon` / `--crash` / `--tui` | Diagnostic logs under `~/.agstew/logs/` |

---

## Documentation

- [docs/architecture.md](./docs/architecture.md) — daemon/client split, crates, PTY pipeline, hot reload, Git worktrees
- [docs/coordination-and-agents.md](./docs/coordination-and-agents.md) — mailbox protocol, task ids, context injection, agent adapters and extensions
- [docs/tui-and-layout.md](./docs/tui-and-layout.md) — TUI layout, pages, splits, menus, themes and the full key/mouse reference
- [docs/testing.md](./docs/testing.md) — end-to-end test system: hermetic environment, fake agents, wake-up matrix, headless TUI
- [CHANGELOG.md](./CHANGELOG.md) — what changed in each release
- [Contributing: CI and releases](./docs/testing.md#7-continuous-integration-githubworkflowsciyml-ci-macosyml) — GitHub runs everything by default; maintainers can run the macOS part on a Mac (`scripts/ci-local.sh`, `scripts/release-macos.sh`)
- [AGENTS.md](./AGENTS.md) — engineering rules for AI coding agents working on this repo

The screenshots are rendered from the real TUI renderer with demo data: `cargo run -p agstew-tui --example screenshots -- docs/images`.

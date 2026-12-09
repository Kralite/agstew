# agstew — Agent Steward

English | [简体中文](./README_zh.md)

`agstew` (**Ag**ent **Stew**ard) is a terminal workspace for running several CLI coding agents side by side — **Claude Code, Antigravity (`agy`), Codex and OpenCode** (plus plain shells) — with one **Main** agent that delegates work to subtasks and gets woken up when they report back.

It is a persistent multiplexer like `tmux` (sessions live in a background daemon; detach and re-attach at will) combined with a small **plain-text coordination protocol**: subtasks report through mailboxes, the Main agent is woken through each agent's native mechanism, and nothing is ever typed into a terminal behind your back.

![agstew workspace: task cards on top, live agent sessions below](./docs/images/overview.svg)

---

## Highlights

- **One Main, many workers per tab** — every tab is a WorkGroup with a 🏠 **Main** task and any number of subtasks (`t2`, `t3`, …). Agents spawn subtasks themselves with `agstew spawn`; you can too, from the `＋` card.
- **Native wake-ups, no stdin injection** — subtasks `agstew report` progress, blockers or results into a mailbox. Claude's `Monitor` streams `agstew watch`, `agy` uses a Background Task on `agstew wait`, others poll `wait` / `inbox`. `agstew reply` answers a blocked subtask through its mailbox.
- **Persistent daemon with hot reload** — PTYs, screens, layout and mailboxes live in a background daemon. `agstew reload` upgrades it to a newly installed binary **in place, keeping every session running**.
- **Cards + paged sessions** — group tabs show a red dot `●` for updates you have not looked at yet (reports, finished or blocked tasks); task cards show which agent each task runs (`Claude Code`, `Codex`, `Antigravity`, `OpenCode`, `Shell`, …) and wrap by width; pinned sessions are shown one **page** at a time, with vertical splits, drag-to-resize borders and a **page layout popup** to rearrange sessions across pages.
- **Optional Git worktree per task** — tick a checkbox to give a subtask its own branch and directory; clean worktrees are removed when the task closes, and `.worktreeinclude` copies files like `.env` in.
- **Zero-config context injection** — coordination instructions are compiled into the binary and injected per pane (PATH shim / `SessionStart` hook). Terminals outside agstew are untouched. New agents can be added with a JSON file.
- **Keyboard-safe** — layout and lifecycle keys sit behind a tmux-style `Ctrl-b` prefix, so stray typing never closes or moves anything. Six color themes.

| Page layout popup | Right-click menu (Violet theme) | New task with worktree |
|---|---|---|
| ![page layout popup](./docs/images/page-layout.svg) | ![context menu](./docs/images/context-menu.svg) | ![new task panel](./docs/images/new-task.svg) |

---

## Install

Prebuilt binaries for macOS (Apple Silicon / Intel) and Linux (x86_64 / ARM64):

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Kralite/agstew/releases/latest/download/agstew-cli-installer.sh | sh
```

That's all: the installer puts `agstew` in `~/.local/bin` and adds it to your `PATH`, and the first launch sets up everything else (pane shims, and the `agy` hook if you use agy). Open a new terminal and run `agstew agents` to see which agents were detected. You also need the agent CLIs you want to use (`claude`, `codex`, `agy`, `opencode`) on your `PATH`.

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

`agstew start` / `stop` / `restart` are the usual lifecycle trio; `stop` and `restart` (= stop + start) close every session. A daemon older than the hot-reload feature needs one `agstew restart`.

---

## CLI cheat sheet

Task ids are group-scoped (`g2.t3`); the short form `t3` works everywhere inside a pane or with `-g`. Run `agstew <command> --help` for every option and example.

| Command | Description |
|---|---|
| `agstew` / `agstew tui` | Open or re-attach the TUI |
| `agstew start` / `stop` / `restart` | Start / stop / stop + start the daemon (stop and restart close every session) |
| `agstew reload` | Hot-reload onto the installed binary, keeping every session |
| `agstew group new --name <n> [--agent <id>]` | New WorkGroup tab; it follows its Main terminal's directory |
| `agstew spawn -t "..." [--agent <id>] [--prompt "..."] [--worktree <name>] [--pin\|--no-pin] [-- <cmd>]` | Spawn a subtask (unpinned when spawned from inside a task) |
| `agstew report [-s working\|blocked\|done] "<msg>"` | Report to the parent's mailbox |
| `agstew card [--title …] [--status …] [--summary …]` | Edit a task card (formerly `agstew update`, which still forwards card flags) |
| `agstew update [--check]` | Self-upgrade to the latest release and hot-reload the daemon |
| `agstew watch` / `agstew wait --any` | Stream events (Claude `Monitor`) / block until the next event (`agy` Background Task); `event=status status=idle` flags a worker that went quiet without reporting |
| `agstew status` / `inbox` / `logs <id> --tail 30` | Plain-text status, unread mail, ANSI-stripped output tail |
| `agstew screenshot [-g <group>] [-f text\|ansi\|svg] [-o <file>] [ACTION…]` | Capture the TUI without a terminal: read-only by default; actions (`key:C-b c`, `click:@text`, `wait:<text>` …) drive it for real to capture dialogs and menus |
| `agstew reply <id> "<msg>"` / `send <id> "<text>"` | Answer a blocked subtask / type into a live task and submit |
| `agstew pin` / `unpin` / `layout …` / `kill <id>` | Session track and layout control, close a subtask |
| `agstew logs --daemon` / `--crash` / `--tui` | Diagnostic logs under `~/.agstew/logs/` |

## Supported agents

| Agent | Wake-up mechanism | Context injection |
|---|---|---|
| `claude` | `Monitor` streaming `agstew watch` | `--append-system-prompt` via pane shim |
| `agy` | Background Task on `agstew wait --any` | `SessionStart` hook |
| `codex` | `agstew wait --any` / `inbox` | `-c developer_instructions=…` via pane shim |
| `opencode` | `agstew wait --any` / `inbox` | `OPENCODE_CONFIG_CONTENT` instructions |
| custom | — | `~/.agstew/agents/<id>.json` |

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

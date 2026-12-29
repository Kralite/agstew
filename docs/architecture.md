# System Architecture and Runtime Design (`agstew`)

English | [简体中文](./architecture_zh.md)

This document describes `agstew`'s client/server daemon architecture, crate boundaries, dual-path PTY output pipeline, and on-demand Git worktree isolation.

---

## 1. Client/Server Decoupling and the Daemon Model

`agstew` compiles to a single binary that plays three roles: **Daemon (`agstew daemon run`)**, **TUI client (`agstew` / `agstew tui`)**, and **coordination CLI (`agstew spawn/watch/wait/...`)**:

- **The daemon owns all persistent state**: every child-process PTY handle, the `vt100::Parser` virtual screen state machine, the ANSI-stripped plain-text log ring, the WorkGroup task tree, card order, and the split topology of the lower session area (including column widths and pane height ratios), as well as the event mailbox, all live in daemon memory (`agstew-core` + `agstew-server`).
- **Stateless view client**: `agstew-tui` reads and writes state and terminal output solely through NDJSON protocol frames over a local Unix Domain Socket (default `~/.agstew/agstew.sock`). You can detach the TUI (`Ctrl-b q`) or close the terminal window at any time, and background agents and tasks keep running; run `agstew` again to restore the layout and screens within seconds. A future standalone desktop GUI client would connect the same way, as a peer protocol client.

### Hot Reload (upgrade without losing sessions)

`agstew reload` asks the running daemon to re-`exec` itself as the agstew binary you just ran (e.g. after re-running the installer), in the **same process**:

1. The daemon serializes its whole state (groups, tasks, layout, mailboxes, settings, each pane's `vt100` screen and log ring) to `~/.agstew/handoff-<pid>.json`, and clears `FD_CLOEXEC` on every PTY master it owns.
2. It `exec`s `agstew daemon run --resume <file>`. The pid is unchanged, so every pane process stays its child (exit codes are still reaped with `waitpid`) and every PTY master descriptor is inherited. So are the `daemon.lock` descriptor and, when the new binary's `daemon run --help` says it `takes over the daemon lock and listening socket`, the listening socket: their `FD_CLOEXEC` is cleared just before the `exec` (set again if it fails) and their numbers go into the file (`daemon_lock_fd`, `listener_fd`, with the socket's device and inode; all optional, so either side may be an older build).
3. The new binary reads the file first, takes over the lock and the listener (checking each descriptor is that lock file / a socket listening on that path, then setting `FD_CLOEXEC` again), rebuilds the engine, re-attaches the PTYs (nudging full-screen apps to repaint) and serves the socket again. The lock is never free and the socket never refuses a connection during the reload: a command run meanwhile waits in the listener's backlog instead of seeing a stale socket and starting a second daemon. An older target binary gets only the lock (it ignores it, the process keeps holding it) and binds the socket again; a hand-off from an older daemon has neither, so the new image takes the lock and binds as on a fresh start.

Shells and agents in the panes never notice. `agstew watch` streams and blocked `agstew wait` calls reconnect on their own (a normally finished watch ends with an explicit `WatchEnded` frame, so a dropped connection is recognisable), and the TUI reconnects on its next request. A daemon older than this feature can't hand off; run `agstew restart` once. `start` / `stop` / `restart` are the conventional lifecycle trio: `stop` (and therefore `restart` = stop + start) closes every session.

### Single Instance (`daemon.lock`)

One daemon per socket directory: `<socket dir>/daemon.lock` (`0600`, never deleted: a new file would be a different inode a second daemon could lock) is held with an exclusive `flock` for the daemon's whole life, across hot reloads; the kernel releases it when the process dies, even on `kill -9`. The holder writes `pid`, `version`, `started_at_ms` and `socket` into it.

- **Start** (`daemon run`): take the lock first, retrying for up to 10 s (a stopping daemon still saving its final snapshot), and give up early when the socket already answers or cannot be reached. If another process holds it: exit quietly when its socket answers, else fail naming its pid, leaving everything alone. Only the holder removes a stale socket (connect gives `ENOENT` / `ECONNREFUSED`; a socket that answers belongs to an older lock-less daemon and is left to it) and binds; it records the socket file's device and inode right after `bind`, then rotates the reboot snapshot. A filesystem without `flock` (NFS, SMB) is refused with an error suggesting a socket on a local disk.
- **Exit** (`SIGTERM`, `SIGHUP`, `agstew stop` / `restart`): final snapshot, then remove the socket only if that path is still the file this daemon bound (`lstat` device + inode), then release the lock, then exit.
- **Superseded daemon**: a daemon whose lock file was replaced (`fstat` of its descriptor differs from `stat` of the path) writes no more reboot snapshots, settings, `--discard` archives or `codex queue` wakeups.
- **Clients**: `agstew stop` waits (up to 30 s) for the lock to be released and never removes a socket while it is held; `agstew daemon status` answers `running`, `running but unreachable` (pid from the lock file, exit 1) or `stopped`; `agstew stop --force` SIGTERMs an unreachable lock holder after checking it (still the holder, started before the lock was taken, `agstew … --socket <socket> daemon run` per `ps`). Commands that need a daemon start one only when nobody holds the lock and the socket is missing or refused, and never from an agstew pane whose `$AGSTEW_SOCKET` is the target socket (that daemon must be running: a failed connect there is an error, usually a sandbox). The daemon they start runs in its own session (`setsid`) without the caller's `AGSTEW_*` pane variables, pane shim directory, agent session ids or `CODEX_SANDBOX*`. There is no sandbox self-check and `daemon run` never refuses because of environment variables: a daemon inherits the environment of whoever started it, and `daemon run --resume` must work wherever the previous image ran.
- **Settings**: only the daemon on `~/.agstew/agstew.sock` reads and writes `~/.agstew/settings.json`; a daemon on any other socket keeps `settings.json` next to its socket (`settings-<socket name>.json` for another socket inside `~/.agstew`), starting from the defaults.

### Restore After a Reboot (reboot snapshot)

Hot reload keeps the processes; a reboot (or a crash, or `kill -9`) loses them. For that case the daemon keeps a snapshot on disk and a later daemon offers to rebuild from it. Nothing here replaces the hand-off: a reload hands live PTYs over and never offers a restore.

```
~/.agstew/state/                (0700)
  current/                      written by the live daemon
    snapshot.json               (0600) schema, version, pid, clean_shutdown, ended_by, id counters, groups, tasks
    scrollback/<task>.bin       (0600) raw PTY output (ANSI kept), at most 2 MiB per task, 64 MiB in all
  pending/                      what the previous daemon left (moved here when a daemon starts fresh)
  archive/<UTC time>-<why>/     restored / restored-partly / declined / discarded / superseded / incomplete / unreadable
```

- **Writing**: a background loop saves at most every 2 s, and right away after closing a group or a task; `snapshot.json` is rewritten only when it changed and a scrollback file only when that task produced output (atomic rename, `0600`). The final save records how the daemon ended in `ended_by`: `stop` / `restart` (`RpcRequest::StopDaemon`, also `clean_shutdown: true`) or `signal` (`SIGTERM` / `SIGHUP`: a logout or shutdown); a crash or `kill -9` leaves it unset (`unexpected`). All of them are offered next time, labelled; `agstew stop --discard` / `restart --discard` instead move `current/` to `archive/<time>-discarded/` right after the final save, so nothing is offered. A task killed by a signal in the last 10 s is saved as it was before, so the processes a shutdown kills first are still restored.
- **What a task records**: its `TaskInfo` (id, title, role, parent, agent, cwd, worktree, pinned, the agent's own session id), unread mailbox messages, an unanswered `blocked` question, which agent its command is (or which agent was started in its shell, from the shim), its size, its pid, and the foreground process of its terminal (`tcgetpgrp` on the PTY master, then the process's argv and cwd from `KERN_PROCARGS2` / `proc_pidinfo` on macOS or `/proc` on Linux).
- **Agent session ids**: Claude Code is started with `--session-id <uuid>` and also reports its id through its `SessionStart` hook (`--settings`, on every start, also after `/clear`, `/compact` or a fork into a background job); Codex (`CODEX_THREAD_ID`), `agy` (`ANTIGRAVITY_CONVERSATION_ID`) and Claude (`CLAUDE_CODE_SESSION_ID`) export their id to the commands they run, so any `agstew` call from the agent passes it on (`UpdateTask.agent_session`); a custom agent names its variable with `session_id_env`. The daemon strips these variables from pane environments, so nested agents never inherit the parent's id. A Codex steward's thread id is also where the daemon pushes its wakeups (`codex queue`, see [coordination-and-agents.md](./coordination-and-agents.md)): a subscriber on the event bus runs the real `codex` binary on its own thread, time-boxed, so the daemon never blocks on it.
- **Starting**: a daemon that starts fresh (not `--resume` from a hand-off) never writes over its predecessor's `current/`: it moves it to `pending/` however that daemon ended (an older `pending/` that was never restored nor declined goes to `archive/<time>-superseded/`, and the daemon log says so), archives an unreadable one (`unreadable`) or one with screen history but no `snapshot.json` (`incomplete`), keeps one from a newer schema for that agstew, and removes only a snapshot without any WorkGroup (nothing to restore; logged). It then numbers new WorkGroups after the pending snapshot's, so a group created meanwhile (the TUI's `Esc`, `agstew group new`) never takes an id `agstew resume` needs; declining with no group open gives the numbers back. `ListRestorable` also returns `ended_by` and `origin` (how and when, in local time, e.g. "You stopped it with `agstew stop` at 2026-12-11 14:03 (not a crash)."), shown by the dialog and `agstew resume --list`; an agent started afresh is told whether the user stopped agstew or the computer restarted. `ListRestorable` describes `pending/` with the plan of each task; `RestoreSnapshot { group_ids, task_ids }` rebuilds the chosen groups (a task's Main always comes along; a dropped parent's children are re-parented to the nearest kept ancestor) with the same ids, card grid, pages/columns/splits/weights and pins, raises the id counters to at least the saved ones, and archives `pending/`. A group whose id is already in use is skipped. `DiscardRestorable` archives it.
- **Rebuilding a task** (`plan_task`): an agent task resumes its session (`AgentAdapter::build_resume_launch`, the guide injected as usual); without a resumable id it starts afresh with a prompt holding the title, summary, lost question and last 20 lines. A shell replays its scrollback (fed to the new `vt100` parser and history before the shell starts, then a separator) and starts in its last directory; an agent found in it is resumed in it; a whitelisted viewer is run again through the zsh proxy `.zshrc` (`AGSTEW_RESTORE_RUN`, one-shot `precmd`) or a bash `--rcfile`; any other command is put at the zsh prompt (`print -z`) or into bash's history, and printed by other shells. Restored tasks carry `TaskInfo.restored` (mode and detail, shown on the card) until they report or get input.

### Background Lifecycle and Log Commands
```bash
agstew start            # Start the daemon if needed, then open the TUI (--no-tui: daemon only)
agstew stop             # Stop the daemon (closing all sessions; restorable next start); waits for it to release daemon.lock
agstew stop --discard   # ... keeping nothing to restore (snapshot archived as <time>-discarded)
agstew stop --force     # A daemon that holds daemon.lock but whose socket is unreachable: checked, then SIGTERM
agstew daemon status    # running / running but unreachable (pid) / stopped
agstew restart          # stop + start: closes all sessions (offered back, never restored by itself), then opens the TUI (--no-tui: daemon only; --discard)
agstew reload           # Hot-reload onto this binary, KEEPING every session, then open the TUI (--no-tui: daemon only)
agstew resume           # After a reboot: restore what the previous daemon left (--list, --yes, -g, --task, --discard)
agstew logs --daemon    # View background daemon logs (~/.agstew/logs/daemon.log)
agstew logs --tui       # View TUI client logs (~/.agstew/logs/tui.log)
agstew logs --crash     # View crash backtrace logs (~/.agstew/logs/crash.log)
```

---

## 2. The Five Crates of the Cargo Workspace

| Crate | Layer | Responsibilities and dependency constraints |
|---|---|---|
| `agstew-proto` | Protocol contract | Defines `WorkGroupInfo`, `TaskInfo`, `CardGridLayout`, `SessionColumn` / `PaneSlot`, `MailboxMessage`, `ScreenSnapshot`, `AgentAdapterInfo`, `DaemonSettings`, and `RpcRequest` / `RpcResponse`. Depends only on `serde`; no system I/O. |
| `agstew-core` | Runtime engine | `engine.rs` (work group and task lifecycle, mailbox wake-ups), `agents/` (multi-vendor `AgentAdapter` plugins and registry), `layout.rs` (the single ordered card sequence, session columns, vertical splits, session pages and resize weights), `pty.rs` (`portable-pty` + `vt100`), `log_ring.rs` (plain-text log ring), `shims.rs` (per-pane `PATH` shim and `ZDOTDIR` proxy), `worktree.rs` (on-demand Git worktrees), `presets.rs` (default shell and launch-command resolution), `prefs.rs` (the user's local preference files `~/.agstew/preferences.md` and per-project ones, added to every guide), `logging.rs` (`~/.agstew/logs/` diagnostic and crash logs). |
| `agstew-server` | Transport service | Multi-connection local Unix Domain Socket server and async `UdsClient`, supporting regular request/response as well as long-lived `WatchEvents` event streams. |
| `agstew-tui` | Terminal UI | A `ratatui` + `crossterm` client providing multi-work-group tabs, the two-area dynamic layout (width-wrapped card flow + paged session columns), mouse drag-and-drop with drop previews, border-drag resizing, color themes, and keystroke passthrough to terminals. It must never bypass the protocol layer to hold private business state. |
| `agstew-cli` | Unified entry point | `clap`-based command-line entry, daemon auto-bootstrap, the `install` global installer, and millisecond-latency `shim` / `hook` entry points. |

---

## 3. Dual-Path PTY Output Pipeline

Every task, whether a CLI agent or a plain `zsh`/`bash` script, runs in its own native pseudo-terminal (`portable-pty`). A background reader thread consumes the byte stream from the PTY master and writes it to two in-memory paths simultaneously:

1. **VT100 screen grid path (for UI rendering)**
   - Fed into `vt100::Parser`, which tracks exact characters, 16-color / 256-color / TrueColor RGB, bold/italic/underline/reverse attributes, and cursor position.
   - When the TUI resizes the terminal or splits a column vertically, it automatically sends `ResizePty` to sync the underlying `TIOCSWINSZ`.
2. **ANSI-stripped plain-text log ring path (for lightweight agent inspection)**
   - The byte stream passes through a state-machine ANSI/CSI/OSC escape stripper that is UTF-8-safe across chunk boundaries (and correctly handles `\r` progress-bar overwrites and backspaces), then is stored line by line in a fixed-capacity ring buffer, `PlainTextLogRing` (500 lines by default).
   - `agstew logs <task-id> --tail N` reads clean plain text directly from it, avoiding heavyweight screen snapshots entirely.

---

## 4. On-Demand Git Worktree Isolation

- **Off by default**: newly created or spawned child tasks start directly in their WorkGroup's directory, which is the Main task's live working directory (a WorkGroup has no fixed path), with no extra branches or disk overhead.
- **Explicit opt-in**: when the Git Worktree checkbox is ticked in the TUI new-task panel (the name is prefilled from the title), or `agstew spawn --worktree <name>` is passed on the CLI, `worktree.rs` locates the repository root of the task's directory, runs `git worktree add -b agstew/<slug>` under `<repo>/.agstew/worktrees/<slug>` (an existing worktree of that name is reused, and an existing `agstew/<slug>` branch is checked out instead of created), and starts the child task's PTY in that isolated worktree.
- **Kept out of `git status`**: on creation, `/.agstew/` is appended to the repo-local `.git/info/exclude` (never committed; the tracked `.gitignore` is untouched).
- **`.worktreeinclude`**: if the repo root has this file (gitignore syntax, e.g. `.env`), matching untracked/ignored files are copied from the main checkout into the new worktree so agents have local config.
- **Cleanup on close**: closing a task in the TUI checks its worktree first. A clean worktree (no changed/untracked files and no commits since the branch was created) is removed together with its `agstew/<name>` branch automatically; one with work shows what it has and is kept unless you tick "also remove" (`r` / click); a worktree another open task still uses is always kept. On the CLI, `agstew kill <task-id> --cleanup-worktree` removes the worktree and its `agstew/` branch. Removal is limited to the managed `.agstew/worktrees/` prefix.

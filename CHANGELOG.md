# Changelog

English | [中文](./CHANGELOG_zh.md)

## Unreleased

- **The terminal is restored however the TUI ends**: `SIGHUP` (terminal closed, ssh session hung up), `SIGTERM`, `SIGINT` and `SIGQUIT` used to kill the TUI with mouse reporting still on, so moving the mouse at the shell prompt printed `35;22;2M35;23;3M…`. The TUI now turns off every mode it turned on (mouse reporting, alternate screen, keyboard flags, hidden cursor, raw mode) and then exits by the signal; a watchdog does it if the TUI is stuck waiting on the daemon. `SIGTSTP` restores the terminal before stopping and turns everything on again on `SIGCONT`. `SIGKILL` and a dropped ssh connection cannot be handled; [docs/tui-and-layout.md](./docs/tui-and-layout.md#terminal-modes-and-restoring-them) gives the manual fix (`reset`).

## 0.1.5

_2026-12-11_

- **Main delegates by default**: the steward guide (every agent) now tells Main to assess a task before it starts. Two or more independent pieces of work, or more than a few minutes of continuous work of its own, mean it spawns subtasks to run in parallel and keeps to splitting, combining and judging, telling you right away what it spawned; it does the work itself only when it takes just a few steps or each step strictly depends on the previous one.
- **Notifications can be turned off**: Settings → *Notifications*, `o` in the notification center (its key hint and a `🔔 On` / `🔕 Off` switch show the state), or `agstew notify off` / `on` / `status`. One switch for every group. While off, nothing raises a notification (done reports, failed exits, unanswered `blocked` questions), `agstew notify raise` fails with "not raised: the user turned notifications off" (Main's guide tells it to ask in chat instead), and the TUI shows no markers, only a muted `🔕` that still opens the center. Notifications already open are kept, hidden, and show again when turned back on; what happened while off is not raised later. `agstew notify list` starts with a `notifications: off` line.
- **Settings are kept across daemon restarts**: the daemon settings (theme, idle threshold, pin default, notifications) are saved in `~/.agstew/settings.json`, so they survive a daemon restart and upgrades, not only `agstew reload`.
- **Release scripts fail loudly**: `scripts/release-macos.sh` and `scripts/ci-local.sh` exit non-zero when any step fails (an aborted `stage` used to exit 0 on macOS's bash 3.2), retry GitHub API calls that drop the connection, and `stage` refuses a dist release title other than the bare version. `scripts/test-scripts.sh` (shellcheck, bash 3.2, a fake `gh`) checks them in CI and in `ci-local.sh`.

## 0.1.4

_2026-12-10_

- **Notification center** replaces the unseen-updates red dot. Notifications are explicit records in the daemon, raised only for what needs you: an *info* when a subtask's `done` report reaches Main or a task exits with a non-zero code before reporting done, a *decision* when a `blocked` question to Main stays unanswered for 10 minutes or when Main asks you with `agstew notify raise --kind decision`. Terminal output, idle/running changes, progress reports, normal exits, redraws and `agstew reload` no longer mark anything.
  - Group tabs show `●` for open infos and `!N` for N open decisions (a blocked task alone no longer shows `!N`), cards show the same marker, and a `🔔 N` bell left of `⎋` counts every group. Switching to a group no longer clears anything.
  - The center (`m`, `F3` or click `🔔`) lists open notifications by group, decisions first, with the full text of the selected one. `Enter` goes to the task, `Space` marks it handled, `a` marks every info handled, `Tab` shows the Handled page with who handled it and why, `u` reopens; mouse clicks and the wheel work too. An info counts as handled once you have selected it; a decision only when you say so.
  - Answering the question (`reply` / `send`), closing the task or closing the group settles notifications automatically, with a reason and a way back.
  - New `agstew notify list | raise | ack (resolve) | reopen` (`--json`), and Main's injected guide tells it when to raise a decision and to `ack` it with a reason.
  - Notifications survive `agstew reload`. The unseen state of 0.1.3 is not carried over (the list starts empty), and reloading back onto 0.1.3 keeps every session but drops the notifications.
- **Idle fallback event needs 10 seconds of output**: the `event=status status=idle` wake-up for a worker that went quiet without reporting now needs one running stretch with at least 10 seconds of continuous output, so a single byte, a short burst or a periodic ticker no longer wakes Main.
- **`agstew reload` no longer makes restored tasks look busy**: the repaint nudge sent to every restored terminal no longer counts as output, so a reload no longer marks every group and no longer sends Main a "went idle without reporting" event for each live task.
- The `＋ New Task` card's content is centred vertically, also on short terminals.
- **Local preferences (`agstew prefs`)**: free-form Markdown preferences kept on your machine under `~/.agstew/`, globally (`preferences.md`) and per project (the Git repository root; worktrees count as their main repository; never written into the repository). Every task agstew launches, Main and subtasks of every agent, gets the ones that apply in its guide, marked as the user's preferences that take precedence over a repository's default practices without granting permissions; 8 KiB per file at most, cut with a note. `agstew prefs show | path | edit | set | append | clear | list` manage them without a daemon, and Main's guide tells it to record a lasting preference with `agstew prefs append`. Reload, upgrade and rollback do not touch them.

## 0.1.3

- **Four-line task cards**: each card now shows its title, then the task's directory on a row of its own (with the `⎇` worktree tag), then the status with the agent (`▶ RUN · Claude Code`; a plain shell shows only its status), then the latest activity: the launch command, the last `agstew card --summary`, report, or line sent to the task. On short terminals the activity row is dropped first.
- **Status bar no longer runs into the key hint**: the group directory is shortened from the left (`…/parent/dir`, keeping the last directory) and always leaves a space before `Ctrl-b q Detach`; when that would leave the directory fewer than 12 columns, the hint gives way instead. Widths are measured in display columns, so Chinese and emoji paths line up too.
- **`agstew screenshot`**: captures the TUI as text, ANSI or SVG without a terminal (`--size`, `--group`, `--format`, `-o`), using the same renderer as `agstew tui` against the running daemon. Without input actions it is strictly read-only (it never marks a group as seen); with actions (`key:`, `type:`, `click:`, `resize:`, `wait:` …, or `--script`) it drives the TUI before the capture. See `agstew screenshot --help`.
- **README rewritten**: new Features, Concepts (daemon, WorkGroup, task, session, page) and Functionality chapters, with the CLI reference and the agents table folded in and screenshots next to what they show.
- **Release archives** now always ship the English `CHANGELOG.md` (some 0.1.2 archives carried `CHANGELOG_zh.md`), and the release notes are the English changelog section. Asset names, checksums and the installer are unchanged, so `agstew update` from 0.1.2 works as before.
- Maintainers: CI runs on Ubuntu and macOS separately, releases are started by hand (`gh workflow run release.yml`) and can optionally build the macOS archives on a maintainer's Mac (`scripts/release-macos.sh`, AGENTS.md §3); a flaky "Text file busy" test failure on Linux is fixed.

## 0.1.2

- **Agent names on task cards**: each card's second line now starts with the agent that runs the task (`Claude Code · …`, `Codex · …`, `Antigravity · …`, `OpenCode · …`, `Shell · …`; custom adapters show their id). On narrow cards the label is shortened or dropped so the title and summary keep their room.
- **Version in the TUI**: the top-left brand reads `agstew v0.1.2`, taken from the build. It falls back to plain `agstew` when the tab bar is too narrow, so group tabs are never pushed off.
- **Red dot for unseen updates**: the `✉N` counters on group tabs and cards are replaced by a red `●` on a background group's tab when something happened there since you last looked (a report or exit reaching its Main, or a task finishing a busy stretch). It clears when you switch to the group. The seen state lives in the daemon, so every attached TUI agrees and it survives `agstew reload`. `!N` (blocked) is unchanged.
- **`agstew update` and GitHub rate limits**: when the GitHub API is rate-limited or unreachable, the latest version is read from the release page instead. `GH_TOKEN` / `GITHUB_TOKEN` is used for the API (and only sent to `api.github.com`). When every lookup fails, the error tells rate limits (with the reset time), bad tokens and network problems apart and says what to do.

## 0.1.1

- First-launch auto setup: no `agstew install` needed after the shell installer.
- Cursor editing in text fields, report safety nets, `agstew update` / `agstew card`, layout sizing fixes.

## 0.1.0

- First release.

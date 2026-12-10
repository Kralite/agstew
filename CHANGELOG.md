# Changelog

English | [中文](./CHANGELOG_zh.md)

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

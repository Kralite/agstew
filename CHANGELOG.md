# Changelog

English | [中文](./CHANGELOG_zh.md)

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

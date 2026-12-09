# AGENTS.md — `agstew` Engineering Guide

`agstew` (Agent Steward) is a Rust multi-workgroup terminal multiplexer and cross-vendor CLI agent coordinator. `CLAUDE.md` is a symlink to this file.

## 1. Architecture invariants (must not be violated)

1. **Strict client/server state separation**: all PTY processes, VT100 screen grids, plain-text ring logs, the task tree, card order and the session split topology (including column width / pane height ratios), and event mailboxes live only in the daemon (`agstew-core` + `agstew-server`). `agstew-tui` is a stateless local UDS protocol client.
2. **Generic native PTY + pluggable agent adapters**: sessions are standard PTYs (any shell or CLI agent works). Vendor-specific behavior is added only through the `AgentAdapter` trait in `agstew-core/src/agents/` (or `~/.agstew/agents/*.json`). Never hard-code vendor enums in the protocol layer.
3. **Plain-text event mailbox (never pollute PTY input)**: subtask reports and exit events are written only to mailboxes and the event stream; never inject text into the steward PTY's `stdin`. The steward wakes via `agstew watch` (Claude `Monitor`) or `agstew wait --any` (`agy` Background Task, `WaitMsBeforeAsync: 500`). Only `agstew send` may explicitly write keystrokes to a target PTY.
4. **Lightweight plain-text progress checks**: prefer structured state and mailboxes (`agstew status` / `agstew inbox`); fall back to `agstew logs <id> --tail N` from the ANSI-stripped in-memory ring buffer. No screenshots or full-screen escape-sequence snapshots.
5. **Single-binary dynamic context injection, on-demand worktrees**: agent coordination prompts are compiled into the single binary and injected dynamically via the per-pane `PATH` shim and a conditional `SessionStart` hook (no external static skill files). Git worktrees are off by default and created only when entered in the UI or passed via `--worktree`.
   - **Keep the injected guides accurate.** The steward/worker guides agstew injects into agents (`render_guide` in `agstew-core/src/agents/*.rs`, `generic_coordination_guide`) are what agents act on verbatim. Whenever code or behavior changes, update them in the same change so every instruction stays correct and can be followed as written, including exact commands and tool calls.
6. **Keep CLI `--help` in sync**: any change to a subcommand, flag, environment-variable fallback (`$AGSTEW_*`) or default behavior must update the `--help` text and examples in `crates/agstew-cli`, so humans and agents can use `agstew [subcommand] --help` alone to call it correctly.
7. **Bilingual docs**: every user-facing doc exists in English (`<name>.md`) and Chinese (`<name>_zh.md`) with a language switcher under the H1 and same-language cross-links; update both together. `AGENTS.md` is English-only.

## 2. Workspace layout and verification

- `crates/agstew-proto`: pure data types and the UDS NDJSON RPC protocol (depends only on `serde`).
- `crates/agstew-core`: runtime core (`engine`, `agents`, `layout`, `pty`, `log_ring`, `shims`, `worktree`).
- `crates/agstew-server`: Unix domain socket daemon and `UdsClient`.
- `crates/agstew-tui`: `ratatui` two-zone workspace (card zone that wraps by width + session zone, 1 row by default, with vertical splits per column and draggable borders for resizing).
- `crates/agstew-cli`: the unified `agstew` binary (TUI launcher, daemon management, `install`, coordination CLI, `shim`/`hook`).

Every code change must pass:
```bash
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

**Every code change maintains the end-to-end tests too** (bug fix or feature alike): add e2e tests that cover the new behavior or reproduce the fixed bug, and adjust existing tests the change affects. Do not change code without its tests. How to write them: [docs/testing.md §6](./docs/testing.md#6-writing-a-new-e2e-test).

## 3. Detailed docs (read as needed)

- Architecture, crate boundaries, dual-path PTY output pipeline and worktrees: [docs/architecture.md](./docs/architecture.md)
- Event mailbox protocol, dynamic context injection, built-in agent adapters and extension guide: [docs/coordination-and-agents.md](./docs/coordination-and-agents.md)
- TUI two-zone layout, card wrapping, vertical splits, drag-to-resize and key/mouse reference: [docs/tui-and-layout.md](./docs/tui-and-layout.md)
- End-to-end test system (hermetic env, fake agents, cross-agent wakeup matrix, headless TUI): [docs/testing.md](./docs/testing.md)

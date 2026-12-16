# AGENTS.md — `agstew` Engineering Guide

`agstew` (Agent Steward) is a Rust multi-workgroup terminal multiplexer and cross-vendor CLI agent coordinator. `CLAUDE.md` is a symlink to this file.

## 1. Architecture invariants (must not be violated)

1. **Strict client/server state separation**: all PTY processes, VT100 screen grids, plain-text ring logs, the task tree, card order and the session split topology (including column width / pane height ratios), and event mailboxes live only in the daemon (`agstew-core` + `agstew-server`). `agstew-tui` is a stateless local UDS protocol client.
2. **Generic native PTY + pluggable agent adapters**: sessions are standard PTYs (any shell or CLI agent works). Vendor-specific behavior is added only through the `AgentAdapter` trait in `agstew-core/src/agents/` (or `~/.agstew/agents/*.json`). Never hard-code vendor enums in the protocol layer.
3. **Plain-text event mailbox (never pollute PTY input)**: subtask reports and exit events are written only to mailboxes and the event stream; never inject text into the steward PTY's `stdin`. The steward wakes via `agstew watch` (Claude `Monitor`) or `agstew wait --any` (`agy` Background Task, `WaitMsBeforeAsync: 500`), or, for a Codex steward, a one-line `[agstew event]` message the daemon pushes with `codex queue` (a new turn in its session, not PTY input). Only `agstew send` may explicitly write keystrokes to a target PTY.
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

## 3. CI, releases and local macOS runs

**Default: everything runs on GitHub, for everyone.** Pull requests and pushes to main run `CI` (Ubuntu, `ci.yml`) and `CI (macOS)` (`ci-macos.yml`); a release builds all four targets on GitHub. The maintainer may move the macOS half to their own Mac, **one PR or one release at a time, only when the user asks for it** (e.g. GitHub's macOS runners are queueing). Nothing is switched off globally.

**Before any push, merge or tag** the three commands of §2 pass locally (on a Mac they also cover macOS for `scripts/ci-local.sh`).

### Commit identity (every commit, every push)

- Commit with the repository-local identity (`git config --local user.name` / `user.email`, the maintainer's personal account); never edit `~/.gitconfig`.
- Before every push: `git log --format='%an <%ae> | %cn <%ce>' origin/main..HEAD` lists only that identity; no company name or email anywhere in commits, PR titles or bodies.
- Never force-push main or change the repository ruleset; `--force-with-lease` only on your own PR branch.
- If `git fetch/push` cannot reach github.com through the configured proxy, override it for that one command (`git -c http.https://github.com/.proxy=<proxy> push ...`), never in a config file.

### Local macOS checks for a PR (opt-in)

1. On a Mac, with the change committed (clean worktree): `scripts/ci-local.sh --no-post` (check, clippy `-D warnings`, test, `scripts/test-scripts.sh`; the result is recorded for the commit).
2. Push the branch (open the PR), then `scripts/ci-local.sh` again: it does not repeat the checks; it posts the commit status `macos (local)` (success, macOS and rustc versions, test count) on the head, labels the PR `macos-local`, and cancels + re-runs the PR's `CI (macOS)` run, which now skips (grey, not a failure).
3. Every new push: repeat 1-2 (the label skips GitHub's macOS run; the status shows which commit the Mac checked). In the PR description write "macOS checked locally (`scripts/ci-local.sh`) on <sha>".
4. Merge (merge commit) only with an up-to-date branch: the push to main then skips GitHub's macOS run too (its gate sees the merged head's `macos (local)` status and the same tree, and posts the status on the merge commit). Otherwise main's macOS run happens as usual. To return a PR to GitHub's macOS runners, remove the label and re-run `CI (macOS)`.

### Build versions

`crates/agstew-cli/build.rs` sets the version every build reports (`agstew --version`, the TUI's top bar, saved snapshots; `agstew_proto::build_version()`), never `Cargo.toml`:
- exactly on a release tag `vX.Y.Z`, without git, outside a checkout (source tarball) or in a shallow clone without tags: the `Cargo.toml` version, plain `X.Y.Z` (so every release build, `release-build.yml` and `release-macos.sh stage` alike, reports the tag's version, which `release-macos.sh verify` checks);
- any other commit: `<next>-dev.<commits since the tag>+g<short sha>[.dirty]` from `git describe --tags --match 'v[0-9]*' --exclude '*-*'`, e.g. `v0.1.5-12-g32d6278` → `0.1.6-dev.12+g32d6278`; `<next>` is the tag's patch + 1 (or the `Cargo.toml` version when higher), `.dirty` when tracked files differ from the commit;
- `AGSTEW_BUILD_VERSION=<v>` in the build environment overrides both.
`agstew update` compares versions as SemVer (`0.1.5 < 0.1.6-dev.N < 0.1.6`; `+…` ignored) and says when it runs on a development build.

### Releases

Bump PR first: `Cargo.toml` version, `Cargo.lock`, a `## <version>` section in `CHANGELOG.md` and `CHANGELOG_zh.md` (the release notes are the English section; the heading is exactly `## X.Y.Z`, with no date, because dist uses the heading's text as the release title and `release-macos.sh stage` refuses any other title), merged with CI green. Then an annotated tag on the merge commit: `git tag -a vX.Y.Z -m "agstew vX.Y.Z" <sha> && git push origin vX.Y.Z`. Pushing the tag starts nothing: choose one path, once, when starting it.

- **Default, on GitHub** (anyone with write access, no Mac needed): `gh workflow run release.yml --ref vX.Y.Z -f tag=vX.Y.Z` (`macos` defaults to `github`). It refuses a tag that already has a release or draft, builds all four targets and publishes (Latest). Then, as a required step once the run is green, check the published release: `scripts/release-macos.sh verify vX.Y.Z` on a Mac (without a Mac at hand, at least `gh release view vX.Y.Z` lists all 13 assets, and the full verify follows on a Mac). Fix a failed check before announcing the release.
- **macOS from this Mac** (only when the user asks): `scripts/release-macos.sh stage vX.Y.Z` builds both macOS archives (after `scripts/ci-local.sh` on the tag), creates the draft (title from dist, notes from `CHANGELOG.md`), stages the archives on it and starts `release.yml` with `macos=local`; GitHub then builds Linux, the installer, `sha256.sum`, `dist-manifest.json` and the source tarball for all four targets into the draft. When that run is green: `scripts/release-macos.sh publish vX.Y.Z` verifies the draft and publishes it. The release is never public before the macOS archives are in it.

Watch the Release run in the background (Monitor / `run_in_background`), covering success and failure; never block on it. GitHub's macOS runners can sit in the queue for 15 minutes and get cancelled: `gh run rerun <id> --failed` (nothing is published until every build succeeded).

Verification checklist (`scripts/release-macos.sh verify <tag>` runs all of it, for either path, draft or published): the 13 assets (four `agstew-cli-<target>.tar.xz` + `.sha256`, `agstew-cli-installer.sh`, `sha256.sum`, `source.tar.gz` + `.sha256`, `dist-manifest.json`); every `.sha256`, `sha256.sum`, the installer and `dist-manifest.json` agree on every archive's checksum; each archive holds exactly `agstew`, `LICENSE`, `README.md`, `CHANGELOG.md`; both macOS binaries report the version (x86_64 under Rosetta); Linux binaries are ELF for their architecture needing glibc <= 2.35; the installer installs into an isolated HOME; the previous release's binary upgrades itself with `agstew update`. Never run these against `~/.local/bin/agstew` or the user's daemon: isolated `HOME` / `AGSTEW_SOCKET` only (the script does this).

Failure and cleanup:
- `stage` failed or the `macos=local` run failed before publishing: `scripts/release-macos.sh discard vX.Y.Z` deletes the draft (it refuses a published release), then start again (either path).
- A default-path run failed: fix, then `gh run rerun <id> --failed` or a new `gh workflow run`; the guard refuses if a release or draft already exists.
- Deleting or moving a pushed tag, editing or deleting a published release: ask first (`agstew report --status blocked`). Rehearsals use a pre-release version (`X.Y.Z-rehearsal.N`, never Latest) and you delete only the releases and tags you created for them.

Tools for the local paths: `rustup target add aarch64-apple-darwin x86_64-apple-darwin`; dist at the version in `dist-workspace.toml` (`curl --proto '=https' --tlsv1.2 -LsSf https://github.com/axodotdev/cargo-dist/releases/download/v0.34.0/cargo-dist-installer.sh | sh`); Rosetta for the x86_64 check (`softwareupdate --install-rosetta`); `gh` logged in with write access; python3, xz.

`release.yml` is generated by `dist generate` from `dist-workspace.toml` with four hand edits marked `agstew hand edit` and numbered `1/4`..`4/4` (the `macos` input, the custom job's path, the host job's Cleanup step that puts the host's own `dist-manifest.json` and any asset the artifact re-download missed into `artifacts/`, the release-creating step); after regenerating, re-apply them (`scripts/ci-local.sh` refuses to pass without them, `scripts/test-scripts.sh` checks their count and numbering and runs the Cleanup step; a new hand edit updates the count in `ci-local.sh` and here). The builds are in `release-build.yml` (dist custom job). `scripts/test-scripts.sh` checks these scripts, so that any failure in them exits non-zero (shellcheck, `/bin/bash` 3.2, fake `gh`); CI and `scripts/ci-local.sh` run it, and it has to pass after any change to them.

## 4. Detailed docs (read as needed)

- Architecture, crate boundaries, dual-path PTY output pipeline and worktrees: [docs/architecture.md](./docs/architecture.md)
- Event mailbox protocol, dynamic context injection, built-in agent adapters and extension guide: [docs/coordination-and-agents.md](./docs/coordination-and-agents.md)
- TUI two-zone layout, card wrapping, vertical splits, drag-to-resize and key/mouse reference: [docs/tui-and-layout.md](./docs/tui-and-layout.md)
- End-to-end test system (hermetic env, fake agents, cross-agent wakeup matrix, headless TUI): [docs/testing.md](./docs/testing.md)

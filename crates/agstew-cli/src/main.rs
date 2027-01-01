mod plugin_cmd;
mod prefs_cmd;

use agstew_core::{
    agents::AgentRegistry,
    logging::{
        install_panic_hook, log_file_path, open_daemon_stderr_file, read_log_tail, LogFileKind,
    },
    shims::{
        build_shimmed_execution, session_start_hook_json, dynamic_context_from_env,
        ensure_shim_dir, ensure_zdotdir_proxy, resolve_real_binary,
    },
};
use agstew_proto::{
    CardMoveTarget, CreateGroupParams, ReplyTaskParams, ReportTaskParams, RpcRequest, RpcResponse,
    SessionMoveTarget, SpawnTaskParams, TaskStatus, UpdateTaskParams, WaitEventsParams,
    Notification, NotificationHandler, NotificationKind,
    ENV_GROUP_ID, ENV_TASK_ID,
};
use agstew_server::{default_socket_path, run_uds_daemon_with_resume, UdsClient, WATCH_INTERRUPTED};
use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const ROOT_AFTER_HELP: &str = "\
Quick Start:
  agstew                                  Launch/attach dual-zone TUI (auto-starts background daemon)
  agstew install                          Install to ~/.local/bin/agstew & register silent agy hook
  agstew agents                           List built-in (claude/agy/codex/opencode) & custom adapters
  agstew start                            Start the daemon (if needed) and open the TUI
  agstew stop                             Stop the daemon, closing all sessions (restorable next start)
  agstew stop --discard                   ... and keep nothing to restore (archived, not offered)
  agstew restart                          stop + start (closes all sessions), reopen TUI
  agstew reload                           Hot-reload the daemon onto this binary, KEEPING sessions (after updating)
  agstew resume                           Restore the WorkGroups and tasks of the previous daemon (reboot, crash, stop)

Steward / Worker Coordination & Diagnostics:
  agstew spawn -t \"Auth API\" --agent agy --prompt \"Implement JWT\" --worktree feat-auth
  agstew watch                            Stream single-line events (for Claude Code `Monitor`)
  agstew wait --any                       Exit 0 on next event (for `agy` Background Task wakeup)
  agstew report -s done \"Tests passed\"    Report progress/blocker from subtask to parent mailbox
  agstew logs t2 --tail 30                Read ANSI-stripped plain-text terminal tail
  agstew logs --crash                     Inspect crash backtraces (~/.agstew/logs/crash.log)
  agstew logs --daemon                    Inspect background daemon log (~/.agstew/logs/daemon.log)
  agstew screenshot -f svg -o shot.svg    Capture what the TUI shows, headless and read-only

Plugins (optional, ~/.agstew/plugins/<name>/plugin.toml; see `agstew plugin --help`):
  agstew plugin install <dir> --enable    Install a local plugin directory and enable it
  agstew plugin list                      Installed plugins, what they declare, why one is not loaded
  agstew <command> ...                    A command an enabled plugin adds (`[[command]]`)

Task IDs:
  Group-scoped: every WorkGroup numbers tasks from t1, full id is <group>.t<n> (e.g. g2.t3).
  Short ids (t3) are accepted everywhere and expanded with the command's group,
  then $AGSTEW_GROUP_ID, then a unique match; ambiguous short ids are rejected.

First-run Setup:
  No setup command is needed after the shell installer. On first launch agstew registers the agy
  SessionStart hook in ~/.gemini/config/hooks.json when ~/.gemini exists.
  Set AGSTEW_NO_AUTO_SETUP=1 to disable that (then run `agstew install` yourself if you want it).
  agy's terminal sandbox blocks the daemon socket, so agy runs every `agstew` command outside it
  (BypassSandbox: true) and asks you to approve each one. Run `agstew install` once to add the
  `command(agstew)` allow rule to ~/.gemini/antigravity-cli/settings.json and stop the prompts
  (first launch never writes that file).

Codex Steward Wakeup:
  A Codex steward is woken on its subtask events by a one-line `[agstew event] ...` message the
  daemon pushes with `codex queue --thread <id> --message <text>` (real codex binary, no `-c`
  overrides), when the installed codex has `queue` (checked with `codex queue --help`) and the
  steward has run an agstew command (so its thread id is known). One push until it reads its
  inbox. Otherwise its guide keeps `agstew wait --any`. Start the daemon with
  AGSTEW_CODEX_QUEUE_WAKE=0 to turn the push (and its guide text) off.

Daemon Socket:
  One daemon per socket directory: it holds <socket dir>/daemon.lock (pid, version, start time)
  as long as it runs, also across `agstew reload`. Commands that need the daemon start it when
  its socket is missing or nobody listens on it and no daemon holds the lock (a leftover file
  is replaced). Nothing is started, and the socket is left alone, when:
    - the socket exists but may not be reached (permission denied, e.g. a sandbox around the
      calling agent): the command fails with an error;
    - a daemon holds the lock: the command waits for it (up to 15s), else fails naming its pid;
    - the command runs in an agstew pane ($AGSTEW_TASK_ID set) and $AGSTEW_SOCKET is this
      socket: that pane's daemon must be running, so failing to reach it is an error (often a
      sandbox), never a reason to start another.
  `agstew daemon status` says running / running but unreachable (pid) / stopped; `agstew stop`
  waits for the lock to be released, and `agstew stop --force` stops a daemon that holds the
  lock but cannot be reached. A daemon started this way runs in its own session (setsid),
  without the calling pane's AGSTEW_* variables, agent session ids or CODEX_SANDBOX*.
  Settings: only the daemon on ~/.agstew/agstew.sock keeps ~/.agstew/settings.json; a daemon
  on another socket keeps settings.json next to its socket.

Session Environment (auto-injected into every agstew PTY):
  AGSTEW_SOCKET, AGSTEW_GROUP_ID, AGSTEW_TASK_ID (e.g. g1.t2), AGSTEW_PARENT_ID, AGSTEW_ROLE";

#[derive(Parser, Debug)]
#[command(
    name = "agstew",
    version = BUILD_VERSION,
    about = "agstew (Agent Steward) — Multi-WorkGroup CLI Agent Orchestrator & Native PTY Workspace",
    after_help = ROOT_AFTER_HELP
)]
struct Cli {
    /// Custom Unix Domain Socket path (defaults to $AGSTEW_SOCKET or ~/.agstew/agstew.sock)
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ShotFormat {
    /// Plain text, one line per terminal row
    Text,
    /// Text with SGR colour escapes (view with `cat` / `less -R`)
    Ansi,
    /// A standalone SVG image
    Svg,
}

const SHOW_AFTER_HELP: &str = "\
Panes cannot display images themselves (their output goes through a virtual screen), so the
TUI draws the picture on the outer terminal: a centered overlay (about 80% of the screen) titled
with the file name, the image scaled to fit. In it: the mouse wheel (two-finger scroll) or + / -
zoom around the pointer (up to 1600%, 0 fits again), a drag or the arrow keys pan, and the
buttons (or b) put the picture over a transparent / white / black background. Esc, q, the close
button or a click outside the overlay closes it. A click on a picture a plugin draws in a pane
opens the same overlay.

Run it in any pane (or any shell that reaches the daemon through $AGSTEW_SOCKET): every attached
TUI opens the preview. It never starts a daemon: without one it says so, and a daemon it may not
reach (a sandbox around the caller) fails with `cannot reach the agstew daemon socket`. PNG and JPEG are decoded by agstew itself; any other format needs an
enabled plugin with a `transform` for it (the inline-image plugin renders .svg .svgz .gif .webp
to PNG, SVG with the system fonts, CJK included); without one the file is refused.

Graphics protocol: detected by the TUI when it starts with plugins enabled (else when the first
image is shown), with one query to the terminal (kitty graphics, XTVERSION, sixel in DA1, cell
size; up to 2 s): iTerm2 for TERM_PROGRAM=WezTerm / iTerm.app (and other terminals known to speak
it), else iTerm2 when the terminal's XTVERSION reply names one of them (WezTerm reached over SSH,
which does not forward TERM_PROGRAM), else kitty or sixel when the terminal answers for it;
unicode half blocks when nothing answers. The TUI log (~/.agstew/logs/tui.log) says which rule
chose it. The cell size in pixels comes from the terminal (CSI 16 t), else the window's pixel
size, else 16x32. In the TUI's environment, AGSTEW_IMAGE_PROTOCOL=kitty|iterm2|sixel|halfblocks
forces a protocol (it wins over detection) and AGSTEW_IMAGE_CELL_PX=<W>x<H> (e.g. 17x34) a cell
size. When text scrolls under an iTerm2 / sixel picture, WezTerm (by TERM_PROGRAM or its XTVERSION
name) is asked to scroll that pane's rectangle itself, so the picture moves with the text and is not
sent again; elsewhere a moving picture is hidden and sent again once it is still.
AGSTEW_IMAGE_SCROLL=1|0 turns that on or off for any terminal; the TUI log says which applies.

Examples:
  agstew show diagram.svg
  agstew show ~/Pictures/screenshot.png";

const SCREENSHOT_AFTER_HELP: &str = "\
Renders one frame with the real TUI renderer (the same code as `agstew tui`) attached headlessly
to the running daemon. Never starts a daemon. It is for checking what the TUI shows (smoke
tests, docs, bug reports); to follow a task's progress use `agstew status` / `inbox` /
`logs <id> --tail N`, which are cheaper and structured.

Read-only by default: without ACTIONs (and --script) nothing that changes daemon state is ever
sent: no input, no layout / focus / pin change, no PTY resize (panes are drawn at the size the
user's TUI gave them), no WorkGroup creation, no mailbox read state, and showing a notification
never marks it handled (not even in the notification center). Focus, selection and the
shown WorkGroup are local to this capture. `resize:` and `wait:` actions keep it read-only.

With input actions (key, type, click, rclick, drag, scroll-*) the capture DRIVES the TUI: they act
exactly like a user at a TUI, for real: keys typed in a focused pane reach that program, clicks
can pin / move / close sessions, Enter in a dialog spawns tasks. Use an isolated daemon
(--socket / $AGSTEW_SOCKET) for anything you do not want to happen. Even then this command adds
no implicit side effects of its own (still no PTY resize, no WorkGroup creation, no notification
handled by being shown; Space / `a` / `u` in the notification center do act).

ACTIONS (one per argument, or per line of --script):
  key:C-b c            key presses, space separated: C- Ctrl, M-/A- Alt, S- Shift, D- Super/Cmd;
                       names Enter Esc Tab BackTab Backspace Delete Insert Up Down Left Right
                       Home End PgUp PgDn Space F1..F12, or one character (upper case = Shift)
  type:TEXT            type TEXT, one key press per character
  click:X,Y            left click a cell (0-based column,row) ...
  click:@TEXT          ... or the first cell of TEXT on screen
  rclick:X,Y|@TEXT     right click (context menus)
  drag:FROM->TO        left-button drag, each end X,Y or @TEXT
  scroll-up:X,Y|@TEXT  mouse wheel (also scroll-down:)
  resize:WxH           resize the virtual terminal
  wait:TEXT            re-render until TEXT is on screen (fails after --timeout)
  wait-gone:TEXT       re-render until TEXT is gone
There is no fixed sleep: wait for what you expect to see instead. Quote actions with shell
glob or space characters (zsh expands an unquoted `key:?`).
On failure the command exits 1 and prints the last frame to stderr.

Examples:
  agstew screenshot                                 # current view of the first group, as text
  agstew screenshot -g g2 --size 120x36 -f svg -o g2.svg
  agstew screenshot -f ansi | less -R
  agstew screenshot 'key:?' 'wait:Switch WorkGroup'   # the Shortcuts dialog (drives the TUI)
  agstew screenshot 'rclick:@t2 ·' wait:Rename -f svg -o menu.svg   # a card's context menu
  agstew --socket /tmp/t/agstew.sock screenshot --script steps.txt";

#[derive(Subcommand, Debug)]
enum Commands {
    /// Launch or attach the dual-zone interactive TUI workspace (default when no subcommand is given)
    #[command(after_help = "TUI Keys:\n  Tab/1-9:switch group | hjkl:select card | ,/.:scroll card rows | Enter/i:type into terminal (Ctrl-\\ or Ctrl-g exits)\n  [/]:session page | w:page layout | {/}:cycle pane | PgUp/PgDn/End:scrollback | ?:shortcuts | S:settings\n  m or F3:notifications (Enter go to task, Space handled, a all infos handled, Tab Open/Handled, u reopen, o on/off)\n\nCtrl-b prefix (press Ctrl-b, then the key; also works while typing into a terminal):\n  c:new task | x:close | r:rename | p:pin/unpin | s/u:split/unsplit | </>:move column\n  H/L:move card one slot | K/J:move card one row | g/G:new/rename group | q or d:detach\n\nMouse: click a card to preview/focus it, drag cards/title bars to rearrange, drag borders to resize.")]
    Tui {
        /// Directory the first WorkGroup's Main starts in when no WorkGroup exists yet (defaults to current working directory)
        #[arg(long)]
        dir: Option<PathBuf>,
    },

    /// Start the background daemon (if not running), then open the TUI
    #[command(after_help = "start / stop / restart are the daemon lifecycle trio:\n  start    start the daemon (no-op if running) and open the TUI\n  stop     stop the daemon, closing every session\n  restart  stop + start (closes every session) and open the TUI\nTo upgrade without losing sessions use `agstew reload`.\n\nThe TUI opens only when stdin and stdout are terminals; in scripts, or with --no-tui, the command just reports the daemon (and says so when the previous daemon's session can be restored: `agstew resume`; it never restores by itself). The TUI asks first.\n\nWhat the previous daemon had is offered however it ended (a reboot, a crash, `agstew stop` / `restart`), labelled with how and when; `agstew stop --discard` / `restart --discard` keep nothing to offer.")]
    Start {
        /// Only start the daemon; don't open the TUI afterwards
        #[arg(long)]
        no_tui: bool,
    },

    /// Stop the background daemon, CLOSING every session (groups, panes, mailboxes)
    #[command(after_help = STOP_AFTER_HELP)]
    Stop {
        /// Keep nothing to restore: archive the final snapshot (~/.agstew/state/archive/<time>-discarded)
        #[arg(long)]
        discard: bool,
        /// The daemon holds its daemon.lock but its socket cannot be reached: SIGTERM the pid the lock file names (checked first)
        #[arg(long)]
        force: bool,
    },

    /// Restart the daemon: stop it (CLOSING all sessions), start a fresh one, open the TUI
    #[command(after_help = "start / stop / restart are the daemon lifecycle trio; restart = stop + start, so every session is closed.\nTo upgrade agstew WITHOUT losing sessions, use `agstew reload`.\n\nLike after `agstew stop`, the closed WorkGroups are offered for restore, never restored by themselves: the TUI asks first (the dialog says they were closed by `agstew restart` at <time>); in scripts `agstew resume --yes` restores them. With --discard nothing is kept to offer (archived as <time>-discarded).\n\nThe TUI opens only when stdin and stdout are terminals; in scripts, or with --no-tui, it just prints the result.\n\nExamples:\n  agstew restart                 # fresh daemon; the TUI offers the closed WorkGroups back\n  agstew restart --no-tui && agstew resume --yes\n  agstew restart --discard       # fresh daemon, nothing offered")]
    Restart {
        /// Only restart the daemon; don't open the TUI afterwards
        #[arg(long)]
        no_tui: bool,
        /// Keep nothing to restore (archive the final snapshot as <time>-discarded)
        #[arg(long)]
        discard: bool,
    },

    /// Hot-reload the daemon onto this agstew binary, KEEPING all sessions, then open the TUI
    #[command(after_help = "The running daemon re-executes itself as this (e.g. freshly installed) agstew binary in the same process: every pane process, screen, layout, mailbox and setting survives, and `agstew watch` / `wait` clients reconnect on their own. Use it after updating agstew.\n\nThe daemon keeps its <socket dir>/daemon.lock and, when the new binary takes it over, its listening socket across the exec: commands run meanwhile wait for it and never start a second daemon.\n\nThe TUI opens only when stdin and stdout are terminals; in scripts, or with --no-tui, it just prints the result.")]
    Reload {
        /// Only reload the daemon; don't open the TUI afterwards
        #[arg(long)]
        no_tui: bool,
    },

    /// Restore the WorkGroups and tasks the previous daemon had (after a reboot, a crash, `agstew stop`)
    #[command(after_help = RESUME_AFTER_HELP)]
    Resume {
        /// Only list what can be restored (WorkGroups, their tasks, and what each one would do)
        #[arg(long)]
        list: bool,
        /// Output machine-readable JSON (with --list; `null` when there is nothing to restore)
        #[arg(long)]
        json: bool,
        /// Restore without asking
        #[arg(long, short = 'y')]
        yes: bool,
        /// Restore only this WorkGroup (repeatable; e.g. -g g2)
        #[arg(long = "group", short = 'g')]
        groups: Vec<String>,
        /// Restore only this task, with its WorkGroup's Main (repeatable; e.g. --task g1.t3 or t3)
        #[arg(long = "task")]
        tasks: Vec<String>,
        /// Archive the saved session under ~/.agstew/state/archive/ without restoring it
        #[arg(long, conflicts_with_all = ["list", "yes", "groups", "tasks"])]
        discard: bool,
    },

    /// Manage the background persistence daemon (internal/advanced: start, stop, restart, status)
    #[command(hide = true)]
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },

    /// Manage WorkGroup tabs (list, new, rename, close)
    Group {
        #[command(subcommand)]
        action: GroupAction,
    },

    /// Your local preferences for agents (global and per project), added to every new task's guide
    #[command(after_help = prefs_cmd::PREFS_AFTER_HELP)]
    Prefs {
        #[command(subcommand)]
        action: prefs_cmd::PrefsAction,
    },

    /// User notifications: list, raise (info / decision), mark handled, reopen, turn on / off
    #[command(after_help = NOTIFY_AFTER_HELP)]
    Notify {
        #[command(subcommand)]
        action: NotifyAction,
    },

    /// Spawn a new subtask (Worker) inside a WorkGroup
    #[command(after_help = "Examples:\n  agstew spawn -t \"Run Tests\" -- cargo test\n  agstew spawn -t \"Refactor\" --agent claude --model sonnet --effort medium --prompt \"Clean up RPC layer\" --worktree feat-rpc --pin\n  agstew spawn -t \"Audit\" --prompt \"Audit the RPC layer\"   # runs the parent's agent\n  agstew spawn -t \"Shell\"                                 # interactive shell\n\nWhich process runs:\n  -- <cmd>                  the command, as given (no --prompt/--model/--effort allowed)\n  --agent <id> [--prompt]   that agent (an explicit --agent always wins)\n  --prompt, no --agent      the parent task's running agent (--parent, else $AGSTEW_TASK_ID, else the group's steward)\n  nothing                   an interactive shell ($SHELL), as does --agent shell\nA non-empty --prompt (or --model/--effort) is never dropped: with --agent shell|sh|bash|zsh, with `-- <cmd>`, or with no --agent while the parent runs a plain shell, spawn fails and creates no task. An empty or blank value counts as omitted.\nModel & effort mapping:\n  claude / agy: --model <model>, --effort <level>\n  codex:        -m <model>, -c model_reasoning_effort=\"<level>\" (or --effort if supported)\n  opencode:     --model <provider/model> (interactive TUI has no effort flag unless advertised in --help)\n  custom:       optional `model_flag` / `effort_flag` in ~/.agstew/agents/<id>.json\nOutput: `spawned task=<id> group=<id> title=\"...\" worktree=<name|-> agent=<id|shell> cwd=<dir>` (agent = the agent that actually runs).")]
    Spawn {
        /// Human-readable title displayed on the task card
        #[arg(long, short = 't')]
        title: String,

        /// Initial execution summary on the card
        #[arg(long)]
        summary: Option<String>,

        /// Target WorkGroup ID (defaults to $AGSTEW_GROUP_ID, then the --parent task's group, then the first group)
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Parent task ID receiving reports (defaults to $AGSTEW_TASK_ID or group's steward)
        #[arg(long)]
        parent: Option<String>,

        /// Agent adapter ID (shell | claude | agy | codex | opencode, or custom ~/.agstew/agents/<id>.json).
        /// Defaults to the parent task's running agent when --prompt is given, else a plain shell
        #[arg(long)]
        agent: Option<String>,

        /// Initial task prompt for the agent (needs an agent: refused with --agent shell, with
        /// `-- <cmd>`, or without --agent when the parent runs a plain shell)
        #[arg(long)]
        prompt: Option<String>,

        /// Model to pass to the spawned agent (e.g. `sonnet`, `opus`, `gpt-6.3-astra`, `provider/model`).
        /// Passed verbatim to the agent's model flag; omit to keep the agent's default
        #[arg(long)]
        model: Option<String>,

        /// Reasoning effort / thinking level for the spawned agent (e.g. `low`, `medium`, `high`).
        /// Mapped per agent (discovered dynamically from `<agent> --help`); omit to keep default
        #[arg(long)]
        effort: Option<String>,

        /// Working directory override (defaults to the WorkGroup's directory, i.e. Main's live working directory)
        #[arg(long)]
        cwd: Option<String>,

        /// Create or attach an isolated Git Worktree under <repo>/.agstew/worktrees/<name> on branch `agstew/<name>` (off by default)
        #[arg(long)]
        worktree: Option<String>,

        /// Pin the spawned session to the lower session track. Default: subtasks spawned from inside
        /// an agstew task ($AGSTEW_TASK_ID set, e.g. by an agent) stay unpinned; tasks you spawn from
        /// an outside terminal follow the "Pin New Tasks by Default" setting (on unless changed)
        #[arg(long, conflicts_with = "no_pin")]
        pin: bool,

        /// Don't pin the spawned session (it can be previewed by clicking its card)
        #[arg(long)]
        no_pin: bool,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,

        /// Explicit command and arguments to run in the native PTY (e.g. `-- cargo test`)
        #[arg(last = true)]
        command: Vec<String>,
    },

    /// Update a task card's title, status, or current execution summary (formerly `agstew update`)
    #[command(after_help = "Examples:\n  agstew card --status running --summary \"Refactoring the RPC layer\"\n  agstew card --task g1.t3 --title \"API refactor\"\n\n`agstew update --title/--status/--summary/--task …` still works (it is forwarded here with a note on stderr), but `agstew update` without those flags upgrades agstew itself.")]
    Card {
        /// Target task ID (defaults to $AGSTEW_TASK_ID)
        #[arg(long)]
        task: Option<String>,

        /// New task title displayed on the card
        #[arg(long)]
        title: Option<String>,

        /// New status (running | idle | blocked | done | exited)
        #[arg(long)]
        status: Option<String>,

        /// Current execution summary text displayed on the card
        #[arg(long)]
        summary: Option<String>,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Upgrade agstew to the latest release and hot-reload the running daemon (sessions kept)
    #[command(after_help = "Downloads the latest GitHub release for this platform, verifies its SHA-256 checksum and \
`--version`, then atomically replaces this agstew binary (the current install is untouched if any \
step fails) and hot-reloads a running daemon onto it, like `agstew reload`.\n\n\
Examples:\n  agstew update            # upgrade if a newer release exists\n  agstew update --check    # only report current → latest\n\n\
Task cards moved to `agstew card`; `agstew update --title/--status/--summary/--task …` is still forwarded there.\n\
Homebrew installs are left to `brew upgrade`.\n\
\nFinding the latest release: the GitHub REST API first; if that fails (rate limit, network, …) the \
https://github.com/Kralite/agstew/releases/latest page, whose redirect to `/releases/tag/<tag>` \
names the tag. The anonymous API allows 60 requests/hour per IP; set GH_TOKEN or GITHUB_TOKEN to \
use your own quota (sent only to api.github.com, never shown). If both fail, the error says whether \
it was a rate limit (with its reset time) or a network problem; a proxy (HTTPS_PROXY) also helps.\n\n\
Environment:\n  GH_TOKEN / GITHUB_TOKEN   GitHub token for the API request (GH_TOKEN wins)\n  \
AGSTEW_UPDATE_API         latest-release JSON URL (an override disables the release-page fallback \
unless AGSTEW_UPDATE_LATEST_URL is set)\n  \
AGSTEW_UPDATE_LATEST_URL  release page redirecting to `…/releases/tag/<tag>` (fallback)\n  \
AGSTEW_UPDATE_DOWNLOAD    asset base URL, `<base>/<tag>/<asset>`\n  \
AGSTEW_UPDATE_CURRENT     (testing) compare as if this were the running version\n\n\
Versions compare as SemVer: a local development build (`0.1.6-dev.12+g32d6278`, see \
`agstew --version`) is older than the release `0.1.6` and newer than `0.1.5`; build metadata \
(`+g<sha>`) is ignored. On a development build the messages say so."
    )]
    Update {
        /// Only check whether a newer release exists; change nothing
        #[arg(long)]
        check: bool,

        /// Don't hot-reload the running daemon onto the new binary afterwards
        #[arg(long)]
        no_reload: bool,
    },

    /// Report subtask progress, completion, or a blocking question to the parent/steward mailbox
    #[command(after_help = "Examples:\n  agstew report -s done \"Implemented JWT middleware and unit tests\"\n  agstew report -s blocked \"Should we use SQLite or Postgres?\" && agstew wait")]
    Report {
        /// Sender task ID (defaults to $AGSTEW_TASK_ID)
        #[arg(long)]
        task: Option<String>,

        /// Explicit recipient task ID (defaults to the task's parent, normally $AGSTEW_PARENT_ID; if that parent was closed or has exited, the nearest live ancestor, ultimately the group steward)
        #[arg(long)]
        to: Option<String>,

        /// Optional updated status (working | idle | blocked | done)
        #[arg(long, short = 's')]
        status: Option<String>,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,

        /// Plain-text report message delivered to the recipient's Event Mailbox
        message: String,
    },

    /// Stream real-time single-line plain-text mailbox events (auto-exits 0 when watched subtasks close/exit so Claude `Monitor` terminates in lockstep)
    #[command(after_help = "Lifecycle:\n  By default, `agstew watch` exits 0 automatically once all watched subtasks in the WorkGroup close or exit (preventing 30-minute orphan `Monitor` processes). Pass `--persistent` to keep streaming indefinitely.\n\nEvents:\n  One line per event: reports (`status=working|blocked|done`), replies, `event=exited`, and `event=status status=idle` when a subtask that produced output continuously for at least 10 s goes quiet WITHOUT reporting (once per busy period; a byte of output, a short burst or a periodic tick does not count; check `agstew logs <id> --tail 80`).")]
    Watch {
        /// Filter by WorkGroup ID (defaults to $AGSTEW_GROUP_ID if set)
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Filter events addressed to a specific task ID (defaults to $AGSTEW_TASK_ID if set)
        #[arg(long)]
        task: Option<String>,

        /// Only watch events from a specific subtask ID (auto-exits 0 as soon as that subtask closes or exits)
        #[arg(long)]
        from: Option<String>,

        /// Keep watching indefinitely even after all current subtasks close or exit
        #[arg(long)]
        persistent: bool,

        /// Output NDJSON lines instead of formatted plain text
        #[arg(long)]
        json: bool,
    },

    /// Block until new mailbox event(s) arrive, print plain text, and exit 0 (designed for `agy` Background Task wakeup)
    #[command(after_help = "Examples:\n  agstew wait --any                 Wake on next unread/incoming event (in agy: WaitMsBeforeAsync: 500, BypassSandbox: true)\n  agstew wait --all --timeout 300   Wait until all subtasks finish or any hits `blocked`")]
    Wait {
        /// Recipient task ID to wait on (defaults to $AGSTEW_TASK_ID or group steward)
        #[arg(long)]
        task: Option<String>,

        /// WorkGroup ID fallback when --task is omitted
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Only wake on events from a specific subtask ID
        #[arg(long)]
        from: Option<String>,

        /// Wake as soon as any single event arrives (default behavior)
        #[arg(long)]
        any: bool,

        /// Wait until all subtasks in the group have finished (or any hits `blocked`)
        #[arg(long)]
        all: bool,

        /// Optional timeout in seconds
        #[arg(long)]
        timeout: Option<u64>,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Capture the TUI as text / ANSI / SVG without a terminal (read-only unless input actions are given)
    #[command(after_help = SCREENSHOT_AFTER_HELP)]
    Screenshot {
        /// Input actions to run before the capture, in order (see ACTIONS below). With none, the
        /// capture is strictly read-only
        #[arg(value_name = "ACTION")]
        actions: Vec<String>,

        /// WorkGroup to show: id (g2), name, or tab number (2). Defaults to $AGSTEW_GROUP_ID, else the first
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Virtual terminal size, COLSxROWS
        #[arg(long, default_value = "160x48")]
        size: String,

        /// Output format
        #[arg(long, short = 'f', value_enum, default_value_t = ShotFormat::Text)]
        format: ShotFormat,

        /// Write to this file instead of stdout
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,

        /// Read actions from a file (one per line, `#` comments; `-` = stdin), run before ACTIONs
        #[arg(long)]
        script: Option<PathBuf>,

        /// Seconds each `wait:` / `wait-gone:` action may take before the command fails
        #[arg(long, default_value_t = 10.0)]
        timeout: f64,

        /// SVG window title (defaults to "agstew — <group name>")
        #[arg(long)]
        title: Option<String>,
    },

    /// Inspect plain-text status of tasks in a WorkGroup (or a single task)
    Status {
        /// Optional specific task ID to inspect
        task_id: Option<String>,

        /// Filter by WorkGroup ID (defaults to $AGSTEW_GROUP_ID if set)
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Show an image (PNG / JPEG; SVG and others with a plugin) in a preview overlay of the attached agstew TUI
    #[command(after_help = SHOW_AFTER_HELP)]
    Show {
        /// Image file (relative paths are resolved against the current directory)
        file: PathBuf,
    },

    /// Read unread plain-text messages from a task's Event Mailbox
    Inbox {
        /// Target task ID (defaults to $AGSTEW_TASK_ID or group steward)
        #[arg(long)]
        task: Option<String>,

        /// WorkGroup fallback when --task is omitted
        #[arg(long, short = 'g')]
        group: Option<String>,

        /// Peek unread messages without marking them as read
        #[arg(long)]
        peek: bool,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Read ANSI-stripped terminal tail lines of a task, or inspect `agstew` diagnostic logs (`--crash` / `--daemon` / `--tui`)
    #[command(after_help = "Examples:\n  agstew logs t2 --tail 30     Read subtask t2's clean terminal output\n  agstew logs --crash          Inspect saved panic/crash stack traces (~/.agstew/logs/crash.log)\n  agstew logs --daemon -n 50   Inspect background daemon logs (~/.agstew/logs/daemon.log)\n  agstew logs --tui -n 50      Inspect TUI client logs (~/.agstew/logs/tui.log)")]
    Logs {
        /// Target task ID (e.g. t2); omit when using `--crash`, `--daemon`, or `--tui`
        task_id: Option<String>,

        /// Read crash backtrace log (`~/.agstew/logs/crash.log`)
        #[arg(long)]
        crash: bool,

        /// Read background daemon runtime log (`~/.agstew/logs/daemon.log`)
        #[arg(long)]
        daemon: bool,

        /// Read TUI client runtime log (`~/.agstew/logs/tui.log`)
        #[arg(long)]
        tui: bool,

        /// Number of trailing plain-text lines to return
        #[arg(long, short = 'n', default_value_t = 30)]
        tail: usize,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Reply to a blocked subtask via its Event Mailbox (`waiting_mailbox=true`, which includes any live subtask that reported `blocked`; otherwise auto-forwards to the PTY of a live subtask)
    #[command(after_help = "When to use `reply` vs `send`:\n  - Use `agstew reply <id> \"...\"` when the subtask is waiting on its mailbox (`waiting_mailbox=true` in `agstew status`).\n  - Use `agstew send <id> \"...\"` when assigning a follow-up task, steering, or queuing input to a live interactive subtask (`alive=true, waiting_mailbox=false`).")]
    Reply {
        /// Recipient subtask ID (e.g. t2)
        task_id: String,

        /// Plain-text reply / decision delivered to the subtask's mailbox
        message: String,

        /// Sender task ID (defaults to $AGSTEW_TASK_ID or group steward)
        #[arg(long)]
        from: Option<String>,

        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Send a follow-up prompt or command directly to a live task's PTY (auto-detects the target agent's configured submit key, e.g. `cmd+enter`)
    #[command(after_help = "Submit Key Discovery:\n  `agstew send` automatically inspects the target agent's keybinding config (`~/.claude/keybindings.json`, `~/.codex/config.toml`, `~/.config/opencode/tui.json`, `~/.gemini/antigravity-cli/keybindings.json`, or `$AGSTEW_SUBMIT_KEY_<AGENT>` / `~/.agstew/submit_keys.json`) and transmits the exact CSI-u / chord sequence (such as `cmd+enter` -> `\\x1b[13;9u`).\n\nExamples:\n  agstew send t2 \"Now add unit tests for the auth handler\"\n  agstew send t2 --submit-key cmd+enter \"Run full benchmark\"")]
    Send {
        /// Target task ID
        task_id: String,

        /// Command or text to write to the target PTY
        text: String,

        /// Do not send the submit key after writing text
        #[arg(long)]
        no_enter: bool,

        /// Override the auto-detected submit key or chord (e.g. `enter`, `cmd+enter`, `ctrl+enter`, `ctrl+x ctrl+s`)
        #[arg(long)]
        submit_key: Option<String>,

        /// Don't append the "report when done" reminder. It is added by default when the target
        /// is a worker running an agent, except for `/slash` commands, `!shell` input, text that
        /// already mentions `agstew report`, or a daemon started with AGSTEW_NO_REPORT_REMINDER=1
        #[arg(long)]
        no_reminder: bool,
    },

    /// Pin a task session as a column on the lower session track
    Pin {
        /// Target task ID to Pin
        task_id: String,
    },

    /// Unpin a task session from the lower session track
    Unpin {
        /// Target task ID to Unpin
        task_id: String,
    },

    /// Reorder upper task cards or mutate lower session columns / vertical splits
    Layout {
        #[command(subcommand)]
        action: LayoutAction,
    },

    /// Terminate a subtask and optionally remove its managed Git Worktree
    Kill {
        /// Subtask ID to terminate (primary Steward cannot be killed individually; use `group close`)
        task_id: String,

        /// Also remove the task's managed <repo>/.agstew/worktrees/<slug> worktree and its
        /// `agstew/<slug>` branch, discarding uncommitted work (skipped if another open task uses it)
        #[arg(long)]
        cleanup_worktree: bool,
    },

    /// Optional: copy `agstew` into ~/.local/bin (or --bin-dir) and register host hooks (agy SessionStart) and the agy sandbox allow rule
    #[command(after_help = "Not needed after the shell installer: it already puts agstew in ~/.local/bin and on PATH, the daemon creates pane shims on demand, and the agy hook is registered automatically on first launch when ~/.gemini exists (unless AGSTEW_NO_AUTO_SETUP=1). Use this for a custom --bin-dir, a source build, or to re-register hooks explicitly.\n\nagy's terminal sandbox: only this command (never first launch) adds the `command(agstew)` allow rule to permissions.allow in ~/.gemini/antigravity-cli/settings.json (when that directory exists; the rest of the file is kept). agy has to run `agstew` outside its sandbox to reach the daemon socket (BypassSandbox: true); without the rule it asks you to approve each such command. --skip-agy-hook leaves the file alone; delete the rule to get the prompts back.\n\nWhen agstew itself was installed by Homebrew, the binary is left to Homebrew (no copy into ~/.local/bin); only pane shims and host hooks are set up.")]
    Install {
        /// Target bin directory in global PATH (defaults to ~/.local/bin)
        #[arg(long)]
        bin_dir: Option<PathBuf>,

        /// Custom hooks.json path for Antigravity (`agy`) (defaults to ~/.gemini/config/hooks.json)
        #[arg(long)]
        agy_hooks_path: Option<PathBuf>,

        /// Skip configuring host hooks (such as ~/.gemini/config/hooks.json) and agy's sandbox allow rule (~/.gemini/antigravity-cli/settings.json)
        #[arg(long)]
        skip_agy_hook: bool,
    },

    /// List registered Agent Adapters (built-in `claude`, `agy`, `codex`, `opencode` + `~/.agstew/agents/*.json`)
    #[command(after_help = "Custom Extension: Place a JSON file at ~/.agstew/agents/<id>.json with fields {id, binary} plus optional {display_name, aliases, system_prompt_flag, system_prompt_env, prompt_flag, submit_key, extra_args, passthrough_subcommands, session_id_env, resume_args} to add new CLI agents without recompiling. display_name is the label task cards show for the agent (defaults to id). session_id_env names the environment variable through which the agent tells the commands it runs its session id, and resume_args (e.g. [\"--resume\", \"{session_id}\"]) the arguments that resume that session after a reboot (`agstew resume`); without them a restored task starts the agent afresh with the task's context. The resume column says how each agent is resumed. A Codex steward is woken with `codex queue` when the installed codex supports it (AGSTEW_CODEX_QUEUE_WAKE=0 in the daemon's environment turns that off); see `agstew --help`.")]
    Agents {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },

    /// Print dynamic session coordination context compiled into this binary (empty when outside agstew)
    Context {
        /// Optional target agent adapter ID (claude | agy | codex | opencode)
        #[arg(long)]
        agent: Option<String>,
    },

    /// Internal lifecycle hook handlers (invoked automatically by CLI agents such as `agy`)
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        event: HookEvent,
    },

    /// Optional plugins in ~/.agstew/plugins: list, install (local directory), enable, disable, remove
    #[command(after_help = plugin_cmd::PLUGIN_AFTER_HELP)]
    Plugin {
        #[command(subcommand)]
        action: plugin_cmd::PluginAction,
    },

    /// A command added by an enabled plugin (`[[command]]` in its plugin.toml)
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Subcommand, Debug)]
enum HookEvent {
    /// Emit `SessionStart` JSON context when running inside an `agstew` pane (`{}` outside `agstew`).
    /// With `--agent claude` it reads Claude's hook input on stdin: it records `session_id` for the
    /// pane's task (resumed after a reboot) and adds the guide only when `source` is `resume`
    SessionStart {
        /// Agent whose hook format to emit (`agy` default, `claude` for Claude Code sessions)
        #[arg(long, default_value = "agy")]
        agent: String,
    },
    /// Per-prompt hook (Claude Code `UserPromptSubmit`, the opencode reminder plugin; Main only): prints the
    /// one-line delegation reminder (Claude: as `additionalContext` JSON; opencode: plain) when run in Main's pane and the
    /// `delegation_reminder` setting is on (TUI Settings, `~/.agstew/settings.json`); prints
    /// nothing for a worker, outside agstew, or when the setting is off
    UserPromptSubmit {
        /// Agent whose hook format to emit (`claude` or `opencode`)
        #[arg(long, default_value = "claude")]
        agent: String,
    },
}

#[derive(Subcommand, Debug)]
enum DaemonAction {
    /// Ensure background daemon is running
    Start,
    /// Gracefully stop background daemon, terminate managed PTYs, and remove its socket
    Stop {
        /// Keep nothing to restore (archive the final snapshot)
        #[arg(long)]
        discard: bool,
        /// Signal an unreachable daemon that holds daemon.lock (see `agstew stop --help`)
        #[arg(long)]
        force: bool,
    },
    /// Stop any running daemon and start a clean background daemon instance
    Restart {
        /// Keep nothing to restore (archive the final snapshot)
        #[arg(long)]
        discard: bool,
    },
    /// Daemon state: `running` (with WorkGroup and task counts), `running but unreachable` (pid from daemon.lock; exits 1), or `stopped`
    Status,
    /// Internal foreground server loop (spawned automatically)
    #[command(hide = true, after_help = DAEMON_RUN_AFTER_HELP)]
    Run {
        /// Restore state from a live-restart hand-off file (internal; takes over the daemon lock and listening socket it names)
        #[arg(long)]
        resume: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum GroupAction {
    /// List all active WorkGroups and layout summary
    List {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Create a new WorkGroup tab and launch its primary Steward session (card title `Main`)
    New {
        /// WorkGroup tab display name
        #[arg(long)]
        name: String,
        /// Directory Main starts in (defaults to the current directory). A WorkGroup has no fixed
        /// path: it follows Main's live working directory (new subtasks and worktrees start there)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Primary Steward agent adapter ID (shell | claude | agy | codex | opencode | custom)
        #[arg(long)]
        agent: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
        /// Explicit command override for the primary Steward PTY
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Rename an existing WorkGroup tab
    Rename {
        /// Target WorkGroup ID (e.g. g1)
        group_id: String,
        /// New WorkGroup display name
        name: String,
    },
    /// Close a WorkGroup tab and terminate all its tasks
    Close {
        /// Target WorkGroup ID (e.g. g1)
        group_id: String,
    },
}

const RESUME_AFTER_HELP: &str = "\
The daemon keeps a snapshot of its state in ~/.agstew/state/current/ (updated a moment after \
every change): WorkGroups, tasks (ids, titles, parents, agents, directories, worktrees), cards, \
session pages / columns / splits / sizes, pinned panes, unread mailboxes, notifications, each \
agent's own session id, the program in the foreground of each shell, and each session's screen \
history (raw output, at most 2 MiB per session and 64 MiB in all).

However the daemon ended (the computer restarted, it crashed or was killed, or `agstew stop` / \
`restart`), the next daemon offers that state: `agstew` (the TUI) asks first, `agstew resume` \
restores it from the command line. The dialog and `--list` say how and when it ended (\"You \
stopped it with `agstew stop` at <time>\" vs. an unexpected end). WorkGroups and tasks you closed \
yourself are never offered. `agstew stop --discard` / `restart --discard` keep nothing to offer; \
`agstew reload` keeps the live sessions and needs no restore. A new daemon never writes over the \
previous snapshot: an older one still pending is moved to the archive (`<time>-superseded`), and \
new WorkGroups are numbered after the saved ones, so `agstew resume` still works after the TUI's \
`Esc` (later).

A restored task keeps its id, title, card, place in the layout, pin and parent:
  agent task (claude, codex, agy)   resumes the agent's own session (`claude --resume <id>`,
                                    `codex resume <id>`, `agy --conversation <id>`), guide injected
  agent task without a known id     starts the agent afresh with the task's title, summary and
  (and opencode, custom w/o resume) last output as context
  shell                             replays the screen history (display only), starts the shell
                                    in its last directory, then:
    - an agent was running in it    resumes that agent's session
    - vim, less, man, htop, top, tail -f, `ssh host`, a bare REPL (python3, node, ...) or a
      program listed in settings.json `restore_programs`: started again
    - anything else (a build, `rm`, a deploy, ...): typed at the prompt, NOT run (zsh), or put
      in the history and printed (bash, other shells)
  task whose process had exited     a shell with its screen history
Lost with the old processes (said on the card and in a notification): questions a task had
reported `blocked` and was waiting on, running `agstew wait` / `watch` calls. A worktree that
no longer exists is noted and the task starts in its WorkGroup's directory.

Whatever is not restored (declined, discarded, superseded, unreadable) is moved to
~/.agstew/state/archive/<time>-<why>/, never deleted. Screen history can hold secrets: files are 0600 in 0700 directories; turn saving off in
the TUI's Settings (`Save screen history`) or with \"save_screen_history\": false in
~/.agstew/settings.json, and delete old ones with `agstew resume --discard` / rm -r
~/.agstew/state/archive.

Examples:
  agstew resume --list                 # what can be restored
  agstew resume --list --json
  agstew resume --yes                  # restore everything
  agstew resume -g g2 --yes            # only WorkGroup g2
  agstew resume --task g1.t3 --yes     # g1 with its Main and t3 only
  agstew resume --discard              # do not restore; archive it";

const STOP_AFTER_HELP: &str = "\
Everything managed by agstew is terminated. To upgrade without losing sessions, use `agstew reload` instead.

The daemon saves its state one last time: the next `agstew` offers the WorkGroups back (the \
dialog says you stopped it with `agstew stop` at <time>), and `agstew resume` restores them. \
Nothing is restored by itself. WorkGroups and tasks you closed yourself are not offered.

--discard: keep nothing to offer. The final snapshot is moved to \
~/.agstew/state/archive/<time>-discarded/ (kept, never deleted) and the next start does not ask.

It returns once the daemon has saved its final snapshot and released <socket dir>/daemon.lock (at most 30s; it never removes a socket while a daemon holds the lock).

--force: only for a daemon that holds daemon.lock but whose socket cannot be reached (`agstew daemon status` says `running but unreachable`). agstew first checks that the pid named in the lock file still holds the lock, is not reused (it started before the lock was taken), and runs `agstew … --socket <this socket> daemon run`; then it sends SIGTERM (the daemon saves its final snapshot and removes its own socket) and waits for the lock. A reachable daemon is stopped normally. Run it outside any sandbox; from inside one, use `agstew daemon status` and ask the user instead.

Examples:
  agstew stop                # restorable next time (`agstew resume`, the TUI asks)
  agstew stop --discard      # nothing to restore next time
  agstew stop --force        # the daemon runs but its socket is unreachable";

const DAEMON_RUN_AFTER_HELP: &str = "\
Runs the daemon in the foreground (`agstew` starts it in the background on its own). It first \
takes <socket dir>/daemon.lock, waiting up to 10s for a stopping daemon to release it. If \
another daemon holds it, it exits quietly when that daemon's socket answers, and otherwise \
fails naming its pid, leaving the socket alone. A filesystem without file locks (flock) is \
refused: use a socket on a local disk.";

const NOTIFY_AFTER_HELP: &str = "\
Notifications are what the TUI's notification center (🔔, key `m`) shows the user. The daemon \
raises them only from explicit events:
  - a subtask's `agstew report --status done` reaching Main      → info
  - a task exiting with a non-zero code (without reporting done)  → info
  - a `blocked` report Main has not answered (`agstew reply`, `agstew send`) within 10 min → decision
  - Main's own `agstew notify raise`                              → info or decision
Terminal output, running/idle changes, `agstew card`, progress reports and `agstew send` raise none.

The tab shows ● for open infos and !N for N open decisions. The user handles an info by opening it; \
a decision stays open until someone marks it handled.

Examples:
  agstew notify list                          # open notifications of $AGSTEW_GROUP_ID (else all)
  agstew notify list --handled --json         # include handled ones, as JSON
  agstew notify raise --kind decision \"Ship v2 today or wait for the API review?\" \"<details>\"
  agstew notify resolve 12 --reason \"Answered in g1.t3: we wait for the review\"
  agstew notify ack 12 --by user             # same as resolve
  agstew notify reopen 12
  agstew notify status                        # notifications: on | off
  agstew notify off                           # or: on

Handling an id that is unknown or already handled (reopening one that is open) is an error: \
nothing changes and the exit code is 1.

On / off (for every WorkGroup; also in the TUI's Settings and the center's `o` key): \
`agstew notify off` stops all of the above: nothing new is raised, `raise` fails with exit code 1 \
(\"not raised: the user turned notifications off …\"), and the TUI shows no markers, only a muted \
🔕. Notifications already open are kept (hidden) and can still be handled; what happens while \
off is not raised later. `agstew notify on` turns them back on. The setting is kept in \
~/.agstew/settings.json (it survives `agstew reload`, a daemon restart and upgrades); while it \
is off, `agstew notify list` starts with a `notifications: off` line. Closing a task marks its open notifications handled \
(reason \"<task> was closed\"); closing a WorkGroup drops its notifications.

Environment:
  AGSTEW_GROUP_ID   default WorkGroup (list, raise)
  AGSTEW_TASK_ID    default task for `raise`; when set, `resolve` defaults to --by steward";

#[derive(Subcommand, Debug)]
enum NotifyAction {
    /// List notifications (open ones unless --handled)
    List {
        /// WorkGroup ID (defaults to $AGSTEW_GROUP_ID; every group when unset)
        #[arg(long, short = 'g')]
        group: Option<String>,
        /// Every group, even when $AGSTEW_GROUP_ID is set
        #[arg(long, conflicts_with = "group")]
        all_groups: bool,
        /// Include handled notifications (with who handled them and why)
        #[arg(long)]
        handled: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Raise a notification for the user (`decision` = the user has to decide something)
    Raise {
        /// info | decision
        #[arg(long, short = 'k', default_value = "info")]
        kind: String,
        /// Task the notification is about, marked on its card (defaults to $AGSTEW_TASK_ID, else the group's Main)
        #[arg(long)]
        task: Option<String>,
        /// WorkGroup ID (defaults to the task's group, else $AGSTEW_GROUP_ID)
        #[arg(long, short = 'g')]
        group: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
        /// One-line title
        title: String,
        /// Full text shown when the user opens it (optional)
        body: Option<String>,
    },
    /// Mark notifications handled (alias: ack)
    #[command(visible_alias = "ack")]
    Resolve {
        /// Notification IDs
        #[arg(required = true)]
        ids: Vec<u64>,
        /// Who handled it: user | steward (defaults to steward inside an agstew task, else user)
        #[arg(long)]
        by: Option<String>,
        /// Why it is handled; required with --by steward
        #[arg(long)]
        reason: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Reopen handled notifications
    Reopen {
        /// Notification IDs
        #[arg(required = true)]
        ids: Vec<u64>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Turn notifications on (the default)
    On {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Turn notifications off: nothing new is raised and the TUI shows no markers
    Off {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Whether notifications are on, and how many are open
    Status {
        /// Output machine-readable JSON (`{"enabled": bool, "open": N}`)
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum LayoutAction {
    /// Reorder a task card. Cards form one ordered sequence that the TUI wraps into rows by width
    #[command(after_help = "Examples:\n  agstew layout move-card -g g1 t4 --index 1   # place t4 before the card currently at position 1\n  agstew layout move-card -g g1 t2 --last      # move t2 to the end")]
    MoveCard {
        /// Target WorkGroup ID (e.g. g1)
        #[arg(long, short = 'g')]
        group: String,
        /// Card's task ID (e.g. t2)
        task_id: String,
        /// 0-based position in the card order: the card is inserted before the card currently there
        #[arg(long, default_value_t = 0, conflicts_with = "last")]
        index: usize,
        /// Move the card to the end of the order
        #[arg(long)]
        last: bool,
    },
    /// Reorder a session as a standalone column, move it to another page, or split it into a column
    #[command(after_help = "Examples:\n  agstew layout move-session -g g1 t3 --col 0                # standalone column before global column 0\n  agstew layout move-session -g g1 t3 --col 1 --split-index 1  # below the first pane of column 1\n  agstew layout move-session -g g1 t3 --page 1 --col 0       # first column of page 2 (page = page count -> new page)")]
    MoveSession {
        /// Target WorkGroup ID (e.g. g1)
        #[arg(long, short = 'g')]
        group: String,
        /// Session's task ID (e.g. t3)
        task_id: String,
        /// Target 0-based column index (global across pages; with --page, the index within that page)
        #[arg(long)]
        col: usize,
        /// Merge vertically into `col` at 0-based vertical slot `split_index` (omit to insert a standalone column)
        #[arg(long, conflicts_with = "page")]
        split_index: Option<usize>,
        /// Insert as a standalone column at position `col` of this 0-based session page
        /// (a page number equal to the current page count creates a new page)
        #[arg(long)]
        page: Option<usize>,
    },
    /// Set relative sizes of session columns (widths) or of the split panes inside one column (heights)
    #[command(after_help = "Examples:\n  agstew layout resize -g g1 2 1          # first column twice as wide as the second\n  agstew layout resize -g g1 --col 1 1 3  # in column 1 (0-based), lower pane 3x taller\n\nIn the TUI, drag the border between two session columns or split panes instead.")]
    Resize {
        /// Target WorkGroup ID (e.g. g1)
        #[arg(long, short = 'g')]
        group: String,
        /// 0-based column whose split panes to resize (omit to resize the columns themselves)
        #[arg(long)]
        col: Option<usize>,
        /// One relative weight per column (or per pane with --col), each 1..=10000; for columns, an
        /// optional extra trailing weight sets the temporary preview column's width
        #[arg(required = true, num_args = 1..)]
        weights: Vec<u16>,
    },
}

/// The version this build reports (see `build.rs`).
const BUILD_VERSION: &str = env!("AGSTEW_BUILD_VERSION");

fn main() -> Result<()> {
    agstew_proto::set_build_version(BUILD_VERSION);
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(String::as_str) == Some("shim") {
        return exec_agent_shim(&raw_args[2..]);
    }
    if raw_args.get(1).map(String::as_str) == Some("hook")
        && raw_args.get(2).map(String::as_str) == Some("session-start")
    {
        // `--agent <id>` picks the hook payload format (default `agy` for older registrations).
        let agent = raw_args
            .iter()
            .position(|a| a == "--agent")
            .and_then(|i| raw_args.get(i + 1))
            .map(String::as_str)
            .unwrap_or("agy");
        return run_session_start_hook(agent);
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?
        .block_on(async_main())
}

fn run_session_start_hook(agent: &str) -> Result<()> {
    let registry = AgentRegistry::default();
    // Claude passes `{"session_id", "source", ...}` on stdin: record the session (to resume it
    // after a reboot); only a resumed conversation needs the guide again (a new one has it from
    // `--append-system-prompt`).
    let mut source = None;
    if agent == "claude" {
        use std::io::{IsTerminal, Read};
        let mut input = String::new();
        if !std::io::stdin().is_terminal() {
            let _ = std::io::stdin().take(1 << 20).read_to_string(&mut input);
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&input) {
            if let Some(id) = v.get("session_id").and_then(|x| x.as_str()) {
                report_agent_session("claude", id);
            }
            source = v.get("source").and_then(|x| x.as_str()).map(str::to_string);
        }
    }
    if source.as_deref().is_some_and(|s| s != "resume") {
        println!("{{}}");
    } else {
        println!("{}", session_start_hook_json(&registry, agent));
    }
    Ok(())
}

/// `agstew hook user-prompt-submit`: the agent's per-prompt reminder for Main (nothing for a
/// worker, outside agstew, or with the `delegation_reminder` setting off). Never fails: a hook
/// error must not block the user's prompt.
fn run_user_prompt_submit_hook(agent: &str, socket_path: &Path) {
    {
        // Drain the agent's hook input (the prompt); its content is not needed.
        use std::io::{IsTerminal, Read};
        if !std::io::stdin().is_terminal() {
            let _ = std::io::copy(&mut std::io::stdin().take(1 << 22), &mut std::io::sink());
        }
    }
    let registry = AgentRegistry::default();
    let Some(out) = agstew_core::shims::user_prompt_submit_hook_output(&registry, agent) else {
        return;
    };
    if delegation_reminder_enabled(socket_path) {
        println!("{out}");
    }
}

/// The `delegation_reminder` setting: asked of the running daemon (200 ms at most, never starts
/// one), else read from `~/.agstew/settings.json`; on when neither says otherwise.
fn delegation_reminder_enabled(socket_path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::io::BufRead;
        let sock = env_non_empty(agstew_proto::ENV_SOCKET)
            .map(PathBuf::from)
            .unwrap_or_else(|| socket_path.to_path_buf());
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) {
            let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(200)));
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
            if let Ok(mut payload) = serde_json::to_vec(&RpcRequest::GetSettings) {
                payload.push(b'\n');
                if stream.write_all(&payload).is_ok() {
                    let mut line = String::new();
                    let _ = std::io::BufReader::new(&stream).read_line(&mut line);
                    if let Ok(RpcResponse::Settings { settings }) = serde_json::from_str::<RpcResponse>(&line) {
                        return settings.delegation_reminder;
                    }
                }
            }
        }
    }
    let sock = env_non_empty(agstew_proto::ENV_SOCKET)
        .map(PathBuf::from)
        .unwrap_or_else(|| socket_path.to_path_buf());
    let file = agstew_server::settings_path_for(&sock);
    std::fs::read(file)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("delegation_reminder").and_then(|x| x.as_bool()))
        .unwrap_or(true)
}

/// Tell the daemon the agent's own session id for this pane's task (fire and forget, never
/// starts a daemon): what a restore after a reboot resumes.
fn report_agent_session(agent: &str, session_id: &str) {
    #[cfg(unix)]
    {
        let (Some(sock), Some(tid)) = (env_non_empty(agstew_proto::ENV_SOCKET), env_non_empty(ENV_TASK_ID)) else {
            return;
        };
        if session_id.trim().is_empty() {
            return;
        }
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) else {
            return;
        };
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(200)));
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(200)));
        let req = RpcRequest::UpdateTask(UpdateTaskParams {
            task_id: tid,
            title: None,
            status: None,
            summary: None,
            agent_id: None,
            agent_pid: None,
            agent_session: Some(agstew_proto::AgentSession {
                agent: agent.to_string(),
                id: session_id.trim().to_string(),
            }),
        });
        if let Ok(mut payload) = serde_json::to_vec(&req) {
            payload.push(b'\n');
            let _ = stream.write_all(&payload);
            let _ = stream.flush();
            let mut ack = [0u8; 256];
            let _ = std::io::Read::read(&mut stream, &mut ack);
        }
    }
}

/// Inside an agent's tool call (`agstew report`, `card`, `status`, ...), the agent's session
/// id is in its environment (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, ...): pass it on.
fn report_agent_session_from_env(socket_path: &Path) {
    if env_non_empty(ENV_TASK_ID).is_none() {
        return;
    }
    let registry = AgentRegistry::with_runtime_dir(socket_path.parent().unwrap_or_else(|| Path::new("/tmp")));
    for a in registry.adapters() {
        if let Some(id) = a.session_id_env().and_then(env_non_empty) {
            report_agent_session(a.id(), &id);
            return;
        }
    }
}

fn exec_agent_shim(args: &[String]) -> Result<()> {
    let Some(agent) = args.first().map(String::as_str) else {
        bail!("usage: agstew shim <agent> [args...]");
    };
    let tail_args = &args[1..];
    let self_exe = std::env::current_exe().ok();
    let real_bin = resolve_real_binary(agent, self_exe.as_deref())?;

    let runtime_dir = std::env::var(agstew_proto::ENV_SOCKET)
        .ok()
        .and_then(|s| Path::new(&s).parent().map(Path::to_path_buf));
    let registry = match runtime_dir {
        Some(ref dir) => AgentRegistry::with_runtime_dir(dir),
        None => AgentRegistry::default(),
    };
    let plan = build_shimmed_execution(&registry, agent, tail_args)?;

    // Register the active CLI Agent ID on this task in the Daemon so `agstew send` knows which
    // agent keybinding config (e.g. Claude's `cmd+enter`) to use even when launched inside a shell!
    #[cfg(unix)]
    if let (Ok(sock), Ok(tid)) = (
        std::env::var(agstew_proto::ENV_SOCKET),
        std::env::var(ENV_TASK_ID),
    ) {
        if !sock.trim().is_empty() && !tid.trim().is_empty() {
            if let Some(adapter) = registry.find_by_binary(agent) {
                if !agstew_core::agents::is_passthrough_invocation(adapter.as_ref(), tail_args) {
                    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) {
                        let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(120)));
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(120)));
                        let req = RpcRequest::UpdateTask(UpdateTaskParams {
                            task_id: tid,
                            title: None,
                            status: None,
                            summary: None,
                            agent_id: Some(adapter.id().to_string()),
                            // `exec` below keeps this PID, so it is the agent's own PID: the
                            // registration expires automatically when the agent exits.
                            agent_pid: Some(std::process::id()),
                            agent_session: None,
                        });
                        if let Ok(mut payload) = serde_json::to_vec(&req) {
                            payload.push(b'\n');
                            let _ = stream.write_all(&payload);
                            let _ = stream.flush();
                            let mut ack_buf = [0u8; 256];
                            let _ = std::io::Read::read(&mut stream, &mut ack_buf);
                        }
                    }
                }
            }
        }
    }

    let mut cmd = std::process::Command::new(&real_bin);
    cmd.args(&plan.args);
    for (k, v) in plan.extra_envs {
        cmd.env(k, v);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        bail!("failed to exec {:?}: {}", real_bin, err);
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

async fn async_main() -> Result<()> {
    let cli = Cli::parse_from(card_compat_args(std::env::args().collect()));
    let socket_path = cli.socket.unwrap_or_else(default_socket_path);
    install_panic_hook("cli", socket_path.clone(), None);
    report_agent_session_from_env(&socket_path);

    match cli.command {
        None => {
            ensure_daemon(&socket_path).await?;
            let cwd = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .to_string_lossy()
                .to_string();
            agstew_tui::run_tui(&socket_path, cwd).await?;
        }
        Some(Commands::Tui { dir }) => {
            ensure_daemon(&socket_path).await?;
            let cwd = dir
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."))
                .to_string_lossy()
                .to_string();
            agstew_tui::run_tui(&socket_path, cwd).await?;
        }
        Some(Commands::Stop { discard, force }) => {
            stop_daemon(&socket_path, false, discard, force).await?;
        }
        Some(Commands::Restart { no_tui, discard }) => {
            stop_daemon(&socket_path, true, discard, false).await?;
            ensure_daemon(&socket_path).await?;
            use std::io::IsTerminal;
            if no_tui || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                println!(
                    "agstew daemon restarted at {} (all sessions closed)",
                    socket_path.display()
                );
                print_restorable_hint(&socket_path).await;
            } else {
                let cwd = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .to_string_lossy()
                    .to_string();
                agstew_tui::run_tui(&socket_path, cwd).await?;
            }
        }
        Some(Commands::Reload { no_tui }) => {
            let kept = live_restart_daemon(&socket_path).await?;
            use std::io::IsTerminal;
            if no_tui || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                if kept {
                    println!(
                        "agstew daemon reloaded at {} (sessions kept)",
                        socket_path.display()
                    );
                } else {
                    println!("agstew daemon started at {}", socket_path.display());
                }
            } else {
                let cwd = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .to_string_lossy()
                    .to_string();
                agstew_tui::run_tui(&socket_path, cwd).await?;
            }
        }
        Some(Commands::Start { no_tui }) => {
            ensure_daemon(&socket_path).await?;
            use std::io::IsTerminal;
            if no_tui || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                println!("agstew daemon running at {}", socket_path.display());
                // Never restored here: only said, so scripts are not surprised.
                print_restorable_hint(&socket_path).await;
            } else {
                let cwd = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .to_string_lossy()
                    .to_string();
                agstew_tui::run_tui(&socket_path, cwd).await?;
            }
        }
        Some(Commands::Resume {
            list,
            json,
            yes,
            groups,
            tasks,
            discard,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            run_resume(&mut client, list, json, yes, groups, tasks, discard).await?;
        }
        Some(Commands::Daemon { action }) => match action {
            DaemonAction::Run { resume } => {
                let settings = agstew_server::settings_path_for(&socket_path);
                run_uds_daemon_with_resume(socket_path, resume, Some(settings)).await?;
            }
            DaemonAction::Start => {
                ensure_daemon(&socket_path).await?;
                println!("agstew daemon running at {}", socket_path.display());
            }
            DaemonAction::Stop { discard, force } => {
                stop_daemon(&socket_path, false, discard, force).await?;
            }
            DaemonAction::Restart { discard } => {
                stop_daemon(&socket_path, true, discard, false).await?;
                ensure_daemon(&socket_path).await?;
                println!("agstew daemon restarted at {}", socket_path.display());
            }
            DaemonAction::Status => {
                if let Ok(mut client) = UdsClient::connect(&socket_path).await {
                    let _ = client.request(&RpcRequest::Ping).await?;
                    let resp = client
                        .request(&RpcRequest::GetState { group_id: None })
                        .await?;
                    if let RpcResponse::State { groups, .. } = resp {
                        let tasks: usize = groups.iter().map(|g| g.tasks.len()).sum();
                        println!(
                            "running socket={} groups={} tasks={}",
                            socket_path.display(),
                            groups.len(),
                            tasks
                        );
                    }
                } else {
                    use agstew_server::lock::{lock_state, LockState};
                    let probe = agstew_server::probe_socket(&socket_path);
                    match lock_state(&socket_path) {
                        LockState::Held(holder) => {
                            println!(
                                "running but unreachable socket={} pid={}",
                                socket_path.display(),
                                holder.as_ref().map(|h| h.pid.to_string()).unwrap_or_else(|| "unknown".into())
                            );
                            return Err(agstew_server::lock_held_error(&socket_path, holder.as_ref(), &probe_reason(&probe)));
                        }
                        _ => {
                            if let agstew_server::SocketProbe::Blocked(err) = probe {
                                return Err(agstew_server::blocked_socket_error(&socket_path, &err));
                            }
                            println!("stopped socket={}", socket_path.display());
                        }
                    }
                }
            }
        },
        Some(Commands::Prefs { action }) => prefs_cmd::run(action)?,
        Some(Commands::Plugin { action }) => plugin_cmd::run(action, &socket_path).await?,
        Some(Commands::External(args)) => plugin_cmd::run_external(args)?,
        Some(Commands::Notify { action }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            run_notify(&mut client, action).await?;
        }
        Some(Commands::Group { action }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            match action {
                GroupAction::List { json } => {
                    if let RpcResponse::State { groups, .. } = client
                        .request(&RpcRequest::GetState { group_id: None })
                        .await?
                    {
                        if json {
                            println!("{}", serde_json::to_string_pretty(&groups)?);
                        } else {
                            for g in groups {
                                println!(
                                    "{}\tname=\"{}\"\ttasks={}\tsession_cols={}\tdir={}",
                                    g.id,
                                    g.name,
                                    g.tasks.len(),
                                    g.session_columns.len(),
                                    g.root_dir
                                );
                            }
                        }
                    }
                }
                GroupAction::New {
                    name,
                    dir,
                    agent,
                    json,
                    command,
                } => {
                    let root_dir = dir
                        .or_else(|| std::env::current_dir().ok())
                        .unwrap_or_else(|| PathBuf::from("."))
                        .to_string_lossy()
                        .to_string();
                    let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
                    let registry = AgentRegistry::with_runtime_dir(runtime_dir);
                    if let Some(ref raw) = agent {
                        registry.validate_agent_choice(raw)?;
                    }
                    let cmd_opt = if command.is_empty() {
                        None
                    } else {
                        Some(command)
                    };
                    if let RpcResponse::GroupCreated { group } = client
                        .request(&RpcRequest::CreateGroup(CreateGroupParams {
                            name,
                            root_dir,
                            steward_title: None,
                            steward_agent: agent,
                            steward_command: cmd_opt,
                            rows: Some(24),
                            cols: Some(80),
                        }))
                        .await?
                    {
                        if json {
                            println!("{}", serde_json::to_string_pretty(&group)?);
                        } else {
                            println!(
                                "created group={} name=\"{}\" steward={} dir={}",
                                group.id, group.name, group.steward_id, group.root_dir
                            );
                        }
                    }
                }
                GroupAction::Rename { group_id, name } => {
                    client
                        .request(&RpcRequest::RenameGroup { group_id, name })
                        .await?;
                    println!("ok");
                }
                GroupAction::Close { group_id } => {
                    client
                        .request(&RpcRequest::CloseGroup { group_id })
                        .await?;
                    println!("ok");
                }
            }
        }
        Some(Commands::Spawn {
            title,
            summary,
            group,
            parent,
            agent,
            prompt,
            model,
            effort,
            cwd,
            worktree,
            pin,
            no_pin,
            json,
            command,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let pin = if pin || no_pin {
                pin
            } else if env_non_empty(ENV_TASK_ID).is_some() {
                // Spawned by a task (agent or a shell inside a pane): a background subtask.
                false
            } else {
                matches!(
                    client.request(&RpcRequest::GetSettings).await,
                    Ok(RpcResponse::Settings { settings }) if settings.pin_new_tasks
                )
            };
            let group_id = group.or_else(|| env_non_empty(ENV_GROUP_ID));
            let parent_id = parent.or_else(|| env_non_empty(ENV_TASK_ID));
            let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
            let registry = AgentRegistry::with_runtime_dir(runtime_dir);
            if let Some(ref raw) = agent {
                registry.validate_agent_choice(raw)?;
            }

            if let RpcResponse::TaskSpawned { task } = client
                .request(&RpcRequest::SpawnTask(SpawnTaskParams {
                    group_id,
                    parent_id,
                    title,
                    summary,
                    agent,
                    prompt,
                    model,
                    effort,
                    command,
                    cwd,
                    worktree,
                    pin,
                    placement: None,
                    rows: Some(24),
                    cols: Some(80),
                }))
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&task)?);
                } else {
                    let wt = task.worktree_name.as_deref().unwrap_or("-");
                    // The agent that actually runs (inherited from the parent when --agent was
                    // omitted); `shell` for a plain shell or a command that is not an agent.
                    let agent = task.agent_id.as_deref().unwrap_or("shell");
                    println!(
                        "spawned task={} group={} title=\"{}\" worktree={} agent={} cwd={}",
                        task.id, task.group_id, task.title, wt, agent, task.cwd
                    );
                }
            }
        }
        Some(Commands::Update { check, no_reload }) => {
            run_self_update(&socket_path, check, no_reload).await?;
        }
        Some(Commands::Card {
            task,
            title,
            status,
            summary,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let task_id = task
                .or_else(|| env_non_empty(ENV_TASK_ID))
                .ok_or_else(|| anyhow!("--task is required when $AGSTEW_TASK_ID is not set"))?;
            let parsed_status = match status {
                Some(ref s) => Some(
                    TaskStatus::parse_loose(s)
                        .ok_or_else(|| anyhow!("invalid status '{s}' (expected running|idle|blocked|done|exited)"))?,
                ),
                None => None,
            };
            if let RpcResponse::TaskUpdated { task } = client
                .request(&RpcRequest::UpdateTask(UpdateTaskParams {
                    task_id,
                    title,
                    status: parsed_status,
                    summary,
                    agent_id: None,
                    agent_pid: None,
                    agent_session: None,
                }))
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&task)?);
                } else {
                    println!(
                        "updated task={} status={} title=\"{}\" summary=\"{}\"",
                        task.id,
                        task.status.as_str(),
                        task.title,
                        task.summary
                    );
                }
            }
        }
        Some(Commands::Report {
            task,
            to,
            status,
            json,
            message,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let from_task_id = task
                .or_else(|| env_non_empty(ENV_TASK_ID))
                .ok_or_else(|| anyhow!("--task is required when $AGSTEW_TASK_ID is not set"))?;
            // No explicit `--to`: the daemon routes to the task's current parent (it is the source
            // of truth; a closed or exited parent falls back to the nearest live ancestor / steward).
            let to_task_id = to;
            let parsed_status = match status {
                Some(ref s) => Some(
                    TaskStatus::parse_loose(s)
                        .ok_or_else(|| anyhow!("invalid status '{s}'"))?,
                ),
                None => None,
            };
            if let RpcResponse::MessageDelivered { message } = client
                .request(&RpcRequest::ReportTask(ReportTaskParams {
                    from_task_id,
                    to_task_id,
                    status: parsed_status,
                    message,
                }))
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&message)?);
                } else {
                    println!("{}", message.format_plain_line());
                }
            }
        }
        Some(Commands::Watch {
            group,
            task,
            from,
            persistent,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let group_id = group.or_else(|| env_non_empty(ENV_GROUP_ID));
            let target_task_id = task.or_else(|| env_non_empty(ENV_TASK_ID));

            client
                .start_watch_with_options(
                    group_id.clone(),
                    target_task_id.clone(),
                    from.clone(),
                    persistent,
                )
                .await?;
            let mut stdout = std::io::stdout();
            loop {
                match client.next_watch_event().await {
                    Ok(Some(msg)) => {
                        if json {
                            writeln!(stdout, "{}", serde_json::to_string(&msg)?)?;
                        } else {
                            writeln!(stdout, "{}", msg.format_plain_line())?;
                        }
                        stdout.flush()?;
                    }
                    Ok(None) => break,
                    // Daemon live restart: reconnect and keep streaming.
                    Err(err) if err.to_string() == WATCH_INTERRUPTED => {
                        client = reconnect_daemon(&socket_path).await?;
                        client
                            .start_watch_with_options(
                                group_id.clone(),
                                target_task_id.clone(),
                                from.clone(),
                                persistent,
                            )
                            .await?;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        Some(Commands::Wait {
            task,
            group,
            from,
            any: _,
            all,
            timeout,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let target_task_id = task.or_else(|| env_non_empty(ENV_TASK_ID));
            let group_id = group.or_else(|| env_non_empty(ENV_GROUP_ID));

            let req = RpcRequest::WaitEvents(WaitEventsParams {
                target_task_id,
                group_id,
                filter_from_task_id: from,
                wait_all_children: all,
                timeout_ms: timeout.map(|s| s * 1000),
            });
            // A dropped connection (daemon live restart) is retried; daemon errors are not.
            let resp = loop {
                match client.request_raw(&req).await {
                    Ok(RpcResponse::Error { message }) => bail!(message),
                    Ok(resp) => break resp,
                    Err(_) => client = reconnect_daemon(&socket_path).await?,
                }
            };
            if let RpcResponse::Inbox { messages } = resp {
                if json {
                    println!("{}", serde_json::to_string(&messages)?);
                } else if messages.is_empty() {
                    println!("(timeout: 0 new events)");
                } else {
                    for m in messages {
                        println!("{}", m.format_plain_line());
                    }
                }
            }
        }
        Some(Commands::Screenshot {
            actions,
            group,
            size,
            format,
            output,
            script,
            timeout,
            title,
        }) => {
            run_screenshot(
                &socket_path,
                ScreenshotArgs {
                    actions,
                    group: group.or_else(|| env_non_empty(ENV_GROUP_ID)),
                    size,
                    format,
                    output,
                    script,
                    timeout,
                    title,
                },
            )
            .await?;
        }
        Some(Commands::Status {
            task_id,
            group,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let group_filter = group.or_else(|| env_non_empty(ENV_GROUP_ID));
            if let RpcResponse::State { groups, .. } = client
                .request(&RpcRequest::GetState {
                    group_id: group_filter,
                })
                .await?
            {
                if let Some(ref tid) = task_id {
                    let found = groups
                        .iter()
                        .flat_map(|g| g.tasks.iter())
                        .find(|t| &t.id == tid)
                        .ok_or_else(|| anyhow!("task not found: {tid}"))?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(found)?);
                    } else {
                        println!(
                            "{}\trole={}\tagent={}\tstatus={}\talive={}\twaiting_mailbox={}\tpinned={}\tunread={}\tworktree={}\ttitle=\"{}\"\tsummary=\"{}\"",
                            found.id,
                            found.role.as_str(),
                            found.agent_id.as_deref().unwrap_or("shell"),
                            found.status.as_str(),
                            found.alive,
                            found.waiting_on_mailbox,
                            found.pinned,
                            found.unread_count,
                            found.worktree_name.as_deref().unwrap_or("-"),
                            found.title,
                            found.summary
                        );
                    }
                } else if json {
                    println!("{}", serde_json::to_string_pretty(&groups)?);
                } else {
                    for g in groups {
                        println!(
                            "group={} name=\"{}\" session_cols={} preview={} dir={}",
                            g.id,
                            g.name,
                            g.session_columns.len(),
                            g.preview_task_id.as_deref().unwrap_or("-"),
                            g.root_dir
                        );
                        for t in g.tasks {
                            println!(
                                "  {}\t[{}]\tagent={}\tstatus={}\talive={}\twaiting_mailbox={}\tpinned={}\tunread={}\twt={}\ttitle=\"{}\"\tsummary=\"{}\"",
                                t.id,
                                t.role.as_str(),
                                t.agent_id.as_deref().unwrap_or("shell"),
                                t.status.as_str(),
                                t.alive,
                                t.waiting_on_mailbox,
                                t.pinned,
                                t.unread_count,
                                t.worktree_name.as_deref().unwrap_or("-"),
                                t.title,
                                t.summary
                            );
                        }
                    }
                }
            }
        }
        Some(Commands::Show { file }) => {
            let path = std::path::absolute(&file)
                .with_context(|| format!("cannot resolve {}", file.display()))?;
            let meta = std::fs::metadata(&path).with_context(|| format!("cannot read {}", path.display()))?;
            if !meta.is_file() {
                bail!("{} is not a file", path.display());
            }
            let transforms: Vec<_> = agstew_core::plugins::Registry::load(&agstew_core::agents::submit::default_home_dir())
                .screen_match()
                .into_iter()
                .filter_map(|r| r.transform)
                .collect();
            if !agstew_tui::image_load::can_load(&path, &transforms) {
                bail!(
                    "cannot show .{} files: agstew decodes PNG and JPEG itself; other formats need an enabled plugin that converts them (e.g. inline-image for SVG, GIF, WebP: see `agstew plugin --help`)",
                    agstew_tui::image_load::extension(&path)
                );
            }
            let mut client = connect_running_daemon(&socket_path, || {
                anyhow!(
                    "no agstew daemon at {}: start the TUI (`agstew`) first",
                    socket_path.display()
                )
            })
            .await?;
            match client
                .request(&RpcRequest::ShowImage {
                    path: path.to_string_lossy().to_string(),
                    from_task_id: env_non_empty(ENV_TASK_ID),
                })
                .await?
            {
                RpcResponse::Ok => println!(
                    "Showing {} in the attached agstew TUI (wheel / + - zoom, drag pans, Esc or q closes it).",
                    path.display()
                ),
                RpcResponse::Error { message } => bail!(message),
                other => bail!("unexpected response: {other:?}"),
            }
        }
        Some(Commands::Inbox {
            task,
            group,
            peek,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let resolved_task = match task.or_else(|| env_non_empty(ENV_TASK_ID)) {
                Some(t) => t,
                None => {
                    let g_filter = group.or_else(|| env_non_empty(ENV_GROUP_ID));
                    if let RpcResponse::State { groups, .. } = client
                        .request(&RpcRequest::GetState { group_id: g_filter })
                        .await?
                    {
                        groups
                            .first()
                            .map(|g| g.steward_id.clone())
                            .ok_or_else(|| anyhow!("no workgroup available"))?
                    } else {
                        bail!("failed to query workgroup state");
                    }
                }
            };
            if let RpcResponse::Inbox { messages } = client
                .request(&RpcRequest::GetInbox {
                    task_id: resolved_task,
                    mark_read: !peek,
                })
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&messages)?);
                } else if messages.is_empty() {
                    println!("(inbox empty)");
                } else {
                    for m in messages {
                        println!("{}", m.format_plain_line());
                    }
                }
            }
        }
        Some(Commands::Logs {
            task_id,
            crash,
            daemon,
            tui,
            tail,
            json,
        }) => {
            if crash || daemon || tui {
                let kind = if crash {
                    LogFileKind::Crash
                } else if daemon {
                    LogFileKind::Daemon
                } else {
                    LogFileKind::Tui
                };
                let path = log_file_path(&socket_path, kind);
                let lines = read_log_tail(&socket_path, kind, tail);
                if json {
                    println!("{}", serde_json::to_string(&lines)?);
                } else if lines.is_empty() {
                    println!("(no entries in {})", path.display());
                } else {
                    for line in lines {
                        println!("{line}");
                    }
                }
                return Ok(());
            }

            let tid = task_id.ok_or_else(|| {
                anyhow!("task_id is required unless --crash, --daemon, or --tui is specified")
            })?;
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            if let RpcResponse::Logs { lines, .. } = client
                .request(&RpcRequest::GetLogs { task_id: tid, tail })
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&lines)?);
                } else {
                    for line in lines {
                        println!("{line}");
                    }
                }
            }
        }
        Some(Commands::Reply {
            task_id,
            message,
            from,
            json,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            let from_task_id = from.or_else(|| env_non_empty(ENV_TASK_ID));
            if let RpcResponse::MessageDelivered { message } = client
                .request(&RpcRequest::ReplyTask(ReplyTaskParams {
                    from_task_id,
                    to_task_id: task_id,
                    message,
                }))
                .await?
            {
                if json {
                    println!("{}", serde_json::to_string(&message)?);
                } else {
                    println!("{}", message.format_plain_line());
                }
            }
        }
        Some(Commands::Send {
            task_id,
            text,
            no_enter,
            submit_key,
            no_reminder,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            client
                .request(&RpcRequest::SendInput {
                    task_id,
                    text,
                    press_enter: !no_enter,
                    submit_key_override: submit_key,
                    no_report_reminder: no_reminder,
                })
                .await?;
            println!("ok");
        }
        Some(Commands::Pin { task_id }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            client
                .request(&RpcRequest::SetPin {
                    task_id,
                    pinned: true,
                })
                .await?;
            println!("ok");
        }
        Some(Commands::Unpin { task_id }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            client
                .request(&RpcRequest::SetPin {
                    task_id,
                    pinned: false,
                })
                .await?;
            println!("ok");
        }
        Some(Commands::Layout { action }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            match action {
                LayoutAction::MoveCard {
                    group,
                    task_id,
                    index,
                    last,
                } => {
                    let target = if last {
                        CardMoveTarget::ToNewBottomRow
                    } else {
                        CardMoveTarget::ToRow { row: 0, index }
                    };
                    if let RpcResponse::GroupCreated { group } = client
                        .request(&RpcRequest::MoveCard {
                            group_id: group,
                            task_id,
                            target,
                        })
                        .await?
                    {
                        let order: Vec<&str> = group
                            .card_grid
                            .rows
                            .iter()
                            .flatten()
                            .map(String::as_str)
                            .collect();
                        println!("ok order={}", order.join(","));
                    }
                }
                LayoutAction::MoveSession {
                    group,
                    task_id,
                    col,
                    split_index,
                    page,
                } => {
                    let target = match (split_index, page) {
                        (Some(pane_index), _) => SessionMoveTarget::SplitInColumn {
                            col_index: col,
                            pane_index,
                        },
                        (None, Some(page)) => SessionMoveTarget::InsertColumnInPage { page, index: col },
                        (None, None) => SessionMoveTarget::InsertColumn { col_index: col },
                    };
                    if let RpcResponse::GroupCreated { group } = client
                        .request(&RpcRequest::MoveSession {
                            group_id: group,
                            task_id,
                            target,
                        })
                        .await?
                    {
                        let pages = group
                            .session_columns
                            .iter()
                            .map(|c| c.page as usize + 1)
                            .max()
                            .unwrap_or(0);
                        println!(
                            "ok session_columns={} pages={pages}",
                            group.session_columns.len()
                        );
                    }
                }
                LayoutAction::Resize {
                    group,
                    col,
                    weights,
                } => {
                    if let RpcResponse::GroupCreated { group } = client
                        .request(&RpcRequest::SetSessionWeights {
                            group_id: group,
                            col_index: col,
                            weights,
                        })
                        .await?
                    {
                        let cols: Vec<String> = group
                            .session_columns
                            .iter()
                            .map(|c| {
                                let panes: Vec<String> =
                                    c.panes.iter().map(|p| p.weight.to_string()).collect();
                                format!("{}[{}]", c.weight, panes.join(","))
                            })
                            .collect();
                        println!("ok weights={}", cols.join(" "));
                    }
                }
            }
        }
        Some(Commands::Kill {
            task_id,
            cleanup_worktree,
        }) => {
            ensure_daemon(&socket_path).await?;
            let mut client = UdsClient::connect(&socket_path).await?;
            client
                .request(&RpcRequest::KillTask {
                    task_id,
                    cleanup_worktree,
                })
                .await?;
            println!("ok");
        }
        Some(Commands::Install {
            bin_dir,
            agy_hooks_path,
            skip_agy_hook,
        }) => {
            run_install(&socket_path, bin_dir, agy_hooks_path, skip_agy_hook)?;
        }
        Some(Commands::Agents { json }) => {
            let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
            let registry = AgentRegistry::with_runtime_dir(runtime_dir);
            let self_exe = std::env::current_exe().ok();
            let infos: Vec<_> = registry.adapters().iter().map(|a| a.to_info()).collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&infos)?);
            } else {
                for info in infos {
                    let detected = resolve_real_binary(&info.binary, self_exe.as_deref())
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| "not-found".to_string());
                    let source = if info.builtin { "builtin" } else { "custom" };
                    println!(
                        "{}\t[{}]\tbin={} ({})\tsubmit_key=\"{}\"\twakeup=\"{}\"\tinjection=\"{}\"\tresume=\"{}\"",
                        info.id,
                        source,
                        info.binary,
                        detected,
                        info.submit_key,
                        info.wakeup_strategy,
                        info.injection_strategy,
                        info.resume
                    );
                }
            }
        }
        Some(Commands::Context { agent }) => {
            let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
            let registry = AgentRegistry::with_runtime_dir(runtime_dir);
            if let Some(ctx) = dynamic_context_from_env(&registry, agent.as_deref()) {
                println!("{ctx}");
            }
        }
        Some(Commands::Hook { event }) => match event {
            HookEvent::SessionStart { agent } => {
                run_session_start_hook(&agent)?;
            }
            HookEvent::UserPromptSubmit { agent } => {
                run_user_prompt_submit_hook(&agent, &socket_path);
            }
        },
    }

    Ok(())
}

fn run_install(
    socket_path: &Path,
    bin_dir_override: Option<PathBuf>,
    agy_hooks_override: Option<PathBuf>,
    skip_agy_hook: bool,
) -> Result<()> {
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .context("$HOME is not set")?;
    let is_default_bin_dir = bin_dir_override.is_none();
    let target_dir = bin_dir_override.unwrap_or_else(|| home.join(".local").join("bin"));
    std::fs::create_dir_all(&target_dir)
        .with_context(|| format!("failed to create {:?}", target_dir))?;

    let current_exe = std::env::current_exe().context("failed to determine current agstew path")?;
    let target_bin = target_dir.join("agstew");

    // Installed by Homebrew: the package manager owns the binary (and `brew upgrade` updates it),
    // so don't copy it; only set up shims and hooks. A stale copy would shadow upgrades.
    let brew_managed = is_default_bin_dir
        && current_exe
            .canonicalize()
            .map(|p| p.to_string_lossy().contains("/Cellar/"))
            .unwrap_or(false);
    let same_file = current_exe.canonicalize().ok() == target_bin.canonicalize().ok();
    if brew_managed {
        println!("binary managed by Homebrew: {}", current_exe.display());
        if target_bin.exists() && !same_file {
            println!(
                "note: an older copy at {} may shadow the Homebrew binary; remove it with `rm {}`",
                target_bin.display(),
                target_bin.display()
            );
        }
    } else if !same_file {
        // Atomic temp-file + rename prevents Apple Silicon Mach-O vnode code-signature SIGKILL
        let tmp_bin = target_dir.join(".agstew.install.tmp");
        std::fs::copy(&current_exe, &tmp_bin)
            .with_context(|| format!("failed to copy {:?} to {:?}", current_exe, tmp_bin))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&tmp_bin)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&tmp_bin, perms)?;
        }
        std::fs::rename(&tmp_bin, &target_bin)
            .with_context(|| format!("failed to move binary into {:?}", target_bin))?;
    }
    if !brew_managed {
        println!("installed binary: {}", target_bin.display());
    }

    // Ensure default ~/.local/bin is in global shell PATH if not already present
    let in_current_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d == target_dir))
        .unwrap_or(false);
    if is_default_bin_dir && !brew_managed && !in_current_path {
        let zshrc = home.join(".zshrc");
        let export_line = format!("export PATH=\"{}:$PATH\"", target_dir.display());
        let already_in_rc = std::fs::read_to_string(&zshrc)
            .map(|s| s.contains(&target_dir.to_string_lossy().to_string()))
            .unwrap_or(false);
        if !already_in_rc {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&zshrc)
                .with_context(|| format!("failed to update {:?}", zshrc))?;
            writeln!(f, "\n# Added by agstew install\n{export_line}")?;
            println!("added {} to {}", target_dir.display(), zshrc.display());
        }
    }

    let fallback_rt = home.join(".agstew");
    let runtime_dir = socket_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(fallback_rt);
    let registry = AgentRegistry::with_runtime_dir(&runtime_dir);

    // Shims and host hooks must point at a path that survives upgrades.
    let target_bin = if brew_managed {
        agstew_core::shims::stable_agstew_exe(&current_exe)
    } else {
        target_bin
    };
    let shims = ensure_shim_dir(&runtime_dir, &target_bin, &registry)?;
    let _ = ensure_zdotdir_proxy(&runtime_dir)?;
    println!("prepared in-pane shims ({} agents): {}", registry.adapters().len(), shims.display());

    if !skip_agy_hook {
        for adapter in registry.adapters() {
            let override_p = if adapter.id() == "agy" {
                agy_hooks_override.as_deref()
            } else {
                None
            };
            if let Some(installed_hook_path) =
                adapter.install_host_hooks(&target_bin, &home, override_p)?
            {
                println!(
                    "registered {} host hook: {}",
                    adapter.id(),
                    installed_hook_path
                );
            }
        }
        // agy's terminal sandbox: let it run `agstew` outside without asking each time.
        let agy_settings = agstew_core::agents::agy::AgyAdapter::settings_json_path(&home);
        match agstew_core::agents::agy::AgyAdapter::merge_command_allow_rule(&agy_settings) {
            Ok(true) => println!(
                "allowed `agstew` in agy's terminal sandbox ({}): {}",
                agstew_core::agents::agy::AGY_COMMAND_ALLOW_RULE,
                agy_settings.display()
            ),
            Ok(false) => {}
            Err(e) => eprintln!(
                "warning: {} was not changed ({e:#}); add \"{}\" to its permissions.allow yourself, or agy asks before each `agstew report`",
                agy_settings.display(),
                agstew_core::agents::agy::AGY_COMMAND_ALLOW_RULE
            ),
        }
    }

    Ok(())
}

/// First-run host setup, so `agstew install` is never required after the shell installer:
/// when agy is used on this machine (`~/.gemini` exists) and its SessionStart hook isn't
/// registered for this agstew binary yet, merge it in. Pane shims are created by the daemon on
/// demand. Silent and best-effort; nothing is written for users without agy.
/// `AGSTEW_NO_AUTO_SETUP=1` turns it off (use `agstew install` explicitly instead).
fn auto_host_setup() {
    if env_non_empty("AGSTEW_NO_AUTO_SETUP").is_some_and(|v| v != "0") {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    if !home.join(".gemini").is_dir() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = agstew_core::shims::stable_agstew_exe(&exe);
    let hooks = home.join(".gemini").join("config").join("hooks.json");
    let expected = format!("\"{}\" hook session-start", exe.display());
    let current = std::fs::read_to_string(&hooks).unwrap_or_default();
    if current.contains("agstew-session-context") && current.contains(&expected) {
        return;
    }
    let _ = agstew_core::agents::agy::AgyAdapter::merge_hooks_json(&hooks, &exe);
    // agy's permission rule (`command(agstew)` in its settings.json) is never written here:
    // only an explicit `agstew install` changes agy's permissions.
}

const UPDATE_API_DEFAULT: &str = "https://api.github.com/repos/Kralite/agstew/releases/latest";
const UPDATE_DOWNLOAD_DEFAULT: &str = "https://github.com/Kralite/agstew/releases/download";
/// Fallback when the API lookup fails: this page redirects to `…/releases/tag/<tag>` and is not
/// subject to the REST API's anonymous rate limit (60 requests per hour per IP).
const UPDATE_LATEST_PAGE_DEFAULT: &str = "https://github.com/Kralite/agstew/releases/latest";
/// The only origin a `GH_TOKEN` / `GITHUB_TOKEN` is ever sent to.
const GITHUB_API_ORIGIN: &str = "https://api.github.com/";

/// A completed HTTP exchange of a release-metadata request (curl without `-f`, so error
/// responses keep their status, headers and body).
struct HttpReply {
    status: u16,
    /// Headers of the final response, names lowercased.
    headers: Vec<(String, String)>,
    body: String,
    redirect_url: String,
    effective_url: String,
}

impl HttpReply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Why one release lookup failed. Never carries the auth token.
#[derive(Debug, Clone, PartialEq)]
enum LookupError {
    Http {
        status: u16,
        rate_limited: bool,
        /// `x-ratelimit-reset` (Unix seconds), when the server sent it.
        reset_at: Option<u64>,
        /// `retry-after` (seconds), when the server sent it.
        retry_after: Option<u64>,
        /// Server-provided message (GitHub JSON `message`), if any.
        detail: String,
    },
    /// curl could not complete the request (DNS, connect, TLS, timeout, …).
    Network { detail: String },
    /// The request succeeded but its answer was unusable.
    Invalid(String),
}

impl LookupError {
    fn from_reply(r: &HttpReply) -> Self {
        let detail = serde_json::from_str::<serde_json::Value>(&r.body)
            .ok()
            .and_then(|v| v["message"].as_str().map(|m| m.trim().to_string()))
            .unwrap_or_default();
        let rate_limited = r.status == 429
            || (r.status == 403
                && (r.header("x-ratelimit-remaining") == Some("0")
                    || detail.to_ascii_lowercase().contains("rate limit")));
        LookupError::Http {
            status: r.status,
            rate_limited,
            reset_at: r.header("x-ratelimit-reset").and_then(|v| v.parse().ok()),
            retry_after: r.header("retry-after").and_then(|v| v.parse().ok()),
            detail,
        }
    }

    fn describe(&self, now_secs: u64) -> String {
        match self {
            LookupError::Http {
                status,
                rate_limited,
                reset_at,
                retry_after,
                detail,
            } => {
                let mut s = format!("HTTP {status}");
                if *rate_limited {
                    s.push_str(" rate limit exceeded");
                    if let Some(reset) = reset_at {
                        let mins = reset.saturating_sub(now_secs).div_ceil(60);
                        s.push_str(&format!(
                            ", resets at {} (in ~{mins} min)",
                            format_utc_hm(*reset)
                        ));
                    } else if let Some(secs) = retry_after {
                        s.push_str(&format!(", retry after {secs}s"));
                    }
                } else if !detail.is_empty() {
                    s.push_str(&format!(": {detail}"));
                }
                s
            }
            LookupError::Network { detail } => format!("network error: {detail}"),
            LookupError::Invalid(msg) => msg.clone(),
        }
    }
}

/// `HH:MM UTC` for a Unix timestamp (no date/time crate needed for a reset time within the hour).
fn format_utc_hm(secs: u64) -> String {
    let day_secs = secs % 86_400;
    format!("{:02}:{:02} UTC", day_secs / 3600, (day_secs % 3600) / 60)
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `GH_TOKEN` (else `GITHUB_TOKEN`), but only for requests to `https://api.github.com/`: a token
/// is never sent to an `AGSTEW_UPDATE_API` override, the release page or download hosts.
fn github_token_for(
    url: &str,
    gh_token: Option<String>,
    github_token: Option<String>,
) -> Option<String> {
    let is_github_api = url.len() >= GITHUB_API_ORIGIN.len()
        && url[..GITHUB_API_ORIGIN.len()].eq_ignore_ascii_case(GITHUB_API_ORIGIN);
    if !is_github_api {
        return None;
    }
    gh_token
        .or(github_token)
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// GET `url` for release metadata. HTTP error statuses come back as `Ok` with their status so the
/// caller can classify them; only transport failures are `Err`. `token` is fed to curl as a header
/// on stdin (`-H @-`), so it never appears in the process list, and curl drops it on any redirect to
/// another host.
fn http_get(url: &str, token: Option<&str>, follow: bool) -> Result<HttpReply, LookupError> {
    use std::process::Stdio;
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let stem = std::env::temp_dir().join(format!("agstew-update-meta-{}-{n}", std::process::id()));
    let (head_file, body_file) = (stem.with_extension("headers"), stem.with_extension("body"));
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-sS",
        "--retry",
        "2",
        "--retry-max-time",
        "15",
        "--connect-timeout",
        "15",
        "-H",
        "User-Agent: agstew-update",
        "-w",
        "%{http_code}\\n%{redirect_url}\\n%{url_effective}",
    ]);
    if follow {
        cmd.arg("-L");
    }
    cmd.arg("-D").arg(&head_file).arg("-o").arg(&body_file);
    if token.is_some() {
        cmd.args(["-H", "@-"]);
    }
    cmd.arg(url)
        .stdin(if token.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let result = (|| {
        let mut child = cmd.spawn().map_err(|e| LookupError::Network {
            detail: format!("failed to run curl: {e}"),
        })?;
        if let (Some(tok), Some(mut stdin)) = (token, child.stdin.take()) {
            let _ = stdin.write_all(format!("Authorization: Bearer {tok}\n").as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| LookupError::Network {
            detail: format!("curl failed: {e}"),
        })?;
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let w = String::from_utf8_lossy(&out.stdout).to_string();
        let mut lines = w.lines();
        let code = lines.next().unwrap_or("");
        // Never trust the exit code alone: some curl builds (macOS 27's /usr/bin/curl 8.14) exit
        // 0 with `--retry` after a failed connect, printing `curl: (7) …` and http_code 000.
        let status = match curl_outcome(out.status.success(), code, &err, url) {
            Ok(status) => status,
            Err(detail) => return Err(LookupError::Network { detail }),
        };
        let redirect_url = lines.next().unwrap_or("").trim().to_string();
        let effective_url = lines.next().unwrap_or("").trim().to_string();
        let raw_headers = std::fs::read_to_string(&head_file).unwrap_or_default();
        // With `-L` the dump holds every response of the redirect chain: keep the last one.
        let last_block = raw_headers
            .split("\r\n\r\n")
            .filter(|b| !b.trim().is_empty())
            .last()
            .unwrap_or("");
        let headers = last_block
            .lines()
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        Ok(HttpReply {
            status,
            headers,
            body: std::fs::read_to_string(&body_file).unwrap_or_default(),
            redirect_url,
            effective_url,
        })
    })();
    let _ = std::fs::remove_file(&head_file);
    let _ = std::fs::remove_file(&body_file);
    result
}

/// The first `curl: (N) …` error line curl wrote to stderr, if any.
fn curl_error_line(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .map(str::trim)
        .find(|l| {
            l.strip_prefix("curl: (")
                .and_then(|r| r.split_once(')'))
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Judges one curl run of [`http_get`] from everything it reported, not just its exit code:
/// `Ok(status)` for a completed exchange, `Err(detail)` for a transport failure. A failed exit,
/// a `curl: (N)` error on stderr, or an HTTP(S) request whose `%{http_code}` is 000, missing or
/// unparsable is a network error. Only `file://` URLs (tests, mirrors) legitimately report 000,
/// which then means 200.
fn curl_outcome(success: bool, http_code: &str, stderr: &str, url: &str) -> Result<u16, String> {
    let stderr = stderr.trim();
    let detail = |fallback: String| {
        if stderr.is_empty() {
            fallback
        } else {
            stderr.to_string()
        }
    };
    if !success {
        return Err(detail("curl failed".to_string()));
    }
    if curl_error_line(stderr).is_some() {
        return Err(stderr.to_string());
    }
    let code = http_code.trim();
    match code.parse::<u16>() {
        Ok(status) if status != 0 => Ok(status),
        Ok(_) if url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) => Ok(200),
        _ => Err(detail(format!(
            "curl got no HTTP response (status code {:?})",
            if code.is_empty() { "missing" } else { code }
        ))),
    }
}

/// Latest tag from the REST API's latest-release JSON.
fn latest_tag_from_api(url: &str, token: Option<&str>) -> Result<String, LookupError> {
    let reply = http_get(url, token, true)?;
    if !(200..300).contains(&reply.status) {
        return Err(LookupError::from_reply(&reply));
    }
    let json: serde_json::Value = serde_json::from_str(&reply.body)
        .map_err(|_| LookupError::Invalid("could not parse the latest-release response".into()))?;
    json["tag_name"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| LookupError::Invalid("latest release has no tag_name".into()))
}

/// `<tag>` from a `…/releases/tag/<tag>` URL.
fn tag_from_release_url(url: &str) -> Option<String> {
    let rest = url.split("/releases/tag/").nth(1)?;
    let tag = rest.split(['?', '#', '/']).next()?;
    let ok = !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    ok.then(|| tag.to_string())
}

/// Latest tag from the release page's redirect to `…/releases/tag/<tag>` (never authenticated).
fn latest_tag_from_page(url: &str) -> Result<String, LookupError> {
    let reply = http_get(url, None, false)?;
    let target = match reply.status {
        300..=399 => &reply.redirect_url,
        200..=299 => &reply.effective_url,
        _ => return Err(LookupError::from_reply(&reply)),
    };
    tag_from_release_url(target).ok_or_else(|| {
        LookupError::Invalid(format!(
            "release page did not redirect to a /releases/tag/<tag> URL (got HTTP {}{})",
            reply.status,
            if target.is_empty() {
                String::new()
            } else {
                format!(" → {target}")
            }
        ))
    })
}

/// Whether a `GH_TOKEN` / `GITHUB_TOKEN` took part in the API lookup.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TokenUse {
    /// No token configured.
    None,
    /// A token was sent to api.github.com.
    Sent,
    /// A token is configured but the API URL is not api.github.com, so it was not sent.
    Withheld,
}

/// Actionable error once every lookup failed. Lists each attempt and a hint matching the cause.
fn release_lookup_error(
    attempts: &[(&str, String, LookupError)],
    token: TokenUse,
    fallback_disabled: bool,
    now_secs: u64,
) -> anyhow::Error {
    let mut msg = String::from("could not determine the latest agstew release:");
    for (what, url, err) in attempts {
        msg.push_str(&format!("\n  {what} ({url}): {}", err.describe(now_secs)));
    }
    let any = |f: &dyn Fn(&LookupError) -> bool| attempts.iter().any(|(_, _, e)| f(e));
    let all = |f: &dyn Fn(&LookupError) -> bool| attempts.iter().all(|(_, _, e)| f(e));
    let hint = if any(&|e| {
        matches!(
            e,
            LookupError::Http {
                rate_limited: true,
                ..
            }
        )
    }) {
        let reset = attempts.iter().find_map(|(_, _, e)| match e {
            LookupError::Http {
                reset_at: Some(r), ..
            } => Some(*r),
            _ => None,
        });
        let when = reset
            .map(|r| format!(" (the limit resets at {})", format_utc_hm(r)))
            .unwrap_or_default();
        let token = match token {
            TokenUse::Sent => {
                "the GH_TOKEN/GITHUB_TOKEN quota is used up too, so wait for the reset or try another token"
            }
            TokenUse::Withheld => {
                "note GH_TOKEN/GITHUB_TOKEN is only sent to https://api.github.com/ (not to the \
                 AGSTEW_UPDATE_API endpoint)"
            }
            TokenUse::None => {
                "set GH_TOKEN or GITHUB_TOKEN to any GitHub token (no scopes needed) to use your own 5,000 requests/hour"
            }
        };
        format!(
            "GitHub is rate-limiting requests from this network (anonymous API: 60 requests/hour per IP){when}. \
             Retry after the reset, {token}, or run it through a proxy with a different exit IP \
             (e.g. HTTPS_PROXY=http://host:port agstew update)."
        )
    } else if any(&|e| matches!(e, LookupError::Http { status: 401, .. }))
        && token == TokenUse::Sent
    {
        "GitHub rejected GH_TOKEN/GITHUB_TOKEN (HTTP 401): fix or unset it.".to_string()
    } else if all(&|e| matches!(e, LookupError::Network { .. })) {
        "GitHub could not be reached: check the network connection and DNS, or set a proxy \
         (HTTPS_PROXY / ALL_PROXY, honoured by curl)."
            .to_string()
    } else {
        "Retry later, or check the release endpoints.".to_string()
    };
    msg.push_str(&format!("\nhint: {hint}"));
    if fallback_disabled {
        msg.push_str(
            "\nnote: AGSTEW_UPDATE_API is overridden, so the release-page fallback is off; \
             set AGSTEW_UPDATE_LATEST_URL to enable it.",
        );
    }
    anyhow!(msg)
}

/// Latest release tag: the REST API first (with `GH_TOKEN`/`GITHUB_TOKEN` when it is
/// `api.github.com`), then — on any failure — the release page's redirect.
fn latest_release_tag() -> Result<String> {
    let api_override = env_non_empty("AGSTEW_UPDATE_API");
    let api = api_override
        .clone()
        .unwrap_or_else(|| UPDATE_API_DEFAULT.into());
    // An overridden API (mirror, test) never silently falls back to github.com.
    let page = env_non_empty("AGSTEW_UPDATE_LATEST_URL").or_else(|| {
        api_override
            .is_none()
            .then(|| UPDATE_LATEST_PAGE_DEFAULT.to_string())
    });
    let (gh, github) = (env_non_empty("GH_TOKEN"), env_non_empty("GITHUB_TOKEN"));
    let configured = gh.is_some() || github.is_some();
    let token = github_token_for(&api, gh, github);
    let api_err = match latest_tag_from_api(&api, token.as_deref()) {
        Ok(tag) => return Ok(tag),
        Err(e) => e,
    };
    let mut attempts = vec![("GitHub API", api, api_err)];
    if let Some(page) = page {
        eprintln!(
            "note: latest-release API lookup failed ({}); trying {page}",
            attempts[0].2.describe(now_unix_secs())
        );
        match latest_tag_from_page(&page) {
            Ok(tag) => return Ok(tag),
            Err(e) => attempts.push(("release page", page, e)),
        }
    }
    let fallback_disabled = attempts.len() == 1;
    let token_use = match (&token, configured) {
        (Some(_), _) => TokenUse::Sent,
        (None, true) => TokenUse::Withheld,
        (None, false) => TokenUse::None,
    };
    Err(release_lookup_error(
        &attempts,
        token_use,
        fallback_disabled,
        now_unix_secs(),
    ))
}

/// `curl -fsSL <url>` to a string (or to `out`).
fn curl(url: &str, out: Option<&Path>) -> Result<String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-fsSL", "--retry", "2", "-H", "User-Agent: agstew-update"]);
    if let Some(o) = out {
        cmd.arg("-o").arg(o);
    }
    let res = cmd.arg(url).output().context("failed to run curl")?;
    let stderr = String::from_utf8_lossy(&res.stderr).trim().to_string();
    let body = String::from_utf8_lossy(&res.stdout).to_string();
    // Not the exit code alone: some curl builds exit 0 after a failed transfer with `--retry`
    // (see `curl_outcome`), leaving a `curl: (N)` line on stderr and no output.
    let empty = match out {
        Some(o) => std::fs::metadata(o).map(|m| m.len() == 0).unwrap_or(true),
        None => body.trim().is_empty(),
    };
    if !res.status.success() || curl_error_line(&stderr).is_some() || empty {
        let why = if !stderr.is_empty() {
            stderr
        } else if !res.status.success() {
            format!("curl exited with {}", res.status)
        } else {
            "empty response".to_string()
        };
        bail!("download failed: {url} ({why})");
    }
    Ok(body)
}

/// SemVer precedence of `a` and `b` (a leading `v` allowed): `0.1.10 > 0.1.9`, a pre-release
/// is older than its release (`0.1.6-dev.12 < 0.1.6`, `0.1.5 < 0.1.6-dev.1`), pre-release
/// identifiers compare numerically or by text (`dev.9 < dev.10`), build metadata (`+g<sha>`)
/// is ignored.
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn split(v: &str) -> (Vec<u64>, Option<Vec<&str>>) {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or("");
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p.split('.').collect())),
            None => (v, None),
        };
        let mut nums: Vec<u64> = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
        nums.resize(nums.len().max(3), 0);
        (nums, pre)
    }
    let (ca, pa) = split(a);
    let (cb, pb) = split(b);
    match ca.cmp(&cb) {
        Ordering::Equal => {}
        o => return o,
    }
    match (pa, pb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            for (i, j) in x.iter().zip(y.iter()) {
                let o = match (i.parse::<u64>(), j.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => i.cmp(j),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        }
    }
}

/// `a` is a newer version than `b` (see [`compare_versions`]).
fn version_newer(a: &str, b: &str) -> bool {
    compare_versions(a, b) == std::cmp::Ordering::Greater
}

/// A local development build (`build.rs`: `<next>-dev.<n>+g<sha>`), not a release.
fn is_dev_build(version: &str) -> bool {
    version.split('+').next().is_some_and(|v| v.contains("-dev."))
}

/// Release asset target triple for this build.
fn release_target() -> Result<String> {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        other => bail!("no prebuilt agstew for architecture {other}"),
    };
    let os = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "linux" => "unknown-linux-gnu",
        other => bail!("no prebuilt agstew for {other}"),
    };
    Ok(format!("{arch}-{os}"))
}

fn sha256_of(path: &Path) -> Result<String> {
    for (prog, args) in [("shasum", &["-a", "256"][..]), ("sha256sum", &[][..])] {
        if let Ok(out) = std::process::Command::new(prog).args(args).arg(path).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(h) = text.split_whitespace().next() {
                    return Ok(h.to_ascii_lowercase());
                }
            }
        }
    }
    bail!("no shasum/sha256sum available to verify the download")
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file(&p, name) {
                return Some(found);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

/// `agstew update`: upgrade this binary to the latest release, then hot-reload the daemon.
async fn run_self_update(socket_path: &Path, check: bool, no_reload: bool) -> Result<()> {
    let current_owned = env_non_empty("AGSTEW_UPDATE_CURRENT").unwrap_or_else(|| BUILD_VERSION.to_string());
    let current = current_owned.as_str();
    let dev = is_dev_build(current);
    let tag = latest_release_tag()?;
    let latest = tag.trim_start_matches('v').to_string();
    if !version_newer(&latest, current) {
        if dev {
            println!(
                "agstew {current} is a local development build, not a release; the latest release ({tag}) is not newer, \
                 so there is nothing to update (`agstew update` installs the next release once it is out)"
            );
        } else {
            println!("agstew {current} is up to date (latest release: {tag})");
        }
        return Ok(());
    }
    if dev {
        println!("agstew {current} (local development build) → {latest} available (the release replaces this build)");
    } else {
        println!("agstew {current} → {latest} available");
    }
    if check {
        return Ok(());
    }

    let exe = std::env::current_exe()
        .context("cannot locate the running agstew binary")?
        .canonicalize()
        .context("cannot resolve the agstew binary path")?;
    if exe.to_string_lossy().contains("/Cellar/") {
        bail!("agstew was installed by Homebrew; upgrade it with `brew upgrade agstew`");
    }
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("agstew binary has no parent directory"))?;

    let target = release_target()?;
    let asset = format!("agstew-cli-{target}.tar.xz");
    let base = env_non_empty("AGSTEW_UPDATE_DOWNLOAD").unwrap_or_else(|| UPDATE_DOWNLOAD_DEFAULT.into());
    let work = std::env::temp_dir().join(format!("agstew-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let result = (|| -> Result<PathBuf> {
        let archive = work.join(&asset);
        println!("downloading {asset} ({tag})…");
        curl(&format!("{base}/{tag}/{asset}"), Some(&archive))?;
        let expected = curl(&format!("{base}/{tag}/{asset}.sha256"), None)?;
        let expected = expected
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let actual = sha256_of(&archive)?;
        if expected.is_empty() || expected != actual {
            bail!("checksum mismatch for {asset} (expected {expected}, got {actual})");
        }
        let unpacked = work.join("unpacked");
        std::fs::create_dir_all(&unpacked)?;
        let ok = std::process::Command::new("tar")
            .arg("-xJf")
            .arg(&archive)
            .arg("-C")
            .arg(&unpacked)
            .status()
            .context("failed to run tar")?
            .success();
        if !ok {
            bail!("could not unpack {asset}");
        }
        let new_bin = find_file(&unpacked, "agstew")
            .ok_or_else(|| anyhow!("{asset} contains no agstew binary"))?;
        let ver = std::process::Command::new(&new_bin).arg("--version").output()?;
        let ver = String::from_utf8_lossy(&ver.stdout).to_string();
        if !ver.contains(&latest) {
            bail!("downloaded binary reports `{}`, expected {latest}", ver.trim());
        }
        // Same directory → atomic rename; nothing is touched if this fails.
        let staged = dir.join(".agstew.update.tmp");
        std::fs::copy(&new_bin, &staged)
            .with_context(|| format!("cannot write into {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        if let Err(err) = std::fs::rename(&staged, &exe) {
            let _ = std::fs::remove_file(&staged);
            return Err(err).with_context(|| format!("cannot replace {}", exe.display()));
        }
        Ok(exe.clone())
    })();
    let _ = std::fs::remove_dir_all(&work);
    let installed = result.context("upgrade failed; the current agstew install was not changed")?;
    println!("installed agstew {current} → {latest} at {}", installed.display());

    if no_reload {
        println!("daemon not reloaded (--no-reload); run `agstew reload` to switch it to {latest}");
        return Ok(());
    }
    let running = match UdsClient::connect(socket_path).await {
        Ok(mut c) => c.request(&RpcRequest::Ping).await.is_ok(),
        Err(_) => false,
    };
    if !running {
        println!("no daemon running; {latest} will be used on the next start");
        return Ok(());
    }
    match live_restart_daemon_onto(socket_path, Some(&installed)).await {
        Ok(_) => println!("daemon reloaded onto {latest} (sessions kept)"),
        Err(err) => println!("binary upgraded, but reloading the daemon failed: {err:#}\nrun `agstew reload` (keeps sessions) or `agstew restart`"),
    }
    Ok(())
}

/// Card flags of the old `agstew update` (renamed to `agstew card`).
const CARD_FLAGS: &[&str] = &["--title", "--status", "--summary", "--task"];

/// Agents started before the rename still run `agstew update --summary …`: when `update` comes
/// with card flags, treat it as `agstew card` (with a note on stderr) instead of upgrading.
fn card_compat_args(mut args: Vec<String>) -> Vec<String> {
    // Find the subcommand, skipping global options (`--socket <path>`).
    let mut idx = 1;
    while let Some(a) = args.get(idx) {
        if a == "--socket" {
            idx += 2;
        } else if a.starts_with('-') {
            idx += 1;
        } else {
            break;
        }
    }
    if args.get(idx).map(String::as_str) != Some("update") {
        return args;
    }
    let has_card_flag = args[idx + 1..].iter().any(|a| {
        CARD_FLAGS
            .iter()
            .any(|f| a == f || a.starts_with(&format!("{f}=")))
    });
    if has_card_flag {
        eprintln!(
            "note: `agstew update` for task cards was renamed to `agstew card`; running `agstew card` \
             (`agstew update` without card flags now upgrades agstew)"
        );
        args[idx] = "card".to_string();
    }
    args
}

/// `notifications: on|off` and the open count, as printed by `agstew notify status|on|off`.
async fn notify_switch(client: &mut UdsClient, set: Option<bool>, json: bool) -> Result<()> {
    let settings = match set {
        Some(on) => client
            .request(&RpcRequest::UpdateSettings {
                idle_threshold_ms: None,
                group_id: None,
                preferred_card_rows: None,
                theme: None,
                pin_new_tasks: None,
                blocked_escalation_ms: None,
                notifications_enabled: Some(on),
                save_screen_history: None,
                delegation_reminder: None,
                steward_picks_model: None,
                auto_approve: None,
            })
            .await?,
        None => client.request(&RpcRequest::GetSettings).await?,
    };
    let RpcResponse::Settings { settings } = settings else {
        bail!("unexpected daemon response");
    };
    if set.is_some_and(|on| on != settings.notifications_enabled) {
        // A daemon from before the switch ignores it.
        bail!("the running daemon does not support turning notifications on or off; run `agstew reload` first");
    }
    let RpcResponse::Notifications { notifications } = client
        .request(&RpcRequest::ListNotifications {
            group_id: None,
            include_handled: false,
        })
        .await?
    else {
        bail!("unexpected daemon response");
    };
    let open = notifications.len();
    if json {
        println!("{}", serde_json::json!({ "enabled": settings.notifications_enabled, "open": open }));
    } else if settings.notifications_enabled {
        println!("notifications: on ({open} open)");
    } else {
        println!(
            "notifications: off: nothing new is raised and the TUI shows no markers ({open} open, kept hidden); \
             `agstew notify on` turns them on"
        );
    }
    Ok(())
}

async fn run_notify(client: &mut UdsClient, action: NotifyAction) -> Result<()> {
    let (req, json, listing) = match action {
        NotifyAction::On { json } => return notify_switch(client, Some(true), json).await,
        NotifyAction::Off { json } => return notify_switch(client, Some(false), json).await,
        NotifyAction::Status { json } => return notify_switch(client, None, json).await,
        NotifyAction::List {
            group,
            all_groups,
            handled,
            json,
        } => {
            let group_id = if all_groups { None } else { group.or_else(|| env_non_empty(ENV_GROUP_ID)) };
            (
                RpcRequest::ListNotifications {
                    group_id,
                    include_handled: handled,
                },
                json,
                true,
            )
        }
        NotifyAction::Raise {
            kind,
            task,
            group,
            json,
            title,
            body,
        } => {
            let kind = NotificationKind::parse(&kind)
                .ok_or_else(|| anyhow!("invalid kind '{kind}' (expected info|decision)"))?;
            let task_id = task.or_else(|| env_non_empty(ENV_TASK_ID));
            let group_id = if task_id.is_some() { group } else { group.or_else(|| env_non_empty(ENV_GROUP_ID)) };
            if task_id.is_none() && group_id.is_none() {
                bail!("--task or --group is required outside an agstew task");
            }
            (
                RpcRequest::RaiseNotification {
                    group_id,
                    task_id,
                    kind,
                    title,
                    body: body.unwrap_or_default(),
                },
                json,
                false,
            )
        }
        NotifyAction::Resolve { ids, by, reason, json } => {
            let by = match by {
                Some(b) => NotificationHandler::parse(&b)
                    .ok_or_else(|| anyhow!("invalid --by '{b}' (expected user|steward)"))?,
                None if env_non_empty(ENV_TASK_ID).is_some() => NotificationHandler::Steward,
                None => NotificationHandler::User,
            };
            if by == NotificationHandler::Steward && reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
                bail!("--reason is required when Main (steward) marks a notification handled");
            }
            (RpcRequest::ResolveNotifications { ids, by, reason }, json, false)
        }
        NotifyAction::Reopen { ids, json } => (RpcRequest::ReopenNotifications { ids }, json, false),
    };
    let RpcResponse::Notifications { notifications } = client.request(&req).await? else {
        bail!("unexpected daemon response");
    };
    if listing && !json {
        if let RpcResponse::Settings { settings } = client.request(&RpcRequest::GetSettings).await? {
            if !settings.notifications_enabled {
                println!("notifications: off (nothing new is raised; `agstew notify on` turns them on)");
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string(&notifications)?);
    } else if listing && notifications.is_empty() {
        println!("(no notifications)");
    } else {
        for n in &notifications {
            println!("{}", format_notification_line(n));
        }
    }
    Ok(())
}

fn format_notification_line(n: &Notification) -> String {
    let mut line = format!(
        "#{}\t{}\t{}\tgroup={}\ttask={}\tsource={}\tage={}\ttitle=\"{}\"",
        n.id,
        n.status.as_str(),
        n.kind.as_str(),
        n.group_id,
        n.task_id,
        n.source.as_str(),
        format_age(n.created_at_ms),
        n.title
    );
    if let Some(by) = n.handled_by {
        line.push_str(&format!("\thandled_by={}", by.as_str()));
        if let Some(r) = &n.handled_reason {
            line.push_str(&format!("\treason=\"{r}\""));
        }
    }
    line
}

/// `agstew resume` (see `RESUME_AFTER_HELP`).
async fn run_resume(
    client: &mut UdsClient,
    list: bool,
    json: bool,
    yes: bool,
    groups: Vec<String>,
    tasks: Vec<String>,
    discard: bool,
) -> Result<()> {
    let (snapshot, error) = match client.request(&RpcRequest::ListRestorable).await? {
        RpcResponse::Restorable { snapshot, error } => (snapshot, error),
        other => bail!("unexpected daemon reply: {other:?}"),
    };
    if let Some(err) = error {
        bail!("{err}");
    }
    let Some(snap) = snapshot else {
        if json {
            println!("null");
        } else {
            println!("Nothing to restore: no session was left behind by a previous daemon.");
        }
        return Ok(());
    };
    if discard {
        client.request(&RpcRequest::DiscardRestorable).await?;
        println!("The saved session was archived under ~/.agstew/state/archive/ (not restored).");
        return Ok(());
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&snap)?);
        if list {
            return Ok(());
        }
    } else {
        print_restorable(&snap);
        if list {
            return Ok(());
        }
    }
    // Short task ids (`t3`) name a task of the snapshot when unique.
    let all: Vec<&str> = snap.groups.iter().flat_map(|g| g.tasks.iter().map(|t| t.id.as_str())).collect();
    let mut task_ids = Vec::new();
    for t in tasks {
        if all.contains(&t.as_str()) {
            task_ids.push(t);
            continue;
        }
        let hits: Vec<&&str> = all.iter().filter(|id| agstew_proto::short_task_id(id) == t).collect();
        match hits.as_slice() {
            [one] => task_ids.push(one.to_string()),
            [] => bail!("task {t} is not in the saved session"),
            _ => bail!("task id {t} is ambiguous; use the full id ({})", hits.iter().map(|s| **s).collect::<Vec<_>>().join(", ")),
        }
    }
    if !yes {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            bail!("not restored: pass --yes to restore without asking (or --discard)");
        }
        print!("Restore it? [y/N] ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Not restored (it stays available: `agstew resume`, or `agstew resume --discard`).");
            return Ok(());
        }
    }
    let resp = client
        .request(&RpcRequest::RestoreSnapshot {
            group_ids: (!groups.is_empty()).then_some(groups),
            task_ids: (!task_ids.is_empty()).then_some(task_ids),
            rows: None,
            cols: None,
        })
        .await?;
    let RpcResponse::Restored { groups, notes } = resp else {
        bail!("unexpected daemon reply: {resp:?}");
    };
    if groups.is_empty() {
        println!("Nothing was restored.");
    }
    for g in &groups {
        println!("restored {} \"{}\" ({} task(s))", g.id, g.name, g.tasks.len());
    }
    for n in notes {
        println!("  note: {n}");
    }
    if groups.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

fn print_restorable(snap: &agstew_proto::RestorableSnapshot) {
    println!(
        "Session saved {} ago (agstew {}) can be restored:",
        format_age(snap.saved_at_ms),
        snap.agstew_version
    );
    if !snap.origin.is_empty() {
        println!("{}", snap.origin);
    }
    for g in &snap.groups {
        println!("{}  \"{}\"  {}", g.id, g.name, g.dir);
        if let Some(c) = &g.conflict {
            println!("    ! {c}");
        }
        for t in &g.tasks {
            let agent = t.agent_label.as_deref().unwrap_or("shell");
            let mut extra = String::new();
            if t.worktree_missing {
                extra.push_str("  (worktree gone)");
            }
            if t.history_bytes > 0 {
                extra.push_str(&format!("  [{} KiB history]", t.history_bytes.div_ceil(1024)));
            }
            println!(
                "  {:<5} {:<24} {:<12} {}{}",
                agstew_proto::short_task_id(&t.id),
                t.title.chars().take(24).collect::<String>(),
                agent,
                t.plan,
                extra
            );
        }
    }
}

fn format_age(at_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let s = now.saturating_sub(at_ms) / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// Reconnect after the daemon dropped the connection (live restart), waiting up to ~20s.
async fn reconnect_daemon(socket_path: &Path) -> Result<UdsClient> {
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Ok(mut client) = UdsClient::connect(socket_path).await {
            if client.request(&RpcRequest::Ping).await.is_ok() {
                return Ok(client);
            }
        }
    }
    bail!("agstew daemon did not come back at {}", socket_path.display())
}

/// Live-restart the running daemon onto this binary (sessions kept). Returns `false` when no
/// daemon was running and a fresh one was started instead.
async fn live_restart_daemon(socket_path: &Path) -> Result<bool> {
    live_restart_daemon_onto(socket_path, None).await
}

/// Like [`live_restart_daemon`], re-exec'ing the daemon as `exe` (default: this binary).
async fn live_restart_daemon_onto(socket_path: &Path, exe: Option<&Path>) -> Result<bool> {
    let Ok(mut client) = UdsClient::connect(socket_path).await else {
        ensure_daemon(socket_path).await?;
        return Ok(false);
    };
    if client.request(&RpcRequest::Ping).await.is_err() {
        ensure_daemon(socket_path).await?;
        return Ok(false);
    }
    let exe = exe
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_exe().ok())
        .map(|p| agstew_core::shims::stable_agstew_exe(&p).to_string_lossy().to_string());
    match client.request_raw(&RpcRequest::LiveRestart { exe }).await {
        Ok(RpcResponse::Ok) => {}
        Ok(RpcResponse::Error { message }) => bail!(
            "the running daemon can't live-restart ({message}); it predates this feature. \
             Run `agstew restart` once (this closes all sessions); `agstew reload` works from then on."
        ),
        Ok(other) => bail!("unexpected daemon reply to live restart: {other:?}"),
        Err(err) => return Err(err.context("live restart request failed")),
    }
    drop(client);
    // The same process re-execs; wait for the new binary to serve the socket again.
    tokio::time::sleep(Duration::from_millis(150)).await;
    reconnect_daemon(socket_path).await?;
    Ok(true)
}

/// Says (never restores) when the previous daemon's session can be restored.
async fn print_restorable_hint(socket_path: &Path) {
    if let Ok(mut client) = UdsClient::connect(socket_path).await {
        if let Ok(RpcResponse::Restorable { snapshot: Some(s), .. }) =
            client.request(&RpcRequest::ListRestorable).await
        {
            let tasks: usize = s.groups.iter().map(|g| g.tasks.len()).sum();
            println!(
                "the previous session can be restored ({} WorkGroup(s), {tasks} task(s)): `agstew resume`. {}",
                s.groups.len(),
                s.origin
            );
        }
    }
}

struct ScreenshotArgs {
    actions: Vec<String>,
    group: Option<String>,
    size: String,
    format: ShotFormat,
    output: Option<PathBuf>,
    script: Option<PathBuf>,
    timeout: f64,
    title: Option<String>,
}

fn parse_size(s: &str) -> Result<(u16, u16)> {
    let (w, h) = s
        .split_once(['x', 'X'])
        .ok_or_else(|| anyhow!("--size must be COLSxROWS, e.g. 160x48"))?;
    let (w, h): (u16, u16) = (
        w.trim().parse().context("--size columns")?,
        h.trim().parse().context("--size rows")?,
    );
    if w < 20 || h < 8 {
        bail!("--size must be at least 20x8");
    }
    Ok((w, h))
}

/// Index of the WorkGroup named by `sel`: an id, a name, or a 1-based tab number.
fn resolve_group_index(groups: &[agstew_proto::WorkGroupInfo], sel: &str) -> Result<usize> {
    if let Some(i) = groups.iter().position(|g| g.id == sel) {
        return Ok(i);
    }
    if let Some(i) = groups.iter().position(|g| g.name == sel) {
        return Ok(i);
    }
    if let Ok(n) = sel.parse::<usize>() {
        if (1..=groups.len()).contains(&n) {
            return Ok(n - 1);
        }
    }
    let known: Vec<String> = groups
        .iter()
        .map(|g| format!("{} ({})", g.id, g.name))
        .collect();
    bail!("no WorkGroup {sel:?}; groups: {}", known.join(", "))
}

async fn run_screenshot(socket_path: &Path, a: ScreenshotArgs) -> Result<()> {
    use agstew_tui::drive::{parse_action, parse_script};
    use agstew_tui::{snapshot, HeadlessTui, Observe};

    let (w, h) = parse_size(&a.size)?;
    if !(a.timeout.is_finite() && a.timeout > 0.0) {
        bail!("--timeout must be a positive number of seconds");
    }
    // (label for error messages, action)
    let mut actions = Vec::new();
    if let Some(path) = &a.script {
        let text = if path.as_os_str() == "-" {
            std::io::read_to_string(std::io::stdin()).context("reading --script from stdin")?
        } else {
            std::fs::read_to_string(path)
                .with_context(|| format!("reading --script {}", path.display()))?
        };
        let parsed =
            parse_script(&text).map_err(|e| anyhow!("--script {}: {e}", path.display()))?;
        actions.extend(
            parsed
                .into_iter()
                .enumerate()
                .map(|(i, x)| (format!("--script action {}", i + 1), x)),
        );
    }
    for arg in &a.actions {
        actions.push((
            format!("`{arg}`"),
            parse_action(arg).map_err(|e| anyhow!(e))?,
        ));
    }
    let mode = if actions.iter().any(|(_, x)| x.is_input()) {
        Observe::Driven
    } else {
        Observe::ReadOnly
    };

    // Never bootstrap a daemon: a screenshot observes the one that is running.
    let alive = match UdsClient::connect(socket_path).await {
        Ok(mut c) => c.request(&RpcRequest::Ping).await.is_ok(),
        Err(_) => false,
    };
    if !alive {
        bail!(
            "agstew daemon is not running at {} (`agstew screenshot` never starts one)",
            socket_path.display()
        );
    }
    let mut tui = HeadlessTui::observe(socket_path, mode, w, h).await?;
    if tui.groups().is_empty() {
        bail!("the daemon has no WorkGroup to show");
    }
    if let Some(sel) = &a.group {
        let idx = resolve_group_index(tui.groups(), sel)?;
        tui.select_group(idx).await?;
    }

    let timeout = Duration::from_secs_f64(a.timeout);
    for (label, action) in &actions {
        if let Err(err) = tui.run_action(action, timeout).await {
            eprintln!("{}", tui.text());
            bail!("action {label} failed: {err:#}");
        }
    }
    if let Some(r) = tui.refused_requests().first() {
        // Defence in depth: the read-only observer never needs a state-changing request.
        bail!("internal error: a read-only screenshot tried to send {r}");
    }

    let buf = tui.buffer();
    let out = match a.format {
        ShotFormat::Text => snapshot::buffer_to_text(buf),
        ShotFormat::Ansi => snapshot::buffer_to_ansi(buf),
        ShotFormat::Svg => {
            let title = a.title.clone().unwrap_or_else(|| {
                let name = tui.active_group().map(|g| g.name.as_str()).unwrap_or("");
                format!("agstew — {name}")
            });
            snapshot::buffer_to_svg(buf, &title)
        }
    };
    match &a.output {
        Some(path) => {
            std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))?
        }
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(out.as_bytes())?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// How long `ensure_daemon` waits for a daemon to answer: covers a new daemon's wait for the
/// lock ([`agstew_server::lock::LOCK_WAIT`]) plus its start.
const DAEMON_START_WAIT: Duration = Duration::from_secs(15);
/// How long `stop` / `restart` wait for the daemon to save its final snapshot and let go of
/// its `daemon.lock`.
const DAEMON_STOP_WAIT: Duration = Duration::from_secs(30);

/// In an agstew pane whose own daemon serves `socket_path` ($AGSTEW_TASK_ID and
/// $AGSTEW_SOCKET set, naming this socket): that pane's task id.
fn pane_task_for_socket(socket_path: &Path) -> Option<String> {
    let task = env_non_empty(ENV_TASK_ID)?;
    let sock = env_non_empty(agstew_proto::ENV_SOCKET)?;
    agstew_server::same_socket_path(Path::new(&sock), socket_path).then_some(task)
}

/// Variables a daemon started from a pane or an agent session must not inherit: the pane's
/// identity (it would leak into the new daemon's panes), agent session ids and sandbox markers.
fn daemon_env_removals() -> Vec<String> {
    let mut keys: Vec<String> = [
        agstew_proto::ENV_SOCKET,
        ENV_GROUP_ID,
        ENV_TASK_ID,
        agstew_proto::ENV_PARENT_ID,
        agstew_proto::ENV_ROLE,
        "AGSTEW_GUIDE",
        "AGSTEW_SHIMS_DIR",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    keys.extend(agstew_core::agents::AGENT_SESSION_ENV_VARS.iter().map(|s| s.to_string()));
    keys.extend(std::env::vars_os().filter_map(|(k, _)| {
        let k = k.to_str()?;
        k.starts_with("CODEX_SANDBOX").then(|| k.to_string())
    }));
    keys
}

/// `$PATH` without the calling pane's shim directory (`$AGSTEW_SHIMS_DIR`), if it has one.
fn path_without_pane_shims() -> Option<String> {
    let shims = env_non_empty("AGSTEW_SHIMS_DIR")?;
    let path = std::env::var("PATH").ok()?;
    Some(path.split(':').filter(|p| *p != shims).collect::<Vec<_>>().join(":"))
}

/// Start `agstew daemon run` in the background: its own session (`setsid`: no controlling
/// terminal, no hang-up when the calling pane closes), without the pane / agent variables.
fn spawn_daemon(socket_path: &Path) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let stderr_target = open_daemon_stderr_file(socket_path)
        .map(Stdio::from)
        .unwrap_or_else(Stdio::null);
    let exe = agstew_core::shims::stable_agstew_exe(
        &std::env::current_exe().context("failed to locate current agstew executable")?,
    );
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--socket")
        .arg(socket_path)
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_target);
    for key in daemon_env_removals() {
        cmd.env_remove(key);
    }
    if let Some(path) = path_without_pane_shims() {
        cmd.env("PATH", path);
    }
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().context("failed to spawn background agstew daemon")
}

async fn daemon_answers(socket_path: &Path) -> bool {
    match UdsClient::connect(socket_path).await {
        Ok(mut client) => client.request(&RpcRequest::Ping).await.is_ok(),
        Err(_) => false,
    }
}

/// Connect to the daemon serving `socket_path` without ever starting one. When it cannot be
/// reached, the error says why like [`ensure_daemon`] does (an agstew pane of this socket, a
/// socket the caller may not reach, a daemon holding `daemon.lock`), so an agent sees
/// `cannot reach the agstew daemon socket`; `none` is the error for "no daemon runs".
async fn connect_running_daemon(socket_path: &Path, none: impl FnOnce() -> anyhow::Error) -> Result<UdsClient> {
    use agstew_server::lock::{lock_state, LockState};
    use agstew_server::SocketProbe;
    if let Ok(client) = UdsClient::connect(socket_path).await {
        return Ok(client);
    }
    let probe = agstew_server::probe_socket(socket_path);
    if let Some(task) = pane_task_for_socket(socket_path) {
        return Err(agstew_server::pane_daemon_unreachable_error(socket_path, &task, &probe_reason(&probe)));
    }
    match (lock_state(socket_path), &probe) {
        (LockState::Held(holder), _) => Err(agstew_server::lock_held_error(
            socket_path,
            holder.as_ref(),
            &probe_reason(&probe),
        )),
        (_, SocketProbe::Blocked(err)) => Err(agstew_server::blocked_socket_error(socket_path, err)),
        _ => Err(none()),
    }
}

/// What the last connect attempt said, for error messages.
fn probe_reason(probe: &agstew_server::SocketProbe) -> String {
    match probe {
        agstew_server::SocketProbe::Live => "the daemon did not answer".to_string(),
        agstew_server::SocketProbe::Stale(kind) => std::io::Error::from(*kind).to_string(),
        agstew_server::SocketProbe::Blocked(err) => err.to_string(),
    }
}

/// Make sure a daemon serves `socket_path`, starting one when none runs.
///
/// Never starts one when (1) this runs in an agstew pane of the daemon on this very socket
/// (it must be running; failing to reach it means a sandbox), (2) the socket exists but may
/// not be reached, or (3) a daemon holds the directory's `daemon.lock` (it is starting, or its
/// socket is unreachable): then it waits for that daemon or fails, leaving everything alone.
async fn ensure_daemon(socket_path: &Path) -> Result<()> {
    use agstew_server::lock::{lock_state, LockState};
    use agstew_server::SocketProbe;
    if daemon_answers(socket_path).await {
        return Ok(());
    }
    let probe = agstew_server::probe_socket(socket_path);
    if let Some(task) = pane_task_for_socket(socket_path) {
        return Err(agstew_server::pane_daemon_unreachable_error(socket_path, &task, &probe_reason(&probe)));
    }
    let lock = lock_state(socket_path);
    if let SocketProbe::Blocked(err) = &probe {
        return Err(match lock {
            LockState::Held(holder) => agstew_server::lock_held_error(socket_path, holder.as_ref(), err),
            _ => agstew_server::blocked_socket_error(socket_path, err),
        });
    }
    // A daemon that holds the lock (still starting) or accepts connections is waited for.
    let mut child = None;
    if !matches!(lock, LockState::Held(_)) && !matches!(probe, SocketProbe::Live) {
        auto_host_setup();
        child = Some(spawn_daemon(socket_path)?);
    }
    let deadline = std::time::Instant::now() + DAEMON_START_WAIT;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if daemon_answers(socket_path).await {
            return Ok(());
        }
        if let Some(c) = child.as_mut() {
            if let Ok(Some(status)) = c.try_wait() {
                child = None;
                // Exit 0: another daemon won the start; it is waited for like any other.
                if !status.success() {
                    let why = read_log_tail(socket_path, LogFileKind::Daemon, 40)
                        .into_iter()
                        .rev()
                        .find_map(|l| l.strip_prefix("Error: ").map(str::to_string))
                        .unwrap_or_default();
                    bail!(
                        "the agstew daemon for {} exited ({status}) instead of starting{}{why}",
                        socket_path.display(),
                        if why.is_empty() { "; see `agstew logs --daemon`" } else { ": " }
                    );
                }
            }
        }
    }
    match lock_state(socket_path) {
        LockState::Held(holder) => Err(agstew_server::lock_held_error(
            socket_path,
            holder.as_ref(),
            &probe_reason(&agstew_server::probe_socket(socket_path)),
        )),
        _ => bail!("timed out waiting for agstew daemon to start at {}", socket_path.display()),
    }
}

/// Wait until no daemon holds the lock (`Unknown`: cannot be checked, not waited on).
async fn wait_lock_released(socket_path: &Path, timeout: Duration) -> bool {
    use agstew_server::lock::{lock_state, LockState};
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if !matches!(lock_state(socket_path), LockState::Held(_)) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Remove a socket file only when it is provably stale: no daemon holds the lock and nobody
/// listens on it.
fn remove_stale_socket(socket_path: &Path) {
    use agstew_server::lock::{lock_state, LockState};
    if std::fs::symlink_metadata(socket_path).is_ok()
        && matches!(lock_state(socket_path), LockState::Free)
        && matches!(agstew_server::probe_socket(socket_path), agstew_server::SocketProbe::Stale(_))
    {
        let _ = std::fs::remove_file(socket_path);
    }
}

/// `ps` elapsed time `[[DD-]HH:]MM:SS` in seconds.
fn parse_etime(s: &str) -> Option<u64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let parts: Vec<u64> = rest.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (h, m, sec) = match parts.as_slice() {
        [m, s] => (0, *m, *s),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    Some(days * 86_400 + h * 3_600 + m * 60 + sec)
}

/// Before `stop --force` signals the pid named in `daemon.lock`, check that it is the lock
/// holder and an agstew daemon for this socket:
/// - the lock is held right now and the file still names this pid (not our own, not 1);
/// - `ps` shows the process, its command is `<…agstew…> --socket <the socket the lock file
///   names> daemon run …`, and that socket is the one asked for;
/// - the process started before the lock was taken (a reused pid would be younger).
fn verify_force_target(socket_path: &Path, holder: &agstew_server::lock::LockInfo) -> Result<()> {
    use agstew_server::lock::{lock_state, read_lock_info, LockState};
    let pid = holder.pid;
    let refuse = |why: String| anyhow!("refusing to signal pid {pid}: {why}. Nothing was stopped or removed.");
    if pid <= 1 || pid == std::process::id() {
        return Err(refuse("not a daemon pid".into()));
    }
    if !matches!(lock_state(socket_path), LockState::Held(_)) || read_lock_info(socket_path).map(|i| i.pid) != Some(pid) {
        return Err(refuse("it no longer holds daemon.lock".into()));
    }
    let out = std::process::Command::new("ps")
        .args(["-ww", "-o", "etime=", "-o", "args=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| refuse(format!("cannot run ps: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || text.is_empty() {
        return Err(refuse("no such process".into()));
    }
    let (etime, args) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
    let args = args.trim();
    let program = args.split_whitespace().next().unwrap_or("");
    let is_agstew = Path::new(program).file_name().is_some_and(|n| n.to_string_lossy().starts_with("agstew"));
    let socket_arg = format!("--socket {}", holder.socket);
    if !is_agstew || !args.contains(" daemon run") {
        return Err(refuse(format!("it is not an agstew daemon (`{args}`)")));
    }
    if !args.contains(&socket_arg) || !agstew_server::same_socket_path(Path::new(&holder.socket), socket_path) {
        return Err(refuse(format!("it does not serve {} (`{args}`)", socket_path.display())));
    }
    let now_ms = agstew_server::lock::LockInfo::current(socket_path).started_at_ms;
    let started_ms = parse_etime(etime).map(|s| now_ms.saturating_sub(s * 1000));
    if holder.started_at_ms > 0 && started_ms.is_some_and(|st| st > holder.started_at_ms + 2_000) {
        return Err(refuse("the process started after the lock was taken (a reused pid)".into()));
    }
    Ok(())
}

/// `stop --force` on a daemon that holds the lock but cannot be reached: SIGTERM (it saves
/// its final snapshot and removes its own socket), then wait for the lock.
async fn force_stop(socket_path: &Path, holder: Option<agstew_server::lock::LockInfo>) -> Result<()> {
    let holder = holder.ok_or_else(|| {
        anyhow!("daemon.lock is held but names no pid; nothing was stopped or removed (see `agstew logs --daemon`)")
    })?;
    verify_force_target(socket_path, &holder)?;
    // SAFETY: plain kill(2).
    if unsafe { libc::kill(holder.pid as libc::pid_t, libc::SIGTERM) } != 0 {
        bail!("could not signal pid {}: {}", holder.pid, std::io::Error::last_os_error());
    }
    println!("agstew: sent SIGTERM to the agstew daemon ({}).", holder.describe());
    if !wait_lock_released(socket_path, DAEMON_STOP_WAIT).await {
        bail!(
            "the agstew daemon (pid {}) still holds daemon.lock {}s after SIGTERM; its socket was left alone. Check `agstew daemon status`; `kill -9 {}` only if it hangs.",
            holder.pid,
            DAEMON_STOP_WAIT.as_secs(),
            holder.pid
        );
    }
    remove_stale_socket(socket_path);
    println!("agstew daemon stopped (--force). Its WorkGroups can be restored at the next start (`agstew resume`).");
    Ok(())
}

/// `agstew stop` / `restart` (`restart`: how the snapshot is labelled). The final snapshot
/// stays restorable unless `discard`. Returns once the daemon let go of its `daemon.lock`; a
/// socket file is only removed when no daemon holds the lock and nobody listens on it.
async fn stop_daemon(socket_path: &Path, restart: bool, discard: bool, force: bool) -> Result<()> {
    use agstew_server::lock::{lock_state, LockState};
    use agstew_server::SocketProbe;
    if let Ok(mut client) = UdsClient::connect(socket_path).await {
        let groups = match client.request(&RpcRequest::GetState { group_id: None }).await {
            Ok(RpcResponse::State { groups, .. }) => groups.len(),
            _ => 0,
        };
        // A daemon older than `StopDaemon` refuses it: stop it the old way (it then saves a
        // clean snapshot, offered as an `agstew stop`), and archive that ourselves on --discard.
        let mut legacy = false;
        if !matches!(client.request(&RpcRequest::StopDaemon { restart, discard }).await, Ok(RpcResponse::Ok)) {
            legacy = true;
            if let Ok(mut c) = UdsClient::connect(socket_path).await {
                let _ = c.request(&RpcRequest::Shutdown).await;
            }
        }
        // The final snapshot can take a while: wait for the lock, never remove what it holds.
        if !wait_lock_released(socket_path, DAEMON_STOP_WAIT).await {
            let who = match lock_state(socket_path) {
                LockState::Held(Some(h)) => h.describe(),
                _ => "pid unknown".into(),
            };
            bail!(
                "the agstew daemon ({who}) still holds daemon.lock {}s after being asked to stop (it may still be saving its final snapshot); its socket was left alone. Check again with `agstew daemon status`.",
                DAEMON_STOP_WAIT.as_secs()
            );
        }
        // A daemon without daemon.lock (older agstew): wait until it stops accepting.
        for _ in 0..30 {
            if UdsClient::connect(socket_path).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        remove_stale_socket(socket_path);
        if legacy && discard {
            if let Some(rt) = socket_path.parent() {
                let _ = agstew_core::reboot::discard_current(rt);
            }
        }
        println!("agstew daemon stopped.");
        if groups > 0 {
            if discard {
                println!("Its {groups} WorkGroup(s) were archived under ~/.agstew/state/archive/ (--discard): nothing will be offered.");
            } else {
                println!(
                    "Its {groups} WorkGroup(s) can be restored at the next start (the TUI asks; `agstew resume`). `{} --discard` keeps nothing.",
                    if restart { "agstew restart" } else { "agstew stop" }
                );
            }
        }
        return Ok(());
    }
    let probe = agstew_server::probe_socket(socket_path);
    match lock_state(socket_path) {
        LockState::Held(holder) if force => force_stop(socket_path, holder).await,
        LockState::Held(holder) => Err(agstew_server::lock_held_error(socket_path, holder.as_ref(), &probe_reason(&probe))),
        _ if matches!(probe, SocketProbe::Blocked(_)) => {
            let SocketProbe::Blocked(err) = probe else { unreachable!() };
            Err(agstew_server::blocked_socket_error(socket_path, &err))
        }
        _ => {
            remove_stale_socket(socket_path);
            println!("agstew daemon is not running.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod daemon_cli_tests {
    use super::*;

    #[test]
    fn ps_elapsed_times_parse() {
        assert_eq!(parse_etime("00:05"), Some(5));
        assert_eq!(parse_etime("12:34"), Some(754));
        assert_eq!(parse_etime("01:00:00"), Some(3600));
        assert_eq!(parse_etime("2-03:04:05"), Some(2 * 86_400 + 3 * 3600 + 4 * 60 + 5));
        assert_eq!(parse_etime("x"), None);
    }

    #[test]
    fn auto_started_daemons_drop_pane_and_sandbox_variables() {
        let keys = daemon_env_removals();
        for k in ["AGSTEW_TASK_ID", "AGSTEW_GROUP_ID", "AGSTEW_PARENT_ID", "AGSTEW_ROLE", "AGSTEW_GUIDE", "AGSTEW_SHIMS_DIR", "AGSTEW_SOCKET", "CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID"] {
            assert!(keys.iter().any(|x| x == k), "{k}");
        }
    }
}

#[cfg(test)]
mod update_lookup_tests {
    use super::*;

    #[test]
    fn versions_compare_as_semver() {
        use std::cmp::Ordering::*;
        let dev = "0.1.6-dev.12+g32d6278";
        assert!(version_newer("0.1.6", dev), "the release replaces its dev build");
        assert!(version_newer("v0.1.6", "0.1.6-dev.12+g32d6278.dirty"));
        assert!(!version_newer("0.1.5", dev), "the previous release is no upgrade");
        assert!(version_newer("0.1.7", dev));
        assert!(!version_newer("0.1.6-dev.3+gabc", dev));
        assert!(version_newer("0.1.6-dev.13+g0000000", dev));
        assert!(version_newer("0.1.10", "0.1.9"));
        assert!(!version_newer("0.1.5", "0.1.5"));
        assert_eq!(compare_versions("0.1.6+gaaa", "0.1.6+gbbb"), Equal, "build metadata ignored");
        assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), Less);
        assert_eq!(compare_versions("1.0.0-alpha.beta", "1.0.0-beta"), Less);
        assert_eq!(compare_versions("1.0.0-beta.2", "1.0.0-beta.11"), Less);
        assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0"), Less);
        assert!(is_dev_build(dev) && !is_dev_build("0.1.6") && !is_dev_build("0.1.6-rehearsal.1"));
    }

    #[test]
    fn token_is_only_sent_to_the_github_api_origin() {
        let tok = || Some("secret".to_string());
        assert_eq!(
            github_token_for(UPDATE_API_DEFAULT, tok(), None).as_deref(),
            Some("secret")
        );
        assert_eq!(
            github_token_for("HTTPS://API.GITHUB.COM/x", None, tok()).as_deref(),
            Some("secret")
        );
        // GH_TOKEN wins over GITHUB_TOKEN; blank tokens count as unset.
        assert_eq!(
            github_token_for(UPDATE_API_DEFAULT, Some("gh".into()), Some("github".into()))
                .as_deref(),
            Some("gh")
        );
        assert_eq!(
            github_token_for(UPDATE_API_DEFAULT, Some("  ".into()), None),
            None
        );
        for url in [
            "https://api.github.com.evil.example/repos/x",
            "http://api.github.com/repos/x",
            "https://github.com/Kralite/agstew/releases/latest",
            "https://mirror.example/api.github.com/latest.json",
            "file:///tmp/latest.json",
        ] {
            assert_eq!(github_token_for(url, tok(), tok()), None, "{url}");
        }
    }

    /// The token reaches the server as an `Authorization` header via curl's stdin (not argv), and
    /// the error/status path still works; a local listener stands in for api.github.com.
    #[test]
    fn http_get_sends_the_token_header_from_stdin() {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/latest", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let body = r#"{"message":"Bad credentials"}"#;
            let mut s = stream;
            write!(
                s,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            head
        });
        let reply = http_get(&url, Some("tok123"), true).unwrap();
        let head = server.join().unwrap();
        assert!(head.contains("Authorization: Bearer tok123\r\n"), "{head}");
        assert_eq!(reply.status, 401);
        assert_eq!(
            LookupError::from_reply(&reply).describe(0),
            "HTTP 401: Bad credentials"
        );
    }

    #[test]
    fn tag_is_parsed_from_the_release_redirect() {
        let t = |u: &str| tag_from_release_url(u);
        assert_eq!(
            t("https://github.com/Kralite/agstew/releases/tag/v0.2.0").as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(
            t("https://github.com/o/r/releases/tag/v1.2.3-rc.1?x=1").as_deref(),
            Some("v1.2.3-rc.1")
        );
        assert_eq!(
            t("https://github.com/o/r/releases/tag/v1/"),
            Some("v1".into())
        );
        assert_eq!(t("https://github.com/o/r/releases"), None);
        assert_eq!(t("https://github.com/o/r/releases/tag/"), None);
        assert_eq!(t("https://github.com/o/r/releases/tag/v1%20x"), None);
    }

    fn reply(status: u16, headers: &[(&str, &str)], body: &str) -> HttpReply {
        HttpReply {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.into(),
            redirect_url: String::new(),
            effective_url: String::new(),
        }
    }

    #[test]
    fn rate_limits_are_recognised_and_described_with_their_reset() {
        let now = 1_000_000_000; // 01:46:40 UTC
        let e = LookupError::from_reply(&reply(
            403,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "1000002400"),
            ],
            r#"{"message":"API rate limit exceeded for 1.2.3.4."}"#,
        ));
        assert!(matches!(
            e,
            LookupError::Http {
                rate_limited: true,
                reset_at: Some(1_000_002_400),
                ..
            }
        ));
        assert_eq!(
            e.describe(now),
            "HTTP 403 rate limit exceeded, resets at 02:26 UTC (in ~40 min)"
        );
        // Secondary limits: 403 with a "rate limit" message, or 429 with Retry-After.
        let e = LookupError::from_reply(&reply(
            403,
            &[],
            r#"{"message":"You have exceeded a secondary rate limit"}"#,
        ));
        assert!(matches!(
            e,
            LookupError::Http {
                rate_limited: true,
                ..
            }
        ));
        let e = LookupError::from_reply(&reply(429, &[("retry-after", "30")], "<html>"));
        assert_eq!(
            e.describe(now),
            "HTTP 429 rate limit exceeded, retry after 30s"
        );
        // A plain 403/404 is not a rate limit.
        let e = LookupError::from_reply(&reply(404, &[], r#"{"message":"Not Found"}"#));
        assert_eq!(e.describe(now), "HTTP 404: Not Found");
        let e = LookupError::from_reply(&reply(403, &[("x-ratelimit-remaining", "12")], "{}"));
        assert!(matches!(
            e,
            LookupError::Http {
                rate_limited: false,
                ..
            }
        ));
    }

    #[test]
    fn curl_outcome_does_not_trust_a_zero_exit_alone() {
        let refused = "curl: (7) Failed to connect to 127.0.0.1 port 1 after 1 ms: Could not connect to server";
        // macOS 27's curl 8.14 with `--retry`: exit 0, http_code 000, the error only on stderr.
        assert_eq!(
            curl_outcome(true, "000", refused, "http://127.0.0.1:1/x"),
            Err(refused.to_string())
        );
        // A `curl: (N)` line on stderr is an error even with a status code.
        assert!(curl_outcome(true, "200", refused, "https://a/b").is_err());
        // 000 / missing / garbage without any stderr: a network error, never HTTP 200.
        for code in ["000", "", "abc"] {
            let e = curl_outcome(true, code, "", "https://a/b").unwrap_err();
            assert!(e.contains("no HTTP response"), "{code}: {e}");
        }
        assert_eq!(
            curl_outcome(false, "000", "", "https://a/b"),
            Err("curl failed".into())
        );
        assert_eq!(curl_outcome(false, "000", refused, "https://a/b"), Err(refused.into()));
        // Real statuses pass through; only file:// maps 000 to 200.
        assert_eq!(curl_outcome(true, "404", "", "https://a/b"), Ok(404));
        assert_eq!(curl_outcome(true, "000", "", "file:///x/latest.json"), Ok(200));
        assert!(curl_outcome(true, "000", "curl: (37) Couldn't open file /x", "file:///x").is_err());
        // Warnings that are not curl errors do not count.
        assert_eq!(curl_error_line("Warning: Problem : timeout. Will retry"), None);
        assert_eq!(curl_error_line("x\n curl: (22) The requested URL returned error: 404"), Some("curl: (22) The requested URL returned error: 404"));
        assert_eq!(curl_error_line("curl: (x) nope"), None);
    }

    #[test]
    fn final_error_hints_match_the_cause() {
        let now = 1_000_000_000;
        let limited = LookupError::Http {
            status: 403,
            rate_limited: true,
            reset_at: Some(1_000_002_400),
            retry_after: None,
            detail: String::new(),
        };
        let net = LookupError::Network {
            detail: "curl: (6) Could not resolve host: github.com".into(),
        };
        let msg = release_lookup_error(
            &[
                ("GitHub API", "https://api".into(), limited.clone()),
                ("release page", "https://page".into(), net.clone()),
            ],
            TokenUse::None,
            false,
            now,
        )
        .to_string();
        assert!(
            msg.contains("GitHub API (https://api): HTTP 403 rate limit exceeded"),
            "{msg}"
        );
        assert!(
            msg.contains("release page (https://page): network error: curl: (6)"),
            "{msg}"
        );
        assert!(
            msg.contains("resets at 02:26 UTC") && msg.contains("GH_TOKEN or GITHUB_TOKEN"),
            "{msg}"
        );
        assert!(msg.contains("HTTPS_PROXY"), "{msg}");

        let one = |e: &LookupError, token| {
            release_lookup_error(&[("GitHub API", "a".into(), e.clone())], token, false, now)
                .to_string()
        };
        let msg = one(&limited, TokenUse::Sent);
        assert!(msg.contains("quota is used up too"), "{msg}");
        // A token configured for a non-GitHub API override was withheld: say so instead of
        // telling the user to set one.
        let msg = one(&limited, TokenUse::Withheld);
        assert!(
            msg.contains("only sent to https://api.github.com/") && !msg.contains("set GH_TOKEN"),
            "{msg}"
        );

        let msg = release_lookup_error(
            &[
                ("GitHub API", "a".into(), net.clone()),
                ("release page", "b".into(), net.clone()),
            ],
            TokenUse::None,
            false,
            now,
        )
        .to_string();
        assert!(
            msg.contains("could not be reached") && !msg.contains("rate"),
            "{msg}"
        );

        let msg = release_lookup_error(
            &[("GitHub API", "a".into(), net)],
            TokenUse::None,
            true,
            now,
        )
        .to_string();
        assert!(msg.contains("set AGSTEW_UPDATE_LATEST_URL"), "{msg}");

        let bad = LookupError::Http {
            status: 401,
            rate_limited: false,
            reset_at: None,
            retry_after: None,
            detail: "Bad credentials".into(),
        };
        let msg = release_lookup_error(
            &[("GitHub API", "a".into(), bad)],
            TokenUse::Sent,
            true,
            now,
        )
        .to_string();
        assert!(msg.contains("rejected GH_TOKEN/GITHUB_TOKEN"), "{msg}");
    }
}

# TUI Two-Zone Dynamic Layout, Drag and Keybinding Spec

English | [简体中文](./tui-and-layout_zh.md)

This document describes the view zones of `agstew-tui`, the width-based wrapping card flow, top/bottom Split panes in the lower zone, drag-to-resize rules, and keyboard and mouse bindings.

---

## 1. Three-Layer UI Structure

1. **Top bar (WorkGroup Tabs)**: a WorkGroup has **no fixed directory** — it follows its Main terminal's live working directory (`cd` in Main and new subtasks, worktrees and the status bar follow; cards show each task's live directory). Creating a group only asks for a name; its Main starts in the current group's Main directory. The top-left brand shows the version of the running TUI binary (`agstew v0.1.4`); when the bar is too narrow for it and every group tab, it falls back to plain `agstew`. Shows one tab per work group (group name and its notification marker, `●` or `!N`, see below) plus a `[+]` button to create a new group; **the top-right corner holds the notification bell `🔔 N` and an icon-only Detach button `⎋`** (solid background; a click is equivalent to `Ctrl-b q` and exits the TUI while background sessions keep running).
   - **The bottom-right corner of the status bar** provides two solid-background buttons: **`? Shortcuts`** (shortcut `?` / `F1`) and **`⚙ Settings`** (shortcut `S` / `F2`; lets you switch the **color theme** — `Slate` (periwinkle blue · amber on slate gray, default), `Ocean` (blue · coral), `Violet` (purple · mint), `Dusk` (blue · orchid), `Classic` (cyan · magenta), `Mono`; each pairs a main hue with a contrasting accent, which recolors agstew's own borders, titles, buttons and popups — the idle threshold for the `RUN -> IDLE` activity status (`0.8s` / `1.8s` default / `3s` / `5s`), the mouse-wheel policy for TUI apps inside panes, the auto-copy-on-select toggle, **Pin New Tasks by Default**, **Notifications** (on / off, see below), **Save Screen History** (on by default: each session's screen history is saved for a restore after a reboot; off deletes what was saved), **Main: Delegation Reminder Per Turn** (on by default: one delegation reminder line with each prompt sent to Main, see [coordination](./coordination-and-agents.md)), and a *Clear Active Text Selection* action; `↑`/`↓` select a row, `←`/`→` or `Enter` change it. Theme, idle threshold, pin default, the notifications switch and the delegation reminder are stored in the Daemon, shared by every TUI client and kept in `~/.agstew/settings.json`, so they survive `agstew reload`, a daemon restart and upgrades; the wheel and copy toggles apply to the current TUI session). The button for the currently open panel is highlighted.
   - **Left of the status bar**: the mode badge (`NORMAL` / `TERMINAL`), then the group directory (or a status message), and the key hint (`Ctrl-b q Detach` / `Ctrl-\ Normal`) next to the buttons. When the bar is narrow the directory is shortened like on cards (`~` for your home, cut from the left as `…/parent/dir` so the leaf stays visible; status messages are cut at the end) and always keeps at least one blank column before the hint; when even 12 columns of directory no longer fit, the hint is dropped first. Widths are measured in display columns, so CJK and emoji paths line up too.
   - **Dialogs and right-click menus are floating overlays**: their own dark background plus a bottom-right drop shadow; while a dialog is open the background is dimmed, so a popup in the center of the screen is obvious at a glance.
2. **Upper zone (task card zone · `CardGridLayout`)**
   - Card borders stay as clean, unobstructed lines. **The title sits on the first line inside the box, left-aligned** (`🏠 t1 · Main` or `t2 · worker`), and **the top-right of the box holds two buttons**:
     1. **Pin status button**: shows a **dim dot `○`** when unpinned, a **magnifier `🔍`** while temporarily previewed, and a **pin `📌`** when pinned; a click toggles Pin / Unpin directly (the main task is marked by the `🏠` before its title);
     2. **Close button `✕`**: a click opens a **confirmation dialog** (click `[ Confirm ]` / `[ Cancel ]`, or press `Enter/y` to confirm and `Esc/n` to cancel; closing the main task card asks you to confirm closing the entire work group).
   - Below the title each card has three more lines (every card is the same height, 4 lines inside the box). **Line 2 is the task's working directory path** and gets the whole row (`$HOME` is abbreviated to `~`; when very narrow, it is left-truncated to keep the trailing directory name; tasks with a dedicated worktree get a `⎇ <name>` marker in front). **Line 3 is the run status followed by the agent running the task**, e.g. `● IDLE · Claude Code` — a human-friendly name such as `Claude Code`, `Codex`, `Antigravity` or `OpenCode` (a custom adapter shows its `display_name`, falling back to its `id`); it follows agents started by typing their command in a shell pane. A plain shell with no agent shows only the status (`▶ RUN`), without a trailing separator; the label is truncated with `…` when the card is narrow and dropped when fewer than 6 columns remain after the status. **Line 4 is the most recent command / activity** — the task's `summary`: its launch command at first, then the latest `agstew card --summary`, `report` message or line sent with `agstew send`; it stays blank (the card keeps its height) when there is none. On a short terminal the 4th line is dropped first; shorter still, a card falls back to its title plus one `status path` line.
   - **Notification markers**: a group's tab shows a red `●` when it has open *info* notifications and a bold red `!N` when it has N open *decisions* (when both apply, only `!N` is shown); the card of the task a notification is about shows the same marker (`●` or `!`) before its title. The markers come from notifications only: viewing or switching to a group never clears them, a blocked task by itself no longer shows `!N`, and terminal output, redraws and `agstew reload` never set them. The bell `🔔 N` left of `⎋` counts the open notifications of every group (no number when there are none): red background while any decision is open, red text with infos only, grey otherwise. Click it (or press `m` / `F3`) to open the notification center. Notifications live in the daemon, so every attached TUI shows the same ones and they survive detach and `agstew reload`. On a full tab bar the marker is dropped before it could push a group name off. **When notifications are turned off** (Settings, `o` in the center, or `agstew notify off`; one switch for every group), no tab or card shows a marker and the bell becomes a muted `🔕` without a count; it still opens the center. (Agents' own unread mailbox counts are not shown in the TUI; `agstew status` / `agstew inbox` still report them.)
   - **Notification center** (`m` / `F3` / click `🔔`; `m`, `F3`, `Esc`, `q`, a click outside it or on `🔔` again closes it): two pages, `Open (N)` and `Handled`. Open notifications are grouped by WorkGroup in tab order, decisions first; the Handled page lists the most recently handled first, with who handled it and why. The full text of the selected notification is shown under the list (`PgUp` / `PgDn`, `J` / `K` or the wheel over it scroll). Keys: `↑` / `↓` (`k` / `j`, `Home` / `End`, `g` / `G`) select; `Enter` switches to the group and selects and focuses the task (its pinned pane, otherwise the preview); `Space` marks the selected one handled; `a` marks every open info handled (decisions are untouched); `Tab` or `←` / `→` switch pages; `u` reopens (on the Handled page, or one you just handled); `o` turns notifications off or on for every group (the key hint names which, and the `🔔 On` / `🔕 Off` switch right of the page tabs does the same on a click). Turned off, nothing new is raised and every marker is hidden; the notifications already open are kept, still listed here under an `off` note, and can still be handled; they show again once turned on, while what happened in between is not raised later. Mouse: click a page tab; click a row to select it and the selected row again to go to its task; the wheel over the list moves the selection. **An info counts as handled once you have seen it**: selecting it (its full text is then on screen) or going to its task marks it handled by you. It stays in the list, dimmed with `✓`, until you leave the page, so `u` can undo it. A decision is only handled explicitly. Going to a notification whose task was closed takes you to the group's Main with a `Task … was closed` notice. `agstew screenshot` never marks anything handled by showing it. On a small screen the popup shrinks to fit, and below 8 × 30 cells it shows `Window too small · Esc`. What raises a notification, and the `agstew notify` CLI: [coordination-and-agents.md](./coordination-and-agents.md#notifications-for-the-user).
   - A **`＋ New Task` empty card** always sits at the end of the grid (left-click opens the new-task panel; right-click offers one-click quick creation of a Shell / Claude / Antigravity / Codex / OpenCode subtask).
   - **Smart routing on card click (temporary preview vs. jump to pinned session)**:
     - Clicking an **unpinned** task card shows its live terminal output in the lower zone's **temporary preview pane (`🔍 Preview`)** (subsequent clicks on other unpinned cards reuse the same preview pane instead of piling up columns; click the `Pin` button at the top right of the preview pane to turn it into a persistent pinned column, or `✕` to dismiss the preview).
     - Clicking a **pinned** task card switches to its page and moves focus straight to that card's pinned session pane.
   - **Single ordered card flow, wrapped by width**: all cards (including the trailing `＋ New Task`) form one ordered sequence, **1 row by default**. When a row is full, cards wrap to a 2nd row; at most 2 rows are visible at once, and further rows can be scrolled with `,` / `.` or the mouse wheel (the title shows `rows a-b/N ▲▼`). Manually dragging out new rows or remembering the row count is no longer supported.
   - **Default title for new tasks**: `worker` (the agent name for quick creation, e.g. `claude`); no `-N` suffix is appended anymore (cards already carry IDs such as `t3`).
   - **Drag to reorder**:
     - Drag a card onto the left/right half of another card to insert it before/after that card; drop it on empty space in a row (including the `＋ New Task` position) to place it at the end of that row.
     - You can drag a card from the upper zone straight into the lower zone to Pin it or merge it directly into a top/bottom Split pane.
     - **Drop-target indicator line**: while dragging, a yellow vertical line (the insertion point) is drawn live at the expected drop position and disappears on release; the bottom status bar shows `DROP · <drop target description>` in sync.
3. **Lower zone (session and temporary preview zone · `Vec<SessionColumn>` + `preview_task_id`)**
   - Renders all **pinned** native PTY terminal columns, plus the single active **temporary preview pane** (`🔍 Preview`, its border drawn in the theme's preview accent color, italic when focused). Tasks **you create** (TUI new-task panel / right-click / `+`, or `agstew spawn` from an outside terminal) are pinned by default — from the TUI as the last column of the page being viewed, from the CLI on the last page — per the **"Pin New Tasks by Default"** setting (Settings, on by default, stored in the Daemon). Subtasks **spawned from inside a task** (an agent running `agstew spawn`, i.e. `$AGSTEW_TASK_ID` is set) stay **unpinned** and can be previewed by clicking their card. The new-task panel's Pin checkbox and `agstew spawn --pin` / `--no-pin` override per task; an explicit split position (`Split Right/Down`) always pins.
   - **Pane title icons**: the main task session uses **`🏠`** (home), the temporary preview uses **`🔍 Preview`**, and other pinned sessions use **`📌`**.
   - **Right-click context menus** (short labels, ordered by frequency of use, destructive actions last; actions a single click already performs, such as "open preview / focus session", are not repeated):
     - **WorkGroup tab**: `New Task…`, `Rename…`, `Close Group`.
     - **`＋ New Task` card**: `Claude`, `Codex`, `Antigravity`, `OpenCode`, `Shell` (one-click creation), `Custom…` (opens the full new-task panel).
     - **Task card**: `Pin` / `Unpin`, `Rename…`, `Close` (`Close Group` for the main task).
     - **Session pane**: `Copy` (shown first, only when the pane has selected text), `Split Right`, `Split Down` (create a new Shell subtask in a new column to the right of the current column / directly below the current pane, adding a matching card; on the preview pane, the preview is pinned first), `Pin` / `Unsplit` / `Unpin`, `Rename…`, `Close` (`Close Preview` for the preview pane).
   - **Pane header buttons**: the preview pane shows `Pin` and `✕` (close preview); pinned panes show `Unpin` and `✕` (close the task after confirmation; for the main task, close the group).
   - **Session pages (no horizontal scrolling)**: the lower zone shows one **page** at a time and every column of that page fills the width. Newly pinned sessions are appended to the page you are viewing. Switch pages with `[` / `]` or by clicking the page numbers in the `Sessions` title (shown when there is more than one page).
   - **Page layout popup**: press `w` or click `▦ Layout` in the `Sessions` title. Every page is drawn as a box with its sessions as mini boxes to scale (task id and title in the middle), plus a dashed box on the right for a new page. Drag a mini box onto another one's top/bottom half to split with it, onto its left/right edge to insert a column, onto a page's empty space to append to that page, or onto the dashed box to create a new page; a highlight line previews the drop. Clicking the dashed box opens a fresh empty page — pinning a task or dropping a session there makes it a real page. Click a page (or a session) to open it. Borders can't be resized in the popup. CLI equivalent: `agstew layout move-session --page`.
   - **In-column top/bottom Split and drag arrangement**:
     - Any column may contain multiple vertically stacked panes (`panes.len() >= 2`), split by height, with each PTY's `rows x cols` synced automatically.
     - Left-click and drag a pane by its **title text** (cards: the icon + title in the top-left corner). Only that area starts a move; borders and junctions only resize, and the rest of a box does neither:
       - Dropping on the **left / right edge of a target column (about 20% of its width each)**: inserts it as a standalone full-height column or reorders columns left/right (if it was inside a Split, it is pulled out and restored to full height);
       - Dropping on the **top / bottom half of a target pane**: merges it into that column as a **top/bottom Split pane**, or reorders panes vertically within a column of stacked panes.
       - A **drop indicator line** is shown live while dragging: inserting a new column → a vertical line at the target column's left/right edge; top/bottom Split → a horizontal line on the target pane's top/bottom border; it disappears on release.
   - **Drag borders to resize**: drag the vertical border between two adjacent columns (including the temporary preview column) left/right to adjust column width; drag the horizontal border between two Split panes in the same column up/down to adjust height (the title bar row is still used to drag the pane itself). Ratios are stored in the Daemon (`SessionColumn.weight` / `PaneSlot.weight`) and PTY sizes sync automatically; the CLI equivalent is `agstew layout resize`.
   - **Default size of a dropped box**: a box dropped beside others in a row takes the width of the narrowest column on that page, and one stacked into a column takes the height of the shortest pane there; the existing boxes shrink in proportion, so ratios you tuned are kept. Dropping into a single-box row/column splits it 50/50. Removing a box lets the rest grow back in proportion. Rendering never makes a column narrower than 12 cells or a pane shorter than 4 rows while they fit (otherwise space is split evenly).
   - **Main window accent**: the Main (steward) pane border and card use their own accent — the theme accent's complement (hue + 180°), tuned to stay readable but not glaring on dark and light terminals — and follow theme changes.
4. **Restore dialog (after a reboot)**: when the daemon has no WorkGroup and the previous daemon left WorkGroups (however it ended: the computer restarted, a crash, `kill -9`, `agstew stop`, `agstew restart`; not after `--discard`), the TUI asks before it creates its first group. The title and the first line say how and when it ended: *Restore the session from before the restart?* after a reboot or crash, *Restore the session you stopped with `agstew stop`?* / *… closed with `agstew restart`?* after a deliberate stop, with e.g. "You stopped it with `agstew stop` at 2026-12-11 14:03 (not a crash)." Each WorkGroup and its tasks are listed with a checkbox (all checked) and what restoring does for each one (`resume Claude Code session 1a2b3c4d`, `shell; reopen \`less notes.txt\``, `shell; \`make deploy\` typed at the prompt, not run`, `start OpenCode afresh …`, `(worktree gone)`, the saved history size). Keys: `↑` / `↓` (`k` / `j`) move, `Space` toggles a group (all its tasks) or a task (checking a worker also checks its Main), `a` all / none, `Enter` restores what is checked, `d` does not restore (the snapshot is moved to `~/.agstew/state/archive/`), `Esc` / `q` decides later (`agstew resume` still can: new groups are numbered after the saved ones). Without a restore the usual first group is created afterwards. A group whose id is in use is shown without a checkbox. Restored cards show `↻ RESTORED` and what was done in place of the summary until the task reports or gets input; what could not be brought back (a `blocked` question, a gone worktree, an agent started afresh) is also in the notification center. Details: [architecture.md](./architecture.md#restore-after-a-reboot-reboot-snapshot).

---

## 2. Dual-Mode Input and Keybinding Reference

### `Normal` navigation/coordination mode (default)

Commands that change layout or create / close / rename things sit behind the tmux-style **`Ctrl-b` prefix** (press `Ctrl-b`, release, then the key), so stray typing in `Normal` mode can't break anything; pressing such a key without the prefix only shows a `Use Ctrl-b …` hint. Prefix commands also work in `TerminalFocus` mode. Navigation keys stay single-key.

| Key / Mouse | Action |
|---|---|
| `Tab` / `Shift+Tab` / `1..9` / click a tab | Switch the top WorkGroup tab |
| `Ctrl-b g` / `Ctrl-b G` | Create a work group / rename the current work group |
| `h` `j` `k` `l` or arrow keys | Move the selection in the upper-zone task card grid |
| `Ctrl-b H` / `Ctrl-b L` | Move the selected card one position earlier / later in the card sequence |
| `Ctrl-b K` / `Ctrl-b J` | Move the selected card one full row earlier / later (based on the current cards per row) |
| `,` / `.` (or mouse wheel over the card zone) | Scroll the card zone up / down when there are more than 2 rows of cards |
| `Ctrl-b p` | Pin / Unpin the selected task card to the lower zone |
| `Ctrl-b r` | Rename the selected task card (opens a rename dialog) |
| In any text field (rename, new group, new task) | `←`/`→` move the cursor, `Home`/`End` (or `Ctrl-A`/`Ctrl-E`) jump, `Backspace`/`Delete` remove before / under the cursor, `Ctrl-U`/`Ctrl-K` clear to start / end; typing inserts at the cursor |
| `Ctrl-b c` (or `Ctrl-b n`) | Open the new-subtask panel (title, agent, launch command / prompt, a **Git Worktree checkbox** — only when checked do you enter a name, prefilled from the title, which creates branch `agstew/<name>` in an isolated directory — and whether to Pin immediately) |
| `Ctrl-b x` | Close the selected task after a confirmation dialog (for a task with a worktree, the dialog also offers to remove it); on the main task it asks to close the whole work group |
| `[` / `]` (or click a page number) | Previous / next session page |
| `w` (or click `▦ Layout`) | Open the page layout popup (drag sessions across pages; `←`/`→` switch page; `Esc` closes) |
| `{` / `}` | Cycle focus between the session panes in the lower zone (pinned panes and the preview) |
| `Ctrl-b s` / `Ctrl-b u` | Add the selected task as a lower Split pane of the focused column (pins it if there are no columns yet) / pull the current Split sub-pane out into a standalone full-height column |
| `Ctrl-b <` / `Ctrl-b >` | Move the focused session column left / right |
| `?` or `F1` / `S` or `F2` | Open the **Shortcuts** panel / open the **Settings** panel |
| `m` or `F3` (or click `🔔`) | Open / close the **notification center** (see the top bar above); inside it `o` turns notifications off / on |
| `PgUp` / `PgDn` / `End` (or mouse wheel inside a pane) | Scroll the current session's 5000-line scrollback buffer (if the pane is running a TUI app that enables mouse reporting, the wheel is forwarded to that app by default; hold `Shift+wheel` to force-scroll the outer scrollback) |
| Left-click and drag inside a pane's content area | Native single-pane text selection; on mouse release it is copied to the system clipboard automatically (`pbcopy`, `wl-copy` or `xclip`, falling back to OSC 52; over SSH it uses OSC 52 so the text lands in your **local** clipboard, wrapped for tmux; can be turned off in Settings) |
| `Cmd+C` / `Ctrl+Shift+C` (when a selection exists) / right-click the selection → `Copy` | Copy the current selection to the system clipboard (also works in `TerminalFocus` mode; without a selection the keys pass through as usual, and plain `Ctrl+C` is never intercepted) |
| Click a picture in a pane (press and release without dragging) | Open it in the picture overlay: wheel / `+` `-` zoom, drag / arrows pan, `0` fit, background buttons or `b`, `Esc` / `[✕]` / a click outside close ([details](#picture-overlay-agstew-show-or-a-click-on-a-picture)) |
| `Enter` or `i` (or click the terminal content area) | Enter **`TerminalFocus` passthrough mode** for the focused pane |
| `Ctrl-b` then `q` (or `d`) | Detach and exit the TUI (the background Daemon and all sessions keep running). tmux-style prefix, so a stray `q` never quits; works in `TerminalFocus` too. Any other key after `Ctrl-b` cancels |

### `TerminalFocus` passthrough mode

| Key | Action |
|---|---|
| `Ctrl-\` or `Ctrl-g` | Leave passthrough mode and return to `Normal` navigation/coordination mode |
| `Ctrl-b` then a prefix key | Same prefix commands as in `Normal` mode, e.g. `q` / `d` detaches the TUI (`Ctrl-b Ctrl-b` sends a literal `Ctrl-b` to the terminal) |
| `Shift+PgUp` / `Shift+PgDn` | Scroll the focused session's scrollback without leaving passthrough mode |
| `Cmd+C` / `Ctrl+Shift+C` (when a selection exists) | Copy the selection instead of sending the key |
| All other keys and key combinations | Encoded as standard xterm/VT100 plus Kitty CSI-u extended modifier sequences (supports passing through `Cmd+Enter`, `Ctrl+Enter`, `Shift+Enter`, `Alt+Enter`, etc.) and written directly to the focused task's PTY |

### Terminal emulator `Cmd+C` notes

The TUI enables mouse capture, so selections are drawn by `agstew` itself and the host terminal has no selection of its own. Most macOS terminals bind `Cmd+C` to "copy the terminal's own selection" by default and swallow the keystroke, so it never reaches `agstew`. Workarounds:

- Copy-on-mouse-release and right-click selection → `Copy` are enabled by default; both work in any terminal.
- **WezTerm**: in `wezterm.lua`, enable the kitty keyboard protocol and have `Cmd+C` pass through to the application when the host has no selection:

  ```lua
  config.enable_kitty_keyboard = true
  config.keys = {
    { key = 'c', mods = 'SUPER', action = wezterm.action_callback(function(window, pane)
        if window:get_selection_text_for_pane(pane) ~= '' then
          window:perform_action(wezterm.action.CopyTo 'Clipboard', pane)
        else
          window:perform_action(wezterm.action.SendKey { key = 'c', mods = 'SUPER' }, pane)
        end
      end) },
  }
  ```
- **Ghostty**: `keybind = performable:cmd+c=copy_to_clipboard`; **kitty** passes it through by default.
- Hold `Shift` (WezTerm / kitty) or `Option` (iTerm2) while dragging to bypass mouse capture and use the terminal's native selection.

### Terminal modes and restoring them

While it runs, the TUI turns on raw mode, the alternate screen, mouse reporting (`?1000` / `?1002` / `?1003` any-motion / `?1015` / `?1006` SGR), the kitty keyboard flags (`CSI > 1 u`) and hides the cursor. It does not enable bracketed paste or focus events. Every catchable exit turns all of them off again:

| How the TUI ends | What happens |
|---|---|
| `Ctrl-b q` / `⎋` detach, an error (a failed draw, stdout gone) | restored on the way out |
| panic | restored by the panic hook before the crash report |
| `SIGHUP` (terminal closed, ssh session hung up), `SIGTERM`, `SIGINT`, `SIGQUIT` | restored, then the signal is re-raised, so the exit status still names it; if the TUI is stuck waiting on the daemon, a watchdog restores after 1.5 s |
| `SIGTSTP` (`kill -TSTP`; `Ctrl-Z` is an ordinary key in raw mode) | restored, the process stops; on `SIGCONT` (`fg`) every mode is turned on again and the screen redrawn |
| daemon stopped, restarted or upgraded | the TUI does not exit; it reconnects |

Two cases cannot be fixed by `agstew`: `SIGKILL` (`kill -9`) gives the process no chance to run, and when an ssh connection drops while the TUI runs on the remote host, the restore bytes never reach your local terminal, which keeps reporting mouse motion (moving the mouse prints `35;22;2M35;23;3M…` at the prompt). Fix the terminal by hand:

```bash
printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l\e[?1015l\e[?1049l\e[?25h'   # mouse, alt screen, cursor
reset                                                                    # or a full terminal reset
```

`agstew` has no command for this on purpose: the terminal that needs it is often the local one, where `agstew` may not be installed, and `reset` works everywhere. To make your shell clean up after any program automatically, zsh users can add a prompt hook to `~/.zshrc` (it only runs when the prompt is drawn, so programs that use the mouse are unaffected):

```zsh
autoload -Uz add-zsh-hook
_mouse_reporting_off() { printf '\e[?1000l\e[?1002l\e[?1003l\e[?1006l\e[?1015l' }
add-zsh-hook precmd _mouse_reporting_off
```

### Picture overlay (`agstew show`, or a click on a picture)

Panes cannot display images: their output goes through a virtual screen that the TUI redraws, so inline-image escape sequences (iTerm2, kitty, sixel) are dropped, and their PTYs report no pixel size (`wezterm imgcat` says "no size information"). `agstew show <file>`, run in any pane, asks the daemon to have every attached TUI open a preview instead: a centered overlay (about 80% of the screen) titled with the file name and a close button `[✕]`, the image scaled to fit (never upscaled, except a converted file such as SVG, which is rendered at the overlay's pixel size), a row of background buttons and the zoom under it, and the keys at the bottom (`… · Esc/q close · <protocol>`). A click on a picture a plugin draws in a pane opens the same overlay (see below). While it is open every key and mouse event goes to it:

| Input | Action |
|---|---|
| Mouse wheel / trackpad two-finger scroll, `+` / `-` | Zoom in / out (×1.25 a step, 100% to 1600%) around the pointer (keys: around the center). Terminals do not report pinch gestures: trackpad zoom is two-finger scroll |
| Left-drag on the picture, arrow keys | Pan the zoomed picture (arrows: an eighth of the view) |
| `0` | Fit the whole picture again (100%) |
| Click `transparent` / `white` / `black`, or `b` to cycle | The background behind the picture's transparency: the terminal's own background, white or black (the active button is highlighted). The default is the marker's `bg=` (its colour gets a fourth button when it is neither white nor black), else transparent; the choice applies to the overlay only |
| `Esc`, `q`, `Ctrl-C`, the `[✕]` button, a click outside the overlay | Close it |

Zoomed pictures stay sharp: the visible part is cropped from the full-resolution file and scaled to the overlay's real pixel size; a converted format (SVG…) is rasterised again by its plugin at the zoomed size, one raster per doubling (zoom 1.25-2 → 2×, 2-4 → 4×, …), capped at 4096 px on the long side and 16 Mpx (beyond that the cap-sized raster is enlarged). Rendering runs on a worker thread, and a wheel or drag burst renders once, 120 ms after the last event: the previous picture stays until the new one is ready, and only the latest one is sent (over SSH, one payload per gesture, not per wheel tick). Closing deletes a kitty image explicitly and erases the picture's rectangle (iTerm2 / sixel pixels included), then redraws only that rectangle and what the overlay covered; the rest of the screen is not sent again. A terminal resize re-fits the image.

- Formats: agstew decodes `.png` and `.jpg`/`.jpeg` itself. Anything else goes through the `transform` helper of an enabled plugin ([plugins](./plugins.md)): the inline-image plugin renders `.svg`/`.svgz` (system fonts, CJK included), `.gif` and `.webp` to PNG. Without such a plugin the CLI refuses the file with a hint.
- Graphics protocol (`ratatui-image`), chosen when the TUI starts with plugins enabled (else when the first image is shown), outside any synchronized update, with one query to the terminal (kitty graphics, `XTVERSION`, DA1, cell size in pixels `CSI 16 t`, ended by `CSI 5 n`): `AGSTEW_IMAGE_PROTOCOL=kitty|iterm2|sixel|halfblocks` in the TUI's environment wins; then `TERM_PROGRAM` = WezTerm / iTerm.app / … (or, inside tmux, the outer terminal's variables) → iTerm2; then the terminal's `XTVERSION` name: WezTerm / iTerm2 / mintty / … → iTerm2 (this covers WezTerm over SSH, which does not forward `TERM_PROGRAM`: WezTerm answers the kitty graphics query but does not draw kitty's Unicode placeholders); then a kitty graphics reply → kitty, sixel in the DA1 reply → sixel; with no answer within 2 s: unicode half blocks. The TUI log records the choice and its reason, e.g. `image protocol iterm2 (XTVERSION WezTerm 20240203-…), cell 17x33 px (CSI 16t)`. The cell size: `CSI 16 t` (device pixels), else the window's pixel size, else 16×32; `AGSTEW_IMAGE_CELL_PX=<W>x<H>` forces it.
- A TUI that attaches later does not replay an earlier request; the request is not saved across daemon restarts.

### Inline images in panes (plugins)

**Click a picture to open it** in the overlay above, at full size with zoom, pan and the background buttons. The mouse rule in a pane: a left press on a picture focuses the pane like any click and starts a text selection; releasing it without having selected text (no drag) opens the picture; a drag still selects text, also when it starts on a picture. Right-click (menu) and the wheel (scrollback, or to an application that uses the mouse) are unchanged, and a picture hidden under a popup or menu is not clickable.

With a plugin that declares a `[[screen.match]]` rule with action `image` (such as inline-image), the TUI scans the visible text of every pane for markers and draws the picture over the placeholder rows under each one (blank or holding `⠀`; fewer than asked for make a smaller picture), following the text as it scrolls; a placeholder cut by the pane's edge, or under a popup, menu, drag or the preview overlay, is not drawn. While a picture moves (a pane streaming output, a scroll), its area stays blank and nothing is sent; once it has stayed in one place for 120 ms (55 ms when the move followed your own wheel scroll over a pane, within 150 ms: the TUI knows when that gesture stopped, while one quiet refresh of streamed output does not mean the stream stopped) it is sent once, at full quality, and the rectangle it left is erased and redrawn (never the whole screen). The terminal's graphics protocol is detected when the first marker appears.

**Pictures that scroll with the text** (WezTerm): when a pane's rows move by the same number of rows under an iTerm2 / sixel picture (an agent streaming output, a wheel scroll up or down in the scrollback), the TUI first asks the terminal to scroll that pane's rectangle (top/bottom margins `DECSTBM`, left/right margins `DECSLRM` in `DECLRMM` mode `?69`, then `SU` / `SD`, all inside the frame's synchronized update), then writes only the text cells that differ from what the terminal then shows. WezTerm keeps an iTerm2 picture as slices of the cells it covers and moves them with the cells, so the picture moves with the text, nothing is sent and it never goes blank. Only the rows that moved are scrolled: an agent's input box fixed at the bottom stays put. A picture scrolled partly out of the pane stays visible, cut at the pane's edge (a full redraw, after a resize for example, shows it again only when it is whole); scrolled back in, it is sent once, whole (the rows that left the pane are gone in the terminal). A picture that comes in from the edge is sent once it is whole, as before. The TUI falls back to hiding and sending again whenever it is not sure: a popup, menu, overlay, drag or text selection over the pane, a layout change or resize, a change that is not a plain shift, a shift that would cut a picture. Margins and `DECLRMM` are reset at the end of the same sequence, and again when the TUI exits or is suspended; the cursor is saved with `ESC 7` / `ESC 8` (`DECLRMM` turns `CSI s` into `DECSLRM`). On by default for WezTerm, recognised by `TERM_PROGRAM=WezTerm` or, over SSH, its `XTVERSION` name; off elsewhere (inside tmux too) until tested there. `AGSTEW_IMAGE_SCROLL=1` (or `on`) / `0` (or `off`) in the TUI's environment forces it; the TUI log says which applies, e.g. `picture scrolling by the terminal on (XTVERSION WezTerm 20240203-…)`.

**What goes over the wire** (this matters over SSH): the TUI draws a frame only when something on screen changed (input, pane output, daemon state, a picture ready, a timer such as a settling picture or the notification center's ages); an idle screen writes nothing to the terminal. An iTerm2 or sixel picture is written next to the frame, not through ratatui's cell buffer, and only when the terminal does not show it yet: first shown, moved and settled (not when the terminal scrolled it with the text, see above), a new file / size / background, after a clear or resize, or after something covered it. Text that changes elsewhere costs only the cells that changed, never the pictures or the text after them. kitty pictures are transmitted once and drawn with placeholder characters; half blocks are plain cells. Pictures are never reduced in quality to save bandwidth. An iTerm2 payload is a lossless PNG agstew encodes itself (`iterm2_payload.rs`): the picture at its own pixel size (not padded to whole cells), RGB when every pixel is opaque, indexed only when it has at most 256 colours, best zlib compression; 13-72% smaller than `ratatui-image`'s (262 KB → 208 KB on the 969x578 raster of `docs/images/overview.svg`), and the TUI log names the encoding and size of each picture.

**Over SSH**, turn on SSH's own compression: `ssh -C host`, or in `~/.ssh/config`:

```
Host my-remote-mac
    Compression yes
```

Picture payloads are base64 text, which compresses well even when the PNG inside does not: measured on one picture (the 969x578 overview raster above), 208 KB → 156 KB on the wire (about -25%). It costs a little CPU at both ends and nothing in quality. Rules, the marker format and the limits: [plugins](./plugins.md#action-image-of-screenmatch).

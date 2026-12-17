# Plugins

English | [简体中文](./plugins_zh.md)

Plugins are optional add-ons the user installs. A plugin is **not** a resident process and **not** a dynamic library: it is a directory with a `plugin.toml` manifest and, optionally, helper programs that agstew runs on demand (one call, then they exit, like git subcommands). agstew defines fixed **mount points** and **actions** in code; a manifest only declares which mount point it uses, when it fires and which helper handles it. agstew ignores anything it does not know and says so in `agstew plugin list`.

The first plugin is [inline-image](#the-inline-image-plugin): pictures inside agent replies.

---

## 1. Directory layout

```
~/.agstew/plugins/
├── enabled.json                 # {"enabled": ["inline-image"]} (written by agstew plugin enable/disable)
└── inline-image/                # one directory per plugin, named like the manifest's `name`
    ├── plugin.toml              # the manifest
    ├── guide.md                 # files the manifest names (here: [[guide]] file = "guide.md")
    └── bin/agstew-inline-image  # helper(s), executable
~/.agstew/cache/plugins/<name>/  # where helpers may write (passed to them); removed with the plugin
```

Helper and file paths in a manifest are relative to the plugin directory and may not leave it (`..` and absolute paths are refused).

## 2. Manifest (`plugin.toml`)

```toml
name = "inline-image"            # required: lowercase letters, digits, - and _; = directory name
version = "0.1.0"                # shown by `agstew plugin list`
api = 1                          # required: plugin API version (section 5)
description = "Pictures inside agent replies"

[[screen.match]]                 # any number of each mount point
regex = '⟪agstew:img\s*(/\S+?)\s*rows=(\d+)(?:\s*bg=(\S+?))?\s*⟫'
action = "image"
path = "$1"
rows = "$2"
bg = "$3"
transform = { exec = "bin/agstew-inline-image", args = ["transform"], when = "ext not in [png, jpg, jpeg]", timeout_ms = 15000 }

[[guide]]
file = "guide.md"                # or text = "..."
roles = ["steward", "worker"]    # optional; default: every role
agents = ["claude", "codex"]     # optional; default: every agent

[[command]]
name = "inline-image"            # agstew inline-image ...
exec = "bin/agstew-inline-image"
args = []                        # optional, put before the user's arguments
about = "Print the marker block"
```

Top-level keys other than `name`, `version`, `api`, `description` and the mount points are reported as unknown mount points and ignored.

## 3. Mount points and actions (plugin API 1)

| Mount point | When | Fields | What agstew does |
| --- | --- | --- | --- |
| `[[screen.match]]` | Every frame the TUI draws (cached while a pane's visible text is unchanged) | `regex` (required, [`regex-lite`](https://docs.rs/regex-lite) syntax), `action` (required), `path` (default `$1`), `rows` (default `$2`), `transform` (optional), `hide_above` (optional), `bg` (optional) | Runs the regex over the visible rows of each pane and performs `action` on each hit |
| `[[guide]]` | When a guide is generated for an agent (task start, shim, SessionStart hook, `agstew context`) | `text` or `file` (one of them, at most 4 KiB), `roles`, `agents` | Appends the text, framed by `<<< plugin <name> … >>>`, after the user's preferences |
| `[[command]]` | `agstew <name> …` | `name` (required, not a built-in command), `exec` (required), `args`, `about` | Runs the helper with `args` + the remaining arguments, stdio inherited, and exits with its status. Environment: `AGSTEW_PLUGIN_NAME`, `AGSTEW_PLUGIN_DIR`, `AGSTEW_PLUGIN_CACHE` |

### Action `image` (of `screen.match`)

A **hit** is a regex match that starts on a pane row, followed by up to `rows` placeholder rows:

- `path` and `rows` are templates over the regex's capture groups (`$1`, `${name}`). The path must be absolute; `rows` is 1–200.
- `bg` (optional) is a template too (inline-image: `$3`, the marker's optional `bg=`): `transparent`, `white`, `black`, `#rgb` or `#rrggbb`. Empty (an optional group that did not match), `transparent` or an unknown value: the picture keeps its own transparency, and the terminal's background shows through (an SVG without a background rectangle, a PNG with alpha). A colour: the picture is composited over it (a transform gets it as `bg`, and agstew composites again after decoding, so PNG / JPEG that no transform touches, and helpers that ignore `bg`, get it too). A literal `bg` in the manifest is checked when the plugin loads.
- A marker the agent's renderer wrapped over up to 4 rows is joined (continuation rows without their leading blanks) before matching; the match must start on the first row.
- The placeholder is the rows right under the marker that are **blank** from the marker's column on, up to `rows` of them, from the marker's column to the pane's right edge minus one column. Blank means whitespace or U+2800 (braille blank `⠀`): renderers squeeze runs of empty lines (Claude Code does, inside code blocks too), but keep a row holding `⠀`, so the inline-image block puts one on each placeholder row; plain empty rows still count. The first row with anything else ends the placeholder, so text is never covered. Fewer placeholder rows than `rows` (the renderer dropped some): the picture is fitted into the rows that are there (smaller). None at all: the marker stays hidden and a one-line notice `⚠ <plugin>: 占位行被裁掉，图片未显示 (no placeholder rows under the marker)` shows in its place. A placeholder that reaches the pane's bottom before `rows` rows is not drawn (it may be cut, not squeezed).
- The marker never shows: its rows (wrapped continuations included) are covered too, like the placeholder rows (their `⠀` never shows either, also while loading or on a failure), and so is the row right above it when its text, blanks trimmed, is exactly `hide_above` (the inline-image plugin sets `hide_above = "agstew-img"`: Claude Code shows the code fence's language as a row of its own). The covered area runs from the leftmost of those rows' first columns to the pane's right edge; it is blanked, and the picture is drawn from its top-left corner, so it may use the placeholder rows plus the hidden ones.
- The picture is fitted into that area less the pane's last column (aspect kept, never scaled up), left- and top-aligned. Its pixel box is the area's cells × the terminal's real cell size (device pixels, HiDPI / Retina included): a transform is asked for exactly that size, a bitmap is scaled down (never up) with a Catmull-Rom filter and padded to whole cells, so the terminal shows it pixel for pixel.
- While the picture is being prepared, the area shows one dim line `⧗ loading <file>…` (the marker stays hidden).
- It follows the text: when the pane scrolls (new output, scrollback), the marker moves and the picture is drawn at its new place. A placeholder cut by the top or bottom of the pane is not drawn at all (no partial pictures), nor is a picture under a popup, menu, drag or the picture overlay.
- A click on it opens it in the picture overlay (the one `agstew show` uses): zoom, pan and a transparent / white / black background, the marker's `bg=` being the default there. A converted file is asked from the `transform` again at the zoomed size (one request per doubling of the zoom, at most 4096 px on the long side and 16 Mpx), so an SVG stays sharp when zoomed. See [TUI and layout](./tui-and-layout.md#picture-overlay-agstew-show-or-a-click-on-a-picture).
- Only local files: nothing is fetched. A missing file, an unsupported format or a failing transform shows a one-line red badge `⚠ <plugin>: <reason>` on the area's first row instead (the marker stays hidden).

How it is drawn (host side, `agstew-tui/src/inline/`): the matcher (`matcher.rs`) only turns pane text into `ScreenHit { area, cover, picture, action }`; the decoration layer (`decoration.rs`) blanks a screen rectangle and draws a picture in it, and knows nothing about markers. Pictures use the TUI's graphics protocol (`ratatui-image`: iTerm2 for WezTerm / iTerm, by `TERM_PROGRAM` or, over SSH, by the terminal's `XTVERSION` reply; kitty or sixel when the terminal answers; otherwise unicode half blocks; see [TUI and layout](./tui-and-layout.md)) and its cell size in pixels (the answer to `CSI 16 t`, else the window's pixel size, else 16×32), asked once when the TUI starts with plugins enabled, before any synchronized update (a terminal holds its answers until such an update ends). `AGSTEW_IMAGE_PROTOCOL` and `AGSTEW_IMAGE_CELL_PX=<W>x<H>` in the TUI's environment override them; the TUI log (`~/.agstew/logs/tui.log`) records what was found and, per picture, the time of each step (transform, decode, scale, encode). Each picture is prepared once per (file, mtime, cells, background) on a worker thread, and the encoded result is kept (least recently used dropped; a kitty image only while shown). An iTerm2 picture is encoded by agstew itself as a lossless PNG at its own pixel size (RGB when opaque, indexed only with at most 256 colours, best zlib compression: `iterm2_payload.rs`). An iTerm2 / sixel picture never goes into ratatui's cell buffer (one cell holding the whole escape sequence made ratatui send every later cell, and every later picture, again on every frame): its cells are reserved (blank, *skip*) and its sequence is written after the frame (`raw_image.rs`), only when the terminal does not show it yet; kitty pictures are transmitted once and drawn with placeholders in the buffer. While a picture moves its area stays blank, and it is sent once it has stayed put for 120 ms (on WezTerm the terminal scrolls a pane's rows with the picture in them instead, so it moves with the text and is not sent again: `scroll_region.rs`, see [TUI and layout](./tui-and-layout.md)); the rectangle a picture leaves is erased and redrawn, never the whole screen, all inside one synchronized update (`CSI ? 2026 h/l`, no flicker on terminals that support it), and a kitty image is deleted explicitly. Frames are drawn only when something changed, so an idle screen sends nothing.

## 4. `transform`: helper call convention

A transform converts a file agstew cannot decode (agstew decodes PNG and JPEG itself) into a PNG:

- `when` (optional, default always): `ext == svg`, `ext != png`, `ext in [svg, svgz]`, `ext not in [png, jpg, jpeg]` (lowercase extension, without the dot), or `always`.
- agstew runs `exec args…` with **stdin**: `{"input": "/abs/file.svg", "width_px": 1360, "height_px": 240, "cache_dir": "/home/u/.agstew/cache/plugins/inline-image"}`, plus `"bg": "#rrggbb"` only when the marker asked for a background. The pixel box is the placeholder's size in the terminal's pixels. The helper keeps the picture's transparency (straight-alpha PNG) unless it gets `bg`, and then composites the picture over that colour. `bg` is optional in API 1: a helper that ignores it still works (agstew composites the PNG it returns), and a helper reading `bg` must accept requests without it.
- The helper writes a PNG (normally in `cache_dir`) and prints on **stdout** `{"output": "/abs/file.png"}`, or `{"error": "why"}`, then exits.
- agstew caches the decoded result per (input path, mtime, pixel size, background): the helper is called again only when the file, the placeholder size or the background changes (a helper caching its own outputs must key them on `bg` too). It is killed after `timeout_ms` (default 10000). Timeouts, crashes, a missing or non-PNG output degrade to the badge; the TUI is never blocked (calls run on a worker thread; for `agstew show` the overlay waits for it).
- `agstew show` uses the same transforms: without an enabled plugin whose transform applies, `agstew show diagram.svg` is refused with a hint to install one.

## 5. API version and compatibility

- `api` is the plugin interface version; this agstew implements **1** (`agstew plugin list` shows it when nothing is installed).
- A plugin is loaded only when its `api` equals the host's. A higher `api` says "update agstew", a lower one "update the plugin"; such a plugin is listed as *not loadable* and cannot be enabled.
- Within one API version agstew only adds: new mount points, new actions, new optional fields. An older agstew reports what it does not know (`unknown mount point`, `unknown action`) and keeps the rest. Removing or changing the meaning of anything bumps `api`.
- An invalid declaration (bad regex, unknown action or role, helper outside the plugin directory, built-in command name) is ignored with a warning; the plugin's other declarations still load. A manifest that is not valid TOML, lacks `api`/`name`, or whose `name` differs from its directory is not loaded.

## 6. Installing and enabling

```bash
agstew plugin install <dir> [--enable]   # copy a local plugin directory into ~/.agstew/plugins/<name>
agstew plugin enable <name>              # prints what it declares, including the helpers it runs
agstew plugin disable <name>
agstew plugin list [--json]              # installed plugins, state, declarations, problems
agstew plugin remove <name>              # deletes it, its cache and its enabled mark
```

- `install` copies the directory (a symlinked helper is copied as the file it points to) and checks that every helper the manifest names exists and is executable; reinstalling replaces the copy and keeps the enabled state. Installed plugins start **disabled**.
- After `install`/`enable`/`disable`/`remove`, the running daemon (if any) rescans the plugins (`ReloadPlugins`); attached TUIs pick up new `screen.match` rules within a tick (`State.plugins_rev`). Guide text applies to agents started afterwards. `agstew <command>` reads the plugins when it runs.
- Installing from a GitHub release is not implemented yet. The intended design: `agstew plugin install <owner>/<repo>[@tag]` downloads the release asset `agstew-plugin-<name>-<target>.tar.xz` and its `.sha256` from `api.github.com` (same lookup and proxy rules as `agstew update`), verifies the checksum, unpacks it to a staging directory, then installs it exactly like a local directory (same checks, starts disabled). Plugins would be built and attached to agstew releases by `release.yml` (a separate dist artifact per target); the release scripts are not changed yet.

## 7. Security

- Plugins run **as you, without a sandbox**: a helper can do anything your user can. Enable only plugins you trust.
- `enable` (and `install --enable`) prints every declaration, including each helper path and its arguments and every regex, before you rely on it; `agstew plugin list` shows the same at any time.
- Helpers run only when their mount point fires: a `transform` when an attached TUI meets a matching marker (the marker is text any program in a pane can print, so a transform must treat its input path as untrusted: read it, never execute it), a `command` when you type it.
- Guide text goes to every agent the plugin targets, verbatim: it should hold instructions only, never secrets.
- Helper paths cannot leave the plugin directory; the regex engine (`regex-lite`) has no backtracking blow-ups; a transform is killed after its timeout.

## The inline-image plugin

Source: [`plugins/inline-image`](../plugins/inline-image) (workspace crate `agstew-inline-image`, the helper `agstew-inline-image`). It keeps SVG rendering (`resvg`, `usvg`, system fonts through `fontdb`, CJK included) out of the agstew binary.

Marker format, as an agent writes it in its reply (a fenced code block, which Claude Code draws without borders or line numbers, indented like the rest of the reply; each placeholder row holds one `⠀` (U+2800), because runs of empty lines get squeezed, in normal text and, as seen in practice, inside code blocks too):

````
```agstew-img
⟪agstew:img /absolute/path/diagram.svg rows=12⟫
⠀
⠀
(12 rows of ⠀ in all)
```
````

- Optional background, after `rows`: `⟪agstew:img <path> rows=N bg=transparent|white|black|#rrggbb⟫`. Without `bg` the picture follows the file: an SVG without a background rectangle is transparent (the terminal's background shows through), one with its own background keeps it, a PNG / WebP / GIF keeps its alpha. Terminals are mostly dark: a transparent picture needs light text and lines, or `bg=white`. Older agstew versions do not match a marker with `bg=` (it stays text); markers without it work everywhere.
- The file must be an absolute path without spaces; PNG/JPEG are drawn directly, SVG/SVGZ/GIF (first frame)/WebP through `agstew-inline-image transform`.
- `agstew inline-image block <file> [--rows N] [--bg COLOUR]` prints the block (default 12 rows of `⠀`, no background). Blocks with plain empty rows still work, as long as the renderer keeps the rows.
- Its `[[guide]]` tells every agent the format (see [`guide.md`](../plugins/inline-image/guide.md)).

Build and install:

```bash
plugins/inline-image/package.sh     # cargo build --release -p agstew-inline-image, stages target/plugins/inline-image
agstew plugin install target/plugins/inline-image --enable
```

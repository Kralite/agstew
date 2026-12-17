# inline-image (agstew plugin)

Draws pictures inside agent replies. An agent writes an image file, then prints a marker block
in its reply; the agstew TUI finds the marker on the pane's screen and draws the picture over
it and the placeholder rows under it (each holds `⠀`, U+2800: it looks empty, but agent
renderers do not squeeze it away like empty lines), following the text when it scrolls. The marker
(wrapped rows included) and the `agstew-img` row Claude Code shows above it (`hide_above`) are
hidden, also while the picture loads. Pictures are rendered at the terminal's real pixel size
(Retina included).

```agstew-img
⟪agstew:img /absolute/path/diagram.svg rows=12⟫
⠀
⠀
(12 rows of ⠀ in all)
```

Fewer placeholder rows than `rows` left by the renderer: the picture is drawn smaller in the
rows that are there; none: a one-line notice says so. Plain empty rows still count.

- PNG / JPEG are decoded by agstew; SVG / SVGZ (system fonts, CJK included), GIF and WebP are
  converted to PNG by the helper `bin/agstew-inline-image transform`.
- Background: by default the picture keeps its own. An SVG without a background rectangle is
  transparent (the terminal's background shows through), one with a background keeps it; PNG /
  WebP / GIF keep their alpha. An optional `bg=` after `rows` puts the picture on a colour:
  `⟪agstew:img /abs/diagram.svg rows=12 bg=white⟫` (`transparent`, `white`, `black`, `#rgb`,
  `#rrggbb`). The helper composites SVG / GIF / WebP; agstew composites PNG / JPEG itself after
  decoding (and again any helper output, so it works whatever the helper does). Terminals are
  mostly dark: a transparent picture needs light text and lines, or `bg=white`. A marker with
  `bg=` needs this version of agstew and of the plugin; markers without it work everywhere.
- Click a picture in the TUI to open it large (zoom with the wheel or `+` / `-`, pan by dragging,
  transparent / white / black background buttons). An SVG is rendered again by the helper at the
  zoomed size (up to its 4096 px limit per side), so it stays sharp.
- `agstew inline-image block <file> [--rows N] [--bg COLOUR]` prints the block.
- The plugin adds a short paragraph to the guide agents get, so they know the format.

Build and install (from the agstew repository):

```bash
plugins/inline-image/package.sh            # builds the helper, stages target/plugins/inline-image
agstew plugin install target/plugins/inline-image --enable
```

See [docs/plugins.md](../../docs/plugins.md) for the manifest format.

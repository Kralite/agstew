# inline-image (agstew plugin)

Draws pictures inside agent replies. An agent writes an image file, then prints a marker block
in its reply; the agstew TUI finds the marker on the pane's screen and draws the picture over
it and the blank placeholder rows under it, following the text when it scrolls. The marker
(wrapped rows included) and the `agstew-img` row Claude Code shows above it (`hide_above`) are
hidden, also while the picture loads. Pictures are rendered at the terminal's real pixel size
(Retina included).

```agstew-img
⟪agstew:img /absolute/path/diagram.svg rows=12⟫
(12 empty lines)
```

- PNG / JPEG are decoded by agstew; SVG / SVGZ (system fonts, CJK included), GIF and WebP are
  converted to PNG by the helper `bin/agstew-inline-image transform`.
- `agstew inline-image block <file> [--rows N]` prints the block.
- The plugin adds a short paragraph to the guide agents get, so they know the format.

Build and install (from the agstew repository):

```bash
plugins/inline-image/package.sh            # builds the helper, stages target/plugins/inline-image
agstew plugin install target/plugins/inline-image --enable
```

See [docs/plugins.md](../../docs/plugins.md) for the manifest format.

- Inline images (plugin inline-image): the user's agstew TUI can draw a picture inside your reply. Write the image to a file first (SVG, PNG, JPEG, GIF or WebP; an absolute path without spaces), then put this block in your reply text, as is: a fenced code block whose first line is the marker and whose next N lines each hold only the character ⠀ (U+2800, braille blank: it looks empty, but plain empty lines get squeezed away by the renderer and the picture is then not drawn). N = rows, 6 to 20; the picture is drawn over those lines, scaled to fit:
  ```agstew-img
  ⟪agstew:img /absolute/path/diagram.svg rows=12⟫
  ⠀
  ⠀
  (… N lines of ⠀ in all)
  ```
  Background: without `bg` the picture keeps its own (an SVG without a background rectangle is transparent, a PNG keeps its alpha). The user's terminal is most likely dark: for a transparent picture use light text and lines (e.g. #e0def4 on no background), or add `bg=white` (or `bg=#rrggbb`) after `rows=N`, e.g. `⟪agstew:img /abs/diagram.svg rows=12 bg=white⟫`. Run `agstew inline-image block <file> [--rows N] [--bg white]` and copy its output exactly: it prints the whole block. Use it only when a picture helps; the picture is not part of the text (the user sees the marker line in logs and other terminals).

- Inline images (plugin inline-image): the user's agstew TUI can draw a picture inside your reply. Write the image to a file first (SVG, PNG, JPEG, GIF or WebP; an absolute path without spaces), then put this block in your reply text, as is: a fenced code block whose first line is the marker and whose next N lines are empty (N = rows, 6 to 20; the picture is drawn over them, scaled to fit):
  ```agstew-img
  ⟪agstew:img /absolute/path/diagram.svg rows=12⟫
  (N empty lines here)
  ```
  `agstew inline-image block <file> [--rows N]` prints the exact block to copy. Use it only when a picture helps; the picture is not part of the text (the user sees the marker line in logs and other terminals).

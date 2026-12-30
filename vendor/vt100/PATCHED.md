# vt100 0.15.2, patched for agstew

The unmodified crate is <https://crates.io/crates/vt100/0.15.2> (MIT, see `LICENSE`). It is
vendored with `[patch.crates-io]` in the workspace `Cargo.toml` because of two fixes:

- `Grid::visible_rows` (`src/grid.rs`) computed `rows_len - scrollback_offset`. An offset
  larger than the screen's height (scrolling back more than one screen) overflowed: a debug
  build panicked (and poisoned agstew's PTY mutex), a release build wrapped and returned too
  many rows. The fix is the one vt100 0.16 made (`take(rows_len)` and a saturating
  subtraction).
- `Screen::csi_dispatch` (`src/screen.rs`) did not handle `CSI Pn Z` (CBT, cursor backward
  tabulation) or `CSI Pn I` (CHT, cursor forward tabulation). Under `TERM=xterm-256color`,
  TUIs such as `agy` optimize leftward cursor moves that land on an 8-column tab stop to
  `CSI Pn Z` (e.g. `\x1b[4Z` instead of `\x1b[28D`); ignoring it left the cursor at the end
  of the line and corrupted mid-line backspace / editing. Implemented `Grid::col_backtab`
  and `Grid::col_tabs` (`src/grid.rs`) and wired `Z` / `I` in `csi_dispatch`.

vt100 0.16 itself cannot be used yet: it needs `unicode-width >= 0.2.1`, and ratatui 0.29 pins
`unicode-width = 0.2.0`. When moving to a newer vt100, verify it handles `CSI Z` / `CSI I`
before dropping this directory and the `[patch.crates-io]` entry.

Nothing else differs from the published crate (its tests and dev-dependencies are not
included).

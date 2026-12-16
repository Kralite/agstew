# vt100 0.15.2, patched for agstew

The unmodified crate is <https://crates.io/crates/vt100/0.15.2> (MIT, see `LICENSE`). It is
vendored with `[patch.crates-io]` in the workspace `Cargo.toml` because of one bug:

- `Grid::visible_rows` (`src/grid.rs`) computed `rows_len - scrollback_offset`. An offset
  larger than the screen's height (scrolling back more than one screen) overflowed: a debug
  build panicked (and poisoned agstew's PTY mutex), a release build wrapped and returned too
  many rows. The fix is the one vt100 0.16 made (`take(rows_len)` and a saturating
  subtraction).

vt100 0.16 itself cannot be used yet: it needs `unicode-width >= 0.2.1`, and ratatui 0.29 pins
`unicode-width = 0.2.0`. Drop this directory and the `[patch.crates-io]` entry when moving to
vt100 >= 0.16.

Nothing else differs from the published crate (its tests and dev-dependencies are not
included).

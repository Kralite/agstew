use agstew_proto::ScreenSnapshot;
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSelection {
    pub task_id: String,
    pub anchor: (u16, u16), // (col, row) relative to pane inner_rect
    pub head: (u16, u16),
    pub dragging: bool,
}

impl PaneSelection {
    pub fn is_non_empty(&self) -> bool {
        self.anchor != self.head
    }

    /// Return normalized `((start_row, start_col), (end_row, end_col))` in reading order.
    pub fn normalized(&self) -> ((u16, u16), (u16, u16)) {
        let a = (self.anchor.1, self.anchor.0);
        let b = (self.head.1, self.head.0);
        if a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    pub fn contains_cell(&self, row: u16, col: u16) -> bool {
        if !self.is_non_empty() {
            return false;
        }
        let ((sr, sc), (er, ec)) = self.normalized();
        if row < sr || row > er {
            return false;
        }
        if sr == er {
            return col >= sc && col <= ec;
        }
        if row == sr {
            return col >= sc;
        }
        if row == er {
            return col <= ec;
        }
        true
    }
}

/// Extract plain text from a `ScreenSnapshot` across the selected character region.
pub fn extract_selected_text(screen: &ScreenSnapshot, sel: &PaneSelection) -> String {
    if !sel.is_non_empty() {
        return String::new();
    }
    let ((sr, sc), (er, ec)) = sel.normalized();
    let max_row = (er as usize).min(screen.lines.len().saturating_sub(1));
    if (sr as usize) >= screen.lines.len() {
        return String::new();
    }

    let mut out_lines = Vec::new();
    for r in (sr as usize)..=max_row {
        let c_from = if r == sr as usize { sc } else { 0 };
        let c_to = if r == er as usize {
            ec
        } else {
            screen.cols.saturating_sub(1)
        };

        let mut line_buf = String::new();
        let mut col_pos = 0u16;
        for run in &screen.lines[r] {
            for ch in run.text.chars() {
                let cw = char_display_width(ch);
                if col_pos >= c_from && col_pos <= c_to {
                    line_buf.push(ch);
                }
                col_pos = col_pos.saturating_add(cw);
            }
        }
        out_lines.push(line_buf.trim_end_matches(' ').to_string());
    }
    out_lines.join("\n")
}

pub fn char_display_width(ch: char) -> u16 {
    let u = ch as u32;
    // Fast CJK / Fullwidth range check matching terminal wide cells
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE10..=0xFE6F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x1F300..=0x1FAFF).contains(&u)
    {
        2
    } else {
        1
    }
}

/// Whether this process runs in an SSH session: a local clipboard tool (`pbcopy`, …) would then
/// write to the *remote* machine's clipboard, so only OSC 52 reaches the user's clipboard.
fn in_ssh_session() -> bool {
    ["SSH_TTY", "SSH_CONNECTION", "SSH_CLIENT"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

/// OSC 52 "set clipboard" sequence for `text`; wrapped for tmux passthrough when inside tmux.
pub fn osc52_sequence(text: &str, in_tmux: bool) -> String {
    let seq = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
    if in_tmux {
        // tmux forwards DCS passthrough (`set -g allow-passthrough on`); inner ESCs are doubled.
        format!("\x1bPtmux;{}\x1b\\", seq.replace('\x1b', "\x1b\x1b"))
    } else {
        seq
    }
}

fn emit_osc52(text: &str) {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(osc52_sequence(text, in_tmux).as_bytes());
    let _ = stdout.flush();
}

/// Copy text to the user's clipboard. Over SSH this uses OSC 52 (the local terminal sets the
/// clipboard of the machine the user sits at); locally `pbcopy` / `wl-copy` / `xclip`, falling
/// back to OSC 52 when none of them works.
pub fn copy_to_system_clipboard(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    if in_ssh_session() {
        emit_osc52(text);
        return true;
    }

    let candidates: &[(&str, &[&str])] = &[
        ("/usr/bin/pbcopy", &[]),
        ("pbcopy", &[]),
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
    ];

    for (prog, args) in candidates {
        if let Ok(mut child) = Command::new(prog)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                if stdin.write_all(text.as_bytes()).is_ok() {
                    drop(stdin);
                    if child.wait().map(|s| s.success()).unwrap_or(false) {
                        return true;
                    }
                }
            }
        }
    }

    emit_osc52(text);
    true
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn osc52_sequence_plain_and_tmux_wrapped() {
        assert_eq!(super::osc52_sequence("hi", false), "\x1b]52;c;aGk=\x07");
        assert_eq!(
            super::osc52_sequence("hi", true),
            "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\"
        );
    }

    use super::*;
    use agstew_proto::{ScreenRun, TermColor};

    #[test]
    fn extracts_multiline_selection_cleanly() {
        let snap = ScreenSnapshot {
            task_id: "t1".into(),
            rows: 3,
            cols: 20,
            cursor_row: 0,
            cursor_col: 0,
            hide_cursor: false,
            scrollback_offset: 0,
            alternate_screen: false,
            mouse_protocol: false,
            lines: vec![
                vec![ScreenRun {
                    text: "hello world         ".into(),
                    width: 20,
                    fg: TermColor::Default,
                    bg: TermColor::Default,
                    flags: 0,
                }],
                vec![ScreenRun {
                    text: "second line         ".into(),
                    width: 20,
                    fg: TermColor::Default,
                    bg: TermColor::Default,
                    flags: 0,
                }],
            ],
        };

        let sel = PaneSelection {
            task_id: "t1".into(),
            anchor: (6, 0),
            head: (5, 1),
            dragging: false,
        };
        assert_eq!(extract_selected_text(&snap, &sel), "world\nsecond");
    }
}

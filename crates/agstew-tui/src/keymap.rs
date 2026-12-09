use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Encode a crossterm `KeyEvent` into xterm/VT100 + Kitty CSI-u PTY input bytes
/// so modified Enter/Tab/Super keys (such as `Cmd+Enter`, `Ctrl+Enter`, `Shift+Enter`, `Alt+Enter`)
/// reach TUI CLI Agents intact.
pub fn encode_key_to_pty(key: KeyEvent) -> Option<Vec<u8>> {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::META);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let super_cmd = key.modifiers.contains(KeyModifiers::SUPER);

    let mut mod_bits: u8 = 0;
    if shift {
        mod_bits |= 1;
    }
    if alt {
        mod_bits |= 2;
    }
    if ctrl {
        mod_bits |= 4;
    }
    if super_cmd {
        mod_bits |= 8;
    }

    match key.code {
        KeyCode::Enter => {
            if mod_bits == 0 {
                Some(vec![b'\r'])
            } else {
                Some(format!("\x1b[13;{}u", 1 + mod_bits).into_bytes())
            }
        }
        KeyCode::Char(c) => {
            if super_cmd {
                return Some(format!("\x1b[{};{}u", c.to_ascii_lowercase() as u32, 1 + mod_bits).into_bytes());
            }
            let mut out = Vec::new();
            if alt {
                out.push(0x1b);
            }
            if ctrl {
                let lower = c.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    out.push(ctrl_byte);
                    return Some(out);
                }
                match c {
                    ' ' | '@' => {
                        out.push(0x00);
                        return Some(out);
                    }
                    '[' => {
                        out.push(0x1b);
                        return Some(out);
                    }
                    '\\' => {
                        out.push(0x1c);
                        return Some(out);
                    }
                    ']' => {
                        out.push(0x1d);
                        return Some(out);
                    }
                    '^' => {
                        out.push(0x1e);
                        return Some(out);
                    }
                    '_' => {
                        out.push(0x1f);
                        return Some(out);
                    }
                    _ => {}
                }
            }
            let mut buf = [0u8; 4];
            let encoded = c.encode_utf8(&mut buf);
            out.extend_from_slice(encoded.as_bytes());
            Some(out)
        }
        KeyCode::Backspace => {
            let mut out = Vec::new();
            if alt {
                out.push(0x1b);
            }
            out.push(0x7f);
            Some(out)
        }
        KeyCode::Tab => {
            if shift {
                Some(b"\x1b[Z".to_vec())
            } else if mod_bits != 0 {
                Some(format!("\x1b[9;{}u", 1 + mod_bits).into_bytes())
            } else {
                Some(vec![b'\t'])
            }
        }
        KeyCode::BackTab => Some(b"\x1b[Z".to_vec()),
        KeyCode::Esc => Some(vec![0x1b]),
        KeyCode::Up => Some(b"\x1b[A".to_vec()),
        KeyCode::Down => Some(b"\x1b[B".to_vec()),
        KeyCode::Right => Some(b"\x1b[C".to_vec()),
        KeyCode::Left => Some(b"\x1b[D".to_vec()),
        KeyCode::Home => Some(b"\x1b[H".to_vec()),
        KeyCode::End => Some(b"\x1b[F".to_vec()),
        KeyCode::PageUp => Some(b"\x1b[5~".to_vec()),
        KeyCode::PageDown => Some(b"\x1b[6~".to_vec()),
        KeyCode::Delete => Some(b"\x1b[3~".to_vec()),
        KeyCode::Insert => Some(b"\x1b[2~".to_vec()),
        KeyCode::F(n) => {
            let seq: &[u8] = match n {
                1 => b"\x1bOP",
                2 => b"\x1bOQ",
                3 => b"\x1bOR",
                4 => b"\x1bOS",
                5 => b"\x1b[15~",
                6 => b"\x1b[17~",
                7 => b"\x1b[18~",
                8 => b"\x1b[19~",
                9 => b"\x1b[20~",
                10 => b"\x1b[21~",
                11 => b"\x1b[23~",
                12 => b"\x1b[24~",
                _ => return None,
            };
            Some(seq.to_vec())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_modified_enter_as_csi_u() {
        let plain = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(encode_key_to_pty(plain), Some(b"\r".to_vec()));

        let cmd_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SUPER);
        assert_eq!(encode_key_to_pty(cmd_enter), Some(b"\x1b[13;9u".to_vec()));

        let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        assert_eq!(encode_key_to_pty(ctrl_enter), Some(b"\x1b[13;5u".to_vec()));

        let shift_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
        assert_eq!(encode_key_to_pty(shift_enter), Some(b"\x1b[13;2u".to_vec()));
    }
}

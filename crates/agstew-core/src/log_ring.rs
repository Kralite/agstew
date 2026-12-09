use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripState {
    Normal,
    Esc,
    Csi,
    Osc,
    OscEsc,
    SingleNext,
}

/// Stateful ANSI/OSC escape-sequence stripper + bounded plain-text ring buffer.
/// Handles escape sequences split across arbitrary PTY read chunk boundaries and
/// carriage-return (`\r`) line overwrites (e.g. CLI spinners / progress bars).
#[derive(Debug)]
pub struct PlainTextLogRing {
    max_lines: usize,
    lines: VecDeque<String>,
    current_line: String,
    pending_cr: bool,
    state: StripState,
    utf8_tail: Vec<u8>,
}

impl PlainTextLogRing {
    pub fn new(max_lines: usize) -> Self {
        Self {
            max_lines: max_lines.max(1),
            lines: VecDeque::new(),
            current_line: String::new(),
            pending_cr: false,
            state: StripState::Normal,
            utf8_tail: Vec::new(),
        }
    }

    pub fn push_bytes(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut buf = Vec::with_capacity(self.utf8_tail.len() + chunk.len());
        buf.extend_from_slice(&self.utf8_tail);
        buf.extend_from_slice(chunk);
        self.utf8_tail.clear();

        let mut cursor = 0;
        while cursor < buf.len() {
            match std::str::from_utf8(&buf[cursor..]) {
                Ok(valid) => {
                    self.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&buf[cursor..cursor + valid_up_to]) {
                            self.push_str(valid);
                        }
                        cursor += valid_up_to;
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            cursor += invalid_len;
                        }
                        None => {
                            // Incomplete multi-byte UTF-8 sequence at end of chunk
                            self.utf8_tail.extend_from_slice(&buf[cursor..]);
                            break;
                        }
                    }
                }
            }
        }
    }

    fn push_str(&mut self, text: &str) {
        for ch in text.chars() {
            match self.state {
                StripState::Normal => match ch {
                    '\x1b' => {
                        self.state = StripState::Esc;
                    }
                    '\n' => {
                        self.pending_cr = false;
                        self.commit_current_line();
                    }
                    '\r' => {
                        self.pending_cr = true;
                    }
                    '\x08' => {
                        if !self.pending_cr {
                            self.current_line.pop();
                        }
                    }
                    '\t' => {
                        if self.pending_cr {
                            self.current_line.clear();
                            self.pending_cr = false;
                        }
                        self.current_line.push_str("    ");
                    }
                    c if c.is_control() => {}
                    c => {
                        if self.pending_cr {
                            self.current_line.clear();
                            self.pending_cr = false;
                        }
                        self.current_line.push(c);
                    }
                },
                StripState::Esc => match ch {
                    '[' => self.state = StripState::Csi,
                    ']' => self.state = StripState::Osc,
                    '(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' => {
                        self.state = StripState::SingleNext;
                    }
                    _ => self.state = StripState::Normal,
                },
                StripState::SingleNext => {
                    self.state = StripState::Normal;
                }
                StripState::Csi => {
                    if ('\x40'..='\x7e').contains(&ch) {
                        self.state = StripState::Normal;
                    }
                }
                StripState::Osc => match ch {
                    '\x07' => self.state = StripState::Normal,
                    '\x1b' => self.state = StripState::OscEsc,
                    _ => {}
                },
                StripState::OscEsc => {
                    self.state = StripState::Normal;
                }
            }
        }
    }

    fn commit_current_line(&mut self) {
        let trimmed_end = self.current_line.trim_end_matches(' ').to_string();
        if self.lines.len() >= self.max_lines {
            self.lines.pop_front();
        }
        self.lines.push_back(trimmed_end);
        self.current_line.clear();
    }

    /// All buffered lines (including a trailing partial line), for live-restart hand-off.
    pub fn export_lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self.lines.iter().cloned().collect();
        if !self.current_line.is_empty() {
            out.push(self.current_line.clone());
        }
        out
    }

    /// Re-seed the ring with lines exported by [`Self::export_lines`].
    pub fn restore_lines(&mut self, lines: Vec<String>) {
        for line in lines {
            if self.lines.len() >= self.max_lines {
                self.lines.pop_front();
            }
            self.lines.push_back(line);
        }
    }

    pub fn tail(&self, count: usize) -> Vec<String> {
        if count == 0 {
            return Vec::new();
        }
        let has_partial = !self.current_line.is_empty();
        let total = self.lines.len() + usize::from(has_partial);
        let skip = total.saturating_sub(count);

        let mut out = Vec::with_capacity(count.min(total));
        for (idx, line) in self.lines.iter().enumerate() {
            if idx >= skip {
                out.push(line.clone());
            }
        }
        if has_partial && self.lines.len() >= skip {
            out.push(self.current_line.trim_end_matches(' ').to_string());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_split_ansi_and_osc_sequences() {
        let mut ring = PlainTextLogRing::new(10);
        ring.push_bytes(b"\x1b]0;Window Title\x07\x1b[32mCompiling");
        ring.push_bytes(b"\x1b[0m agstew v0.1.0\r\n");
        ring.push_bytes(b"progress 10%\rprogress 100%\n");
        ring.push_bytes(b"\x1b[1;34mprompt>\x1b");
        ring.push_bytes(b"[0m ready");

        assert_eq!(
            ring.tail(10),
            vec![
                "Compiling agstew v0.1.0".to_string(),
                "progress 100%".to_string(),
                "prompt> ready".to_string(),
            ]
        );
    }

    #[test]
    fn enforces_ring_capacity_and_split_utf8() {
        let mut ring = PlainTextLogRing::new(3);
        let chinese = "任务完成\n".as_bytes();
        ring.push_bytes(&chinese[..5]);
        ring.push_bytes(&chinese[5..]);
        ring.push_bytes(b"line2\nline3\nline4\n");

        assert_eq!(ring.tail(5), vec!["line2", "line3", "line4"]);
        assert_eq!(ring.tail(2), vec!["line3", "line4"]);
    }
}

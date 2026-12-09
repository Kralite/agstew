//! Single-line text field with a movable cursor, used by every text box in the TUI's modals
//! (rename task / group, new group name, new-task title / command / worktree name).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use std::fmt;
use std::ops::Deref;

/// Text plus a cursor position counted in chars (`0..=len`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextInput {
    text: String,
    cursor: usize,
}

impl TextInput {
    /// A field holding `text` with the cursor at the end.
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Cursor position in chars.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replace the whole text, cursor at the end.
    pub fn set(&mut self, text: impl Into<String>) {
        *self = Self::new(text);
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map_or(self.text.len(), |(b, _)| b)
    }

    pub fn insert(&mut self, c: char) {
        let b = self.byte_at(self.cursor);
        self.text.insert(b, c);
        self.cursor += 1;
    }

    /// Delete the char before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        let b = self.byte_at(self.cursor);
        self.text.remove(b);
    }

    /// Delete the char under the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.len() {
            let b = self.byte_at(self.cursor);
            self.text.remove(b);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.len();
    }

    /// Delete everything before the cursor (`Ctrl-U`).
    pub fn clear_to_start(&mut self) {
        let b = self.byte_at(self.cursor);
        self.text.drain(..b);
        self.cursor = 0;
    }

    /// Delete from the cursor to the end (`Ctrl-K`).
    pub fn clear_to_end(&mut self) {
        let b = self.byte_at(self.cursor);
        self.text.truncate(b);
    }

    /// Apply an editing key. Returns `false` for keys a text field doesn't handle (Enter, Esc,
    /// Tab, Up/Down, …) so the modal can act on them.
    ///
    /// ←/→ move, Home/End (or Ctrl-A / Ctrl-E) jump, Backspace / Delete remove before / under the
    /// cursor, Ctrl-U / Ctrl-K clear to the start / end, printable chars insert at the cursor.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::META);
        match key.code {
            KeyCode::Left => self.left(),
            KeyCode::Right => self.right(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Char('a') if ctrl => self.home(),
            KeyCode::Char('e') if ctrl => self.end(),
            KeyCode::Char('u') if ctrl => self.clear_to_start(),
            KeyCode::Char('k') if ctrl => self.clear_to_end(),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c),
            _ => return false,
        }
        true
    }

    /// Spans showing the text, with a reverse-video cursor when `focused`.
    pub fn spans(&self, focused: bool) -> Vec<Span<'static>> {
        if !focused {
            return vec![Span::raw(self.text.clone())];
        }
        let b = self.byte_at(self.cursor);
        let (before, rest) = self.text.split_at(b);
        let mut chars = rest.chars();
        let at = chars.next();
        let after: String = chars.collect();
        let cursor_style = Style::default().add_modifier(Modifier::REVERSED);
        vec![
            Span::raw(before.to_string()),
            Span::styled(at.map_or(" ".to_string(), |c| c.to_string()), cursor_style),
            Span::raw(after),
        ]
    }
}

impl Deref for TextInput {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for TextInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<&str> for TextInput {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for TextInput {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

impl PartialEq<str> for TextInput {
    fn eq(&self, other: &str) -> bool {
        self.text == other
    }
}

impl PartialEq<&str> for TextInput {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn edits_at_the_cursor_including_wide_chars() {
        let mut t = TextInput::new("任务ab");
        assert_eq!(t.cursor(), 4);
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Char('X')));
        assert_eq!(t, "任务Xab");
        t.handle_key(&key(KeyCode::Home));
        t.handle_key(&key(KeyCode::Delete));
        assert_eq!(t, "务Xab");
        t.handle_key(&key(KeyCode::End));
        t.handle_key(&key(KeyCode::Backspace));
        assert_eq!(t, "务Xa");
        t.handle_key(&key(KeyCode::Left));
        t.handle_key(&key(KeyCode::Backspace));
        assert_eq!((t.as_str(), t.cursor()), ("务a", 1));
        // Bounds are clamped.
        for _ in 0..5 {
            t.handle_key(&key(KeyCode::Right));
        }
        assert_eq!(t.cursor(), 2);
        t.handle_key(&key(KeyCode::Delete));
        assert_eq!(t, "务a");
    }

    #[test]
    fn ctrl_shortcuts_and_unhandled_keys() {
        let mut t = TextInput::new("hello world");
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        t.handle_key(&ctrl('a'));
        assert_eq!(t.cursor(), 0);
        t.handle_key(&ctrl('e'));
        for _ in 0..5 {
            t.handle_key(&key(KeyCode::Left));
        }
        t.handle_key(&ctrl('k'));
        assert_eq!(t, "hello ");
        t.handle_key(&ctrl('u'));
        assert_eq!((t.as_str(), t.cursor()), ("", 0));
        // Ctrl-modified letters are never inserted; Enter / Esc / Tab are left to the modal.
        assert!(!t.handle_key(&ctrl('x')));
        assert!(!t.handle_key(&key(KeyCode::Enter)));
        assert!(!t.handle_key(&key(KeyCode::Esc)));
        assert!(!t.handle_key(&key(KeyCode::Tab)));
        assert_eq!(t, "");
    }
}

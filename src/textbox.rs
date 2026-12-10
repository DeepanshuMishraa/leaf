//! A few lines of text the person types into a terminal view: the comment
//! box on the design canvas. Its keys match the diff view's comment box:
//! `enter` saves, `alt+enter` or `ctrl+j` starts a new line, `esc` cancels.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

/// What a key did to the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// The text or the cursor changed, or nothing did.
    Typed,
    Save,
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextBox {
    text: Vec<char>,
    cursor: usize,
}

impl TextBox {
    /// A box holding `text`, with the cursor at its end.
    pub fn with(text: &str) -> Self {
        let text: Vec<char> = text.chars().filter(|ch| *ch != '\r').collect();
        TextBox {
            cursor: text.len(),
            text,
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn chars(&self) -> &[char] {
        &self.text
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn insert(&mut self, text: &str) {
        for ch in text.chars().filter(|ch| *ch != '\r') {
            self.text.insert(self.cursor, ch);
            self.cursor += 1;
        }
    }

    pub fn key(&mut self, key: &KeyEvent) -> Edit {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('j') => self.insert("\n"),
                KeyCode::Char('w') => self.delete_word(),
                KeyCode::Char('u') => {
                    self.text.drain(..self.cursor);
                    self.cursor = 0;
                }
                KeyCode::Char('a') => self.home(),
                KeyCode::Char('e') => self.end(),
                _ => {}
            }
            return Edit::Typed;
        }
        match key.code {
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.insert("\n");
            }
            KeyCode::Enter => return Edit::Save,
            KeyCode::Esc => return Edit::Cancel,
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => self.delete_word(),
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
            }
            KeyCode::Delete => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::SUPER) => {
                self.insert(&ch.to_string());
            }
            KeyCode::Tab => self.insert("  "),
            _ => {}
        }
        Edit::Typed
    }

    fn home(&mut self) {
        self.cursor = self.text[..self.cursor]
            .iter()
            .rposition(|ch| *ch == '\n')
            .map_or(0, |at| at + 1);
    }

    fn end(&mut self) {
        self.cursor = self.text[self.cursor..]
            .iter()
            .position(|ch| *ch == '\n')
            .map_or(self.text.len(), |at| self.cursor + at);
    }

    fn delete_word(&mut self) {
        let mut at = self.cursor;
        while at > 0 && self.text[at - 1].is_whitespace() {
            at -= 1;
        }
        while at > 0 && !self.text[at - 1].is_whitespace() {
            at -= 1;
        }
        self.text.drain(at..self.cursor);
        self.cursor = at;
    }

    /// The text split into lines of at most `width` columns, as ranges of
    /// characters, and the line that holds the cursor.
    pub fn wrap(&self, width: usize) -> (Vec<(usize, usize)>, usize) {
        let width = width.max(1);
        let mut lines = Vec::new();
        let (mut start, mut column) = (0, 0);
        for (at, ch) in self.text.iter().enumerate() {
            if *ch == '\n' {
                lines.push((start, at));
                start = at + 1;
                column = 0;
                continue;
            }
            let cells = ch.width().unwrap_or(0);
            if column + cells > width && at > start {
                lines.push((start, at));
                start = at;
                column = 0;
            }
            column += cells;
        }
        lines.push((start, self.text.len()));
        let cursor = lines
            .iter()
            .rposition(|(start, _)| *start <= self.cursor)
            .unwrap_or(0);
        (lines, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn typing_edits_at_the_cursor_and_enter_saves_while_alt_enter_starts_a_line() {
        let mut text = TextBox::with("ac");
        text.key(&press(KeyCode::Left, KeyModifiers::NONE));
        text.key(&press(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(text.text(), "abc");
        text.key(&press(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(
            text.key(&press(KeyCode::Enter, KeyModifiers::ALT)),
            Edit::Typed
        );
        text.insert("d");
        assert_eq!(text.text(), "abc\nd");
        assert_eq!(
            text.key(&press(KeyCode::Enter, KeyModifiers::NONE)),
            Edit::Save
        );
        assert_eq!(
            text.key(&press(KeyCode::Esc, KeyModifiers::NONE)),
            Edit::Cancel
        );
    }

    #[test]
    fn a_word_goes_with_ctrl_w_and_a_line_start_with_ctrl_u() {
        let mut text = TextBox::with("make it bigger");
        text.key(&press(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(text.text(), "make it ");
        text.key(&press(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(text.text(), "");
    }

    #[test]
    fn long_text_wraps_at_the_width_and_names_the_cursor_line() {
        let text = TextBox::with("abcdef\ngh");
        let (lines, cursor) = text.wrap(4);
        assert_eq!(lines, [(0, 4), (4, 6), (7, 9)]);
        assert_eq!(cursor, 2);
    }
}

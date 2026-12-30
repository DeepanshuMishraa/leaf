//! A few lines of text the person types into a terminal view: the comment
//! box on the design canvas, the comments and notes in `leaf diff` and
//! `leaf plan`, the reader's Ask box. `enter` saves, `shift+enter`,
//! `alt+enter` or `ctrl+j` starts a new line, `esc` cancels, and the arrows,
//! `home`, `end`, `ctrl+a` and `ctrl+e` move the cursor.
//!
//! A view with other meanings for a key matches it before it hands the key
//! to `TextBox::key`. A view with its own editor can still share the cursor
//! moves through `line_start`, `line_end`, `above` and `below`.
//!
//! A one-line field, such as a find bar or a list filter, hands its keys to
//! `TextBox::line_key` and draws itself with `TextBox::shown`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::cell::Cell;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthChar;

/// What a key did to the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// The text or the cursor changed, or nothing did.
    Typed,
    Save,
    Cancel,
}

#[derive(Debug, Clone, Default)]
pub struct TextBox {
    text: Vec<char>,
    cursor: usize,
    /// The width the box was last drawn at, so ↑ and ↓ follow the wrapped
    /// rows the person sees. Zero until the first draw.
    drawn_width: Cell<usize>,
}

/// Two boxes are equal when their text and cursor are; where each was last
/// drawn doesn't count.
impl PartialEq for TextBox {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.cursor == other.cursor
    }
}

impl Eq for TextBox {}

impl From<&str> for TextBox {
    fn from(text: &str) -> Self {
        TextBox::with(text)
    }
}

impl TextBox {
    /// A box holding `text`, with the cursor at its end.
    pub fn with(text: &str) -> Self {
        let text: Vec<char> = text.chars().filter(|ch| *ch != '\r').collect();
        TextBox {
            cursor: text.len(),
            text,
            drawn_width: Cell::new(0),
        }
    }

    /// A box holding `text` exactly as given, `\r` included, with the cursor
    /// at its end. For a value read from a file, such as a quoted CSV cell,
    /// that must come back unchanged when the person saves without editing.
    pub fn exact(text: &str) -> Self {
        let text: Vec<char> = text.chars().collect();
        TextBox {
            cursor: text.len(),
            text,
            drawn_width: Cell::new(0),
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// The number of characters before the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// The line the cursor is on, counting lines split at `\n`, and the
    /// number of characters before the cursor on it.
    pub fn position(&self) -> (usize, usize) {
        let before = &self.text[..self.cursor];
        let line = before.iter().filter(|ch| **ch == '\n').count();
        (line, self.cursor - line_start(&self.text, self.cursor))
    }

    /// The text with `caret` drawn at the cursor.
    pub fn with_caret(&self, caret: char) -> String {
        let mut shown: String = self.text[..self.cursor].iter().collect();
        shown.push(caret);
        shown.extend(&self.text[self.cursor..]);
        shown
    }

    pub fn insert(&mut self, text: &str) {
        for ch in text.chars().filter(|ch| *ch != '\r') {
            self.text.insert(self.cursor, ch);
            self.cursor += 1;
        }
    }

    /// Inserts the first line of `text`, for a field that holds one line.
    pub fn insert_line(&mut self, text: &str) {
        self.insert(text.lines().next().unwrap_or_default());
    }

    /// A key in a field that holds one line: the editing and cursor keys of
    /// `key`, and nothing for `enter`, `esc`, `tab`, the up and down arrows
    /// or `ctrl+j`, which the view decides. Says whether the text changed.
    pub fn line_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.modifiers.contains(KeyModifiers::SUPER) {
            match key.code {
                KeyCode::Up => {
                    self.jump_start();
                    return false;
                }
                KeyCode::Down => {
                    self.jump_end();
                    return false;
                }
                _ => {}
            }
        }
        if matches!(
            key.code,
            KeyCode::Enter
                | KeyCode::Esc
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Up
                | KeyCode::Down
        ) || (ctrl && key.code == KeyCode::Char('j'))
        {
            return false;
        }
        match key.code {
            KeyCode::Home => {
                self.jump_start();
                return false;
            }
            KeyCode::End => {
                self.jump_end();
                return false;
            }
            KeyCode::Left if key.modifiers.contains(KeyModifiers::SUPER) => {
                self.jump_start();
                return false;
            }
            KeyCode::Right if key.modifiers.contains(KeyModifiers::SUPER) => {
                self.jump_end();
                return false;
            }
            KeyCode::Char('a') if ctrl => {
                self.jump_start();
                return false;
            }
            KeyCode::Char('e') if ctrl => {
                self.jump_end();
                return false;
            }
            _ => {}
        }
        let before = self.text.clone();
        self.key(key);
        self.text != before
    }

    pub fn key(&mut self, key: &KeyEvent) -> Edit {
        if let Some(to) = jump(&self.text, self.cursor, key) {
            self.cursor = to;
            return Edit::Typed;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('j') => self.insert("\n"),
                KeyCode::Char('w') | KeyCode::Backspace => self.delete_word(),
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
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.left(),
            KeyCode::Right => self.right(),
            KeyCode::Up => self.up(),
            KeyCode::Down => self.down(),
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

    /// Moves to the same column on the row above, or the end of it when it
    /// is shorter. From the first row the cursor goes to the start.
    pub fn up(&mut self) {
        self.cursor = match self.drawn_width.get() {
            0 => above(&self.text, self.cursor),
            width => self.row_step(width, false),
        };
    }

    /// Moves to the same column on the row below, or the end of it when it
    /// is shorter. From the last row the cursor goes to the end.
    pub fn down(&mut self) {
        self.cursor = match self.drawn_width.get() {
            0 => below(&self.text, self.cursor),
            width => self.row_step(width, true),
        };
    }

    /// The cursor moved to the same column on the wrapped row below or
    /// above, or to the end or start of the text from the last or first row.
    fn row_step(&self, width: usize, down: bool) -> usize {
        let (rows, row) = self.wrap(width);
        let target = match (down, row) {
            (true, row) if row + 1 < rows.len() => row + 1,
            (true, _) => return self.text.len(),
            (false, 0) => return 0,
            (false, row) => row - 1,
        };
        let cells = |from: usize, to: usize| -> usize {
            self.text[from..to]
                .iter()
                .map(|ch| ch.width().unwrap_or(0))
                .sum()
        };
        let column = cells(rows[row].0, self.cursor);
        let (start, end) = rows[target];
        // A row broken mid-text ends where the next one starts; the cursor
        // there would sit on the next row, so the row ends one before it.
        let last = match rows.get(target + 1) {
            Some(&(next, _)) if next == end && end > start => end - 1,
            _ => end,
        };
        let mut at = start;
        while at < last && cells(start, at + 1) <= column {
            at += 1;
        }
        at
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.len());
    }

    /// The start of the whole text, for a field that holds one line even
    /// when its text has a `\n`.
    pub fn jump_start(&mut self) {
        self.cursor = 0;
    }

    /// The end of the whole text.
    pub fn jump_end(&mut self) {
        self.cursor = self.text.len();
    }

    pub fn home(&mut self) {
        self.cursor = line_start(&self.text, self.cursor);
    }

    pub fn end(&mut self) {
        self.cursor = line_end(&self.text, self.cursor);
    }

    /// Deletes the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.cursor);
        }
    }

    /// Deletes the character at the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.text.len() {
            self.text.remove(self.cursor);
        }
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

    /// The text before and after the cursor, cut to `room` columns together
    /// so the cursor stays in view. A view draws its caret between them.
    pub fn shown(&self, room: usize) -> (String, String) {
        let cells = |chars: &[char]| {
            chars
                .iter()
                // A control character, such as a `\n`, is drawn as one space.
                .map(|ch| ch.width().unwrap_or(1))
                .sum::<usize>()
        };
        let (before, after) = self.text.split_at(self.cursor);
        let (before_width, after_width) = (cells(before), cells(after));
        let after_keep = if before_width + after_width <= room {
            after_width
        } else {
            after_width.min((room / 3).max(room.saturating_sub(before_width)))
        };
        let before_keep = room - after_keep;
        let mut used = 0;
        let mut start = before.len();
        while start > 0 {
            let next = used + before[start - 1].width().unwrap_or(1);
            if next > before_keep {
                break;
            }
            used = next;
            start -= 1;
        }
        let mut used = 0;
        let mut end = 0;
        while end < after.len() {
            let next = used + after[end].width().unwrap_or(1);
            if next > after_keep {
                break;
            }
            used = next;
            end += 1;
        }
        (
            before[start..].iter().collect(),
            after[..end].iter().collect(),
        )
    }

    /// The lines of the text wrapped at `width`, with the cursor as a reversed
    /// cell. When the text is taller than `rows`, the last `rows` lines up
    /// to the cursor's show.
    pub fn lines(&self, width: usize, rows: usize) -> Vec<Line<'static>> {
        let (wrapped, cursor_line) = self.wrap(width);
        let first = (cursor_line + 1).saturating_sub(rows);
        self.lines_from(&wrapped, cursor_line, first, rows)
    }

    /// Up to `rows` lines from line `first`, with the cursor as a reversed
    /// cell, for a view that keeps its own scroll. `wrapped` and
    /// `cursor_line` are what `wrap` returned. Lines out of view aren't built.
    pub fn lines_from(
        &self,
        wrapped: &[(usize, usize)],
        cursor_line: usize,
        first: usize,
        rows: usize,
    ) -> Vec<Line<'static>> {
        let cursor = Style::new().add_modifier(Modifier::REVERSED);
        wrapped
            .iter()
            .enumerate()
            .skip(first)
            .take(rows)
            .map(|(at, &(start, end))| {
                let mut spans: Vec<Span<'static>> = Vec::new();
                // Each grapheme cluster stays in one span: ratatui drops a
                // span holding only a combining mark or a joiner.
                let row: String = self.text[start..end].iter().collect();
                let mut char_at = start;
                for cluster in row.graphemes(true) {
                    let len = cluster.chars().count();
                    let style = if (char_at..char_at + len).contains(&self.cursor) {
                        cursor
                    } else {
                        Style::new()
                    };
                    spans.push(Span::styled(cluster.to_owned(), style));
                    char_at += len;
                }
                if at == cursor_line && self.cursor == end {
                    spans.push(Span::styled(" ", cursor));
                }
                Line::from(spans)
            })
            .collect()
    }

    /// The text split into lines of at most `width` columns, as ranges of
    /// characters, and the line that holds the cursor.
    pub fn wrap(&self, width: usize) -> (Vec<(usize, usize)>, usize) {
        let width = width.max(1);
        self.drawn_width.set(width);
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

/// Where the line holding `cursor` starts. Lines are split at `\n`.
pub fn line_start(text: &[char], cursor: usize) -> usize {
    text[..cursor.min(text.len())]
        .iter()
        .rposition(|ch| *ch == '\n')
        .map_or(0, |at| at + 1)
}

/// Where the line holding `cursor` ends, at its `\n` or the end of the text.
pub fn line_end(text: &[char], cursor: usize) -> usize {
    let cursor = cursor.min(text.len());
    text[cursor..]
        .iter()
        .position(|ch| *ch == '\n')
        .map_or(text.len(), |at| cursor + at)
}

/// Where a cursor key with a modifier moves `cursor`, as in macOS text
/// fields: `alt` or `ctrl` with ←/→ (and `alt+b`/`alt+f`, which many
/// terminals send for them) moves by a word, `cmd` with ←/→ to the line's
/// start or end, and `cmd` with ↑/↓ or `ctrl` with `home`/`end` to the
/// start or end of the text. None for any other key.
pub fn jump(text: &[char], cursor: usize, key: &KeyEvent) -> Option<usize> {
    let held = |m| key.modifiers.contains(m);
    let word = held(KeyModifiers::ALT) || held(KeyModifiers::CONTROL);
    Some(match key.code {
        KeyCode::Left if held(KeyModifiers::SUPER) => line_start(text, cursor),
        KeyCode::Right if held(KeyModifiers::SUPER) => line_end(text, cursor),
        KeyCode::Up if held(KeyModifiers::SUPER) => 0,
        KeyCode::Down if held(KeyModifiers::SUPER) => text.len(),
        KeyCode::Home if held(KeyModifiers::CONTROL) => 0,
        KeyCode::End if held(KeyModifiers::CONTROL) => text.len(),
        KeyCode::Left if word => word_before(text, cursor),
        KeyCode::Right if word => word_after(text, cursor),
        KeyCode::Char('b') if held(KeyModifiers::ALT) => word_before(text, cursor),
        KeyCode::Char('f') if held(KeyModifiers::ALT) => word_after(text, cursor),
        _ => return None,
    })
}

/// The start of the word before `cursor`, past any spaces and punctuation.
pub fn word_before(text: &[char], cursor: usize) -> usize {
    let mut at = cursor.min(text.len());
    while at > 0 && !text[at - 1].is_alphanumeric() {
        at -= 1;
    }
    while at > 0 && text[at - 1].is_alphanumeric() {
        at -= 1;
    }
    at
}

/// The end of the word after `cursor`, past any spaces and punctuation.
pub fn word_after(text: &[char], cursor: usize) -> usize {
    let mut at = cursor.min(text.len());
    while at < text.len() && !text[at].is_alphanumeric() {
        at += 1;
    }
    while at < text.len() && text[at].is_alphanumeric() {
        at += 1;
    }
    at
}

/// `cursor` moved to the same column on the line above, or to the end of that
/// line when it is shorter. From the first line it goes to the start.
pub fn above(text: &[char], cursor: usize) -> usize {
    let start = line_start(text, cursor);
    if start == 0 {
        return 0;
    }
    let before = line_start(text, start - 1);
    (before + (cursor - start)).min(start - 1)
}

/// `cursor` moved to the same column on the line below, or to the end of that
/// line when it is shorter. From the last line it goes to the end.
pub fn below(text: &[char], cursor: usize) -> usize {
    let end = line_end(text, cursor);
    if end >= text.len() {
        return text.len();
    }
    let next = end + 1;
    (next + (cursor - line_start(text, cursor))).min(line_end(text, next))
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
    fn up_and_down_keep_the_column_and_go_to_the_ends_past_the_first_and_last_line() {
        let mut text = TextBox::with("abcd\nx\nefgh");
        text.key(&press(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(text.position(), (2, 3));
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.position(), (1, 1), "a short line ends the move");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.position(), (0, 1));
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.position(), (0, 0), "above the first line is its start");
        text.key(&press(KeyCode::Right, KeyModifiers::NONE));
        text.key(&press(KeyCode::Down, KeyModifiers::NONE));
        text.key(&press(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(text.position(), (2, 1));
        text.key(&press(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(text.position(), (2, 4), "below the last line is its end");
        text.key(&press(KeyCode::Char('Z'), KeyModifiers::NONE));
        assert_eq!(text.text(), "abcd\nx\nefghZ");
    }

    #[test]
    fn ctrl_a_and_ctrl_e_go_to_the_start_and_end_of_the_line() {
        let mut text = TextBox::with("one\ntwo");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        text.key(&press(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(text.position(), (0, 3));
        text.key(&press(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(text.position(), (0, 0));
    }

    #[test]
    fn the_caret_and_the_reversed_cell_sit_at_the_cursor() {
        let mut text = TextBox::with("abc");
        text.key(&press(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "ab|c");
        let lines = text.lines(10, 3);
        let reversed: Vec<&str> = lines[0]
            .spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::REVERSED))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(reversed, ["c"]);
    }

    #[test]
    fn a_one_line_field_leaves_enter_esc_tab_and_the_vertical_arrows_to_the_view() {
        let mut text = TextBox::from("ab");
        for code in [
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::Up,
            KeyCode::Down,
        ] {
            assert!(!text.line_key(&press(code, KeyModifiers::NONE)));
        }
        assert!(!text.line_key(&press(KeyCode::Char('j'), KeyModifiers::CONTROL)));
        assert_eq!(text.text(), "ab");
        assert!(!text.line_key(&press(KeyCode::Left, KeyModifiers::NONE)));
        assert!(text.line_key(&press(KeyCode::Char('x'), KeyModifiers::NONE)));
        assert_eq!(text.with_caret('|'), "ax|b");
        text.insert_line("1\n2");
        assert_eq!(text.text(), "ax1b");
    }

    #[test]
    fn a_one_line_field_goes_to_the_start_and_end_of_the_whole_text() {
        let mut text = TextBox::from("ab\ncd");
        text.line_key(&press(KeyCode::Left, KeyModifiers::NONE));
        text.line_key(&press(KeyCode::Home, KeyModifiers::NONE));
        assert_eq!(text.position(), (0, 0));
        text.line_key(&press(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(text.position(), (1, 2));
        text.line_key(&press(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(text.position(), (0, 0));
        text.line_key(&press(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(text.position(), (1, 2));
    }

    #[test]
    fn a_narrow_room_shows_the_text_around_the_cursor() {
        let mut text = TextBox::from("abcdefghij");
        assert_eq!(text.shown(20), ("abcdefghij".to_owned(), String::new()));
        assert_eq!(text.shown(4), ("ghij".to_owned(), String::new()));
        for _ in 0..5 {
            text.left();
        }
        assert_eq!(text.shown(6), ("bcde".to_owned(), "fg".to_owned()));
        text.home();
        assert_eq!(text.shown(4), (String::new(), "abcd".to_owned()));
    }

    #[test]
    fn long_text_wraps_at_the_width_and_names_the_cursor_line() {
        let text = TextBox::with("abcdef\ngh");
        let (lines, cursor) = text.wrap(4);
        assert_eq!(lines, [(0, 4), (4, 6), (7, 9)]);
        assert_eq!(cursor, 2);
    }

    #[test]
    fn alt_or_ctrl_arrows_move_by_word_and_cmd_arrows_to_the_ends() {
        let mut text = TextBox::with("make it, bigger\nnow");
        let alt = |code| press(code, KeyModifiers::ALT);
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        text.key(&press(KeyCode::End, KeyModifiers::NONE));
        text.key(&alt(KeyCode::Left));
        assert_eq!(text.with_caret('|'), "make it, |bigger\nnow");
        text.key(&press(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(text.with_caret('|'), "make |it, bigger\nnow");
        text.key(&alt(KeyCode::Char('b')));
        assert_eq!(text.with_caret('|'), "|make it, bigger\nnow");
        text.key(&alt(KeyCode::Right));
        text.key(&alt(KeyCode::Char('f')));
        assert_eq!(text.with_caret('|'), "make it|, bigger\nnow");
        text.key(&press(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "make it, bigger|\nnow");
        text.key(&press(KeyCode::Left, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "|make it, bigger\nnow");
        text.key(&press(KeyCode::Down, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "make it, bigger\nnow|");
        text.key(&press(KeyCode::Home, KeyModifiers::CONTROL));
        assert_eq!(text.with_caret('|'), "|make it, bigger\nnow");
        assert_eq!(text.text(), "make it, bigger\nnow");
    }

    #[test]
    fn up_and_down_follow_the_wrapped_rows_once_drawn_and_go_to_the_ends_past_them() {
        let mut text = TextBox::with("abcdefghij");
        text.lines(4, 10);
        text.key(&press(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "abcdefghi|j");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "abcde|fghij");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "a|bcdefghij");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "|abcdefghij");
        text.key(&press(KeyCode::Right, KeyModifiers::NONE));
        text.key(&press(KeyCode::Right, KeyModifiers::NONE));
        text.key(&press(KeyCode::Right, KeyModifiers::NONE));
        text.key(&press(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "abcdefg|hij");
        text.key(&press(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "abcdefghij|");
        text.key(&press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(text.with_caret('|'), "abcdef|ghij");
    }

    #[test]
    fn combining_accents_and_joined_emoji_are_drawn_whole_and_keep_the_text() {
        let typed = "e\u{301}x\u{1F469}\u{200D}\u{1F4BB}";
        let mut text = TextBox::with(typed);
        text.jump_start();
        let lines = text.lines(20, 1);
        let drawn: Vec<&str> = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(drawn, ["e\u{301}", "x", "\u{1F469}\u{200D}\u{1F4BB}"]);
        assert!(
            lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
        assert_eq!(text.text(), typed);
    }

    #[test]
    fn lines_from_any_line_are_those_of_the_whole_text() {
        let mut text = TextBox::with("one two\nthree\n\nfour five six");
        for _ in 0..3 {
            text.up();
        }
        let (wrapped, cursor_line) = text.wrap(4);
        let whole = text.lines_from(&wrapped, cursor_line, 0, wrapped.len());
        assert_eq!(whole.len(), wrapped.len());
        for first in 0..=wrapped.len() {
            let some = text.lines_from(&wrapped, cursor_line, first, 2);
            let last = (first + 2).min(whole.len());
            assert_eq!(some, whole[first..last], "from line {first}");
        }
    }

    #[test]
    fn an_exact_box_keeps_carriage_returns() {
        assert_eq!(TextBox::exact("ab\r\ncd\r").text(), "ab\r\ncd\r");
        assert_eq!(TextBox::with("ab\r\ncd").text(), "ab\ncd");
    }

    #[test]
    fn a_one_line_field_takes_word_jumps_and_cmd_arrows_to_its_ends() {
        let mut text = TextBox::with("one two");
        assert!(!text.line_key(&press(KeyCode::Left, KeyModifiers::ALT)));
        assert_eq!(text.with_caret('|'), "one |two");
        text.line_key(&press(KeyCode::Left, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "|one two");
        text.line_key(&press(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "one two|");
        text.line_key(&press(KeyCode::Up, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "|one two");
        text.line_key(&press(KeyCode::Down, KeyModifiers::SUPER));
        assert_eq!(text.with_caret('|'), "one two|");
    }
}

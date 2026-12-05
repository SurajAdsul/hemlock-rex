//! A multi-line text box: Enter submits, alt+enter, shift+enter or ctrl+j
//! starts a new line, Esc cancels.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Input {
    text: String,
    /// A byte offset on a char boundary.
    cursor: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Editing,
    Submit,
    Cancel,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter if alt || shift => self.insert("\n"),
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Enter => return Outcome::Submit,
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            KeyCode::Char('u') if ctrl => {
                let start = self.line_start();
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Backspace if ctrl || alt => self.delete_word(),
            KeyCode::Char(c) if !ctrl => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => {
                if let Some(c) = self.text[..self.cursor].chars().next_back() {
                    self.cursor -= c.len_utf8();
                    self.text.remove(self.cursor);
                }
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            KeyCode::Left => {
                if let Some(c) = self.text[..self.cursor].chars().next_back() {
                    self.cursor -= c.len_utf8();
                }
            }
            KeyCode::Right => {
                if let Some(c) = self.text[self.cursor..].chars().next() {
                    self.cursor += c.len_utf8();
                }
            }
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            _ => {}
        }
        Outcome::Editing
    }

    pub fn paste(&mut self, text: &str) {
        self.insert(&text.replace("\r\n", "\n").replace('\r', "\n"));
    }

    fn insert(&mut self, s: &str) {
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }

    fn delete_word(&mut self) {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end_matches([' ', '\t']);
        let start = trimmed
            .rfind([' ', '\t', '\n'])
            .map_or(0, |i| i + 1)
            .min(trimmed.len());
        self.text.drain(start..self.cursor);
        self.cursor = start;
    }

    /// The text cut into rows of at most `width` columns, and the cursor's
    /// column and row in them.
    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let mut col = 0;
        let mut cursor = (0, 0);
        for (i, c) in self.text.char_indices() {
            if i == self.cursor {
                cursor = (col, rows.len() - 1);
            }
            if c == '\n' {
                rows.push(String::new());
                col = 0;
                continue;
            }
            let w = c.width().unwrap_or(0);
            if col + w > width {
                rows.push(String::new());
                col = 0;
            }
            rows.last_mut().expect("rows starts non-empty").push(c);
            col += w;
        }
        if self.cursor == self.text.len() {
            if col >= width {
                rows.push(String::new());
                col = 0;
            }
            cursor = (col, rows.len() - 1);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(text: &str) -> Input {
        let mut input = Input::default();
        for c in text.chars() {
            input.key(key(KeyCode::Char(c)));
        }
        input
    }

    #[test]
    fn enter_submits_and_alt_enter_starts_a_line() {
        let mut input = typed("one");
        assert_eq!(
            input.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            Outcome::Editing
        );
        input.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        input.paste("two\r\nthree");
        assert_eq!(input.text(), "one\n\ntwo\nthree");
        assert_eq!(input.key(key(KeyCode::Enter)), Outcome::Submit);
        assert_eq!(input.key(key(KeyCode::Esc)), Outcome::Cancel);
    }

    #[test]
    fn edits_at_the_cursor() {
        let mut input = typed("héllo world");
        input.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(input.text(), "héllo ");
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Left));
        input.key(key(KeyCode::Backspace));
        input.key(key(KeyCode::Char('e')));
        assert_eq!(input.text(), "héleo ");
        input.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        input.key(key(KeyCode::Delete));
        assert_eq!(input.text(), "éleo ");
        input.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        input.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(input.text(), "");
    }

    #[test]
    fn rows_wrap_and_place_the_cursor() {
        let mut input = typed("abcdef");
        input.paste("\ngh");
        let (rows, cursor) = input.rows(4);
        assert_eq!(rows, ["abcd", "ef", "gh"]);
        assert_eq!(cursor, (2, 2));
        input.key(key(KeyCode::Home));
        assert_eq!(input.rows(4).1, (0, 2));
        assert_eq!(
            typed("abcd").rows(4),
            (vec!["abcd".into(), String::new()], (0, 1))
        );
    }
}

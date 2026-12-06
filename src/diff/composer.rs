//! The text of the box an ask or a comment is written in: a cursor that
//! moves, wrapping to the box's width, and what a key asks the box to do.
//! Ported from leaf's `Composer` (diffview.rs).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// Text lines the box shows at most before it scrolls.
pub const MAX_ROWS: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editor {
    text: Vec<char>,
    cursor: usize,
}

/// What a key asks of the box beyond editing its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    None,
    /// enter: what the box is for, saving a comment or asking.
    Enter,
    /// ctrl+enter: send to the agent.
    Agent,
    /// ctrl+g: post to the PR, after asking.
    Post,
    Cancel,
}

impl Editor {
    /// The box holding `text`, with the cursor at its end.
    pub fn new(text: &str) -> Editor {
        let text: Vec<char> = text.chars().collect();
        Editor {
            cursor: text.len(),
            text,
        }
    }

    pub fn text(&self) -> String {
        self.text.iter().collect()
    }

    /// The text without the blank lines and spaces around it.
    pub fn body(&self) -> String {
        self.text().trim().to_owned()
    }

    /// Types `text` at the cursor, as a paste does; carriage returns go.
    pub fn insert(&mut self, text: &str) {
        for c in text.chars().filter(|c| *c != '\r') {
            self.text.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .iter()
            .rposition(|c| *c == '\n')
            .map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(self.text.len(), |at| self.cursor + at)
    }

    /// Deletes the word before the cursor and the spaces after it, as
    /// ctrl+w does in a shell.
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

    pub fn edit(&mut self, key: KeyEvent) -> Edit {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Enter if ctrl => return Edit::Agent,
            KeyCode::Enter if alt || shift => self.insert("\n"),
            KeyCode::Enter => return Edit::Enter,
            KeyCode::Esc => return Edit::Cancel,
            KeyCode::Char('g') if ctrl => return Edit::Post,
            KeyCode::Char('j') if ctrl => self.insert("\n"),
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Backspace if alt => self.delete_word(),
            KeyCode::Char('u') if ctrl => {
                let start = self.line_start();
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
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
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Tab => self.insert("  "),
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::SUPER) => {
                self.insert(&c.to_string());
            }
            _ => {}
        }
        Edit::None
    }

    /// The text cut into screen lines at most `width` columns wide, as
    /// `start..end` of the text, and the line the cursor is on.
    fn wrap(&self, width: usize) -> (Vec<(usize, usize)>, usize) {
        let width = width.max(1);
        let mut lines = Vec::new();
        let (mut start, mut column) = (0, 0);
        for (at, c) in self.text.iter().enumerate() {
            if *c == '\n' {
                lines.push((start, at));
                start = at + 1;
                column = 0;
                continue;
            }
            let cells = c.width().unwrap_or(0);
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

    /// How many screen lines the text takes at `width`, up to
    /// [`MAX_ROWS`].
    pub fn rows(&self, width: usize) -> usize {
        self.wrap(width).0.len().clamp(1, MAX_ROWS)
    }

    /// The text as screen lines at `width`, `rows` of them scrolled to
    /// show the cursor, which is drawn reversed.
    pub fn lines(&self, width: usize, rows: usize) -> Vec<Line<'static>> {
        let (lines, at) = self.wrap(width);
        let rows = rows.max(1);
        let top = (at + 1).saturating_sub(rows);
        let cursor = Style::new().add_modifier(Modifier::REVERSED);
        lines
            .iter()
            .enumerate()
            .skip(top)
            .take(rows)
            .map(|(n, &(start, end))| {
                let mut spans = Vec::new();
                let mut plain = String::new();
                for k in start..end {
                    if k == self.cursor {
                        spans.push(Span::raw(std::mem::take(&mut plain)));
                        spans.push(Span::styled(self.text[k].to_string(), cursor));
                    } else {
                        plain.push(self.text[k]);
                    }
                }
                spans.push(Span::raw(plain));
                // The cursor after the line's last character.
                if n == at && self.cursor == end {
                    spans.push(Span::styled(" ", cursor));
                }
                Line::from(spans)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn with(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn typed(editor: &mut Editor, text: &str) {
        for c in text.chars() {
            editor.edit(key(KeyCode::Char(c)));
        }
    }

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn enter_ctrl_enter_ctrl_g_and_esc_ask_the_box_to_act_and_alt_enter_adds_a_line() {
        let mut box_ = Editor::default();
        typed(&mut box_, "why");
        assert_eq!(
            box_.edit(with(KeyCode::Enter, KeyModifiers::ALT)),
            Edit::None
        );
        assert_eq!(
            box_.edit(with(KeyCode::Enter, KeyModifiers::SHIFT)),
            Edit::None
        );
        assert_eq!(
            box_.edit(with(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            Edit::None
        );
        typed(&mut box_, "here?");
        assert_eq!(box_.text(), "why\n\n\nhere?");
        assert_eq!(box_.edit(key(KeyCode::Enter)), Edit::Enter);
        assert_eq!(
            box_.edit(with(KeyCode::Enter, KeyModifiers::CONTROL)),
            Edit::Agent
        );
        assert_eq!(
            box_.edit(with(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            Edit::Post
        );
        assert_eq!(box_.edit(key(KeyCode::Esc)), Edit::Cancel);
        assert_eq!(box_.body(), "why\n\n\nhere?");
    }

    #[test]
    fn the_cursor_moves_and_text_goes_in_where_it_is() {
        let mut box_ = Editor::new("one two");
        box_.edit(key(KeyCode::Home));
        typed(&mut box_, ">");
        box_.edit(key(KeyCode::End));
        box_.edit(key(KeyCode::Left));
        box_.edit(key(KeyCode::Backspace));
        box_.edit(key(KeyCode::Delete));
        assert_eq!(box_.text(), ">one t");
        box_.insert("wo\r\nthree");
        assert_eq!(box_.text(), ">one two\nthree");
        // ctrl+u deletes back to the start of its own line only.
        box_.edit(with(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(box_.text(), ">one two\n");
        typed(&mut box_, "a b  ");
        box_.edit(with(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(box_.text(), ">one two\na ");
    }

    #[test]
    fn long_text_wraps_and_the_box_scrolls_to_keep_the_cursor_in_view() {
        let mut box_ = Editor::new("abcdefghij");
        assert_eq!(plain(&box_.lines(4, 5)), ["abcd", "efgh", "ij "]);
        assert_eq!(box_.rows(4), 3);
        box_.insert("\n1\n2\n3\n4");
        assert_eq!(box_.rows(4), MAX_ROWS);
        assert_eq!(plain(&box_.lines(4, 3)), ["2", "3", "4 "]);
        for _ in 0..20 {
            box_.edit(key(KeyCode::Left));
        }
        assert_eq!(plain(&box_.lines(4, 2)), ["abcd", "efgh"]);
    }
}

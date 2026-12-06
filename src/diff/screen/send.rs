//! `S`: the draft comments and notes go to the agent as one review, with
//! the verdict picked; and leaving asks again while any are unsent. Ported from
//! leaf's `open_verdict`, `send_review` and `ask_quit` (diffview.rs).

use super::*;
use crate::diff::verdict::{Note, Place, Review as Sent, Verdict};

impl DiffScreen {
    /// Draft comments and notes not yet sent anywhere.
    pub(super) fn unsent(&self) -> usize {
        self.review
            .comments
            .iter()
            .filter(|c| c.state == State::Draft)
            .count()
    }

    /// `key`, which leaves the diff: `leave`, unless drafts are unsent
    /// and this isn't the second `key` in a row; they're kept either way.
    pub(super) fn ask_quit(&mut self, key: KeyEvent, leave: Effect) -> Vec<Effect> {
        let unsent = self.unsent();
        if unsent > 0 && self.quit_armed != Some(key.code) {
            self.quit_armed = Some(key.code);
            let notes = if unsent == 1 { "1 note" } else { "notes" };
            let name = match key.code {
                KeyCode::Char(c) => c.to_string(),
                KeyCode::Esc => "esc".into(),
                KeyCode::Left => "←".into(),
                KeyCode::Right => "→".into(),
                KeyCode::Tab => "tab".into(),
                KeyCode::BackTab => "shift+tab".into(),
                other => other.to_string(),
            };
            let leaves = if matches!(leave, Effect::Quit) {
                "quits"
            } else {
                "leaves"
            };
            return vec![Effect::Say(format!(
                "{notes} not sent yet: S sends the review, {name} again {leaves} and keeps them"
            ))];
        }
        vec![leave]
    }

    pub(super) fn open_verdict(&mut self) -> Vec<Effect> {
        self.overlay = Overlay::Verdict;
        Vec::new()
    }

    pub(super) fn verdict_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let asked = match key.code {
            KeyCode::Char('a') => Verdict::Approve,
            KeyCode::Char('n') => Verdict::ApproveWithNotes,
            KeyCode::Char('c' | 'r') => Verdict::RequestChanges,
            KeyCode::Esc | KeyCode::Char('q') => {
                self.overlay = Overlay::None;
                return Vec::new();
            }
            _ => return Vec::new(),
        };
        self.overlay = Overlay::None;
        self.send_review(asked)
    }

    /// The review of the draft comments and notes, in diff order.
    fn review_to_send(&self) -> Sent {
        let mut global: Vec<&str> = Vec::new();
        let mut notes: Vec<((usize, u32), Note)> = Vec::new();
        for comment in self
            .review
            .comments
            .iter()
            .filter(|c| c.state == State::Draft)
        {
            let order = |file: &str| self.file_of(file).map_or(usize::MAX, |(index, _)| index);
            match &comment.target {
                Target::Change => global.push(comment.body.trim()),
                Target::File { file } => notes.push((
                    (order(file), 0),
                    Note {
                        file: file.clone(),
                        place: Place::File,
                        body: comment.body.clone(),
                    },
                )),
                Target::Line { file, start, end } => notes.push((
                    (order(file), start.no),
                    Note {
                        file: file.clone(),
                        place: Place::Lines {
                            start: *start,
                            end: *end,
                            code: self.comment_code(comment),
                        },
                        body: comment.body.clone(),
                    },
                )),
            }
        }
        notes.sort_by_key(|(order, _)| *order);
        Sent {
            subject: self.label(),
            global: (!global.is_empty()).then(|| global.join("\n\n")),
            notes: notes.into_iter().map(|(_, note)| note).collect(),
        }
    }

    fn send_review(&mut self, asked: Verdict) -> Vec<Effect> {
        let review = self.review_to_send();
        if asked == Verdict::RequestChanges && !review.has_notes() {
            return vec![Effect::Warn(
                "Add a note first (c on lines, F on a file, M for the whole change), so the agent knows what to change."
                    .into(),
            )];
        }
        let verdict = review.verdict(asked);
        let ids = self
            .review
            .comments
            .iter()
            .filter(|c| c.state == State::Draft)
            .map(|c| c.id)
            .collect();
        vec![
            Effect::ToAgent(ToAgent::Comment {
                origin: Box::new(self.ask_origin()),
                text: review.render(asked),
                key: self.review.key.clone(),
                ids,
                what: format!("Review ({})", verdict.label()),
            }),
            Effect::Say("Sending the review to the agent…".into()),
        ]
    }

    pub(super) fn draw_verdict(&self, frame: &mut Frame, area: Rect) {
        let unsent = self.unsent();
        let notes = match unsent {
            0 => "no notes".to_owned(),
            1 => "1 note".to_owned(),
            n => format!("{n} notes"),
        };
        let key = |k: &str| Span::styled(format!(" {k} "), Style::new().fg(Color::Cyan));
        let lines = vec![
            Line::from(Span::styled(
                format!("Send {notes} to the agent pane"),
                Style::new().bold(),
            )),
            Line::default(),
            Line::from(vec![
                key("a"),
                Span::raw(if unsent > 0 {
                    "approve, with these notes"
                } else {
                    "approve"
                }),
            ]),
            Line::from(vec![key("n"), Span::raw("approve with notes")]),
            Line::from(vec![key("c"), Span::raw("request changes")]),
            Line::default(),
            Line::from(Span::styled(
                "esc keeps reviewing",
                Style::new().fg(Color::DarkGray),
            )),
        ];
        let rect = centered(area, 40, lines.len() as u16 + 2);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" send review ")),
            rect,
        );
    }
}

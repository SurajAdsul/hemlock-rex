//! The overview of every file (tab or `O`), and the notes it keeps: one
//! draft note per file and one on the whole change, which are comments
//! on a file or on the change. Ported from leaf's `draw_overview` and
//! `overview_key` (diffview.rs).

use super::*;

impl DiffScreen {
    /// Opens the overview on the file under the cursor (row 0 is the
    /// whole change).
    pub(super) fn show_overview(&mut self) -> Vec<Effect> {
        let files = self.loaded.as_ref().map_or(0, |l| l.patch.diff.files.len());
        if files == 0 {
            return vec![Effect::Say("This diff has no files".into())];
        }
        self.overview = Some(self.current_file().map_or(1, |file| file + 1));
        Vec::new()
    }

    fn overview_rows(&self) -> usize {
        self.loaded.as_ref().map_or(0, |l| l.patch.diff.files.len()) + 1
    }

    /// The file an overview row stands for; `None` on the whole change.
    fn overview_file(row: usize) -> Option<usize> {
        row.checked_sub(1)
    }

    /// The draft note on `target`, a file or the whole change.
    pub(super) fn draft_note(&self, target: &Target) -> Option<CommentId> {
        self.review
            .comments
            .iter()
            .find(|c| c.target == *target && c.state == State::Draft)
            .map(|c| c.id)
    }

    /// The box for the note on `target`: its draft note to edit, or a new
    /// one. Enter on an empty edit deletes it.
    pub(super) fn note_box(&mut self, target: Target) -> Vec<Effect> {
        match self.draft_note(&target) {
            Some(id) => {
                let text = self
                    .review
                    .get(id)
                    .map(|c| c.body.clone())
                    .unwrap_or_default();
                self.input(Purpose::Edit(id), text)
            }
            None => self.input(Purpose::Comment(target), String::new()),
        }
    }

    fn file_target(&self, file: usize) -> Option<Target> {
        Some(Target::File {
            file: self.path_of(file)?.to_owned(),
        })
    }

    /// Deletes the draft note on `target`, saying so.
    fn delete_note(&mut self, target: &Target) -> Vec<Effect> {
        let Some(id) = self.draft_note(target) else {
            return Vec::new();
        };
        self.review.delete(id);
        self.relayout_keeping_place();
        let mut effects = self.save();
        effects.push(Effect::Say(note_word(target, "deleted")));
        effects
    }

    pub(super) fn overview_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(selected) = self.overview else {
            return Vec::new();
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let last = self.overview_rows().saturating_sub(1);
        let file = Self::overview_file(selected);
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Char('j') | KeyCode::Down => self.overview = Some((selected + 1).min(last)),
            KeyCode::Char('k') | KeyCode::Up => self.overview = Some(selected.saturating_sub(1)),
            KeyCode::Char('g') | KeyCode::Home => self.overview = Some(0),
            KeyCode::Char('G') | KeyCode::End => self.overview = Some(last),
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => match file {
                Some(file) => {
                    self.overview = None;
                    if let Some(&header) = self.layout.headers.get(file) {
                        self.cursor = header;
                        self.top.set(header);
                        self.set_file_fold(false);
                    }
                }
                None => return self.note_box(Target::Change),
            },
            KeyCode::Char('c') => {
                let target = file.and_then(|f| self.file_target(f));
                return self.note_box(target.unwrap_or(Target::Change));
            }
            KeyCode::Char('C' | 'M') => return self.note_box(Target::Change),
            KeyCode::Char('w' | 'V') => {
                if let Some(file) = file {
                    return self.toggle_viewed_of(file);
                }
            }
            KeyCode::Char('x') => {
                let target = match file {
                    Some(file) => self.file_target(file),
                    None => Some(Target::Change),
                };
                if let Some(target) = target {
                    return self.delete_note(&target);
                }
            }
            KeyCode::Char('m') => return self.show_comments(),
            KeyCode::Char('?') => self.overlay = Overlay::Help,
            KeyCode::Tab | KeyCode::Char('O') | KeyCode::Esc => self.overview = None,
            KeyCode::Char('S') => return self.open_verdict(),
            KeyCode::Char('q') if self.back => return self.ask_quit(Effect::Pop),
            KeyCode::Char('q') => return self.ask_quit(Effect::Quit),
            _ => {}
        }
        Vec::new()
    }

    /// Draft comments and notes on the file at `path`, or at its old path.
    fn drafts_in(&self, paths: &[&str]) -> usize {
        self.review
            .comments
            .iter()
            .filter(|c| c.state == State::Draft && c.file().is_some_and(|f| paths.contains(&f)))
            .count()
    }

    pub(super) fn draw_overview(&self, frame: &mut Frame, area: Rect, selected: usize) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        if area.height == 0 {
            return;
        }
        let files = &loaded.patch.diff.files;
        let width = usize::from(area.width);
        let (added, removed) = files.iter().fold((0, 0), |(a, r), f| {
            let (fa, fr) = f.counts();
            (a + fa, r + fr)
        });
        let pick = |row: usize| {
            if row == selected {
                Style::new().bg(Color::Indexed(237))
            } else {
                Style::new()
            }
        };
        let title = format!(" Review · {}", self.label());
        let stats = format!("{} files  +{added} −{removed} ", files.len());
        let pad = width.saturating_sub(cells(&title) + cells(&stats));
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    clip(&title, width.saturating_sub(cells(&stats))),
                    Style::new().bold(),
                ),
                Span::raw(" ".repeat(pad)),
                Span::styled(stats, Style::new().fg(Color::DarkGray)),
            ]),
            Line::default(),
        ];
        let global = self
            .draft_note(&Target::Change)
            .and_then(|id| self.review.get(id));
        let (text, colour) = match global {
            Some(note) => (
                format!(
                    "   Whole change  {}",
                    note.body.lines().next().unwrap_or_default()
                ),
                Color::Cyan,
            ),
            None if selected == 0 => (
                "   Whole change · c adds a note on all of it".to_owned(),
                Color::DarkGray,
            ),
            None => ("   Whole change".to_owned(), Color::DarkGray),
        };
        lines.push(Line::from(Span::styled(
            format!("{:<width$}", clip(&text, width)),
            pick(0).fg(colour),
        )));
        lines.push(Line::default());
        let path_width = files
            .iter()
            .map(|f| cells(f.path()) + 1)
            .max()
            .unwrap_or(0)
            .min(width.saturating_sub(34).max(12));
        let room = usize::from(area.height).saturating_sub(lines.len());
        let first = selected
            .saturating_sub(1)
            .saturating_sub(room.saturating_sub(1))
            .min(files.len().saturating_sub(room));
        for (index, file) in files.iter().enumerate().skip(first).take(room) {
            let row = index + 1;
            let viewed = self.review.is_viewed(file.path(), file.fingerprint);
            let mut paths = vec![file.path()];
            if let Some(old) = file.old_path.as_deref().filter(|old| *old != file.path()) {
                paths.push(old);
            }
            let notes = self.drafts_in(&paths);
            let (status, colour) = match file.status {
                Status::Added => ('A', Color::Green),
                Status::Deleted => ('D', Color::Red),
                Status::Renamed { .. } | Status::Copied { .. } => ('R', Color::Cyan),
                Status::Modified => ('M', Color::DarkGray),
            };
            let mark = match (viewed, notes > 0) {
                (_, true) => "●",
                (true, false) => "✓",
                (false, false) => " ",
            };
            let label = match notes {
                0 => String::new(),
                1 => "1 note".to_owned(),
                n => format!("{n} notes"),
            };
            let (fa, fr) = file.counts();
            let style = pick(row);
            let mut spans = vec![
                Span::styled(
                    format!(" {mark} "),
                    style.fg(if notes > 0 {
                        Color::Cyan
                    } else {
                        Color::DarkGray
                    }),
                ),
                Span::styled(format!("{status} "), style.fg(colour)),
                Span::styled(
                    format!("{:<path_width$}", clip(file.path(), path_width)),
                    if viewed {
                        style.fg(Color::DarkGray)
                    } else {
                        style
                    },
                ),
                Span::styled(format!("  {:>6}", format!("+{fa}")), style.fg(Color::Green)),
                Span::styled(format!(" {:>6}", format!("−{fr}")), style.fg(Color::Red)),
                Span::styled(format!("  {label:<9}"), style.fg(Color::Cyan)),
            ];
            let used: usize = spans.iter().map(|s| cells(&s.content)).sum();
            spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), style));
            lines.push(Line::from(spans));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(lines), area);
    }
}

/// `File note saved`, `Global note deleted`.
pub(super) fn note_word(target: &Target, done: &str) -> String {
    match target {
        Target::Change => format!("Global note {done}"),
        _ => format!("File note {done}"),
    }
}

fn cells(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

/// `text` cut to `width` columns, with `…` when it's cut.
fn clip(text: &str, width: usize) -> String {
    if cells(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

//! The Diff screen: one scrolling diff of every file, with folds, a file
//! list, visual selection and review comments.
//!
//! Phase 5 adds the `@` ask (see [`DiffScreen::excerpt`], which `y` already
//! uses), posting comments to the forge (`Comment::posted`), and tree-sitter
//! colours and outline (drawn in `render.rs`).

use super::comments::{Review, Side, Target};
use super::layout::{Folds, Layout, Mode, Row};
use super::patch::{Body, Kind, Status};
use super::render::{Look, Mark};
use super::source::Spec;
use super::theme::Theme;
use super::{Done as DiffDone, Job as DiffJob, Loaded};
use crate::view::app::{Done, Effect, Job, Screen};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout as Split, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

/// Columns `H` and `L` move by.
const SIDEWAYS: usize = 8;
/// Rows kept visible above and below the cursor.
const SCROLL_OFF: usize = 3;

pub struct DiffScreen {
    spec: Spec,
    cwd: PathBuf,
    state: PathBuf,
    theme: Theme,
    loaded: Option<Arc<Loaded>>,
    error: Option<String>,
    review: Review,
    folds: Folds,
    mode: Mode,
    wrap: bool,
    hscroll: usize,
    layout: Layout,
    cursor: usize,
    top: Cell<usize>,
    /// Where visual selection started.
    select_from: Option<usize>,
    overlay: Overlay,
    /// The load in flight answers with this number; older answers are dropped.
    generation: u64,
    loading: bool,
    /// Files changed while a load ran, so another follows it.
    reload_again: bool,
    /// The body's size at the last draw.
    size: Cell<(u16, u16)>,
    posts: super::post::Posts,
    /// Pushed over another screen, so q and esc go back to it.
    back: bool,
    /// The file to show first, once the diff loads.
    start_file: Option<String>,
}

enum Overlay {
    None,
    Help,
    Files { filter: String, selected: usize },
    Comments { selected: usize },
    Input { purpose: Purpose, text: String },
}

enum Purpose {
    New(Target),
    Edit(u64),
}

/// Lines of the diff, for the clipboard and (phase 5) an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    pub source: String,
    pub file: String,
    pub side: Side,
    pub start: u32,
    pub end: u32,
    /// The code, as `-`/`+` lines when the range holds changes.
    pub text: String,
}

/// Where the cursor was, to find again after a reload.
enum Anchor {
    Line { path: String, side: Side, no: u32 },
    File(String),
    Row(usize),
}

impl DiffScreen {
    pub fn new(
        spec: Spec,
        cwd: PathBuf,
        state: PathBuf,
        mode: Mode,
        theme: Theme,
    ) -> (DiffScreen, Vec<Effect>) {
        let live = spec.source.is_live();
        let mut screen = DiffScreen {
            spec,
            cwd: cwd.clone(),
            state,
            theme,
            loaded: None,
            error: None,
            review: Review::default(),
            folds: Folds::default(),
            mode,
            wrap: false,
            hscroll: 0,
            layout: Layout::default(),
            cursor: 0,
            top: Cell::new(0),
            select_from: None,
            overlay: Overlay::None,
            generation: 0,
            loading: false,
            reload_again: false,
            size: Cell::new((80, 24)),
            posts: Default::default(),
            back: false,
            start_file: None,
        };
        let mut effects = screen.reload();
        if live {
            effects.push(Effect::Fetch(Job::Diff(DiffJob::Watch { cwd })));
        }
        (screen, effects)
    }

    /// Opened over another screen, at `file` or the top.
    pub fn pushed(mut self, file: Option<String>) -> DiffScreen {
        self.back = true;
        self.start_file = file;
        self
    }

    fn reload(&mut self) -> Vec<Effect> {
        self.generation += 1;
        self.loading = true;
        self.reload_again = false;
        vec![Effect::Fetch(Job::Diff(DiffJob::Load {
            spec: self.spec.clone(),
            cwd: self.cwd.clone(),
            generation: self.generation,
        }))]
    }

    fn apply(&mut self, loaded: Arc<Loaded>) {
        if self
            .loaded
            .as_ref()
            .is_some_and(|old| old.patch.hash == loaded.patch.hash)
        {
            return;
        }
        let anchor = self.anchor();
        let offset = self.cursor.saturating_sub(self.top.get());
        if self.review.key != loaded.patch.key {
            match Review::load(&self.state, &loaded.patch.key) {
                Ok(review) => self.review = review,
                Err(err) => self.error = Some(format!("{err:#}")),
            }
        }
        let first = self.loaded.is_none();
        self.loaded = Some(loaded);
        self.relayout();
        if let (true, Some(path)) = (first, self.start_file.take()) {
            self.cursor = self.find(&Anchor::File(path));
            self.top.set(self.cursor);
        } else if first {
            self.cursor = self.next_stop(0, 1).unwrap_or(0);
        } else {
            self.cursor = self.find(&anchor);
            self.top.set(self.cursor.saturating_sub(offset));
        }
        self.select_from = None;
    }

    fn relayout(&mut self) {
        let Some(loaded) = &self.loaded else { return };
        self.layout = Layout::build(
            &loaded.patch.diff,
            &loaded.contents,
            &self.review,
            &self.folds,
            self.mode,
        );
        self.cursor = self.cursor.min(self.layout.rows.len().saturating_sub(1));
    }

    /// Rebuilds the rows and keeps the cursor on the same line.
    fn relayout_keeping_place(&mut self) {
        let anchor = self.anchor();
        let offset = self.cursor.saturating_sub(self.top.get());
        self.relayout();
        self.cursor = self.find(&anchor);
        self.top.set(self.cursor.saturating_sub(offset));
    }

    fn path_of(&self, file: usize) -> Option<&str> {
        Some(self.loaded.as_ref()?.patch.diff.files.get(file)?.path())
    }

    fn anchor(&self) -> Anchor {
        let row = self.layout.rows.get(self.cursor);
        let file = self
            .layout
            .file_at(self.cursor)
            .and_then(|f| self.path_of(f));
        match (row, file) {
            (Some(Row::Code(code)), Some(path)) => match code.anchor() {
                Some((side, no)) => Anchor::Line {
                    path: path.to_owned(),
                    side,
                    no,
                },
                None => Anchor::File(path.to_owned()),
            },
            (_, Some(path)) => Anchor::File(path.to_owned()),
            _ => Anchor::Row(self.cursor),
        }
    }

    fn find(&self, anchor: &Anchor) -> usize {
        let header_of = |path: &str| {
            self.loaded.as_ref().and_then(|l| {
                let file = l.patch.diff.files.iter().position(|f| f.path() == path)?;
                Some((file, *self.layout.headers.get(file)?))
            })
        };
        let last = self.layout.rows.len().saturating_sub(1);
        match anchor {
            Anchor::Row(row) => (*row).min(last),
            Anchor::File(path) => header_of(path).map_or(self.cursor.min(last), |(_, h)| h),
            Anchor::Line { path, side, no } => {
                let Some((file, header)) = header_of(path) else {
                    return self.cursor.min(last);
                };
                let mut best = header;
                for (at, row) in self.layout.rows.iter().enumerate().skip(header) {
                    match row {
                        Row::Code(code) if code.file == file => {
                            let cell = match side {
                                Side::Old => code.old.as_ref(),
                                Side::New => code.new.as_ref(),
                            };
                            if let Some(cell) = cell {
                                if cell.no >= *no {
                                    return at;
                                }
                                best = at;
                            }
                        }
                        Row::Header { file: other, .. } if *other != file => break,
                        _ => {}
                    }
                }
                best
            }
        }
    }

    fn next_stop(&self, from: usize, step: isize) -> Option<usize> {
        let mut at = from as isize;
        while at >= 0 && (at as usize) < self.layout.rows.len() {
            if self.layout.rows[at as usize].is_stop() {
                return Some(at as usize);
            }
            at += step;
        }
        None
    }

    fn look(&self) -> Option<Look<'_>> {
        let loaded = self.loaded.as_ref()?;
        Some(Look {
            layout: &self.layout,
            diff: &loaded.patch.diff,
            review: &self.review,
            theme: self.theme,
            width: self.size.get().0,
            mode: self.mode,
            wrap: self.wrap,
            hscroll: self.hscroll,
        })
    }

    /// Moves the cursor `lines` screen lines down (or up when negative).
    /// A page move takes the view along; a line move scrolls only to keep
    /// the cursor in sight.
    fn scroll_by(&mut self, lines: isize) {
        let Some(look) = self.look() else { return };
        let mut at = self.cursor;
        let mut left = lines.unsigned_abs();
        while left > 0 {
            let next = if lines > 0 {
                self.next_stop(at + 1, 1)
            } else if at == 0 {
                None
            } else {
                self.next_stop(at - 1, -1)
            };
            let Some(next) = next else { break };
            left = left.saturating_sub(look.height(next).max(1));
            at = next;
        }
        let moved = at as isize - self.cursor as isize;
        self.cursor = at;
        if lines.unsigned_abs() > 1 {
            let top = (self.top.get() as isize + moved).max(0) as usize;
            self.top.set(top.min(self.cursor));
        }
    }

    fn move_to(&mut self, row: usize) {
        self.cursor = row.min(self.layout.rows.len().saturating_sub(1));
    }

    fn page(&self) -> isize {
        isize::try_from(self.size.get().1.max(2)).unwrap_or(2)
    }

    fn current_file(&self) -> Option<usize> {
        self.layout.file_at(self.cursor)
    }

    fn set_file_fold(&mut self, folded: bool) {
        let Some(file) = self.current_file() else {
            return;
        };
        let Some(path) = self.path_of(file).map(str::to_owned) else {
            return;
        };
        self.folds.files.insert(path, folded);
        let header = self.layout.headers[file];
        self.relayout();
        self.cursor = if folded {
            self.layout.headers.get(file).copied().unwrap_or(header)
        } else {
            self.layout.headers[file]
        };
    }

    fn open_gap(&mut self) -> Vec<Effect> {
        let Some(Row::Fold {
            file,
            gap,
            expandable,
            ..
        }) = self.layout.rows.get(self.cursor).cloned()
        else {
            return Vec::new();
        };
        if !expandable {
            return vec![Effect::Say(
                "Those lines weren't loaded (the file is too large, or not in this repo)".into(),
            )];
        }
        let Some(path) = self.path_of(file).map(str::to_owned) else {
            return Vec::new();
        };
        self.folds.gaps.insert((path, gap));
        self.relayout();
        Vec::new()
    }

    fn toggle_viewed(&mut self) -> Vec<Effect> {
        let Some(file) = self.current_file() else {
            return Vec::new();
        };
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        let diff = &loaded.patch.diff.files[file];
        let (path, fingerprint) = (diff.path().to_owned(), diff.fingerprint);
        let viewed = self.review.toggle_viewed(&path, fingerprint);
        self.folds.files.remove(&path);
        self.relayout();
        self.cursor = self.layout.headers[file];
        let mut effects = self.save();
        if viewed && let Some(next) = self.layout.headers.get(file + 1) {
            self.cursor = *next;
        }
        effects.push(Effect::Say(if viewed {
            format!("Marked {path} viewed")
        } else {
            format!("Marked {path} not viewed")
        }));
        effects
    }

    fn save(&mut self) -> Vec<Effect> {
        match self.review.save(&self.state) {
            Ok(()) => Vec::new(),
            Err(err) => vec![Effect::Say(format!("Couldn't save comments: {err:#}"))],
        }
    }

    /// The selected rows, or just the cursor's, in the cursor's file.
    fn range(&self) -> (usize, usize) {
        match self.select_from {
            Some(from) => (from.min(self.cursor), from.max(self.cursor)),
            None => (self.cursor, self.cursor),
        }
    }

    /// What `c` comments on: the selected lines, or the cursor's line; a
    /// header gets a file note.
    fn target(&self) -> Option<Target> {
        let (from, to) = self.range();
        let file = self.layout.file_at(from)?;
        let path = self.path_of(file)?.to_owned();
        if from == to && matches!(self.layout.rows.get(from), Some(Row::Header { .. })) {
            return Some(Target::File { file: path });
        }
        let codes: Vec<_> = self.layout.rows[from..=to]
            .iter()
            .filter_map(|row| match row {
                Row::Code(code) if code.file == file => Some(code),
                _ => None,
            })
            .collect();
        let new: Vec<u32> = codes
            .iter()
            .filter_map(|c| c.new.as_ref().map(|n| n.no))
            .collect();
        let (side, nos) = if new.is_empty() {
            let old: Vec<u32> = codes
                .iter()
                .filter_map(|c| c.old.as_ref().map(|o| o.no))
                .collect();
            (Side::Old, old)
        } else {
            (Side::New, new)
        };
        Some(Target::Line {
            file: path,
            side,
            start: *nos.iter().min()?,
            end: *nos.iter().max()?,
        })
    }

    /// The selected lines, or the cursor's line, as text.
    pub fn excerpt(&self) -> Option<Excerpt> {
        let Target::Line {
            file,
            side,
            start,
            end,
        } = self.target()?
        else {
            return None;
        };
        let (from, to) = self.range();
        let index = self.layout.file_at(from)?;
        let mut changed = false;
        let mut lines: Vec<(char, String)> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        let mut added: Vec<String> = Vec::new();
        let flush = |lines: &mut Vec<(char, String)>,
                     removed: &mut Vec<String>,
                     added: &mut Vec<String>| {
            lines.extend(removed.drain(..).map(|t| ('-', t)));
            lines.extend(added.drain(..).map(|t| ('+', t)));
        };
        for row in &self.layout.rows[from..=to] {
            let Row::Code(code) = row else { continue };
            if code.file != index {
                continue;
            }
            match (&code.old, &code.new) {
                (Some(old), Some(new)) if old.kind == Kind::Context => {
                    flush(&mut lines, &mut removed, &mut added);
                    lines.push((' ', new.text.clone()));
                }
                (old, new) => {
                    changed = true;
                    removed.extend(old.iter().map(|c| c.text.clone()));
                    added.extend(new.iter().map(|c| c.text.clone()));
                }
            }
        }
        flush(&mut lines, &mut removed, &mut added);
        let text = lines
            .into_iter()
            .map(|(mark, text)| {
                if changed {
                    format!("{mark}{text}")
                } else {
                    text
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(Excerpt {
            source: self.loaded.as_ref()?.patch.label.clone(),
            file,
            side,
            start,
            end,
            text,
        })
    }

    fn copy_range(&mut self) -> Vec<Effect> {
        let Some(excerpt) = self.excerpt() else {
            return vec![Effect::Say("Move to a line to copy it".into())];
        };
        let place = if excerpt.start == excerpt.end {
            format!("{}:{}", excerpt.file, excerpt.start)
        } else {
            format!("{}:{}-{}", excerpt.file, excerpt.start, excerpt.end)
        };
        self.select_from = None;
        vec![Effect::Copy {
            text: format!("{place} ({})\n{}\n", excerpt.source, excerpt.text),
            what: place,
        }]
    }

    fn label(&self) -> String {
        self.loaded
            .as_ref()
            .map(|l| l.patch.label.clone())
            .unwrap_or_else(|| "the diff".to_owned())
    }

    fn input(&mut self, purpose: Purpose, text: String) -> Vec<Effect> {
        self.overlay = Overlay::Input { purpose, text };
        Vec::new()
    }

    fn normal_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let half = self.page() / 2;
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Char('q') if self.back => return vec![Effect::Pop],
            KeyCode::Char('q') => return vec![Effect::Quit],
            KeyCode::Char('d') if ctrl => self.scroll_by(half),
            KeyCode::Char('u') if ctrl => self.scroll_by(-half),
            KeyCode::Char('f') if ctrl => self.scroll_by(self.page()),
            KeyCode::Char('b') if ctrl => self.scroll_by(-self.page()),
            KeyCode::Char('j') | KeyCode::Down => self.scroll_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-1),
            KeyCode::Char('d') => self.scroll_by(half),
            KeyCode::Char('u') => self.scroll_by(-half),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll_by(self.page()),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-self.page()),
            KeyCode::Char('g') | KeyCode::Home => {
                self.cursor = self.next_stop(0, 1).unwrap_or(0);
            }
            KeyCode::Char('G') | KeyCode::End => {
                let last = self.layout.rows.len().saturating_sub(1);
                self.cursor = self.next_stop(last, -1).unwrap_or(0);
            }
            KeyCode::Char(']') | KeyCode::Char('n') => {
                if let Some(next) = self.layout.headers.iter().find(|&&h| h > self.cursor) {
                    self.move_to(*next);
                    self.top.set(self.cursor);
                }
            }
            KeyCode::Char('[') | KeyCode::Char('N') => {
                if let Some(prev) = self.layout.headers.iter().rev().find(|&&h| h < self.cursor) {
                    self.move_to(*prev);
                    self.top.set(self.cursor);
                }
            }
            KeyCode::Char('h') => self.set_file_fold(true),
            KeyCode::Char('l') => {
                if matches!(self.layout.rows.get(self.cursor), Some(Row::Fold { .. })) {
                    return self.open_gap();
                }
                self.set_file_fold(false);
            }
            KeyCode::Enter => match self.layout.rows.get(self.cursor) {
                Some(Row::Fold { .. }) => return self.open_gap(),
                Some(Row::Header { folded, .. }) => {
                    let folded = *folded;
                    self.set_file_fold(!folded);
                }
                _ => {}
            },
            KeyCode::Char('i') => {
                self.mode = match self.mode {
                    Mode::Split => Mode::Inline,
                    Mode::Inline => Mode::Split,
                };
                self.relayout_keeping_place();
            }
            KeyCode::Char('W') => {
                self.wrap = !self.wrap;
                self.hscroll = 0;
            }
            KeyCode::Char('H') | KeyCode::Left if !self.wrap => {
                self.hscroll = self.hscroll.saturating_sub(SIDEWAYS);
            }
            KeyCode::Char('L') | KeyCode::Right if !self.wrap => {
                self.hscroll += SIDEWAYS;
            }
            KeyCode::Char('w') => return self.toggle_viewed(),
            KeyCode::Char('r') => {
                let mut effects = self.reload();
                effects.push(Effect::Say(format!("Reloading {}", self.label())));
                return effects;
            }
            KeyCode::Char('?') => self.overlay = Overlay::Help,
            KeyCode::Char('f') => {
                self.overlay = Overlay::Files {
                    filter: String::new(),
                    selected: self.current_file().unwrap_or(0),
                };
            }
            KeyCode::Char('m') => {
                if self.review.comments.is_empty() {
                    return vec![Effect::Say("No comments yet: c comments on a line".into())];
                }
                self.overlay = Overlay::Comments { selected: 0 };
            }
            KeyCode::Char('V') | KeyCode::Char('v') => {
                self.select_from = match self.select_from {
                    Some(_) => None,
                    None => Some(self.cursor),
                };
            }
            KeyCode::Esc if self.back && self.select_from.is_none() => return vec![Effect::Pop],
            KeyCode::Esc => self.select_from = None,
            KeyCode::Char('c') => {
                return match self.target() {
                    Some(target) => self.input(Purpose::New(target), String::new()),
                    None => vec![Effect::Say("Move to a line to comment on it".into())],
                };
            }
            KeyCode::Char('F') => {
                let Some(path) = self.current_file().and_then(|f| self.path_of(f)) else {
                    return Vec::new();
                };
                let target = Target::File {
                    file: path.to_owned(),
                };
                return self.input(Purpose::New(target), String::new());
            }
            KeyCode::Char('M') => return self.input(Purpose::New(Target::Change), String::new()),
            KeyCode::Char('y') => return self.copy_range(),
            KeyCode::Char('Y') => {
                if self.review.comments.is_empty() {
                    return vec![Effect::Say("No comments to copy".into())];
                }
                let n = self.review.comments.len();
                return vec![Effect::Copy {
                    text: self.review.markdown(&self.label()),
                    what: format!("{n} comment{}", if n == 1 { "" } else { "s" }),
                }];
            }
            KeyCode::Char('@') => {
                return vec![Effect::Say(
                    "Asking an agent comes in a later phase; y copies these lines for now".into(),
                )];
            }
            _ => {}
        }
        Vec::new()
    }

    fn overlay_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.overlay {
            Overlay::None => Vec::new(),
            Overlay::Help => {
                self.overlay = Overlay::None;
                Vec::new()
            }
            Overlay::Files { filter, selected } => {
                let (mut filter, mut selected) = (std::mem::take(filter), *selected);
                match key.code {
                    KeyCode::Esc => {
                        self.overlay = Overlay::None;
                        return Vec::new();
                    }
                    KeyCode::Enter => {
                        self.overlay = Overlay::None;
                        let picked = self.matching_files(&filter).get(selected).copied();
                        if let Some(file) = picked
                            && let Some(header) = self.layout.headers.get(file)
                        {
                            self.cursor = *header;
                            self.top.set(self.cursor);
                        }
                        return Vec::new();
                    }
                    KeyCode::Down => selected += 1,
                    KeyCode::Char('n') if ctrl => selected += 1,
                    KeyCode::Up => selected = selected.saturating_sub(1),
                    KeyCode::Char('p') if ctrl => selected = selected.saturating_sub(1),
                    KeyCode::Backspace => {
                        filter.pop();
                        selected = 0;
                    }
                    KeyCode::Char('u') if ctrl => {
                        filter.clear();
                        selected = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        filter.push(c);
                        selected = 0;
                    }
                    _ => {}
                }
                let count = self.matching_files(&filter).len();
                selected = selected.min(count.saturating_sub(1));
                self.overlay = Overlay::Files { filter, selected };
                Vec::new()
            }
            Overlay::Comments { selected } => {
                let count = self.review.comments.len();
                let at = (*selected).min(count.saturating_sub(1));
                let id = self.review.comments.get(at).map(|c| c.id);
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('m') => {
                        self.overlay = Overlay::None;
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        *selected = (at + 1).min(count.saturating_sub(1))
                    }
                    KeyCode::Char('k') | KeyCode::Up => *selected = at.saturating_sub(1),
                    KeyCode::Enter => {
                        self.overlay = Overlay::None;
                        if let Some(id) = id {
                            self.jump_to_comment(id);
                        }
                    }
                    KeyCode::Char('e') => {
                        if let Some(comment) = id.and_then(|id| self.review.get(id)) {
                            let text = comment.body.clone();
                            let id = comment.id;
                            return self.input(Purpose::Edit(id), text);
                        }
                    }
                    KeyCode::Char('d') | KeyCode::Delete => {
                        if let Some(id) = id {
                            let place = self.review.get(id).map(|c| c.place()).unwrap_or_default();
                            self.review.delete(id);
                            if self.review.comments.is_empty() {
                                self.overlay = Overlay::None;
                            }
                            self.relayout_keeping_place();
                            let mut effects = self.save();
                            effects.push(Effect::Say(format!("Deleted the comment on {place}")));
                            return effects;
                        }
                    }
                    KeyCode::Char('p') => {
                        if let Some(id) = id {
                            return self.posts.start(self.loaded.as_deref(), &self.review, id);
                        }
                    }
                    KeyCode::Char('y') => {
                        if let Some(comment) = id.and_then(|id| self.review.get(id)) {
                            return vec![Effect::Copy {
                                text: format!("{}\n{}\n", comment.place(), comment.body),
                                what: format!("the comment on {}", comment.place()),
                            }];
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
            Overlay::Input { text, .. } => {
                let alt = key.modifiers.contains(KeyModifiers::ALT);
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                match key.code {
                    KeyCode::Esc => self.overlay = Overlay::None,
                    KeyCode::Enter if alt || shift => text.push('\n'),
                    KeyCode::Char('j') if ctrl => text.push('\n'),
                    KeyCode::Char('g') if ctrl => return self.finish_input(true),
                    KeyCode::Enter => return self.finish_input(false),
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char('u') if ctrl => {
                        let keep = text.rfind('\n').map_or(0, |at| at + 1);
                        text.truncate(keep);
                    }
                    KeyCode::Char('w') if ctrl => {
                        let trimmed = text.trim_end_matches(' ').len();
                        let start = text[..trimmed].rfind([' ', '\n']).map_or(0, |at| at + 1);
                        text.truncate(start);
                    }
                    KeyCode::Char(c) if !ctrl => text.push(c),
                    _ => {}
                }
                Vec::new()
            }
        }
    }

    fn finish_input(&mut self, post: bool) -> Vec<Effect> {
        let Overlay::Input { purpose, text } = std::mem::replace(&mut self.overlay, Overlay::None)
        else {
            return Vec::new();
        };
        let body = text.trim().to_owned();
        if body.is_empty() {
            return vec![Effect::Say("Left empty, so nothing was saved".into())];
        }
        let (id, said) = match purpose {
            Purpose::New(target) => {
                let id = self.review.add(target, body, jiff::Timestamp::now());
                let place = self.review.get(id).map(|c| c.place()).unwrap_or_default();
                (id, format!("Saved a comment on {place}"))
            }
            Purpose::Edit(id) => {
                self.review.edit(id, body);
                (id, "Saved the comment".to_owned())
            }
        };
        self.select_from = None;
        self.relayout_keeping_place();
        let mut effects = self.save();
        effects.push(Effect::Say(said));
        if post {
            effects.extend(self.posts.start(self.loaded.as_deref(), &self.review, id));
        }
        effects
    }

    fn jump_to_comment(&mut self, id: u64) {
        let file = self
            .review
            .get(id)
            .and_then(|c| c.file())
            .map(str::to_owned);
        if let Some(path) = file {
            self.folds.files.insert(path, false);
            self.relayout();
        }
        if let Some(row) = self
            .layout
            .rows
            .iter()
            .position(|r| matches!(r, Row::Comment { id: c, .. } if *c == id))
        {
            self.cursor = self.next_stop(row, -1).unwrap_or(row);
            self.top.set(self.cursor.saturating_sub(SCROLL_OFF));
        }
    }

    /// Files whose path contains every word of `filter`, in diff order.
    fn matching_files(&self, filter: &str) -> Vec<usize> {
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
        loaded
            .patch
            .diff
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                let path = f.path().to_lowercase();
                words.iter().all(|w| path.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The first row to draw so the cursor shows with some rows around it.
    fn visible_top(&self, look: &Look, height: usize) -> usize {
        let last = self.layout.rows.len().saturating_sub(1);
        let below = (self.cursor + SCROLL_OFF).min(last);
        let mut lowest = below + 1;
        let mut used = 0;
        while lowest > 0 && used + look.height(lowest - 1) <= height {
            lowest -= 1;
            used += look.height(lowest);
        }
        let top = self
            .top
            .get()
            .min(self.cursor.saturating_sub(SCROLL_OFF))
            .max(lowest)
            .min(self.cursor);
        // No blank screen below the last row while earlier rows could fill it.
        let mut fill_from = last;
        let mut used = look.height(last);
        while fill_from > 0 && used + look.height(fill_from - 1) <= height {
            fill_from -= 1;
            used += look.height(fill_from);
        }
        top.min(fill_from)
    }

    fn draw_body(&self, frame: &mut Frame, area: Rect) {
        let Some(look) = self.look() else {
            let text = match &self.error {
                Some(err) => Line::from(format!(" {err}")).fg(Color::Red),
                None => Line::from(format!(" Loading {}…", self.label())).fg(Color::DarkGray),
            };
            frame.render_widget(Paragraph::new(text), area);
            return;
        };
        if self.layout.rows.is_empty() {
            let live = if self.spec.source.is_live() {
                " Watching for changes."
            } else {
                ""
            };
            let text = format!(" Nothing to show: no {}.{live}", self.label());
            frame.render_widget(Paragraph::new(Line::from(text).fg(Color::DarkGray)), area);
            return;
        }
        let height = usize::from(area.height);
        let top = self.visible_top(&look, height);
        self.top.set(top);
        let (from, to) = self.range();
        let selecting = self.select_from.is_some();
        let mut lines: Vec<Line> = Vec::with_capacity(height);
        let mut row = top;
        while lines.len() < height && row < self.layout.rows.len() {
            let mark = if row == self.cursor {
                Mark::Cursor
            } else if selecting && (from..=to).contains(&row) {
                Mark::Selected
            } else {
                Mark::None
            };
            lines.extend(look.lines(row, mark));
            row += 1;
        }
        lines.truncate(height);
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_overlay(&self, frame: &mut Frame, area: Rect) {
        match &self.overlay {
            Overlay::None => {}
            Overlay::Help => {
                let lines: Vec<Line> = HELP
                    .iter()
                    .map(|(keys, what)| {
                        Line::from(vec![
                            Span::styled(format!("  {keys:<18}"), Style::new().bold()),
                            Span::raw((*what).to_owned()),
                        ])
                    })
                    .collect();
                let rect = centered(area, 72, lines.len() as u16 + 2);
                frame.render_widget(Clear, rect);
                frame.render_widget(
                    Paragraph::new(lines).block(Block::bordered().title(" keys ")),
                    rect,
                );
            }
            Overlay::Files { filter, selected } => self.draw_files(frame, area, filter, *selected),
            Overlay::Comments { selected } => self.draw_comments(frame, area, *selected),
            Overlay::Input { purpose, text } => {
                let title = match purpose {
                    Purpose::New(target) => {
                        let probe = super::comments::Comment {
                            id: 0,
                            target: target.clone(),
                            body: String::new(),
                            created: jiff::Timestamp::UNIX_EPOCH,
                            posted: None,
                        };
                        format!(" comment on {} ", probe.place())
                    }
                    Purpose::Edit(id) => format!(
                        " edit the comment on {} ",
                        self.review.get(*id).map(|c| c.place()).unwrap_or_default()
                    ),
                };
                let mut lines: Vec<Line> =
                    text.split('\n').map(|l| Line::from(l.to_owned())).collect();
                if let Some(last) = lines.last_mut() {
                    last.push_span(Span::styled("▏", Style::new().fg(Color::Blue)));
                }
                lines.push(Line::from(
                    "enter save · ctrl+g save and post to the PR · alt+enter new line · esc cancel"
                        .fg(Color::DarkGray),
                ));
                let height = (lines.len() as u16 + 2).min(area.height);
                let rect = Rect {
                    x: area.x,
                    y: area.y + area.height.saturating_sub(height),
                    width: area.width,
                    height,
                };
                frame.render_widget(Clear, rect);
                frame.render_widget(
                    Paragraph::new(lines).block(
                        Block::bordered()
                            .title(title)
                            .border_style(Style::new().fg(Color::Yellow)),
                    ),
                    rect,
                );
            }
        }
    }

    fn draw_files(&self, frame: &mut Frame, area: Rect, filter: &str, selected: usize) {
        let Some(loaded) = &self.loaded else { return };
        let matching = self.matching_files(filter);
        let rect = centered(area, 80, (matching.len() as u16 + 4).min(area.height));
        let inner_rows = usize::from(rect.height.saturating_sub(4));
        let start = selected.saturating_sub(inner_rows.saturating_sub(1));
        let mut lines = vec![Line::from(vec![
            Span::styled(" / ", Style::new().fg(Color::Blue)),
            Span::raw(filter.to_owned()),
            Span::styled("▏", Style::new().fg(Color::Blue)),
        ])];
        for (n, &file) in matching.iter().enumerate().skip(start).take(inner_rows) {
            let diff = &loaded.patch.diff.files[file];
            let letter = match diff.status {
                Status::Modified => 'M',
                Status::Added => 'A',
                Status::Deleted => 'D',
                Status::Renamed { .. } => 'R',
                Status::Copied { .. } => 'C',
            };
            let (added, removed) = diff.counts();
            let viewed = self.review.is_viewed(diff.path(), diff.fingerprint);
            let pointer = if n == selected { "▸ " } else { "  " };
            let mut spans = vec![
                Span::styled(format!("{pointer}{letter} "), Style::new().fg(Color::Blue)),
                Span::raw(diff.path().to_owned()),
            ];
            if matches!(diff.body, Body::Binary) {
                spans.push(Span::styled("  binary", Style::new().fg(Color::DarkGray)));
            }
            spans.push(Span::styled(
                format!("  +{added}"),
                Style::new().fg(Color::Green),
            ));
            spans.push(Span::styled(
                format!(" −{removed}"),
                Style::new().fg(Color::Red),
            ));
            if viewed {
                spans.push(Span::styled("  ✓", Style::new().fg(Color::Green)));
            }
            let mut line = Line::from(spans);
            if n == selected {
                line = line.add_modifier(Modifier::BOLD);
            }
            lines.push(line);
        }
        lines.push(Line::from(
            format!(
                " ↑↓ move · enter open · esc close   {} of {}",
                matching.len(),
                loaded.patch.diff.files.len()
            )
            .fg(Color::DarkGray),
        ));
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" files ")),
            rect,
        );
    }

    fn draw_comments(&self, frame: &mut Frame, area: Rect, selected: usize) {
        let comments = &self.review.comments;
        let rect = centered(area, 90, (comments.len() as u16 + 3).min(area.height));
        let rows = usize::from(rect.height.saturating_sub(3));
        let start = selected.saturating_sub(rows.saturating_sub(1));
        let mut lines: Vec<Line> = comments
            .iter()
            .enumerate()
            .skip(start)
            .take(rows)
            .map(|(n, c)| {
                let pointer = if n == selected { "▸ " } else { "  " };
                let first = c.body.lines().next().unwrap_or_default().to_owned();
                let mut line = Line::from(vec![
                    Span::styled(
                        format!("{pointer}{}  ", c.place()),
                        Style::new().fg(Color::Blue),
                    ),
                    Span::styled(first, Style::new().fg(Color::Yellow)),
                ]);
                if c.posted.is_some() {
                    line.push_span(Span::styled("  ✓ posted", Style::new().fg(Color::Green)));
                }
                if n == selected {
                    line.add_modifier(Modifier::BOLD)
                } else {
                    line
                }
            })
            .collect();
        lines.push(Line::from(
            " enter jump · e edit · d delete · y copy · p post to the PR · esc close"
                .fg(Color::DarkGray),
        ));
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(format!(" comments on {} ", self.label()))),
            rect,
        );
    }
}

const HELP: &[(&str, &str)] = &[
    ("j/k  ↓/↑", "move between lines"),
    ("d/^d  u/^u", "half a page down or up"),
    ("space  b", "a page down or up"),
    ("g  G", "first or last line"),
    ("]/n  [/N", "next or previous file"),
    (
        "h  l",
        "fold this file, or open it (or the run under the cursor)",
    ),
    (
        "enter",
        "show a folded run of unchanged lines; fold or open a file",
    ),
    ("f", "files: filter by path, open one"),
    ("i", "split or inline layout"),
    ("W  H/←  L/→", "wrap long lines, or scroll sideways"),
    ("w", "mark this file viewed and fold it (again: not viewed)"),
    ("V/v", "select lines; esc clears"),
    (
        "c",
        "comment on the line or selection (a file note on a header)",
    ),
    ("F  M", "note on this file, or on the whole change"),
    ("m", "comments: jump, edit, delete, copy, post to the PR"),
    ("ctrl+g", "in a comment box: save it and post it to the PR"),
    ("y  Y", "copy these lines, or every comment"),
    ("r", "reload (working-tree diffs reload by themselves)"),
    ("q", "quit"),
];

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(2)).max(10);
    let height = height.min(area.height).max(3);
    Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    }
}

impl Screen for DiffScreen {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if matches!(self.overlay, Overlay::None) {
            self.normal_key(key)
        } else {
            self.overlay_key(key)
        }
    }

    fn done(&mut self, done: &Done) -> Vec<Effect> {
        let Done::Diff(done) = done else {
            return Vec::new();
        };
        match done {
            DiffDone::Loaded { generation, result } if *generation == self.generation => {
                self.loading = false;
                match result {
                    Ok(loaded) => {
                        self.error = None;
                        self.apply(loaded.clone());
                    }
                    Err(err) => self.error = Some(err.clone()),
                }
                if self.reload_again {
                    return self.reload();
                }
                Vec::new()
            }
            DiffDone::Loaded { .. } => Vec::new(),
            DiffDone::Changed { cwd } if *cwd == self.cwd => {
                if self.loading {
                    self.reload_again = true;
                    Vec::new()
                } else {
                    self.reload()
                }
            }
            DiffDone::Changed { .. } => Vec::new(),
            DiffDone::Posted { key, id, result } => {
                let Some(said) = self.posts.finish(&mut self.review, key, *id, result) else {
                    return Vec::new();
                };
                let mut effects = self.save();
                effects.push(said);
                effects
            }
            DiffDone::Unwatched { reason } => {
                vec![Effect::Say(format!(
                    "Not watching for changes ({reason}); r reloads"
                ))]
            }
        }
    }

    fn draw(&self, frame: &mut Frame, area: Rect, _now: jiff::Timestamp) {
        self.size.set((area.width, area.height));
        let [body] = Split::vertical([Constraint::Fill(1)]).areas(area);
        self.draw_body(frame, body);
        self.draw_overlay(frame, body);
    }

    fn status(&self, _now: jiff::Timestamp) -> Line<'static> {
        let width = usize::from(self.size.get().0);
        let Some(loaded) = &self.loaded else {
            return Line::from(format!(" {}", self.label())).fg(Color::DarkGray);
        };
        let mut left = format!(" {}", loaded.patch.label);
        if let Some(file) = self.current_file() {
            let path = loaded.patch.diff.files[file].path();
            let line = match self.layout.rows.get(self.cursor) {
                Some(Row::Code(code)) => code.anchor().map(|(_, no)| format!(":{no}")),
                _ => None,
            };
            left.push_str(&format!(" · {path}{}", line.unwrap_or_default()));
        }
        if self.loading && self.loaded.is_some() {
            left.push_str(" · reloading…");
        }
        if let Some(err) = &self.error {
            left.push_str(&format!(" · {err}"));
        }
        let (added, removed) = loaded.patch.diff.counts();
        let files = loaded.patch.diff.files.len();
        let mut flags = vec![match self.mode {
            Mode::Split => "split",
            Mode::Inline => "inline",
        }];
        if self.wrap {
            flags.push("wrap");
        }
        let summary = format!(
            "{} · {files} file{} ",
            flags.join(" · "),
            if files == 1 { "" } else { "s" }
        );
        let counts = [format!("+{added}"), format!(" −{removed} ")];
        let used = [&left, &summary, &counts[0], &counts[1]]
            .iter()
            .map(|s| s.chars().count())
            .sum::<usize>();
        let [plus, minus] = counts;
        Line::from(vec![
            Span::styled(left, Style::new().fg(Color::Cyan)),
            Span::raw(" ".repeat(width.saturating_sub(used).max(1))),
            Span::styled(summary, Style::new().fg(Color::DarkGray)),
            Span::styled(plus, Style::new().fg(Color::Green)),
            Span::styled(minus, Style::new().fg(Color::Red)),
        ])
    }

    fn keys(&self) -> Line<'static> {
        let text = match (&self.overlay, self.select_from.is_some()) {
            (Overlay::Input { .. }, _) => " enter save · alt+enter new line · esc cancel",
            (Overlay::Files { .. }, _) => " type to filter · ↑↓ move · enter open · esc close",
            (Overlay::Comments { .. }, _) => {
                " enter jump · e edit · d delete · y copy · p post · esc close"
            }
            (Overlay::Help, _) => " any key closes",
            (Overlay::None, true) => " selecting · c comment · y copy · esc clear",
            (Overlay::None, false) => {
                " j/k move · ]/[ file · f files · h/l fold · i inline · w viewed · c comment · m comments · ? keys · q quit"
            }
        };
        Line::from(text).fg(Color::DarkGray)
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::Source;
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fmt::Write as _;

    fn key(screen: &mut DiffScreen, c: char) {
        screen.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }

    fn shown(screen: &DiffScreen, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| screen.draw(f, f.area(), jiff::Timestamp::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                let line: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
                line.trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn g_and_capital_g_show_the_ends_of_a_long_diff_with_no_blank_screen() {
        let dir = tempfile::tempdir().unwrap();
        let lines = 3000;
        let mut patch = format!(
            "diff --git a/long.txt b/long.txt\n--- a/long.txt\n+++ b/long.txt\n@@ -1,{lines} +1,{lines} @@\n"
        );
        for i in 1..=lines {
            writeln!(patch, "-old line {i}").unwrap();
        }
        for i in 1..=lines {
            writeln!(patch, "+new line {i}").unwrap();
        }
        let file = dir.path().join("long.diff");
        std::fs::write(&file, patch).unwrap();
        let spec = Spec {
            source: Source::Patch(file),
            paths: Vec::new(),
        };
        let loaded =
            super::super::load(&spec, dir.path(), &crate::forge::github::GitHub::new()).unwrap();
        let (mut screen, _) = DiffScreen::new(
            spec,
            dir.path().to_owned(),
            dir.path().join("state"),
            Mode::Split,
            Theme::default(),
        );
        screen.done(&Done::Diff(DiffDone::Loaded {
            generation: 1,
            result: Ok(Arc::new(loaded)),
        }));

        key(&mut screen, 'G');
        let end = shown(&screen, 80, 12);
        assert!(end[11].contains("new line 3000"), "{end:#?}");
        assert!(end[10].contains("new line 2999"), "{end:#?}");

        key(&mut screen, 'g');
        let start = shown(&screen, 80, 12);
        assert!(start[0].contains("long.txt +3000 −3000"), "{start:#?}");
        assert!(start[1].contains("old line 1 "), "{start:#?}");
    }
}

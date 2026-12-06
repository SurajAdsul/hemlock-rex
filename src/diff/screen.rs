//! The Diff screen: one scrolling diff of every file, with folds, a file
//! list, an outline, sticky scope lines, visual selection, review
//! comments, and asking an agent about the lines selected.

use super::ask;
use super::comments::{Comment, CommentId, LineNo, Quoted, Review, Side, State, Target};
use super::composer::{Edit, Editor};
use super::layout::{Code, Folds, Layout, Mode, Placed, Row};
use super::patch::{Body, Kind, Status};
use super::post::Destination;
use super::pr::Reuse;
use super::render::{Look, Mark};
use super::source::{Source, Spec};
use super::syntax::{Scope, ScopeKind, Syntax};
use super::theme::Theme;
use super::{Done as DiffDone, Job as DiffJob, Load, Loaded};
use crate::agent::gather::Origin;
use crate::forge::OpenPr;
use crate::view::app::{Done, Effect, Job, Paint, Screen, ToAgent};
use crate::view::design::DiffNumbers;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout as Split, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

/// Columns `H` and `L` move by.
const SIDEWAYS: usize = 8;
/// Rows kept visible above and below the cursor.
const SCROLL_OFF: usize = 3;
/// Scope headers pinned above the code at most.
const MAX_PINNED: usize = 3;
/// The outline sidebar's width at first, and its bounds.
const OUTLINE_WIDTH: u16 = 32;
const OUTLINE_MIN: u16 = 16;
const OUTLINE_MAX: u16 = 80;

pub struct DiffScreen {
    spec: Spec,
    cwd: PathBuf,
    state: PathBuf,
    theme: Theme,
    loaded: Option<Arc<Loaded>>,
    syntax: Syntax,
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
    /// The selection only shows the range `m` jumped to: the cursor's
    /// next move drops it rather than extending it.
    jumped: bool,
    /// The overview of every file (tab), on this row: 0 is the whole
    /// change, then one per file. Boxes and lists open over it.
    overview: Option<usize>,
    /// This key, which leaves, was pressed with drafts unsent, so pressing
    /// it again leaves.
    quit_armed: Option<KeyCode>,
    overlay: Overlay,
    outline: Outline,
    /// The last load asked for; answers to any other are dropped.
    load: Load,
    /// That load has more to send: its first answer, a PR's contents, or
    /// whether a PR's patch is current.
    loading: bool,
    /// The hash of the PR patch its load last said is GitHub's current
    /// diff. A PR's comments post only while that patch is shown.
    current: Option<u64>,
    /// What the next load may reuse: the first may paint a kept PR patch,
    /// every later one (r) fetches it again.
    reuse: Reuse,
    /// A PR's new head, loaded while a comment was being written; it's
    /// shown once the comment box closes, so the comment lands in the
    /// review it was written for.
    held: Option<Arc<Loaded>>,
    /// Files changed while a load ran, so another follows it.
    reload_again: bool,
    /// The body's size at the last draw.
    size: Cell<(u16, u16)>,
    /// Pushed over another screen, so q and esc go back to it.
    back: bool,
    /// The file to show first, once the diff loads.
    start_file: Option<String>,
    /// Watches a working-tree diff's files until the screen goes.
    watcher: super::watch::Watcher,
}

enum Overlay {
    None,
    Help,
    Files {
        filter: String,
        selected: usize,
    },
    Comments {
        selected: usize,
    },
    Input {
        purpose: Purpose,
        editor: Editor,
    },
    /// Asking whether to post a comment to the PR `to` names.
    Confirm {
        back: Back,
        to: To,
        place: String,
        body: String,
    },
    Outline {
        filter: String,
        selected: usize,
    },
    /// Picking the verdict the review goes with (`S`).
    Verdict,
}

impl From<Back> for Overlay {
    fn from(back: Back) -> Overlay {
        match back {
            Back::Box { purpose, editor } => Overlay::Input { purpose, editor },
            Back::List { selected, .. } => Overlay::Comments { selected },
        }
    }
}

/// The outline sidebar (`t`).
struct Outline {
    shown: bool,
    /// Keys go to the sidebar instead of the diff.
    focused: bool,
    width: u16,
    selected: usize,
}

/// Whether the diff shown is GitHub's current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Current,
    /// Its load is still checking.
    Checking,
    /// Its load ended without knowing: an error says why.
    Unsure,
}

/// What the box is for: enter saves a comment, or asks the agent, or
/// saves an edit.
enum Purpose {
    Comment(Spot),
    Ask(Spot),
    Edit(CommentId),
}

/// What a new comment is on: its target, and its lines as the diff showed
/// them when the box opened. A reload while the box or the question
/// before posting is open may move other code to those line numbers, and
/// the comment keeps what it was written on.
struct Spot {
    target: Target,
    lines: Option<Vec<Quoted>>,
}

/// The PR the question before posting names.
enum To {
    /// A PR's diff: its PR.
    Pr(String),
    /// A local diff: the PR `lookup` names, being looked up; the question
    /// waits for it.
    Finding {
        lookup: super::post::Lookup,
        asked: Load,
    },
    Found(Box<(super::post::Lookup, OpenPr)>),
}

/// Where `n` goes from the question before posting.
enum Back {
    /// The box, with its text, which isn't saved yet.
    Box { purpose: Purpose, editor: Editor },
    /// The comments list, on this saved comment.
    List { selected: usize, id: CommentId },
}

/// A row seen while widening a selection to its run in one hunk: one of
/// the run's code lines, a comment row the run goes on over, or the end.
enum Step {
    In,
    Over,
    Out,
}

/// What a comment or an ask from here is on: the rows it covers and its
/// target.
struct Picked {
    from: usize,
    to: usize,
    target: Target,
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
        DiffScreen::with_head(spec, cwd, state, mode, theme, None)
    }

    /// Like `new`, for a PR whose head commit the caller knows: a patch
    /// kept at that head paints before any call.
    pub fn with_head(
        spec: Spec,
        cwd: PathBuf,
        state: PathBuf,
        mode: Mode,
        theme: Theme,
        head: Option<String>,
    ) -> (DiffScreen, Vec<Effect>) {
        let live = spec.source.is_live();
        let mut screen = DiffScreen {
            spec,
            cwd: cwd.clone(),
            state,
            theme,
            loaded: None,
            syntax: Syntax::default(),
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
            jumped: false,
            overview: None,
            quit_armed: None,
            overlay: Overlay::None,
            outline: Outline {
                shown: false,
                focused: false,
                width: OUTLINE_WIDTH,
                selected: 0,
            },
            load: Load::default(),
            loading: false,
            current: None,
            reuse: Reuse::Cached(head),
            held: None,
            reload_again: false,
            size: Cell::new((80, 24)),
            back: false,
            start_file: None,
            watcher: Default::default(),
        };
        let mut effects = screen.reload();
        if live {
            effects.push(Effect::Fetch(Job::Diff(DiffJob::Watch {
                cwd,
                owner: screen.watcher.handle(),
            })));
        }
        (screen, effects)
    }

    /// Opened over another screen, at `file` or the top.
    pub fn pushed(mut self, file: Option<String>) -> DiffScreen {
        self.back = true;
        self.start_file = file;
        self
    }

    /// Asks for a new load; the one before it, if still running, stops.
    fn reload(&mut self) -> Vec<Effect> {
        self.load = Load::default();
        self.loading = true;
        self.reload_again = false;
        vec![Effect::Fetch(Job::Diff(DiffJob::Load {
            spec: self.spec.clone(),
            cwd: self.cwd.clone(),
            load: self.load.handle(),
            reuse: std::mem::replace(&mut self.reuse, Reuse::Fresh),
        }))]
    }

    /// Shows `loaded`. The same patch with its contents now loaded, or
    /// loaded again, keeps the cursor, scroll, selection and any open
    /// comment box as they were; folds can then open. A PR's new head
    /// waits while a comment is being written.
    fn apply(&mut self, loaded: Arc<Loaded>) -> Vec<Effect> {
        let old = self.loaded.as_ref();
        let same_patch = old.is_some_and(|old| old.patch.hash == loaded.patch.hash);
        if same_patch
            && (loaded.contents.is_none() || old.is_some_and(|o| o.contents == loaded.contents))
        {
            return Vec::new();
        }
        if self.review.key != loaded.patch.key && self.writing() {
            self.held = Some(loaded);
            return Vec::new();
        }
        let moved = old
            .and_then(|o| o.patch.pr.as_ref())
            .zip(loaded.patch.pr.as_ref())
            .and_then(|(was, now)| self.moved(was, now));
        let anchor = self.anchor();
        let offset = self.cursor.saturating_sub(self.top.get());
        if self.review.key != loaded.patch.key {
            match Review::load(&self.state, &loaded.patch.key) {
                Ok(review) => self.review = review,
                Err(err) => self.error = Some(format!("{err:#}")),
            }
        }
        let first = self.loaded.is_none();
        self.syntax = Syntax::new(&loaded);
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
        if !same_patch {
            self.select_from = None;
        }
        moved.map(Effect::Say).into_iter().collect()
    }

    /// What changed when a PR's diff gives way to a newer one: new commits,
    /// a new base branch, or both; and where the comments on the head it
    /// showed went, since a review is kept per head.
    fn moved(&self, was: &super::source::PrRev, now: &super::source::PrRev) -> Option<String> {
        let mut said = Vec::new();
        if was.head != now.head {
            said.push(format!(
                "{} has new commits; showing them (head {} was {})",
                now.item,
                short(&now.head),
                short(&was.head)
            ));
        }
        if was.base != now.base {
            let whose = if said.is_empty() {
                format!("{} ", now.item)
            } else {
                String::new()
            };
            said.push(format!(
                "{whose}now merges into {} (was {}), so its diff is against that",
                now.base, was.base
            ));
        }
        let kept = self.review.comments.len();
        if was.head != now.head && kept > 0 {
            let (them, stay, it) = match kept {
                1 => ("1 comment".to_owned(), "stays", "it"),
                n => (format!("{n} comments"), "stay", "them"),
            };
            said.push(format!(
                "your {them} {stay} with head {}: hl comments lists {it}",
                short(&was.head)
            ));
        }
        (!said.is_empty()).then(|| said.join("; "))
    }

    /// Shows a load held while the comment box was open, once it closes.
    /// A comment is being written, or is waiting on the question before
    /// posting it: in the box, or asked from the box or the `m` list. The
    /// review mustn't change under it.
    fn writing(&self) -> bool {
        matches!(
            self.overlay,
            Overlay::Input { .. } | Overlay::Confirm { .. }
        )
    }

    fn release_held(&mut self) -> Vec<Effect> {
        if self.writing() {
            return Vec::new();
        }
        match self.held.take() {
            Some(loaded) => self.apply(loaded),
            None => Vec::new(),
        }
    }

    /// Rebuilds the rows. A selection keeps the line it started on, or
    /// ends when that line is no longer shown.
    fn relayout(&mut self) {
        let Some(loaded) = &self.loaded else { return };
        let selected = self.select_from.and_then(|row| self.identity(row));
        self.layout = Layout::build(
            &loaded.patch.diff,
            loaded.contents.as_deref().unwrap_or_default(),
            &self.review,
            &self.folds,
            self.mode,
        );
        self.cursor = self.cursor.min(self.layout.rows.len().saturating_sub(1));
        self.select_from = selected.and_then(|anchor| self.locate(&anchor));
    }

    /// The code line or file header row `row` shows. A row holding a
    /// removed and an added line stands for the removed one at the top of
    /// a selection and the added one at its bottom, so both stay in it.
    fn identity(&self, row: usize) -> Option<Anchor> {
        match self.layout.rows.get(row)? {
            Row::Code(code) => {
                let first = row <= self.cursor;
                let (side, no) = match (&code.old, &code.new) {
                    (Some(old), _) if first => (Side::Old, old.no),
                    (_, Some(new)) => (Side::New, new.no),
                    (Some(old), None) => (Side::Old, old.no),
                    (None, None) => return None,
                };
                let path = self.path_of(code.file)?.to_owned();
                Some(Anchor::Line { path, side, no })
            }
            Row::Header { file, .. } => Some(Anchor::File(self.path_of(*file)?.to_owned())),
            _ => None,
        }
    }

    /// The row showing exactly `anchor`'s line or header, if one does.
    fn locate(&self, anchor: &Anchor) -> Option<usize> {
        let loaded = self.loaded.as_ref()?;
        let index = |path: &str| {
            loaded
                .patch
                .diff
                .files
                .iter()
                .position(|f| f.path() == path)
        };
        match anchor {
            Anchor::File(path) => self.layout.headers.get(index(path)?).copied(),
            Anchor::Line { path, side, no } => {
                let file = index(path)?;
                self.layout.rows.iter().position(|row| {
                    let Row::Code(code) = row else { return false };
                    let cell = match side {
                        Side::Old => &code.old,
                        Side::New => &code.new,
                    };
                    code.file == file && cell.as_ref().is_some_and(|c| c.no == *no)
                })
            }
            Anchor::Row(_) => None,
        }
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
            (Some(Row::Fold { new, .. }), Some(path)) => Anchor::Line {
                path: path.to_owned(),
                side: Side::New,
                no: *new,
            },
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
                        Row::Fold {
                            file: f, old, new, ..
                        } if *f == file => {
                            let first = match side {
                                Side::Old => *old,
                                Side::New => *new,
                            };
                            if first >= *no {
                                return at;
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

    /// A PR's patch is shown and its files' contents are on their way.
    /// Whether the PR patch shown is GitHub's current diff, as far as its
    /// load has said.
    fn standing(&self) -> Standing {
        match &self.loaded {
            Some(loaded) if loaded.patch.pr.is_none() => Standing::Current,
            Some(loaded) if Some(loaded.patch.hash) == self.current => Standing::Current,
            _ if self.loading => Standing::Checking,
            _ => Standing::Unsure,
        }
    }

    /// Where this diff's comments post.
    fn venue(&self) -> super::post::Venue<'_> {
        use super::post::Venue;
        match self.spec.source {
            Source::Pr(_) => Venue::Pr(self.standing()),
            Source::Patch(_) => {
                Venue::Nowhere("A patch file's comments can't be posted: it has no PR")
            }
            Source::Range(_) | Source::Revision(_) => Venue::Nowhere(
                "A commit's or a range's comments can't be posted: only the branch's own change \
                 has a PR; open the PR's diff to post there",
            ),
            _ => Venue::Local(&self.cwd),
        }
    }

    fn contents_loading(&self) -> bool {
        self.loading && self.loaded.as_ref().is_some_and(|l| l.contents.is_none())
    }

    fn look(&self) -> Option<Look<'_>> {
        let loaded = self.loaded.as_ref()?;
        Some(Look {
            loading: self.contents_loading(),
            layout: &self.layout,
            diff: &loaded.patch.diff,
            review: &self.review,
            syntax: &self.syntax,
            theme: self.theme,
            width: self.size.get().0,
            mode: self.mode,
            wrap: self.wrap,
            hscroll: self.hscroll,
            numbers: DiffNumbers::Coloured,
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
        let loading = self.contents_loading();
        if !expandable && !loading {
            return vec![Effect::Say(
                "Those lines weren't loaded (the file is too large, or not in this repo)".into(),
            )];
        }
        let Some(path) = self.path_of(file).map(str::to_owned) else {
            return Vec::new();
        };
        self.folds.gaps.insert((path, gap));
        self.relayout();
        if loading {
            return vec![Effect::Say(
                "The full files are still loading; these lines show once they arrive".into(),
            )];
        }
        Vec::new()
    }

    fn toggle_viewed(&mut self) -> Vec<Effect> {
        match self.current_file() {
            Some(file) => self.toggle_viewed_of(file),
            None => Vec::new(),
        }
    }

    /// Marks file `file` viewed and folds it, moving on to the next, or
    /// unmarks it.
    fn toggle_viewed_of(&mut self, file: usize) -> Vec<Effect> {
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
        let seen = self.viewed_count();
        let count = self.loaded.as_ref().map_or(0, |l| l.patch.diff.files.len());
        effects.push(Effect::Say(if viewed {
            format!("Viewed · {seen} of {count} files")
        } else {
            format!("Not viewed · {seen} of {count} files")
        }));
        effects
    }

    /// How many of the diff's files are marked viewed as they are now.
    fn viewed_count(&self) -> usize {
        self.loaded.as_ref().map_or(0, |loaded| {
            loaded
                .patch
                .diff
                .files
                .iter()
                .filter(|f| self.review.is_viewed(f.path(), f.fingerprint))
                .count()
        })
    }

    /// Shown from a PR's Code tab, so the PR's tab keys leave for its
    /// other tabs.
    fn in_pr_tabs(&self) -> bool {
        self.back && matches!(self.spec.source, Source::Pr(_))
    }

    /// `o`: the same local changes the other way, the working tree (or
    /// what's staged) against the branch's base, or back.
    fn other_side(&mut self) -> Vec<Effect> {
        let (source, what) = match &self.spec.source {
            Source::Uncommitted | Source::Staged => {
                (Source::Branch { base: None }, "the branch against its base")
            }
            Source::Branch { .. } => (Source::Uncommitted, "uncommitted changes"),
            _ => return vec![Effect::Say("This view has no second side".into())],
        };
        self.spec.source = source;
        let mut effects = self.reload();
        effects.push(Effect::Say(format!("Loading {what}")));
        effects
    }

    fn save(&mut self) -> Vec<Effect> {
        let before = (self.review.comments.clone(), self.review.viewed.clone());
        match self.review.save(&self.state) {
            Ok(()) => {
                // Another viewer of this diff saved changes, now taken in.
                if (&self.review.comments, &self.review.viewed) != (&before.0, &before.1) {
                    self.relayout_keeping_place();
                }
                Vec::new()
            }
            Err(err) => vec![Effect::Say(format!("Couldn't save comments: {err:#}"))],
        }
    }

    /// The selected rows, or just the cursor's, in the cursor's file.
    fn range(&self) -> (usize, usize) {
        let last = self.layout.rows.len().saturating_sub(1);
        let cursor = self.cursor.min(last);
        let from = self.select_from.map_or(cursor, |from| from.min(last));
        (from.min(cursor), from.max(cursor))
    }

    /// What `c` and `@` are about: the selected lines, or the cursor's
    /// line, clipped to the cursor's file and the hunk its line is in, as
    /// leaf clips them (lines of an opened fold count as one run). GitHub
    /// takes a range over two hunks but shows only the last one's lines
    /// under it (hemlock-sandbox#41, 2026-12-07), so the lines between
    /// would go unseen. A header alone gets a file note.
    fn picked(&self) -> Option<Picked> {
        let (from, to) = self.range();
        let cursor = self.cursor.min(to).max(from);
        let file = self.layout.file_at(cursor)?;
        let path = self.path_of(file)?.to_owned();
        if from == to && matches!(self.layout.rows.get(from), Some(Row::Header { .. })) {
            return Some(Picked {
                from,
                to,
                target: Target::File { file: path },
            });
        }
        let diff = &self.loaded.as_ref()?.patch.diff.files[file];
        let code = |row: usize| match self.layout.rows.get(row) {
            Some(Row::Code(code)) if code.file == file => Some(code),
            _ => None,
        };
        let group = |code: &Code| code.anchor().map(|(side, no)| ask::hunk_of(diff, side, no));
        let pivot = (from..=cursor)
            .rev()
            .chain(cursor + 1..=to)
            .find(|&row| code(row).is_some())?;
        let wanted = group(code(pivot)?);
        let step = |row: usize| match self.layout.rows.get(row) {
            Some(Row::Comment { .. }) => Step::Over,
            _ if code(row).is_some_and(|c| group(c) == wanted) => Step::In,
            _ => Step::Out,
        };
        let edge = |rows: &mut dyn Iterator<Item = usize>| {
            let mut edge = pivot;
            for row in rows {
                match step(row) {
                    Step::In => edge = row,
                    Step::Over => {}
                    Step::Out => break,
                }
            }
            edge
        };
        let first = edge(&mut (from..pivot).rev());
        let last = edge(&mut (pivot + 1..=to));
        let codes: Vec<&Code> = (first..=last).filter_map(code).collect();
        Some(Picked {
            from: first,
            to: last,
            target: line_target(path, &codes)?,
        })
    }

    /// The file a target is on, by index into the diff, and its diff.
    fn file_of(&self, path: &str) -> Option<(usize, &super::patch::FileDiff)> {
        let files = &self.loaded.as_ref()?.patch.diff.files;
        files.iter().enumerate().find(|(_, f)| f.path() == path)
    }

    /// The full contents of file `index`, or none while they load.
    fn contents_of(&self, index: usize) -> &super::blobs::Contents {
        static NONE: super::blobs::Contents = super::blobs::Contents {
            old: None,
            new: None,
        };
        let contents = self.loaded.as_ref().and_then(|l| l.contents.as_ref());
        contents.and_then(|c| c.get(index)).unwrap_or(&NONE)
    }

    /// A line target's lines as the diff shows them now, which a comment
    /// on them keeps: from their hunk, or outside every hunk, from the
    /// file's full contents.
    fn quoted(&self, target: &Target) -> Option<Vec<Quoted>> {
        let Target::Line { file, start, end } = target else {
            return None;
        };
        let (index, diff) = self.file_of(file)?;
        ask::kept(diff, self.contents_of(index), *start, *end)
    }

    /// Where `comment` stands against the diff shown.
    fn placed(&self, comment: &Comment) -> Placed {
        match comment.file().and_then(|path| self.file_of(path)) {
            Some((index, diff)) => ask::placed(diff, self.contents_of(index), comment),
            None => Placed::On,
        }
    }

    /// `target` with its lines as the diff shows them now, for a new
    /// comment on it.
    fn spot(&self, target: Target) -> Spot {
        let lines = self.quoted(&target);
        Spot { target, lines }
    }

    /// Whether the code `comment` was written on has moved or changed in
    /// the diff shown.
    pub(super) fn code_moved(&self, comment: &Comment) -> bool {
        self.placed(comment) != Placed::On
    }

    /// What the comments list adds when `comment`'s code has moved: that
    /// its lines left the diff, or show other code now.
    fn drift(&self, comment: &Comment) -> &'static str {
        match self.placed(comment) {
            Placed::On => "",
            Placed::Gone => " · not in the diff now",
            Placed::Moved => " · code changed",
        }
    }

    /// Lines `start..=end` of one side, unchanged, as patch text: the code
    /// an ask quotes for lines outside every hunk. Only the first
    /// [`ask::MAX_PLAIN_LINES`] are quoted, and a last line says where it was cut.
    fn plain_lines(&self, file: usize, start: LineNo, end: LineNo) -> Option<String> {
        if start.side != end.side {
            return None;
        }
        let last = end
            .no
            .min(start.no.saturating_add(ask::MAX_PLAIN_LINES - 1));
        let mut lines: Vec<String> = (start.no..=last)
            .map(|no| {
                self.syntax
                    .line(file, end.side, no)
                    .map(|t| format!(" {t}"))
            })
            .collect::<Option<_>>()?;
        if last < end.no {
            lines.push(format!(
                "… cut here: lines {}-{} aren't quoted",
                last + 1,
                end.no
            ));
        }
        Some(lines.join("\n"))
    }

    /// The text an ask about `target` sends, a comment on it carries to an
    /// agent and a copy of it holds: where it is, the hunk around it and
    /// the scope it sits in, then `body`.
    fn payload(&self, origin: &Origin, target: &Target, body: &str) -> String {
        let label = self.label();
        let (title, code, scope) = match target {
            Target::Line { file, start, end } => match self.file_of(file) {
                Some((index, diff)) => (
                    ask::title(diff, target).unwrap_or_else(|| target.place()),
                    self.code_of(file, *start, *end),
                    self.syntax
                        .get(index, end.side)
                        .and_then(|parsed| parsed.enclosing(end.no))
                        .map(|scope| scope.header.clone()),
                ),
                None => (
                    format!("{} (not in the diff now)", target.place()),
                    None,
                    None,
                ),
            },
            Target::File { file } => (format!("{file}, the whole file"), None, None),
            Target::Change => ("the whole change".to_owned(), None, None),
        };
        let heading = crate::agent::heading(&format!("{title} · {label}"), origin);
        ask::payload(&heading, scope.as_deref(), code.as_deref(), body)
    }

    /// The text a saved comment carries to an agent or a copy, as
    /// [`Self::payload`] has it; but one whose code has moved since quotes
    /// the lines it was written on, so it isn't read as about the code at
    /// those line numbers now.
    fn comment_payload(&self, origin: &Origin, comment: &Comment) -> String {
        let Some(code) = self.written_code(comment) else {
            return self.payload(origin, &comment.target, &comment.body);
        };
        let title = format!(
            "{} as it read when commented on (it has changed since) · {}",
            comment.place(),
            self.label()
        );
        let heading = crate::agent::heading(&title, origin);
        ask::payload(&heading, None, Some(&code), &comment.body)
    }

    /// The code a saved comment quotes: the lines it was written on when
    /// that code has moved since, else as [`Self::code_of`] has it.
    pub(super) fn comment_code(&self, comment: &Comment) -> Option<String> {
        if let Some(code) = self.written_code(comment) {
            return Some(code);
        }
        let Target::Line { file, start, end } = &comment.target else {
            return None;
        };
        self.code_of(file, *start, *end)
    }

    /// The lines a comment whose code has moved was written on, as patch
    /// text, each once: an unchanged line kept on both sides, in either
    /// order, shows once.
    fn written_code(&self, comment: &Comment) -> Option<String> {
        let lines = comment
            .lines
            .as_ref()
            .filter(|_| self.code_moved(comment))?;
        let mut out: Vec<String> = Vec::new();
        // The line before was the second of a pair, so this one starts
        // the next line's.
        let mut paired = false;
        for (n, line) in lines.iter().enumerate() {
            let twin = !paired && n > 0 && {
                let before = &lines[n - 1];
                before.kind == Kind::Context
                    && line.kind == Kind::Context
                    && before.side != line.side
                    && before.text == line.text
            };
            paired = twin;
            if !twin {
                let mark = match line.kind {
                    Kind::Context => ' ',
                    Kind::Removed => '-',
                    Kind::Added => '+',
                };
                out.push(format!("{mark}{}", line.text));
            }
        }
        Some(out.join("\n"))
    }

    /// The code an ask about `start..=end` of `file` quotes: the hunk
    /// around the lines, or for lines outside every hunk, the lines.
    fn code_of(&self, file: &str, start: LineNo, end: LineNo) -> Option<String> {
        let (index, diff) = self.file_of(file)?;
        ask::neighborhood(diff, start, end).or_else(|| self.plain_lines(index, start, end))
    }

    /// `y`: the lines, as an ask would send them, without a question.
    fn copy_range(&mut self) -> Vec<Effect> {
        let Some(picked) = self
            .picked()
            .filter(|p| matches!(p.target, Target::Line { .. }))
        else {
            return vec![Effect::Say("Move to a line to copy it".into())];
        };
        let text = self.payload(&self.ask_origin(), &picked.target, "");
        self.select_from = None;
        vec![Effect::Copy {
            text,
            what: picked.target.place(),
        }]
    }

    /// `c` and `@`: the box over the diff, for the lines clipped to one
    /// hunk, which become the selection shown.
    fn open_box(&mut self, ask: bool) -> Vec<Effect> {
        self.try_open_box(ask)
            .unwrap_or_else(|why| vec![Effect::Say(why.into())])
    }

    /// [`Self::open_box`], or why there's nothing to open it on.
    fn try_open_box(&mut self, ask: bool) -> Result<Vec<Effect>, &'static str> {
        let picked = self.picked();
        let picked = match picked {
            Some(p) if !ask || matches!(p.target, Target::Line { .. }) => p,
            _ if ask => return Err("Move to a line to ask about it"),
            _ => return Err("Move to a line to comment on it"),
        };
        if picked.from != picked.to {
            self.select_from = Some(picked.from);
            self.cursor = picked.to;
        } else {
            self.select_from = None;
            self.cursor = picked.from;
        }
        let spot = self.spot(picked.target);
        let purpose = if ask {
            Purpose::Ask(spot)
        } else {
            Purpose::Comment(spot)
        };
        Ok(self.input(purpose, String::new()))
    }

    /// Sends comment `id` to the agent, which answers when it's there.
    fn deliver(&self, id: CommentId) -> Vec<Effect> {
        let Some(comment) = self.review.get(id) else {
            return Vec::new();
        };
        let place = comment.place();
        let origin = self.ask_origin();
        vec![
            Effect::ToAgent(ToAgent::Comment {
                text: self.comment_payload(&origin, comment),
                origin: Box::new(origin),
                key: self.review.key.clone(),
                ids: vec![id],
                what: String::new(),
            }),
            Effect::Say(format!("Sending the comment on {place} to the agent…")),
        ]
    }

    /// A PR's diff asks about the PR, so the ask goes to the agent on its
    /// head branch and continues that PR's agent.
    pub(super) fn ask_origin(&self) -> Origin {
        let pr = self.loaded.as_ref().and_then(|l| l.patch.pr.as_ref());
        Origin {
            cwd: self.cwd.clone(),
            repo: crate::git::RepoLoc::find(&self.cwd).ok().flatten(),
            pr: pr.map(|pr| crate::agent::gather::PrOrigin {
                item: pr.item.clone(),
                head: pr.branch.clone(),
            }),
            block: std::env::var("REX_BLOCK").ok().and_then(|b| b.parse().ok()),
        }
    }

    /// The file, side and line a row shows, for the scopes pinned above
    /// it. A comment row counts as the code line it sits under.
    fn line_at(&self, row: usize) -> Option<(usize, Side, u32)> {
        for row in self.layout.rows.get(..=row)?.iter().rev() {
            match row {
                Row::Code(code) => {
                    return match (&code.new, &code.old) {
                        (Some(new), _) => Some((code.file, Side::New, new.no)),
                        (None, Some(old)) => Some((code.file, Side::Old, old.no)),
                        (None, None) => None,
                    };
                }
                Row::Fold { file, new, .. } => return Some((*file, Side::New, *new)),
                Row::Comment { .. } => continue,
                _ => return None,
            }
        }
        None
    }

    /// The scope headers to pin above row `top`, outermost first.
    fn pinned(&self, top: usize, room: usize) -> Vec<(usize, Side, &Scope)> {
        let Some((file, side, no)) = self.line_at(top) else {
            return Vec::new();
        };
        let Some(parsed) = self.syntax.get(file, side) else {
            return Vec::new();
        };
        let scopes = parsed.sticky(no);
        let skip = scopes.len().saturating_sub(room.min(MAX_PINNED));
        scopes[skip..].iter().map(|s| (file, side, *s)).collect()
    }

    /// The side of the cursor's file the outline lists, with its scopes.
    fn outline_scopes(&self) -> Option<(usize, Side, &[Scope])> {
        let file = self.current_file()?;
        let deleted = self.loaded.as_ref()?.patch.diff.files.get(file)?.status == Status::Deleted;
        let side = if deleted { Side::Old } else { Side::New };
        Some((file, side, self.syntax.get(file, side)?.scopes()))
    }

    /// The outline entry the cursor is in.
    fn current_scope(&self) -> Option<usize> {
        let (file, side, scopes) = self.outline_scopes()?;
        let (at_file, at_side, no) = self.line_at(self.cursor)?;
        if (at_file, at_side) != (file, side) {
            return None;
        }
        scopes
            .iter()
            .enumerate()
            .filter(|(_, s)| s.start <= no && no <= s.end)
            .max_by_key(|(_, s)| s.depth)
            .map(|(i, _)| i)
    }

    /// Outline entries whose header has every word of `filter`.
    fn matching_scopes(&self, filter: &str) -> Vec<usize> {
        let Some((_, _, scopes)) = self.outline_scopes() else {
            return Vec::new();
        };
        let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
        scopes
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                let header = s.header.to_lowercase();
                words.iter().all(|w| header.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Moves the cursor to line `no` of a side, opening its file and the
    /// folded run it's in.
    fn jump_to(&mut self, file: usize, side: Side, no: u32) {
        let Some(path) = self.path_of(file).map(str::to_owned) else {
            return;
        };
        self.folds.files.insert(path.clone(), false);
        self.relayout();
        let gap = self.layout.rows.iter().find_map(|row| match row {
            Row::Fold {
                file: f,
                gap,
                old,
                new,
                lines,
                expandable: true,
                ..
            } if *f == file => {
                let start = if side == Side::New { *new } else { *old };
                (start <= no && no < start + lines).then_some(*gap)
            }
            _ => None,
        });
        if let Some(gap) = gap {
            self.folds.gaps.insert((path.clone(), gap));
            self.relayout();
        }
        self.cursor = self.find(&Anchor::Line { path, side, no });
        self.top.set(self.cursor);
        self.select_from = None;
    }

    fn jump_to_scope(&mut self, index: usize) {
        let Some((file, side, scopes)) = self.outline_scopes() else {
            return;
        };
        if let Some(start) = scopes.get(index).map(|s| s.start) {
            self.jump_to(file, side, start);
        }
    }

    /// `t`: shows the sidebar and focuses it; again, closes it.
    fn toggle_outline(&mut self) -> Vec<Effect> {
        if self.outline.shown && self.outline.focused {
            self.outline.shown = false;
            self.outline.focused = false;
            return Vec::new();
        }
        if self.outline_scopes().is_none_or(|(_, _, s)| s.is_empty()) && !self.outline.shown {
            return vec![Effect::Say(
                "No outline for this file: its language isn't one HemLock parses".into(),
            )];
        }
        self.outline.shown = true;
        self.outline.focused = true;
        self.outline.selected = self.current_scope().unwrap_or(0);
        Vec::new()
    }

    fn resize_outline(&mut self, by: i32) {
        let width = i32::from(self.outline.width) + by;
        self.outline.width =
            u16::try_from(width.clamp(i32::from(OUTLINE_MIN), i32::from(OUTLINE_MAX)))
                .unwrap_or(OUTLINE_WIDTH);
    }

    fn outline_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let count = self.outline_scopes().map_or(0, |(_, _, s)| s.len());
        let last = count.saturating_sub(1);
        let selected = &mut self.outline.selected;
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return vec![Effect::Quit];
            }
            KeyCode::Char('j') | KeyCode::Down => *selected = (*selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => *selected = 0,
            KeyCode::Char('G') | KeyCode::End => *selected = last,
            KeyCode::Enter => {
                let index = *selected;
                self.outline.focused = false;
                self.jump_to_scope(index);
            }
            KeyCode::Esc | KeyCode::Tab => self.outline.focused = false,
            KeyCode::Char('t') => return self.toggle_outline(),
            KeyCode::Char('<') => self.resize_outline(-4),
            KeyCode::Char('>') => self.resize_outline(4),
            _ => {}
        }
        Vec::new()
    }

    fn label(&self) -> String {
        self.loaded
            .as_ref()
            .map(|l| l.patch.label.clone())
            .unwrap_or_else(|| "the diff".to_owned())
    }

    fn show_comments(&mut self) -> Vec<Effect> {
        if self.review.comments.is_empty() {
            return vec![Effect::Say("No comments yet: c comments on a line".into())];
        }
        self.overlay = Overlay::Comments { selected: 0 };
        Vec::new()
    }

    fn input(&mut self, purpose: Purpose, text: String) -> Vec<Effect> {
        self.overlay = Overlay::Input {
            purpose,
            editor: Editor::new(&text),
        };
        Vec::new()
    }

    fn normal_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let (jumped, cursor) = (std::mem::take(&mut self.jumped), self.cursor);
        let effects = self.key_unjumped(key);
        if jumped && self.cursor != cursor {
            self.select_from = None;
        }
        effects
    }

    fn key_unjumped(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let half = self.page() / 2;
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Char('q') if self.back => return self.ask_quit(key, Effect::Pop),
            KeyCode::Char('q') => return self.ask_quit(key, Effect::Quit),
            KeyCode::Char('S') => return self.open_verdict(),
            KeyCode::Char('1'..='4') if self.in_pr_tabs() => {
                return self.ask_quit(key, Effect::PopKey(key));
            }
            KeyCode::Left | KeyCode::BackTab if self.in_pr_tabs() => {
                return self.ask_quit(key, Effect::PopKey(KeyEvent::from(KeyCode::Left)));
            }
            KeyCode::Right | KeyCode::Tab if self.in_pr_tabs() => {
                return self.ask_quit(key, Effect::PopKey(KeyEvent::from(KeyCode::Right)));
            }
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
            KeyCode::Enter if !ctrl => match self.layout.rows.get(self.cursor) {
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
            KeyCode::Char('0') => self.hscroll = 0,
            KeyCode::Char('o') => return self.other_side(),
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
            KeyCode::Char('m') => return self.show_comments(),
            KeyCode::Tab | KeyCode::Char('O') => return self.show_overview(),
            KeyCode::Char('V') | KeyCode::Char('v') => {
                self.select_from = match self.select_from {
                    Some(_) => None,
                    None => Some(self.cursor),
                };
            }
            KeyCode::Esc if self.select_from.is_some() => self.select_from = None,
            KeyCode::Esc if self.back => return self.ask_quit(key, Effect::Pop),
            KeyCode::Esc => return self.ask_quit(key, Effect::Quit),
            KeyCode::Char('c' | 'C') => return self.open_box(false),
            KeyCode::Char('F') => {
                let Some(path) = self.current_file().and_then(|f| self.path_of(f)) else {
                    return vec![Effect::Say("Move to a file first".into())];
                };
                let target = Target::File {
                    file: path.to_owned(),
                };
                return self.note_box(target);
            }
            KeyCode::Char('M') => return self.note_box(Target::Change),
            KeyCode::Char('y') => return self.copy_range(),
            KeyCode::Char('Y') => {
                if self.review.comments.is_empty() {
                    return vec![Effect::Say("No comments to copy".into())];
                }
                let n = self.review.comments.len();
                let origin = self.ask_origin();
                let text: Vec<String> = self
                    .review
                    .comments
                    .iter()
                    .map(|c| self.comment_payload(&origin, c))
                    .collect();
                return vec![Effect::Copy {
                    text: text.join("\n"),
                    what: format!("{n} comment{}", if n == 1 { "" } else { "s" }),
                }];
            }
            KeyCode::Char('@') => return self.open_box(true),
            KeyCode::Enter if ctrl => return self.open_box(true),
            KeyCode::Char('t') => return self.toggle_outline(),
            KeyCode::Char('T') => {
                if self.outline_scopes().is_none_or(|(_, _, s)| s.is_empty()) {
                    return vec![Effect::Say(
                        "No outline for this file: its language isn't one HemLock parses".into(),
                    )];
                }
                self.overlay = Overlay::Outline {
                    filter: String::new(),
                    selected: self.current_scope().unwrap_or(0),
                };
            }
            KeyCode::Char('<') if self.outline.shown => self.resize_outline(-4),
            KeyCode::Char('>') if self.outline.shown => self.resize_outline(4),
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
            Overlay::Verdict => self.verdict_key(key),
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
                        self.overview = None;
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
                    KeyCode::Char('g' | 'p') => {
                        if let Some(id) = id {
                            return self.confirm_post(Back::List { selected: at, id });
                        }
                    }
                    KeyCode::Char('a') => {
                        if let Some(id) = id {
                            self.overlay = Overlay::None;
                            return self.deliver(id);
                        }
                    }
                    KeyCode::Char('y') => {
                        if let Some(comment) = id.and_then(|id| self.review.get(id)) {
                            return vec![Effect::Copy {
                                text: self.comment_payload(&self.ask_origin(), comment),
                                what: format!("the comment on {}", comment.place()),
                            }];
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
            Overlay::Outline { filter, selected } => {
                let (mut filter, mut selected) = (std::mem::take(filter), *selected);
                match key.code {
                    KeyCode::Esc => {
                        self.overlay = Overlay::None;
                        return Vec::new();
                    }
                    KeyCode::Enter => {
                        self.overlay = Overlay::None;
                        if let Some(index) = self.matching_scopes(&filter).get(selected).copied() {
                            self.jump_to_scope(index);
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
                let count = self.matching_scopes(&filter).len();
                selected = selected.min(count.saturating_sub(1));
                self.overlay = Overlay::Outline { filter, selected };
                Vec::new()
            }
            Overlay::Input { editor, .. } => match editor.edit(key) {
                Edit::None => Vec::new(),
                Edit::Cancel => {
                    let typed = !editor.body().is_empty();
                    self.overlay = Overlay::None;
                    if typed {
                        vec![Effect::Say("Discarded".into())]
                    } else {
                        Vec::new()
                    }
                }
                edit => self.finish_input(edit),
            },
            Overlay::Confirm { to, .. } => match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter if !matches!(to, To::Finding { .. }) => {
                    self.post_confirmed()
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.back_from_confirm();
                    Vec::new()
                }
                _ => Vec::new(),
            },
        }
    }

    /// What enter, ctrl+enter or ctrl+g does with the box's text: an
    /// empty box stays open and says so.
    fn finish_input(&mut self, edit: Edit) -> Vec<Effect> {
        let Overlay::Input { purpose, editor } = &self.overlay else {
            return Vec::new();
        };
        if editor.body().is_empty()
            && let Purpose::Edit(id) = purpose
            && let Some(target) = self.review.get(*id).map(|c| c.target.clone())
            && !matches!(target, Target::Line { .. })
        {
            let id = *id;
            self.overlay = Overlay::None;
            self.review.delete(id);
            self.relayout_keeping_place();
            let mut effects = self.save();
            effects.push(Effect::Say(overview::note_word(&target, "cleared")));
            return effects;
        }
        if editor.body().is_empty() {
            return vec![Effect::Say(
                "Write something first, or esc to cancel".into(),
            )];
        }
        if edit == Edit::Post {
            let Overlay::Input { purpose, editor } =
                std::mem::replace(&mut self.overlay, Overlay::None)
            else {
                return Vec::new();
            };
            return self.confirm_post(Back::Box { purpose, editor });
        }
        let ask = edit == Edit::Agent || matches!(purpose, Purpose::Ask(_));
        let Overlay::Input { purpose, editor } =
            std::mem::replace(&mut self.overlay, Overlay::None)
        else {
            return Vec::new();
        };
        let first = self.select_from.map(|from| from.min(self.cursor));
        let id = self.save_box(purpose, editor.body());
        let mut effects = self.save();
        if ask {
            effects.extend(self.deliver(id));
            if let Some(first) = first {
                self.cursor = first;
            }
        } else {
            if let Some(target) = self.review.get(id).map(|c| &c.target) {
                effects.push(Effect::Say(match target {
                    Target::Line { .. } => {
                        format!("Saved a comment on {}: m lists them", target.place())
                    }
                    _ => overview::note_word(target, "saved"),
                }));
            }
        }
        effects
    }

    /// Saves what the box holds as a new comment, or as the edit of one,
    /// and clears the selection.
    fn save_box(&mut self, purpose: Purpose, body: String) -> CommentId {
        let id = match purpose {
            Purpose::Comment(spot) | Purpose::Ask(spot) => {
                self.review
                    .add(spot.target, spot.lines, body, jiff::Timestamp::now())
            }
            Purpose::Edit(id) => {
                self.review.edit(id, body);
                id
            }
        };
        self.select_from = None;
        self.relayout_keeping_place();
        id
    }

    /// The question before posting, once the post could happen: it's asked
    /// of a PR diff only once it's GitHub's current one, about lines
    /// GitHub takes comments on, and of a local diff only on a branch of
    /// a repo on GitHub.
    fn confirm_post(&mut self, back: Back) -> Vec<Effect> {
        let saved = |c: &Comment, body: String| {
            let posted = c.posted().map(str::to_owned);
            (c.target.clone(), c.lines.clone(), posted, body)
        };
        let (target, written, posted, body) = match &back {
            Back::Box { purpose, editor } => match purpose {
                Purpose::Comment(spot) | Purpose::Ask(spot) => {
                    (spot.target.clone(), spot.lines.clone(), None, editor.body())
                }
                Purpose::Edit(id) => match self.review.get(*id) {
                    Some(c) => saved(c, editor.body()),
                    None => return Vec::new(),
                },
            },
            Back::List { id, .. } => match self.review.get(*id) {
                Some(c) => saved(c, c.body.clone()),
                None => return Vec::new(),
            },
        };
        let loaded = self.loaded.as_deref();
        let mut effects = Vec::new();
        let to = match super::post::destination(
            loaded,
            self.venue(),
            &target,
            written.as_deref(),
            posted.as_deref(),
        ) {
            Ok(Destination::Ready(to)) => To::Pr(to.label()),
            Ok(Destination::Find { lookup, .. }) => {
                let asked = Load::default();
                effects.push(Effect::Fetch(Job::Diff(DiffJob::FindPr {
                    lookup: lookup.clone(),
                    asked: asked.handle(),
                })));
                To::Finding { lookup, asked }
            }
            Err(refusal) => {
                self.overlay = Overlay::from(back);
                return refusal;
            }
        };
        self.overlay = Overlay::Confirm {
            back,
            to,
            place: target.place(),
            body,
        };
        effects
    }

    /// `n` to the question: back to the box or the list it came from.
    fn back_from_confirm(&mut self) {
        if let Overlay::Confirm { back, .. } = std::mem::replace(&mut self.overlay, Overlay::None) {
            self.overlay = Overlay::from(back);
        }
    }

    /// The PR a lookup the question waits on found: the question names
    /// it, or, with none found, goes back and says why.
    fn found(
        &mut self,
        asked: &super::LoadRef,
        result: &Result<Option<OpenPr>, String>,
    ) -> Vec<Effect> {
        let Overlay::Confirm { to, .. } = &mut self.overlay else {
            return Vec::new();
        };
        let lookup = match to {
            To::Finding {
                lookup,
                asked: ours,
            } if ours.is(asked) => lookup.clone(),
            _ => return Vec::new(),
        };
        let why = match result {
            Ok(Some(pr)) => {
                *to = To::Found(Box::new((lookup, pr.clone())));
                return Vec::new();
            }
            Ok(None) => format!(
                "Not posted: {} has no open PR in {}",
                lookup.head, lookup.repo
            ),
            Err(err) => format!("Not posted: couldn't look up {lookup}: {err}"),
        };
        self.back_from_confirm();
        vec![Effect::Warn(why)]
    }

    /// `y` to the question: saves the box's text first, then posts.
    fn post_confirmed(&mut self) -> Vec<Effect> {
        let Overlay::Confirm { back, to, .. } = std::mem::replace(&mut self.overlay, Overlay::None)
        else {
            return Vec::new();
        };
        let found = match to {
            To::Found(found) => Some(*found),
            To::Pr(_) | To::Finding { .. } => None,
        };
        let mut effects = Vec::new();
        let id = match back {
            Back::Box { purpose, editor } => {
                let id = self.save_box(purpose, editor.body());
                effects.extend(self.save());
                id
            }
            Back::List { id, .. } => id,
        };
        let loaded = self.loaded.as_deref();
        let venue = self.venue();
        effects.extend(super::post::start(
            loaded,
            venue,
            &self.review,
            id,
            found.as_ref(),
        ));
        effects
    }

    fn jump_to_comment(&mut self, id: CommentId) {
        let file = self
            .review
            .get(id)
            .and_then(|c| c.file())
            .map(str::to_owned);
        if let Some(path) = file {
            self.folds.files.insert(path, false);
            self.relayout();
        }
        let lines = match self.review.get(id).map(|c| &c.target) {
            Some(Target::Line { file, start, end }) => Some((file.clone(), *start, *end)),
            _ => None,
        };
        let row_of = |path: &str, line: LineNo| {
            self.locate(&Anchor::Line {
                path: path.to_owned(),
                side: line.side,
                no: line.no,
            })
        };
        if let Some((path, start, end)) = lines
            && let (Some(first), Some(last)) = (row_of(&path, start), row_of(&path, end))
        {
            let (first, last) = (first.min(last), first.max(last));
            self.select_from = (first != last).then_some(last);
            self.jumped = true;
            self.cursor = first;
            self.top.set(first.saturating_sub(SCROLL_OFF));
        } else if let Some(row) = self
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

    fn draw_body(&self, frame: &mut Frame, area: Rect, numbers: DiffNumbers) {
        let Some(mut look) = self.look() else {
            let text = match &self.error {
                Some(err) => Line::from(format!(" {err}")).fg(Color::Red),
                None => Line::from(format!(" Loading {}…", self.label())).fg(Color::DarkGray),
            };
            frame.render_widget(Paragraph::new(text), area);
            return;
        };
        look.numbers = numbers;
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
        let room = height / 3;
        let mut top = self.visible_top(&look, height);
        let mut pinned = self.pinned(top, room);
        if !pinned.is_empty() {
            let first = pinned.len();
            top = self.visible_top(&look, height - first);
            pinned = self.pinned(top, first);
        }
        self.top.set(top);
        let (from, to) = self.range();
        let selecting = self.select_from.is_some();
        let mut lines: Vec<Line> = Vec::with_capacity(height);
        for (k, (file, side, scope)) in pinned.iter().enumerate() {
            lines.push(look.sticky(*file, *side, scope, k + 1 == pinned.len()));
        }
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
            Overlay::Outline { filter, selected } => {
                self.draw_outline_overlay(frame, area, filter, *selected);
            }
            Overlay::Comments { selected } => self.draw_comments(frame, area, *selected),
            Overlay::Input { purpose, editor } => self.draw_box(frame, area, purpose, editor),
            Overlay::Confirm {
                to, place, body, ..
            } => self.draw_confirm(frame, area, to, place, body),
            Overlay::Verdict => self.draw_verdict(frame, area),
        }
    }

    /// The box an ask or a comment is written in: a rule across the foot
    /// of the diff, titled with what enter does and where, over 1 to 5
    /// lines of text. The diff above it, selection and all, is the
    /// context: the box shows no code.
    fn draw_box(&self, frame: &mut Frame, area: Rect, purpose: &Purpose, editor: &Editor) {
        if area.height < 2 || area.width < 4 {
            return;
        }
        let note = |target: &Target| match target {
            Target::Change => Some(" note on the whole change ".to_owned()),
            Target::File { file } => Some(format!(" note on {file} ")),
            Target::Line { .. } => None,
        };
        let title = match purpose {
            Purpose::Ask(Spot { target, .. }) => {
                format!(" ask the agent about {} ", target.place())
            }
            Purpose::Comment(Spot { target, .. }) => {
                note(target).unwrap_or_else(|| format!(" comment on {} ", target.place()))
            }
            Purpose::Edit(id) => match self.review.get(*id) {
                Some(c) => note(&c.target)
                    .unwrap_or_else(|| format!(" edit the comment on {} ", c.place())),
                None => String::new(),
            },
        };
        let width = usize::from(area.width.saturating_sub(2));
        let rows = editor.rows(width).min(usize::from(area.height) - 1);
        let height = rows as u16 + 1;
        let rect = Rect {
            x: area.x,
            y: area.y + area.height - height,
            width: area.width,
            height,
        };
        let colour = match purpose {
            Purpose::Ask(_) => Color::Cyan,
            _ => Color::Yellow,
        };
        let block = Block::new()
            .borders(Borders::TOP)
            .border_style(Style::new().fg(colour))
            .title(Span::styled(title, Style::new().fg(colour)));
        let inner = block.inner(rect);
        frame.render_widget(Clear, rect);
        frame.render_widget(block, rect);
        let text = Rect {
            x: inner.x + 1,
            width: inner.width.saturating_sub(2),
            ..inner
        };
        frame.render_widget(Paragraph::new(editor.lines(width, rows)), text);
    }

    /// The question before posting to the PR `to` names.
    fn draw_confirm(&self, frame: &mut Frame, area: Rect, to: &To, place: &str, body: &str) {
        let question = match to {
            To::Pr(item) => format!(" Post this comment to {item}?"),
            To::Finding { lookup, .. } => format!(" Finding {lookup}…"),
            To::Found(found) => format!(
                " Post this comment to {} “{}”?",
                found.1.item, found.1.title
            ),
        };
        let mut lines = vec![
            Line::from(question),
            Line::default(),
            Line::from(format!(" {place}").fg(Color::Blue)),
        ];
        let body_lines: Vec<&str> = body.lines().collect();
        for line in body_lines.iter().take(6) {
            lines.push(Line::from(format!("   {line}").fg(Color::Yellow)));
        }
        if body_lines.len() > 6 {
            lines.push(Line::from("   …".fg(Color::DarkGray)));
        }
        lines.push(Line::default());
        let mut keys = vec![
            Span::styled(" y", Style::new().fg(Color::Green).bold()),
            Span::styled(" post    ", Style::new().fg(Color::DarkGray)),
            Span::styled("n", Style::new().fg(Color::Red).bold()),
            Span::styled(" back", Style::new().fg(Color::DarkGray)),
        ];
        if matches!(to, To::Finding { .. }) {
            keys.drain(..2);
            keys[0] = Span::styled(" n", Style::new().fg(Color::Red).bold());
        }
        lines.push(Line::from(keys));
        let rect = centered(area, 64, lines.len() as u16 + 2);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .block(Block::bordered().title(" post to the PR ")),
            rect,
        );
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

    /// An outline entry: indented by depth, marked by kind.
    fn outline_line(scope: &Scope, width: usize, selected: bool, current: bool) -> Line<'static> {
        let mark = match scope.kind {
            ScopeKind::Function => "ƒ ",
            ScopeKind::Type => "◆ ",
            ScopeKind::Module => "▸ ",
        };
        let pointer = if selected { "▸" } else { " " };
        let mut text = format!(
            "{pointer}{}{mark}{}",
            "  ".repeat(scope.depth),
            scope.header
        );
        if text.chars().count() > width {
            text = text
                .chars()
                .take(width.saturating_sub(1))
                .collect::<String>()
                + "…";
        }
        let style = match (selected, current) {
            (true, _) => Style::new().bold(),
            (false, true) => Style::new().fg(Color::Cyan),
            (false, false) => Style::new(),
        };
        Line::from(Span::styled(text, style))
    }

    fn draw_outline(&self, frame: &mut Frame, area: Rect) {
        let Some((_, _, scopes)) = self.outline_scopes() else {
            frame.render_widget(
                Paragraph::new(Line::from(" no outline").fg(Color::DarkGray))
                    .block(Block::new().borders(Borders::RIGHT)),
                area,
            );
            return;
        };
        let current = self.current_scope();
        let selected = if self.outline.focused {
            Some(self.outline.selected)
        } else {
            current
        };
        let rows = usize::from(area.height.saturating_sub(1));
        let start = selected.unwrap_or(0).saturating_sub(rows.saturating_sub(1));
        let width = usize::from(area.width.saturating_sub(1));
        let mut lines = vec![Line::from(
            if self.outline.focused {
                " outline · enter jumps"
            } else {
                " outline · t focuses"
            }
            .fg(Color::DarkGray),
        )];
        lines.extend(
            scopes
                .iter()
                .enumerate()
                .skip(start)
                .take(rows)
                .map(|(i, s)| {
                    Self::outline_line(
                        s,
                        width,
                        self.outline.focused && Some(i) == selected,
                        Some(i) == current,
                    )
                }),
        );
        let border = if self.outline.focused {
            Color::Blue
        } else {
            Color::DarkGray
        };
        frame.render_widget(
            Paragraph::new(lines).block(
                Block::new()
                    .borders(Borders::RIGHT)
                    .border_style(Style::new().fg(border)),
            ),
            area,
        );
    }

    fn draw_outline_overlay(&self, frame: &mut Frame, area: Rect, filter: &str, selected: usize) {
        let Some((file, _, scopes)) = self.outline_scopes() else {
            return;
        };
        let matching = self.matching_scopes(filter);
        let rect = centered(area, 80, (matching.len() as u16 + 4).min(area.height));
        let rows = usize::from(rect.height.saturating_sub(4));
        let start = selected.saturating_sub(rows.saturating_sub(1));
        let width = usize::from(rect.width.saturating_sub(2));
        let mut lines = vec![Line::from(vec![
            Span::styled(" / ", Style::new().fg(Color::Blue)),
            Span::raw(filter.to_owned()),
            Span::styled("▏", Style::new().fg(Color::Blue)),
        ])];
        for (n, &index) in matching.iter().enumerate().skip(start).take(rows) {
            lines.push(Self::outline_line(
                &scopes[index],
                width,
                n == selected,
                false,
            ));
        }
        lines.push(Line::from(
            format!(
                " ↑↓ move · enter jump · esc close   {} of {}",
                matching.len(),
                scopes.len()
            )
            .fg(Color::DarkGray),
        ));
        let path = self.path_of(file).unwrap_or_default();
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(format!(" outline of {path} "))),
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
                let colour = super::render::state_colour(&c.state);
                let line = Line::from(vec![
                    Span::styled(pointer, Style::new().fg(Color::Blue)),
                    Span::styled("● ", Style::new().fg(colour)),
                    Span::styled(format!("{}  ", c.place()), Style::new().fg(Color::Blue)),
                    Span::styled(first, Style::new().fg(Color::Yellow)),
                    Span::styled(format!("  {}", c.state.label()), Style::new().fg(colour)),
                    Span::styled(self.drift(c), Style::new().fg(Color::Red)),
                ]);
                if n == selected {
                    line.add_modifier(Modifier::BOLD)
                } else {
                    line
                }
            })
            .collect();
        lines.push(Line::from(
            " enter jump · a send to the agent · p post to the PR · e edit · d delete · y copy · esc close"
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
    ("space b  ^f/^b", "a page down or up"),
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
    ("t  T", "outline: sidebar (again: close it) or overlay"),
    ("< >", "narrow or widen the outline sidebar"),
    ("i", "split or inline layout"),
    (
        "W  H/←  L/→  0",
        "wrap long lines, scroll sideways, or back to the left edge",
    ),
    (
        "o",
        "the other side: working tree against the branch's base, or back",
    ),
    ("w", "mark this file viewed and fold it (again: not viewed)"),
    ("V/v", "select lines; esc clears"),
    (
        "c  C",
        "comment on the line or selection (a file note on a header)",
    ),
    (
        "F  M",
        "note on this file, or on the whole change (again: edit it)",
    ),
    (
        "tab  O",
        "overview of every file (O from a PR's Code tab): notes, viewed marks",
    ),
    (
        "m",
        "comments: jump, send to the agent, post to GitHub (g), edit, delete, copy",
    ),
    ("ctrl+g", "in a comment box: save it and post it to the PR"),
    ("y  Y", "copy these lines, or every comment"),
    ("@  ctrl+enter", "ask an agent about the line or selection"),
    ("r", "reload (working-tree diffs reload by themselves)"),
    ("1-4  ←/→  tab", "from a PR's Code tab: the PR's other tabs"),
    (
        "S",
        "send the drafts and notes to the agent as one review, with a verdict",
    ),
    (
        "q  esc",
        "quit; asks again while notes are unsent; esc first clears a selection",
    ),
    ("ctrl+c", "quit at once"),
];

/// The lines from the first of `codes` to the last, as GitHub counts
/// them: a removed line comes before an added one, unchanged lines count
/// on the new side, and only removed lines stay on the old side.
fn line_target(path: String, codes: &[&Code]) -> Option<Target> {
    let line = |start, end| Target::Line {
        file: path.clone(),
        start,
        end,
    };
    let (first, last) = match codes {
        [] => return None,
        [one] => {
            let (side, no) = one.anchor()?;
            let only = LineNo { side, no };
            return Some(line(only, only));
        }
        [first, .., last] => (first, last),
    };
    let kind =
        |cell: &Option<super::layout::Cell>, kind| cell.as_ref().is_some_and(|c| c.kind == kind);
    let removed = codes.iter().any(|c| kind(&c.old, Kind::Removed));
    let added = codes.iter().any(|c| kind(&c.new, Kind::Added));
    let old = |no| LineNo {
        side: Side::Old,
        no,
    };
    let new = |no| LineNo {
        side: Side::New,
        no,
    };
    if removed && !added {
        return Some(line(
            old(first.old.as_ref()?.no),
            old(last.old.as_ref()?.no),
        ));
    }
    let start = match (&first.old, &first.new) {
        (Some(cell), _) if cell.kind == Kind::Removed => old(cell.no),
        (_, Some(cell)) => new(cell.no),
        (Some(cell), None) => old(cell.no),
        (None, None) => return None,
    };
    let end = match (&last.old, &last.new) {
        (_, Some(cell)) => new(cell.no),
        (Some(cell), None) => old(cell.no),
        (None, None) => return None,
    };
    Some(line(start, end))
}

/// A commit id's first 7 characters.
fn short(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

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
        let mut effects = if !matches!(self.overlay, Overlay::None) {
            self.overlay_key(key)
        } else if self.overview.is_some() {
            self.overview_key(key)
        } else if self.outline.shown && self.outline.focused {
            self.outline_key(key)
        } else {
            self.normal_key(key)
        };
        if self.quit_armed != Some(key.code) {
            self.quit_armed = None;
        }
        effects.extend(self.release_held());
        effects
    }

    /// A paste goes into the box when it's open, newlines and all.
    fn paste(&mut self, text: &str) -> Vec<Effect> {
        if let Overlay::Input { editor, .. } = &mut self.overlay {
            editor.insert(text);
        }
        Vec::new()
    }

    /// ⇧⌘A from Rex: the same small ask box as `@`, over the diff; a
    /// question Rex's palette carried is asked at once, as leaf does.
    /// A new head held for a box this closes is shown either way.
    fn ask(&mut self, question: Option<&str>) -> (Vec<Effect>, Result<(), String>) {
        self.overlay = Overlay::None;
        self.overview = None;
        self.outline.focused = false;
        let mut effects = self.release_held();
        match self.try_open_box(true) {
            Ok(opened) => effects.extend(opened),
            Err(why) => return (effects, Err(why.to_owned())),
        }
        if let (Some(question), Overlay::Input { editor, .. }) = (question, &mut self.overlay) {
            editor.insert(question);
            effects.extend(self.finish_input(Edit::Enter));
        }
        (effects, Ok(()))
    }

    fn done(&mut self, done: &Done) -> Vec<Effect> {
        let Done::Diff(done) = done else {
            return Vec::new();
        };
        match done {
            DiffDone::Loaded { load, result } if self.load.is(load) => {
                // A PR's load ends once its patch is current, or fails.
                self.loading = matches!(result,
                    Ok(loaded) if loaded.contents.is_none() || loaded.patch.pr.is_some());
                let mut effects = match result {
                    Ok(loaded) => {
                        self.error = None;
                        self.apply(loaded.clone())
                    }
                    Err(err) => {
                        self.error = Some(err.clone());
                        Vec::new()
                    }
                };
                if self.reload_again && !self.loading {
                    effects.extend(self.reload());
                }
                effects
            }
            DiffDone::Loaded { .. } => Vec::new(),
            DiffDone::Current { load, hash } if self.load.is(load) => {
                self.current = Some(*hash);
                self.loading = false;
                if self.reload_again {
                    return self.reload();
                }
                Vec::new()
            }
            DiffDone::Current { .. } => Vec::new(),
            DiffDone::Changed { cwd } if *cwd == self.cwd => {
                if self.loading {
                    self.reload_again = true;
                    Vec::new()
                } else {
                    self.reload()
                }
            }
            DiffDone::Changed { .. } => Vec::new(),
            // The viewer has recorded the answer in the review's file; a
            // save takes it in.
            DiffDone::Posted { key, .. } | DiffDone::Delivered { key, .. }
                if *key == self.review.key =>
            {
                self.save()
            }
            DiffDone::Posted { .. } | DiffDone::Delivered { .. } => Vec::new(),
            DiffDone::FoundPr { asked, result } => self.found(asked, result),
            DiffDone::Unwatched { reason } => {
                vec![Effect::Say(format!(
                    "Not watching for changes ({reason}); r reloads"
                ))]
            }
        }
    }

    fn draw(&self, frame: &mut Frame, area: Rect, paint: Paint) {
        let body = if self.outline.shown {
            let width = self.outline.width.min(area.width / 2);
            let [sidebar, body] =
                Split::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(area);
            self.draw_outline(frame, sidebar);
            body
        } else {
            area
        };
        self.size.set((body.width, body.height));
        self.draw_body(frame, body, paint.design.diff_numbers);
        if let Some(selected) = self.overview {
            self.draw_overview(frame, area, selected);
        }
        self.draw_overlay(frame, area);
    }

    fn status(&self, _: Paint) -> Line<'static> {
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
        let checking = self.standing() == Standing::Checking;
        let doing = match (checking, self.contents_loading()) {
            (true, true) => Some("checking for new commits, loading files…"),
            (true, false) => Some("checking for new commits…"),
            (false, true) => Some("loading files…"),
            (false, false) => self.loading.then_some("reloading…"),
        };
        if let Some(doing) = doing {
            left.push_str(&format!(" · {doing}"));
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

    /// The hints, most important first: a narrow key line keeps the
    /// first that fit, then `? keys`.
    fn keys(&self) -> Line<'static> {
        let text = match (&self.overlay, self.select_from.is_some()) {
            (
                Overlay::Input {
                    purpose: Purpose::Ask(_),
                    ..
                },
                _,
            ) => " enter ask · alt+enter new line · ctrl+g post to the PR instead · esc cancel",
            (Overlay::Input { .. }, _) => {
                " enter save · ctrl+enter send to the agent · ctrl+g post to the PR · alt+enter new line · esc cancel"
            }
            (
                Overlay::Confirm {
                    to: To::Finding { .. },
                    ..
                },
                _,
            ) => " n back",
            (Overlay::Confirm { .. }, _) => " y post · n back",
            (Overlay::Files { .. }, _) => " type to filter · ↑↓ move · enter open · esc close",
            (Overlay::Comments { .. }, _) => {
                " enter jump · a send to the agent · g post to GitHub · e edit · d delete · y copy · esc close"
            }
            (Overlay::Outline { .. }, _) => " type to filter · ↑↓ move · enter jump · esc close",
            (Overlay::Help, _) => " any key closes",
            (Overlay::Verdict, _) => {
                " a approve · n approve with notes · c request changes · esc keep reviewing"
            }
            (Overlay::None, _) if self.overview.is_some() => {
                " j/k move · enter open · c note · M note on the change · w viewed · x delete note · S send review · m comments · tab back"
            }
            (Overlay::None, _) if self.outline.shown && self.outline.focused => {
                " j/k move · enter jump · < > resize · esc back to the diff · t close"
            }
            (Overlay::None, true) => " selecting · @ ask · c comment · y copy · esc clear",
            (Overlay::None, false) => {
                " j/k move · ]/[ file · c comment · @ ask · q quit · f files · h/l fold · i inline · o other side · t outline · w viewed · ? keys"
            }
        };
        Line::from(text).fg(Color::DarkGray)
    }
}

mod overview;
mod send;

#[cfg(test)]
mod ask_tests;
#[cfg(test)]
mod keys_tests;
#[cfg(test)]
mod overview_tests;
#[cfg(test)]
mod send_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fmt::Write as _;

    pub(super) fn key(screen: &mut DiffScreen, c: char) {
        screen.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }

    pub(super) fn shown(screen: &DiffScreen, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                screen.draw(
                    f,
                    f.area(),
                    crate::view::app::Paint::at(jiff::Timestamp::now()),
                )
            })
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
        let loaded = super::super::load(&spec, dir.path()).unwrap();
        let (mut screen, _) = DiffScreen::new(
            spec,
            dir.path().to_owned(),
            dir.path().join("state"),
            Mode::Split,
            Theme::default(),
        );
        screen.done(&Done::Diff(DiffDone::Loaded {
            load: screen.load.handle(),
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

    /// `src/lib.rs` with an impl whose long method changes near its end,
    /// uncommitted, opened in a screen.
    pub(super) fn rust_screen() -> (super::super::source::tests::TempRepo, DiffScreen) {
        let mut text = String::from(
            "use std::fmt;\n\nstruct Tints {\n    removed: u8,\n}\n\nimpl Tints {\n    fn new() -> Tints {\n",
        );
        for i in 0..30 {
            writeln!(text, "        let v{i} = {i};").unwrap();
        }
        text.push_str("        let retries = 3;\n        Tints { removed: 0 }\n    }\n}\n");
        let changed = text.replace("retries = 3", "retries = 5");
        repo_screen(&text, &changed, Mode::Split)
    }

    /// `src/lib.rs` committed as `old` and changed to `new`, opened in a
    /// screen.
    pub(super) fn repo_screen(
        old: &str,
        new: &str,
        mode: Mode,
    ) -> (super::super::source::tests::TempRepo, DiffScreen) {
        let repo = super::super::source::tests::TempRepo::new();
        repo.write("src/lib.rs", old);
        repo.commit("init");
        repo.write("src/lib.rs", new);
        let spec = Spec {
            source: Source::Uncommitted,
            paths: Vec::new(),
        };
        let loaded = super::super::load(&spec, &repo.path()).unwrap();
        let (mut screen, _) = DiffScreen::new(
            spec,
            repo.path(),
            repo.path().join("state"),
            mode,
            Theme::default(),
        );
        screen.done(&Done::Diff(DiffDone::Loaded {
            load: screen.load.handle(),
            result: Ok(Arc::new(loaded)),
        }));
        (repo, screen)
    }

    pub(super) fn press(screen: &mut DiffScreen, code: KeyCode) -> Vec<Effect> {
        screen.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn cursor_line(screen: &DiffScreen) -> Option<u32> {
        match screen.layout.rows.get(screen.cursor) {
            Some(Row::Code(code)) => code.new.as_ref().map(|c| c.no),
            _ => None,
        }
    }

    fn comment_target(screen: &DiffScreen) -> Option<&Target> {
        match &screen.overlay {
            Overlay::Input {
                purpose: Purpose::Comment(spot),
                ..
            } => Some(&spot.target),
            _ => None,
        }
    }

    #[test]
    fn folding_away_a_selection_clears_it_so_c_notes_the_file() {
        let (_repo, mut screen) = rust_screen();
        for c in "Gvhc".chars() {
            key(&mut screen, c);
        }
        assert_eq!(
            comment_target(&screen),
            Some(&Target::File {
                file: "src/lib.rs".into()
            })
        );
    }

    #[test]
    fn a_selection_keeps_its_lines_when_rows_move_under_it() {
        let (_repo, mut screen) = rust_screen();
        let row = screen
            .layout
            .rows
            .iter()
            .position(|r| matches!(r, Row::Code(c) if c.new.as_ref().is_some_and(|n| n.no == 36)))
            .unwrap();
        screen.cursor = row;
        for c in "Vji".chars() {
            key(&mut screen, c);
        }
        // Opening the run folded above the selection pushes its rows down.
        screen.cursor = 1;
        press(&mut screen, KeyCode::Enter);
        screen.cursor = screen.find(&Anchor::Line {
            path: "src/lib.rs".into(),
            side: Side::New,
            no: 37,
        });
        key(&mut screen, 'c');
        assert_eq!(
            comment_target(&screen),
            Some(&Target::Line {
                file: "src/lib.rs".into(),
                start: LineNo {
                    side: Side::New,
                    no: 36
                },
                end: LineNo {
                    side: Side::New,
                    no: 37
                },
            })
        );
    }

    #[test]
    fn a_save_shows_the_comments_another_viewer_of_the_diff_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.diff");
        let patch =
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n a\n-b\n+B\n";
        std::fs::write(&file, patch).unwrap();
        let open = || {
            let spec = Spec {
                source: Source::Patch(file.clone()),
                paths: Vec::new(),
            };
            let loaded = super::super::load(&spec, dir.path()).unwrap();
            let (mut screen, _) = DiffScreen::new(
                spec,
                dir.path().to_owned(),
                dir.path().join("state"),
                Mode::Split,
                Theme::default(),
            );
            screen.done(&Done::Diff(DiffDone::Loaded {
                load: screen.load.handle(),
                result: Ok(Arc::new(loaded)),
            }));
            screen
        };
        let comment = |screen: &mut DiffScreen, keys: &str| {
            keys.chars().for_each(|c| key(screen, c));
            press(screen, KeyCode::Enter);
        };
        let (mut a, mut b) = (open(), open());
        comment(&mut a, "jcfrom a");
        comment(&mut b, "jjcfrom b");
        let lines = shown(&b, 80, 8).join("\n");
        assert!(
            lines.contains("from a") && lines.contains("from b"),
            "{lines}"
        );
    }

    #[test]
    fn a_fold_is_labelled_with_the_function_the_code_below_it_sits_in() {
        let (_repo, screen) = rust_screen();
        let top = shown(&screen, 100, 12);
        let fold = top.iter().find(|l| l.contains("unmodified lines")).unwrap();
        assert!(
            fold.ends_with("· fn new() -> Tints"),
            "git would say impl Tints: {top:#?}"
        );
    }

    #[test]
    fn the_headers_of_the_scopes_scrolled_into_stay_pinned_at_the_top() {
        let (_repo, mut screen) = rust_screen();
        press(&mut screen, KeyCode::Char('j'));
        press(&mut screen, KeyCode::Enter);
        for _ in 0..25 {
            press(&mut screen, KeyCode::Char('j'));
        }
        let lines = shown(&screen, 100, 12);
        assert!(
            lines[0].trim_start().starts_with("7 impl Tints {"),
            "{lines:#?}"
        );
        assert!(
            lines[1]
                .trim_start()
                .starts_with("8     fn new() -> Tints {"),
            "{lines:#?}"
        );
        assert!(!lines[2].contains("impl Tints"), "{lines:#?}");
    }

    #[test]
    fn the_outline_lists_the_files_scopes_and_enter_jumps_into_a_fold() {
        let (_repo, mut screen) = rust_screen();
        press(&mut screen, KeyCode::Char('t'));
        let lines = shown(&screen, 100, 12);
        assert!(lines[1].contains("◆ struct Tints"), "{lines:#?}");
        assert!(lines[2].contains("◆ impl Tints"), "{lines:#?}");
        assert!(lines[3].contains("  ƒ fn new() -> Tints"), "{lines:#?}");
        press(&mut screen, KeyCode::Char('g'));
        press(&mut screen, KeyCode::Enter);
        assert_eq!(cursor_line(&screen), Some(3));
        assert!(!screen.outline.focused && screen.outline.shown);

        press(&mut screen, KeyCode::Char('T'));
        for c in "new".chars() {
            press(&mut screen, KeyCode::Char(c));
        }
        press(&mut screen, KeyCode::Enter);
        assert_eq!(cursor_line(&screen), Some(8));
    }

    /// Three lines go from `fn a`, so `fn b`'s lines sit three lower on
    /// the old side, where its first line then changes; inline, with the
    /// lines from that removed one to the unchanged one after the added
    /// one selected.
    pub(super) fn cross_side_selection() -> (super::super::source::tests::TempRepo, DiffScreen) {
        let tail = "fn c() {\n    let w = 0;\n}\n";
        let old = format!(
            "fn a() {{\n    let x = 1;\n    let y = 2;\n    let z = 3;\n}}\n\nfn b() {{\n    let old = 1;\n    let keep = 2;\n}}\n{tail}"
        );
        let new =
            format!("fn a() {{\n}}\n\nfn b() {{\n    let new = 1;\n    let keep = 2;\n}}\n{tail}");
        let (repo, mut screen) = repo_screen(&old, &new, Mode::Inline);
        screen.cursor = screen
            .layout
            .rows
            .iter()
            .position(|r| matches!(r, Row::Code(c) if c.old.as_ref().is_some_and(|o| o.text.contains("let old"))))
            .unwrap();
        for c in "Vjj".chars() {
            key(&mut screen, c);
        }
        (repo, screen)
    }

    /// PR o/r#7 at `head`: `a.rs` (30 lines) changes line 15 and `b.rs`
    /// (20 lines) changes line 10, with both sides' blobs on GitHub.
    pub(super) fn pr_forge(head: &str) -> crate::forge::fake::Fake {
        let numbered = |prefix: &str, n: u32| -> String {
            (1..=n).map(|i| format!("{prefix} {i}\n")).collect()
        };
        let a_old = numbered("line", 30);
        let a_new = a_old.replace("line 15\n", "LINE 15\n");
        let b_old = numbered("b", 20);
        let b_new = b_old.replace("b 10\n", "B 10\n");
        let patch = "diff --git a/a.rs b/a.rs\nindex aaaa001..aaaa002 100644\n--- a/a.rs\n+++ b/a.rs\n\
            @@ -12,7 +12,7 @@\n line 12\n line 13\n line 14\n-line 15\n+LINE 15\n line 16\n line 17\n line 18\n\
            diff --git a/b.rs b/b.rs\nindex bbbb001..bbbb002 100644\n--- a/b.rs\n+++ b/b.rs\n\
            @@ -7,7 +7,7 @@\n b 7\n b 8\n b 9\n-b 10\n+B 10\n b 11\n b 12\n b 13\n";
        crate::forge::fake::Fake {
            patch: Some(super::super::pr::tests::pr_patch(patch, head)),
            blobs: [
                ("aaaa001", a_old),
                ("aaaa002", a_new),
                ("bbbb001", b_old),
                ("bbbb002", b_new),
            ]
            .map(|(id, text)| (id.to_owned(), text))
            .into(),
            ..Default::default()
        }
    }

    pub(super) fn pr_item() -> crate::forge::ItemRef {
        crate::forge::ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        }
    }

    /// A PR diff screen and its load's stages at `head`: the patch alone,
    /// then with contents.
    pub(super) fn pr_screen(dir: &std::path::Path, head: &str) -> (DiffScreen, Vec<Arc<Loaded>>) {
        let stages = super::super::pr::tests::staged(&pr_item(), &pr_forge(head), dir)
            .into_iter()
            .map(Arc::new)
            .collect();
        let spec = Spec {
            source: Source::Pr(pr_item()),
            paths: Vec::new(),
        };
        let (screen, _) = DiffScreen::new(
            spec,
            dir.to_owned(),
            dir.join("state"),
            Mode::Inline,
            Theme::default(),
        );
        (screen, stages)
    }

    pub(super) fn deliver(screen: &mut DiffScreen, loaded: &Arc<Loaded>) -> Vec<Effect> {
        screen.done(&Done::Diff(DiffDone::Loaded {
            load: screen.load.handle(),
            result: Ok(loaded.clone()),
        }))
    }

    /// Delivers `loaded`, then that it's GitHub's current diff, as a load
    /// whose head read after the diff agreed sends them.
    pub(super) fn deliver_current(screen: &mut DiffScreen, loaded: &Arc<Loaded>) -> Vec<Effect> {
        let mut effects = deliver(screen, loaded);
        effects.extend(screen.done(&Done::Diff(DiffDone::Current {
            load: screen.load.handle(),
            hash: loaded.patch.hash,
        })));
        effects
    }

    /// The review key and comment id of the post among `effects`.
    fn post_of(effects: &[Effect]) -> Option<(String, CommentId)> {
        effects.iter().find_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::Post { key, id, .. })) => Some((key.clone(), *id)),
            _ => None,
        })
    }

    /// The answer to the post `(key, id)` as the viewer hands it on:
    /// recorded in the review's file under `dir`, then given to each of
    /// `screens`.
    fn answer_post(
        dir: &std::path::Path,
        (key, id): (String, CommentId),
        url: &str,
        screens: &mut [&mut DiffScreen],
    ) -> Vec<Effect> {
        let result = Ok(url.to_owned());
        let mut effects = super::super::post::record(&dir.join("state"), &key, id, &result);
        let posted = Done::Diff(DiffDone::Posted { key, id, result });
        for screen in screens {
            effects.extend(screen.done(&posted));
        }
        effects
    }

    fn row_of(lines: &[String], text: &str) -> Option<usize> {
        lines.iter().position(|line| line.contains(text))
    }

    fn said(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Say(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pr_diff_paints_from_its_patch_and_says_its_files_are_loading() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[0]);
        let shown = shown(&screen, 80, 30);
        assert!(row_of(&shown, "LINE 15").is_some(), "{shown:#?}");
        assert!(
            row_of(&shown, "⋯ 11 unmodified lines").is_some(),
            "{shown:#?}"
        );
        assert_eq!(
            row_of(&shown, "⋯ 12 unmodified lines"),
            None,
            "no trailing run yet"
        );
        let status = screen
            .status(crate::view::app::Paint::at(jiff::Timestamp::now()))
            .to_string();
        assert!(status.contains("loading files…"), "{status}");

        deliver(&mut screen, &stages[1]);
        let shown = super::tests::shown(&screen, 80, 30);
        assert!(
            row_of(&shown, "⋯ 12 unmodified lines").is_some(),
            "{shown:#?}"
        );
        let status = screen
            .status(crate::view::app::Paint::at(jiff::Timestamp::now()))
            .to_string();
        assert!(!status.contains("loading"), "{status}");
    }

    #[test]
    fn blobs_landing_keep_the_cursor_scroll_selection_and_comment_box() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[0]);
        key(&mut screen, ']');
        while cursor_line(&screen) != Some(10) {
            key(&mut screen, 'j');
        }
        key(&mut screen, 'v');
        key(&mut screen, 'k');
        key(&mut screen, 'c');
        let target = comment_target(&screen).cloned();
        assert!(
            matches!(&target, Some(Target::Line { file, .. }) if file == "b.rs"),
            "{target:?}"
        );
        for c in "hi".chars() {
            key(&mut screen, c);
        }
        let before = shown(&screen, 80, 16);

        deliver(&mut screen, &stages[1]);
        let after = shown(&screen, 80, 16);
        assert!(row_of(&before, "b 9").is_some(), "{before:#?}");
        assert_eq!(
            row_of(&after, "b 9"),
            row_of(&before, "b 9"),
            "{before:#?}\n{after:#?}"
        );
        assert_eq!(row_of(&before, "⋯ 12 unmodified lines"), None);
        assert!(
            row_of(&after, "⋯ 12 unmodified lines").is_some(),
            "a row came in above: {after:#?}"
        );
        assert_eq!(comment_target(&screen), target.as_ref());
        press(&mut screen, KeyCode::Enter);
        let saved = Review::load(&dir.path().join("state"), "pr o/r#7 abc").unwrap();
        assert_eq!(saved.comments.len(), 1);
        assert_eq!(Some(&saved.comments[0].target), target.as_ref());
        assert_eq!(saved.comments[0].body, "hi");
    }

    #[test]
    fn a_fold_opened_while_blobs_load_opens_when_they_land() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[0]);
        key(&mut screen, 'g');
        while !matches!(
            screen.layout.rows.get(screen.cursor),
            Some(Row::Fold { .. })
        ) {
            key(&mut screen, 'j');
        }
        let shown_now = shown(&screen, 80, 30);
        assert!(
            row_of(&shown_now, "loading the full files…").is_some(),
            "{shown_now:#?}"
        );
        let effects = press(&mut screen, KeyCode::Enter);
        assert_eq!(
            said(&effects),
            ["The full files are still loading; these lines show once they arrive"]
        );
        deliver(&mut screen, &stages[1]);
        let shown = shown(&screen, 80, 30);
        assert_eq!(row_of(&shown, "⋯ 11 unmodified lines"), None, "{shown:#?}");
        let first = shown
            .iter()
            .position(|line| line.ends_with("line 1"))
            .expect("line 1 shows");
        assert!(row_of(&shown, "line 11").is_some_and(|at| at > first));
        assert_eq!(cursor_line(&screen), Some(1), "on the run's first line");
    }

    #[test]
    fn a_new_head_waits_for_the_comment_box_then_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
        deliver(&mut screen, &stages[1]);
        let newer =
            super::super::pr::tests::staged(&pr_item(), &pr_forge("bbbbbbb222"), dir.path());
        key(&mut screen, 'c');
        for c in "note".chars() {
            key(&mut screen, c);
        }
        assert!(deliver(&mut screen, &Arc::new(newer[0].clone())).is_empty());
        assert_eq!(screen.review.key, "pr o/r#7 aaaaaaa111");
        let effects = press(&mut screen, KeyCode::Enter);
        let old = Review::load(&dir.path().join("state"), "pr o/r#7 aaaaaaa111").unwrap();
        assert_eq!(
            old.comments[0].body, "note",
            "saved in the review it was written in"
        );
        assert_eq!(screen.review.key, "pr o/r#7 bbbbbbb222");
        assert!(
            said(&effects).contains(
                &"o/r#7 has new commits; showing them (head bbbbbbb was aaaaaaa); \
                  your 1 comment stays with head aaaaaaa: hl comments lists it"
                    .to_owned()
            ),
            "{:?}",
            said(&effects)
        );
    }

    #[test]
    fn a_new_head_held_for_a_box_is_said_when_a_palette_ask_closes_it_and_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
        deliver(&mut screen, &stages[1]);
        let newer =
            super::super::pr::tests::staged(&pr_item(), &pr_forge("bbbbbbb222"), dir.path());
        let (to_the_file_header, note_box) = ('g', 'c');
        key(&mut screen, to_the_file_header);
        key(&mut screen, note_box);
        assert!(deliver(&mut screen, &Arc::new(newer[0].clone())).is_empty());
        let (effects, answer) = screen.ask(None);
        assert_eq!(answer, Err("Move to a line to ask about it".to_owned()));
        assert_eq!(screen.review.key, "pr o/r#7 bbbbbbb222");
        assert!(
            said(&effects)
                .iter()
                .any(|s| s.starts_with("o/r#7 has new commits; showing them")),
            "{:?}",
            said(&effects)
        );
    }

    #[test]
    fn a_new_head_waits_for_a_post_asked_from_the_m_list() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
        deliver_current(&mut screen, &stages[1]);
        key(&mut screen, 'c');
        key(&mut screen, 'x');
        press(&mut screen, KeyCode::Enter);
        key(&mut screen, 'm');
        key(&mut screen, 'p');
        assert!(matches!(screen.overlay, Overlay::Confirm { .. }));
        let newer =
            super::super::pr::tests::staged(&pr_item(), &pr_forge("bbbbbbb222"), dir.path());
        assert!(deliver(&mut screen, &Arc::new(newer[0].clone())).is_empty());
        assert_eq!(screen.review.key, "pr o/r#7 aaaaaaa111", "held");
        let effects = screen.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(
            post_of(&effects).map(|(key, _)| key),
            Some("pr o/r#7 aaaaaaa111".to_owned()),
            "{effects:?}"
        );
        assert_eq!(screen.review.key, "pr o/r#7 bbbbbbb222", "then shown");
    }

    #[test]
    fn a_post_that_lands_after_the_head_moved_is_kept_with_its_review() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
        deliver_current(&mut screen, &stages[1]);
        key(&mut screen, 'c');
        key(&mut screen, 'x');
        screen.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let effects = screen.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        let posted = post_of(&effects).expect("a post");
        let newer =
            super::super::pr::tests::staged(&pr_item(), &pr_forge("bbbbbbb222"), dir.path());
        deliver(&mut screen, &Arc::new(newer[1].clone()));
        assert_eq!(screen.review.key, "pr o/r#7 bbbbbbb222");
        let url = "https://github.com/o/r/pull/7#discussion_r1".to_owned();
        let effects = answer_post(dir.path(), posted, &url, &mut [&mut screen]);
        assert!(
            said(&effects)[0].starts_with("Posted the comment"),
            "{effects:?}"
        );
        let old = Review::load(&dir.path().join("state"), "pr o/r#7 aaaaaaa111").unwrap();
        assert_eq!(old.comments[0].posted(), Some(url.as_str()));
    }

    fn pr_eight() -> crate::forge::ItemRef {
        crate::forge::ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 8,
        }
    }

    /// A diff screen for PR `item`, nothing delivered yet, and the effects
    /// it asked for.
    fn opened(dir: &std::path::Path, item: crate::forge::ItemRef) -> (DiffScreen, Vec<Effect>) {
        let spec = Spec {
            source: Source::Pr(item),
            paths: Vec::new(),
        };
        DiffScreen::new(
            spec,
            dir.to_owned(),
            dir.join("state"),
            Mode::Inline,
            Theme::default(),
        )
    }

    /// Every stage `forge` sends for `item`, errors included.
    fn all_stages(
        dir: &std::path::Path,
        item: &crate::forge::ItemRef,
        forge: &crate::forge::fake::Fake,
    ) -> Vec<super::super::Stage> {
        let mut sent = Vec::new();
        super::super::pr::load(
            item,
            forge,
            &super::super::cache::Cache::new(dir),
            &super::super::pr::Reuse::Fresh,
            &mut |stage| sent.push(stage),
            &|| true,
        );
        sent
    }

    /// A load's stage, as the viewer hands it to the screen that asked.
    fn deliver_stage(screen: &mut DiffScreen, stage: super::super::Stage) -> Vec<Effect> {
        use super::super::Stage;
        let load = screen.load.handle();
        screen.done(&Done::Diff(match stage {
            Stage::Shown(loaded) => DiffDone::Loaded {
                load,
                result: Ok(Arc::from(loaded)),
            },
            Stage::Current(hash) => DiffDone::Current { load, hash },
            Stage::Failed(err) => DiffDone::Loaded {
                load,
                result: Err(err),
            },
        }))
    }

    fn deliver_result(screen: &mut DiffScreen, result: Result<Loaded, String>) -> Vec<Effect> {
        screen.done(&Done::Diff(DiffDone::Loaded {
            load: screen.load.handle(),
            result: result.map(Arc::new),
        }))
    }

    fn status_of(screen: &DiffScreen) -> String {
        screen
            .status(crate::view::app::Paint::at(jiff::Timestamp::now()))
            .to_string()
    }

    pub(super) fn to_fold(screen: &mut DiffScreen) {
        key(screen, 'g');
        while !matches!(
            screen.layout.rows.get(screen.cursor),
            Some(Row::Fold { .. })
        ) {
            key(screen, 'j');
        }
    }

    #[test]
    fn a_closed_pr_diffs_late_stages_never_reach_the_next_pr_diff() {
        use super::super::answer;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        // PR 7's diff paints its patch and is closed while its files load.
        let (mut seven, asked_seven) = opened(dir.path(), pr_item());
        let late = super::super::pr::tests::staged(&pr_item(), &pr_forge("7777777"), dir.path());
        seven.done(&answer(&asked_seven, Ok(late[0].clone())));
        drop(seven);
        // PR 8's diff opens, and a comment is being written on it.
        let (mut eight, asked_eight) = opened(dir.path(), pr_eight());
        let stages = super::super::pr::tests::staged(&pr_eight(), &pr_forge("8888888"), dir.path());
        eight.done(&answer(&asked_eight, Ok(stages[1].clone())));
        eight.done(&super::super::current(&asked_eight, &stages[1]));
        key(&mut eight, 'c');
        key(&mut eight, 'x');
        // PR 7's late stage reaches it: the viewer hands every answer to
        // every screen.
        assert!(
            eight
                .done(&answer(&asked_seven, Ok(late[1].clone())))
                .is_empty()
        );
        press(&mut eight, KeyCode::Enter);
        assert!(
            status_of(&eight).contains("PR o/r#8"),
            "{}",
            status_of(&eight)
        );
        let saved = Review::load(&state, "pr o/r#8 8888888").unwrap();
        assert_eq!(saved.comments[0].body, "x", "saved to PR 8");
        assert!(
            Review::load(&state, "pr o/r#7 7777777")
                .unwrap()
                .comments
                .is_empty()
        );
        let posted = ['m', 'p', 'y']
            .iter()
            .flat_map(|c| press(&mut eight, KeyCode::Char(*c)))
            .find_map(|e| match e {
                Effect::Fetch(Job::Diff(DiffJob::Post {
                    to: super::super::post::PostTo::Pr { item, anchor },
                    ..
                })) => Some((item, anchor)),
                _ => None,
            })
            .expect("a post");
        assert_eq!(posted.0, pr_eight(), "posted to PR 8");
        assert!(
            matches!(&posted.1, crate::forge::Anchor::File { commit, .. } if commit == "8888888"),
            "at PR 8's head: {:?}",
            posted.1
        );
    }

    #[test]
    fn a_closed_screens_load_stops_before_asking_github() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let dir = tempfile::tempdir().unwrap();
        let (screen, effects) = opened(dir.path(), pr_item());
        let job = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Fetch(Job::Diff(job @ DiffJob::Load { .. })) => Some(job),
                _ => None,
            })
            .expect("a load");
        drop(screen);
        let forge = Arc::new(pr_forge("abc"));
        let (tx, rx) = channel();
        super::super::start(job, forge.clone(), dir.path().join("cache"), move |done| {
            tx.send(done).is_ok()
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).err(),
            Some(RecvTimeoutError::Disconnected),
            "no answer"
        );
        assert!(forge.calls.lock().unwrap().is_empty(), "no call made");
    }

    #[test]
    fn a_reload_that_fails_before_the_files_land_doesnt_say_they_are_loading() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[0]);
        assert!(status_of(&screen).contains("loading files…"));
        press(&mut screen, KeyCode::Char('r'));
        deliver_result(&mut screen, Err("offline".into()));
        let status = status_of(&screen);
        assert!(!status.contains("loading"), "{status}");
        assert!(status.contains("offline"), "{status}");
        to_fold(&mut screen);
        let shown = shown(&screen, 80, 30);
        assert!(
            row_of(&shown, "not loaded, so they can't be shown").is_some(),
            "{shown:#?}"
        );
    }

    #[test]
    fn files_that_failed_to_load_say_so_and_come_back_with_r() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, _) = pr_screen(dir.path(), "abc");
        let mut offline = pr_forge("abc");
        offline.blobs_fail = true;
        // Caches of their own, so the blobs aren't on disk.
        for stage in all_stages(&dir.path().join("offline"), &pr_item(), &offline) {
            deliver_stage(&mut screen, stage);
        }
        let status = status_of(&screen);
        assert!(status.contains("couldn't load the files"), "{status}");
        assert!(status.contains("r tries again"), "{status}");
        assert_eq!(
            row_of(&shown(&screen, 80, 30), "⋯ 12 unmodified lines"),
            None
        );

        press(&mut screen, KeyCode::Char('r'));
        for stage in all_stages(&dir.path().join("online"), &pr_item(), &pr_forge("abc")) {
            deliver_stage(&mut screen, stage);
        }
        let status = status_of(&screen);
        assert!(!status.contains("couldn't"), "{status}");
        let shown = shown(&screen, 80, 30);
        assert!(
            row_of(&shown, "⋯ 12 unmodified lines").is_some(),
            "the contents are back: {shown:#?}"
        );
    }

    #[test]
    fn a_new_base_branch_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[1]);
        let mut retargeted = pr_forge("abc");
        let patch = retargeted.patch.as_mut().unwrap();
        patch.head.base = "release".into();
        patch.diff = patch.diff.replace("+B 10", "+B ten");
        let newer = super::super::pr::tests::staged(&pr_item(), &retargeted, dir.path());
        let effects = deliver(&mut screen, &Arc::new(newer[0].clone()));
        assert_eq!(
            said(&effects),
            ["o/r#7 now merges into release (was main), so its diff is against that"]
        );
    }

    #[test]
    fn a_posts_answer_shows_in_every_open_diff_of_its_review_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let (mut first, stages) = pr_screen(dir.path(), "7777777");
        deliver_current(&mut first, &stages[1]);
        let (mut second, _) = pr_screen(dir.path(), "7777777");
        deliver(&mut second, &stages[1]);
        let (mut other, asked) = opened(dir.path(), pr_eight());
        let eight = super::super::pr::tests::staged(&pr_eight(), &pr_forge("8888888"), dir.path());
        other.done(&super::super::answer(&asked, Ok(eight[1].clone())));
        key(&mut first, 'c');
        key(&mut first, 'x');
        first.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
        let effects = first.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        let posted = post_of(&effects).expect("a post");
        // The second screen opened before the comment was saved.
        assert_eq!(second.review.comments.len(), 0);
        let url = "https://github.com/o/r/pull/7#discussion_r1";
        let effects = answer_post(
            dir.path(),
            posted,
            url,
            &mut [&mut other, &mut first, &mut second],
        );
        assert_eq!(said(&effects).len(), 1, "said once: {effects:?}");
        for screen in [&mut first, &mut second] {
            key(screen, 'm');
            let effects = screen.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
            assert!(
                matches!(effects.as_slice(), [Effect::Say(s)] if s.starts_with("Already posted")),
                "{effects:?}"
            );
            assert!(
                shown(screen, 100, 30)
                    .iter()
                    .any(|l| l.contains("● a.rs  x  posted")),
                "{:?}",
                shown(screen, 100, 30)
            );
        }
        assert!(other.review.comments.is_empty());
    }

    /// What `m` then `p` does with the first saved comment.
    fn post_first(screen: &mut DiffScreen) -> Vec<Effect> {
        let mut effects = press(screen, KeyCode::Char('m'));
        effects.extend(press(screen, KeyCode::Char('p')));
        if matches!(screen.overlay, Overlay::Confirm { .. }) {
            effects.extend(press(screen, KeyCode::Char('y')));
        }
        press(screen, KeyCode::Esc);
        effects
    }

    #[test]
    fn a_pr_diff_says_it_is_being_checked_and_posts_once_it_is_current() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[0]);
        let status = status_of(&screen);
        assert!(
            status.contains("checking for new commits, loading files…"),
            "{status}"
        );
        deliver(&mut screen, &stages[1]);
        let status = status_of(&screen);
        assert!(status.contains(" · checking for new commits…"), "{status}");
        key(&mut screen, 'c');
        key(&mut screen, 'x');
        press(&mut screen, KeyCode::Enter);
        let early = post_first(&mut screen);
        assert_eq!(post_of(&early), None, "not while it's checked");
        assert_eq!(
            said(&early),
            [
                "Not posted yet: still checking that this is o/r#7's current diff; \
              posting works once that's done"
            ]
        );
        deliver_current(&mut screen, &stages[1]);
        let status = status_of(&screen);
        assert!(!status.contains("checking"), "{status}");
        assert!(
            post_of(&post_first(&mut screen)).is_some(),
            "posted once current"
        );
    }

    #[test]
    fn a_pr_diff_whose_load_ended_before_it_was_checked_wont_post() {
        let dir = tempfile::tempdir().unwrap();
        let (mut screen, stages) = pr_screen(dir.path(), "abc");
        deliver(&mut screen, &stages[1]);
        let failed = "couldn't check o/r#7 for new commits: offline";
        deliver_result(&mut screen, Err(failed.into()));
        let status = status_of(&screen);
        assert!(status.contains(failed), "{status}");
        assert!(!status.contains("checking for"), "{status}");
        key(&mut screen, 'c');
        key(&mut screen, 'x');
        press(&mut screen, KeyCode::Enter);
        let effects = post_first(&mut screen);
        assert_eq!(post_of(&effects), None);
        assert!(
            matches!(effects.as_slice(), [Effect::Warn(w)]
                if w == "Not posted: this may not be o/r#7's current diff; r reloads it, then post again"),
            "{effects:?}"
        );
    }
}

//! A job opened from the Checks tab, as GitHub's checks page shows one: its
//! steps as rows, the failed one (or the running one, while it runs) open
//! to its own share of the log, its `##[group]` sections folded, and the
//! view at the step's last error.

use super::draw::{INDENT, dim, duration, outcome_mark, outcome_word};
use crate::forge::joblog::{Item, LineKind, LogLine, StepLog};
use crate::forge::{CheckGroup, CheckJob, ForgeError, JobAnswer, JobLog, JobRun, Outcome, Step};
use crate::view::line::{spread, truncate};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use unicode_width::UnicodeWidthChar;

/// A row that opens and closes: a step, by its number, or a group in an
/// open step, by its place among the step's items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fold {
    Step(u32),
    Group(u32, usize),
}

impl Fold {
    fn step(self) -> u32 {
        match self {
            Fold::Step(n) | Fold::Group(n, _) => n,
        }
    }
}

/// Where an error line is: its step, its item, and its line in a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ErrorAt {
    step: u32,
    item: usize,
    line: Option<usize>,
}

#[derive(Debug)]
enum LogState {
    /// Not a GitHub Actions job: there's no log to fetch.
    Outside,
    /// Still running or queued: GitHub has its log only once it's done.
    Waiting,
    Loading,
    /// Each step's share, in the order of the job's steps.
    Ready(Vec<StepLog>),
    Failed(ForgeError),
}

/// What the next draw scrolls to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Follow {
    Stay,
    /// The picked row, into view.
    Pick,
    /// An error line: near the bottom with what led to it above, when the
    /// job opens; a third of the way down when `n` goes to it.
    Error(ErrorAt, bool),
}

/// The rows of the open steps, laid out for one width. Fold rows are drawn
/// fresh each frame, as the cursor and running times change; the rest is
/// kept until the width, the folds or the job change.
struct Laid {
    key: (usize, BTreeSet<Fold>, u64, bool),
    rows: Vec<Row>,
}

enum Row {
    Text(Line<'static>),
    /// The first row of an error line.
    Error(ErrorAt, Line<'static>),
    Fold(Fold),
}

pub struct JobView {
    pub group: String,
    pub run: Option<u64>,
    number: Option<u64>,
    attempt: Option<u32>,
    /// The job as the checks list has it: its name, state and link.
    pub job: CheckJob,
    /// The job as its own answer has it, with its steps; `None` until the
    /// first answer.
    steps: Option<JobRun>,
    /// Why the steps couldn't be loaded, while none are.
    steps_error: Option<ForgeError>,
    /// The tag of the last answer, which the next ask sends.
    etag: Option<String>,
    /// An ask for the steps is on its way.
    steps_asked: bool,
    /// How many times the steps of a job the checks have finished were
    /// asked for again without the person asking, as they came stale or
    /// failed.
    steps_retried: u32,
    log: LogState,
    /// The log as it came, dealt to the steps again when they change.
    raw: Option<JobLog>,
    /// The view went to the log's last error once.
    settled: bool,
    open: BTreeSet<Fold>,
    pick: Fold,
    /// The error `n` and `N` count from.
    error: Option<ErrorAt>,
    /// How many times a log that failed to load was asked for again
    /// without the person asking.
    retried: u32,
    /// Bumped when the job or its log changes, so the layout is redone.
    generation: u64,
    scroll: Cell<usize>,
    follow: Cell<Follow>,
    laid: RefCell<Option<Laid>>,
}

/// The step a job with no steps from GitHub shows its whole log under.
const WHOLE_LOG: u32 = 0;

/// How many times a log that failed to load is asked for again by itself:
/// GitHub may not have it just after the job finishes, but one that isn't
/// there at all stays a failure.
const LOG_RETRIES: u32 = 3;

/// How many times the steps of a job the checks have finished are asked
/// for again by themselves while they don't say so: an answer read just
/// before the job ended, or a REST that lags, catches up; a job whose
/// steps can't be read (a fork's, or a token without Actions access)
/// stops.
const STEPS_RETRIES: u32 = 3;

impl JobView {
    /// The job's name and state paint at once from the checks; its steps
    /// once its own answer comes ([`JobView::wants_steps`]), and its log
    /// once it's done ([`JobView::wants_log`]).
    pub fn new(group: &CheckGroup, job: CheckJob) -> JobView {
        let log = if group.run.is_none() || job.id.is_none() {
            LogState::Outside
        } else if job.outcome.finished() {
            LogState::Loading
        } else {
            LogState::Waiting
        };
        let mut view = JobView {
            group: group.name.clone(),
            run: group.run,
            number: group.number,
            attempt: group.attempt,
            job,
            steps: None,
            steps_error: None,
            etag: None,
            steps_asked: false,
            steps_retried: 0,
            log,
            raw: None,
            settled: false,
            open: BTreeSet::new(),
            pick: Fold::Step(WHOLE_LOG),
            error: None,
            retried: 0,
            generation: 0,
            scroll: Cell::new(0),
            follow: Cell::new(Follow::Pick),
            laid: RefCell::new(None),
        };
        if matches!(view.log, LogState::Outside) {
            view.open_failed_or_running();
        }
        view
    }

    /// The job's id and the tag to ask with, when its steps are to be
    /// asked for: not yet known, or the job isn't done, and no ask is on
    /// its way. `force` asks though one is, which may have hung.
    pub fn wants_steps(&mut self, force: bool) -> Option<(u64, Option<String>)> {
        let id = self.job.id?;
        let wanted = !matches!(self.log, LogState::Outside)
            && self.steps.as_ref().is_none_or(|r| !r.outcome.finished())
            && (force || !self.steps_asked);
        if !wanted {
            return None;
        }
        self.steps_asked = true;
        Some((id, self.etag.clone()))
    }

    /// The poll's ask for its steps, while the checks have the job
    /// running. A finished job's are asked for as it opens or ends, and
    /// again by themselves ([`JobView::retry_steps_by_itself`]).
    pub fn poll_steps(&mut self) -> Option<(u64, Option<String>)> {
        if self.job.outcome.finished() {
            return None;
        }
        self.wants_steps(false)
    }

    /// The checks have the job done but its own answer doesn't, or didn't
    /// come: it was read just before the job ended, GitHub's REST lags its
    /// GraphQL, or it failed.
    fn steps_behind(&self) -> bool {
        !matches!(self.log, LogState::Outside)
            && self.job.outcome.finished()
            && !self.steps.as_ref().is_some_and(|r| r.outcome.finished())
    }

    /// Whether steps that are behind will be asked for again by
    /// themselves.
    fn steps_retries_left(&self) -> bool {
        self.steps_behind() && !self.steps_asked && self.steps_retried < STEPS_RETRIES
    }

    /// Asks again by itself for steps that are behind, a few times.
    pub fn retry_steps_by_itself(&mut self) -> Option<(u64, Option<String>)> {
        if !self.steps_retries_left() {
            return None;
        }
        self.steps_retried += 1;
        self.wants_steps(false)
    }

    /// The job's id, when its log is still to be fetched.
    pub fn wants_log(&self) -> Option<u64> {
        matches!(self.log, LogState::Loading)
            .then_some(self.job.id)
            .flatten()
    }

    /// Asks again for a log that failed to load.
    pub fn retry(&mut self) -> Option<u64> {
        if matches!(self.log, LogState::Failed(_)) {
            self.log = LogState::Loading;
            self.generation += 1;
        }
        self.wants_log()
    }

    /// Whether a log that failed to load will be asked for again by
    /// itself.
    fn log_retries_left(&self) -> bool {
        matches!(self.log, LogState::Failed(_)) && self.retried < LOG_RETRIES
    }

    /// Whether its log or its steps will be asked for again by themselves.
    pub fn retries_left(&self) -> bool {
        self.log_retries_left() || self.steps_retries_left()
    }

    /// Asks again by itself for a log that failed to load, a few times.
    pub fn retry_by_itself(&mut self) -> Option<u64> {
        if !self.log_retries_left() {
            return None;
        }
        self.retried += 1;
        self.retry()
    }

    /// The job's own answer, unless the checks list has heard it finish
    /// since: a job that finished stays finished.
    fn fresher(&self) -> Option<&JobRun> {
        self.steps
            .as_ref()
            .filter(|r| r.outcome.finished() || !self.job.outcome.finished())
    }

    /// The job's state, from whichever of its own answer and the checks
    /// list is the fresher.
    pub fn outcome(&self) -> Outcome {
        self.fresher().map_or(self.job.outcome, |r| r.outcome)
    }

    fn times(&self) -> (Option<jiff::Timestamp>, Option<jiff::Timestamp>) {
        match self.fresher() {
            Some(run) => (run.started, run.finished),
            None => (self.job.started, self.job.finished),
        }
    }

    /// Whether the job is still running or queued, so it has no log yet.
    pub fn running(&self) -> bool {
        matches!(self.log, LogState::Waiting)
    }

    /// What the poll compares to tell whether anything changed: the job's
    /// state and its steps'.
    pub fn fingerprint(&self, hasher: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        self.outcome().hash(hasher);
        for step in self.steps.iter().flat_map(|r| &r.steps) {
            (step.number, step.outcome, step.started, step.finished).hash(hasher);
        }
    }

    /// GitHub's steps, or one standing for the whole log when it gave
    /// none or they couldn't be loaded; none while they load.
    fn steps(&self) -> Cow<'_, [Step]> {
        if let Some(run) = &self.steps
            && !run.steps.is_empty()
        {
            return Cow::Borrowed(&run.steps);
        }
        let known = self.steps.is_some()
            || self.steps_error.is_some()
            || matches!(self.log, LogState::Outside);
        if !known {
            return Cow::Owned(Vec::new());
        }
        let (started, finished) = self.times();
        Cow::Owned(vec![Step {
            number: WHOLE_LOG,
            name: "Log".to_owned(),
            outcome: self.outcome(),
            started,
            finished,
        }])
    }

    /// Opens the failed steps (or the cancelled ones), else the running
    /// one, and picks the first of them, else the first step.
    fn open_failed_or_running(&mut self) {
        let steps = self.steps();
        let with = |o: Outcome| -> Vec<u32> {
            steps
                .iter()
                .filter(|s| s.outcome == o)
                .map(|s| s.number)
                .collect()
        };
        let mut opened = with(Outcome::Failed);
        if opened.is_empty() {
            opened = with(Outcome::Cancelled);
        }
        if opened.is_empty() {
            opened = with(Outcome::Running).into_iter().take(1).collect();
        }
        let first = opened.first().or(steps.first().map(|s| &s.number)).copied();
        if let Some(first) = first {
            self.pick = Fold::Step(first);
            self.follow.set(Follow::Pick);
        }
        self.open.extend(opened.into_iter().map(Fold::Step));
    }

    /// The job as the latest checks have it. Once it finishes, its log is
    /// fetched: the job's id when that's now, once.
    pub fn update(&mut self, job: CheckJob) -> Option<u64> {
        if job == self.job {
            return None;
        }
        self.job = job;
        self.generation += 1;
        self.finish()
    }

    /// Its steps as the job's own answer has them, or why they couldn't
    /// be loaded; the job's id when its log is to be fetched now, once.
    /// Steps still behind the checks once they've been asked for again a
    /// few times give way to the whole log under one row, with why.
    pub fn steps_came(&mut self, result: &Result<JobAnswer, ForgeError>) -> Option<u64> {
        self.steps_asked = false;
        let fetch = match result {
            Ok(JobAnswer::Unchanged) => None,
            Ok(JobAnswer::Changed { run, etag }) => self.take_steps(run, etag),
            Err(err) => {
                if self.steps.is_none() {
                    let first = self.steps_error.is_none();
                    self.steps_error = Some(err.clone());
                    self.generation += 1;
                    if first {
                        self.first_steps();
                    }
                }
                None
            }
        };
        if self.steps.is_some() && self.steps_behind() && !self.steps_retries_left() {
            self.steps_error = Some(match result {
                Err(err) => err.clone(),
                Ok(_) => {
                    ForgeError::Failed("GitHub's answer for the job still has it running".into())
                }
            });
            self.steps = None;
            self.etag = None;
            self.generation += 1;
            self.first_steps();
        }
        fetch
    }

    /// A running step that moved on opens the next, and the cursor follows
    /// it if it was on the last; once the steps say the job finished its
    /// failed steps open, and its log is fetched: the job's id when that's
    /// now, once. Folds the person opened stay open.
    fn take_steps(&mut self, run: &JobRun, etag: &Option<String>) -> Option<u64> {
        self.etag = etag.clone();
        // Steps that replace the stand-in "Log" row of a failed ask place
        // the view again, at the failed step's last error.
        let stood_in = self.steps.is_none() && self.steps_error.is_some();
        self.steps_error = None;
        let first = self.steps.is_none();
        if stood_in && run.outcome.finished() {
            self.settled = false;
        }
        let was_running = self.steps.as_ref().and_then(|r| running_step(&r.steps));
        let was_finished = self.steps.as_ref().is_some_and(|r| r.outcome.finished());
        if self.steps.as_ref() == Some(run) {
            return None;
        }
        self.steps = Some(run.clone());
        self.generation += 1;
        if first {
            self.first_steps();
        } else if run.outcome.finished() && !was_finished {
            self.open_failed_or_running();
        } else if let Some(now) = running_step(&run.steps)
            && Some(now) != was_running
        {
            self.open.insert(Fold::Step(now));
            if was_running.is_some_and(|n| self.pick == Fold::Step(n)) {
                self.pick = Fold::Step(now);
                self.follow.set(Follow::Pick);
            }
        }
        let fetch = self.finish();
        self.deal();
        fetch
    }

    /// The first steps, or the knowledge there are none: the cursor and
    /// the open steps are placed, and a log already here is dealt out.
    fn first_steps(&mut self) {
        self.open_failed_or_running();
        self.deal();
    }

    /// The job finished while its log waited: its failed steps open, and
    /// the job's id says to fetch its log.
    fn finish(&mut self) -> Option<u64> {
        if !matches!(self.log, LogState::Waiting) || !self.outcome().finished() {
            return None;
        }
        self.log = LogState::Loading;
        self.open_failed_or_running();
        self.wants_log()
    }

    /// The log arrived: it's dealt out to the steps once they're known.
    pub fn arrive(&mut self, result: &Result<JobLog, ForgeError>) {
        self.generation += 1;
        match result {
            Ok(log) => {
                self.raw = Some(log.clone());
                self.deal();
            }
            Err(err) => self.log = LogState::Failed(err.clone()),
        }
    }

    /// Deals the log out to the steps, once both are here. The first time
    /// against the steps as the job ended (steps read while it ran split
    /// it for now), each failed step that's open opens the group with its
    /// last error, and the view goes to the first one's last error.
    fn deal(&mut self) {
        let Some(log) = &self.raw else {
            return;
        };
        let steps = self.steps().into_owned();
        if steps.is_empty() {
            return;
        }
        let split = log.split(&steps);
        self.generation += 1;
        let ended = self.steps.as_ref().is_none_or(|r| r.outcome.finished());
        if self.settled || !ended {
            self.log = LogState::Ready(split);
            return;
        }
        self.settled = true;
        let mut first = None;
        for (step, part) in steps.iter().zip(&split) {
            let opened = self.open.contains(&Fold::Step(step.number));
            if !opened || !matches!(step.outcome, Outcome::Failed | Outcome::Cancelled) {
                continue;
            }
            let last = errors_in(step.number, part).last().copied();
            if let Some(at) = last {
                if at.line.is_some() {
                    self.open.insert(Fold::Group(at.step, at.item));
                }
                first = first.or(Some(at));
            }
        }
        self.log = LogState::Ready(split);
        if let Some(at) = first {
            self.error = Some(at);
            self.follow.set(Follow::Error(at, true));
        }
    }

    /// The rows the cursor goes between, top to bottom.
    fn folds(&self) -> Vec<Fold> {
        let mut folds = Vec::new();
        for (index, step) in self.steps().iter().enumerate() {
            let fold = Fold::Step(step.number);
            folds.push(fold);
            if !self.open.contains(&fold) {
                continue;
            }
            if let LogState::Ready(split) = &self.log
                && let Some(part) = split.get(index)
            {
                for (at, item) in part.items.iter().enumerate() {
                    if let Item::Group { .. } = item {
                        folds.push(Fold::Group(step.number, at));
                    }
                }
            }
        }
        folds
    }

    pub fn move_pick(&mut self, step: isize) {
        let folds = self.folds();
        let at = folds.iter().position(|&f| f == self.pick).unwrap_or(0) as isize;
        let to = (at + step).clamp(0, folds.len().saturating_sub(1) as isize) as usize;
        if let Some(&fold) = folds.get(to) {
            self.pick = fold;
        }
        self.follow.set(Follow::Pick);
    }

    /// Opens the picked row, or closes it.
    pub fn toggle(&mut self) {
        if !self.open.remove(&self.pick) {
            self.open.insert(self.pick);
        }
        self.follow.set(Follow::Pick);
    }

    /// Goes to the next error line (`forward`) or the one before, opening
    /// its step and group; `None` when the log has no errors.
    pub fn jump(&mut self, forward: bool) -> Option<&'static str> {
        let all = self.errors();
        if all.is_empty() {
            return Some("No errors in this job's log");
        }
        let at = self.error.and_then(|e| all.iter().position(|&a| a == e));
        let (to, note) = match (at, forward) {
            (None, true) => (0, None),
            (None, false) => (all.len() - 1, None),
            (Some(at), true) if at + 1 < all.len() => (at + 1, None),
            (Some(_), true) => (0, Some("Back at the first error")),
            (Some(0), false) => (all.len() - 1, Some("Back at the last error")),
            (Some(at), false) => (at - 1, None),
        };
        let error = all[to];
        self.open.insert(Fold::Step(error.step));
        self.pick = Fold::Step(error.step);
        if error.line.is_some() {
            let group = Fold::Group(error.step, error.item);
            self.open.insert(group);
            self.pick = group;
        }
        self.error = Some(error);
        self.follow.set(Follow::Error(error, false));
        note
    }

    fn errors(&self) -> Vec<ErrorAt> {
        let LogState::Ready(split) = &self.log else {
            return Vec::new();
        };
        self.steps()
            .iter()
            .zip(split)
            .flat_map(|(step, part)| errors_in(step.number, part))
            .collect()
    }

    /// The picked step's name and log text, for `y`; else why there's
    /// none.
    pub fn copy(&self) -> Result<(String, String), String> {
        let number = self.pick.step();
        let steps = self.steps();
        let Some(index) = steps.iter().position(|s| s.number == number) else {
            return Err("No step picked".to_owned());
        };
        let name = steps[index].name.clone();
        match &self.log {
            LogState::Ready(split) => match split.get(index).map(StepLog::text) {
                Some(text) if !text.is_empty() => Ok((name, text)),
                _ => Err(format!("{name} has no log to copy")),
            },
            LogState::Outside => Err("This check has no log here; o opens it".to_owned()),
            LogState::Waiting => Err("The log comes once the job finishes".to_owned()),
            LogState::Loading => Err("Still loading the log…".to_owned()),
            LogState::Failed(err) => Err(format!("Couldn't load the log: {err}")),
        }
    }

    pub fn scroll_by(&self, delta: isize) {
        self.follow.set(Follow::Stay);
        self.scroll
            .set(self.scroll.get().saturating_add_signed(delta));
    }

    pub fn scroll_to(&self, top: usize) {
        self.follow.set(Follow::Stay);
        self.scroll.set(top);
    }

    /// `note` says why the steps aren't being refreshed, when they aren't.
    pub fn draw(&self, frame: &mut Frame, area: Rect, now: jiff::Timestamp, note: Option<&str>) {
        let width = usize::from(area.width);
        let head = self.head(now, note);
        let [top, body] =
            Layout::vertical([Constraint::Length(head.len() as u16), Constraint::Fill(1)])
                .areas(area);
        frame.render_widget(Paragraph::new(head), top);
        let height = usize::from(body.height).max(1);
        self.lay_out(width, note.is_some());
        let laid = self.laid.borrow();
        let Some(laid) = laid.as_ref() else {
            return;
        };
        let row_of = |want: &dyn Fn(&Row) -> bool| laid.rows.iter().position(want);
        let fold_row = |fold: Fold| row_of(&|r| matches!(r, Row::Fold(f) if *f == fold));
        let mut top_row = self.scroll.get();
        match self.follow.replace(Follow::Stay) {
            Follow::Stay => {}
            Follow::Pick => {
                if let Some(row) = fold_row(self.pick) {
                    if row < top_row + 1 {
                        top_row = row.saturating_sub(1);
                    } else if row + 2 > top_row + height {
                        top_row = (row + 2).saturating_sub(height);
                    }
                }
            }
            Follow::Error(at, low) => {
                if let Some(row) = row_of(&|r| matches!(r, Row::Error(e, _) if *e == at)) {
                    top_row = match low {
                        // The step's row on top, unless that leaves the
                        // error and two lines after it below the screen.
                        true => fold_row(Fold::Step(at.step))
                            .map_or(row, |step| step.saturating_sub(1))
                            .max((row + 3).saturating_sub(height)),
                        false => row.saturating_sub(height / 3),
                    };
                }
            }
        }
        let top_row = top_row.min(laid.rows.len().saturating_sub(height));
        self.scroll.set(top_row);
        let mut shown: Vec<Line> = laid.rows[top_row..]
            .iter()
            .take(height)
            .map(|row| match row {
                Row::Text(line) | Row::Error(_, line) => line.clone(),
                Row::Fold(fold) => self.fold_line(*fold, width, now),
            })
            .collect();
        // A step scrolled into keeps its row on top, as GitHub's does; a
        // step's own row on top is already that.
        let inside = laid.rows[..(top_row + 1).min(laid.rows.len())]
            .iter()
            .rev()
            .find_map(|row| match row {
                Row::Fold(fold @ Fold::Step(_)) => Some(*fold),
                _ => None,
            });
        if let (Some(fold), Some(first)) = (inside, shown.first_mut())
            && self.open.contains(&fold)
        {
            *first = self.fold_line(fold, width, now);
        }
        frame.render_widget(Paragraph::new(shown), body);
    }

    /// The check's name, then its state, how long it took and its run,
    /// then why it isn't refreshed, if it isn't.
    fn head(&self, now: jiff::Timestamp, note: Option<&str>) -> Vec<Line<'static>> {
        let mut state = vec![
            outcome_mark(self.outcome()),
            Span::raw(" "),
            Span::raw(state_words(self.outcome(), {
                let (started, finished) = self.times();
                took(started, finished, self.outcome(), now)
            })),
        ];
        match (self.number, self.attempt) {
            (Some(n), Some(a)) if a > 1 => state.push(dim(format!(" · run #{n}, attempt {a}"))),
            (Some(n), _) => state.push(dim(format!(" · run #{n}"))),
            _ => {}
        }
        if matches!(self.log, LogState::Outside) {
            state.push(dim(" · not a GitHub Actions job"));
        }
        let mut second = vec![Span::raw(INDENT)];
        second.extend(state);
        let mut lines = vec![
            Line::from(vec![
                Span::raw(INDENT),
                dim(format!("{} · ", self.group)),
                Span::raw(self.job.name.clone()).bold(),
            ]),
            Line::from(second),
        ];
        if let Some(note) = note {
            lines.push(Line::from(vec![Span::raw(INDENT), dim(note.to_owned())]));
        }
        lines.push(Line::default());
        lines
    }

    /// A step's or group's row, with the cursor if it's picked.
    fn fold_line(&self, fold: Fold, width: usize, now: jiff::Timestamp) -> Line<'static> {
        let picked = fold == self.pick;
        let open = self.open.contains(&fold);
        let cursor = match picked {
            true => Span::raw(" ▌ ").fg(Color::Cyan),
            false => Span::raw("   "),
        };
        let arrow = dim(if open { "▾ " } else { "▸ " });
        let steps = self.steps();
        match fold {
            Fold::Step(number) => {
                let Some(step) = steps.iter().find(|s| s.number == number) else {
                    return Line::default();
                };
                let quiet = matches!(step.outcome, Outcome::Skipped | Outcome::Queued);
                let name = match (picked, quiet) {
                    (true, _) => Span::raw(step.name.clone()).bold(),
                    (false, true) => dim(step.name.clone()),
                    (false, false) => Span::raw(step.name.clone()),
                };
                let time = match step.outcome {
                    Outcome::Skipped => String::new(),
                    o => duration(took(step.started, step.finished, o, now)),
                };
                spread(
                    vec![
                        cursor,
                        arrow,
                        outcome_mark(step.outcome),
                        Span::raw("  "),
                        name,
                    ],
                    vec![dim(time), Span::raw(" ")],
                    width,
                )
            }
            Fold::Group(number, at) => {
                let index = steps.iter().position(|s| s.number == number);
                let LogState::Ready(split) = &self.log else {
                    return Line::default();
                };
                let Some((title, count, line)) = index
                    .and_then(|i| split.get(i))
                    .and_then(|part| group_at(part, at))
                else {
                    return Line::default();
                };
                let digits = digits(index.and_then(|i| split.get(i)));
                let count = match (open, count) {
                    (false, 1) => " · 1 line".to_owned(),
                    (false, n) if n > 1 => format!(" · {n} lines"),
                    _ => String::new(),
                };
                let room = width.saturating_sub(3 + 2 + digits + 2 + 2 + count.len() + 1);
                let title = truncate(&title, room.max(10));
                let mut spans = vec![cursor, dim(format!("  {line:>digits$}  ")), arrow];
                spans.push(match picked {
                    true => Span::raw(title).bold(),
                    false => Span::raw(title),
                });
                spans.push(dim(count));
                Line::from(spans)
            }
        }
    }

    /// Lays the rows out for `width`, unless they already are. `quiet`
    /// when the steps aren't being refreshed, as the head then says.
    fn lay_out(&self, width: usize, quiet: bool) {
        let key = (width, self.open.clone(), self.generation, quiet);
        if self.laid.borrow().as_ref().is_some_and(|l| l.key == key) {
            return;
        }
        let mut rows = Vec::new();
        let steps = self.steps();
        let note = |rows: &mut Vec<Row>, text: &str| {
            for part in wrap(text, width.saturating_sub(10).max(10)) {
                rows.push(Row::Text(Line::from(vec![
                    Span::raw(INDENT),
                    dim(format!("     {part}")),
                ])));
            }
        };
        if let LogState::Outside = self.log {
            note(
                &mut rows,
                "This check isn't a GitHub Actions job, so its log isn't here. o opens its page.",
            );
        }
        if let Some(err) = &self.steps_error {
            note(
                &mut rows,
                &format!(
                    "Couldn't load the steps: {err}. R tries again; o opens the job on GitHub."
                ),
            );
        }
        if steps.is_empty() {
            note(&mut rows, "Loading the steps…");
        }
        for (index, step) in steps.iter().enumerate() {
            let fold = Fold::Step(step.number);
            rows.push(Row::Fold(fold));
            if !self.open.contains(&fold) || matches!(self.log, LogState::Outside) {
                continue;
            }
            match (&self.log, step.outcome) {
                (_, Outcome::Skipped) => note(&mut rows, "Skipped, so it has no log."),
                (_, Outcome::Queued) => note(&mut rows, "Waiting for the steps before it."),
                (LogState::Waiting, Outcome::Running) => note(
                    &mut rows,
                    "Running. Its log shows once the job finishes; o follows it live on GitHub.",
                ),
                (LogState::Waiting, _) => note(&mut rows, "The log shows once the job finishes."),
                (LogState::Loading, _) => note(&mut rows, "Loading the log…"),
                (LogState::Failed(err), _) => note(
                    &mut rows,
                    &format!("Couldn't load the log: {err}. R tries again; o opens it on GitHub."),
                ),
                (LogState::Ready(split), _) => match split.get(index) {
                    Some(part) => self.step_rows(step.number, part, width, &mut rows),
                    None => note(&mut rows, "No output."),
                },
                (LogState::Outside, _) => {}
            }
            rows.push(Row::Text(Line::default()));
        }
        if self.running() && !quiet {
            rows.push(Row::Text(Line::default()));
            rows.push(Row::Text(Line::from(vec![
                Span::raw(INDENT),
                dim("Still running: its steps refresh every 10 s, less often while nothing changes."),
            ])));
        }
        *self.laid.borrow_mut() = Some(Laid { key, rows });
    }

    /// An open step's lines, numbered as GitHub numbers them, its groups
    /// as rows that open.
    fn step_rows(&self, number: u32, part: &StepLog, width: usize, rows: &mut Vec<Row>) {
        if part.cut {
            rows.push(Row::Text(Line::from(vec![
                Span::raw(INDENT),
                dim("     … its earlier lines weren't kept · o opens the full log"),
            ])));
        }
        if part.items.is_empty() {
            if !part.cut {
                rows.push(Row::Text(Line::from(vec![
                    Span::raw(INDENT),
                    dim("     No output."),
                ])));
            }
            return;
        }
        let digits = digits(Some(part));
        let mut n = 0;
        for (at, item) in part.items.iter().enumerate() {
            n += 1;
            match item {
                Item::Line(line) => {
                    let tag = ErrorAt {
                        step: number,
                        item: at,
                        line: None,
                    };
                    log_rows(line, n, digits, 0, width, tag, rows);
                }
                Item::Group { lines, .. } => {
                    let fold = Fold::Group(number, at);
                    rows.push(Row::Fold(fold));
                    let open = self.open.contains(&fold);
                    for (i, line) in lines.iter().enumerate() {
                        n += 1;
                        if open {
                            let tag = ErrorAt {
                                step: number,
                                item: at,
                                line: Some(i),
                            };
                            log_rows(line, n, digits, 2, width, tag, rows);
                        }
                    }
                }
            }
        }
    }
}

fn running_step(steps: &[Step]) -> Option<u32> {
    steps
        .iter()
        .find(|s| s.outcome == Outcome::Running)
        .map(|s| s.number)
}

/// How long it ran: to its end, or to now while it runs.
pub fn took(
    started: Option<jiff::Timestamp>,
    finished: Option<jiff::Timestamp>,
    outcome: Outcome,
    now: jiff::Timestamp,
) -> Option<jiff::SignedDuration> {
    let end = match (finished, outcome) {
        (Some(end), _) => end,
        (None, Outcome::Running) => now,
        (None, _) => return None,
    };
    Some(end.duration_since(started?))
}

fn state_words(outcome: Outcome, took: Option<jiff::SignedDuration>) -> String {
    let word = outcome_word(outcome);
    let mut word = word[..1].to_uppercase() + &word[1..];
    let how = match outcome {
        Outcome::Passed => " in ",
        Outcome::Failed | Outcome::Cancelled => " after ",
        Outcome::Running => " for ",
        _ => return word,
    };
    if let Some(took) = took {
        word.push_str(how);
        word.push_str(&duration(Some(took)));
    }
    word
}

fn errors_in(step: u32, part: &StepLog) -> Vec<ErrorAt> {
    let mut out = Vec::new();
    for (item, it) in part.items.iter().enumerate() {
        match it {
            Item::Line(line) if line.kind == LineKind::Error => out.push(ErrorAt {
                step,
                item,
                line: None,
            }),
            Item::Line(_) => {}
            Item::Group { lines, .. } => out.extend(
                lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.kind == LineKind::Error)
                    .map(|(i, _)| ErrorAt {
                        step,
                        item,
                        line: Some(i),
                    }),
            ),
        }
    }
    out
}

/// A group's title, how many lines it holds, and its line number.
fn group_at(part: &StepLog, at: usize) -> Option<(String, usize, usize)> {
    let mut n = 0;
    for (i, item) in part.items.iter().enumerate() {
        n += 1;
        match item {
            Item::Group { title, lines } if i == at => {
                return Some((title.clone(), lines.len(), n));
            }
            Item::Group { lines, .. } => n += lines.len(),
            Item::Line(_) => {}
        }
    }
    None
}

/// Digits in a step's last line number.
fn digits(part: Option<&StepLog>) -> usize {
    let lines: usize = part.map_or(0, |p| {
        p.items
            .iter()
            .map(|i| match i {
                Item::Line(_) => 1,
                Item::Group { lines, .. } => 1 + lines.len(),
            })
            .sum()
    });
    lines.max(1).to_string().len()
}

/// One log line as rows: its number, then its text wrapped under itself.
fn log_rows(
    line: &LogLine,
    n: usize,
    digits: usize,
    indent: usize,
    width: usize,
    tag: ErrorAt,
    rows: &mut Vec<Row>,
) {
    let (label, style) = match line.kind {
        LineKind::Error => ("Error: ", Style::new().fg(Color::Red)),
        LineKind::Warning => ("Warning: ", Style::new().fg(Color::Yellow)),
        LineKind::Notice => ("Notice: ", Style::new()),
        LineKind::Debug | LineKind::Command => ("", Style::new().fg(Color::DarkGray)),
        _ => ("", Style::new()),
    };
    let gutter = INDENT.len() + 2 + digits + 2 + indent;
    let room = width.saturating_sub(gutter + 1).max(10);
    let text = format!("{label}{}", line.text);
    let kind = line.kind;
    for (row, part) in wrap(&text, room).into_iter().enumerate() {
        let lead = match row {
            0 => dim(format!("{INDENT}  {n:>digits$}  {}", " ".repeat(indent))),
            _ => Span::raw(" ".repeat(gutter)),
        };
        let mut spans = vec![lead];
        match part
            .strip_prefix(label)
            .filter(|_| row == 0 && !label.is_empty())
        {
            Some(rest) => {
                spans.push(Span::styled(label, style.add_modifier(Modifier::BOLD)));
                spans.push(Span::styled(rest.to_owned(), style));
            }
            None => spans.push(Span::styled(part.to_owned(), style)),
        }
        let line = Line::from(spans);
        rows.push(match (row, kind) {
            (0, LineKind::Error) => Row::Error(tag, line),
            _ => Row::Text(line),
        });
    }
}

/// `text` cut into pieces at most `room` columns wide, after a space when
/// there's one in the second half of the piece, else mid-word.
fn wrap(text: &str, room: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    loop {
        let (mut cut, mut used, mut space) = (rest.len(), 0, None);
        for (i, c) in rest.char_indices() {
            let w = c.width().unwrap_or(0);
            if used + w > room {
                cut = space.filter(|_| rest.len() > i).unwrap_or(i);
                break;
            }
            used += w;
            if c == ' ' && used > room / 2 {
                space = Some(i + 1);
            }
        }
        parts.push(&rest[..cut]);
        rest = &rest[cut..];
        if rest.is_empty() || cut == 0 {
            break;
        }
    }
    parts
}

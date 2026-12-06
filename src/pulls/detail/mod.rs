//! The Detail screen: one PR or issue in tabs (Summary, Timeline, Comments,
//! Checks, Code) and every action on it.

mod draw;
mod job;
mod poll;

use crate::clock::now;
use crate::forge::{
    self, Action, CheckGroup, CheckJob, Ci, CloseReason, DetailKind, EventKind, ForgeError,
    IssueRow, IssueState, ItemRef, MergeMethod, PrRow, PrState, RepoId, ReviewState, Thread,
};
use crate::pulls::cache::PartData;
use crate::pulls::send::PrFacts;
use crate::view::app::{Done, Effect, Job, Paint, Screen, ToAgent};
use crate::view::input::{self, Input};
use job::JobView;
use poll::{Poll, Watch};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::Line;
use std::cell::Cell;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Summary,
    Timeline,
    Comments,
    Checks,
    Code,
}

const PR_TABS: [Tab; 5] = [
    Tab::Summary,
    Tab::Timeline,
    Tab::Comments,
    Tab::Checks,
    Tab::Code,
];
const ISSUE_TABS: [Tab; 3] = [Tab::Summary, Tab::Timeline, Tab::Comments];

impl Tab {
    fn index(self) -> usize {
        PR_TABS.iter().position(|&t| t == self).unwrap_or(0)
    }
}

/// The list row a Detail was opened from, so the header paints before the
/// full item arrives.
#[derive(Debug, Clone)]
pub enum Seed {
    Pr(PrRow),
    Issue(IssueRow),
}

/// One fetched value: kept while a refresh runs, with the last error.
#[derive(Debug)]
struct Load<T> {
    value: Option<T>,
    loading: bool,
    error: Option<ForgeError>,
    /// When `value` was fetched, while it's a saved copy from before this
    /// load; `None` once this load's fetch brought it.
    saved: Option<jiff::Timestamp>,
}

impl<T> Default for Load<T> {
    fn default() -> Load<T> {
        Load {
            value: None,
            loading: false,
            error: None,
            saved: None,
        }
    }
}

impl<T> Load<T> {
    /// Fetched by this load, not loading, and no refresh failed: safe to
    /// act on.
    fn current(&self) -> bool {
        self.value.is_some() && !self.loading && self.saved.is_none()
    }
}

impl<T: Clone> Load<T> {
    fn finish(&mut self, result: &Result<T, ForgeError>) {
        self.loading = false;
        match result {
            Ok(value) => {
                self.value = Some(value.clone());
                self.error = None;
                self.saved = None;
            }
            Err(err) => self.error = Some(err.clone()),
        }
    }

    /// Shows a saved copy while this load's fetch runs.
    fn show_saved(&mut self, value: &T, fetched: jiff::Timestamp) {
        if self.loading {
            self.value = Some(value.clone());
            self.saved = Some(fetched);
        }
    }
}

/// The fetches a page's first screen waits on: the item, which brings a
/// PR's threads in the same call, and its checks unless it's known to be
/// an issue (`pr` is `Some(false)`). Opening a page and reading one ahead
/// ask for the same.
pub fn page_jobs(item: &ItemRef, pr: Option<bool>) -> Vec<Job> {
    let mut jobs = vec![Job::Detail(item.clone())];
    if pr != Some(false) {
        jobs.push(Job::Checks(item.clone()));
    }
    jobs
}

/// The first wait before the checks are asked for again while one runs
/// and the Checks tab shows ([`Poll`] says how it grows), and the wait
/// before a log that failed to load is asked for again.
const POLL: Duration = poll::FIRST;

/// The checks' own wait while a job is open: its steps stay live on the
/// poll's waits, by REST asks whose unchanged answers cost nothing, while
/// the list under it, a GraphQL point an ask, is asked for every 2 min.
/// The same while HemLock is past its hourly spend
/// (`Screen::background`): the poll's longest wait.
const CHECKS_GAP: jiff::SignedDuration = jiff::SignedDuration::from_mins(2);

/// What the keys do right now: browse, or answer a prompt.
#[derive(Debug)]
enum Mode {
    Browse,
    Help,
    Choose { title: String, options: Vec<Choice> },
    Confirm { question: String, action: Action },
    Compose { what: Compose, input: Input },
}

#[derive(Debug, Clone)]
struct Choice {
    key: char,
    label: String,
    then: Box<Mode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Compose {
    Comment,
    /// `head` is the commit loaded when the review began.
    Approve {
        head: String,
    },
    RequestChanges {
        head: String,
    },
    Reply {
        thread: String,
        place: String,
    },
    Quote {
        author: String,
        body: String,
    },
}

impl Clone for Mode {
    fn clone(&self) -> Mode {
        match self {
            Mode::Browse => Mode::Browse,
            Mode::Help => Mode::Help,
            Mode::Choose { title, options } => Mode::Choose {
                title: title.clone(),
                options: options.clone(),
            },
            Mode::Confirm { question, action } => Mode::Confirm {
                question: question.clone(),
                action: action.clone(),
            },
            Mode::Compose { what, input } => Mode::Compose {
                what: what.clone(),
                input: input.clone(),
            },
        }
    }
}

/// A comment on the Comments tab: a review thread, or something said on
/// the conversation.
#[derive(Debug, Clone, Copy)]
enum Entry<'a> {
    Thread(&'a Thread),
    Said {
        author: &'a str,
        at: jiff::Timestamp,
        body: &'a str,
        url: Option<&'a str>,
        review: Option<ReviewState>,
    },
}

pub struct Detail {
    item: ItemRef,
    /// The repo of the folder `hl` runs in, for shorter copied commands.
    here: Option<RepoId>,
    seed: Option<Seed>,
    /// Opened by `hl pr <n>` with nothing under it: going back quits.
    root: bool,
    detail: Load<forge::Detail>,
    threads: Load<Vec<Thread>>,
    checks: Load<Vec<CheckGroup>>,
    tab: Tab,
    scroll: [Cell<usize>; 5],
    /// Lines the content area held when last drawn.
    page: Cell<usize>,
    /// The picked comment on the Comments tab.
    pick: Option<usize>,
    /// Scroll the picked comment into view at the next draw.
    follow: Cell<bool>,
    /// The picked job on the Checks tab, in display order.
    job: usize,
    /// The picked line on the Code tab: 0 is the whole change, then each
    /// file.
    code: usize,
    /// The job opened from the Checks tab.
    log: Option<JobView>,
    /// When the checks and the open job's steps are asked for again.
    poll: Poll,
    /// When the checks were last asked for, for [`CHECKS_GAP`].
    checks_asked: jiff::Timestamp,
    /// HemLock is past its hourly spend: the checks keep [`CHECKS_GAP`].
    capped: bool,
    /// When the open job's log, which failed to load, or its steps, which
    /// came behind the checks, are asked for again; not inside a rate
    /// limit's pause.
    retry_at: Option<jiff::Timestamp>,
    mode: Mode,
    /// An action under way; one at a time.
    busy: Option<Action>,
    /// The bodies as drawn, so a redraw doesn't parse them again.
    markdown: crate::view::markdown::Cache,
}

impl Detail {
    pub fn new(
        item: ItemRef,
        seed: Option<Seed>,
        here: Option<RepoId>,
        root: bool,
    ) -> (Detail, Vec<Effect>) {
        let mut detail = Detail {
            item,
            here,
            seed,
            root,
            detail: Load::default(),
            threads: Load::default(),
            checks: Load::default(),
            tab: Tab::Summary,
            scroll: Default::default(),
            page: Cell::new(20),
            pick: None,
            follow: Cell::new(false),
            job: 0,
            code: 0,
            log: None,
            poll: Poll::new(now()),
            checks_asked: now(),
            capped: false,
            retry_at: None,
            mode: Mode::Browse,
            busy: None,
            markdown: Default::default(),
        };
        let effects = detail.load();
        (detail, effects)
    }

    /// Asks for the item as it is now, after an action or on `R`: a fetch
    /// already running, which may have started before the action or hung,
    /// is left behind rather than joined.
    fn refresh(&mut self) -> Vec<Effect> {
        let mut effects = vec![Effect::Renew(self.item.clone())];
        effects.extend(self.load());
        if let Some((job, etag)) = self.log.as_mut().and_then(|v| v.wants_steps(true)) {
            effects.push(self.fetch_steps(job, etag));
        }
        let now = now();
        self.poll.reset(now);
        effects.extend(self.arm(now));
        effects
    }

    /// Fetches the item, and its threads and checks unless it's known to be
    /// an issue. The item's call brings the threads, and the checks' call
    /// runs beside it, so Summary paints when the item arrives; a saved
    /// copy of each paints before that.
    fn load(&mut self) -> Vec<Effect> {
        let pr = self.is_pr();
        let jobs = page_jobs(&self.item, pr);
        for job in &jobs {
            match job {
                Job::Detail(_) => {
                    self.detail.loading = true;
                    if pr != Some(false) {
                        self.threads.loading = true;
                    }
                }
                Job::Checks(_) => {
                    self.checks.loading = true;
                    self.checks_asked = now();
                }
                _ => {}
            }
        }
        let mut effects: Vec<Effect> = jobs.into_iter().map(Effect::Fetch).collect();
        if let Some(id) = self.log.as_mut().and_then(JobView::retry) {
            effects.push(self.fetch_log(id));
        }
        effects
    }

    fn is_pr(&self) -> Option<bool> {
        match (&self.detail.value, &self.seed) {
            (Some(d), _) => Some(matches!(d.kind, DetailKind::Pr(_))),
            (None, Some(Seed::Pr(_))) => Some(true),
            (None, Some(Seed::Issue(_))) => Some(false),
            (None, None) => None,
        }
    }

    /// An issue has no threads or checks tab.
    fn drop_pr_parts_of_an_issue(&mut self) {
        let issue = matches!(
            &self.detail.value,
            Some(d) if matches!(d.kind, DetailKind::Issue(_))
        );
        if issue {
            self.threads = Load::default();
            self.checks = Load::default();
            if !self.tabs().contains(&self.tab) {
                self.tab = Tab::Summary;
            }
        }
    }

    fn pr(&self) -> Option<&forge::PrDetail> {
        match &self.detail.value.as_ref()?.kind {
            DetailKind::Pr(pr) => Some(pr),
            DetailKind::Issue(_) => None,
        }
    }

    fn tabs(&self) -> &'static [Tab] {
        match self.is_pr() {
            Some(false) => &ISSUE_TABS,
            _ => &PR_TABS,
        }
    }

    fn url(&self) -> String {
        match (&self.detail.value, &self.seed) {
            (Some(d), _) => d.url.clone(),
            (None, Some(Seed::Pr(row))) => row.url.clone(),
            (None, Some(Seed::Issue(row))) => row.url.clone(),
            (None, None) => format!(
                "https://github.com/{}/issues/{}",
                self.item.repo, self.item.number
            ),
        }
    }

    /// `#7` in its own repo, `owner/repo#7` elsewhere.
    fn number(&self) -> String {
        if self.here.as_ref() == Some(&self.item.repo) {
            format!("#{}", self.item.number)
        } else {
            self.item.to_string()
        }
    }

    fn entries(&self) -> Vec<Entry<'_>> {
        let threads = self.threads.value.as_deref().unwrap_or_default();
        let open = threads.iter().filter(|t| !t.resolved).map(Entry::Thread);
        let resolved = threads.iter().filter(|t| t.resolved).map(Entry::Thread);
        let said = self
            .detail
            .value
            .iter()
            .flat_map(|d| &d.timeline)
            .filter_map(|e| match &e.kind {
                EventKind::Comment { body, url } => Some(Entry::Said {
                    author: &e.actor,
                    at: e.at,
                    body,
                    url: Some(url),
                    review: None,
                }),
                EventKind::Review { state, body } if !body.trim().is_empty() => Some(Entry::Said {
                    author: &e.actor,
                    at: e.at,
                    body,
                    url: None,
                    review: Some(*state),
                }),
                _ => None,
            });
        open.chain(said).chain(resolved).collect()
    }

    fn jobs(&self) -> Vec<(&CheckGroup, &CheckJob)> {
        self.checks
            .value
            .iter()
            .flatten()
            .flat_map(|g| g.jobs.iter().map(move |j| (g, j)))
            .collect()
    }

    fn scroll(&self) -> &Cell<usize> {
        &self.scroll[self.tab.index()]
    }

    fn scroll_by(&self, delta: isize) {
        match (&self.log, self.tab) {
            (Some(view), Tab::Checks) => view.scroll_by(delta),
            _ => {
                let cell = self.scroll();
                cell.set(cell.get().saturating_add_signed(delta));
            }
        }
    }

    fn scroll_to(&self, top: usize) {
        match (&self.log, self.tab) {
            (Some(view), Tab::Checks) => view.scroll_to(top),
            _ => self.scroll().set(top),
        }
    }

    /// The picked check, so the cursor stays on it when the list is
    /// reordered: its workflow, its id and its name.
    fn picked_check(&self) -> Option<(String, Option<u64>, String)> {
        let jobs = self.jobs();
        let (group, job) = jobs.get(self.job)?;
        Some((group.name.clone(), job.id, job.name.clone()))
    }

    fn pick_check(&mut self, check: Option<(String, Option<u64>, String)>) {
        let jobs = self.jobs();
        let found = check.and_then(|(group, id, name)| {
            jobs.iter().position(|(g, j)| match id {
                Some(_) => j.id == id,
                None => g.name == group && j.name == name,
            })
        });
        self.job = found.unwrap_or(self.job).min(jobs.len().saturating_sub(1));
    }

    /// What's left to watch: the checks', and the open job's, states.
    fn watch(&self) -> Watch {
        let outcomes: Vec<forge::Outcome> = self
            .jobs()
            .iter()
            .map(|(_, j)| j.outcome)
            .chain(self.log.as_ref().map(JobView::outcome))
            .collect();
        if outcomes.contains(&forge::Outcome::Running) {
            Watch::Running
        } else if outcomes.iter().any(|o| !o.finished()) {
            Watch::Waiting
        } else {
            Watch::Nothing
        }
    }

    /// What the tab shows that a poll can change: each check's state and
    /// times, and the open job's steps.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for (_, job) in self.jobs() {
            (job.id, &job.name, job.outcome, job.started, job.finished).hash(&mut hasher);
        }
        if let Some(view) = &self.log {
            view.fingerprint(&mut hasher);
        }
        hasher.finish()
    }

    /// Keeps the books on a poll's answer: a change brings the next ask
    /// soon, and GitHub's rate limit pauses them.
    fn answered(&mut self, before: u64, error: Option<&ForgeError>) {
        let now = now();
        match error {
            Some(ForgeError::RateLimited(_)) => self.poll.limited(now),
            _ => self.poll.answered(now),
        }
        if self.fingerprint() != before && self.watch() != Watch::Nothing {
            self.poll.changed(now);
        }
    }

    /// When the checks are next asked for while a job is open or HemLock
    /// is past its hourly spend, and the poll watches; `None` while they
    /// ride the poll's own waits.
    fn checks_due(&self) -> Option<jiff::Timestamp> {
        let watching = self.tab == Tab::Checks && self.poll.next().is_some();
        ((self.log.is_some() || self.capped) && watching)
            .then(|| self.poll.not_before(self.checks_asked + CHECKS_GAP))
    }

    /// Asks to be woken when the next poll, checks or retry is due.
    fn arm(&self, now: jiff::Timestamp) -> Vec<Effect> {
        let at = [self.poll.next(), self.checks_due(), self.retry_due()]
            .into_iter()
            .flatten()
            .min();
        at.map(|at| {
            let wait = at.duration_since(now).max(jiff::SignedDuration::ZERO);
            Effect::WakeIn(wait.unsigned_abs())
        })
        .into_iter()
        .collect()
    }

    /// When the open job's log or steps are asked for again: once the rate
    /// limit's pause is over.
    fn retry_due(&self) -> Option<jiff::Timestamp> {
        self.retry_at.map(|at| self.poll.not_before(at))
    }

    /// Keeps the books on an answer for the open job: the poll's, and a
    /// log or steps to be asked for again by themselves soon.
    fn job_answered(&mut self, before: u64, error: Option<&ForgeError>) -> Vec<Effect> {
        self.answered(before, error);
        let now = now();
        if self.log.as_ref().is_some_and(JobView::retries_left) {
            let at = now + jiff::SignedDuration::try_from(POLL).unwrap_or_default();
            self.retry_at = Some(self.retry_at.map_or(at, |was| was.min(at)));
        }
        self.arm(now)
    }

    /// Why the checks aren't asked for again, when it's worth saying.
    fn poll_note(&self, now: jiff::Timestamp) -> Option<String> {
        self.poll.note(now)
    }

    fn fetch_log(&self, job: u64) -> Effect {
        Effect::Fetch(Job::Log {
            item: self.item.clone(),
            job,
        })
    }

    fn fetch_steps(&self, job: u64, etag: Option<String>) -> Effect {
        Effect::Fetch(Job::Steps {
            item: self.item.clone(),
            job,
            etag,
        })
    }

    fn switch_tab(&mut self, step: isize) {
        let tabs = self.tabs();
        let at = tabs.iter().position(|&t| t == self.tab).unwrap_or(0) as isize;
        let to = (at + step).rem_euclid(tabs.len() as isize) as usize;
        self.tab = tabs[to];
    }

    fn pick_by(&mut self, step: isize) {
        let count = self.entries().len();
        self.tab = Tab::Comments;
        if count == 0 {
            return;
        }
        let to = match self.pick {
            None if step > 0 => 0,
            None => count - 1,
            Some(at) => (at as isize + step).clamp(0, count as isize - 1) as usize,
        };
        self.pick = Some(to);
        self.follow.set(true);
    }

    fn act(&mut self, action: Action) -> Vec<Effect> {
        self.mode = Mode::Browse;
        self.busy = Some(action.clone());
        vec![Effect::Fetch(Job::Act {
            item: self.item.clone(),
            action,
        })]
    }

    fn confirm(&mut self, question: String, action: Action) -> Vec<Effect> {
        self.mode = Mode::Confirm { question, action };
        vec![]
    }

    fn compose(&mut self, what: Compose) -> Vec<Effect> {
        self.mode = Mode::Compose {
            what,
            input: Input::default(),
        };
        vec![]
    }

    /// The key's action, unless another action is running or the key
    /// doesn't apply to this kind of item. Every key but `c` acts on what
    /// the item is now (its state, its head commit), so it waits for a
    /// fresh copy: never a saved one, nor the state before the last action.
    fn action_key(&mut self, c: char) -> Vec<Effect> {
        if let Some(busy) = &self.busy {
            return say(format!(
                "{} {} — one action at a time",
                busy.words().0,
                self.number()
            ));
        }
        if c != 'c'
            && let Some(wait) = self.stale(&self.detail)
        {
            return say(wait);
        }
        let Some(detail) = self.detail.value.as_ref() else {
            return say("Still loading…".to_owned());
        };
        let n = self.number();
        match (&detail.kind, c) {
            (_, 'c') => self.compose(Compose::Comment),
            (DetailKind::Pr(pr), 'm') => match pr.state {
                PrState::Open if pr.merge_methods.is_empty() => {
                    warn("This repo allows no merge method".to_owned())
                }
                PrState::Open => {
                    let options = pr
                        .merge_methods
                        .iter()
                        .map(|&method| Choice {
                            key: match method {
                                MergeMethod::Squash => 's',
                                MergeMethod::Merge => 'm',
                                MergeMethod::Rebase => 'r',
                            },
                            label: method.label().to_owned(),
                            then: Box::new(Mode::Confirm {
                                question: format!("{} {n} into {}?", method.label(), pr.base),
                                action: Action::Merge {
                                    method,
                                    head: pr.head_oid.clone(),
                                },
                            }),
                        })
                        .collect();
                    self.mode = Mode::Choose {
                        title: format!("Merge {n} into {}", pr.base),
                        options,
                    };
                    vec![]
                }
                state => say(format!("{n} is already {}", pr_state_word(state))),
            },
            (DetailKind::Pr(pr), 'x') => match pr.state {
                PrState::Open => self.confirm(format!("Close {n}?"), Action::Close),
                PrState::Closed => self.confirm(format!("Reopen {n}?"), Action::Reopen),
                PrState::Merged => say(format!("{n} is merged; it can't be closed")),
            },
            (DetailKind::Issue(IssueState::Open), 'x') => {
                let choice = |key, label: &str, reason| Choice {
                    key,
                    label: label.to_owned(),
                    then: Box::new(Mode::Confirm {
                        question: format!("Close {n} as {}?", label.to_lowercase()),
                        action: Action::CloseIssue(reason),
                    }),
                };
                self.mode = Mode::Choose {
                    title: format!("Close {n}"),
                    options: vec![
                        choice('c', "Completed", CloseReason::Completed),
                        choice('n', "Not planned", CloseReason::NotPlanned),
                    ],
                };
                vec![]
            }
            (DetailKind::Issue(_), 'x') => self.confirm(format!("Reopen {n}?"), Action::Reopen),
            (DetailKind::Pr(pr), 'r') if self.tab == Tab::Checks => {
                let (state, head) = (pr.state, pr.head_oid.clone());
                self.rerun(state, &head)
            }
            (DetailKind::Pr(pr), 'r') => match (pr.state, pr.draft) {
                (PrState::Open, true) => self.confirm(
                    format!("Mark {n} ready for review?"),
                    Action::SetDraft(false),
                ),
                (PrState::Open, false) => {
                    self.confirm(format!("Convert {n} to a draft?"), Action::SetDraft(true))
                }
                (state, _) => say(format!("{n} is {}", pr_state_word(state))),
            },
            (DetailKind::Pr(pr), 'a' | 'A') if pr.state != PrState::Open => {
                say(format!("{n} is {}", pr_state_word(pr.state)))
            }
            (DetailKind::Pr(pr), 'a') => self.compose(Compose::Approve {
                head: pr.head_oid.clone(),
            }),
            (DetailKind::Pr(pr), 'A') => self.compose(Compose::RequestChanges {
                head: pr.head_oid.clone(),
            }),
            (DetailKind::Issue(_), 'm' | 'r' | 'a' | 'A') => {
                say("Issues can be commented on, closed or reopened".to_owned())
            }
            _ => vec![],
        }
    }

    /// Why an action must wait for `load`, if it must: it's loading, or
    /// it's a saved copy whose refresh failed.
    fn stale<T>(&self, load: &Load<T>) -> Option<String> {
        if load.current() {
            return None;
        }
        let n = self.number();
        Some(match (&load.value, load.loading) {
            (None, _) => "Still loading…".to_owned(),
            (Some(_), true) => format!("Refreshing {n}… actions wait for the current copy"),
            (Some(_), false) => {
                format!("{n} shows a saved copy; R loads the current one before acting")
            }
        })
    }

    /// Re-runs the failed jobs of the picked job's workflow run, if it ran
    /// on `head`, the PR's head commit.
    fn rerun(&mut self, state: PrState, head: &str) -> Vec<Effect> {
        if state != PrState::Open {
            return say(format!("{} is {}", self.number(), pr_state_word(state)));
        }
        if let Some(wait) = self.stale(&self.checks) {
            return say(wait);
        }
        let picked = match &self.log {
            Some(view) => Some((view.group.clone(), view.run)),
            None => self
                .jobs()
                .get(self.job)
                .map(|(g, _)| (g.name.clone(), g.run)),
        };
        let Some((name, run)) = picked else {
            return say("No checks to re-run".to_owned());
        };
        let Some(run) = run else {
            return say(format!(
                "{name} isn't a GitHub Actions run, so it can't be re-run here"
            ));
        };
        let Some(group) = self
            .checks
            .value
            .iter()
            .flatten()
            .find(|g| g.run == Some(run))
        else {
            return say(format!(
                "{name} isn't on the PR's head; press R to reload first"
            ));
        };
        if group.commit != head {
            return say(format!(
                "{name} ran on {}, not the PR's head {}; press R to reload first",
                short(&group.commit),
                short(head)
            ));
        }
        let commit = group.commit.clone();
        let failed = group.jobs.iter().any(|j| {
            matches!(
                j.outcome,
                forge::Outcome::Failed | forge::Outcome::Cancelled
            )
        });
        if !failed {
            return say(format!("Nothing failed in {name}"));
        }
        self.confirm(
            format!("Re-run the failed jobs of {name} on {}?", short(&commit)),
            Action::RerunFailed { run, head: commit },
        )
    }

    /// Fresh checks: the list keeps its cursor on the same check, an open
    /// job takes its new state (and its log once it's done), and while one
    /// runs they're asked for again, after a failed ask too.
    fn checks_came(&mut self, result: &Result<Vec<CheckGroup>, ForgeError>) -> Vec<Effect> {
        let before = self.fingerprint();
        let picked = self.picked_check();
        self.checks.finish(result);
        self.pick_check(picked);
        let mut effects = Vec::new();
        let (mut log, mut steps) = (None, None);
        if let Some(view) = &mut self.log
            && let Some(id) = view.job.id
            && let Some(job) = self
                .checks
                .value
                .iter()
                .flatten()
                .flat_map(|g| &g.jobs)
                .find(|j| j.id == Some(id))
        {
            let ended = job.outcome.finished() && !view.job.outcome.finished();
            log = view.update(job.clone());
            // Its steps as they ended, though the poll may stop now, unless
            // an ask is on its way: its answer is asked for again if it's
            // behind.
            if ended {
                steps = view.wants_steps(false);
            }
        }
        effects.extend(log.map(|id| self.fetch_log(id)));
        effects.extend(steps.map(|(job, etag)| self.fetch_steps(job, etag)));
        self.answered(before, result.as_ref().err());
        effects.extend(self.arm(now()));
        effects
    }

    fn reply(&mut self) -> Vec<Effect> {
        let at = self.pick.unwrap_or(0);
        let picked = self.entries().get(at).map(|e| match e {
            Entry::Thread(t) => Compose::Reply {
                thread: t.id.clone(),
                place: t.place(),
            },
            Entry::Said { author, body, .. } => Compose::Quote {
                author: author.to_string(),
                body: body.to_string(),
            },
        });
        match picked {
            Some(what) => {
                self.pick = Some(at);
                self.compose(what)
            }
            None => say("No comments to reply to; c writes one".to_owned()),
        }
    }

    /// The picked check, its name and state painted from the checks
    /// already loaded; an Actions job's steps are asked for, and a
    /// finished one's log, to fill it in.
    fn open_job(&mut self) -> Vec<Effect> {
        let Some(mut view) = self
            .jobs()
            .get(self.job)
            .map(|&(g, j)| JobView::new(g, j.clone()))
        else {
            return vec![];
        };
        let mut effects = Vec::new();
        if let Some((job, etag)) = view.wants_steps(false) {
            effects.push(self.fetch_steps(job, etag));
        }
        if let Some(id) = view.wants_log() {
            effects.push(self.fetch_log(id));
        }
        self.log = Some(view);
        self.retry_at = None;
        let now = now();
        self.poll.reset(now);
        effects.extend(self.arm(now));
        effects
    }

    /// Back to the list, the cursor on the check that was open.
    fn close_job(&mut self) {
        if let Some(view) = self.log.take() {
            let job = &view.job;
            self.pick_check(Some((view.group.clone(), job.id, job.name.clone())));
        }
    }

    /// The keys of an open job; `None` for those it shares with the page.
    fn job_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let view = self.log.as_mut()?;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => view.move_pick(-1),
            KeyCode::Down | KeyCode::Char('j') => view.move_pick(1),
            KeyCode::Enter | KeyCode::Char(' ') => view.toggle(),
            KeyCode::Char(c @ ('n' | 'N')) if !ctrl => {
                return Some(
                    view.jump(c == 'n')
                        .map_or_else(Vec::new, |s| say(s.to_owned())),
                );
            }
            KeyCode::Char('y') if !ctrl => {
                return Some(match view.copy() {
                    Ok((name, text)) => vec![Effect::Copy {
                        text,
                        what: format!("the log of {name}"),
                    }],
                    Err(why) => say(why),
                });
            }
            KeyCode::Esc | KeyCode::Char('q') => self.close_job(),
            _ => return None,
        }
        Some(vec![])
    }

    /// The PR's diff over this screen, at the picked file or the top.
    fn open_code(&self) -> Vec<Effect> {
        let file = self
            .code
            .checked_sub(1)
            .and_then(|at| Some(self.pr()?.files.get(at)?.path.clone()));
        let item = self.item.clone();
        let head = self.pr().map(|pr| pr.head_oid.clone());
        vec![Effect::Open(Box::new(move |dirs| {
            crate::diff::open_pr(item, head, file, dirs)
        }))]
    }

    /// The send-to-agent menu, with the actions that apply to this PR.
    fn send_menu(&self) -> Vec<Effect> {
        let Some(detail) = &self.detail.value else {
            return say("Still loading…".to_owned());
        };
        let DetailKind::Pr(pr) = &detail.kind else {
            return say("Sending to an agent works on PRs".to_owned());
        };
        let facts = PrFacts {
            item: self.item.clone(),
            title: detail.title.clone(),
            branch: pr.head.clone(),
            failing: pr.ci == Ci::Failing
                || self
                    .jobs()
                    .iter()
                    .any(|(_, j)| j.outcome == forge::Outcome::Failed),
            unresolved: self
                .threads
                .value
                .as_ref()
                .is_none_or(|threads| threads.iter().any(|t| !t.resolved)),
        };
        vec![Effect::ToAgent(ToAgent::Menu(facts))]
    }

    /// The link `o` opens: the picked job or comment, else the item.
    fn link(&self) -> String {
        match self.tab {
            Tab::Checks => {
                let job = match &self.log {
                    Some(view) => view.job.url.clone(),
                    None => self.jobs().get(self.job).and_then(|(_, j)| j.url.clone()),
                };
                job.unwrap_or_else(|| format!("{}/checks", self.url()))
            }
            Tab::Comments => {
                let picked = self.pick.and_then(|at| match self.entries().get(at)? {
                    Entry::Thread(t) => t.comments.first().map(|c| c.url.clone()),
                    Entry::Said { url, .. } => url.map(str::to_owned),
                });
                picked.unwrap_or_else(|| self.url())
            }
            Tab::Code => format!("{}/files", self.url()),
            _ => self.url(),
        }
    }

    fn copy(&self, c: char) -> Vec<Effect> {
        let copy = |text: String, what: &str| {
            vec![Effect::Copy {
                text,
                what: what.to_owned(),
            }]
        };
        match (c, self.is_pr()) {
            ('y', Some(true)) => {
                let repo = if self.here.as_ref() == Some(&self.item.repo) {
                    String::new()
                } else {
                    format!(" -R {}", self.item.repo)
                };
                copy(
                    format!("gh pr checkout {}{repo}", self.item.number),
                    "the checkout command",
                )
            }
            ('y' | 'Y', _) => copy(self.url(), "link"),
            ('n', _) => copy(self.number(), "number"),
            _ => vec![],
        }
    }

    /// A key, and coming back to the Checks tab starts its polls over.
    fn browse_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let was = self.tab;
        let mut effects = self.page_key(key);
        if was != Tab::Checks && self.tab == Tab::Checks {
            let now = now();
            self.poll.reset(now);
            effects.extend(self.arm(now));
        }
        effects
    }

    fn page_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if self.tab == Tab::Checks
            && let Some(effects) = self.job_key(key)
        {
            return effects;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.page.get().max(1) as isize;
        let in_jobs = self.tab == Tab::Checks && self.log.is_none();
        let in_code = self.tab == Tab::Code;
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2),
            KeyCode::Char('u') if ctrl => self.scroll_by(-page / 2),
            KeyCode::Esc | KeyCode::Char('q') => {
                return vec![if self.root { Effect::Quit } else { Effect::Pop }];
            }
            KeyCode::Left | KeyCode::BackTab => self.switch_tab(-1),
            KeyCode::Right | KeyCode::Tab => self.switch_tab(1),
            KeyCode::Char(d @ '1'..='5') => {
                if let Some(&tab) = self.tabs().get(d as usize - '1' as usize) {
                    self.tab = tab;
                }
            }
            KeyCode::Up | KeyCode::Char('k') if in_jobs => self.job = self.job.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if in_jobs => {
                self.job = (self.job + 1).min(self.jobs().len().saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') if in_code => self.code = self.code.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if in_code => {
                let files = self.pr().map_or(0, |pr| pr.files.len());
                self.code = (self.code + 1).min(files);
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(1),
            KeyCode::PageUp | KeyCode::Char('b') => self.scroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::Home | KeyCode::Char('g') => self.scroll_to(0),
            KeyCode::End | KeyCode::Char('G') => self.scroll_to(usize::MAX / 2),
            KeyCode::Char(']') => self.pick_by(1),
            KeyCode::Char('[') => self.pick_by(-1),
            KeyCode::Enter => match self.tab {
                Tab::Comments => return self.reply(),
                Tab::Checks => return self.open_job(),
                Tab::Code => return self.open_code(),
                _ => {}
            },
            KeyCode::Char('o') => return open_web(self.link()),
            KeyCode::Char(c @ ('y' | 'Y' | 'n')) => return self.copy(c),
            KeyCode::Char('R') => return self.refresh(),
            KeyCode::Char('s') => return self.send_menu(),
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char(c @ ('m' | 'x' | 'r' | 'a' | 'A' | 'c')) => return self.action_key(c),
            _ => {}
        }
        vec![]
    }

    fn submit(&mut self, what: Compose, text: String) -> Vec<Effect> {
        let body = text.trim().to_owned();
        let action = match what {
            Compose::Approve { head } => Action::Approve {
                body: (!body.is_empty()).then_some(body),
                head,
            },
            _ if body.is_empty() => {
                return warn("Nothing to send: write something first, or esc to cancel".into());
            }
            Compose::Comment => Action::Comment { body },
            Compose::RequestChanges { head } => Action::RequestChanges { body, head },
            Compose::Reply { thread, .. } => Action::Reply { thread, body },
            Compose::Quote { body: quoted, .. } => {
                let quoted: Vec<String> = quoted.trim().lines().map(|l| format!("> {l}")).collect();
                Action::Comment {
                    body: format!("{}\n\n{body}", quoted.join("\n")),
                }
            }
        };
        self.act(action)
    }
}

fn say(text: String) -> Vec<Effect> {
    vec![Effect::Say(text)]
}

fn warn(text: String) -> Vec<Effect> {
    vec![Effect::Warn(text)]
}

/// Opens `url` only if it's a web link: a check's or status's link is
/// whatever the app that posted it said, and the opener takes options and
/// other schemes too.
fn open_web(url: String) -> Vec<Effect> {
    let web = ["https://", "http://"].iter().any(|s| {
        url.get(..s.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(s))
    });
    if web {
        vec![Effect::OpenBrowser(url)]
    } else {
        warn(format!(
            "Not opening {url:?}: only http and https links open"
        ))
    }
}

/// A commit's id as GitHub abbreviates it.
fn short(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

fn pr_state_word(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Closed => "closed",
        PrState::Merged => "merged",
    }
}

impl Screen for Detail {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return vec![Effect::Quit];
        }
        match std::mem::replace(&mut self.mode, Mode::Browse) {
            Mode::Browse => self.browse_key(key),
            Mode::Help => vec![],
            Mode::Choose { title, options } => {
                let picked = match key.code {
                    KeyCode::Char(c) => options.iter().find(|o| o.key == c),
                    _ => None,
                };
                match (picked, key.code) {
                    (Some(choice), _) => self.mode = (*choice.then).clone(),
                    (None, KeyCode::Esc | KeyCode::Char('q')) => {}
                    (None, _) => self.mode = Mode::Choose { title, options },
                }
                vec![]
            }
            Mode::Confirm { question, action } => match key.code {
                KeyCode::Enter | KeyCode::Char('y') => self.act(action),
                KeyCode::Esc | KeyCode::Char('n' | 'q') => vec![],
                _ => {
                    self.mode = Mode::Confirm { question, action };
                    vec![]
                }
            },
            Mode::Compose { what, mut input } => match input.key(key) {
                input::Outcome::Editing => {
                    self.mode = Mode::Compose { what, input };
                    vec![]
                }
                input::Outcome::Cancel => vec![],
                input::Outcome::Submit => {
                    let text = input.text().to_owned();
                    let effects = self.submit(what.clone(), text);
                    if self.busy.is_none() {
                        self.mode = Mode::Compose { what, input };
                    }
                    effects
                }
            },
        }
    }

    fn paste(&mut self, text: &str) -> Vec<Effect> {
        if let Mode::Compose { input, .. } = &mut self.mode {
            input.paste(text);
        }
        vec![]
    }

    fn done(&mut self, done: &Done) -> Vec<Effect> {
        match done {
            // A page part's fetch is joined by any page of the item,
            // whatever the case of its name.
            Done::Detail { item, result } if item.same(&self.item) => {
                self.detail.finish(result);
                self.drop_pr_parts_of_an_issue();
            }
            Done::Saved { item, saved } if item.same(&self.item) => match &saved.data {
                PartData::Detail(detail) => {
                    self.detail.show_saved(detail, saved.fetched);
                    self.drop_pr_parts_of_an_issue();
                }
                PartData::Threads(threads) if self.is_pr() != Some(false) => {
                    self.threads.show_saved(threads, saved.fetched);
                }
                PartData::Checks(checks) if self.is_pr() != Some(false) => {
                    let picked = self.picked_check();
                    self.checks.show_saved(checks, saved.fetched);
                    self.pick_check(picked);
                }
                _ => {}
            },
            Done::Threads { item, result } if item.same(&self.item) => {
                if self.is_pr() != Some(false) {
                    self.threads.finish(result);
                }
            }
            Done::Checks { item, result } if item.same(&self.item) => {
                if self.is_pr() != Some(false) {
                    return self.checks_came(result);
                }
            }
            Done::Log { item, job, result } if *item == self.item => {
                let before = self.fingerprint();
                let Some(view) = self.log.as_mut().filter(|v| v.job.id == Some(*job)) else {
                    return vec![];
                };
                view.arrive(result);
                return self.job_answered(before, result.as_ref().err());
            }
            Done::Steps { item, job, result } if *item == self.item => {
                let before = self.fingerprint();
                let Some(view) = self.log.as_mut().filter(|v| v.job.id == Some(*job)) else {
                    return vec![];
                };
                let mut effects = Vec::new();
                if let Some(id) = view.steps_came(result) {
                    effects.push(self.fetch_log(id));
                }
                effects.extend(self.job_answered(before, result.as_ref().err()));
                return effects;
            }
            Done::Acted {
                item,
                action,
                result,
            } if *item == self.item => {
                self.busy = None;
                let (_, did, attempt) = action.words();
                let n = self.number();
                return match result {
                    Ok(()) => {
                        let mut effects = vec![Effect::Say(format!("{did} {n}"))];
                        effects.extend(self.refresh());
                        effects
                    }
                    Err(err) => {
                        if let Action::RerunFailed { .. } = action {
                            return warn(format!("Couldn't {attempt} {n}'s checks: {err}"));
                        }
                        warn(format!("Couldn't {attempt} {n}: {err}"))
                    }
                };
            }
            _ => {}
        }
        vec![]
    }

    /// The one wake for all: an open job's log that failed to load, or
    /// its steps that came behind the checks, are asked for again, and
    /// while a check runs the Checks tab asks for the checks and the open
    /// running job's steps as [`Poll`] says, the checks every
    /// [`CHECKS_GAP`] instead while a job is open. On another tab the
    /// checks aren't asked for until the Checks tab is back.
    fn wake(&mut self) -> Vec<Effect> {
        let now = now();
        let mut effects = Vec::new();
        if self.retry_due().is_some_and(|at| at <= now) {
            self.retry_at = None;
            if let Some(id) = self.log.as_mut().and_then(JobView::retry_by_itself) {
                effects.push(self.fetch_log(id));
            }
            if let Some((job, etag)) = self.log.as_mut().and_then(JobView::retry_steps_by_itself) {
                effects.push(self.fetch_steps(job, etag));
            }
        }
        let (mut checks, mut steps) = (false, None);
        if self.poll.due(now) {
            if self.tab != Tab::Checks {
                self.poll.suspend();
            } else if self.poll.tick(now, self.watch()) {
                checks = true;
                steps = self.log.as_mut().and_then(JobView::poll_steps);
            }
        }
        if let Some(at) = self.checks_due() {
            checks = at <= now;
        }
        if checks {
            self.checks_asked = now;
            effects.push(Effect::Fetch(Job::Checks(self.item.clone())));
        }
        effects.extend(steps.map(|(job, etag)| self.fetch_steps(job, etag)));
        effects.extend(self.arm(now));
        effects
    }

    fn background(&mut self, held: bool) {
        self.capped = held;
    }

    fn draw(&self, frame: &mut Frame, area: Rect, paint: Paint) {
        draw::draw(self, frame, area, paint);
    }

    fn status(&self, paint: Paint) -> Line<'static> {
        draw::status(self, paint)
    }

    fn keys(&self) -> Line<'static> {
        draw::keys(self)
    }

    fn page(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;

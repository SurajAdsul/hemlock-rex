//! The send box: a viewer screen that shows the text and where it will go
//! before anything is sent. Tab cycles through the ranked panes; an ask
//! adds a question line. `hl ask` and `hl send` run it on its own; the
//! diff and PR screens push it with their text and origin.

use super::clis::Cli;
use super::deliver::{Outcome, Plan, Router};
use super::gather::Origin;
use super::rank::{Candidate, Pane, Route, Target, Why};
use crate::paths::Dirs;
use crate::prompts::picker::view::hint;
use crate::view::app::{Done, Effect, Paint, Screen};
use anyhow::{Context, Result};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Paragraph, Wrap};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Send,
    /// A question line goes above the text.
    Ask,
}

/// Something Tab can land on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Choice {
    Pane(Candidate),
    Pinned(Target),
    /// Start this CLI beside the origin; `pick` means no CLI was chosen,
    /// so sending remembers this one.
    Start {
        cli: &'static Cli,
        pick: bool,
    },
    Clipboard(Why),
}

#[derive(Debug)]
enum Stage {
    Gathering,
    Ready,
    Sending,
    Done(Outcome),
    Failed(String),
}

/// Background work, run off the UI thread with the router.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Job {
    Send(Target),
    Start { cli: &'static Cli, remember: bool },
    Copy(Why),
    Jump(Pane),
}

enum Msg {
    Prepared(Box<Result<(Router, Plan)>>),
    Finished(Result<Outcome>),
}

/// Told once where the text went, or that nothing was sent: for a screen
/// that records it, as a diff does a comment's state.
pub type Report = Box<dyn FnOnce(Result<Outcome, String>) + Send>;

pub struct SendBox {
    title: Option<String>,
    text: String,
    mode: Mode,
    question: String,
    stage: Stage,
    router: Option<Arc<Router>>,
    choices: Vec<Choice>,
    selected: usize,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    report: Option<Report>,
}

impl SendBox {
    /// Opens at once and finds the agent panes in the background.
    pub fn new(
        origin: Origin,
        text: String,
        title: Option<String>,
        mode: Mode,
        dirs: Dirs,
    ) -> SendBox {
        let mut sendbox = SendBox::empty(text, title, mode);
        sendbox.prepare(move || Router::prepare(origin, dirs));
        sendbox
    }

    /// For a route already planned, such as a one-shot send that found a
    /// tie.
    pub fn planned(
        router: Router,
        plan: Plan,
        text: String,
        title: Option<String>,
        mode: Mode,
        question: Option<String>,
    ) -> SendBox {
        let mut sendbox = SendBox::empty(text, title, mode);
        sendbox.question = question.unwrap_or_default();
        sendbox.prepared(Ok((router, plan)));
        sendbox
    }

    fn empty(text: String, title: Option<String>, mode: Mode) -> SendBox {
        let (tx, rx) = mpsc::channel();
        SendBox {
            title,
            text,
            mode,
            question: String::new(),
            stage: Stage::Ready,
            router: None,
            choices: Vec::new(),
            selected: 0,
            tx,
            rx,
            report: None,
        }
    }

    /// Tells `report` where the text went, or that nothing was sent.
    pub fn reporting(mut self, report: Report) -> SendBox {
        self.report = Some(report);
        self
    }

    /// Tells the report, if any, that the box closed with `outcome`.
    fn tell(&mut self, outcome: Result<Outcome, String>) {
        if let Some(report) = self.report.take() {
            report(outcome);
        }
    }

    /// Finds the agent panes with `prepare`, off the UI thread.
    fn prepare(&mut self, prepare: impl FnOnce() -> Result<(Router, Plan)> + Send + 'static) {
        let (tx, crashed) = (self.tx.clone(), self.tx.clone());
        crate::panics::spawn(
            move || drop(tx.send(Msg::Prepared(Box::new(prepare())))),
            move |bug| drop(crashed.send(Msg::Prepared(Box::new(Err(anyhow::anyhow!(bug)))))),
        );
        self.stage = Stage::Gathering;
    }

    /// Runs `work`, which sends or copies the text, off the UI thread, and
    /// tells the report how it went. A panic fails the send, saying the
    /// text may have gone out.
    fn off_thread(&mut self, work: impl FnOnce() -> Result<Outcome> + Send + 'static) {
        let (tx, crashed) = (self.tx.clone(), self.tx.clone());
        let report = std::sync::Arc::new(std::sync::Mutex::new(self.report.take()));
        let crash_report = report.clone();
        let tell = |report: &std::sync::Mutex<Option<Report>>, outcome: &Result<Outcome>| {
            let report = report.lock().ok().and_then(|mut r| r.take());
            if let Some(report) = report {
                report(match outcome {
                    Ok(done) => Ok(done.clone()),
                    Err(e) => Err(format!("{e:#}")),
                });
            }
        };
        crate::panics::spawn(
            move || {
                let outcome = work();
                tell(&report, &outcome);
                drop(tx.send(Msg::Finished(outcome)));
            },
            move |bug| {
                let unsure = Err(anyhow::anyhow!(
                    "{bug}. The text may have gone out: look before sending it again"
                ));
                tell(&crash_report, &unsure);
                drop(crashed.send(Msg::Finished(unsure)));
            },
        );
    }

    fn prepared(&mut self, prepared: Result<(Router, Plan)>) {
        match prepared {
            Ok((router, plan)) => {
                (self.choices, self.selected) = choices(plan);
                self.router = Some(Arc::new(router));
                self.stage = Stage::Ready;
            }
            Err(err) => self.stage = Stage::Failed(format!("{err:#}")),
        }
    }

    /// What goes to the agent: the question, then the text.
    fn message(&self) -> String {
        match self.mode {
            Mode::Ask => format!("{}\n\n{}", self.question.trim(), self.text),
            Mode::Send => self.text.clone(),
        }
    }

    /// A key's effects on the viewer, and the work it starts.
    fn handle(&mut self, key: KeyEvent) -> (Vec<Effect>, Option<Job>) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
            self.tell(Ok(Outcome::Cancelled));
            return (vec![Effect::Pop], None);
        }
        match (&self.stage, key.code) {
            (Stage::Done(outcome), KeyCode::Enter) => {
                (vec![Effect::Pop], outcome.pane().cloned().map(Job::Jump))
            }
            (Stage::Ready, KeyCode::Tab) => {
                self.cycle(1);
                (vec![], None)
            }
            (Stage::Ready, KeyCode::BackTab) => {
                self.cycle(self.choices.len().saturating_sub(1));
                (vec![], None)
            }
            (Stage::Ready, KeyCode::Enter) => self.enter(),
            (Stage::Ready | Stage::Gathering, code) if self.mode == Mode::Ask => {
                match code {
                    KeyCode::Char('u') if ctrl => self.question.clear(),
                    KeyCode::Char(c) if !ctrl => self.question.push(c),
                    KeyCode::Backspace => {
                        self.question.pop();
                    }
                    _ => {}
                }
                (vec![], None)
            }
            _ => (vec![], None),
        }
    }

    fn cycle(&mut self, by: usize) {
        if !self.choices.is_empty() {
            self.selected = (self.selected + by) % self.choices.len();
        }
    }

    fn enter(&mut self) -> (Vec<Effect>, Option<Job>) {
        if self.mode == Mode::Ask && self.question.trim().is_empty() {
            return (vec![Effect::Say("Type a question first.".into())], None);
        }
        let Some(choice) = self.choices.get(self.selected) else {
            return (vec![], None);
        };
        let job = match choice {
            Choice::Pane(c) if let Some(wait) = c.waiting() => {
                let (target, pane) = (c.target(), c.pane.clone());
                self.tell(Ok(Outcome::Waiting(target, wait)));
                return (vec![Effect::Pop], Some(Job::Jump(pane)));
            }
            Choice::Pane(c) => Job::Send(c.target()),
            Choice::Pinned(t) => Job::Send(t.clone()),
            Choice::Start { cli, pick } => Job::Start {
                cli,
                remember: *pick,
            },
            Choice::Clipboard(why) => Job::Copy(why.clone()),
        };
        self.stage = Stage::Sending;
        (vec![], Some(job))
    }

    /// Focuses `pane` at once: the box is closing, and a process exiting
    /// would cut a thread short.
    fn jump(&self, pane: &Pane) -> Result<()> {
        self.router
            .as_ref()
            .context("no connection to Rex")?
            .focus(pane)
    }

    /// Runs a job other than a jump, off the UI thread.
    fn run(&mut self, job: Job) {
        let Some(router) = self.router.clone() else {
            return;
        };
        let text = self.message();
        self.off_thread(move || match job {
            Job::Send(target) => router.send(&target, &text),
            Job::Start { cli, remember } => {
                if remember {
                    router.choose(cli)?;
                }
                router.start(cli, &text)
            }
            Job::Copy(why) => router.copy(why, &text),
            Job::Jump(_) => unreachable!("`key` runs a jump itself"),
        });
    }

    /// The line naming where Enter sends the text.
    fn target_line(&self) -> Line<'static> {
        let arrow = |text: String| {
            Line::from(vec![
                Span::raw(" → ").fg(Color::Cyan),
                Span::raw(text).add_modifier(Modifier::BOLD),
            ])
        };
        let warn = |text: String| Line::from(format!(" {text}")).fg(Color::Yellow);
        match &self.stage {
            Stage::Gathering => Line::from(" finding agent panes…").fg(Color::DarkGray),
            Stage::Sending => Line::from(" sending…").fg(Color::DarkGray),
            Stage::Failed(err) => Line::from(format!(" {err}")).fg(Color::Red),
            Stage::Done(
                outcome @ (Outcome::Waiting(..)
                | Outcome::Gone(_)
                | Outcome::Unsent(..)
                | Outcome::Copied(_)
                | Outcome::Cancelled),
            ) => warn(outcome.line()),
            Stage::Done(outcome) => Line::from(format!(" {}", outcome.line())).fg(Color::Green),
            Stage::Ready => match self.choices.get(self.selected) {
                None => Line::default(),
                Some(Choice::Pane(c)) => match c.waiting_line() {
                    Some(line) => warn(format!("{line} — enter to jump")),
                    None => arrow(c.target().describe()),
                },
                Some(Choice::Pinned(t)) => arrow(format!("{} (pinned)", t.describe())),
                Some(Choice::Start { cli, .. }) => {
                    arrow(format!("start {} beside you, already asked", cli.name))
                }
                Some(Choice::Clipboard(why)) => warn(format!("{why}; enter copies the text")),
            },
        }
    }
}

/// What Tab cycles through for a plan, and where it starts.
fn choices(plan: Plan) -> (Vec<Choice>, usize) {
    let ranking = match plan {
        Plan::Pinned(target) => return (vec![Choice::Pinned(target)], 0),
        Plan::NotInRex => return (vec![Choice::Clipboard(Why::NotInRex)], 0),
        Plan::Ranked(ranking) => ranking,
    };
    let first = match &ranking.route {
        Route::Send(c) | Route::Waiting(c) => Some(c),
        Route::Choose(tied) => tied.first(),
        Route::Start(_) | Route::Clipboard(_) => None,
    };
    let selected = first
        .and_then(|c| ranking.candidates.iter().position(|x| x == c))
        .unwrap_or(0);
    let start: Vec<Choice> = match ranking.route {
        Route::Start(Some(cli)) => vec![Choice::Start { cli, pick: false }],
        Route::Start(None) => {
            let installed: Vec<Choice> = super::choice::installed()
                .into_iter()
                .filter(|(cli, _)| cli.start.is_some())
                .map(|(cli, _)| Choice::Start { cli, pick: true })
                .collect();
            if installed.is_empty() {
                vec![Choice::Clipboard(Why::NoCliInstalled)]
            } else {
                installed
            }
        }
        Route::Clipboard(why) => vec![Choice::Clipboard(why)],
        _ => vec![],
    };
    let panes = ranking.candidates.into_iter().map(Choice::Pane);
    (panes.chain(start).collect(), selected)
}

impl Screen for SendBox {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let (effects, job) = self.handle(key);
        match job {
            // A jump Rex refused keeps the box open, saying why.
            Some(Job::Jump(pane)) => match self.jump(&pane) {
                Ok(()) => effects,
                Err(err) => {
                    self.stage = Stage::Failed(format!("Couldn't jump there: {err:#}"));
                    Vec::new()
                }
            },
            Some(job) => {
                self.run(job);
                effects
            }
            None => effects,
        }
    }

    fn done(&mut self, _: &Done) -> Vec<Effect> {
        Vec::new()
    }

    /// ⇧⌘A with the box already open keeps it as it is.
    fn ask(&mut self, _: Option<&str>) -> (Vec<Effect>, Result<(), String>) {
        (Vec::new(), Ok(()))
    }

    fn poll(&mut self) -> Vec<Effect> {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Prepared(prepared) => self.prepared(*prepared),
                Msg::Finished(Ok(outcome)) => self.stage = Stage::Done(outcome),
                Msg::Finished(Err(err)) => self.stage = Stage::Failed(format!("{err:#}")),
            }
        }
        Vec::new()
    }

    fn draw(&self, frame: &mut Frame, area: Rect, _: Paint) {
        let ask = self.mode == Mode::Ask;
        let [preview, question, target] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(if ask { 3 } else { 0 }),
            Constraint::Length(1),
        ])
        .areas(area);
        let heading = match (&self.title, self.mode) {
            (Some(title), _) => format!(" {title} "),
            (None, Mode::Ask) => " Ask an agent ".to_owned(),
            (None, Mode::Send) => " Send to an agent ".to_owned(),
        };
        frame.render_widget(
            Paragraph::new(Text::raw(self.text.clone()))
                .wrap(Wrap { trim: false })
                .fg(Color::Gray)
                .block(Block::bordered().title(heading)),
            preview,
        );
        if ask {
            let cursor = if matches!(self.stage, Stage::Ready | Stage::Gathering) {
                "▏"
            } else {
                ""
            };
            frame.render_widget(
                Paragraph::new(format!("{}{cursor}", self.question))
                    .block(Block::bordered().title(" Question ")),
                question,
            );
        }
        frame.render_widget(self.target_line(), target);
    }

    fn status(&self, _: Paint) -> Line<'static> {
        let panes = self
            .choices
            .iter()
            .filter(|c| matches!(c, Choice::Pane(_)))
            .count();
        match (&self.stage, panes) {
            (Stage::Ready, n) if n > 1 => {
                Line::from(format!(" {} of {n} agent panes", self.selected + 1)).fg(Color::DarkGray)
            }
            _ => Line::default(),
        }
    }

    fn keys(&self) -> Line<'static> {
        match &self.stage {
            Stage::Done(outcome) if outcome.pane().is_some() => hint("⏎ jump there · esc close"),
            Stage::Done(_) | Stage::Failed(_) => hint("esc close"),
            _ if self.choices.len() > 1 => hint("⏎ send · tab next agent · esc cancel"),
            _ => hint("⏎ send · esc cancel"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::clis::named;
    use super::super::rank::{Place, RepoMatch, rank};
    use super::*;
    use crate::rex::client::panes::{ProgramState, Wait};
    use ratatui::crossterm::event::KeyEvent;

    pub(crate) fn cand(block: &str, repo_match: RepoMatch, state: ProgramState) -> Candidate {
        Candidate {
            pane: Pane {
                session: "session:s".parse().unwrap(),
                session_label: "s".into(),
                block: format!("block:{block}").parse().unwrap(),
                tab: 2,
            },
            cli: named("claude").unwrap(),
            state: Some(state),
            updated: None,
            dir: Some("web (main)".into()),
            repo_match,
            place: Place::SameSession,
        }
    }

    fn ranked(cands: Vec<Candidate>) -> Plan {
        Plan::Ranked(rank(cands, None, None))
    }

    fn sendbox(plan: Plan, mode: Mode) -> SendBox {
        let mut b = SendBox::empty("the text".into(), None, mode);
        (b.choices, b.selected) = choices(plan);
        b
    }

    fn press(b: &mut SendBox, code: KeyCode) -> (Vec<Effect>, Option<Job>) {
        b.handle(KeyEvent::from(code))
    }

    fn selected_block(b: &SendBox) -> &str {
        match &b.choices[b.selected] {
            Choice::Pane(c) => c.pane.block.as_str(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn opens_on_the_ranked_winner_and_tab_cycles_through_every_pane() {
        let plan = ranked(vec![
            cand("other", RepoMatch::Unrelated, ProgramState::Idle),
            cand("best", RepoMatch::SameWorktree, ProgramState::Working),
        ]);
        let mut b = sendbox(plan, Mode::Send);
        assert_eq!(selected_block(&b), "block:best");
        assert_eq!(
            b.target_line().to_string(),
            " → claude · tab 2 · web (main)"
        );
        press(&mut b, KeyCode::Tab);
        assert_eq!(selected_block(&b), "block:other");
        press(&mut b, KeyCode::Tab);
        assert_eq!(selected_block(&b), "block:best");
        press(&mut b, KeyCode::BackTab);
        assert_eq!(selected_block(&b), "block:other");
    }

    #[test]
    fn enter_sends_to_the_selected_pane() {
        let mut b = sendbox(
            ranked(vec![cand("best", RepoMatch::SameRepo, ProgramState::Idle)]),
            Mode::Send,
        );
        let (effects, job) = press(&mut b, KeyCode::Enter);
        assert!(effects.is_empty());
        let Some(Job::Send(target)) = job else {
            panic!("{job:?}");
        };
        assert_eq!(target.pane.block.as_str(), "block:best");
        assert!(matches!(b.stage, Stage::Sending));
    }

    #[test]
    fn a_waiting_pane_is_shown_and_enter_jumps_to_it_instead_of_sending() {
        let blocked = ProgramState::Blocked(Wait::Question);
        let mut b = sendbox(
            ranked(vec![
                cand("blocked", RepoMatch::SameWorktree, blocked),
                cand("other", RepoMatch::Unrelated, ProgramState::Idle),
            ]),
            Mode::Send,
        );
        assert_eq!(selected_block(&b), "block:blocked");
        assert_eq!(
            b.target_line().to_string(),
            " claude in tab 2 is waiting for your answer — enter to jump"
        );
        let (effects, job) = press(&mut b, KeyCode::Enter);
        assert!(matches!(effects[..], [Effect::Pop]));
        assert!(matches!(job, Some(Job::Jump(p)) if p.block.as_str() == "block:blocked"));
    }

    #[test]
    fn a_jump_rex_refuses_keeps_the_box_open_saying_why() {
        let blocked = ProgramState::Blocked(Wait::Question);
        let mut b = sendbox(
            ranked(vec![cand("blocked", RepoMatch::SameWorktree, blocked)]),
            Mode::Send,
        );
        // This box has no connection to Rex, so the jump fails.
        let effects = b.key(KeyEvent::from(KeyCode::Enter));
        assert!(effects.is_empty(), "the box stays open: {effects:?}");
        assert_eq!(
            b.target_line().to_string(),
            " Couldn't jump there: no connection to Rex"
        );
        assert!(matches!(
            b.key(KeyEvent::from(KeyCode::Esc))[..],
            [Effect::Pop]
        ));
    }

    #[test]
    fn with_no_pane_it_offers_to_start_the_chosen_cli_or_the_clipboard() {
        let claude = named("claude").unwrap();
        let start = sendbox(Plan::Ranked(rank(vec![], None, Some(claude))), Mode::Send);
        assert_eq!(
            start.choices,
            [Choice::Start {
                cli: claude,
                pick: false
            }]
        );
        assert_eq!(
            start.target_line().to_string(),
            " → start claude beside you, already asked"
        );
        let mut outside = sendbox(Plan::NotInRex, Mode::Send);
        assert_eq!(outside.choices, [Choice::Clipboard(Why::NotInRex)]);
        assert_eq!(
            press(&mut outside, KeyCode::Enter).1,
            Some(Job::Copy(Why::NotInRex))
        );
    }

    #[test]
    fn an_ask_needs_a_question_which_goes_above_the_text() {
        let mut b = sendbox(
            ranked(vec![cand("best", RepoMatch::SameRepo, ProgramState::Idle)]),
            Mode::Ask,
        );
        let (effects, job) = press(&mut b, KeyCode::Enter);
        assert!(matches!(&effects[..], [Effect::Say(_)]) && job.is_none());
        for c in "why?x".chars() {
            press(&mut b, KeyCode::Char(c));
        }
        press(&mut b, KeyCode::Backspace);
        assert_eq!(b.message(), "why?\n\nthe text");
        assert!(matches!(
            press(&mut b, KeyCode::Enter).1,
            Some(Job::Send(_))
        ));
    }

    #[test]
    fn esc_closes_the_box_at_any_stage() {
        let mut b = sendbox(Plan::NotInRex, Mode::Ask);
        assert!(matches!(press(&mut b, KeyCode::Esc).0[..], [Effect::Pop]));
        b.stage = Stage::Done(Outcome::Copied(Why::NotInRex));
        assert!(
            matches!(press(&mut b, KeyCode::Enter), (e, None) if matches!(e[..], [Effect::Pop]))
        );
    }

    /// The line naming where Enter sends, once the box has heard back from
    /// its background work.
    fn settled_line(b: &mut SendBox) -> String {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while matches!(b.stage, Stage::Gathering | Stage::Sending)
            && std::time::Instant::now() < until
        {
            b.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        b.target_line().to_string()
    }

    #[test]
    fn a_panic_finding_panes_or_sending_fails_the_box_and_says_so() {
        let mut b = SendBox::empty("the text".into(), None, Mode::Send);
        b.prepare(|| panic!("no panes"));
        assert_eq!(b.target_line().to_string(), " finding agent panes…");
        assert_eq!(
            settled_line(&mut b),
            " HemLock hit a bug (no panes); please report it"
        );
        assert_eq!(b.keys().to_string(), hint("esc close").to_string());

        let mut b = sendbox(
            ranked(vec![cand("best", RepoMatch::SameRepo, ProgramState::Idle)]),
            Mode::Send,
        );
        press(&mut b, KeyCode::Enter);
        b.off_thread(|| panic!("paste"));
        assert_eq!(
            settled_line(&mut b),
            " HemLock hit a bug (paste); please report it. \
             The text may have gone out: look before sending it again"
        );
    }

    /// Every report a box made, in order.
    type Heard = Arc<std::sync::Mutex<Vec<Result<Outcome, String>>>>;

    /// A box on two tied agent panes that reports to the slot it returns.
    fn reporting_box() -> (SendBox, Heard) {
        let dir = std::env::temp_dir();
        let origin = Origin {
            cwd: dir.clone(),
            repo: None,
            pr: None,
            block: None,
        };
        let plan = ranked(vec![
            cand("a", RepoMatch::SameRepo, ProgramState::Idle),
            cand("b", RepoMatch::SameRepo, ProgramState::Idle),
        ]);
        let router = Router::offline(origin, Dirs::under(&dir));
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let slot = heard.clone();
        let b = SendBox::planned(router, plan, "the text".into(), None, Mode::Send, None)
            .reporting(Box::new(move |outcome| slot.lock().unwrap().push(outcome)));
        (b, heard)
    }

    #[test]
    fn a_reporting_box_says_once_where_the_text_went_or_that_nothing_was_sent() {
        let (mut b, heard) = reporting_box();
        b.key(KeyEvent::from(KeyCode::Esc));
        b.key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(*heard.lock().unwrap(), [Ok(Outcome::Cancelled)]);

        let (mut b, heard) = reporting_box();
        b.key(KeyEvent::from(KeyCode::Tab));
        b.key(KeyEvent::from(KeyCode::Enter));
        settled_line(&mut b);
        assert_eq!(
            *heard.lock().unwrap(),
            [Err("couldn't find the rex CLI".to_owned())],
            "the send's own answer, here that this router reaches no Rex"
        );
    }
}

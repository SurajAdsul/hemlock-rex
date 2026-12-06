//! The viewer: a stack of screens, the effects they ask for, background
//! jobs, and the loop that ties keys, jobs and control requests together.
//!
//! Screens hold plain state. A key or a finished job goes in, effects come
//! out, and only this file acts on them, so screens test without a
//! terminal, `gh` or Rex.

use super::control::{self, Incoming, Request};
use crate::forge::{
    Action, CheckGroup, Depth, Detail, Forge, ForgeError, ItemRef, ItemState, Kind, Listing, Scope,
    Thread,
};
use crate::paths::Dirs;
use crate::pulls::cache::{self, Part, PartData, Saved};
use crate::pulls::send::{PrContext, PrFacts, SendAction};
use crate::rex::ids::BlockId;
use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEvent, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

pub trait Screen {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect>;
    /// Text pasted into the terminal, which arrives whole rather than as
    /// keys, so a newline in it doesn't submit anything.
    fn paste(&mut self, _text: &str) -> Vec<Effect> {
        vec![]
    }
    /// A background job this screen asked for has finished.
    fn done(&mut self, done: &Done) -> Vec<Effect>;
    fn draw(&self, frame: &mut Frame, area: Rect, now: jiff::Timestamp);
    /// What the status bar says when there's no message.
    fn status(&self, now: jiff::Timestamp) -> Line<'static>;
    fn keys(&self) -> Line<'static>;
    /// Called every tick, for a screen that runs work of its own (the
    /// send box gathers and delivers off the UI thread).
    fn poll(&mut self) -> Vec<Effect> {
        Vec::new()
    }
    /// A control request to ask an agent about what's selected (⇧⌘A);
    /// `None` when this screen has nothing to ask about.
    fn ask(&mut self) -> Option<Vec<Effect>> {
        None
    }
    /// The time this screen asked for with `Effect::WakeIn` has come.
    fn wake(&mut self) -> Vec<Effect> {
        Vec::new()
    }
}

pub type Opener = Box<dyn FnOnce(&Dirs) -> Result<Vec<Effect>> + Send>;

pub enum Effect {
    Fetch(Job),
    OpenBrowser(String),
    Copy {
        text: String,
        what: String,
    },
    /// A message in the status bar for a few seconds.
    Say(String),
    /// A failure, in the status bar for longer and in red.
    Warn(String),
    Push(Box<dyn Screen>),
    /// Effects that need HemLock's dirs to work out, such as a screen that
    /// reads the config.
    Open(Opener),
    /// Replaces the whole stack, as a control request does.
    Replace(Box<dyn Screen>),
    Pop,
    Quit,
    /// Calls the top screen's `wake` after this long. A later `WakeIn`
    /// replaces it, and a screen pushed or popped drops it.
    WakeIn(Duration),
}

impl std::fmt::Debug for Effect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Effect::Fetch(job) => write!(f, "Fetch({job:?})"),
            Effect::OpenBrowser(url) => write!(f, "OpenBrowser({url})"),
            Effect::Copy { text, what } => write!(f, "Copy({what}: {text})"),
            Effect::Say(text) => write!(f, "Say({text})"),
            Effect::Warn(text) => write!(f, "Warn({text})"),
            Effect::Push(_) => f.write_str("Push(..)"),
            Effect::Open(_) => f.write_str("Open(..)"),
            Effect::Replace(_) => f.write_str("Replace(..)"),
            Effect::Pop => f.write_str("Pop"),
            Effect::Quit => f.write_str("Quit"),
            Effect::WakeIn(after) => write!(f, "WakeIn({after:?})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// The cached listing at once, if there is one, then a fresh one.
    List {
        scope: Scope,
        state: ItemState,
        kind: Kind,
    },
    /// The saved copy at once, if there is one, then a fresh one. Asking
    /// again while one runs joins it.
    Detail(ItemRef),
    Threads(ItemRef),
    Checks(ItemRef),
    /// A page's parts fetched into the cache, so opening it paints at once.
    /// One item at a time, and none while the copy in memory is fresh.
    ReadAhead {
        item: ItemRef,
        kind: Kind,
    },
    Log {
        item: ItemRef,
        job: u64,
    },
    Act {
        item: ItemRef,
        action: Action,
    },
    /// What a send-to-agent action's text needs from the PR.
    SendContext {
        pr: PrFacts,
        action: SendAction,
    },
    Diff(crate::diff::Job),
}

impl Job {
    /// The page part this job fetches, if it fetches one.
    fn page(&self) -> Option<(&ItemRef, Part)> {
        match self {
            Job::Detail(item) => Some((item, Part::Detail)),
            Job::Threads(item) => Some((item, Part::Threads)),
            Job::Checks(item) => Some((item, Part::Checks)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Listing {
        scope: Scope,
        state: ItemState,
        kind: Kind,
        /// From the cache or a quick first call, with the full listing
        /// still to come.
        provisional: bool,
        result: Result<Listing, ForgeError>,
    },
    Detail {
        item: ItemRef,
        result: Result<Detail, ForgeError>,
    },
    Threads {
        item: ItemRef,
        result: Result<Vec<Thread>, ForgeError>,
    },
    Checks {
        item: ItemRef,
        result: Result<Vec<CheckGroup>, ForgeError>,
    },
    /// A page part as fetched before, painted while the fresh one loads;
    /// its `Detail`, `Threads` or `Checks` follows.
    Saved {
        item: ItemRef,
        saved: Saved,
    },
    Log {
        item: ItemRef,
        job: u64,
        result: Result<String, ForgeError>,
    },
    Acted {
        item: ItemRef,
        action: Action,
        result: Result<(), ForgeError>,
    },
    /// For `action`, so a menu takes only the result of what it asked.
    SendContext {
        item: ItemRef,
        action: SendAction,
        result: Result<PrContext, ForgeError>,
    },
    Diff(crate::diff::Done),
}

impl Done {
    /// A fetched page part: its item and part, and what came if it did.
    fn page(&self) -> Option<(&ItemRef, Part, Option<PartData>)> {
        match self {
            Done::Detail { item, result } => Some((
                item,
                Part::Detail,
                result.clone().ok().map(|d| PartData::Detail(Box::new(d))),
            )),
            Done::Threads { item, result } => Some((
                item,
                Part::Threads,
                result.clone().ok().map(PartData::Threads),
            )),
            Done::Checks { item, result } => Some((
                item,
                Part::Checks,
                result.clone().ok().map(PartData::Checks),
            )),
            _ => None,
        }
    }
}

/// Does a job's work on the host. A listing's cache is `App::start`'s.
fn work(forge: &dyn Forge, job: Job) -> Done {
    match job {
        Job::List { scope, state, kind } => Done::Listing {
            result: forge.list(&scope, state, kind, Depth::Full),
            scope,
            state,
            kind,
            provisional: false,
        },
        Job::Detail(item) => Done::Detail {
            result: forge.detail(&item),
            item,
        },
        Job::Threads(item) => Done::Threads {
            result: forge.threads(&item),
            item,
        },
        Job::Checks(item) => Done::Checks {
            result: forge.checks(&item),
            item,
        },
        Job::Log { item, job } => Done::Log {
            result: forge.job_log(&item, job),
            item,
            job,
        },
        Job::Act { item, action } => Done::Acted {
            result: forge.act(&item, &action),
            item,
            action,
        },
        Job::SendContext { pr, action } => Done::SendContext {
            result: crate::pulls::send::context(forge, &pr, &action),
            item: pr.item,
            action,
        },
        Job::Diff(_) => unreachable!("App::start runs diff jobs on diff's own threads"),
        Job::ReadAhead { .. } => unreachable!("App::start splits a read-ahead into its parts"),
    }
}

/// What the app needs from outside: the host, HemLock's dirs, and how to
/// turn a control request's arguments into effects.
pub struct Env {
    pub forge: Arc<dyn Forge>,
    pub dirs: Dirs,
    pub open: fn(&[String]) -> Result<Vec<Effect>>,
    /// The Rex pane this runs in; a control socket listens while it does.
    pub block: Option<BlockId>,
}

enum Msg {
    Input(Event),
    Done(Box<Done>),
    Control(Incoming),
}

struct App {
    stack: Vec<Box<dyn Screen>>,
    message: Option<Message>,
    tx: Sender<Msg>,
    env: Env,
    /// Pages' parts as last fetched, this run's and earlier runs'.
    pages: cache::Pages,
    /// Page parts being fetched; asking for one again joins the fetch.
    fetching: HashSet<(ItemRef, Part)>,
    ahead: ReadAhead,
    /// When to call the top screen's `wake`.
    wake: Option<Instant>,
}

/// Read-ahead runs one item at a time, so resting on row after row costs
/// one fetch at once, and the latest rest is the one read next.
#[derive(Default)]
struct ReadAhead {
    running: Option<ItemRef>,
    next: Option<(ItemRef, Kind)>,
}

/// A copy in memory younger than this isn't read ahead again. Opening a
/// page refreshes it anyway, so this only bounds how old the instant paint
/// may be; within half a minute it nearly always matches what the refresh
/// brings, and moving up and down the list asks gh for a row at most twice
/// a minute (three GraphQL calls each) instead of on every rest.
const READ_AHEAD_FRESH: jiff::SignedDuration = jiff::SignedDuration::from_secs(30);

struct Message {
    text: String,
    warn: bool,
    at: Instant,
}

impl Message {
    fn expired(&self) -> bool {
        let shown_for = if self.warn {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(4)
        };
        self.at.elapsed() > shown_for
    }
}

/// The longest the loop waits before redrawing when nothing happens.
const TICK: Duration = Duration::from_millis(100);

/// Runs the viewer on `screen` until a screen quits or the stack empties.
pub fn run(screen: Box<dyn Screen>, effects: Vec<Effect>, env: Env) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let control_tx = tx.clone();
    let server = env.block.as_ref().map(|block| {
        control::serve(
            control::socket_path(&crate::paths::control_dir()?, block),
            move |incoming| drop(control_tx.send(Msg::Control(incoming))),
        )
    });
    let mut app = App::new(screen, env, tx);
    if let Some(Err(err)) = &server {
        app.say(format!("no control socket: {err:#}"));
    }
    let mut terminal = ratatui::try_init()?;
    // The kitty keyboard protocol, where the terminal has it, tells
    // ctrl+enter (ask) and shift+enter from enter.
    let enhanced = ratatui::crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
        && ratatui::crossterm::execute!(
            std::io::stdout(),
            event::PushKeyboardEnhancementFlags(
                event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        )
        .is_ok();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    // Keys come through the channel too, so a finished job paints at once
    // instead of waiting out a poll for input.
    let input_tx = app.tx.clone();
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if input_tx.send(Msg::Input(event)).is_err() {
                break;
            }
        }
    });
    let outcome = app.run_effects(effects).and_then(|go| {
        if go {
            app.event_loop(&mut terminal, &rx)
        } else {
            Ok(())
        }
    });
    if enhanced {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), event::PopKeyboardEnhancementFlags);
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    drop(server);
    outcome
}

impl App {
    fn new(screen: Box<dyn Screen>, env: Env, tx: Sender<Msg>) -> App {
        App {
            stack: vec![screen],
            message: None,
            tx,
            pages: cache::Pages::new(&env.dirs.cache),
            env,
            fetching: HashSet::new(),
            ahead: ReadAhead::default(),
            wake: None,
        }
    }

    fn event_loop(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        rx: &Receiver<Msg>,
    ) -> Result<()> {
        loop {
            let now = jiff::Timestamp::now();
            if self.message.as_ref().is_some_and(Message::expired) {
                self.message = None;
            }
            terminal.draw(|frame| self.draw(frame, now))?;
            let wait = self.wake.map_or(TICK, |at| {
                at.saturating_duration_since(Instant::now()).min(TICK)
            });
            let mut next = rx.recv_timeout(wait).ok();
            while let Some(msg) = next {
                let effects = self.handle(msg);
                if !self.run_effects(effects)? {
                    return Ok(());
                }
                next = rx.try_recv().ok();
            }
            if self.wake.is_some_and(|at| at <= Instant::now()) {
                self.wake = None;
                let woken = self.stack.last_mut().map(|top| top.wake());
                if !self.run_effects(woken.unwrap_or_default())? {
                    return Ok(());
                }
            }
            let polled: Vec<Effect> = self.stack.iter_mut().flat_map(|s| s.poll()).collect();
            if !self.run_effects(polled)? {
                return Ok(());
            }
        }
    }

    fn handle(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self
                .stack
                .last_mut()
                .map(|top| top.key(key))
                .unwrap_or_default(),
            Msg::Input(Event::Paste(text)) => self
                .stack
                .last_mut()
                .map(|top| top.paste(&text))
                .unwrap_or_default(),
            Msg::Input(_) => Vec::new(),
            Msg::Done(done) => {
                self.landed(&done);
                self.deliver(&done)
            }
            Msg::Control(Incoming { request, reply }) => {
                let answer = match request {
                    Request::Open(args) => (self.env.open)(&args).map_err(|err| format!("{err:#}")),
                    Request::Ask => {
                        self.stack
                            .last_mut()
                            .and_then(|top| top.ask())
                            .ok_or_else(|| {
                                "this view has nothing to ask about; open hl diff".to_owned()
                            })
                    }
                };
                match answer {
                    Ok(effects) => {
                        let _ = reply.send(Ok(()));
                        effects
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        Vec::new()
                    }
                }
            }
        }
    }

    /// Carries out effects in order. `false` once the viewer should exit.
    fn run_effects(&mut self, effects: Vec<Effect>) -> Result<bool> {
        let mut queue: std::collections::VecDeque<Effect> = effects.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Fetch(job) => queue.extend(self.start(job)),
                Effect::OpenBrowser(url) => match open_browser(&url) {
                    Ok(()) => self.say(format!("Opened {url}")),
                    Err(err) => self.say(format!("Couldn't open a browser: {err:#}")),
                },
                Effect::Copy { text, what } => match crate::clipboard::copy(&text) {
                    Ok(()) if text.contains('\n') => self.say(format!("Copied {what}")),
                    Ok(()) => self.say(format!("Copied {what}: {text}")),
                    Err(err) => self.say(format!("Couldn't copy: {err:#}")),
                },
                Effect::Say(text) => self.say(text),
                Effect::Warn(text) => self.warn(text),
                Effect::Push(screen) => {
                    self.wake = None;
                    self.stack.push(screen);
                }
                Effect::Open(open) => match open(&self.env.dirs) {
                    Ok(effects) => queue.extend(effects),
                    Err(err) => self.warn(format!("{err:#}")),
                },
                Effect::Replace(screen) => {
                    self.wake = None;
                    self.stack = vec![screen];
                }
                Effect::Pop => {
                    self.wake = None;
                    self.stack.pop();
                }
                Effect::Quit => return Ok(false),
                Effect::WakeIn(after) => self.wake = Some(Instant::now() + after),
            }
            if self.stack.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Starts a background job. A cached listing or page part is read
    /// here, before the next frame, so it paints at once. With no cache, a
    /// PR listing also makes a quick call, whose rows paint while the full
    /// one runs.
    fn start(&mut self, job: Job) -> Vec<Effect> {
        match job {
            Job::Diff(job) => {
                let tx = self.tx.clone();
                crate::diff::start(job, self.env.forge.clone(), move |done| {
                    tx.send(Msg::Done(Box::new(Done::Diff(done)))).is_ok()
                });
                return Vec::new();
            }
            Job::ReadAhead { item, kind } => {
                self.read_ahead(item, kind);
                return Vec::new();
            }
            _ => {}
        }
        let mut effects = Vec::new();
        if let Some((item, part)) = job.page() {
            let (item, saved) = (item.clone(), self.pages.get(item, part));
            if let Some(saved) = saved {
                let done = Done::Saved {
                    item: item.clone(),
                    saved,
                };
                self.landed(&done);
                effects.extend(self.deliver(&done));
            }
            if !self.fetching.insert((item, part)) {
                return effects;
            }
        }
        if let Job::List { scope, state, kind } = &job {
            match cache::load(&self.env.dirs.cache, scope, *state, *kind) {
                Some(listing) => {
                    let done = Done::Listing {
                        scope: scope.clone(),
                        state: *state,
                        kind: *kind,
                        provisional: true,
                        result: Ok(listing),
                    };
                    for screen in &mut self.stack {
                        effects.extend(screen.done(&done));
                    }
                }
                None if *kind == Kind::Prs => {
                    let (forge, tx) = (self.env.forge.clone(), self.tx.clone());
                    let (scope, state, kind) = (scope.clone(), *state, *kind);
                    std::thread::spawn(move || {
                        if let Ok(listing) = forge.list(&scope, state, kind, Depth::Quick) {
                            let _ = tx.send(Msg::Done(Box::new(Done::Listing {
                                scope,
                                state,
                                kind,
                                provisional: true,
                                result: Ok(listing),
                            })));
                        }
                    });
                }
                None => {}
            }
        }
        self.spawn(job);
        effects
    }

    /// Runs `job` on a thread of its own, saving what it brought to the
    /// cache there.
    fn spawn(&self, job: Job) {
        let forge = self.env.forge.clone();
        let cache_dir = self.env.dirs.cache.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let done = work(forge.as_ref(), job);
            if let Done::Listing {
                result: Ok(listing),
                ..
            } = &done
            {
                let _ = cache::store(&cache_dir, listing);
            }
            if let Some((item, _, Some(data))) = done.page() {
                let _ = cache::store_part(&cache_dir, item, jiff::Timestamp::now(), &data);
            }
            let _ = tx.send(Msg::Done(Box::new(done)));
        });
    }

    fn deliver(&mut self, done: &Done) -> Vec<Effect> {
        self.stack
            .iter_mut()
            .flat_map(|screen| screen.done(done))
            .collect()
    }

    /// Keeps the app's own books on a finished job, before any screen sees
    /// it: what's fetching, the page cache, the read-ahead queue.
    fn landed(&mut self, done: &Done) {
        match done {
            Done::Acted {
                item,
                result: Ok(()),
                ..
            } => {
                // The item changed: no copy of it is current, and a fetch
                // already running may bring it as it was.
                self.pages.forget(item);
                self.fetching.retain(|(have, _)| have != item);
            }
            Done::Saved { saved, .. } => {
                if let PartData::Detail(detail) = &saved.data {
                    self.detail_known(detail);
                }
            }
            _ => {
                let Some((item, part, data)) = done.page() else {
                    return;
                };
                self.fetching.remove(&(item.clone(), part));
                if let Some(data) = data {
                    if let PartData::Detail(detail) = &data {
                        self.detail_known(detail);
                    }
                    self.pages.remember(item, jiff::Timestamp::now(), data);
                }
                self.read_ahead_next();
            }
        }
    }

    /// Every PR or issue page's `Detail` passes here as it lands, saved or
    /// fresh, opened or read ahead, so this is where its head commit
    /// (`PrDetail::head_oid`) is first known. A prefetch keyed by the head,
    /// such as the PR's patch for its diff, starts here.
    fn detail_known(&mut self, _detail: &Detail) {}

    /// Fetches `item`'s page parts into the cache, unless the copy in
    /// memory is fresh. While another item is read ahead, `item` waits
    /// for it, replacing any item already waiting.
    fn read_ahead(&mut self, item: ItemRef, kind: Kind) {
        let jobs = crate::pulls::detail::page_jobs(&item, Some(kind == Kind::Prs));
        let now = jiff::Timestamp::now();
        let fresh = jobs
            .iter()
            .filter_map(Job::page)
            .all(|(item, part)| self.pages.fresh(item, part, now, READ_AHEAD_FRESH));
        if fresh {
            return;
        }
        if self.ahead.running.is_some() {
            self.ahead.next = Some((item, kind));
            return;
        }
        self.ahead.running = Some(item);
        for job in jobs {
            if let Some((item, part)) = job.page()
                && self.fetching.insert((item.clone(), part))
            {
                self.spawn(job);
            }
        }
    }

    /// Starts the waiting read-ahead once the running one's parts are in.
    fn read_ahead_next(&mut self) {
        let running = self.ahead.running.as_ref();
        if running.is_some_and(|item| self.fetching.iter().any(|(have, _)| have == item)) {
            return;
        }
        self.ahead.running = None;
        if let Some((item, kind)) = self.ahead.next.take() {
            self.read_ahead(item, kind);
        }
    }

    fn say(&mut self, text: String) {
        self.message = Some(Message {
            text,
            warn: false,
            at: Instant::now(),
        });
    }

    fn warn(&mut self, text: String) {
        self.message = Some(Message {
            text,
            warn: true,
            at: Instant::now(),
        });
    }

    fn draw(&self, frame: &mut Frame, now: jiff::Timestamp) {
        let Some(top) = self.stack.last() else {
            return;
        };
        let status_line = match &self.message {
            Some(Message {
                text, warn: true, ..
            }) => Line::from(format!(" {text}")).fg(Color::Red),
            Some(Message { text, .. }) => Line::from(format!(" {text}")).fg(Color::Cyan),
            None => top.status(now),
        };
        let width = usize::from(frame.area().width.max(1));
        let rows = status_line.width().div_ceil(width).clamp(1, 3) as u16;
        let [body, status, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(rows),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        top.draw(frame, body, now);
        frame.render_widget(
            Paragraph::new(status_line).wrap(Wrap { trim: false }),
            status,
        );
        frame.render_widget(top.keys(), footer);
    }
}

pub fn open_browser(url: &str) -> Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let status = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    anyhow::ensure!(status.success(), "{opener} exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::fake::Fake;
    use crate::forge::github::GitHub;
    use crate::forge::github::gh::Gh;
    use crate::forge::github::gh::fixture::Replay;
    use crate::pulls::detail::Detail as Page;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::Path;

    fn item(number: u64) -> ItemRef {
        ItemRef {
            repo: "cli/cli".parse().unwrap(),
            number,
        }
    }

    /// cli/cli#15111 as recorded, titled "Mention existing branch when…".
    fn detail() -> Detail {
        GitHub::with(Gh::with(Box::new(Arc::new(Replay::file("detail-pr.json")))))
            .detail(&item(15111))
            .unwrap()
    }

    struct Idle;

    impl Screen for Idle {
        fn key(&mut self, _: KeyEvent) -> Vec<Effect> {
            vec![]
        }
        fn done(&mut self, _: &Done) -> Vec<Effect> {
            vec![]
        }
        fn draw(&self, _: &mut Frame, _: Rect, _: jiff::Timestamp) {}
        fn status(&self, _: jiff::Timestamp) -> Line<'static> {
            Line::default()
        }
        fn keys(&self) -> Line<'static> {
            Line::default()
        }
    }

    fn app(home: &Path, fake: &Arc<Fake>) -> (App, Receiver<Msg>) {
        let (tx, rx) = mpsc::channel();
        let env = Env {
            forge: fake.clone(),
            dirs: Dirs {
                config_file: home.join("config.toml"),
                prompts: home.join("prompts"),
                usage_file: home.join("usage.json"),
                cache: home.join("cache"),
                state: home.join("state"),
            },
            open: |_| Ok(vec![]),
            block: None,
        };
        (App::new(Box::new(Idle), env, tx), rx)
    }

    fn open(app: &mut App, number: u64) {
        let (page, effects) = Page::new(item(number), None, None, false);
        let mut all = vec![Effect::Push(Box::new(page))];
        all.extend(effects);
        assert!(app.run_effects(all).unwrap());
    }

    /// Hands the app the next `count` finished jobs, as the loop does.
    fn pump(app: &mut App, rx: &Receiver<Msg>, count: usize) {
        for _ in 0..count {
            let msg = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a job finished");
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
    }

    fn nothing_more(rx: &Receiver<Msg>) -> bool {
        rx.recv_timeout(Duration::from_millis(200)).is_err()
    }

    fn shown(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| app.draw(frame, jiff::Timestamp::now()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..30)
            .map(|y| {
                (0..100)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn asked(fake: &Fake) -> Vec<String> {
        let mut asked = fake.asked.lock().unwrap().clone();
        asked.sort();
        asked
    }

    fn save_page(home: &Path, number: u64, title: &str) {
        let mut saved = detail();
        saved.title = title.to_owned();
        let fetched = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5);
        let cache = home.join("cache");
        for data in [
            PartData::Detail(Box::new(saved)),
            PartData::Threads(vec![]),
            PartData::Checks(vec![]),
        ] {
            cache::store_part(&cache, &item(number), fetched, &data).unwrap();
        }
    }

    #[test]
    fn a_page_paints_its_saved_copy_before_gh_answers_then_the_fresh_one() {
        let home = tempfile::tempdir().unwrap();
        save_page(home.path(), 7, "The saved title");
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);

        open(&mut app, 7);
        let first = shown(&app);
        assert!(first.contains("The saved title"), "{first}");
        assert!(
            first.contains("Refreshing… showing the copy saved 5m ago"),
            "{first}"
        );

        pump(&mut app, &rx, 3);
        let fresh = shown(&app);
        assert!(fresh.contains("Mention existing branch"), "{fresh}");
        assert!(!fresh.contains("Refreshing"), "{fresh}");
        let later = cache::Pages::new(&home.path().join("cache")).get(&item(7), Part::Detail);
        assert!(
            matches!(later, Some(Saved { data: PartData::Detail(d), .. }) if d.title.starts_with("Mention existing branch")),
            "the fresh copy is saved for the next run"
        );
    }

    #[test]
    fn a_failed_refresh_leaves_the_saved_copy_up_and_says_why() {
        let home = tempfile::tempdir().unwrap();
        save_page(home.path(), 7, "The saved title");
        let fake = Arc::new(Fake::default());
        let (mut app, rx) = app(home.path(), &fake);

        open(&mut app, 7);
        pump(&mut app, &rx, 3);
        let after = shown(&app);
        assert!(after.contains("The saved title"), "{after}");
        assert!(
            after.contains(
                "Couldn't refresh cli/cli#7: the fake forge has no detail · showing the copy saved 5m ago"
            ),
            "{after}"
        );
    }

    #[test]
    fn a_read_ahead_fills_the_cache_so_the_page_paints_at_once() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let read_ahead = |number| {
            vec![Effect::Fetch(Job::ReadAhead {
                item: item(number),
                kind: Kind::Prs,
            })]
        };

        app.run_effects(read_ahead(7)).unwrap();
        pump(&mut app, &rx, 3);
        assert_eq!(asked(&fake), ["checks #7", "detail #7", "threads #7"]);

        app.run_effects(read_ahead(7)).unwrap();
        assert!(nothing_more(&rx), "a fresh copy isn't read again");

        open(&mut app, 7);
        let first = shown(&app);
        assert!(first.contains("Mention existing branch"), "{first}");
        assert!(first.contains("Refreshing"), "and it still refreshes");
    }

    #[test]
    fn read_ahead_runs_one_item_at_a_time_and_the_latest_rest_goes_next() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        for number in [1, 2, 3] {
            app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
                item: item(number),
                kind: Kind::Prs,
            })])
            .unwrap();
        }
        pump(&mut app, &rx, 6);
        assert!(nothing_more(&rx));
        let order: Vec<String> = fake.asked.lock().unwrap().clone();
        let numbers: Vec<&str> = order.iter().map(|a| &a[a.len() - 2..]).collect();
        assert_eq!(
            numbers,
            ["#1", "#1", "#1", "#3", "#3", "#3"],
            "3 starts once 1 is in, and 2, passed over while 1 ran, never does"
        );
    }

    #[test]
    fn opening_a_page_joins_its_read_ahead_under_way() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
            item: item(7),
            kind: Kind::Prs,
        })])
        .unwrap();
        open(&mut app, 7);
        pump(&mut app, &rx, 3);
        assert!(nothing_more(&rx), "no second fetch");
        assert_eq!(asked(&fake).len(), 3);
        let page = shown(&app);
        assert!(page.contains("Mention existing branch") && !page.contains("Loading"));
    }

    #[test]
    fn an_action_forgets_the_items_saved_copies() {
        let home = tempfile::tempdir().unwrap();
        save_page(home.path(), 7, "The saved title");
        save_page(home.path(), 8, "Another");
        let fake = Arc::new(Fake::default());
        let (mut app, _rx) = app(home.path(), &fake);
        assert!(app.pages.get(&item(7), Part::Detail).is_some());

        let effects = app.handle(Msg::Done(Box::new(Done::Acted {
            item: item(7),
            action: Action::Close,
            result: Ok(()),
        })));
        app.run_effects(effects).unwrap();
        assert_eq!(app.pages.get(&item(7), Part::Detail), None);
        let disk = cache::Pages::new(&home.path().join("cache"));
        let mut disk = disk;
        assert_eq!(disk.get(&item(7), Part::Detail), None);
        assert!(disk.get(&item(8), Part::Detail).is_some());
    }

    #[test]
    fn a_wake_is_dropped_when_the_screen_under_it_changes() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _rx) = app(home.path(), &Arc::new(Fake::default()));
        app.run_effects(vec![Effect::WakeIn(Duration::from_millis(150))])
            .unwrap();
        assert!(app.wake.is_some());
        app.run_effects(vec![Effect::Push(Box::new(Idle))]).unwrap();
        assert!(app.wake.is_none());
    }
}

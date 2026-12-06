//! The viewer: a stack of screens, the effects they ask for, background
//! jobs, and the loop that ties keys, jobs and control requests together.
//!
//! Screens hold plain state. A key or a finished job goes in, effects come
//! out, and only this file acts on them, so screens test without a
//! terminal, `gh` or Rex.

use super::control::{self, Incoming, Request};
use super::design::{Design, Keys};
use super::line;
use crate::agent::gather::{Origin, PrOrigin};
use crate::agent::sendbox::{Mode, SendBox};
use crate::dev::preview::Preview;
use crate::forge::spend::{Ledger, SOFT_CAP};
use crate::forge::{
    Action, CheckGroup, Depth, Detail, DetailKind, Forge, ForgeError, ItemRef, ItemState,
    ItemThreads, JobAnswer, JobLog, Kind, Listing, PrHead, Scope, Thread,
};
use crate::paths::Dirs;
use crate::pulls::cache::{self, Epoch, Part, PartData, Saved};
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
use std::collections::{HashMap, HashSet};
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
    fn draw(&self, frame: &mut Frame, area: Rect, paint: Paint);
    /// What the status bar says when there's no message.
    fn status(&self, paint: Paint) -> Line<'static>;
    fn keys(&self) -> Line<'static>;
    /// Called every tick, for a screen that runs work of its own (the
    /// send box gathers and delivers off the UI thread).
    fn poll(&mut self) -> Vec<Effect> {
        Vec::new()
    }
    /// A control request to ask an agent about what's selected (⇧⌘A),
    /// with the question when Rex's palette carried one; why not, for Rex
    /// to show, when this screen can't ask about anything now.
    fn ask(&mut self, _question: Option<&str>) -> Result<Vec<Effect>, String> {
        Err(NOTHING_TO_ASK.to_owned())
    }
    /// The time this screen asked for with `Effect::WakeIn` has come.
    fn wake(&mut self) -> Vec<Effect> {
        Vec::new()
    }
    /// Told before each wake whether work nobody asked for holds: HemLock
    /// has spent `forge::spend::SOFT_CAP` GraphQL points this hour. A
    /// screen that refreshes by itself stretches its waits to their
    /// longest while it does.
    fn background(&mut self, _held: bool) {}
    /// Reads like a page, so it and its status and key lines draw in the
    /// centred page column ([`Design::width`]) rather than across a wide
    /// pane.
    fn page(&self) -> bool {
        false
    }
}

/// What a frame is drawn with besides the screen's own state.
#[derive(Debug, Clone, Copy)]
pub struct Paint {
    pub now: jiff::Timestamp,
    pub design: Design,
}

impl Paint {
    /// The shipped design at `now`.
    pub fn at(now: jiff::Timestamp) -> Paint {
        Paint {
            now,
            design: Design::default(),
        }
    }
}

/// The hints a short key line keeps before `? keys`.
const SHORT_KEYS: usize = 4;

/// `area` narrowed to `width` and centred; all of it when narrower.
fn page_column(area: Rect, width: u16) -> Rect {
    let width = area.width.min(width);
    Rect {
        x: area.x + (area.width - width) / 2,
        width,
        ..area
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
    /// Goes back to the screen beneath and presses `key` there, as a PR's
    /// diff hands the PR its tab keys.
    PopKey(KeyEvent),
    Quit,
    /// Calls this screen's `wake` after this long, or once it's back on
    /// top if another screen covers it then. A later `WakeIn` from the same
    /// screen replaces it.
    WakeIn(Duration),
    /// Asks for the item's current page: fetches of it already running are
    /// stale, and the page jobs that follow don't join them.
    Renew(ItemRef),
    /// Opens a send to an agent, unless sending is off.
    ToAgent(ToAgent),
}

/// A send to an agent that a screen asks for. Only the viewer opens one,
/// with its own dirs, so a viewer that can't send (the design preview)
/// refuses them all in one place.
#[derive(Debug)]
pub enum ToAgent {
    /// The send menu for a PR.
    Menu(PrFacts),
    /// The send box for `text` about `pr`, from this directory and pane.
    Pr {
        pr: PrOrigin,
        text: String,
        title: String,
    },
    /// Diff comments `ids` of the review `key`, as `text` (one comment,
    /// or `what`, such as a review), straight to the agent HemLock picks
    /// for `origin`, with no box: the viewer records where they went in
    /// the review's file, so their dots show it.
    Comment {
        origin: Box<Origin>,
        text: String,
        key: String,
        ids: Vec<crate::diff::comments::CommentId>,
        what: String,
    },
}

/// What a control request to ask gets from a view with nothing to ask
/// about.
const NOTHING_TO_ASK: &str = "this view has nothing to ask about; open hl diff";

/// What the design preview says to every send.
pub const SENDING_OFF: &str = "Sending is off in the preview";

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
            Effect::PopKey(key) => write!(f, "PopKey({:?})", key.code),
            Effect::Quit => f.write_str("Quit"),
            Effect::WakeIn(after) => write!(f, "WakeIn({after:?})"),
            Effect::Renew(item) => write!(f, "Renew({item})"),
            Effect::ToAgent(to) => write!(f, "ToAgent({to:?})"),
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
    /// again while one runs joins it, unless `Effect::Renew` came between.
    /// A PR's review threads come in the same call, and their saved copy
    /// with the item's.
    Detail(ItemRef),
    Checks(ItemRef),
    /// A page's parts fetched into the cache, so opening it paints at once.
    /// One item at a time, and none while a fresh copy is at hand, in
    /// memory or on disk. One still running after `READ_AHEAD_GIVE_UP` no
    /// longer holds up the next.
    ReadAhead {
        item: ItemRef,
        kind: Kind,
    },
    Log {
        item: ItemRef,
        job: u64,
    },
    /// An Actions job's state and steps, asked for with the tag of the
    /// last answer. A finished job's kept steps are used, with no call.
    Steps {
        item: ItemRef,
        job: u64,
        etag: Option<String>,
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
    /// The page part this job fetches, if it fetches one: a second ask
    /// joins it by this part. A `Detail` brings a PR's threads too.
    fn page(&self) -> Option<(&ItemRef, Part)> {
        match self {
            Job::Detail(item) => Some((item, Part::Detail)),
            Job::Checks(item) => Some((item, Part::Checks)),
            _ => None,
        }
    }

    /// What the job reports when it couldn't run to the end, so whatever
    /// waits on it (a page, an action, the read-ahead) stops waiting.
    fn failed(self, err: ForgeError) -> Vec<Done> {
        let done = match self {
            Job::List { scope, state, kind } => Done::Listing {
                scope,
                state,
                kind,
                provisional: false,
                result: Err(err),
            },
            Job::Detail(item) => return detail_done(item, Err(err)),
            Job::Checks(item) => Done::Checks {
                item,
                result: Err(err),
            },
            Job::Log { item, job } => Done::Log {
                item,
                job,
                result: Err(err),
            },
            Job::Steps { item, job, .. } => Done::Steps {
                item,
                job,
                result: Err(err),
            },
            Job::Act { item, action } => Done::Acted {
                item,
                action,
                result: Err(err),
            },
            Job::SendContext { pr, action } => Done::SendContext {
                item: pr.item,
                action,
                result: Err(err),
            },
            Job::Diff(_) | Job::ReadAhead { .. } => {
                unreachable!("App::start runs diff jobs and read-aheads apart")
            }
        };
        vec![done]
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
        result: Result<JobLog, ForgeError>,
    },
    Steps {
        item: ItemRef,
        job: u64,
        result: Result<JobAnswer, ForgeError>,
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

/// What a `Detail` job brings: a PR's threads, then the item, whose landing
/// ends the fetch, so the threads are kept by then. The item's failure
/// fails both, since a page that may be a PR waits on its threads; the
/// threads' own fails them alone.
fn detail_done(item: ItemRef, result: Result<(Detail, ItemThreads), ForgeError>) -> Vec<Done> {
    match result {
        Ok((detail, threads)) => threads
            .map(|result| Done::Threads {
                item: item.clone(),
                result,
            })
            .into_iter()
            .chain([Done::Detail {
                item,
                result: Ok(detail),
            }])
            .collect(),
        Err(err) => vec![
            Done::Threads {
                item: item.clone(),
                result: Err(err.clone()),
            },
            Done::Detail {
                item,
                result: Err(err),
            },
        ],
    }
}

/// Does a job's work on the host. A listing's cache is `App::start`'s.
fn work(forge: &dyn Forge, job: Job) -> Vec<Done> {
    let done = match job {
        Job::List { scope, state, kind } => Done::Listing {
            result: forge.list(&scope, state, kind, Depth::Full),
            scope,
            state,
            kind,
            provisional: false,
        },
        Job::Detail(item) => {
            let result = forge.detail(&item);
            return detail_done(item, result);
        }
        Job::Checks(item) => Done::Checks {
            result: forge.checks(&item),
            item,
        },
        Job::Log { item, job } => Done::Log {
            result: forge.job_log(&item, job),
            item,
            job,
        },
        Job::Steps { item, job, etag } => Done::Steps {
            result: forge.job_run(&item, job, etag.as_deref()),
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
    };
    vec![done]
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
    /// A page part's fetch, started in the item's `epoch`.
    Page {
        epoch: Epoch,
        done: Box<Done>,
    },
    /// The patch prefetch that started at this instant has finished, done
    /// or not.
    Prefetched(Instant),
    Control(Incoming),
    /// Diff comments on their way to an agent that HemLock can't pick for
    /// the user: the send box asks, with this plan.
    Pick {
        router: Box<crate::agent::deliver::Router>,
        plan: Box<crate::agent::deliver::Plan>,
        send: CommentSend,
    },
    /// The viewer can't go on, for this reason: it gives the terminal back
    /// and exits with it.
    Fatal(String),
}

/// Diff comments `ids` of the review `key` on their way to an agent, as
/// `text` (one comment, or `what`, such as a review).
#[derive(Clone)]
struct CommentSend {
    key: String,
    ids: Vec<crate::diff::comments::CommentId>,
    what: String,
    text: String,
}

impl CommentSend {
    /// Where they went, for the viewer to record as their state.
    fn delivered(self, result: Result<crate::agent::deliver::Outcome, String>) -> Msg {
        let done = crate::diff::Done::Delivered {
            key: self.key,
            ids: self.ids,
            what: self.what,
            text: self.text,
            result,
        };
        Msg::Done(Box::new(Done::Diff(done)))
    }
}

/// A screen on the stack, and when it asked to be woken.
struct Slot {
    screen: Box<dyn Screen>,
    wake: Option<Instant>,
}

impl Slot {
    fn new(screen: Box<dyn Screen>) -> Slot {
        Slot { screen, wake: None }
    }
}

struct App {
    stack: Vec<Slot>,
    message: Option<Message>,
    tx: Sender<Msg>,
    env: Env,
    /// Pages' parts as last fetched, this run's and earlier runs'.
    pages: cache::Pages,
    /// Page parts being fetched, by the item's one key (`cache::key`),
    /// and the epoch each fetch started in. Asking for one again in the
    /// same epoch joins the fetch, however the item's name is spelled.
    fetching: HashMap<(ItemRef, Part), Epoch>,
    ahead: ReadAhead,
    patches: PatchPrefetch,
    /// HemLock's GraphQL spend this hour, across every HemLock.
    ledger: Ledger,
    /// Until when work nobody asked for holds, as last looked.
    held: Option<jiff::Timestamp>,
    /// The low budgets warned of, by budget and reset, each once.
    warned: HashSet<(String, Option<jiff::Timestamp>)>,
    /// Diff comments on their way to the forge, by review key and comment
    /// id, so one isn't posted twice at once from any screen, and since
    /// when.
    posting: HashMap<(String, crate::diff::comments::CommentId), Posting>,
    /// Diff comments posted this run and their URLs, by review key and
    /// comment id, so one isn't posted again even when its review's file
    /// couldn't record it.
    posted: HashMap<(String, crate::diff::comments::CommentId), String>,
    /// Posts given up on that may still answer, by review key and comment
    /// id. Answers carry no attempt, so while one is out a failure is
    /// taken as its answer and leaves a later attempt's guard standing.
    abandoned: HashMap<(String, crate::diff::comments::CommentId), usize>,
    preview: Option<Preview>,
}

/// A diff comment on its way to the forge.
struct Posting {
    /// Where it's going, as the question before it named it.
    to: String,
    since: Instant,
}

/// gh has no timeout, so a post can hang on a stalled network. One with
/// no answer after this long is given up on: the user is told its outcome
/// is unknown, and `p` may post it again. It's never retried by itself,
/// since a second copy of a comment is worse than none.
const POST_GIVE_UP: Duration = Duration::from_secs(60);

/// Read-ahead runs one item at a time, so resting on row after row costs
/// one fetch at once, and the latest rest is the one read next.
#[derive(Default)]
struct ReadAhead {
    /// The item being read, and since when.
    running: Option<(ItemRef, Instant)>,
    next: Option<(ItemRef, Kind)>,
}

/// A PR's patch is fetched ahead once an opened page's `Detail` is (not a
/// read-ahead's), so its Code tab paints with no network. One runs at a time, so reading pages ahead
/// row after row costs one at once, and the latest asked waits for it,
/// replacing any earlier one waiting. None runs twice for an item at one
/// head in a run, whether it kept the patch or failed: a failure says
/// nothing, and the diff fetches its patch itself when opened.
#[derive(Default)]
struct PatchPrefetch {
    /// When the running one started.
    running: Option<Instant>,
    next: Option<(ItemRef, PrHead)>,
    /// Each item and head oid started this run.
    started: HashSet<(ItemRef, String)>,
    /// The items (by cache key) whose page was opened this run. Only
    /// their patches are fetched ahead: a page shown for 3 s paints its
    /// Code tab as fast from a patch fetched as it opened as from one
    /// fetched from the list (measured 2026-12-06, cli/cli#14373 and
    /// #15250), and fetching one for every row rested on cost 2 points
    /// and a REST request each, 57 of the 155 points of scrolling 30 rows.
    opened: HashSet<ItemRef>,
}

/// A prefetch running this long no longer holds up the next, as with
/// `READ_AHEAD_GIVE_UP`. A 252-file PR's patch takes about 2 s to come.
const PREFETCH_GIVE_UP: Duration = Duration::from_secs(30);

/// gh has no timeout of its own, so a call can hang on a stalled network.
/// A read-ahead running this long no longer holds up the next one; a
/// page's fetch takes a second or two, so one this slow isn't coming soon.
/// The hung thread is left to finish or not; what it brings is still kept.
const READ_AHEAD_GIVE_UP: Duration = Duration::from_secs(15);

/// A copy younger than this, in memory or on disk from another HemLock on
/// the same home, isn't read ahead again. Opening a page refreshes it
/// anyway, so this only bounds how old the instant paint may be. Measured
/// 2026-12-06, a copy differed from a fresh read in 0 of 11 tries after
/// 2 min, 1 of 12 after 5 min and 4 of 12 after 30 min, so moving up and
/// down the list asks gh for a row (two GraphQL points) at most every
/// 5 min instead of on every rest.
const READ_AHEAD_FRESH: jiff::SignedDuration = jiff::SignedDuration::from_mins(5);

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
    run_with(screen, effects, env, None)
}

/// [`run`] under the design preview, which takes its keys first, picks
/// the design and has a line under the screen.
pub fn run_preview(
    screen: Box<dyn Screen>,
    effects: Vec<Effect>,
    env: Env,
    preview: Preview,
) -> Result<()> {
    run_with(screen, effects, env, Some(preview))
}

fn run_with(
    screen: Box<dyn Screen>,
    effects: Vec<Effect>,
    env: Env,
    preview: Option<Preview>,
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let control_tx = tx.clone();
    let server = env.block.as_ref().map(|block| {
        control::serve(
            control::socket_path(&crate::paths::control_dir()?, block),
            move |incoming| drop(control_tx.send(Msg::Control(incoming))),
        )
    });
    let mut app = App::new(screen, env, tx);
    app.preview = preview;
    if let Some(Err(err)) = &server {
        app.say(format!("no control socket: {err:#}"));
    }
    let mut terminal = ratatui::try_init()?;
    crate::panics::install();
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
    read_keys(event::read, app.tx.clone());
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

/// Hands each event `read` brings to the loop, on a thread of its own. A
/// viewer that can't read keys can't be used or left, so a read that fails
/// or panics ends it.
fn read_keys(mut read: impl FnMut() -> std::io::Result<Event> + Send + 'static, tx: Sender<Msg>) {
    let crashed = tx.clone();
    crate::panics::spawn(
        move || loop {
            let msg = match read() {
                Ok(event) => Msg::Input(event),
                Err(err) => Msg::Fatal(format!("couldn't read the keyboard: {err}")),
            };
            let fatal = matches!(msg, Msg::Fatal(_));
            if tx.send(msg).is_err() || fatal {
                return;
            }
        },
        move |bug| drop(crashed.send(Msg::Fatal(bug))),
    );
}

impl App {
    fn new(screen: Box<dyn Screen>, env: Env, tx: Sender<Msg>) -> App {
        App {
            stack: vec![Slot::new(screen)],
            message: None,
            tx,
            pages: cache::Pages::new(&env.dirs.cache),
            ledger: Ledger::new(&env.dirs.cache),
            held: None,
            warned: HashSet::new(),
            env,
            fetching: HashMap::new(),
            ahead: ReadAhead::default(),
            patches: PatchPrefetch::default(),
            posting: HashMap::new(),
            abandoned: HashMap::new(),
            posted: HashMap::new(),
            preview: None,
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
            if let Some(preview) = &mut self.preview {
                preview.poll();
            }
            terminal.draw(|frame| self.draw(frame, now))?;
            let wake = self.stack.last().and_then(|top| top.wake);
            let wait = wake.map_or(TICK, |at| {
                at.saturating_duration_since(Instant::now()).min(TICK)
            });
            let mut next = rx.recv_timeout(wait).ok();
            while let Some(msg) = next {
                if let Msg::Fatal(reason) = msg {
                    return Err(anyhow::anyhow!(reason));
                }
                let effects = self.handle(msg);
                if !self.run_effects(effects)? {
                    return Ok(());
                }
                next = rx.try_recv().ok();
            }
            let woken = self.wake_due(Instant::now());
            if !self.run_effects(woken)? {
                return Ok(());
            }
            let given_up = self.give_up_hung(Instant::now());
            if !self.run_effects(given_up)? {
                return Ok(());
            }
            let polled = (0..self.stack.len())
                .flat_map(|depth| self.call(depth, |screen| screen.poll()))
                .collect();
            if !self.run_effects(polled)? {
                return Ok(());
            }
        }
    }

    /// Calls the screen at `depth` and keeps any wake it asks for on its
    /// own slot, so a screen under the top can't take the top's wake, and
    /// its own waits until it's on top again.
    fn call(
        &mut self,
        depth: usize,
        f: impl FnOnce(&mut dyn Screen) -> Vec<Effect>,
    ) -> Vec<Effect> {
        let Some(slot) = self.stack.get_mut(depth) else {
            return Vec::new();
        };
        let mut effects = f(slot.screen.as_mut());
        effects.retain(|effect| match effect {
            Effect::WakeIn(after) => {
                slot.wake = Some(Instant::now() + *after);
                false
            }
            _ => true,
        });
        effects
    }

    fn call_top(&mut self, f: impl FnOnce(&mut dyn Screen) -> Vec<Effect>) -> Vec<Effect> {
        match self.stack.len().checked_sub(1) {
            Some(top) => self.call(top, f),
            None => Vec::new(),
        }
    }

    /// Wakes the top screen if the time it asked for has come by `now`.
    fn wake_due(&mut self, now: Instant) -> Vec<Effect> {
        let Some(top) = self.stack.last_mut() else {
            return Vec::new();
        };
        if !top.wake.is_some_and(|at| at <= now) {
            return Vec::new();
        }
        top.wake = None;
        let held = self.background_held();
        self.call_top(|screen| {
            screen.background(held);
            screen.wake()
        })
    }

    fn handle(&mut self, msg: Msg) -> Vec<Effect> {
        let mut effects = self.handle_msg(msg);
        effects.extend(self.low_note(&effects));
        effects
    }

    /// The status-line warning for a GitHub budget a reply showed under
    /// `spend::LOW`, once per budget and window, unless a screen's own
    /// word is being said now: then it waits for the next message.
    fn low_note(&mut self, effects: &[Effect]) -> Option<Effect> {
        let speaks = effects
            .iter()
            .any(|e| matches!(e, Effect::Say(_) | Effect::Warn(_)));
        let low = self.env.forge.running_low()?;
        if speaks || !self.warned.insert((low.budget.clone(), low.reset)) {
            return None;
        }
        Some(Effect::Warn(low.note()))
    }

    /// Whether work nobody asked for holds now: HemLock's spend this hour,
    /// across every HemLock, is past `spend::SOFT_CAP`. The status line
    /// says so as the hold starts.
    fn background_held(&mut self) -> bool {
        let until = self.ledger.held_until(crate::clock::now());
        if let Some(until) = until
            && self.held.is_none()
        {
            let at = until.to_zoned_datetime(jiff::tz::TimeZone::system());
            self.say(format!(
                "Over {SOFT_CAP} GitHub points this hour: reading ahead paused and checks slowed until {}",
                at.strftime("%H:%M")
            ));
        }
        self.held = until;
        until.is_some()
    }

    fn handle_msg(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                match self.preview.as_mut().and_then(|p| p.key(key)) {
                    Some(effects) => effects,
                    None => self.call_top(|top| top.key(key)),
                }
            }
            Msg::Input(Event::Paste(text)) => self.call_top(|top| top.paste(&text)),
            Msg::Input(_) => Vec::new(),
            Msg::Done(done) => {
                // The app's books first, but its word last, so what it
                // says (a post's URL) isn't covered by a screen's.
                let landed = self.landed(&done);
                let mut effects = self.deliver(&done);
                effects.extend(landed);
                effects
            }
            Msg::Page { epoch, done } => {
                if self.page_landed(epoch, &done) {
                    self.deliver(&done)
                } else {
                    Vec::new()
                }
            }
            Msg::Prefetched(started) => {
                if self.patches.running == Some(started) {
                    self.patches.running = None;
                }
                self.prefetch_next();
                Vec::new()
            }
            // The loop ends on it before it gets here.
            Msg::Fatal(_) => Vec::new(),
            Msg::Pick { router, plan, send } => {
                let title = match send.what.as_str() {
                    "" => "Send the comment to which agent?".to_owned(),
                    what => format!("Send {what} to which agent?"),
                };
                let text = send.text.clone();
                let tx = self.tx.clone();
                let report = Box::new(move |result| drop(tx.send(send.delivered(result))));
                let picker = SendBox::planned(*router, *plan, text, Some(title), Mode::Send, None)
                    .reporting(report);
                vec![Effect::Push(Box::new(picker))]
            }
            Msg::Control(Incoming { request, reply }) => {
                let answer = match request {
                    Request::Open(args) => (self.env.open)(&args).map_err(|err| format!("{err:#}")),
                    Request::Ask(question) => match self.stack.last_mut() {
                        Some(top) => top.screen.ask(question.as_deref()),
                        None => Err(NOTHING_TO_ASK.to_owned()),
                    },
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
                Effect::Push(screen) => self.stack.push(Slot::new(screen)),
                Effect::Open(open) => match open(&self.env.dirs) {
                    Ok(effects) => queue.extend(effects),
                    Err(err) => self.warn(format!("{err:#}")),
                },
                Effect::Replace(screen) => self.stack = vec![Slot::new(screen)],
                Effect::Pop => drop(self.stack.pop()),
                Effect::PopKey(key) => {
                    self.stack.pop();
                    queue.extend(self.call_top(|screen| screen.key(key)));
                }
                Effect::Quit => return Ok(false),
                // From a screen just made (a screen's own calls go through
                // `call`), which is the top one.
                Effect::WakeIn(after) => {
                    if let Some(top) = self.stack.last_mut() {
                        top.wake = Some(Instant::now() + after);
                    }
                }
                Effect::Renew(item) => {
                    self.pages.renew(&item);
                    self.read_ahead_next();
                }
                Effect::ToAgent(to) => match self.to_agent(to) {
                    Ok(effects) => queue.extend(effects),
                    Err(err) => self.warn(format!("{err:#}")),
                },
            }
            if self.stack.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The send menu or box `to` asks for, from the viewer's own dirs. The
    /// design preview sends nothing: it says so instead.
    fn to_agent(&self, to: ToAgent) -> Result<Vec<Effect>> {
        if self.preview.is_some() {
            return Ok(vec![Effect::Say(SENDING_OFF.to_owned())]);
        }
        let dirs = &self.env.dirs;
        let boxed = |origin, text, title, mode| {
            Effect::Push(Box::new(SendBox::new(
                origin,
                text,
                Some(title),
                mode,
                dirs.clone(),
            )))
        };
        Ok(match to {
            ToAgent::Menu(pr) => crate::pulls::sendmenu::open(pr, dirs)?,
            ToAgent::Pr { pr, text, title } => {
                let origin = Origin {
                    pr: Some(pr),
                    ..Origin::here()?
                };
                vec![Effect::Pop, boxed(origin, text, title, Mode::Send)]
            }
            ToAgent::Comment {
                origin,
                text,
                key,
                ids,
                what,
            } => {
                use crate::agent::deliver::{Delivery, Router};
                let (tx, crashed) = (self.tx.clone(), self.tx.clone());
                let send = CommentSend {
                    key,
                    ids,
                    what,
                    text,
                };
                let crash = send.clone();
                let dirs = dirs.clone();
                crate::panics::spawn(
                    move || {
                        let msg = match Router::prepare(*origin, dirs) {
                            Err(err) => send.delivered(Err(format!("{err:#}"))),
                            Ok((router, plan)) => match router.deliver(plan, &send.text) {
                                Delivery::Done(result) => send.delivered(result),
                                Delivery::Pick(router, plan) => Msg::Pick {
                                    router,
                                    plan: Box::new(plan),
                                    send,
                                },
                            },
                        };
                        let _ = tx.send(msg);
                    },
                    move |bug| {
                        let _ = crashed.send(crash.delivered(Err(format!(
                            "{bug}. The text may have gone out: look before sending it again"
                        ))));
                    },
                );
                Vec::new()
            }
        })
    }

    /// Starts a background job. A cached listing or page part is read
    /// here, before the next frame, so it paints at once. With no cache, a
    /// PR listing also makes a quick call, whose rows paint while the full
    /// one runs.
    fn start(&mut self, job: Job) -> Vec<Effect> {
        match job {
            Job::Diff(job) => {
                if let crate::diff::Job::Post { key, id, to, .. } = &job {
                    let at = (key.clone(), *id);
                    if let Some(url) = self.posted.get(&at) {
                        return vec![Effect::Say(format!("Already posted: {url}"))];
                    }
                    if self.posting.contains_key(&at) {
                        // On its way already; the screen said so.
                        return Vec::new();
                    }
                    let since = Instant::now();
                    let to = to.label();
                    self.posting.insert(at, Posting { to, since });
                }
                let tx = self.tx.clone();
                let cache = self.env.dirs.cache.clone();
                crate::diff::start(job, self.env.forge.clone(), cache, move |done| {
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
            let item = item.clone();
            let brings: &[Part] = match part {
                Part::Detail => &[Part::Detail, Part::Threads],
                _ => &[part],
            };
            for &part in brings {
                if let Some(saved) = self.pages.get(&item, part) {
                    let done = Done::Saved {
                        item: item.clone(),
                        saved,
                    };
                    effects.extend(self.deliver(&done));
                }
            }
            self.fetch_page(job, item, part, "screen");
            return effects;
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
                    effects.extend(self.deliver(&done));
                }
                None if *kind == Kind::Prs => {
                    let (forge, tx) = (self.env.forge.clone(), self.tx.clone());
                    let (scope, state, kind) = (scope.clone(), *state, *kind);
                    // The full listing, fetched beside it, says what went
                    // wrong.
                    let nothing = |_| {};
                    crate::panics::spawn(
                        move || {
                            crate::forge::record::set_trigger("list-quick");
                            if let Ok(listing) = forge.list(&scope, state, kind, Depth::Quick) {
                                let _ = tx.send(Msg::Done(Box::new(Done::Listing {
                                    scope,
                                    state,
                                    kind,
                                    provisional: true,
                                    result: Ok(listing),
                                })));
                            }
                        },
                        nothing,
                    );
                }
                None => {}
            }
        }
        self.spawn(job, None, "screen");
        effects
    }

    /// Fetches a page part, unless a fetch of it from this epoch already
    /// runs, which this one joins.
    fn fetch_page(&mut self, job: Job, item: ItemRef, part: Part, trigger: &'static str) {
        let epoch = self.pages.epoch(&item);
        if trigger == "screen" {
            self.patches.opened.insert(cache::key(&item));
        }
        if self.fetching.insert((cache::key(&item), part), epoch) != Some(epoch) {
            self.spawn(job, Some(epoch), trigger);
        }
    }

    /// Runs `job` on a thread of its own, saving what it brought to the
    /// cache there. A page part's fetch carries its `epoch`, and isn't
    /// saved once the item has moved past it. A job that panics reports
    /// the panic as its error, so nothing waits on it forever.
    /// `trigger` names why, for the request record.
    fn spawn(&self, job: Job, epoch: Option<Epoch>, trigger: &'static str) {
        // A page part saved to disk is dated by when its fetch began, on
        // the viewer's clock, so another HemLock can tell whether it came
        // after its own action or `R`.
        let started = crate::clock::now();
        let forge = self.env.forge.clone();
        let cache_dir = self.env.dirs.cache.clone();
        let disk = self.pages.disk();
        let tx = self.tx.clone();
        let (crashed, failed) = (self.tx.clone(), job.clone());
        let msg = move |done: Done| match epoch {
            Some(epoch) => Msg::Page {
                epoch,
                done: Box::new(done),
            },
            None => Msg::Done(Box::new(done)),
        };
        let run = move || {
            crate::forge::record::set_trigger(trigger);
            // A finished job's log never changes, so a kept one is used.
            let kept = match &job {
                Job::Log { item, job: id } => {
                    cache::load_log(&cache_dir, *id).map(|log| Done::Log {
                        item: item.clone(),
                        job: *id,
                        result: Ok(log),
                    })
                }
                Job::Steps { item, job: id, .. } => {
                    cache::load_run(&cache_dir, *id).map(|run| Done::Steps {
                        item: item.clone(),
                        job: *id,
                        result: Ok(JobAnswer::Changed { run, etag: None }),
                    })
                }
                _ => None,
            };
            if let Some(done) = kept {
                let _ = tx.send(msg(done));
                return;
            }
            for done in work(forge.as_ref(), job) {
                if let Done::Log {
                    job,
                    result: Ok(log),
                    ..
                } = &done
                {
                    let _ = cache::store_log(&cache_dir, *job, log);
                }
                if let Done::Steps {
                    job,
                    result: Ok(JobAnswer::Changed { run, .. }),
                    ..
                } = &done
                    && run.outcome.finished()
                {
                    let _ = cache::store_run(&cache_dir, *job, run);
                }
                if let Done::Listing {
                    result: Ok(listing),
                    ..
                } = &done
                {
                    let _ = cache::store(&cache_dir, listing);
                }
                if let Some(epoch) = epoch
                    && let Some((item, _, Some(data))) = done.page()
                {
                    let _ = disk.save(item, epoch, started, &data);
                }
                let _ = tx.send(msg(done));
            }
        };
        crate::panics::spawn(run, move |crash| {
            for done in failed.failed(ForgeError::Failed(crash)) {
                let _ = crashed.send(msg(done));
            }
        });
    }

    fn deliver(&mut self, done: &Done) -> Vec<Effect> {
        (0..self.stack.len())
            .flat_map(|depth| self.call(depth, |screen| screen.done(done)))
            .collect()
    }

    /// Keeps the app's own books on a finished job, before any screen sees
    /// it. A diff comment's post is recorded here, in its review's file,
    /// so the answer is kept whether or not the screen that posted it, or
    /// any screen of that review, is open.
    fn landed(&mut self, done: &Done) -> Vec<Effect> {
        match done {
            Done::Acted {
                item,
                result: Ok(()),
                ..
            } => {
                // The item changed: no copy of it is current, and what a
                // fetch already running brings is stale.
                self.pages.forget(item);
                self.read_ahead_next();
                Vec::new()
            }
            Done::Diff(crate::diff::Done::Posted { key, id, result }) => {
                let at = (key.clone(), *id);
                let late = match self.abandoned.get_mut(&at) {
                    Some(n) => {
                        *n -= 1;
                        if *n == 0 {
                            self.abandoned.remove(&at);
                        }
                        true
                    }
                    None => false,
                };
                // A failure that may be a given-up post's late answer
                // leaves the guard of an attempt still out in place.
                if result.is_ok() || !late {
                    self.posting.remove(&at);
                }
                if let Ok(url) = result {
                    self.posted.insert(at, url.clone());
                }
                crate::diff::post::record(&self.env.dirs.state, key, *id, result)
            }
            Done::Diff(crate::diff::Done::Delivered {
                key,
                ids,
                what,
                text,
                result,
            }) => crate::diff::ask::record(&self.env.dirs.state, key, ids, what, text, result),
            _ => Vec::new(),
        }
    }

    /// Keeps the books on a page part a fetch from `epoch` brought: what's
    /// fetching, the page cache, the read-ahead queue. `false` when the
    /// item moved past `epoch` while it ran, so no screen sees it.
    fn page_landed(&mut self, epoch: Epoch, done: &Done) -> bool {
        let Some((item, part, data)) = done.page() else {
            return true;
        };
        let key = (cache::key(item), part);
        if self.fetching.get(&key) == Some(&epoch) {
            self.fetching.remove(&key);
        }
        let current = self.pages.epoch(item) == epoch;
        if current && let Some(data) = data {
            if let PartData::Detail(detail) = &data {
                self.prefetch_patch(item, detail);
            }
            self.pages.remember(item, crate::clock::now(), data);
        }
        self.read_ahead_next();
        current
    }

    /// Fetches the patch of `item`, a PR whose page's `Detail` was just
    /// fetched, at the head it names, once its page has been opened, unless
    /// that's been done this run. Only a fetched `Detail`: a saved copy's head may
    /// be a commit or more behind, which costs a second diff to put right,
    /// and showing a saved copy always fetches the page, which then comes
    /// here.
    fn prefetch_patch(&mut self, item: &ItemRef, detail: &Detail) {
        let DetailKind::Pr(pr) = &detail.kind else {
            return;
        };
        if self.background_held() {
            return;
        }
        if !self.patches.opened.contains(&cache::key(item)) {
            return;
        }
        if self
            .patches
            .started
            .contains(&(item.clone(), pr.head_oid.clone()))
        {
            return;
        }
        let head = PrHead {
            oid: pr.head_oid.clone(),
            branch: pr.head.clone(),
            base: pr.base.clone(),
        };
        self.patches.next = Some((item.clone(), head));
        self.prefetch_next();
    }

    /// Starts the waiting patch prefetch, unless one runs. It writes only
    /// to the diff cache, where a patch is kept with its head and found by
    /// the head a caller knows, never to the page cache, so it can't undo
    /// an action or `R` the way a page fetch from an earlier epoch could.
    fn prefetch_next(&mut self) {
        let busy = self
            .patches
            .running
            .is_some_and(|since| since.elapsed() < PREFETCH_GIVE_UP);
        if busy {
            return;
        }
        let Some((item, head)) = self.patches.next.take() else {
            return;
        };
        if self.background_held() {
            return;
        }
        self.patches
            .started
            .insert((item.clone(), head.oid.clone()));
        let started = Instant::now();
        self.patches.running = Some(started);
        let forge = self.env.forge.clone();
        let cache_dir = self.env.dirs.cache.clone();
        let (tx, crashed) = (self.tx.clone(), self.tx.clone());
        let run = move || {
            crate::forge::record::set_trigger("prefetch");
            let _ = crate::diff::pr::prefetch_pr_patch(&item, head, forge.as_ref(), &cache_dir);
            let _ = tx.send(Msg::Prefetched(started));
        };
        crate::panics::spawn(run, move |_| drop(crashed.send(Msg::Prefetched(started))));
    }

    /// Starts the read-ahead or patch prefetch waiting on one that has run
    /// past its give-up time by `now`, and gives up on posts that have.
    /// gh has no timeout, so a hung one never lands to start the next; the
    /// loop calls this every tick.
    fn give_up_hung(&mut self, now: Instant) -> Vec<Effect> {
        let past = |since: Instant, give_up| now.saturating_duration_since(since) >= give_up;
        let ahead_hung = self
            .ahead
            .running
            .as_ref()
            .is_some_and(|(_, since)| past(*since, READ_AHEAD_GIVE_UP));
        if ahead_hung && let Some((item, kind)) = self.ahead.next.take() {
            self.ahead.running = None;
            self.read_ahead(item, kind);
        }
        let prefetch_hung = self
            .patches
            .running
            .is_some_and(|since| past(since, PREFETCH_GIVE_UP));
        if prefetch_hung && self.patches.next.is_some() {
            self.patches.running = None;
            self.prefetch_next();
        }
        let mut hung = Vec::new();
        self.posting.retain(|at, posting| {
            let given_up = past(posting.since, POST_GIVE_UP);
            if given_up {
                hung.push(posting.to.clone());
                *self.abandoned.entry(at.clone()).or_default() += 1;
            }
            !given_up
        });
        hung.into_iter()
            .map(|to| {
                Effect::Warn(format!(
                    "No answer from GitHub after {} s posting a comment to {to}, so it may or may not \
                     have posted; check the PR before posting it again",
                    POST_GIVE_UP.as_secs()
                ))
            })
            .collect()
    }

    /// Fetches `item`'s page parts into the cache, unless a fresh copy is
    /// at hand (`Pages::fresh`); a PR's threads come with its `Detail`, so
    /// that part's age is theirs. While another item is read ahead, `item`
    /// waits for it, replacing any item already waiting.
    fn read_ahead(&mut self, item: ItemRef, kind: Kind) {
        if self.background_held() {
            self.ahead.next = None;
            return;
        }
        let jobs = crate::pulls::detail::page_jobs(&item, Some(kind == Kind::Prs));
        let now = crate::clock::now();
        let fresh = jobs
            .iter()
            .filter_map(Job::page)
            .all(|(item, part)| self.pages.fresh(item, part, now, READ_AHEAD_FRESH));
        if fresh {
            return;
        }
        let busy = self
            .ahead
            .running
            .as_ref()
            .is_some_and(|(_, since)| since.elapsed() < READ_AHEAD_GIVE_UP);
        if busy {
            self.ahead.next = Some((item, kind));
            return;
        }
        self.ahead.running = Some((item, Instant::now()));
        for job in jobs {
            if let Some((item, part)) = job.page() {
                let (item, part) = (item.clone(), part);
                self.fetch_page(job, item, part, "read-ahead");
            }
        }
    }

    /// Starts the waiting read-ahead once the running one has nothing of
    /// the current epoch left to fetch.
    fn read_ahead_next(&mut self) {
        if let Some((item, _)) = &self.ahead.running {
            let epoch = self.pages.epoch(item);
            let item = cache::key(item);
            let fetching = self
                .fetching
                .iter()
                .any(|((have, _), at)| *have == item && *at == epoch);
            if fetching {
                return;
            }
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
        let Some(Slot { screen: top, .. }) = self.stack.last() else {
            return;
        };
        let message = self.message.as_ref().map(|m| (m.text.as_str(), m.warn));
        let (mut area, mut paint) = (frame.area(), Paint::at(now));
        if let Some(preview) = &self.preview {
            paint.design = preview.design();
            let [screen, line] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
            // From the column's edge, but on to the pane's: it isn't part
            // of the design being tried.
            let x = page_column(line, paint.design.width).x;
            let line = Rect {
                x,
                width: line.right() - x,
                ..line
            };
            frame.render_widget(preview.line(usize::from(line.width)), line);
            area = screen;
        }
        draw_screen(frame, area, top.as_ref(), message, paint);
    }
}

/// `top` above its status line (a message, `(text, warn)`, when there is
/// one) and its key line. A page screen draws in the centred page column,
/// and so do its status and key lines: nothing draws right of it. They
/// start at the screen's indent when they fit from there, else further
/// left, down to one column in from the column's edge. A status line that
/// fits nowhere wraps from the indent, every line indented; a key line
/// keeps its most important hints, whole, and `? keys` last.
pub fn draw_screen(
    frame: &mut Frame,
    pane: Rect,
    top: &dyn Screen,
    message: Option<(&str, bool)>,
    paint: Paint,
) {
    let column = if top.page() {
        page_column(pane, paint.design.width)
    } else {
        pane
    };
    let (status_indent, status_line) = match message {
        // A message starts where the screen's own status line does.
        Some((text, warn)) => {
            let colour = if warn { Color::Red } else { Color::Cyan };
            let indent = if top.page() { 3 } else { 1 };
            (indent, Line::from(text.to_owned()).fg(colour))
        }
        None => line::unindent(top.status(paint)),
    };
    let (keys_indent, keys) = line::unindent(top.keys());
    let right = column.right();
    let edge = (column.x + 1).min(right);
    // Where a line `width` wide that's indented `indent` starts.
    let natural = |indent: usize| column.x.saturating_add(indent as u16).min(right);
    let start = |indent: usize, width: usize| {
        let at = natural(indent);
        let shifted = usize::from(right).saturating_sub(width) as u16;
        if usize::from(at) + width <= usize::from(right) || shifted < edge {
            at
        } else {
            shifted
        }
    };
    let most = match paint.design.keys {
        Keys::Full => usize::MAX,
        Keys::Short => SHORT_KEYS,
    };
    let keys = line::fit_hints(
        keys,
        usize::from(right - natural(keys_indent).min(edge)),
        most,
    );
    let status_x = start(status_indent, status_line.width());
    let keys_x = start(keys_indent, keys.width());
    let rows = status_line
        .width()
        .div_ceil(usize::from((right - status_x).max(1)))
        .clamp(1, 3) as u16;
    let [body, status, footer] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(rows),
        Constraint::Length(1),
    ])
    .areas(pane);
    let from = |x: u16, area: Rect| Rect {
        x,
        width: right - x,
        ..area
    };
    top.draw(
        frame,
        Rect {
            x: column.x,
            width: column.width,
            ..body
        },
        paint,
    );
    frame.render_widget(
        Paragraph::new(status_line).wrap(Wrap { trim: false }),
        from(status_x, status),
    );
    frame.render_widget(keys, from(keys_x, footer));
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
    mod budget;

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
            .0
    }

    struct Idle;

    impl Screen for Idle {
        fn key(&mut self, _: KeyEvent) -> Vec<Effect> {
            vec![]
        }
        fn done(&mut self, _: &Done) -> Vec<Effect> {
            vec![]
        }
        fn draw(&self, _: &mut Frame, _: Rect, _: Paint) {}
        fn status(&self, _: Paint) -> Line<'static> {
            Line::default()
        }
        fn keys(&self) -> Line<'static> {
            Line::default()
        }
    }

    /// Remembers the keys pressed on it.
    struct Heard(Arc<std::sync::Mutex<Vec<KeyEvent>>>);

    impl Screen for Heard {
        fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
            self.0.lock().unwrap().push(key);
            vec![]
        }
        fn done(&mut self, _: &Done) -> Vec<Effect> {
            vec![]
        }
        fn draw(&self, _: &mut Frame, _: Rect, _: Paint) {}
        fn status(&self, _: Paint) -> Line<'static> {
            Line::default()
        }
        fn keys(&self) -> Line<'static> {
            Line::default()
        }
    }

    #[test]
    fn pop_key_goes_back_and_presses_the_key_on_the_screen_beneath() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _rx) = app(home.path(), &Arc::new(github()));
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let key = KeyEvent::from(ratatui::crossterm::event::KeyCode::Char('1'));
        let effects = vec![
            Effect::Push(Box::new(Heard(heard.clone()))),
            Effect::Push(Box::new(Idle)),
            Effect::PopKey(key),
        ];
        assert!(app.run_effects(effects).unwrap());
        assert_eq!(app.stack.len(), 2, "the top screen went");
        assert_eq!(*heard.lock().unwrap(), [key]);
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

    /// Hands the app the next `count` finished jobs, as the loop does,
    /// and any patch prefetch that finishes meanwhile, which isn't counted.
    fn pump(app: &mut App, rx: &Receiver<Msg>, count: usize) {
        let mut handed = 0;
        while handed < count {
            let msg = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a job finished");
            handed += usize::from(!matches!(msg, Msg::Prefetched(_)));
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
    }

    /// No job but a patch prefetch finishes for a while; those that do
    /// are handed to the app.
    fn nothing_more(app: &mut App, rx: &Receiver<Msg>) -> bool {
        let until = Instant::now() + Duration::from_millis(200);
        while let Ok(msg) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            if !matches!(msg, Msg::Prefetched(_)) {
                return false;
            }
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
        true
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

    /// Hands the app finished jobs until `shown` has `text`.
    fn until_shown(app: &mut App, rx: &Receiver<Msg>, text: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let screen = shown(app);
            if screen.contains(text) {
                return screen;
            }
            assert!(Instant::now() < deadline, "no {text:?} in\n{screen}");
            if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
                let effects = app.handle(msg);
                assert!(app.run_effects(effects).unwrap());
            }
        }
    }

    fn press_key(app: &mut App, code: ratatui::crossterm::event::KeyCode) {
        let key = KeyEvent::new(code, ratatui::crossterm::event::KeyModifiers::NONE);
        let effects = app.handle(Msg::Input(Event::Key(key)));
        assert!(app.run_effects(effects).unwrap());
    }

    /// The design preview on `view` of the bundled snapshot, its dirs
    /// under `home`.
    fn preview_app(home: &Path, view: crate::dev::preview::View) -> (App, Receiver<Msg>) {
        use crate::dev::preview::Preview;
        use crate::dev::snapshot::{Snapshot, SnapshotForge};
        use crate::view::design::Preset;
        let snap = Snapshot::bundled(jiff::Timestamp::now()).unwrap();
        let (tx, rx) = mpsc::channel();
        // The snapshot's forge is the only one: nothing reaches gh.
        let env = Env {
            forge: Arc::new(SnapshotForge::new(snap.clone())),
            dirs: Dirs::under(home),
            open: |_| Ok(vec![]),
            block: None,
        };
        let mut app = App::new(Box::new(Idle), env, tx);
        let preview = Preview::new(
            Preset::Current,
            home.join("ui.toml"),
            view,
            Arc::new(snap),
            "bundled cli/cli".to_owned(),
        );
        let start = preview.start();
        app.preview = Some(preview);
        assert!(app.run_effects(start).unwrap());
        (app, rx)
    }

    fn press_event(app: &mut App, key: KeyEvent) {
        let effects = app.handle(Msg::Input(Event::Key(key)));
        assert!(app.run_effects(effects).unwrap());
    }

    #[test]
    fn the_preview_refuses_to_send_from_the_list_the_page_and_the_diff() {
        use crate::dev::preview::View;
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let refused = |app: &mut App, key: KeyEvent| {
            press_event(app, key);
            let screen = shown(app);
            assert!(
                screen.contains("Sending is off in the preview"),
                "{key:?}: {screen}"
            );
            // Neither the send menu nor the send box opened.
            assert!(!screen.contains("to an agent "), "{key:?}: {screen}");
            assert!(!screen.contains("Question"), "{key:?}: {screen}");
        };
        let home = tempfile::tempdir().unwrap();
        let (mut list, rx) = preview_app(home.path(), View::List);
        until_shown(&mut list, &rx, "✓ CI");
        refused(
            &mut list,
            KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        );

        let (mut page, rx) = preview_app(home.path(), View::Page);
        until_shown(&mut page, &rx, "How did you test this change?");
        refused(&mut page, KeyEvent::from(KeyCode::Char('s')));

        let (mut diff, rx) = preview_app(home.path(), View::Diff);
        until_shown(&mut diff, &rx, "emptyBranchError");
        for _ in 0..6 {
            press_event(&mut diff, KeyEvent::from(KeyCode::Char('j')));
        }
        press_event(&mut diff, KeyEvent::from(KeyCode::Char('@')));
        for c in "why?".chars() {
            press_event(&mut diff, KeyEvent::from(KeyCode::Char(c)));
        }
        refused(&mut diff, KeyEvent::from(KeyCode::Enter));
    }

    #[test]
    fn outside_the_preview_a_send_opens_the_menu_from_the_viewers_dirs() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _rx) = app(home.path(), &Arc::new(Fake::default()));
        let facts = PrFacts {
            item: item(3),
            title: "Add multiply".into(),
            branch: "add-multiply".into(),
            failing: true,
            unresolved: false,
        };
        assert!(
            app.run_effects(vec![Effect::ToAgent(ToAgent::Menu(facts))])
                .unwrap()
        );
        let screen = shown(&app);
        assert!(screen.contains("Send cli/cli#3 to an agent"), "{screen}");
        assert!(screen.contains("Fix failing check"), "{screen}");
    }

    #[test]
    fn the_preview_draws_the_snapshot_through_its_own_forge_and_switches_presets_and_screens() {
        use crate::dev::preview::View;
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let home = tempfile::tempdir().unwrap();
        let (mut app, rx) = preview_app(home.path(), View::List);
        let list = until_shown(&mut app, &rx, "✓ CI");
        assert!(
            list.lines().last().unwrap().contains("preview  1 current"),
            "{list}"
        );
        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        press_event(&mut app, ctrl_x);
        press_key(&mut app, KeyCode::Char('4'));
        let exceptions = shown(&app);
        assert!(!exceptions.contains("✓ CI"), "{exceptions}");
        assert!(exceptions.lines().last().unwrap().contains("4 exceptions"));
        press_key(&mut app, KeyCode::Esc);
        press_key(&mut app, KeyCode::Down);
        assert!(shown(&app).contains("▌"), "arrows still move the cursor");
        press_event(&mut app, ctrl_x);
        press_key(&mut app, KeyCode::Tab);
        until_shown(&mut app, &rx, "How did you test this change?");
        press_key(&mut app, KeyCode::Tab);
        let diff = until_shown(&mut app, &rx, "emptyBranchError");
        assert!(diff.contains("develop.go"), "{diff}");
        press_key(&mut app, KeyCode::Tab);
        until_shown(&mut app, &rx, "Pull requests 16");
    }

    #[test]
    fn under_the_preview_an_issue_opens_its_own_page() {
        use crate::dev::preview::View;
        use ratatui::crossterm::event::KeyCode;
        let home = tempfile::tempdir().unwrap();
        let (mut app, rx) = preview_app(home.path(), View::List);
        until_shown(&mut app, &rx, "✓ CI");
        press_key(&mut app, KeyCode::Right);
        until_shown(&mut app, &rx, "#14946");
        press_key(&mut app, KeyCode::Enter);
        until_shown(&mut app, &rx, "cli/cli#14946");
        // Past the row's seed: the page as the forge has it.
        while let Ok(msg) = rx.recv_timeout(Duration::from_millis(300)) {
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
        let page = shown(&app);
        assert!(page.contains("cli/cli#14946"), "{page}");
        assert!(page.contains("API returned empty branch name"), "{page}");
        assert!(!page.contains("How did you test"), "{page}");
        assert!(
            !page.contains("Checks"),
            "an issue has no checks tab: {page}"
        );
    }

    #[test]
    fn under_the_preview_digits_and_tab_still_reach_the_filter_and_the_page() {
        use crate::dev::preview::View;
        use ratatui::crossterm::event::KeyCode;
        let home = tempfile::tempdir().unwrap();
        let (mut list, rx) = preview_app(home.path(), View::List);
        until_shown(&mut list, &rx, "✓ CI");
        for c in "1519".chars() {
            press_key(&mut list, KeyCode::Char(c));
        }
        let filtered = shown(&list);
        assert!(filtered.contains("1519"), "{filtered}");
        assert!(filtered.contains("#15190"), "{filtered}");
        assert!(!filtered.contains("#15187"), "{filtered}");
        assert!(filtered.lines().last().unwrap().contains("1 current"));

        let (mut page, rx) = preview_app(home.path(), View::Page);
        until_shown(&mut page, &rx, "How did you test this change?");
        press_key(&mut page, KeyCode::Char('3'));
        let comments = until_shown(&mut page, &rx, "unresolved · outdated");
        assert!(!comments.contains("How did you test"), "{comments}");
        assert!(comments.lines().last().unwrap().contains("1 current"));
        press_key(&mut page, KeyCode::Tab);
        let next = shown(&page);
        assert!(
            !next.contains("unresolved · outdated"),
            "tab moves on: {next}"
        );
        assert!(next.lines().last().unwrap().contains("1 current"), "{next}");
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
    fn a_finished_jobs_log_is_kept_and_read_back_without_gh() {
        let home = tempfile::tempdir().unwrap();
        let raw = "2026-12-04T19:41:09.2266835Z ##[error]boom\n";
        let fetch = |fake: Fake| {
            let fake = Arc::new(fake);
            let (mut app, rx) = app(home.path(), &fake);
            app.start(Job::Log {
                item: item(7),
                job: 5,
            });
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Msg::Done(done)) => match *done {
                    Done::Log { result, .. } => result,
                    other => panic!("{other:?}"),
                },
                _ => panic!("no log came"),
            }
        };
        let first = fetch(Fake {
            logs: [(5, raw.to_owned())].into(),
            ..Fake::default()
        });
        assert_eq!(first, Ok(JobLog::parse(raw.as_bytes())));
        assert_eq!(
            fetch(Fake::default()),
            first,
            "the kept log, with no gh call"
        );
    }

    #[test]
    fn a_finished_jobs_steps_are_kept_and_read_back_without_gh_and_a_running_ones_arent() {
        let home = tempfile::tempdir().unwrap();
        let run = |outcome| crate::forge::JobRun {
            outcome,
            started: None,
            finished: None,
            steps: vec![],
        };
        let fetch = |fake: &Arc<Fake>, job: u64| {
            let (mut app, rx) = app(home.path(), fake);
            app.start(Job::Steps {
                item: item(7),
                job,
                etag: None,
            });
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Msg::Done(done)) => match *done {
                    Done::Steps { result, .. } => result,
                    other => panic!("{other:?}"),
                },
                _ => panic!("no steps came"),
            }
        };
        let fake = Arc::new(Fake {
            runs: std::sync::Mutex::new(HashMap::from([
                (5, run(crate::forge::Outcome::Failed)),
                (6, run(crate::forge::Outcome::Running)),
            ])),
            ..Fake::default()
        });
        fetch(&fake, 5).unwrap();
        fetch(&fake, 6).unwrap();
        let none = Arc::new(Fake::default());
        assert_eq!(
            fetch(&none, 5),
            Ok(JobAnswer::Changed {
                run: run(crate::forge::Outcome::Failed),
                etag: None
            }),
            "the kept steps, with no gh call"
        );
        assert!(none.runs_asked.lock().unwrap().is_empty());
        assert!(
            fetch(&none, 6).is_err(),
            "a running job's steps aren't kept"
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
        assert_eq!(asked(&fake), ["checks #7", "detail #7"]);
        assert!(
            app.pages.get(&item(7), Part::Threads).is_some(),
            "its threads came with the item"
        );

        app.run_effects(read_ahead(7)).unwrap();
        assert!(nothing_more(&mut app, &rx), "a fresh copy isn't read again");

        open(&mut app, 7);
        let first = shown(&app);
        assert!(first.contains("Mention existing branch"), "{first}");
        assert!(first.contains("Refreshing"), "and it still refreshes");
    }

    #[test]
    fn an_issue_read_ahead_brings_no_threads_and_isnt_read_again() {
        let home = tempfile::tempdir().unwrap();
        let mut issue = detail();
        issue.kind = DetailKind::Issue(crate::forge::IssueState::Open);
        let fake = Arc::new(Fake {
            detail: Some(issue),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let read_ahead = || {
            vec![Effect::Fetch(Job::ReadAhead {
                item: item(7),
                kind: Kind::Issues,
            })]
        };

        app.run_effects(read_ahead()).unwrap();
        pump(&mut app, &rx, 1);
        assert_eq!(asked(&fake), ["detail #7"]);
        assert_eq!(app.pages.get(&item(7), Part::Threads), None);

        app.run_effects(read_ahead()).unwrap();
        assert!(nothing_more(&mut app, &rx), "a fresh copy isn't read again");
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
        assert!(nothing_more(&mut app, &rx));
        let order: Vec<String> = fake.asked.lock().unwrap().clone();
        let numbers: Vec<&str> = order.iter().map(|a| &a[a.len() - 2..]).collect();
        assert_eq!(
            numbers,
            ["#1", "#1", "#3", "#3"],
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
        assert!(nothing_more(&mut app, &rx), "no second fetch");
        assert_eq!(asked(&fake).len(), 2);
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

    /// The next `count` finished jobs, held back from the app so a test
    /// can hand them over in another order.
    fn take(rx: &Receiver<Msg>, count: usize) -> Vec<Msg> {
        (0..count)
            .map(|_| {
                rx.recv_timeout(Duration::from_secs(5))
                    .expect("a job finished")
            })
            .collect()
    }

    fn hand(app: &mut App, msgs: Vec<Msg>) {
        for msg in msgs {
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
    }

    fn press(app: &mut App, c: char) {
        let effects = app.handle(Msg::Input(Event::Key(KeyEvent::from(
            ratatui::crossterm::event::KeyCode::Char(c),
        ))));
        assert!(app.run_effects(effects).unwrap());
    }

    /// Waits for gh to have been asked `count` things, which a fetch held
    /// at the fake's gate is, before it waits.
    fn asked_reaches(fake: &Fake, count: usize) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if fake.asked.lock().unwrap().len() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn comment(body: &str) -> Action {
        Action::Comment {
            body: body.to_owned(),
        }
    }

    /// `c` on a page whose first fetch is still out: gh posts the comment.
    fn comment_while_loading(app: &mut App, fake: &Fake, body: &str) {
        fake.act(&item(7), &comment(body)).unwrap();
        let effects = app.handle(Msg::Done(Box::new(Done::Acted {
            item: item(7),
            action: comment(body),
            result: Ok(()),
        })));
        assert!(app.run_effects(effects).unwrap());
    }

    fn timeline_has(saved: Option<Saved>, body: &str) -> bool {
        matches!(saved, Some(Saved { data: PartData::Detail(d), .. })
            if d.timeline.iter().any(|e| matches!(&e.kind, crate::forge::EventKind::Comment { body: b, .. } if b == body)))
    }

    #[test]
    fn a_fetch_from_before_an_action_landing_last_doesnt_undo_it() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        open(&mut app, 7);
        let before = take(&rx, 3);
        comment_while_loading(&mut app, &fake, "Ship it");
        let after = take(&rx, 3);

        hand(&mut app, after);
        hand(&mut app, before);
        press(&mut app, '3');
        press(&mut app, 'G');
        let page = shown(&app);
        assert!(page.contains("Ship it"), "the comment stays up: {page}");
        assert!(!page.contains("Refreshing"), "{page}");
        assert!(
            timeline_has(app.pages.get(&item(7), Part::Detail), "Ship it"),
            "the next open paints it too"
        );
        let disk = cache::Pages::new(&home.path().join("cache")).get(&item(7), Part::Detail);
        assert!(timeline_has(disk, "Ship it"), "and so does the next run");
    }

    #[test]
    fn a_fetch_from_before_an_action_landing_first_leaves_the_current_one_joinable() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        open(&mut app, 7);
        let before = take(&rx, 3);
        comment_while_loading(&mut app, &fake, "Ship it");
        let after = take(&rx, 3);

        hand(&mut app, before);
        let page = shown(&app);
        assert!(
            !page.contains("Mention existing branch"),
            "the copy from before the comment isn't shown as current: {page}"
        );
        open(&mut app, 7);
        assert!(
            nothing_more(&mut app, &rx),
            "opening it again joins the fetch under way"
        );
        assert_eq!(asked(&fake).len(), 4);
        hand(&mut app, after);
        press(&mut app, '3');
        press(&mut app, 'G');
        assert!(shown(&app).contains("Ship it"));
    }

    #[test]
    fn an_action_during_a_read_ahead_leaves_no_copy_from_before_it() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
            item: item(7),
            kind: Kind::Prs,
        })])
        .unwrap();
        assert!(asked_reaches(&fake, 2));
        let effects = app.handle(Msg::Done(Box::new(Done::Acted {
            item: item(7),
            action: Action::Close,
            result: Ok(()),
        })));
        app.run_effects(effects).unwrap();
        drop(gh);
        pump(&mut app, &rx, 3);

        let disk = cache::Pages::new(&home.path().join("cache"));
        let mut disk = disk;
        assert_eq!(disk.get(&item(7), Part::Detail), None, "nothing on disk");
        open(&mut app, 7);
        let page = shown(&app);
        assert!(page.contains("Loading"), "{page}");
        assert!(!page.contains("saved"), "{page}");
        // The fetches record what they ask on their own threads.
        assert!(asked_reaches(&fake, 4), "opening it asks gh");
        assert_eq!(asked(&fake).len(), 4, "once");
    }

    #[test]
    fn r_leaves_a_hung_fetch_behind_instead_of_waiting_on_it() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        open(&mut app, 7);
        assert!(asked_reaches(&fake, 2));
        press(&mut app, 'R');
        assert!(asked_reaches(&fake, 4), "R asks gh again");
        drop(gh);
        pump(&mut app, &rx, 6);
        assert!(nothing_more(&mut app, &rx));
        let page = shown(&app);
        assert!(page.contains("Mention existing branch"), "{page}");
        assert!(
            !page.contains("Refreshing") && !page.contains("Loading"),
            "{page}"
        );
    }

    #[test]
    fn a_job_that_panics_reports_it_and_read_ahead_goes_on() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            crash: true,
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        for number in [1, 2] {
            app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
                item: item(number),
                kind: Kind::Prs,
            })])
            .unwrap();
        }
        pump(&mut app, &rx, 6);
        assert!(asked(&fake).contains(&"detail #2".to_owned()));

        open(&mut app, 7);
        pump(&mut app, &rx, 3);
        let page = shown(&app);
        assert!(
            page.contains(
                "Couldn't load cli/cli#7: HemLock hit a bug (the fake forge crashed); please report it"
            ),
            "{page}"
        );
    }

    #[test]
    fn a_hung_read_ahead_holds_up_the_next_only_for_a_while() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let read_ahead = |app: &mut App, number| {
            app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
                item: item(number),
                kind: Kind::Prs,
            })])
            .unwrap();
        };
        let gh = fake.gate.lock().unwrap();
        read_ahead(&mut app, 1);
        assert!(asked_reaches(&fake, 2));
        read_ahead(&mut app, 2);
        assert!(!asked_reaches_soon(&fake, 3), "2 waits for 1");
        // As if 1 had hung for the whole time allowed.
        let running = &mut app.ahead.running.as_mut().unwrap().1;
        *running = running.checked_sub(READ_AHEAD_GIVE_UP).unwrap();
        read_ahead(&mut app, 3);
        assert!(asked_reaches(&fake, 4));
        assert!(asked(&fake).contains(&"detail #3".to_owned()));
        drop(gh);
        pump(&mut app, &rx, 9);
        assert!(
            asked(&fake).contains(&"detail #2".to_owned()),
            "2 still goes next"
        );
    }

    #[test]
    fn opening_a_page_joins_its_read_ahead_whatever_the_case_of_its_name() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        let shouted = ItemRef {
            repo: "CLI/cli".parse().unwrap(),
            number: 7,
        };
        app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
            item: shouted,
            kind: Kind::Prs,
        })])
        .unwrap();
        assert!(asked_reaches(&fake, 2));
        open(&mut app, 7);
        assert!(!asked_reaches_soon(&fake, 3), "cli/cli#7 joins CLI/cli#7");
        drop(gh);
        pump(&mut app, &rx, 3);
        assert!(nothing_more(&mut app, &rx));
        let page = shown(&app);
        assert!(page.contains("Mention existing branch"), "{page}");
    }

    #[test]
    fn a_rest_waiting_on_a_hung_read_ahead_starts_once_its_time_is_up() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        for number in [1, 2] {
            app.run_effects(vec![Effect::Fetch(Job::ReadAhead {
                item: item(number),
                kind: Kind::Prs,
            })])
            .unwrap();
        }
        assert!(asked_reaches(&fake, 2));
        app.give_up_hung(Instant::now() + READ_AHEAD_GIVE_UP / 2);
        assert!(!asked_reaches_soon(&fake, 3), "2 waits for 1");
        // No other rest, no page landing: the time running out starts 2.
        app.give_up_hung(Instant::now() + READ_AHEAD_GIVE_UP);
        assert!(asked_reaches(&fake, 4));
        assert!(asked(&fake).contains(&"detail #2".to_owned()));
        drop(gh);
        pump(&mut app, &rx, 6);
    }

    #[test]
    fn a_patch_prefetch_waiting_on_a_hung_one_starts_once_its_time_is_up() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        land(&mut app, 1, detail());
        land(&mut app, 2, detail());
        // 1's diff, then its head check, which gh holds.
        assert!(calls_reach(&fake, 2, Duration::from_secs(5)));
        app.give_up_hung(Instant::now() + PREFETCH_GIVE_UP / 2);
        assert!(
            !calls_reach(&fake, 3, Duration::from_millis(100)),
            "2 waits"
        );
        app.give_up_hung(Instant::now() + PREFETCH_GIVE_UP);
        assert!(calls_reach(&fake, 3, Duration::from_secs(5)), "2's diff");
        drop(gh);
        settle(&mut app, &rx);
        assert_eq!(kept(home.path(), 2), Some(head_of(&detail()).oid));
    }

    fn asked_reaches_soon(fake: &Fake, count: usize) -> bool {
        std::thread::sleep(Duration::from_millis(100));
        fake.asked.lock().unwrap().len() >= count
    }

    fn prs(numbers: &[u64], fetched: i64) -> Msg {
        use crate::forge::{Listing, Rows};
        let scope = Scope::Repo("cli/cli".parse().unwrap());
        let rows = numbers
            .iter()
            .map(|&n| crate::pulls::section::tests::row(n))
            .collect();
        Msg::Done(Box::new(Done::Listing {
            scope: scope.clone(),
            state: ItemState::Open,
            kind: Kind::Prs,
            provisional: false,
            result: Ok(Listing {
                scope,
                state: ItemState::Open,
                rows: Rows::Prs(rows),
                quick: false,
                fetched: jiff::Timestamp::from_second(fetched).unwrap(),
                warning: None,
            }),
        }))
    }

    #[test]
    fn a_row_the_cursor_came_to_under_a_page_is_read_ahead_once_back_on_the_list() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake {
            detail: Some(detail()),
            ..Fake::default()
        });
        let (list, _) = crate::pulls::list::List::new(
            Some("cli/cli".parse().unwrap()),
            &crate::config::PullsConfig::default(),
        );
        let (mut app, rx) = app(home.path(), &fake);
        app.stack = vec![Slot::new(Box::new(list))];
        hand(&mut app, vec![prs(&[1], 1)]);
        open(&mut app, 1);
        pump(&mut app, &rx, 3);

        // A refresh under the page drops row 1, so the cursor comes to 2.
        hand(&mut app, vec![prs(&[2], 2)]);
        let later = Instant::now() + Duration::from_secs(1);
        let woken = app.wake_due(later);
        app.run_effects(woken).unwrap();
        assert!(
            nothing_more(&mut app, &rx),
            "nothing is read ahead under a page"
        );

        app.run_effects(vec![Effect::Pop]).unwrap();
        let woken = app.wake_due(later);
        app.run_effects(woken).unwrap();
        pump(&mut app, &rx, 3);
        assert!(asked(&fake).contains(&"detail #2".to_owned()));
    }

    const PATCH: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n@@ -2 +2 @@\n-b\n+B\n\
        diff --git a/new.rs b/new.rs\nnew file mode 100644\nindex 0000000..3333333\n\
        --- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+a freshly added line\n";

    /// The head a page names, as GitHub's head read answers it.
    fn head_of(detail: &Detail) -> PrHead {
        let DetailKind::Pr(pr) = &detail.kind else {
            panic!("a PR page")
        };
        PrHead {
            oid: pr.head_oid.clone(),
            branch: pr.head.clone(),
            base: pr.base.clone(),
        }
    }

    /// GitHub with `detail()` as every PR's page, and the PR's patch and
    /// blobs at the head that page names.
    fn github() -> Fake {
        let detail = detail();
        Fake {
            patch: Some(crate::forge::PrPatch {
                diff: PATCH.into(),
                head: head_of(&detail),
            }),
            blobs: [
                ("1111111", "a\nb\nc\n"),
                ("2222222", "a\nB\nc\n"),
                ("3333333", "a freshly added line\n"),
            ]
            .map(|(id, text)| (id.to_owned(), text.to_owned()))
            .into(),
            detail: Some(detail),
            ..Fake::default()
        }
    }

    /// Each diff, head and blob call gh was asked, in order.
    fn calls(fake: &Fake) -> Vec<&'static str> {
        fake.calls.lock().unwrap().clone()
    }

    /// Hands the app every finished job until none comes for a while.
    fn settle(app: &mut App, rx: &Receiver<Msg>) {
        while let Ok(msg) = rx.recv_timeout(Duration::from_millis(300)) {
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
    }

    /// The head of the patch kept for `number`, if one is.
    fn kept(home: &Path, number: u64) -> Option<String> {
        crate::diff::cache::Cache::new(&home.join("cache"))
            .patch(&item(number))
            .map(|kept| kept.patch.head.oid)
    }

    /// `detail` landing as a page fetch of `number` brings it, for a page
    /// that has been opened, so its patch is fetched ahead.
    fn land(app: &mut App, number: u64, detail: Detail) {
        app.patches.opened.insert(item(number));
        let epoch = app.pages.epoch(&item(number));
        let effects = app.handle(Msg::Page {
            epoch,
            done: Box::new(Done::Detail {
                item: item(number),
                result: Ok(detail),
            }),
        });
        assert!(app.run_effects(effects).unwrap());
    }

    fn calls_reach(fake: &Fake, count: usize, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if fake.calls.lock().unwrap().len() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn key(app: &mut App, code: ratatui::crossterm::event::KeyCode) {
        let effects = app.handle(Msg::Input(Event::Key(KeyEvent::from(code))));
        assert!(app.run_effects(effects).unwrap());
    }

    /// The Code tab's diff, opened while gh holds every head read: what
    /// it paints comes from the cache alone.
    fn code_tab_while_gh_waits(app: &mut App, rx: &Receiver<Msg>, fake: &Fake) -> String {
        let before = calls(fake).len();
        let gh = fake.gate.lock().unwrap();
        press(app, '5');
        key(app, ratatui::crossterm::event::KeyCode::Enter);
        // The kept patch, then its kept blobs.
        let mut stages = 0;
        while stages < 2 {
            let msg = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the diff painted");
            stages +=
                usize::from(matches!(&msg, Msg::Done(done) if matches!(**done, Done::Diff(_))));
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
        let diff = shown(app);
        assert_eq!(
            calls(fake)[before..],
            ["head"],
            "only the check that it's current, which gh hasn't answered"
        );
        drop(gh);
        settle(app, rx);
        assert_eq!(calls(fake).len(), before + 1, "and nothing after it");
        diff
    }

    #[test]
    fn a_pr_pages_patch_is_fetched_ahead_so_its_code_tab_paints_before_gh_answers() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        open(&mut app, 7);
        settle(&mut app, &rx);
        assert_eq!(
            calls(&fake),
            ["diff", "head", "blobs"],
            "the page's head pairs the diff, so no head is read before it"
        );

        let diff = code_tab_while_gh_waits(&mut app, &rx, &fake);
        assert!(diff.contains("a freshly added line"), "{diff}");
        assert!(!diff.contains("loading"), "its files are kept too: {diff}");
    }

    #[test]
    fn a_code_tab_opened_while_the_patch_is_prefetched_paints_from_the_prefetch() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.diff_gate.lock().unwrap();
        open(&mut app, 7);
        pump(&mut app, &rx, 3);
        assert!(
            calls_reach(&fake, 1, Duration::from_secs(5)),
            "the prefetch's diff"
        );
        press(&mut app, '5');
        key(&mut app, ratatui::crossterm::event::KeyCode::Enter);
        assert!(
            !calls_reach(&fake, 3, Duration::from_millis(200)),
            "the diff waits on the prefetch: {:?}",
            calls(&fake)
        );
        assert_eq!(calls(&fake), ["diff", "head"], "its head check under way");
        drop(gh);
        settle(&mut app, &rx);
        let diff = shown(&app);
        assert!(diff.contains("a freshly added line"), "{diff}");
        let mut calls = calls(&fake);
        calls.sort_unstable();
        assert_eq!(
            calls,
            ["blobs", "diff", "head", "head"],
            "one diff, one blob call"
        );
    }

    /// A reply that shows a GitHub budget under 200 warns on the status
    /// line, once for that budget's window.
    #[test]
    fn a_budget_running_low_warns_once() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        *fake.low.lock().unwrap() = Some(crate::forge::spend::Low {
            budget: "graphql".into(),
            remaining: 150,
            reset: None,
        });
        let (mut app, rx) = app(home.path(), &fake);
        open(&mut app, 7);
        pump(&mut app, &rx, 1);
        let said = app.message.take().map(|m| (m.text, m.warn));
        assert_eq!(
            said,
            Some((
                "GitHub: 150 GraphQL points left, shared with your other tools".to_owned(),
                true
            ))
        );
        settle(&mut app, &rx);
        assert!(
            app.message.is_none(),
            "{:?}",
            app.message.as_ref().map(|m| &m.text)
        );
    }

    /// The Code tab opened before the page's `Detail` lands: the diff's
    /// own load fetches the patch, and the prefetch that `Detail` starts
    /// leaves it to that load rather than fetching it too.
    #[test]
    fn a_code_tab_opened_before_the_page_lands_fetches_the_patch_once() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        let gh = fake.gate.lock().unwrap();
        let diff_gh = fake.diff_gate.lock().unwrap();
        open(&mut app, 7);
        press(&mut app, '5');
        key(&mut app, ratatui::crossterm::event::KeyCode::Enter);
        drop(gh);
        assert!(
            calls_reach(&fake, 2, Duration::from_secs(5)),
            "the load's head read and diff"
        );
        pump(&mut app, &rx, 3);
        assert!(
            !calls_reach(&fake, 3, Duration::from_millis(300)),
            "the prefetch fetched it too: {:?}",
            calls(&fake)
        );
        drop(diff_gh);
        settle(&mut app, &rx);
        let diff = shown(&app);
        assert!(diff.contains("a freshly added line"), "{diff}");
        let diffs = calls(&fake).iter().filter(|c| **c == "diff").count();
        assert_eq!(diffs, 1, "{:?}", calls(&fake));
    }

    #[test]
    fn resting_on_a_list_row_reads_its_page_and_opening_it_its_patch() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (list, _) = crate::pulls::list::List::new(
            Some("cli/cli".parse().unwrap()),
            &crate::config::PullsConfig::default(),
        );
        let (mut app, rx) = app(home.path(), &fake);
        app.stack = vec![Slot::new(Box::new(list))];
        hand(&mut app, vec![prs(&[7], 1)]);
        let woken = app.wake_due(Instant::now() + Duration::from_secs(1));
        app.run_effects(woken).unwrap();
        settle(&mut app, &rx);
        assert_eq!(asked(&fake), ["checks #7", "detail #7"]);
        assert!(calls(&fake).is_empty(), "no patch for a row only rested on");

        key(&mut app, ratatui::crossterm::event::KeyCode::Enter);
        settle(&mut app, &rx);
        assert_eq!(calls(&fake), ["diff", "head", "blobs"], "the opened page's");
        let diff = code_tab_while_gh_waits(&mut app, &rx, &fake);
        assert!(diff.contains("a freshly added line"), "{diff}");
    }

    #[test]
    fn one_patch_prefetch_runs_at_a_time_and_the_latest_goes_next() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        let head = head_of(&detail()).oid;
        let gh = fake.gate.lock().unwrap();
        for number in [1, 2, 3] {
            land(&mut app, number, detail());
        }
        // 1's diff, then its head check, held by gh.
        assert!(calls_reach(&fake, 2, Duration::from_secs(5)));
        assert!(
            !calls_reach(&fake, 3, Duration::from_millis(100)),
            "2 and 3 wait for 1"
        );
        drop(gh);
        settle(&mut app, &rx);
        assert_eq!(kept(home.path(), 1), Some(head.clone()));
        assert_eq!(kept(home.path(), 2), None, "passed over while 1 ran");
        assert_eq!(kept(home.path(), 3), Some(head));
        assert_eq!(
            calls(&fake),
            ["diff", "head", "blobs", "diff", "head"],
            "3's blobs were kept with 1's"
        );
    }

    #[test]
    fn a_patch_is_prefetched_once_per_head() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        open(&mut app, 7);
        settle(&mut app, &rx);
        press(&mut app, 'R');
        settle(&mut app, &rx);
        land(&mut app, 7, detail());
        settle(&mut app, &rx);
        assert_eq!(asked(&fake).len(), 4, "the page was fetched twice");
        assert_eq!(calls(&fake), ["diff", "head", "blobs"], "its patch once");

        let mut moved = detail();
        if let DetailKind::Pr(pr) = &mut moved.kind {
            pr.head_oid = "f00d".into();
        }
        land(&mut app, 7, moved);
        settle(&mut app, &rx);
        assert!(
            calls(&fake)[3..].contains(&"diff"),
            "a new head is fetched: {:?}",
            calls(&fake)
        );
    }

    #[test]
    fn an_issue_page_prefetches_nothing() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        let mut issue = detail();
        issue.kind = DetailKind::Issue(crate::forge::IssueState::Open);
        land(&mut app, 7, issue);
        assert!(nothing_more(&mut app, &rx));
        assert!(calls(&fake).is_empty());
    }

    #[test]
    fn a_failing_or_crashing_prefetch_says_nothing_and_the_next_still_runs() {
        for fake in [
            Fake {
                detail: Some(detail()),
                ..Fake::default()
            },
            Fake {
                diff_crash: true,
                ..github()
            },
        ] {
            let home = tempfile::tempdir().unwrap();
            let fake = Arc::new(fake);
            let (mut app, rx) = app(home.path(), &fake);
            open(&mut app, 7);
            settle(&mut app, &rx);
            assert_eq!(calls(&fake), ["diff"]);
            let page = shown(&app);
            assert!(page.contains("Mention existing branch"), "{page}");
            assert!(app.message.is_none(), "{page}");
            assert!(!page.contains("patch") && !page.contains("bug"), "{page}");
            press(&mut app, 'R');
            settle(&mut app, &rx);
            assert_eq!(calls(&fake), ["diff"], "not tried again at that head");
            land(&mut app, 8, detail());
            settle(&mut app, &rx);
            assert_eq!(calls(&fake), ["diff", "diff"], "8's ran");
        }
    }

    /// PR 7's diff pushed over what's shown, its load asked for.
    fn push_diff(app: &mut App, home: &Path) {
        let spec = crate::diff::source::Spec {
            source: crate::diff::source::Source::Pr(item(7)),
            paths: Vec::new(),
        };
        let (screen, effects) = crate::diff::screen::DiffScreen::new(
            spec,
            home.to_owned(),
            home.join("state"),
            crate::diff::layout::Mode::Inline,
            crate::diff::theme::Theme::default(),
        );
        let mut all = vec![Effect::Push(Box::new(screen.pushed(None)))];
        all.extend(effects);
        assert!(app.run_effects(all).unwrap());
    }

    fn ctrl(app: &mut App, c: char) {
        let key = KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::CONTROL,
        );
        let effects = app.handle(Msg::Input(Event::Key(key)));
        assert!(app.run_effects(effects).unwrap());
    }

    #[test]
    fn a_comment_tied_between_agents_opens_the_picker_and_stays_a_draft_until_sent() {
        use crate::agent::deliver::{Plan, Router};
        use crate::agent::rank::{RepoMatch, rank};
        use crate::agent::sendbox::tests::cand;
        use crate::diff::comments::{Review, State, Target};
        use crate::rex::client::panes::ProgramState;
        let home = tempfile::tempdir().unwrap();
        let (mut app, rx) = app(home.path(), &Arc::new(github()));
        let state = home.path().join("state");
        let mut review = Review::load(&state, "k").unwrap();
        let id = review.add(Target::Change, None, "why?".into(), jiff::Timestamp::now());
        review.save(&state).unwrap();
        let origin = Origin {
            cwd: home.path().into(),
            repo: None,
            pr: None,
            block: None,
        };
        let router = Router::offline(origin, Dirs::under(home.path()));
        let tie = Plan::Ranked(rank(
            vec![
                cand("a", RepoMatch::SameRepo, ProgramState::Idle),
                cand("b", RepoMatch::SameRepo, ProgramState::Idle),
            ],
            None,
            None,
        ));
        let send = CommentSend {
            key: "k".into(),
            ids: vec![id],
            what: String::new(),
            text: "the text".into(),
        };
        let effects = app.handle(Msg::Pick {
            router: Box::new(router),
            plan: Box::new(tie),
            send,
        });
        assert!(app.run_effects(effects).unwrap());
        assert!(
            shown(&app).contains("Send the comment to which agent?"),
            "{}",
            shown(&app)
        );
        let esc = KeyEvent::from(ratatui::crossterm::event::KeyCode::Esc);
        let effects = app.handle(Msg::Input(Event::Key(esc)));
        assert!(app.run_effects(effects).unwrap());
        let told = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the picker reports");
        // Not run: its copy would reach the real clipboard.
        let effects = app.handle(told);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Copy { text, .. } if text == "the text")),
            "{effects:?}"
        );
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Warn(w) if w
                == "Couldn't send it: no agent was picked, so nothing was sent; \
                    the text is copied and the comment kept as a draft")),
            "{effects:?}"
        );
        assert_eq!(
            Review::load(&state, "k").unwrap().comments[0].state,
            State::Draft
        );
    }

    #[test]
    fn a_palette_question_the_diff_cant_ask_yet_is_refused_so_rex_says_why() {
        let home = tempfile::tempdir().unwrap();
        let (mut app, _rx) = app(home.path(), &Arc::new(github()));
        push_diff(&mut app, home.path());
        let (reply, answer) = mpsc::channel();
        let request = crate::view::control::Request::Ask(Some("why 5?".into()));
        let effects = app.handle(Msg::Control(Incoming { request, reply }));
        assert!(app.run_effects(effects).unwrap());
        assert_eq!(
            answer.try_recv().unwrap(),
            Err("Move to a line to ask about it".to_owned())
        );
    }

    #[test]
    fn a_post_answered_after_its_diff_reopened_is_recorded_once_and_shown() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        push_diff(&mut app, home.path());
        // The patch, its contents, then that it's current.
        pump(&mut app, &rx, 3);
        for c in "jjcwhy?".chars() {
            press(&mut app, c);
        }
        ctrl(&mut app, 'g');
        press(&mut app, 'y');
        // q, and the same diff again, before GitHub's answer is handed in.
        press(&mut app, 'q');
        push_diff(&mut app, home.path());
        // Its load, however many stages, held apart from the answer.
        let mut answer = None;
        while let Ok(msg) = rx.recv_timeout(Duration::from_millis(300)) {
            if matches!(&msg, Msg::Done(done) if matches!(**done, Done::Diff(crate::diff::Done::Posted { .. })))
            {
                answer = Some(msg);
                continue;
            }
            let effects = app.handle(msg);
            assert!(app.run_effects(effects).unwrap());
        }
        // Posting it again from the reopened diff while the first post is
        // out posts nothing.
        press(&mut app, 'm');
        press(&mut app, 'p');
        if shown(&app).contains("Post this comment to") {
            press(&mut app, 'y');
        }
        let effects = app.handle(answer.expect("GitHub answered"));
        assert!(app.run_effects(effects).unwrap());
        assert!(nothing_more(&mut app, &rx));
        assert_eq!(fake.posted.lock().unwrap().len(), 1, "posted once");
        press(&mut app, 'm');
        let shown = shown(&app);
        assert!(shown.contains("  posted"), "{shown}");
        assert!(
            app.message
                .as_ref()
                .is_some_and(|m| m.text.starts_with("Posted the comment")),
            "{shown}"
        );
        let key = format!("pr cli/cli#7 {}", head_of(&detail()).oid);
        let review = crate::diff::comments::Review::load(&home.path().join("state"), &key).unwrap();
        assert!(
            review.comments[0].posted().is_some(),
            "kept in the review's file"
        );
        press(&mut app, 'p');
        assert!(
            app.message
                .as_ref()
                .is_some_and(|m| m.text.starts_with("Already posted")),
            "{:?}",
            app.message.as_ref().map(|m| &m.text)
        );
    }

    #[test]
    fn a_comment_on_a_local_diff_posts_to_its_branchs_pr_and_shows_posted() {
        let home = tempfile::tempdir().unwrap();
        let repo = crate::diff::source::tests::TempRepo::new();
        repo.git(&["remote", "add", "origin", "https://github.com/cli/cli.git"]);
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.git(&["config", "branch.feature.remote", "origin"]);
        repo.git(&["config", "branch.feature.merge", "refs/heads/feature"]);
        repo.write("app.rs", "a\nb\nc\n");
        repo.commit("init");
        repo.write("app.rs", "a\nB\nc\n");
        let fake = Arc::new(Fake {
            branch_prs: [("cli:feature".to_owned(), (7, "Tidy app.rs".to_owned()))].into(),
            ..github()
        });
        let (mut app, rx) = app(home.path(), &fake);
        let spec = crate::diff::source::Spec {
            source: crate::diff::source::Source::Uncommitted,
            paths: Vec::new(),
        };
        let (screen, effects) = crate::diff::screen::DiffScreen::new(
            spec,
            repo.path(),
            home.path().join("state"),
            crate::diff::layout::Mode::Split,
            crate::diff::theme::Theme::default(),
        );
        let mut all = vec![Effect::Push(Box::new(screen.pushed(None)))];
        all.extend(effects);
        assert!(app.run_effects(all).unwrap());
        settle(&mut app, &rx);
        for c in "jjcwhy?".chars() {
            press(&mut app, c);
        }
        ctrl(&mut app, 'g');
        settle(&mut app, &rx);
        assert!(
            shown(&app).contains("Post this comment to cli/cli#7 “Tidy app.rs”?"),
            "{}",
            shown(&app)
        );
        press(&mut app, 'y');
        settle(&mut app, &rx);
        let posted = fake.posted.lock().unwrap().clone();
        let head = head_of(&detail()).oid;
        assert!(
            matches!(posted.as_slice(), [(pr, crate::forge::Anchor::Line { commit, end: 2, .. }, body)]
                if *pr == item(7) && *commit == head && body == "why?"),
            "{posted:?}"
        );
        assert!(
            app.message
                .as_ref()
                .is_some_and(|m| m.text.starts_with("Posted the comment on app.rs:2")),
            "{:?}",
            app.message.as_ref().map(|m| &m.text)
        );
        press(&mut app, 'm');
        assert!(shown(&app).contains("  posted"), "{}", shown(&app));
    }

    /// Overwrites every review file under `home`'s state with what can't
    /// be read.
    fn corrupt_reviews(home: &Path) {
        let mut dirs = vec![home.join("state")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "json") {
                    std::fs::write(&path, "{").unwrap();
                }
            }
        }
    }

    fn message(app: &App) -> String {
        app.message
            .as_ref()
            .map(|m| m.text.clone())
            .unwrap_or_default()
    }

    /// Whether `fake` has been asked to post `count` times within 5 s.
    fn posts_reach(fake: &Fake, count: usize) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if fake.posted.lock().unwrap().len() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn a_post_its_review_file_couldnt_record_says_its_url_and_isnt_posted_again() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        push_diff(&mut app, home.path());
        pump(&mut app, &rx, 3);
        for c in "jjcwhy?".chars() {
            press(&mut app, c);
        }
        ctrl(&mut app, 'g');
        press(&mut app, 'y');
        assert!(posts_reach(&fake, 1));
        corrupt_reviews(home.path());
        pump(&mut app, &rx, 1);
        let url = "https://github.com/cli/cli/pull/7#c1";
        assert!(
            message(&app).starts_with(&format!(
                "Posted the comment: {url}, but couldn't record it"
            )),
            "{}",
            message(&app)
        );
        press(&mut app, 'm');
        press(&mut app, 'p');
        press(&mut app, 'y');
        assert_eq!(message(&app), format!("Already posted: {url}"));
        assert!(nothing_more(&mut app, &rx));
        assert_eq!(fake.posted.lock().unwrap().len(), 1, "posted once");
    }

    #[test]
    fn a_post_with_no_answer_is_given_up_on_and_only_posted_again_when_asked() {
        let home = tempfile::tempdir().unwrap();
        let fake = Arc::new(github());
        let (mut app, rx) = app(home.path(), &fake);
        push_diff(&mut app, home.path());
        pump(&mut app, &rx, 3);
        let gh = fake.post_gate.lock().unwrap();
        for c in "jjcwhy?".chars() {
            press(&mut app, c);
        }
        ctrl(&mut app, 'g');
        press(&mut app, 'y');
        assert!(posts_reach(&fake, 1));
        press(&mut app, 'm');
        press(&mut app, 'p');
        press(&mut app, 'y');
        assert!(!posts_reach_soon(&fake, 2), "on its way already");
        let given_up = app.give_up_hung(Instant::now() + POST_GIVE_UP / 2);
        assert!(given_up.is_empty(), "not yet");
        let given_up = app.give_up_hung(Instant::now() + POST_GIVE_UP);
        assert!(app.run_effects(given_up).unwrap());
        assert_eq!(
            message(&app),
            "No answer from GitHub after 60 s posting a comment to cli/cli#7, so it may or may not \
             have posted; check the PR before posting it again"
        );
        assert!(!posts_reach_soon(&fake, 2), "never posted again by itself");
        press(&mut app, 'm');
        press(&mut app, 'p');
        press(&mut app, 'y');
        assert!(posts_reach(&fake, 2), "p posts it again");
        // The given-up post fails late. It can't be told from the second
        // attempt's answer, so that attempt's guard stays: p doesn't post a
        // third copy while the second may be on its way.
        let (key, id) = app
            .posting
            .keys()
            .next()
            .cloned()
            .expect("the second is out");
        let late = Done::Diff(crate::diff::Done::Posted {
            key,
            id,
            result: Err("timed out".into()),
        });
        let effects = app.handle(Msg::Done(Box::new(late)));
        assert!(app.run_effects(effects).unwrap());
        press(&mut app, 'p');
        press(&mut app, 'y');
        assert!(!posts_reach_soon(&fake, 3), "no third copy");
        drop(gh);
        pump(&mut app, &rx, 2);
    }

    /// Whether `fake` is asked to post `count` times within 200 ms.
    fn posts_reach_soon(fake: &Fake, count: usize) -> bool {
        std::thread::sleep(Duration::from_millis(200));
        fake.posted.lock().unwrap().len() >= count
    }

    #[test]
    fn a_keyboard_that_fails_or_a_reader_that_panics_ends_the_viewer_with_why() {
        let (tx, rx) = mpsc::channel();
        let mut first = true;
        read_keys(
            move || {
                if std::mem::take(&mut first) {
                    Ok(Event::FocusGained)
                } else {
                    Err(std::io::Error::other("tty gone"))
                }
            },
            tx,
        );
        let wait = Duration::from_secs(5);
        assert!(matches!(
            rx.recv_timeout(wait),
            Ok(Msg::Input(Event::FocusGained))
        ));
        assert!(matches!(rx.recv_timeout(wait),
            Ok(Msg::Fatal(why)) if why == "couldn't read the keyboard: tty gone"));
        assert!(rx.recv_timeout(wait).is_err(), "the reader stops");

        let (tx, rx) = mpsc::channel();
        read_keys(|| panic!("bad key"), tx);
        assert!(matches!(rx.recv_timeout(wait),
            Ok(Msg::Fatal(why)) if why == "HemLock hit a bug (bad key); please report it"));
    }
}

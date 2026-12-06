//! The viewer: a stack of screens, the effects they ask for, background
//! jobs, and the loop that ties keys, jobs and control requests together.
//!
//! Screens hold plain state. A key or a finished job goes in, effects come
//! out, and only this file acts on them, so screens test without a
//! terminal, `gh` or Rex.

use super::control::{self, Incoming, Request};
use super::line;
use crate::forge::{
    Action, CheckGroup, Depth, Detail, Forge, ForgeError, ItemRef, ItemState, Kind, Listing, Scope,
    Thread,
};
use crate::paths::Dirs;
use crate::pulls::cache;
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
    /// Reads like a page, so it and its status and key lines draw in the
    /// centred [`PAGE_WIDTH`] column rather than across a wide pane.
    fn page(&self) -> bool {
        false
    }
}

/// The page column: 96 columns of text plus the 3-column gutter and the
/// 1-column margin page screens draw inside it.
const PAGE_WIDTH: u16 = 100;

/// `area` narrowed to [`PAGE_WIDTH`] and centred; all of it when narrower.
fn page_column(area: Rect) -> Rect {
    let width = area.width.min(PAGE_WIDTH);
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
    Quit,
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
    Detail(ItemRef),
    Threads(ItemRef),
    Checks(ItemRef),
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
}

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
    let mut app = App {
        stack: vec![screen],
        message: None,
        tx,
        env,
    };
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
            let mut next = rx.recv_timeout(TICK).ok();
            while let Some(msg) = next {
                let effects = self.handle(msg);
                if !self.run_effects(effects)? {
                    return Ok(());
                }
                next = rx.try_recv().ok();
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
            Msg::Done(done) => self
                .stack
                .iter_mut()
                .flat_map(|screen| screen.done(&done))
                .collect(),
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
                Effect::Push(screen) => self.stack.push(screen),
                Effect::Open(open) => match open(&self.env.dirs) {
                    Ok(effects) => queue.extend(effects),
                    Err(err) => self.warn(format!("{err:#}")),
                },
                Effect::Replace(screen) => self.stack = vec![screen],
                Effect::Pop => {
                    self.stack.pop();
                }
                Effect::Quit => return Ok(false),
            }
            if self.stack.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Starts a background job. A cached listing is read here, before the
    /// next frame, so it paints at once. With no cache, a PR listing also
    /// makes a quick call, whose rows paint while the full one runs.
    fn start(&mut self, job: Job) -> Vec<Effect> {
        if let Job::Diff(job) = job {
            let tx = self.tx.clone();
            crate::diff::start(job, self.env.forge.clone(), move |done| {
                tx.send(Msg::Done(Box::new(Done::Diff(done)))).is_ok()
            });
            return Vec::new();
        }
        let mut effects = Vec::new();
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
            let _ = tx.send(Msg::Done(Box::new(done)));
        });
        effects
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
        let message = self.message.as_ref().map(|m| (m.text.as_str(), m.warn));
        draw_screen(frame, top.as_ref(), message, now);
    }
}

/// `top` above its status line (a message, `(text, warn)`, when there is
/// one) and its key line. A page screen draws in the centred page column.
/// The status and key lines start at the column's edge when they fit from
/// there, else further left, down to one column in from the pane's edge.
/// A status line that fits nowhere wraps from the column's edge, every
/// line indented; a key line drops whole hints from its end to fit.
pub fn draw_screen(
    frame: &mut Frame,
    top: &dyn Screen,
    message: Option<(&str, bool)>,
    now: jiff::Timestamp,
) {
    let pane = frame.area();
    let column = if top.page() { page_column(pane) } else { pane };
    let (status_indent, status_line) = match message {
        // A message starts where the screen's own status line does.
        Some((text, warn)) => {
            let colour = if warn { Color::Red } else { Color::Cyan };
            let indent = if top.page() { 3 } else { 1 };
            (indent, Line::from(text.to_owned()).fg(colour))
        }
        None => line::unindent(top.status(now)),
    };
    let (keys_indent, keys) = line::unindent(top.keys());
    let right = pane.right();
    let edge = (pane.x + 1).min(right);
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
    let keys = line::fit_hints(keys, usize::from(right - natural(keys_indent).min(edge)));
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
        now,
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

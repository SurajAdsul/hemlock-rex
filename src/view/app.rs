//! The viewer: a stack of screens, the effects they ask for, background
//! jobs, and the loop that ties keys, jobs and control requests together.
//!
//! Screens hold plain state. A key or a finished job goes in, effects come
//! out, and only this file acts on them, so screens test without a
//! terminal, `gh` or Rex.

use super::control::{self, Incoming, Request};
use crate::forge::{Forge, ForgeError, ItemState, Listing, Scope};
use crate::paths::Dirs;
use crate::pulls::cache;
use crate::rex::ids::BlockId;
use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Stylize};
use ratatui::text::Line;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

pub trait Screen {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect>;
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
}

pub enum Effect {
    Fetch(Job),
    OpenBrowser(String),
    Copy {
        text: String,
        what: String,
    },
    /// A message in the status bar for a few seconds.
    Say(String),
    Push(Box<dyn Screen>),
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
            Effect::Push(_) => f.write_str("Push(..)"),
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
    },
    Diff(crate::diff::Job),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Listing {
        scope: Scope,
        state: ItemState,
        /// From the cache, with the fresh listing still to come.
        cached: bool,
        result: Result<Listing, ForgeError>,
    },
    Diff(crate::diff::Done),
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
    Done(Done),
    Control(Incoming),
}

struct App {
    stack: Vec<Box<dyn Screen>>,
    message: Option<(String, Instant)>,
    tx: Sender<Msg>,
    env: Env,
}

const MESSAGE_FOR: Duration = Duration::from_secs(4);
/// The longest the loop waits before redrawing when nothing happens.
const TICK: Duration = Duration::from_millis(100);

/// Runs the viewer on `screen` until a screen quits or the stack empties.
pub fn run(screen: Box<dyn Screen>, effects: Vec<Effect>, env: Env) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let control_tx = tx.clone();
    let server = env.block.as_ref().map(|block| {
        control::serve(
            control::socket_path(&env.dirs.state, block),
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
            if self
                .message
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed() > MESSAGE_FOR)
            {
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
                Effect::Push(screen) => self.stack.push(screen),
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
    /// next frame, so it paints at once.
    fn start(&mut self, job: Job) -> Vec<Effect> {
        let (scope, state) = match job {
            Job::List { scope, state } => (scope, state),
            Job::Diff(job) => {
                let tx = self.tx.clone();
                crate::diff::start(job, move |done| {
                    tx.send(Msg::Done(Done::Diff(done))).is_ok()
                });
                return Vec::new();
            }
        };
        let mut effects = Vec::new();
        if let Some(listing) = cache::load(&self.env.dirs.cache, &scope, state) {
            let done = Done::Listing {
                scope: scope.clone(),
                state,
                cached: true,
                result: Ok(listing),
            };
            for screen in &mut self.stack {
                effects.extend(screen.done(&done));
            }
        }
        let forge = self.env.forge.clone();
        let cache_dir = self.env.dirs.cache.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = forge.list(&scope, state);
            if let Ok(listing) = &result {
                let _ = cache::store(&cache_dir, listing);
            }
            let _ = tx.send(Msg::Done(Done::Listing {
                scope,
                state,
                cached: false,
                result,
            }));
        });
        effects
    }

    fn say(&mut self, text: String) {
        self.message = Some((text, Instant::now()));
    }

    fn draw(&self, frame: &mut Frame, now: jiff::Timestamp) {
        let Some(top) = self.stack.last() else {
            return;
        };
        let [body, status, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        top.draw(frame, body, now);
        let status_line = match &self.message {
            Some((text, _)) => Line::from(format!(" {text}")).fg(Color::Cyan),
            None => top.status(now),
        };
        frame.render_widget(status_line, status);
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

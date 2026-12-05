//! The picker's event loop: terminal keys into the reducer, effects out.

use super::state::{Context, Effect, Event, Screen, choose, update};
use super::view::draw;
use crate::paths::Dirs;
use crate::prompts::model::PromptId;
use crate::prompts::paste::{Target, deliver};
use crate::prompts::store::{self, Library};
use crate::prompts::template::Builtins;
use crate::prompts::{now, open_in_editor, vars};
use crate::rex::client::Rex;
use anyhow::{Context as _, Result};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::{execute, terminal};
use std::io::stdout;

/// Everything the picker works with, loaded once and again after an edit.
struct Session {
    rex: Rex,
    dirs: Dirs,
    target: Target,
    lib: Library,
    builtins: Builtins,
    warning: Option<String>,
}

impl Session {
    fn open(target: Target, rex: Rex) -> Result<Session> {
        let dirs = Dirs::from_env()?;
        let (lib, warnings) = Library::load(&dirs)?;
        let builtins = resolve_builtins(&lib, &target);
        Ok(Session {
            rex,
            dirs,
            target,
            lib,
            builtins,
            warning: warnings.into_iter().next(),
        })
    }

    fn reload(&mut self) -> Result<()> {
        let (lib, warnings) = Library::load(&self.dirs)?;
        self.builtins = resolve_builtins(&lib, &self.target);
        self.lib = lib;
        self.warning = warnings.into_iter().next();
        Ok(())
    }

    fn cx(&self) -> Context<'_> {
        Context {
            lib: &self.lib,
            target: &self.target,
            builtins: &self.builtins,
            now: now(),
        }
    }

    fn deliver(&self, prompt: &PromptId, keys: &str) -> Result<()> {
        deliver(&self.rex, &self.target, keys)?;
        store::record_use(&self.dirs, prompt, now())
    }
}

/// Only the builtins some prompt uses, so the clipboard is read only when
/// a prompt wants it.
fn resolve_builtins(lib: &Library, target: &Target) -> Builtins {
    let needed: std::collections::BTreeSet<_> =
        lib.prompts.iter().flat_map(|p| p.body.builtins()).collect();
    vars::resolve(needed, target.cwd.as_deref())
}

/// Runs the popup. `start` opens straight on one prompt (its form, or its
/// confirmation), which is how `hemlock prompts paste` hands over.
pub fn pick(target: Target, rex: Rex, start: Option<PromptId>) -> Result<()> {
    let mut session = Session::open(target, rex)?;
    let mut screen = Screen::browse();
    if let Some(id) = start {
        let prompt = session
            .lib
            .get(&id)
            .with_context(|| format!("there's no prompt {id}"))?;
        let (next, effect) = choose(prompt, prompt.submit, &session.cx());
        if let Effect::Deliver { prompt, keys } = effect {
            return session.deliver(&prompt, &keys);
        }
        screen = next;
    }

    let mut terminal = enter()?;
    let outcome = event_loop(&mut terminal, &mut session, screen);
    leave();
    match outcome? {
        Some((prompt, keys)) => session.deliver(&prompt, &keys),
        None => session
            .rex
            .focus_block(&session.target.session, &session.target.block),
    }
}

/// Returns what to paste, or `None` when the user quit.
fn event_loop(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    mut screen: Screen,
) -> Result<Option<(PromptId, String)>> {
    loop {
        terminal.draw(|frame| draw(frame, &screen, &session.cx(), session.warning.as_deref()))?;
        let Some(ev) = translate(event::read()?) else {
            continue;
        };
        let effect;
        (screen, effect) = update(screen, ev, &session.cx());
        match effect {
            Effect::None => {}
            Effect::Quit => return Ok(None),
            Effect::Deliver { prompt, keys } => return Ok(Some((prompt, keys))),
            Effect::OpenEditor(id) => {
                let path = store::path_of(&session.dirs, &id);
                suspended(terminal, || open_in_editor(&path))?;
                session.reload()?;
            }
            Effect::NewPrompt => {
                suspended(terminal, || {
                    open_in_editor(&store::create(&session.dirs, None)?)
                })?;
                session.reload()?;
            }
        }
    }
}

/// Hands the terminal to another program, such as the editor, and back.
fn suspended(terminal: &mut DefaultTerminal, run: impl FnOnce() -> Result<()>) -> Result<()> {
    leave();
    let result = run();
    *terminal = enter()?;
    result
}

/// Takes over the screen. Asks for the kitty keyboard protocol where the
/// terminal has it, which is what tells shift+enter from enter.
fn enter() -> Result<DefaultTerminal> {
    let terminal = ratatui::try_init()?;
    if terminal::supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(terminal)
}

fn leave() {
    let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    ratatui::restore();
}

/// Terminal keys to picker events. ctrl+s and alt+enter stand in for
/// shift+enter where the terminal can't tell it from enter.
fn translate(ev: event::Event) -> Option<Event> {
    let event::Event::Key(KeyEvent {
        code,
        modifiers,
        kind,
        ..
    }) = ev
    else {
        return None;
    };
    if kind == KeyEventKind::Release {
        return None;
    }
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let alt = modifiers.contains(KeyModifiers::ALT);
    Some(match code {
        KeyCode::Enter if modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => {
            Event::SubmitEnter
        }
        KeyCode::Enter => Event::Enter,
        KeyCode::Char('s') if ctrl => Event::SubmitEnter,
        KeyCode::Char('e') if ctrl => Event::Edit,
        KeyCode::Char('n') if ctrl => Event::New,
        KeyCode::Char('c') if ctrl => Event::Esc,
        KeyCode::Char(c) if !ctrl && !alt => Event::Char(c),
        KeyCode::Esc => Event::Esc,
        KeyCode::Backspace => Event::Backspace,
        KeyCode::Up => Event::Up,
        KeyCode::Down => Event::Down,
        KeyCode::Tab => Event::Tab,
        KeyCode::BackTab => Event::BackTab,
        _ => return None,
    })
}

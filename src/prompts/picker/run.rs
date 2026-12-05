//! The picker's event loop: terminal keys into the reducer, effects out.

use super::state::{Change, Context, Effect, Event, Paste, Screen, choose, select, update};
use super::view::{draw, draw_undelivered, page_size};
use crate::paths::Dirs;
use crate::prompts::model::PromptId;
use crate::prompts::paste::{Target, Undelivered, deliver};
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
    /// The list's height when last drawn.
    page: usize,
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
            page: 1,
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
            page: self.page,
        }
    }

    /// Pastes into the target. On success counts the use; on failure the
    /// failure screen says where the text went.
    fn deliver(&self, paste: &Paste) -> Result<Option<Screen>> {
        match deliver(&self.rex, &self.target, &paste.text, &paste.keys) {
            Ok(()) => store::record_use(&self.dirs, &paste.prompt, now()).map(|()| None),
            Err(undelivered) => Ok(Some(Screen::Failed(undelivered))),
        }
    }

    /// Gives focus back to the target, if it's still there.
    fn refocus(&self) {
        let _ = self
            .rex
            .focus_block(&self.target.session, &self.target.block);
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
    let (screen, effect) = match start {
        Some(id) => {
            let prompt = session
                .lib
                .get(&id)
                .with_context(|| format!("there's no prompt {id}"))?;
            choose(prompt, prompt.submit, &session.cx())
        }
        None => (Screen::browse(), Effect::None),
    };
    let mut terminal = enter()?;
    let outcome = event_loop(&mut terminal, &mut session, screen, effect);
    leave();
    outcome
}

/// Shows why a paste from `hemlock prompts paste` didn't land, until a key
/// is pressed. That command has no screen of its own, so it opens a popup
/// running this.
pub fn show_undelivered(undelivered: &Undelivered) -> Result<()> {
    let mut terminal = enter()?;
    let outcome = (|| loop {
        terminal.draw(|frame| draw_undelivered(frame, undelivered))?;
        if translate(event::read()?).is_some() {
            return Ok(());
        }
    })();
    leave();
    outcome
}

/// Carries out each effect, then draws and waits for the next key. Ends
/// once a paste lands or the user quits.
fn event_loop(
    terminal: &mut DefaultTerminal,
    session: &mut Session,
    mut screen: Screen,
    mut effect: Effect,
) -> Result<()> {
    loop {
        match effect {
            Effect::None => {}
            Effect::Quit => {
                session.refocus();
                return Ok(());
            }
            Effect::Deliver(paste) => match session.deliver(&paste)? {
                None => return Ok(()),
                Some(failed) => screen = failed,
            },
            Effect::Change(change) => {
                let applied = apply(terminal, session, change);
                session.reload()?;
                screen = match applied {
                    Ok(Some(id)) => select(screen, &id, &session.cx()),
                    Ok(None) => screen,
                    Err(err) => Screen::Notice {
                        message: format!("{err:#}"),
                        back: Box::new(screen),
                    },
                };
            }
        }
        // Redraws on every terminal event, a resize included.
        let ev = loop {
            let mut page = session.page;
            terminal.draw(|frame| {
                page = page_size(frame.area());
                draw(frame, &screen, &session.cx(), session.warning.as_deref());
            })?;
            session.page = page;
            if let Some(ev) = translate(event::read()?) {
                break ev;
            }
        };
        (screen, effect) = update(screen, ev, &session.cx());
    }
}

/// Makes one change to the library on disk. Returns the prompt the list's
/// selection should follow afterwards.
fn apply(
    terminal: &mut DefaultTerminal,
    session: &Session,
    change: Change,
) -> Result<Option<PromptId>> {
    let dirs = &session.dirs;
    match change {
        Change::Edit(id) => {
            suspended(terminal, || open_in_editor(&store::path_of(dirs, &id)))?;
            Ok(Some(id))
        }
        Change::New => {
            suspended(terminal, || open_in_editor(&store::create(dirs, None)?))?;
            Ok(None)
        }
        Change::Delete(id) => store::remove(dirs, &id).map(|()| None),
        Change::SetPin { prompt, slot } => {
            store::set_pinned(dirs, &prompt, slot)?;
            Ok(Some(prompt))
        }
        Change::Duplicate(id) => {
            let copy = store::duplicate(dirs, &id)?;
            suspended(terminal, || open_in_editor(&store::path_of(dirs, &copy)))?;
            Ok(Some(copy))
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
        KeyCode::Char('d') if ctrl => Event::Delete,
        KeyCode::Char('p') if ctrl => Event::Pin,
        KeyCode::Char('y') if ctrl => Event::Duplicate,
        KeyCode::Char('u') if ctrl => Event::ClearLine,
        KeyCode::Char('w') if ctrl => Event::DeleteWord,
        KeyCode::Backspace if ctrl || alt => Event::DeleteWord,
        KeyCode::Char('c') if ctrl => Event::Esc,
        KeyCode::Char(c) if !ctrl && !alt => Event::Char(c),
        KeyCode::Esc => Event::Esc,
        KeyCode::Backspace => Event::Backspace,
        KeyCode::Up => Event::Up,
        KeyCode::Down => Event::Down,
        KeyCode::Tab => Event::Tab,
        KeyCode::BackTab => Event::BackTab,
        KeyCode::PageUp => Event::PageUp,
        KeyCode::PageDown => Event::PageDown,
        KeyCode::Home => Event::Home,
        KeyCode::End => Event::End,
        KeyCode::Modifier(_) => return None,
        _ => Event::Other,
    })
}

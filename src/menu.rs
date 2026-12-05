//! Bare `hl`: pick a feature, then run it in this pane.

use crate::features::{FEATURES, MenuEntry};
use crate::paths::invoked_binary;
use crate::prompts::picker::view::{SELECTED, hint};
use anyhow::{Context, Result};
use ratatui::Frame;
use ratatui::crossterm::event::{self, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState};
use std::os::unix::process::CommandExt;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Enter,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Select(usize),
    Run(usize),
    Quit,
}

fn step(selected: usize, len: usize, key: Key) -> Step {
    match key {
        Key::Up => Step::Select(selected.saturating_sub(1)),
        Key::Down => Step::Select((selected + 1).min(len.saturating_sub(1))),
        Key::Enter if len > 0 => Step::Run(selected),
        Key::Enter | Key::Quit => Step::Quit,
    }
}

/// Shows the menu; Enter replaces this process with the chosen feature,
/// so it runs in this pane. Esc quits.
pub fn run() -> Result<()> {
    let entries: Vec<&MenuEntry> = FEATURES.iter().filter_map(|f| f.menu.as_ref()).collect();
    let mut terminal = ratatui::try_init()?;
    let mut selected = 0;
    let chosen = loop {
        terminal.draw(|frame| draw(frame, &entries, selected))?;
        let Some(key) = translate(event::read()?) else {
            continue;
        };
        match step(selected, entries.len(), key) {
            Step::Select(i) => selected = i,
            Step::Run(i) => break Some(entries[i]),
            Step::Quit => break None,
        }
    };
    ratatui::restore();
    let Some(entry) = chosen else {
        return Ok(());
    };
    let bin = invoked_binary()?;
    let err = Command::new(&bin).args(entry.args).exec();
    Err(err).with_context(|| format!("running {} {}", bin.display(), entry.args.join(" ")))
}

fn draw(frame: &mut Frame, entries: &[&MenuEntry], selected: usize) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    frame.render_widget(Line::from(" HemLock ").add_modifier(Modifier::BOLD), header);
    let width = entries.iter().map(|e| e.title.len()).max().unwrap_or(0);
    let items: Vec<ListItem> = entries
        .iter()
        .map(|e| {
            ListItem::new(Line::from(vec![
                Span::raw(format!(" {:<width$}  ", e.title)),
                Span::raw(e.subtitle).fg(Color::Gray),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(Block::bordered())
        .highlight_style(SELECTED);
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, body, &mut state);
    frame.render_widget(hint("⏎ open · ↑↓ move · esc quit"), footer);
}

fn translate(ev: event::Event) -> Option<Key> {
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
    Some(match code {
        KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => Key::Quit,
        KeyCode::Up | KeyCode::Char('k') => Key::Up,
        KeyCode::Down | KeyCode::Char('j') => Key::Down,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc | KeyCode::Char('q') => Key::Quit,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_move_within_the_list() {
        assert_eq!(step(0, 3, Key::Up), Step::Select(0));
        assert_eq!(step(0, 3, Key::Down), Step::Select(1));
        assert_eq!(step(2, 3, Key::Down), Step::Select(2));
    }

    #[test]
    fn enter_runs_the_selected_entry_and_esc_quits() {
        assert_eq!(step(1, 3, Key::Enter), Step::Run(1));
        assert_eq!(step(1, 3, Key::Quit), Step::Quit);
        assert_eq!(step(0, 0, Key::Enter), Step::Quit);
    }

    #[test]
    fn every_menu_entry_runs_a_real_command() {
        use clap::CommandFactory;
        for entry in FEATURES.iter().filter_map(|f| f.menu.as_ref()) {
            let argv = std::iter::once("hl").chain(entry.args.iter().copied());
            let parsed = crate::Cli::command().try_get_matches_from(argv);
            assert!(parsed.is_ok(), "{}: {:?}", entry.title, parsed.err());
        }
    }
}

//! The send menu: pick what to send an agent about a PR (decision 10).
//! Picking gathers the PR's threads or failing log, fills in the prompt,
//! and hands it to the send box, which shows where it will go.

use super::send::{self, PrFacts, SendAction, Source};
use crate::agent::gather::{Origin, PrOrigin};
use crate::agent::sendbox::{Mode, SendBox};
use crate::config::Config;
use crate::paths::Dirs;
use crate::prompts::store::Library;
use crate::view::app::{Done, Effect, Job, Paint, Screen};
use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

pub struct SendMenu {
    pr: PrFacts,
    actions: Vec<SendAction>,
    selected: usize,
    stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Picking,
    /// Asking the forge for what the picked action's text needs.
    Gathering(usize),
    Failed(String),
}

/// The effects that push the send menu for `pr`: the actions from the
/// prompt library and `[pulls] hide`, minus those that don't apply.
pub fn open(pr: PrFacts, dirs: &Dirs) -> Result<Vec<Effect>> {
    let config = Config::load(&dirs.config_file)?;
    let (library, _) = Library::load(dirs)?;
    let actions: Vec<SendAction> = send::actions(&library, &config.pulls)
        .into_iter()
        .filter(|a| a.applies(&pr))
        .collect();
    if actions.is_empty() {
        return Ok(vec![Effect::Say(format!(
            "Nothing to send about {}: no failing check, no unresolved comment, \
             and no prompt tagged pr",
            pr.item
        ))]);
    }
    Ok(vec![Effect::Push(Box::new(SendMenu::new(pr, actions)))])
}

impl SendMenu {
    pub fn new(pr: PrFacts, actions: Vec<SendAction>) -> SendMenu {
        SendMenu {
            pr,
            actions,
            selected: 0,
            stage: Stage::Picking,
        }
    }

    fn pick(&mut self, at: usize) -> Vec<Effect> {
        let Some(action) = self.actions.get(at) else {
            return Vec::new();
        };
        self.selected = at;
        self.stage = Stage::Gathering(at);
        vec![Effect::Fetch(Job::SendContext {
            pr: self.pr.clone(),
            action: action.clone(),
        })]
    }

    /// The send box for the filled-in text. Built when the effect runs:
    /// it starts finding agent panes, from this pane, at once.
    fn send_box(&self, action: &SendAction, text: String) -> Effect {
        let title = format!("{} · {}", action.title, self.pr.item);
        let pr = PrOrigin {
            item: self.pr.item.clone(),
            head: self.pr.branch.clone(),
        };
        Effect::Open(Box::new(move |_| {
            let mut origin = Origin::here()?;
            origin.pr = Some(pr);
            Ok(vec![
                Effect::Pop,
                Effect::Push(Box::new(SendBox::new(
                    origin,
                    text,
                    Some(title),
                    Mode::Send,
                ))),
            ])
        }))
    }
}

impl Screen for SendMenu {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if matches!(self.stage, Stage::Gathering(_)) {
            return match key.code {
                KeyCode::Esc | KeyCode::Char('q') => vec![Effect::Pop],
                KeyCode::Char('c') if ctrl => vec![Effect::Quit],
                _ => Vec::new(),
            };
        }
        let last = self.actions.len().saturating_sub(1);
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Esc | KeyCode::Char('q') => return vec![Effect::Pop],
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(last),
            KeyCode::Enter => return self.pick(self.selected),
            KeyCode::Char(d @ '1'..='9') => return self.pick(d as usize - '1' as usize),
            _ => {}
        }
        Vec::new()
    }

    fn done(&mut self, done: &Done) -> Vec<Effect> {
        let Done::SendContext {
            item,
            action,
            result,
        } = done
        else {
            return Vec::new();
        };
        let Stage::Gathering(at) = self.stage else {
            return Vec::new();
        };
        // A menu closed while gathering may leave a result for another
        // action behind.
        if *item != self.pr.item || *action != self.actions[at] {
            return Vec::new();
        }
        match result {
            Ok(context) => {
                self.stage = Stage::Picking;
                vec![self.send_box(action, send::render(action, context))]
            }
            Err(err) => {
                self.stage = Stage::Failed(format!("Couldn't gather the PR's context: {err}"));
                Vec::new()
            }
        }
    }

    fn draw(&self, frame: &mut Frame, area: Rect, _: Paint) {
        let mut lines = vec![Line::default()];
        for (n, action) in self.actions.iter().enumerate() {
            let picked = n == self.selected;
            let marker = if picked {
                Span::raw(" ▌ ").fg(Color::Cyan)
            } else {
                Span::raw("   ")
            };
            let title = Span::raw(action.title.clone());
            let note = match &action.source {
                Source::BuiltIn => "built in".to_owned(),
                Source::Customized(id) => format!("your wording, {id}"),
                Source::Library(id) => format!("prompt {id}"),
            };
            lines.push(Line::from(vec![
                marker,
                Span::raw(format!("{}  ", n + 1)).fg(Color::DarkGray),
                if picked { title.bold() } else { title },
                Span::raw(format!("  {note}")).fg(Color::DarkGray),
            ]));
        }
        lines.push(Line::default());
        lines.push(match &self.stage {
            Stage::Picking => Line::default(),
            Stage::Gathering(at) => Line::from(format!(
                "   Gathering what \"{}\" needs from {}…",
                self.actions[*at].title, self.pr.item
            ))
            .fg(Color::Cyan),
            Stage::Failed(err) => Line::from(format!("   {err}")).fg(Color::Red),
        });
        let title = format!(" Send {} to an agent ", self.pr.item);
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(title)),
            area,
        );
    }

    fn status(&self, _: Paint) -> Line<'static> {
        Line::from(format!(" {} · {}", self.pr.title, self.pr.branch)).fg(Color::DarkGray)
    }

    fn keys(&self) -> Line<'static> {
        Line::from(" ↑↓ pick · enter or 1-9 choose · esc back").fg(Color::DarkGray)
    }

    /// Opened from the PR list or page, so it keeps their column.
    fn page(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{ForgeError, ItemRef};
    use crate::pulls::send::PrContext;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn facts(failing: bool, unresolved: bool) -> PrFacts {
        PrFacts {
            item: ItemRef {
                repo: "o/r".parse().unwrap(),
                number: 3,
            },
            title: "Add multiply".into(),
            branch: "add-multiply".into(),
            failing,
            unresolved,
        }
    }

    fn menu(home: &std::path::Path, pr: PrFacts) -> Vec<Effect> {
        open(pr, &Dirs::under(home)).unwrap()
    }

    fn shown(screen: &dyn Screen) -> String {
        let mut terminal = Terminal::new(TestBackend::new(70, 8)).unwrap();
        terminal
            .draw(|f| {
                screen.draw(
                    f,
                    f.area(),
                    crate::view::app::Paint::at(jiff::Timestamp::now()),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..8)
            .map(|y| (0..70).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    #[test]
    fn the_menu_lists_what_applies_and_says_so_when_nothing_does() {
        let home = tempfile::tempdir().unwrap();
        let effects = menu(home.path(), facts(false, false));
        assert!(
            matches!(effects.as_slice(), [Effect::Say(s)] if s.starts_with("Nothing to send about o/r#3")),
            "{effects:?}"
        );
        let prompts = home.path().join("prompts");
        std::fs::create_dir_all(&prompts).unwrap();
        std::fs::write(
            prompts.join("pr-explain.md"),
            "---\ntitle: Explain it\ntags: [pr]\n---\nExplain {{pr.title}}.",
        )
        .unwrap();
        let Some(Effect::Push(screen)) = menu(home.path(), facts(true, false)).pop() else {
            panic!("a menu");
        };
        let text = shown(screen.as_ref());
        assert!(text.contains("▌ 1  Fix failing check  built in"), "{text}");
        assert!(text.contains("2  Explain it  prompt pr-explain"), "{text}");
        assert!(!text.contains("Address review comments"), "{text}");
    }

    #[test]
    fn picking_gathers_the_context_then_opens_the_send_box() {
        let library = Library {
            prompts: Vec::new(),
            usage: Default::default(),
        };
        let all = send::actions(&library, &Default::default());
        let mut menu = SendMenu::new(facts(true, true), all.clone());
        menu.key(key(KeyCode::Down));
        let effects = menu.key(key(KeyCode::Enter));
        assert!(
            matches!(effects.as_slice(), [Effect::Fetch(Job::SendContext { action, .. })] if *action == all[1]),
            "{effects:?}"
        );
        assert!(shown(&menu).contains("Gathering what \"Fix failing check\" needs from o/r#3"));
        assert!(menu.key(key(KeyCode::Char('1'))).is_empty(), "busy");

        let other = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 4,
        };
        let failed = Err(ForgeError::Network("i/o timeout".into()));
        assert!(
            menu.done(&Done::SendContext {
                item: other,
                action: all[1].clone(),
                result: failed.clone()
            })
            .is_empty()
        );
        menu.done(&Done::SendContext {
            item: facts(true, true).item,
            action: all[1].clone(),
            result: failed,
        });
        assert!(
            shown(&menu).contains("Couldn't gather the PR's context: network error: i/o timeout")
        );

        menu.key(key(KeyCode::Char('2')));
        let context = PrContext {
            repo: "o/r".parse().unwrap(),
            number: 3,
            title: "Add multiply".into(),
            branch: "add-multiply".into(),
            comments: String::new(),
            failed_log: "error: test_parse_rows failed".into(),
        };
        let late = menu.done(&Done::SendContext {
            item: facts(true, true).item,
            action: all[0].clone(),
            result: Ok(context.clone()),
        });
        assert!(late.is_empty(), "a result for another action: {late:?}");
        assert!(shown(&menu).contains("Gathering what \"Fix failing check\""));
        let effects = menu.done(&Done::SendContext {
            item: facts(true, true).item,
            action: all[1].clone(),
            result: Ok(context),
        });
        assert!(
            matches!(effects.as_slice(), [Effect::Open(_)]),
            "{effects:?}"
        );
        assert!(matches!(
            menu.key(key(KeyCode::Esc)).as_slice(),
            [Effect::Pop]
        ));
    }
}

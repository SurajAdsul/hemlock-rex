//! The picker as a pure state machine: a screen and an event in, the next
//! screen and one effect for the event loop to carry out.

use crate::prompts::model::{Prompt, PromptId};
use crate::prompts::rank::rank;
use crate::prompts::store::Library;
use crate::prompts::template::{Bindings, Builtins, render, user_vars};
use crate::rex::paste::{Encoded, Target, Undelivered, encode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Browse(Browse),
    /// Asks for the prompt's own variables, one field each.
    Fill {
        prompt: PromptId,
        fields: Vec<(String, String)>,
        focus: usize,
        submit: bool,
    },
    /// The pane would run raw multi-line text line by line; ask first.
    Confirm(Paste),
    /// The pane didn't take the paste; says where the text went.
    Failed(Undelivered),
    /// Asks before deleting a prompt's file.
    ConfirmDelete {
        prompt: PromptId,
        back: Browse,
    },
    /// A one-line message over another screen; any key dismisses it.
    Notice {
        message: String,
        back: Box<Screen>,
    },
}

/// The list: what's typed in the search box and which row is selected.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Browse {
    pub query: String,
    pub selected: usize,
}

/// A prompt rendered for the pane: `text` as written, `keys` as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paste {
    pub prompt: PromptId,
    pub text: String,
    pub keys: String,
}

/// Keys, already translated from the terminal's encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Char(char),
    Backspace,
    Up,
    Down,
    Tab,
    BackTab,
    Enter,
    /// Paste and press Enter: shift+enter, alt+enter or ctrl+s.
    SubmitEnter,
    Esc,
    Edit,
    New,
    Delete,
    Pin,
    Duplicate,
    PageUp,
    PageDown,
    Home,
    End,
    /// Clear the search box or the form field: ctrl+u.
    ClearLine,
    /// Delete the word before the cursor: ctrl+w.
    DeleteWord,
    /// Any other key; only "press any key" screens act on it.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    Change(Change),
    Deliver(Paste),
    Quit,
}

/// A change to the library on disk. The loop reloads the library after each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Open the prompt's file in `$EDITOR`.
    Edit(PromptId),
    /// Write a new prompt in `$EDITOR`.
    New,
    Delete(PromptId),
    /// Pin to a slot, or unpin with `None`.
    SetPin {
        prompt: PromptId,
        slot: Option<u8>,
    },
    /// Copy the prompt to a new id, then open the copy in `$EDITOR`.
    Duplicate(PromptId),
}

/// What the picker reads but never changes.
pub struct Context<'a> {
    pub lib: &'a Library,
    pub target: &'a Target,
    pub builtins: &'a Builtins,
    pub now: i64,
    /// How many rows the list shows, for PageUp and PageDown.
    pub page: usize,
}

impl Screen {
    pub fn browse() -> Screen {
        Screen::Browse(Browse::default())
    }
}

/// Moves the list's selection onto `id`, if the list shows it.
pub fn select(screen: Screen, id: &PromptId, cx: &Context) -> Screen {
    let Screen::Browse(mut state) = screen else {
        return screen;
    };
    if let Some(row) = visible(&state.query, cx).iter().position(|p| &p.id == id) {
        state.selected = row;
    }
    Screen::Browse(state)
}

/// The lowest pin slot no prompt holds.
fn free_slot(lib: &Library) -> Option<u8> {
    (1..=9).find(|slot| lib.prompts.iter().all(|p| p.pinned != Some(*slot)))
}

const SLOTS_FULL: &str = "All nine pin slots are taken. Unpin a prompt with ^P first.";

/// The prompts the browse list shows for `query`, best first.
pub fn visible<'a>(query: &str, cx: &Context<'a>) -> Vec<&'a Prompt> {
    rank(cx.lib, query, &cx.target.app, cx.now)
}

pub fn update(screen: Screen, ev: Event, cx: &Context) -> (Screen, Effect) {
    match screen {
        Screen::Browse(state) => browse(state, ev, cx),
        Screen::Fill {
            prompt,
            fields,
            focus,
            submit,
        } => fill(prompt, fields, focus, submit, ev, cx),
        Screen::Confirm(paste) => match ev {
            Event::Enter | Event::SubmitEnter | Event::Char('y') => {
                (Screen::browse(), Effect::Deliver(paste))
            }
            Event::Esc | Event::Char('n') => (Screen::browse(), Effect::None),
            _ => (Screen::Confirm(paste), Effect::None),
        },
        Screen::Failed(failed) => (Screen::Failed(failed), Effect::Quit),
        Screen::ConfirmDelete { prompt, back } => match ev {
            Event::Char('y') => (Screen::Browse(back), Effect::Change(Change::Delete(prompt))),
            Event::Char('n') | Event::Esc => (Screen::Browse(back), Effect::None),
            _ => (Screen::ConfirmDelete { prompt, back }, Effect::None),
        },
        Screen::Notice { back, .. } => (*back, Effect::None),
    }
}

fn browse(mut state: Browse, ev: Event, cx: &Context) -> (Screen, Effect) {
    let shown = visible(&state.query, cx);
    let last = shown.len().saturating_sub(1);
    // The list can shrink under the selection, as when a prompt is deleted.
    state.selected = state.selected.min(last);
    let current = shown.get(state.selected).copied();
    let effect = match (ev, current) {
        (Event::Char(c @ '1'..='9'), _) if state.query.is_empty() => {
            let slot = c.to_digit(10).and_then(|d| u8::try_from(d).ok());
            if let Some(prompt) = cx.lib.prompts.iter().find(|p| p.pinned == slot) {
                return choose(prompt, prompt.submit, cx);
            }
            Effect::None
        }
        (Event::Char(c), _) => {
            state.query.push(c);
            state.selected = 0;
            Effect::None
        }
        (Event::Backspace, _) => {
            state.query.pop();
            state.selected = 0;
            Effect::None
        }
        (Event::Up | Event::BackTab, _) => {
            state.selected = state.selected.saturating_sub(1);
            Effect::None
        }
        (Event::Down | Event::Tab, _) => {
            state.selected = (state.selected + 1).min(last);
            Effect::None
        }
        (Event::PageUp, _) => {
            state.selected = state.selected.saturating_sub(cx.page);
            Effect::None
        }
        (Event::PageDown, _) => {
            state.selected = (state.selected + cx.page).min(last);
            Effect::None
        }
        (Event::Home, _) => {
            state.selected = 0;
            Effect::None
        }
        (Event::End, _) => {
            state.selected = last;
            Effect::None
        }
        (Event::ClearLine, _) => {
            state.query.clear();
            state.selected = 0;
            Effect::None
        }
        (Event::DeleteWord, _) => {
            delete_word(&mut state.query);
            state.selected = 0;
            Effect::None
        }
        (Event::Other, _) => Effect::None,
        (Event::Enter, Some(prompt)) => return choose(prompt, prompt.submit, cx),
        (Event::SubmitEnter, Some(prompt)) => return choose(prompt, true, cx),
        (Event::Edit, Some(prompt)) => Effect::Change(Change::Edit(prompt.id.clone())),
        (Event::New, _) => Effect::Change(Change::New),
        (Event::Delete, Some(prompt)) => {
            let prompt = prompt.id.clone();
            return (
                Screen::ConfirmDelete {
                    prompt,
                    back: state,
                },
                Effect::None,
            );
        }
        (Event::Pin, Some(prompt)) => {
            let slot = match prompt.pinned {
                Some(_) => None,
                None => match free_slot(cx.lib) {
                    Some(slot) => Some(slot),
                    None => {
                        let back = Box::new(Screen::Browse(state));
                        let message = SLOTS_FULL.to_owned();
                        return (Screen::Notice { message, back }, Effect::None);
                    }
                },
            };
            let prompt = prompt.id.clone();
            Effect::Change(Change::SetPin { prompt, slot })
        }
        (Event::Duplicate, Some(prompt)) => Effect::Change(Change::Duplicate(prompt.id.clone())),
        (Event::Esc, _) => Effect::Quit,
        // The rest act on the selected prompt, and nothing matches.
        (_, None) => Effect::None,
    };
    (Screen::Browse(state), effect)
}

fn fill(
    prompt_id: PromptId,
    mut fields: Vec<(String, String)>,
    focus: usize,
    submit: bool,
    ev: Event,
    cx: &Context,
) -> (Screen, Effect) {
    let Some(prompt) = cx.lib.get(&prompt_id) else {
        return (Screen::browse(), Effect::None);
    };
    let last = fields.len().saturating_sub(1);
    let mut focus = focus.min(last);
    match ev {
        Event::Char(c) => fields[focus].1.push(c),
        Event::Backspace => {
            fields[focus].1.pop();
        }
        Event::Tab | Event::Down => focus = if focus == last { 0 } else { focus + 1 },
        Event::BackTab | Event::Up => focus = if focus == 0 { last } else { focus - 1 },
        Event::Enter if focus < last => focus += 1,
        Event::Enter => return finish(prompt, &fields, submit, cx),
        Event::SubmitEnter => return finish(prompt, &fields, true, cx),
        Event::Esc => return (Screen::browse(), Effect::None),
        Event::ClearLine => fields[focus].1.clear(),
        Event::DeleteWord => delete_word(&mut fields[focus].1),
        Event::Edit
        | Event::New
        | Event::Delete
        | Event::Pin
        | Event::Duplicate
        | Event::PageUp
        | Event::PageDown
        | Event::Home
        | Event::End
        | Event::Other => {}
    }
    (
        Screen::Fill {
            prompt: prompt_id,
            fields,
            focus,
            submit,
        },
        Effect::None,
    )
}

/// Drops the last word and the spaces after it, as ctrl+w does in a shell.
fn delete_word(text: &mut String) {
    let kept = text
        .trim_end()
        .trim_end_matches(|c: char| !c.is_whitespace())
        .len();
    text.truncate(kept);
}

/// Picking a prompt: its form if it has variables, else straight to paste.
pub fn choose(prompt: &Prompt, submit: bool, cx: &Context) -> (Screen, Effect) {
    let names = user_vars(&prompt.body);
    if names.is_empty() {
        return finish(prompt, &[], submit, cx);
    }
    let fields = names
        .into_iter()
        .map(|n| (n.to_owned(), String::new()))
        .collect();
    (
        Screen::Fill {
            prompt: prompt.id.clone(),
            fields,
            focus: 0,
            submit,
        },
        Effect::None,
    )
}

fn finish(
    prompt: &Prompt,
    user: &[(String, String)],
    submit: bool,
    cx: &Context,
) -> (Screen, Effect) {
    let text = render(
        &prompt.body,
        &Bindings {
            builtins: cx.builtins,
            user,
        },
    );
    let paste = |keys| Paste {
        prompt: prompt.id.clone(),
        text: text.clone(),
        keys,
    };
    match encode(&text, cx.target.mode(), submit) {
        Encoded::Ready(keys) => (Screen::browse(), Effect::Deliver(paste(keys))),
        Encoded::NeedsConfirm(keys) => (Screen::Confirm(paste(keys)), Effect::None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::clis::App;
    use crate::prompts::store::{Usage, parse_prompt};
    use crate::prompts::template::Builtin;

    fn library() -> Library {
        let prompt = |id: &str, text: &str| parse_prompt(id.parse().unwrap(), text).unwrap();
        Library {
            prompts: vec![
                prompt(
                    "review",
                    "---\ntitle: Review\npinned: 1\napps: [claude]\n---\nReview {{branch}}.",
                ),
                prompt(
                    "fix",
                    "---\ntitle: Fix test\n---\nFix {{test}} in {{file}}.\nThen run {{test}}.",
                ),
                prompt("ls", "---\ntitle: List files\nsubmit: true\n---\nls -la"),
            ],
            usage: Usage::default(),
        }
    }

    fn target(bracketed: bool) -> Target {
        Target {
            session: "session:s".parse().unwrap(),
            block: "block:b".parse().unwrap(),
            app: App::named("claude"),
            cwd: None,
            bracketed,
        }
    }

    struct Picker {
        lib: Library,
        target: Target,
        builtins: Builtins,
        screen: Screen,
    }

    impl Picker {
        fn new(bracketed: bool) -> Picker {
            Picker {
                lib: library(),
                target: target(bracketed),
                builtins: [(Builtin::Branch, "main".to_owned())].into_iter().collect(),
                screen: Screen::browse(),
            }
        }

        /// Feeds events in order and returns the last effect. Carries out
        /// deletes on the in-memory library, as the loop does on disk.
        fn press(&mut self, events: &[Event]) -> Effect {
            let mut effect = Effect::None;
            for ev in events {
                let cx = Context {
                    lib: &self.lib,
                    target: &self.target,
                    builtins: &self.builtins,
                    now: 0,
                    page: 2,
                };
                (self.screen, effect) = update(self.screen.clone(), *ev, &cx);
                if let Effect::Change(change) = &effect {
                    self.apply(change);
                }
            }
            effect
        }

        /// What the loop does on disk, done to the in-memory library.
        fn apply(&mut self, change: &Change) {
            let follow = match change {
                Change::Delete(id) => {
                    self.lib.prompts.retain(|p| &p.id != id);
                    None
                }
                Change::SetPin { prompt, slot } => {
                    let p = self.lib.prompts.iter_mut().find(|p| &p.id == prompt);
                    p.unwrap().pinned = *slot;
                    Some(prompt)
                }
                Change::Edit(_) | Change::New | Change::Duplicate(_) => None,
            };
            if let Some(id) = follow {
                let cx = Context {
                    lib: &self.lib,
                    target: &self.target,
                    builtins: &self.builtins,
                    now: 0,
                    page: 2,
                };
                self.screen = select(self.screen.clone(), id, &cx);
            }
        }

        fn pins(&self) -> Vec<(&str, Option<u8>)> {
            self.lib
                .prompts
                .iter()
                .map(|p| (p.id.as_str(), p.pinned))
                .collect()
        }

        fn ids(&self) -> Vec<&str> {
            self.lib.prompts.iter().map(|p| p.id.as_str()).collect()
        }

        fn selected_id(&self) -> Option<String> {
            let Screen::Browse(state) = &self.screen else {
                return None;
            };
            let cx = Context {
                lib: &self.lib,
                target: &self.target,
                builtins: &self.builtins,
                now: 0,
                page: 2,
            };
            let shown = visible(&state.query, &cx);
            shown
                .get(state.selected.min(shown.len().saturating_sub(1)))
                .map(|p| p.id.to_string())
        }

        fn typing(&mut self, text: &str) -> Effect {
            self.press(&text.chars().map(Event::Char).collect::<Vec<_>>())
        }
    }

    /// The prompt and keystrokes a delivery sends.
    fn delivered(prompt: &str, keys: &str) -> Option<(PromptId, String)> {
        Some((prompt.parse().unwrap(), keys.to_owned()))
    }

    fn sent(effect: Effect) -> Option<(PromptId, String)> {
        match effect {
            Effect::Deliver(paste) => Some((paste.prompt, paste.keys)),
            _ => None,
        }
    }

    #[test]
    fn enter_pastes_the_top_prompt_with_builtins_filled() {
        let mut p = Picker::new(true);
        assert_eq!(
            sent(p.press(&[Event::Enter])),
            delivered("review", "\x1b[200~Review main.\x1b[201~")
        );
    }

    #[test]
    fn shift_enter_also_presses_enter_in_the_pane() {
        let mut p = Picker::new(true);
        assert_eq!(
            sent(p.press(&[Event::SubmitEnter])),
            delivered("review", "\x1b[200~Review main.\x1b[201~\r")
        );
    }

    #[test]
    fn a_prompt_marked_submit_presses_enter_on_plain_enter() {
        let mut p = Picker::new(true);
        p.typing("list");
        assert_eq!(
            sent(p.press(&[Event::Enter])),
            delivered("ls", "\x1b[200~ls -la\x1b[201~\r")
        );
    }

    #[test]
    fn a_digit_pastes_its_pinned_prompt_but_types_once_searching() {
        let mut p = Picker::new(true);
        assert!(matches!(p.typing("1"), Effect::Deliver(_)));

        let mut p = Picker::new(true);
        p.typing("fix");
        assert_eq!(p.typing("1"), Effect::None);
        assert_eq!(
            p.screen,
            Screen::Browse(Browse {
                query: "fix1".into(),
                selected: 0
            })
        );
    }

    #[test]
    fn user_variables_are_asked_for_once_each_then_pasted() {
        let mut p = Picker::new(true);
        p.typing("fix test");
        assert_eq!(p.press(&[Event::Enter]), Effect::None);
        let Screen::Fill { fields, .. } = &p.screen else {
            panic!("expected the form, got {:?}", p.screen)
        };
        let names: Vec<_> = fields.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["test", "file"]);

        p.typing("parse_ok");
        p.press(&[Event::Enter]);
        p.typing("lib.rs");
        assert_eq!(
            sent(p.press(&[Event::Enter])),
            delivered(
                "fix",
                "\x1b[200~Fix parse_ok in lib.rs.\nThen run parse_ok.\x1b[201~"
            )
        );
    }

    #[test]
    fn a_paste_carries_its_plain_text_for_the_clipboard() {
        let mut p = Picker::new(true);
        let Effect::Deliver(paste) = p.press(&[Event::Enter]) else {
            panic!("expected a delivery")
        };
        assert_eq!(paste.text, "Review main.");
        assert_eq!(paste.keys, "\x1b[200~Review main.\x1b[201~");
    }

    #[test]
    fn any_key_closes_the_failure_screen() {
        let mut p = Picker::new(true);
        p.screen = Screen::Failed(Undelivered {
            reason: "the pane has closed".into(),
            text: "Review main.".into(),
            copied: true,
        });
        assert_eq!(p.press(&[Event::Char('x')]), Effect::Quit);
    }

    #[test]
    fn esc_backs_out_of_the_form_then_quits() {
        let mut p = Picker::new(true);
        p.typing("fix test");
        p.press(&[Event::Enter]);
        assert_eq!(p.press(&[Event::Esc]), Effect::None);
        assert_eq!(p.screen, Screen::browse());
        assert_eq!(p.press(&[Event::Esc]), Effect::Quit);
    }

    #[test]
    fn raw_multi_line_text_waits_for_confirmation() {
        let mut p = Picker::new(false);
        p.typing("fix test");
        p.press(&[Event::Enter]);
        p.typing("t");
        p.press(&[Event::Enter]);
        p.typing("f");
        assert_eq!(
            p.press(&[Event::Enter]),
            Effect::None,
            "nothing is sent before confirming"
        );
        assert!(matches!(p.screen, Screen::Confirm(_)));
        assert_eq!(
            sent(p.press(&[Event::Char('y')])),
            delivered("fix", "Fix t in f.\rThen run t.")
        );

        let mut p = Picker::new(false);
        p.typing("fix test");
        p.press(&[Event::Enter, Event::Enter, Event::Enter]);
        assert_eq!(p.press(&[Event::Esc]), Effect::None);
        assert_eq!(p.screen, Screen::browse());
    }

    #[test]
    fn arrows_move_the_selection_within_the_list() {
        let mut p = Picker::new(true);
        p.press(&[Event::Down, Event::Down, Event::Down, Event::Down]);
        assert_eq!(
            p.screen,
            Screen::Browse(Browse {
                query: String::new(),
                selected: 2
            })
        );
        p.press(&[Event::Up, Event::Up, Event::Up]);
        assert_eq!(
            p.screen,
            Screen::Browse(Browse {
                query: String::new(),
                selected: 0
            })
        );
    }

    #[test]
    fn edit_new_and_duplicate_ask_the_loop_to_change_the_library() {
        let mut p = Picker::new(true);
        assert_eq!(
            p.press(&[Event::Edit]),
            Effect::Change(Change::Edit("review".parse().unwrap()))
        );
        assert_eq!(p.press(&[Event::New]), Effect::Change(Change::New));
        assert_eq!(
            p.press(&[Event::Duplicate]),
            Effect::Change(Change::Duplicate("review".parse().unwrap()))
        );
        p.typing("zzzz");
        assert_eq!(
            p.press(&[Event::Duplicate]),
            Effect::None,
            "nothing selected"
        );
    }

    #[test]
    fn delete_asks_first_and_n_keeps_the_prompt() {
        let mut p = Picker::new(true);
        assert_eq!(p.press(&[Event::Delete]), Effect::None);
        assert_eq!(
            p.screen,
            Screen::ConfirmDelete {
                prompt: "review".parse().unwrap(),
                back: Browse::default()
            }
        );
        assert_eq!(p.typing("x"), Effect::None, "other keys wait for y or n");
        assert_eq!(p.typing("n"), Effect::None);
        assert_eq!(p.screen, Screen::browse());
        p.press(&[Event::Delete, Event::Esc]);
        assert_eq!(p.ids(), ["review", "fix", "ls"]);
    }

    #[test]
    fn deleting_keeps_the_selection_on_a_neighbour() {
        // Unsearched, the list reads: review (pinned), fix, ls.
        let mut p = Picker::new(true);
        p.press(&[Event::Down]);
        assert_eq!(p.selected_id().as_deref(), Some("fix"));
        assert_eq!(
            p.press(&[Event::Delete, Event::Char('y')]),
            Effect::Change(Change::Delete("fix".parse().unwrap()))
        );
        assert_eq!(p.ids(), ["review", "ls"]);
        assert_eq!(p.selected_id().as_deref(), Some("ls"), "the next row");

        p.press(&[Event::Delete, Event::Char('y')]);
        assert_eq!(
            p.selected_id().as_deref(),
            Some("review"),
            "the new last row"
        );
        p.press(&[Event::Up]);
        assert_eq!(p.selected_id().as_deref(), Some("review"));
    }

    #[test]
    fn pin_takes_the_lowest_free_slot_and_unpins_a_pinned_prompt() {
        // Unsearched: review (pinned 1), fix, ls.
        let mut p = Picker::new(true);
        p.press(&[Event::Down, Event::Down]);
        assert_eq!(
            p.press(&[Event::Pin]),
            Effect::Change(Change::SetPin {
                prompt: "ls".parse().unwrap(),
                slot: Some(2)
            })
        );
        assert_eq!(
            p.selected_id().as_deref(),
            Some("ls"),
            "the selection follows it up the list"
        );
        p.press(&[Event::Up]);
        assert_eq!(p.selected_id().as_deref(), Some("review"));
        p.press(&[Event::Pin]);
        assert_eq!(p.pins(), [("review", None), ("fix", None), ("ls", Some(2))]);
        assert_eq!(p.selected_id().as_deref(), Some("review"));

        p.press(&[Event::Pin]);
        assert_eq!(
            p.pins(),
            [("review", Some(1)), ("fix", None), ("ls", Some(2))]
        );
    }

    #[test]
    fn with_every_slot_taken_pin_explains_and_changes_nothing() {
        let mut p = Picker::new(true);
        for (i, prompt) in p.lib.prompts.iter_mut().enumerate() {
            prompt.pinned = Some(i as u8 + 1);
        }
        for slot in 4..=9 {
            let mut extra = p.lib.prompts[1].clone();
            extra.id = format!("extra-{slot}").parse().unwrap();
            extra.pinned = Some(slot);
            p.lib.prompts.push(extra);
        }
        let mut unpinned = p.lib.prompts[2].clone();
        unpinned.id = "loose".parse().unwrap();
        unpinned.pinned = None;
        p.lib.prompts.push(unpinned);

        p.typing("loose");
        let owned = |pins: Vec<(&str, Option<u8>)>| -> Vec<(String, Option<u8>)> {
            pins.into_iter().map(|(id, s)| (id.to_owned(), s)).collect()
        };
        let before = owned(p.pins());
        assert_eq!(p.press(&[Event::Pin]), Effect::None);
        let Screen::Notice { message, .. } = &p.screen else {
            panic!("expected a notice, got {:?}", p.screen)
        };
        assert_eq!(message, SLOTS_FULL);
        assert_eq!(owned(p.pins()), before);
        p.press(&[Event::Esc]);
        assert_eq!(p.selected_id().as_deref(), Some("loose"));
    }

    #[test]
    fn any_key_dismisses_a_notice() {
        let mut p = Picker::new(true);
        p.press(&[Event::Down]);
        let under = p.screen.clone();
        p.screen = Screen::Notice {
            message: "couldn't remove it".into(),
            back: Box::new(under.clone()),
        };
        assert_eq!(p.press(&[Event::Enter]), Effect::None, "the key is used up");
        assert_eq!(p.screen, under);
    }

    #[test]
    fn page_keys_and_home_end_move_within_the_list() {
        // Unsearched: review, fix, ls; a page is two rows here.
        let mut p = Picker::new(true);
        p.press(&[Event::PageDown]);
        assert_eq!(p.selected_id().as_deref(), Some("ls"));
        p.press(&[Event::PageDown]);
        assert_eq!(p.selected_id().as_deref(), Some("ls"), "stops at the end");
        p.press(&[Event::PageUp]);
        assert_eq!(p.selected_id().as_deref(), Some("review"));
        p.press(&[Event::End]);
        assert_eq!(p.selected_id().as_deref(), Some("ls"));
        p.press(&[Event::Home]);
        assert_eq!(p.selected_id().as_deref(), Some("review"));
    }

    #[test]
    fn ctrl_u_clears_and_ctrl_w_deletes_a_word() {
        let mut p = Picker::new(true);
        p.typing("fix the  ");
        p.press(&[Event::DeleteWord]);
        assert_eq!(
            p.screen,
            Screen::Browse(Browse {
                query: "fix ".into(),
                selected: 0
            })
        );
        p.press(&[Event::DeleteWord, Event::DeleteWord]);
        assert_eq!(p.screen, Screen::browse());
        p.typing("list");
        p.press(&[Event::Down, Event::ClearLine]);
        assert_eq!(p.screen, Screen::browse());

        p.typing("fix test");
        p.press(&[Event::Enter]);
        p.typing("two words");
        p.press(&[Event::DeleteWord, Event::Tab]);
        p.typing("gone");
        p.press(&[Event::ClearLine]);
        p.typing("lib.rs");
        let Screen::Fill { fields, .. } = &p.screen else {
            panic!("expected the form, got {:?}", p.screen)
        };
        let values: Vec<_> = fields.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, ["two ", "lib.rs"], "the same keys edit form fields");
    }

    #[test]
    fn other_keys_do_nothing_but_close_a_failure_screen() {
        let mut p = Picker::new(true);
        assert_eq!(p.press(&[Event::Other]), Effect::None);
        assert_eq!(p.screen, Screen::browse());
        p.screen = Screen::Failed(Undelivered {
            reason: "the pane has closed".into(),
            text: String::new(),
            copied: true,
        });
        assert_eq!(p.press(&[Event::Other]), Effect::Quit);
    }

    #[test]
    fn nothing_matches_so_enter_does_nothing() {
        let mut p = Picker::new(true);
        p.typing("zzzz");
        assert_eq!(p.press(&[Event::Enter]), Effect::None);
    }
}

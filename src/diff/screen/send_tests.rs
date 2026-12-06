//! `S` sends the drafts and notes as one review with a verdict, as leaf's
//! diff does, and `q` asks again while any are unsent.

use super::ask_tests::{agent, to_text};
use super::tests::{key, press, rust_screen, shown};
use super::*;
use crate::agent::deliver::Outcome;

fn typed(screen: &mut DiffScreen, text: &str) {
    for c in text.chars() {
        key(screen, c);
    }
}

/// What `S` handed the agent: the text, the comments it carries and what
/// it's called.
fn review(effects: &[Effect]) -> Option<(String, Vec<CommentId>, String)> {
    effects.iter().find_map(|e| match e {
        Effect::ToAgent(ToAgent::Comment {
            text, ids, what, ..
        }) => Some((text.clone(), ids.clone(), what.clone())),
        _ => None,
    })
}

/// A line comment on `retries`, a note on src/lib.rs and one on the whole
/// change, all drafts.
fn three_drafts(screen: &mut DiffScreen) {
    to_text(screen, "retries = 5");
    typed(screen, "cwhy 5?");
    press(screen, KeyCode::Enter);
    typed(screen, "Fsplit it");
    press(screen, KeyCode::Enter);
    typed(screen, "Mlooks close");
    press(screen, KeyCode::Enter);
    assert_eq!(screen.unsent(), 3);
}

#[test]
fn s_asks_for_the_verdict_and_esc_keeps_reviewing() {
    let (_repo, mut screen) = rust_screen();
    three_drafts(&mut screen);
    key(&mut screen, 'S');
    let lines = shown(&screen, 100, 30);
    for want in [
        "Send 3 notes to the agent pane",
        " a approve, with these notes",
        " n approve with notes",
        " c request changes",
        "esc keeps reviewing",
    ] {
        assert!(
            lines.iter().any(|l| l.contains(want)),
            "{want:?} in {lines:#?}"
        );
    }
    assert!(press(&mut screen, KeyCode::Esc).is_empty());
    assert!(matches!(screen.overlay, Overlay::None));
    assert_eq!(screen.unsent(), 3);
}

#[test]
fn approving_sends_every_draft_and_note_as_one_review_in_diff_order() {
    let (_repo, mut screen) = rust_screen();
    three_drafts(&mut screen);
    key(&mut screen, 'S');
    let (text, ids, what) = review(&press(&mut screen, KeyCode::Char('a'))).expect("sent");
    assert_eq!(
        text,
        "# Review of uncommitted changes: approved with notes\n\nApproved with notes. Go ahead and apply these.\n\nGlobal: looks close\n\n## src/lib.rs\n\n### 1. Whole file\n\nsplit it\n\n### 2. Line 39 (new side)\n\n````diff\n@@ -36,7 +36,7 @@ impl Tints {\n         let v27 = 27;\n         let v28 = 28;\n         let v29 = 29;\n-        let retries = 3;\n+        let retries = 5;\n         Tints { removed: 0 }\n     }\n }\n````\n\nwhy 5?\n\nApply every numbered item as you go.\n"
    );
    assert_eq!(what, "Review (approved with notes)");
    assert_eq!(ids.len(), 3);

    let key_ = screen.review.key.clone();
    let result = Ok(Outcome::Sent(agent()));
    let effects = crate::diff::ask::record(&screen.state, &key_, &ids, &what, &text, &result);
    assert!(
        matches!(effects.first(), Some(Effect::Say(s)) if s.starts_with("Review (approved with notes): Sent to claude")),
        "{effects:?}"
    );
    screen.done(&Done::Diff(DiffDone::Delivered {
        key: key_,
        ids,
        what,
        text,
        result,
    }));
    assert_eq!(screen.unsent(), 0);
    assert!(
        screen
            .review
            .comments
            .iter()
            .all(|c| c.state == State::Agent)
    );
    key(&mut screen, 'S');
    let (text, ids, _) = review(&press(&mut screen, KeyCode::Char('a'))).expect("sent");
    assert_eq!(
        text,
        "# Review of uncommitted changes: approved\n\nApproved. Go ahead.\n"
    );
    assert!(ids.is_empty());
}

#[test]
fn requesting_changes_needs_a_note_and_a_failed_send_keeps_the_drafts() {
    let (_repo, mut screen) = rust_screen();
    key(&mut screen, 'S');
    let effects = press(&mut screen, KeyCode::Char('r'));
    assert!(review(&effects).is_none());
    assert!(matches!(effects.as_slice(), [Effect::Warn(w)] if w.starts_with("Add a note first")));

    typed(&mut screen, "Mredo it");
    press(&mut screen, KeyCode::Enter);
    key(&mut screen, 'S');
    let (text, ids, what) = review(&press(&mut screen, KeyCode::Char('c'))).expect("sent");
    assert!(text.starts_with("# Review of uncommitted changes: changes requested\n\nChanges requested. Revise, then submit again.\n\nGlobal: redo it\n"), "{text}");
    let result = Err("no agent".to_owned());
    let effects = crate::diff::ask::record(
        &screen.state,
        &screen.review.key,
        &ids,
        &what,
        &text,
        &result,
    );
    assert!(matches!(&effects[0], Effect::Copy { text: copied, .. } if *copied == text));
    assert!(
        matches!(&effects[1], Effect::Warn(w) if w.ends_with("the text is copied and the notes kept as drafts")),
        "{effects:?}"
    );
    assert_eq!(screen.unsent(), 1);
}

#[test]
fn q_with_unsent_notes_asks_again_and_any_other_key_starts_over() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    typed(&mut screen, "cwhy?");
    press(&mut screen, KeyCode::Enter);
    let effects = press(&mut screen, KeyCode::Char('q'));
    assert!(
        matches!(effects.as_slice(), [Effect::Say(s)] if s == "1 note not sent yet: S sends the review, q again quits and keeps them"),
        "{effects:?}"
    );
    key(&mut screen, 'j');
    assert!(!matches!(
        press(&mut screen, KeyCode::Char('q')).as_slice(),
        [Effect::Quit]
    ));
    assert!(matches!(
        press(&mut screen, KeyCode::Char('q')).as_slice(),
        [Effect::Quit]
    ));

    let (_repo, mut clean) = rust_screen();
    assert!(matches!(
        press(&mut clean, KeyCode::Char('q')).as_slice(),
        [Effect::Quit]
    ));
}

#[test]
fn s_and_q_work_from_the_overview_too() {
    let (_repo, mut screen) = rust_screen();
    typed(&mut screen, "Mnote");
    press(&mut screen, KeyCode::Enter);
    press(&mut screen, KeyCode::Tab);
    key(&mut screen, 'S');
    assert!(matches!(screen.overlay, Overlay::Verdict));
    press(&mut screen, KeyCode::Esc);
    assert!(matches!(
        press(&mut screen, KeyCode::Char('q')).as_slice(),
        [Effect::Say(_)]
    ));
    assert!(matches!(
        press(&mut screen, KeyCode::Char('q')).as_slice(),
        [Effect::Quit]
    ));
}

#[test]
fn notes_written_out_of_order_go_in_diff_order() {
    let (_repo, mut screen) = super::overview_tests::two_files();
    screen.cursor = screen.layout.headers[1];
    typed(&mut screen, "Fon b");
    press(&mut screen, KeyCode::Enter);
    screen.cursor = screen.layout.headers[0];
    typed(&mut screen, "Fon a");
    press(&mut screen, KeyCode::Enter);
    key(&mut screen, 'S');
    let (text, _, _) = review(&press(&mut screen, KeyCode::Char('a'))).expect("sent");
    let (a, b) = (text.find("## src/a.rs"), text.find("## src/b.rs"));
    assert!(a.is_some() && a < b, "{text}");
}

#[test]
fn esc_with_unsent_notes_asks_again_as_q_does() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    typed(&mut screen, "cwhy?");
    press(&mut screen, KeyCode::Enter);
    let effects = press(&mut screen, KeyCode::Esc);
    assert!(
        matches!(effects.as_slice(), [Effect::Say(s)] if s == "1 note not sent yet: S sends the review, esc again quits and keeps them"),
        "{effects:?}"
    );
    assert!(matches!(
        press(&mut screen, KeyCode::Esc).as_slice(),
        [Effect::Quit]
    ));
}

#[test]
fn a_prs_tab_keys_with_unsent_notes_ask_again_before_leaving_the_diff() {
    let dir = tempfile::tempdir().unwrap();
    let (screen, _) = super::tests::pr_screen(dir.path(), "aaaaaaa111");
    let mut screen = screen.pushed(None);
    typed(&mut screen, "Mlooks fine");
    press(&mut screen, KeyCode::Enter);
    for (code, name) in [
        (KeyCode::Char('1'), "1"),
        (KeyCode::Left, "←"),
        (KeyCode::Tab, "tab"),
    ] {
        let effects = press(&mut screen, code);
        assert!(
            matches!(effects.as_slice(), [Effect::Say(s)]
                if *s == format!("1 note not sent yet: S sends the review, {name} again leaves and keeps them")),
            "{effects:?}"
        );
    }
    assert!(matches!(
        press(&mut screen, KeyCode::Tab).as_slice(),
        [Effect::PopKey(key)] if key.code == KeyCode::Right
    ));
}

#[test]
fn the_help_says_tab_goes_to_the_prs_next_tab_from_its_code_tab() {
    let (_repo, mut screen) = rust_screen();
    key(&mut screen, '?');
    let help = shown(&screen, 120, 60).join("\n");
    assert!(
        help.contains("tab  O") && help.contains("overview of every file (O from a PR's Code tab)"),
        "{help}"
    );
}

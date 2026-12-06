//! The overview (tab, O) and the notes on a file and on the whole change,
//! as leaf's overview and note editor do them.

use super::tests::{key, press, shown};
use super::*;

/// Two changed files, `src/a.rs` and `src/b.rs`, opened in a screen.
pub(super) fn two_files() -> (super::super::source::tests::TempRepo, DiffScreen) {
    let repo = super::super::source::tests::TempRepo::new();
    repo.write("src/a.rs", "fn a() {}\n");
    repo.write("src/b.rs", "fn b() {}\n");
    repo.commit("init");
    repo.write("src/a.rs", "fn a() { 1 }\n");
    repo.write("src/b.rs", "fn b() { 2 }\nfn c() {}\n");
    let spec = Spec {
        source: Source::Uncommitted,
        paths: Vec::new(),
    };
    let loaded = super::super::load(&spec, &repo.path()).unwrap();
    let (mut screen, _) = DiffScreen::new(
        spec,
        repo.path(),
        repo.path().join("state"),
        Mode::Split,
        Theme::default(),
    );
    screen.done(&Done::Diff(DiffDone::Loaded {
        load: screen.load.handle(),
        result: Ok(Arc::new(loaded)),
    }));
    (repo, screen)
}

fn typed(screen: &mut DiffScreen, text: &str) -> Vec<Effect> {
    let mut effects = Vec::new();
    for c in text.chars() {
        effects = screen.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    effects
}

fn says(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Say(s) => Some(s.as_str()),
            _ => None,
        })
        .collect()
}

fn row<'a>(lines: &'a [String], text: &str) -> &'a str {
    lines
        .iter()
        .find(|l| l.contains(text))
        .unwrap_or_else(|| panic!("no {text:?} in {lines:#?}"))
}

#[test]
fn tab_shows_every_file_and_the_whole_change_and_tab_o_or_esc_go_back() {
    let (_repo, mut screen) = two_files();
    press(&mut screen, KeyCode::Tab);
    assert_eq!(screen.overview, Some(1), "on the cursor's file");
    let lines = shown(&screen, 80, 20);
    assert!(
        lines[0].starts_with(" Review · uncommitted changes"),
        "{lines:#?}"
    );
    assert!(
        lines[0].trim_end().ends_with("2 files  +3 −2"),
        "{lines:#?}"
    );
    assert!(row(&lines, "Whole change").starts_with("   Whole change"));
    assert!(row(&lines, "src/a.rs").contains("M src/a.rs"));
    assert!(row(&lines, "src/b.rs").contains("+2     −1"));
    press(&mut screen, KeyCode::Esc);
    for close in [KeyCode::Tab, KeyCode::Char('O'), KeyCode::Esc] {
        press(&mut screen, KeyCode::Char('O'));
        assert!(screen.overview.is_some());
        press(&mut screen, close);
        assert_eq!(screen.overview, None, "{close:?} closes it");
    }
}

#[test]
fn a_file_note_is_one_per_file_written_again_to_edit_and_cleared_when_emptied() {
    let (_repo, mut screen) = two_files();
    press(&mut screen, KeyCode::Tab);
    key(&mut screen, 'j');
    key(&mut screen, 'c');
    let lines = shown(&screen, 80, 20);
    assert!(
        lines.iter().any(|l| l.contains("note on src/b.rs")),
        "{lines:#?}"
    );
    typed(&mut screen, "split this");
    let effects = press(&mut screen, KeyCode::Enter);
    assert_eq!(says(&effects), ["File note saved"]);
    assert_eq!(screen.overview, Some(2), "back on the overview");
    let lines = shown(&screen, 80, 20);
    let b = row(&lines, "src/b.rs");
    assert!(b.contains("●") && b.contains("1 note"), "{b}");

    // F in the diff opens the same note, not a second one.
    press(&mut screen, KeyCode::Esc);
    screen.cursor = screen.layout.headers[1];
    key(&mut screen, 'F');
    let Overlay::Input { editor, .. } = &screen.overlay else {
        panic!("the note box");
    };
    assert_eq!(editor.text(), "split this");
    for _ in 0.."split this".len() {
        press(&mut screen, KeyCode::Backspace);
    }
    let effects = press(&mut screen, KeyCode::Enter);
    assert_eq!(says(&effects), ["File note cleared"]);
    assert!(screen.review.comments.is_empty());
}

#[test]
fn the_whole_change_row_writes_the_global_note_and_x_deletes_it() {
    let (_repo, mut screen) = two_files();
    press(&mut screen, KeyCode::Tab);
    key(&mut screen, 'g');
    let lines = shown(&screen, 80, 20);
    assert!(row(&lines, "Whole change").contains("c adds a note on all of it"));
    press(&mut screen, KeyCode::Enter);
    typed(&mut screen, "looks close");
    let effects = press(&mut screen, KeyCode::Enter);
    assert_eq!(says(&effects), ["Global note saved"]);
    let lines = shown(&screen, 80, 20);
    assert!(row(&lines, "Whole change").contains("Whole change  looks close"));
    key(&mut screen, 'M');
    let Overlay::Input { editor, .. } = &screen.overlay else {
        panic!("the global note box");
    };
    assert_eq!(editor.text(), "looks close", "M edits it");
    press(&mut screen, KeyCode::Esc);
    let effects = typed(&mut screen, "x");
    assert_eq!(says(&effects), ["Global note deleted"]);
    assert!(screen.review.comments.is_empty());
}

#[test]
fn enter_opens_a_file_w_marks_it_viewed_and_m_lists_comments_over_the_overview() {
    let (_repo, mut screen) = two_files();
    press(&mut screen, KeyCode::Tab);
    key(&mut screen, 'j');
    let effects = typed(&mut screen, "w");
    assert_eq!(says(&effects), ["Viewed · 1 of 2 files"]);
    let lines = shown(&screen, 80, 20);
    assert!(row(&lines, "src/b.rs").contains(" ✓ "), "{lines:#?}");
    key(&mut screen, 'V');
    let lines = shown(&screen, 80, 20);
    assert!(!row(&lines, "src/b.rs").contains(" ✓ "), "V unmarks it");

    key(&mut screen, 'c');
    typed(&mut screen, "note");
    press(&mut screen, KeyCode::Enter);
    key(&mut screen, 'm');
    assert!(matches!(screen.overlay, Overlay::Comments { .. }));
    press(&mut screen, KeyCode::Esc);
    assert!(screen.overview.is_some(), "the list closes back to it");

    key(&mut screen, 'k');
    press(&mut screen, KeyCode::Enter);
    assert_eq!(screen.overview, None);
    assert_eq!(screen.cursor, screen.layout.headers[0], "at src/a.rs");
}

#[test]
fn q_in_the_overview_quits_and_an_empty_diff_has_no_overview() {
    let (_repo, mut screen) = two_files();
    press(&mut screen, KeyCode::Tab);
    assert!(matches!(
        press(&mut screen, KeyCode::Char('q')).as_slice(),
        [Effect::Quit]
    ));

    let (_repo, mut empty) = super::tests::repo_screen("a\n", "a\n", Mode::Split);
    let effects = press(&mut empty, KeyCode::Tab);
    assert_eq!(says(&effects), ["This diff has no files"]);
    assert_eq!(empty.overview, None);
}

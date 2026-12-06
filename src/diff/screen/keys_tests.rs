//! leaf's diff keys that aren't about asking or commenting: `C`, `o`, `0`,
//! esc, the PR's tab keys, `g` in the `m` list and `w`'s count. Rows of
//! `.audit/diff-ask-parity.md` name what each test pins.

use super::tests::{key, pr_screen, press, repo_screen, rust_screen};
use super::*;

fn loads(effects: &[Effect]) -> Vec<Source> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::Load { spec, .. })) => Some(spec.source.clone()),
            _ => None,
        })
        .collect()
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

#[test]
fn capital_c_comments_as_c_does() {
    let (_repo, mut screen) = rust_screen();
    key(&mut screen, 'C');
    assert!(matches!(
        screen.overlay,
        Overlay::Input {
            purpose: Purpose::Comment(_),
            ..
        }
    ));
}

#[test]
fn o_turns_the_working_tree_to_the_branch_against_its_base_and_back() {
    let (_repo, mut screen) = rust_screen();
    let effects = press(&mut screen, KeyCode::Char('o'));
    assert_eq!(loads(&effects), [Source::Branch { base: None }]);
    assert_eq!(says(&effects), ["Loading the branch against its base"]);
    let effects = press(&mut screen, KeyCode::Char('o'));
    assert_eq!(loads(&effects), [Source::Uncommitted]);

    screen.spec.source = Source::Staged;
    assert_eq!(
        loads(&press(&mut screen, KeyCode::Char('o'))),
        [Source::Branch { base: None }]
    );

    let dir = tempfile::tempdir().unwrap();
    let (mut pr, _) = pr_screen(dir.path(), "aaaaaaa111");
    let effects = press(&mut pr, KeyCode::Char('o'));
    assert!(loads(&effects).is_empty());
    assert_eq!(says(&effects), ["This view has no second side"]);
}

#[test]
fn zero_scrolls_back_to_the_left_edge() {
    let (_repo, mut screen) = rust_screen();
    key(&mut screen, 'L');
    key(&mut screen, 'L');
    assert!(screen.hscroll > 0);
    key(&mut screen, '0');
    assert_eq!(screen.hscroll, 0);
}

#[test]
fn esc_drops_the_selection_then_quits_or_goes_back() {
    let (_repo, mut screen) = rust_screen();
    key(&mut screen, 'V');
    assert!(press(&mut screen, KeyCode::Esc).is_empty());
    assert_eq!(screen.select_from, None);
    assert!(matches!(
        press(&mut screen, KeyCode::Esc).as_slice(),
        [Effect::Quit]
    ));

    let (_repo, screen) = rust_screen();
    let mut screen = screen.pushed(None);
    assert!(matches!(
        press(&mut screen, KeyCode::Esc).as_slice(),
        [Effect::Pop]
    ));
}

#[test]
fn from_a_prs_code_tab_the_tab_keys_go_to_the_prs_other_tabs() {
    let dir = tempfile::tempdir().unwrap();
    let (screen, _) = pr_screen(dir.path(), "aaaaaaa111");
    let mut screen = screen.pushed(None);
    let handed = |effects: Vec<Effect>| match effects.as_slice() {
        [Effect::PopKey(key)] => Some(key.code),
        _ => None,
    };
    assert_eq!(
        handed(press(&mut screen, KeyCode::Char('1'))),
        Some(KeyCode::Char('1'))
    );
    assert_eq!(
        handed(press(&mut screen, KeyCode::Char('4'))),
        Some(KeyCode::Char('4'))
    );
    assert_eq!(
        handed(press(&mut screen, KeyCode::Left)),
        Some(KeyCode::Left)
    );
    assert_eq!(
        handed(press(&mut screen, KeyCode::BackTab)),
        Some(KeyCode::Left)
    );
    assert_eq!(
        handed(press(&mut screen, KeyCode::Right)),
        Some(KeyCode::Right)
    );
    assert_eq!(
        handed(press(&mut screen, KeyCode::Tab)),
        Some(KeyCode::Right)
    );

    // Anywhere else, ← and → scroll sideways.
    let (_repo, mut local) = rust_screen();
    press(&mut local, KeyCode::Right);
    assert!(local.hscroll > 0);
    assert!(press(&mut local, KeyCode::Char('1')).is_empty());
}

#[test]
fn g_in_the_comments_list_asks_to_post_as_p_does() {
    let dir = tempfile::tempdir().unwrap();
    let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
    super::tests::deliver_current(&mut screen, &stages[1]);
    screen.cursor = screen
        .layout
        .rows
        .iter()
        .position(|r| matches!(r, Row::Code(c) if c.new.as_ref().is_some_and(|x| x.text.contains("LINE 15"))))
        .unwrap();
    for c in "cpost me".chars() {
        key(&mut screen, c);
    }
    press(&mut screen, KeyCode::Enter);
    key(&mut screen, 'm');
    key(&mut screen, 'g');
    assert!(matches!(screen.overlay, Overlay::Confirm { .. }));
}

#[test]
fn w_says_how_many_files_are_viewed() {
    let (_repo, mut screen) = repo_screen("a\n", "b\n", Mode::Split);
    let effects = press(&mut screen, KeyCode::Char('w'));
    assert_eq!(says(&effects), ["Viewed · 1 of 1 files"]);
    screen.cursor = screen.layout.headers[0];
    let effects = press(&mut screen, KeyCode::Char('w'));
    assert_eq!(says(&effects), ["Not viewed · 0 of 1 files"]);
}

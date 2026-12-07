//! Asking about lines and commenting on them: the small box over the diff,
//! what the agent gets, the dots, the `m` list and the question before
//! posting.

use super::tests::{
    cross_side_selection, deliver_current, key, pr_screen, press, repo_screen, rust_screen, shown,
    to_fold,
};
use super::*;
use crate::agent::deliver::Outcome;
use crate::agent::rank::{Pane, Target as AgentTarget};
use crate::diff::comments::State;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn ctrl(screen: &mut DiffScreen, code: KeyCode) -> Vec<Effect> {
    screen.key(KeyEvent::new(code, KeyModifiers::CONTROL))
}

fn typed(screen: &mut DiffScreen, text: &str) {
    for c in text.chars() {
        key(screen, c);
    }
}

/// Puts the cursor on the first row showing `text` on either side.
pub(super) fn to_text(screen: &mut DiffScreen, text: &str) {
    screen.cursor = screen
        .layout
        .rows
        .iter()
        .position(|r| {
            matches!(r, Row::Code(c)
                if [&c.old, &c.new].iter().any(|cell| cell.as_ref().is_some_and(|x| x.text.contains(text))))
        })
        .unwrap_or_else(|| panic!("no row shows {text:?}"));
}

/// The comment sent to the agent among `effects`: its text and id.
fn sent(effects: &[Effect]) -> Option<(String, CommentId)> {
    effects.iter().find_map(|e| match e {
        Effect::ToAgent(ToAgent::Comment { text, ids, .. }) => Some((text.clone(), ids[0])),
        _ => None,
    })
}

pub(super) fn agent() -> AgentTarget {
    AgentTarget {
        pane: Pane {
            session: "session:s".parse().unwrap(),
            session_label: "work".into(),
            block: "block:b".parse().unwrap(),
            tab: 2,
        },
        name: "claude".into(),
        whereabouts: "tab 2".into(),
        dir: None,
    }
}

/// The viewer's answer to sending comment `id` as `text`: recorded in the
/// review's file, then handed to the screen.
fn answer(
    screen: &mut DiffScreen,
    id: CommentId,
    text: &str,
    result: Result<Outcome, String>,
) -> Vec<Effect> {
    let key = screen.review.key.clone();
    let mut effects = crate::diff::ask::record(&screen.state, &key, &[id], "", text, &result);
    effects.extend(screen.done(&Done::Diff(DiffDone::Delivered {
        key,
        ids: vec![id],
        what: String::new(),
        text: text.to_owned(),
        result,
    })));
    effects
}

/// The colours of the dots drawn, top to bottom.
fn dots(screen: &DiffScreen, width: u16, height: u16) -> Vec<Color> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| {
            screen.draw(
                f,
                f.area(),
                crate::view::app::Paint::at(jiff::Timestamp::now()),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let cell = &buffer[(x, y)];
            if cell.symbol() == "●" {
                out.push(cell.fg);
            }
        }
    }
    out
}

#[test]
fn at_opens_a_small_box_over_the_diff_and_no_window_of_code() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    let effects = press(&mut screen, KeyCode::Char('@'));
    assert!(
        effects.is_empty(),
        "no screen pushed, nothing sent: {effects:?}"
    );
    assert!(matches!(
        &screen.overlay,
        Overlay::Input {
            purpose: Purpose::Ask(Spot {
                target: Target::Line { .. },
                ..
            }),
            ..
        }
    ));
    let lines = shown(&screen, 100, 30);
    let rule = lines
        .iter()
        .rposition(|l| l.contains("ask the agent about src/lib.rs:39"))
        .unwrap_or_else(|| panic!("the box title: {lines:#?}"));
    assert_eq!(rule, 28, "a one-line box on the last two rows: {lines:#?}");
    assert_eq!(
        lines[29].trim(),
        "",
        "only the box's empty text line under its rule"
    );
    let shown_code = lines.iter().filter(|l| l.contains("retries = 5")).count();
    assert_eq!(shown_code, 1, "{lines:#?}");

    press(&mut screen, KeyCode::Esc);
    let (effects, answer) = Screen::ask(&mut screen, None);
    answer.expect("a diff has something to ask about");
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(
        &screen.overlay,
        Overlay::Input {
            purpose: Purpose::Ask(_),
            ..
        }
    ));
}

#[test]
fn enter_asks_with_the_hunk_and_the_question_and_the_ask_becomes_a_sent_comment() {
    let (repo, mut screen) = rust_screen();
    to_text(&mut screen, "let v29");
    typed(&mut screen, "Vj@is 5 enough?");
    let effects = press(&mut screen, KeyCode::Enter);
    let (text, id) = sent(&effects).expect("sent to the agent");
    let want = format!(
        "src/lib.rs lines 38-39 (new side) · uncommitted changes (in {}, on branch main), in `fn new() -> Tints`:\n\n```diff\n@@ -36,7 +36,7 @@ impl Tints {{\n         let v27 = 27;\n         let v28 = 28;\n         let v29 = 29;\n-        let retries = 3;\n+        let retries = 5;\n         Tints {{ removed: 0 }}\n     }}\n }}\n```\n\nis 5 enough?\n",
        repo.path().display()
    );
    assert_eq!(text, want);
    assert!(matches!(screen.overlay, Overlay::None));
    assert_eq!(screen.select_from, None, "the selection goes once asked");
    let comment = screen.review.get(id).unwrap();
    assert_eq!(
        (comment.body.as_str(), &comment.state),
        ("is 5 enough?", &State::Draft)
    );
    assert_eq!(
        dots(&screen, 100, 40),
        [Color::DarkGray, Color::DarkGray],
        "a grey dot on each end"
    );

    let effects = answer(&mut screen, id, &text, Ok(Outcome::Sent(agent())));
    assert!(
        matches!(effects.first(), Some(Effect::Say(s)) if s.starts_with("Sent to claude")),
        "{effects:?}"
    );
    assert_eq!(screen.review.get(id).unwrap().state, State::Agent);
    assert_eq!(
        dots(&screen, 100, 40),
        [Color::Cyan, Color::Cyan],
        "sent: cyan"
    );
}

#[test]
fn a_failed_delivery_keeps_a_draft_and_copies_the_text() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    typed(&mut screen, "@why?");
    let (text, id) = sent(&press(&mut screen, KeyCode::Enter)).unwrap();
    let effects = answer(&mut screen, id, &text, Err("no agent pane".into()));
    assert!(
        matches!(&effects[..2], [Effect::Copy { text: copied, .. }, Effect::Warn(w)]
            if *copied == text && w.contains("no agent pane") && w.contains("kept as a draft")),
        "{effects:?}"
    );
    assert_eq!(screen.review.get(id).unwrap().state, State::Draft);
    let effects = answer(
        &mut screen,
        id,
        &text,
        Ok(Outcome::Waiting(
            agent(),
            crate::rex::client::panes::Wait::Permission,
        )),
    );
    assert!(matches!(&effects[0], Effect::Copy { .. }), "{effects:?}");
    assert_eq!(screen.review.get(id).unwrap().state, State::Draft);
}

#[test]
fn enter_saves_a_comment_and_ctrl_enter_sends_it_to_the_agent() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    typed(&mut screen, "cdraft");
    let effects = press(&mut screen, KeyCode::Enter);
    assert!(sent(&effects).is_none(), "{effects:?}");
    assert!(
        effects.iter().any(
            |e| matches!(e, Effect::Say(s) if s.starts_with("Saved a comment on src/lib.rs:39"))
        ),
        "{effects:?}"
    );
    typed(&mut screen, "cnow");
    let (text, _) = sent(&ctrl(&mut screen, KeyCode::Enter)).expect("ctrl+enter sends");
    assert!(text.ends_with("```\n\nnow\n"), "{text}");
    let states: Vec<&State> = screen.review.comments.iter().map(|c| &c.state).collect();
    assert_eq!(
        states,
        [&State::Draft, &State::Draft],
        "sent ones turn once the agent has them"
    );
    ctrl(&mut screen, KeyCode::Enter);
    assert!(matches!(
        &screen.overlay,
        Overlay::Input {
            purpose: Purpose::Ask(_),
            ..
        }
    ));
}

#[test]
fn an_empty_box_stays_open_and_esc_discards_what_was_typed() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    key(&mut screen, '@');
    let effects = press(&mut screen, KeyCode::Enter);
    assert!(matches!(&effects[..], [Effect::Say(s)] if s.starts_with("Write something first")));
    assert!(
        matches!(screen.overlay, Overlay::Input { .. }),
        "still open"
    );
    typed(&mut screen, "  ");
    assert!(
        ctrl(&mut screen, KeyCode::Enter)
            .iter()
            .all(|e| !matches!(e, Effect::ToAgent(_)))
    );
    typed(&mut screen, "x");
    let effects = press(&mut screen, KeyCode::Esc);
    assert!(matches!(&effects[..], [Effect::Say(s)] if s == "Discarded"));
    assert!(screen.review.comments.is_empty());
}

#[test]
fn a_paste_goes_into_the_box_whole() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    key(&mut screen, 'c');
    screen.paste("two\r\nlines");
    press(&mut screen, KeyCode::Enter);
    assert_eq!(screen.review.comments[0].body, "two\nlines");
}

/// Lines 5 and 35 of a 40-line file change: two hunks.
fn two_hunks(mode: Mode) -> (crate::diff::source::tests::TempRepo, DiffScreen) {
    let old: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    let new = old
        .replace("line 5\n", "LINE 5\n")
        .replace("line 35\n", "LINE 35\n");
    repo_screen(&old, &new, mode)
}

/// The screen drawn: each line's text and its first and last cells'
/// backgrounds.
fn painted(screen: &DiffScreen, width: u16, height: u16) -> Vec<(String, Color, Color)> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| {
            screen.draw(
                f,
                f.area(),
                crate::view::app::Paint::at(jiff::Timestamp::now()),
            )
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            let text: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            (text, buffer[(0, y)].bg, buffer[(width - 1, y)].bg)
        })
        .collect()
}

#[test]
fn a_selection_paints_every_row_it_covers_across_the_pane_folds_and_cursor_included() {
    for mode in [Mode::Split, Mode::Inline] {
        let (_repo, mut screen) = two_hunks(mode);
        to_text(&mut screen, "LINE 5");
        key(&mut screen, 'V');
        to_text(&mut screen, "line 36");
        let lines = painted(&screen, 100, 40);
        let at = |text: &str| {
            lines
                .iter()
                .position(|(l, ..)| l.contains(text))
                .unwrap_or_else(|| panic!("{text:?} not shown: {lines:#?}"))
        };
        let (first, last) = (at("LINE 5"), at("line 36"));
        let blue = crate::diff::theme::SELECTED_FALLBACK;
        let unpainted: Vec<_> = lines[first..=last]
            .iter()
            .filter(|(_, left, right)| (*left, *right) != (blue, blue))
            .collect();
        assert_eq!(unpainted, Vec::<&(String, Color, Color)>::new(), "{mode:?}");
        assert!(
            lines[first..=last]
                .iter()
                .any(|(l, ..)| l.contains("unmodified lines")),
            "the fold is inside: {lines:#?}"
        );
        assert!(
            lines[last].0.starts_with('▌'),
            "the cursor keeps its bar: {:?}",
            lines[last].0
        );
        assert!(
            lines[first - 1].1 != blue && lines[last + 1].1 != blue,
            "{mode:?}: only the selection"
        );
    }
}

#[test]
fn a_selection_over_two_hunks_is_clipped_to_the_cursors_hunk_and_shown_clipped() {
    let (_repo, mut screen) = two_hunks(Mode::Inline);
    to_text(&mut screen, "LINE 5");
    key(&mut screen, 'V');
    to_text(&mut screen, "line 36");
    key(&mut screen, '@');
    let Overlay::Input {
        purpose: Purpose::Ask(Spot { target, .. }),
        ..
    } = &screen.overlay
    else {
        panic!("no ask box");
    };
    assert_eq!(target.place(), "src/lib.rs:32-36", "the cursor's hunk only");
    let (from, to) = screen.range();
    let first_shown = match &screen.layout.rows[from] {
        Row::Code(c) => c.new.as_ref().map(|n| n.no),
        _ => None,
    };
    assert_eq!(
        first_shown,
        Some(32),
        "the selection shrinks to the lines asked about"
    );
    assert!(
        matches!(&screen.layout.rows[to], Row::Code(c) if c.new.as_ref().is_some_and(|n| n.no == 36))
    );
}

#[test]
fn split_and_inline_ask_about_the_same_lines_the_same_way() {
    let ask = |mode| {
        let (_repo, mut screen) = two_hunks(mode);
        to_text(&mut screen, "line 34");
        key(&mut screen, 'V');
        to_text(&mut screen, "LINE 35");
        typed(&mut screen, "@q");
        let (text, _) = sent(&press(&mut screen, KeyCode::Enter)).unwrap();
        let place = screen.review.comments[0].place();
        (
            place,
            text.split_once("on branch main)").unwrap().1.to_owned(),
        )
    };
    let split = ask(Mode::Split);
    assert_eq!(split, ask(Mode::Inline));
    assert_eq!(split.0, "src/lib.rs:34-35");
}

#[test]
fn a_selection_from_a_removed_line_to_an_added_one_keeps_both_ends_and_y_copies_its_ask() {
    let (repo, mut screen) = cross_side_selection();
    let effects = press(&mut screen, KeyCode::Char('y'));
    let [Effect::Copy { text, what }] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(what, "src/lib.rs:8 (old)-6");
    assert_eq!(
        *text,
        format!(
            "src/lib.rs old line 8 to new line 6 · uncommitted changes (in {}, on branch main), in `fn b()`:\n\n```diff\n@@ -1,11 +1,8 @@\n fn a() {{\n-    let x = 1;\n-    let y = 2;\n-    let z = 3;\n }}\n \n fn b() {{\n-    let old = 1;\n+    let new = 1;\n     let keep = 2;\n }}\n fn c() {{\n```\n",
            repo.path().display()
        )
    );
}

#[test]
fn the_m_list_sends_to_the_agent_copies_the_ask_and_jumps_to_the_whole_range() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "let v29");
    typed(&mut screen, "Vjcboth lines");
    press(&mut screen, KeyCode::Enter);
    to_text(&mut screen, "let v27");
    key(&mut screen, 'm');
    let lines = shown(&screen, 100, 30);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("● src/lib.rs:38-39  both lines  draft")),
        "{lines:#?}"
    );
    let effects = press(&mut screen, KeyCode::Char('y'));
    assert!(
        matches!(&effects[..], [Effect::Copy { text, .. }] if text.contains("+        let retries = 5;") && text.ends_with("both lines\n")),
        "{effects:?}"
    );
    let (text, _) = sent(&press(&mut screen, KeyCode::Char('a'))).expect("a sends it");
    assert!(text.ends_with("both lines\n"));
    assert!(matches!(screen.overlay, Overlay::None));

    key(&mut screen, 'm');
    press(&mut screen, KeyCode::Enter);
    let (from, to) = screen.range();
    let no = |row: usize| match &screen.layout.rows[row] {
        Row::Code(c) => c.new.as_ref().map(|n| n.no),
        _ => None,
    };
    assert_eq!(
        (no(from), no(to)),
        (Some(38), Some(39)),
        "its whole range selected"
    );
    assert_eq!(screen.cursor, from);
    key(&mut screen, 'j');
    assert_eq!(screen.select_from, None, "moving drops the jumped-to range");
}

#[test]
fn posting_asks_first_and_no_goes_back_to_the_box_or_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
    deliver_current(&mut screen, &stages[1]);
    to_text(&mut screen, "LINE 15");
    typed(&mut screen, "cpost me");
    assert!(ctrl(&mut screen, KeyCode::Char('g')).is_empty());
    let lines = shown(&screen, 100, 30);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Post this comment to o/r#7?")),
        "{lines:#?}"
    );
    assert!(lines.iter().any(|l| l.contains("post me")));
    press(&mut screen, KeyCode::Char('n'));
    let Overlay::Input { editor, .. } = &screen.overlay else {
        panic!("back in the box");
    };
    assert_eq!(editor.text(), "post me");
    assert!(screen.review.comments.is_empty(), "nothing saved yet");
    ctrl(&mut screen, KeyCode::Char('g'));
    let effects = press(&mut screen, KeyCode::Char('y'));
    assert!(effects.iter().any(
        |e| matches!(e, Effect::Fetch(Job::Diff(DiffJob::Post { body, .. })) if body == "post me")
    ));
    assert_eq!(screen.review.comments.len(), 1);

    key(&mut screen, 'm');
    press(&mut screen, KeyCode::Char('p'));
    assert!(matches!(screen.overlay, Overlay::Confirm { .. }));
    press(&mut screen, KeyCode::Esc);
    assert!(
        matches!(screen.overlay, Overlay::Comments { .. }),
        "n and esc go back to the list"
    );
}

#[test]
fn lines_of_an_opened_fold_can_be_asked_about_but_github_cant_take_them() {
    let dir = tempfile::tempdir().unwrap();
    let (mut screen, stages) = pr_screen(dir.path(), "aaaaaaa111");
    deliver_current(&mut screen, &stages[1]);
    to_fold(&mut screen);
    press(&mut screen, KeyCode::Enter);
    to_text(&mut screen, "line 3");
    typed(&mut screen, "@q");
    let (text, _) = sent(&press(&mut screen, KeyCode::Enter)).expect("asked");
    assert!(
        text.contains("```diff\n line 3\n```"),
        "the line itself, with no hunk: {text}"
    );
    key(&mut screen, 'm');
    let effects = press(&mut screen, KeyCode::Char('p'));
    assert!(
        matches!(&effects[..], [Effect::Warn(w)] if w.contains("one hunk of the PR's diff")),
        "{effects:?}"
    );
    assert!(
        matches!(screen.overlay, Overlay::Comments { .. }),
        "no question asked"
    );
}

#[test]
fn an_old_comment_on_lines_outside_every_hunk_quotes_at_most_200_of_them() {
    let old: String = (1..=1000).map(|n| format!("line {n}\n")).collect();
    let new = old.replace("line 5\n", "LINE 5\n");
    let (_repo, mut screen) = repo_screen(&old, &new, Mode::Inline);
    let at = |no| LineNo {
        side: Side::New,
        no,
    };
    let target = Target::Line {
        file: "src/lib.rs".into(),
        start: at(10),
        end: at(900),
    };
    screen
        .review
        .add(target, None, "all of it".into(), jiff::Timestamp::now());
    key(&mut screen, 'm');
    let effects = press(&mut screen, KeyCode::Char('y'));
    let [Effect::Copy { text, .. }] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert!(
        text.contains("\n line 10\n") && text.contains("\n line 209\n"),
        "{text}"
    );
    assert!(!text.contains(" line 210\n"), "cut after 200 lines");
    assert!(
        text.contains("\n… cut here: lines 210-900 aren't quoted\n```"),
        "{text}"
    );
}

#[test]
fn y_copying_every_comment_finds_the_repo_once() {
    let (_repo, mut screen) = two_hunks(Mode::Inline);
    for line in ["LINE 5", "LINE 35", "line 36"] {
        to_text(&mut screen, line);
        typed(&mut screen, "cnote");
        press(&mut screen, KeyCode::Enter);
    }
    crate::git::FINDS.with(|n| n.set(0));
    let effects = press(&mut screen, KeyCode::Char('Y'));
    let [Effect::Copy { text, what }] = &effects[..] else {
        panic!("{effects:?}");
    };
    assert_eq!(what, "3 comments");
    assert_eq!(text.matches("on branch main").count(), 3, "{text}");
    assert_eq!(
        crate::git::FINDS.with(|n| n.get()),
        1,
        "git runs once for all three"
    );
}

#[test]
fn a_question_from_the_rex_palette_is_asked_at_once_about_the_line() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "retries = 5");
    let (effects, answer) = Screen::ask(&mut screen, Some("why 5?"));
    answer.unwrap();
    let (text, _) = sent(&effects).expect("sent without a box");
    assert!(text.contains("src/lib.rs line 39 (new side)"), "{text}");
    assert!(text.ends_with("```\n\nwhy 5?\n"), "{text}");
    assert!(matches!(screen.overlay, Overlay::None));
    Screen::ask(&mut screen, None).1.unwrap();
    assert!(matches!(
        &screen.overlay,
        Overlay::Input {
            purpose: Purpose::Ask(_),
            ..
        }
    ));
}

#[test]
fn after_an_ask_the_cursor_goes_to_the_first_line_asked_about() {
    let (_repo, mut screen) = rust_screen();
    to_text(&mut screen, "let v29");
    let first = screen.cursor;
    typed(&mut screen, "Vj@why");
    assert_ne!(screen.cursor, first);
    assert!(sent(&press(&mut screen, KeyCode::Enter)).is_some());
    assert_eq!(screen.cursor, first);
    assert_eq!(screen.select_from, None);
}

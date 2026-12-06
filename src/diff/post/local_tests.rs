//! Posting from a local diff: to the open PR of its branch, at that PR's
//! head, and only once the comment's lines are the same in that PR's diff.

use super::super::layout::Mode;
use super::super::pr::tests::{head_at, pr_patch};
use super::super::screen::DiffScreen;
use super::super::source::tests::TempRepo;
use super::super::source::{Source, Spec};
use super::super::theme::Theme;
use super::super::{answer, load};
use super::tests::{PATCH, answer_post, press};
use super::*;
use crate::diff::comments::LineNo;
use crate::forge::fake::Fake;
use crate::view::app::Screen;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::path::Path;

/// A repo whose origin is `o/r` on GitHub, on branch `feature`, with
/// `app.rs` changed from `a b c` to `a B c` and not committed, as `PATCH`
/// has it; `setup` changes it further.
fn repo(setup: impl FnOnce(&TempRepo)) -> TempRepo {
    let repo = TempRepo::new();
    repo.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    repo.write("app.rs", "a\nb\nc\n");
    repo.commit("init");
    repo.write("app.rs", "a\nB\nc\n");
    setup(&repo);
    repo
}

/// `repo`'s uncommitted diff, open in `mode`, its reviews kept under
/// `state`.
fn screen(repo: &TempRepo, state: &Path, mode: Mode) -> DiffScreen {
    let spec = Spec {
        source: Source::Uncommitted,
        paths: Vec::new(),
    };
    let loaded = load(&spec, &repo.path()).unwrap();
    let (mut screen, effects) =
        DiffScreen::new(spec, repo.path(), state.into(), mode, Theme::default());
    screen.done(&answer(&effects, Ok(loaded)));
    screen
}

/// GitHub with PR o/r#7 open from `feature` at head `abc123`, its diff
/// `diff` there.
fn github(diff: &str) -> Fake {
    Fake {
        patch: Some(pr_patch(diff, "abc123")),
        branch_prs: [("feature".to_owned(), 7)].into(),
        ..Fake::default()
    }
}

/// The post among `effects`: where it goes, its body, and its review key
/// and comment id.
fn post_of(effects: &[Effect]) -> Option<(PostTo, String, (String, CommentId))> {
    effects.iter().find_map(|e| match e {
        Effect::Fetch(Job::Diff(DiffJob::Post { key, id, to, body })) => {
            Some((to.clone(), body.clone(), (key.clone(), *id)))
        }
        _ => None,
    })
}

/// Posts the post among `effects` as the viewer does: sends it to
/// `github`, records the answer under `state` and hands it to `screen`.
/// The answer, and what was said about it.
fn post(
    screen: &mut DiffScreen,
    state: &Path,
    github: &Fake,
    effects: &[Effect],
) -> (Result<String, String>, Vec<Effect>) {
    let (to, body, posted) = post_of(effects).expect("a post");
    let result = send(github, &to, &body);
    let said = answer_post(screen, state, posted, result.clone());
    (result, said)
}

fn shown(screen: &DiffScreen) -> String {
    let (width, height) = (100, 30);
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
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn warned(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Warn(w) => Some(w.as_str()),
            _ => None,
        })
        .collect()
}

/// The saved comment of `screen`'s review under `state`.
fn saved(state: &Path, key: &str) -> super::super::comments::Comment {
    Review::load(state, key).unwrap().comments[0].clone()
}

#[test]
fn a_line_comment_posts_to_the_branchs_open_pr_at_its_head() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(PATCH);
    assert!(press(&mut screen, "jjcwhy?\x07").is_empty());
    assert!(
        shown(&screen).contains("Post this comment to the open PR of feature in o/r?"),
        "{}",
        shown(&screen)
    );
    let effects = press(&mut screen, "y");
    let (result, said) = post(&mut screen, state.path(), &github, &effects);
    let url = result.unwrap();
    assert_eq!(
        *github.posted.lock().unwrap(),
        [(
            ItemRef {
                repo: "o/r".parse().unwrap(),
                number: 7
            },
            Anchor::Line {
                commit: "abc123".into(),
                path: "app.rs".into(),
                start_side: DiffSide::New,
                start: 2,
                side: DiffSide::New,
                end: 2,
            },
            "why?".to_owned()
        )]
    );
    assert_eq!(
        *github.asked.lock().unwrap(),
        ["branch_pr o/r feature"],
        "looked up by the repo's own branch"
    );
    assert!(
        matches!(said.last(), Some(Effect::Say(s)) if *s == format!("Posted the comment on app.rs:2: {url}")),
        "{said:?}"
    );
    let key = &post_of(&effects).unwrap().2.0;
    assert_eq!(saved(state.path(), key).posted(), Some(url.as_str()));
}

#[test]
fn lines_that_differ_at_the_prs_head_are_refused_and_the_comment_kept() {
    let elsewhere = PATCH.replace("@@ -1,3 +1,3 @@", "@@ -4,3 +4,3 @@");
    let other_text = PATCH.replace("+B", "+X");
    for diff in [elsewhere, other_text] {
        let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
        let mut screen = screen(&repo, state.path(), Mode::Split);
        let github = github(&diff);
        let effects = press(&mut screen, "jjcwhy?\x07y");
        let (result, said) = post(&mut screen, state.path(), &github, &effects);
        assert!(result.is_err());
        assert!(github.posted.lock().unwrap().is_empty(), "{diff}");
        assert_eq!(
            warned(&said),
            [
                "Couldn't post the comment on app.rs:2: those lines aren't the same in o/r#7 on GitHub; \
                 push first, or open its diff (hl diff o/r#7) to post there"
            ]
        );
        let key = &post_of(&effects).unwrap().2.0;
        let comment = saved(state.path(), key);
        assert_eq!((comment.body.as_str(), comment.posted()), ("why?", None));
    }
}

#[test]
fn a_selection_from_a_removed_to_an_added_line_needs_both_the_same() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(&PATCH.replace("+B", "+X"));
    let (inline, to_removed_b, select_to_added_b) = ("i", "jj", "Vj");
    let (comment, post_and_confirm) = ("cboth", "\x07y");
    let effects = press(
        &mut screen,
        &[
            inline,
            to_removed_b,
            select_to_added_b,
            comment,
            post_and_confirm,
        ]
        .concat(),
    );
    let (to, _, _) = post_of(&effects).expect("a post");
    assert!(
        matches!(&to, PostTo::Branch { target: Target::Line { start, end, .. }, .. }
            if (start.side, end.side) == (Side::Old, Side::New)),
        "{to:?}"
    );
    let (result, _) = post(&mut screen, state.path(), &github, &effects);
    assert!(result.unwrap_err().contains("aren't the same"));
    assert!(github.posted.lock().unwrap().is_empty());

    let same = super::super::pr::tests::pr_patch(PATCH, "abc123");
    let github = Fake {
        patch: Some(same),
        branch_prs: [("feature".to_owned(), 7)].into(),
        ..Fake::default()
    };
    send(&github, &to, "both").unwrap();
    assert_eq!(
        github.posted.lock().unwrap()[0].1,
        Anchor::Line {
            commit: "abc123".into(),
            path: "app.rs".into(),
            start_side: DiffSide::Old,
            start: 2,
            side: DiffSide::New,
            end: 2,
        }
    );
}

#[test]
fn a_branch_with_no_open_pr_says_so_and_posts_nothing() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = Fake {
        patch: Some(pr_patch(PATCH, "abc123")),
        ..Fake::default()
    };
    let effects = press(&mut screen, "jjcwhy?\x07y");
    let (_, said) = post(&mut screen, state.path(), &github, &effects);
    assert_eq!(
        warned(&said),
        ["Couldn't post the comment on app.rs:2: feature has no open PR in o/r"]
    );
    assert!(github.posted.lock().unwrap().is_empty());
    assert_eq!(*github.calls.lock().unwrap(), ["branch_pr"]);
}

#[test]
fn a_pr_that_moves_while_its_lines_are_checked_isnt_posted_to() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(PATCH);
    github.heads.lock().unwrap().push_back(head_at("def456"));
    let effects = press(&mut screen, "jjcwhy?\x07y");
    let (_, said) = post(&mut screen, state.path(), &github, &effects);
    assert_eq!(
        warned(&said),
        [
            "Couldn't post the comment on app.rs:2: o/r#7 got new commits while it was checked; post again"
        ]
    );
    assert!(github.posted.lock().unwrap().is_empty());
}

#[test]
fn notes_post_at_the_prs_head_without_reading_its_diff() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(PATCH);
    let file = press(&mut screen, "Fnote\x07y");
    post(&mut screen, state.path(), &github, &file).0.unwrap();
    let change = press(&mut screen, "Mall good\x07y");
    post(&mut screen, state.path(), &github, &change).0.unwrap();
    let posted: Vec<Anchor> = github
        .posted
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.1.clone())
        .collect();
    assert_eq!(
        posted,
        [
            Anchor::File {
                commit: "abc123".into(),
                path: "app.rs".into()
            },
            Anchor::Pr
        ]
    );
    assert_eq!(*github.calls.lock().unwrap(), ["branch_pr", "branch_pr"]);
}

/// Pressing ctrl+g on a comment on app.rs:2 of `repo`'s diff: what was
/// said, whether a post started, and whether the box still holds it with
/// no question asked.
fn refused(repo: &TempRepo) -> (Vec<String>, bool, bool) {
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(repo, state.path(), Mode::Split);
    let effects = press(&mut screen, "jjcwhy?\x07");
    let shown = shown(&screen);
    let kept = shown.contains("why?") && !shown.contains("Post this comment");
    let said = warned(&effects).into_iter().map(str::to_owned).collect();
    (said, post_of(&effects).is_some(), kept)
}

#[test]
fn a_detached_head_or_a_repo_off_github_has_no_pr_to_post_to() {
    let detached = repo(|repo| repo.git(&["checkout", "-q", "--detach"]));
    assert_eq!(
        refused(&detached),
        (
            vec![
                "Not posted: HEAD is detached, so there's no branch whose PR to post to; \
                 check out the PR's branch"
                    .to_owned()
            ],
            false,
            true
        )
    );
    let off_github =
        repo(|repo| repo.git(&["remote", "set-url", "origin", "https://example.com/o/r.git"]));
    assert_eq!(
        refused(&off_github),
        (
            vec![
                "Not posted: this repo has no remote on GitHub, so it has no PR to post to"
                    .to_owned()
            ],
            false,
            true
        )
    );
}

#[test]
fn lines_outside_the_local_diffs_hunks_are_refused() {
    let lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
    let old = lines.join("\n") + "\n";
    let new = old
        .replace("line 2\n", "line two\n")
        .replace("line 19\n", "line nineteen\n");
    let repo = repo(|repo| {
        repo.write("app.rs", &old);
        repo.commit("twenty lines");
        repo.write("app.rs", &new);
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let (to_the_fold, open_it, onto_a_folded_line) = ("jjjjjj", "\r", "j");
    let (comment, post) = ("cx", "\x07");
    let effects = press(
        &mut screen,
        &[to_the_fold, open_it, onto_a_folded_line, comment, post].concat(),
    );
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert!(
        matches!(warned(&effects).as_slice(), [w] if w.starts_with("Not posted: GitHub takes a comment only on lines in one hunk of this diff")
            && w.ends_with("isn't; m lists it, a sends it to the agent")),
        "{effects:?}"
    );
}

/// `screen` loaded again from `repo`'s files as they are now, as the
/// watcher does when they change.
fn reload(screen: &mut DiffScreen, repo: &TempRepo) {
    let effects = press(screen, "r");
    let spec = Spec {
        source: Source::Uncommitted,
        paths: Vec::new(),
    };
    let loaded = load(&spec, &repo.path()).unwrap();
    screen.done(&answer(&effects, Ok(loaded)));
}

#[test]
fn a_comment_whose_code_moved_says_so_and_isnt_posted() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let (on_line_b, comment_and_save) = ("jj", "cthis B is wrong\r");
    press(&mut screen, &[on_line_b, comment_and_save].concat());
    repo.write("app.rs", "a\nINSERTED\nB\nc\n");
    reload(&mut screen, &repo);
    let pushed = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,4 @@\n a\n-b\n+INSERTED\n+B\n c\n";
    let github = github(pushed);

    let effects = press(&mut screen, "mp");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the code under the comment on app.rs:2 changed since it was written; \
             m lists it, a sends it to the agent"
        ]
    );
    assert!(!shown(&screen).contains("Post this comment"));
    assert!(
        shown(&screen).contains("app.rs:2  this B is wrong  draft · code changed"),
        "{}",
        shown(&screen)
    );
    press(&mut screen, "\x1b");
    assert!(
        shown(&screen).contains("app.rs:2 · its code changed · this B is wrong"),
        "{}",
        shown(&screen)
    );
    assert!(github.calls.lock().unwrap().is_empty());

    let copied = press(&mut screen, "my");
    let text = copied
        .iter()
        .find_map(|e| match e {
            Effect::Copy { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("a copy");
    assert!(
        text.starts_with("app.rs:2 as it read when commented on (it has changed since)")
            && text.contains("```diff\n B\n```\n\nthis B is wrong")
            && !text.contains("INSERTED"),
        "{text}"
    );
}

#[test]
fn a_local_comment_saved_before_lines_were_kept_isnt_posted() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let key = load(
        &Spec {
            source: Source::Uncommitted,
            paths: Vec::new(),
        },
        &repo.path(),
    )
    .unwrap()
    .patch
    .key
    .clone();
    let mut review = Review::load(state.path(), &key).unwrap();
    let new_2 = LineNo {
        side: Side::New,
        no: 2,
    };
    let target = Target::Line {
        file: "app.rs".into(),
        start: new_2,
        end: new_2,
    };
    review.add(target, None, "old note".into(), jiff::Timestamp::now());
    review.save(state.path()).unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let effects = press(&mut screen, "mp");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the comment on app.rs:2 was saved before HemLock kept the code it's on, \
             so it can't tell that code is unchanged; y copies it"
        ]
    );
}

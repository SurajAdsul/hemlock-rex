//! Posting from a local diff: to the open PR of its branch's upstream,
//! named in the question, at the head it had then, and only once the
//! comment's lines are the same in that PR's diff.

use super::super::layout::Mode;
use super::super::pr::tests::{head_at, pr_patch};
use super::super::screen::DiffScreen;
use super::super::source::tests::TempRepo;
use super::super::source::{Source, Spec};
use super::super::theme::Theme;
use super::super::{Done as DiffDone, answer, load};
use super::tests::{PATCH, answer_post, press};
use super::*;
use crate::diff::comments::LineNo;
use crate::forge::fake::Fake;
use crate::view::app::{Done, Screen};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::path::Path;

/// A repo whose origin is `o/r` on GitHub, on branch `feature`, which
/// tracks origin's `feature`, with `app.rs` changed from `a b c` to `a B c`
/// and not committed, as `PATCH` has it; `setup` changes it further.
fn repo(setup: impl FnOnce(&TempRepo)) -> TempRepo {
    let repo = TempRepo::new();
    repo.git(&["remote", "add", "origin", "https://github.com/o/r.git"]);
    repo.git(&["checkout", "-q", "-b", "feature"]);
    tracks(&repo, "origin", "feature");
    repo.write("app.rs", "a\nb\nc\n");
    repo.commit("init");
    repo.write("app.rs", "a\nB\nc\n");
    setup(&repo);
    repo
}

/// Makes `feature` track `branch` on `remote`, as `git push -u` does.
fn tracks(repo: &TempRepo, remote: &str, branch: &str) {
    tracks_as(repo, "feature", remote, branch);
}

/// Makes local branch `local` track `branch` on `remote`.
fn tracks_as(repo: &TempRepo, local: &str, remote: &str, branch: &str) {
    repo.git(&["config", &format!("branch.{local}.remote"), remote]);
    let merge = format!("refs/heads/{branch}");
    repo.git(&["config", &format!("branch.{local}.merge"), &merge]);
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

/// GitHub with PR o/r#7, "Tidy app.rs", open from `o:feature` at head
/// `abc123`, its diff `diff` there.
fn github(diff: &str) -> Fake {
    Fake {
        patch: Some(pr_patch(diff, "abc123")),
        branch_prs: open_prs("o:feature"),
        ..Fake::default()
    }
}

/// PR #7, "Tidy app.rs", open from `head`.
fn open_prs(head: &str) -> std::collections::HashMap<String, (u64, String)> {
    [(head.to_owned(), (7, "Tidy app.rs".to_owned()))].into()
}

/// Answers the PR lookup among `effects` from `github`, as the viewer
/// does: what the screen says to it.
fn find(screen: &mut DiffScreen, github: &Fake, effects: &[Effect]) -> Vec<Effect> {
    let (lookup, asked) = effects
        .iter()
        .find_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::FindPr { lookup, asked })) => {
                Some((lookup.clone(), asked.clone()))
            }
            _ => None,
        })
        .expect("a PR lookup");
    let result = super::find(github, &lookup);
    screen.done(&Done::Diff(DiffDone::FoundPr { asked, result }))
}

/// Presses `keys`, which end in asking to post, lets `github` answer the
/// PR lookup, and answers the question yes: what that did.
fn confirmed(screen: &mut DiffScreen, github: &Fake, keys: &str) -> Vec<Effect> {
    let asking = press(screen, keys);
    let found = find(screen, github, &asking);
    assert!(found.is_empty(), "{found:?}");
    press(screen, "y")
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
    shown_at(screen, 100, 30)
}

fn shown_at(screen: &DiffScreen, width: u16, height: u16) -> String {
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

/// The review key of `repo`'s uncommitted diff.
fn key_of(repo: &TempRepo) -> String {
    let spec = Spec {
        source: Source::Uncommitted,
        paths: Vec::new(),
    };
    load(&spec, &repo.path()).unwrap().patch.key.clone()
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
    let asking = press(&mut screen, "jjcwhy?\x07");
    assert!(
        shown(&screen).contains("Finding the open PR of o:feature in o/r…"),
        "{}",
        shown(&screen)
    );
    assert!(press(&mut screen, "y").is_empty(), "y waits for the PR");
    assert!(find(&mut screen, &github, &asking).is_empty());
    assert!(
        shown(&screen).contains("Post this comment to o/r#7 “Tidy app.rs”?"),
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
        ["branch_pr o/r o:feature", "branch_pr o/r o:feature"],
        "looked up by the branch's upstream for the question, then again for its head"
    );
    assert!(
        matches!(said.last(), Some(Effect::Say(s)) if *s == format!("Posted the comment on app.rs:2: {url}")),
        "{said:?}"
    );
    let key = &post_of(&effects).unwrap().2.0;
    assert_eq!(saved(state.path(), key).posted(), Some(url.as_str()));
}

/// review-3's probe: `B` is committed (and on GitHub, where the PR adds
/// it), so the local diff shows it unchanged; it's the same code.
#[test]
fn a_line_unchanged_here_and_added_in_the_pr_posts() {
    let repo = repo(|repo| {
        repo.commit("B, on GitHub");
        repo.write("app.rs", "a\nB\nc\nD\n");
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(PATCH);
    let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
    let comment = saved(state.path(), &key_of(&repo));
    assert_eq!(comment.place(), "app.rs:2");
    let (result, said) = post(&mut screen, state.path(), &github, &effects);
    assert!(result.is_ok(), "{said:?}");
    assert_eq!(github.posted.lock().unwrap().len(), 1);
}

#[test]
fn lines_that_differ_at_the_prs_head_are_refused_and_the_comment_kept() {
    let elsewhere = PATCH.replace("@@ -1,3 +1,3 @@", "@@ -4,3 +4,3 @@");
    let other_text = PATCH.replace("+B", "+X");
    for diff in [elsewhere, other_text] {
        let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
        let mut screen = screen(&repo, state.path(), Mode::Split);
        let github = github(&diff);
        let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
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
    let (comment, ask_to_post) = ("cboth", "\x07");
    let effects = confirmed(
        &mut screen,
        &github,
        &[
            inline,
            to_removed_b,
            select_to_added_b,
            comment,
            ask_to_post,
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

    let github = self::github(PATCH);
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
fn a_branch_with_no_open_pr_says_so_and_keeps_the_box() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = Fake {
        patch: Some(pr_patch(PATCH, "abc123")),
        ..Fake::default()
    };
    let asking = press(&mut screen, "jjcwhy?\x07");
    let said = find(&mut screen, &github, &asking);
    assert_eq!(
        warned(&said),
        ["Not posted: o:feature has no open PR in o/r"]
    );
    let shown = shown(&screen);
    assert!(
        shown.contains("why?") && !shown.contains("Post this comment"),
        "{shown}"
    );
    assert!(github.posted.lock().unwrap().is_empty());
    assert_eq!(*github.calls.lock().unwrap(), ["branch_pr"]);
}

#[test]
fn a_fork_branch_finds_its_pr_by_the_owner_and_name_it_tracks() {
    let repo = repo(|repo| {
        repo.git(&["remote", "set-url", "origin", "https://github.com/me/r.git"]);
        repo.git(&["remote", "add", "upstream", "https://github.com/o/r.git"]);
        repo.git(&["branch", "-m", "feature", "topic"]);
        tracks_as(repo, "topic", "origin", "topic");
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = Fake {
        branch_prs: open_prs("me:topic"),
        ..github(PATCH)
    };
    let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
    post(&mut screen, state.path(), &github, &effects)
        .0
        .unwrap();
    assert_eq!(
        *github.asked.lock().unwrap(),
        ["branch_pr o/r me:topic", "branch_pr o/r me:topic"]
    );
    assert_eq!(github.posted.lock().unwrap()[0].0.to_string(), "o/r#7");
}

#[test]
fn a_file_note_on_a_file_outside_the_prs_diff_isnt_posted() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(&PATCH.replace("app.rs", "other.rs"));
    let effects = confirmed(&mut screen, &github, "Fnote\x07");
    let (result, _) = post(&mut screen, state.path(), &github, &effects);
    assert_eq!(
        result.unwrap_err(),
        "app.rs isn't in o/r#7's diff on GitHub; push first, or open its diff (hl diff o/r#7) to post there"
    );
    assert!(github.posted.lock().unwrap().is_empty());
}

#[test]
fn a_commit_diff_has_no_pr_to_post_to() {
    let repo = repo(|repo| repo.commit("B"));
    let state = tempfile::tempdir().unwrap();
    let spec = Spec {
        source: Source::Revision("HEAD".into()),
        paths: Vec::new(),
    };
    let loaded = load(&spec, &repo.path()).unwrap();
    let (mut screen, effects) = DiffScreen::new(
        spec,
        repo.path(),
        state.path().into(),
        Mode::Split,
        Theme::default(),
    );
    screen.done(&answer(&effects, Ok(loaded)));
    let effects = press(&mut screen, "jjcwhy?\x07");
    assert!(
        matches!(effects.as_slice(), [Effect::Say(s)]
            if s.starts_with("A commit's or a range's comments can't be posted")),
        "{effects:?}"
    );
}

#[test]
fn a_pr_that_moves_while_its_lines_are_checked_isnt_posted_to() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(PATCH);
    let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
    github.heads.lock().unwrap().push_back(head_at("def456"));
    let (_, said) = post(&mut screen, state.path(), &github, &effects);
    assert_eq!(
        warned(&said),
        [
            "Couldn't post the comment on app.rs:2: o/r#7 got new commits since HemLock found it; post again"
        ]
    );
    assert!(github.posted.lock().unwrap().is_empty());
}

#[test]
fn notes_post_at_the_head_the_question_named() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = std::sync::Arc::new(github(PATCH));
    let metered = crate::forge::meter::Metered::new(github.clone());
    let file = confirmed(&mut screen, &github, "Fnote\x07");
    let (to, body, _) = post_of(&file).unwrap();
    send(&metered, &to, &body).unwrap();
    let change = confirmed(&mut screen, &github, "Mall good\x07");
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
    assert_eq!(
        *github.calls.lock().unwrap(),
        ["branch_pr", "diff", "branch_pr", "branch_pr"],
        "a file note checks its file is in the PR's diff, then that the PR's head is the \
         one the question named; a note on the change needs nothing"
    );
    assert_eq!(
        metered.spent().points(),
        0,
        "posting a file note costs no GraphQL points: {}",
        metered.spent()
    );
}

#[test]
fn a_line_comment_from_a_local_diff_costs_no_graphql_points() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = std::sync::Arc::new(github(PATCH));
    let metered = crate::forge::meter::Metered::new(github.clone());
    let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
    let (to, body, _) = post_of(&effects).unwrap();
    send(&metered, &to, &body).unwrap();
    assert_eq!(github.posted.lock().unwrap().len(), 1);
    assert_eq!(metered.spent().points(), 0, "{}", metered.spent());
}

#[test]
fn a_pr_that_closed_while_its_lines_are_checked_isnt_posted_to() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let mut github = github(PATCH);
    let effects = confirmed(&mut screen, &github, "jjcwhy?\x07");
    github.branch_prs.clear();
    let (_, said) = post(&mut screen, state.path(), &github, &effects);
    assert_eq!(
        warned(&said),
        [
            "Couldn't post the comment on app.rs:2: o/r#7 is no longer the open PR of o:feature; post again"
        ]
    );
    assert!(github.posted.lock().unwrap().is_empty());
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
fn a_branch_on_the_repos_default_branch_has_no_pr_of_its_own_to_post_to() {
    let on_main = repo(|repo| {
        repo.git(&["branch", "-m", "feature", "main"]);
        tracks_as(repo, "main", "origin", "main");
    });
    let why = "Not posted: main tracks main, the default branch of o/r, so it has no PR \
               of its own to post to; push it to a branch of its own first \
               (git push -u origin main)";
    assert_eq!(refused(&on_main), (vec![why.to_owned()], false, true));
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&on_main, state.path(), Mode::Split);
    let effects = press(&mut screen, "Fnote\x07");
    assert_eq!(warned(&effects), [why], "nor a note, which needs no lines");
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Fetch(Job::Diff(DiffJob::FindPr { .. })))),
        "GitHub isn't asked: {effects:?}"
    );
}

/// review-3's stacked-branch probe: `fix`, started from a colleague's
/// origin/feature-x and never sent up, looked up and could post to the
/// colleague's PR.
#[test]
fn a_branch_started_from_another_feature_branch_doesnt_find_that_branchs_pr() {
    let repo = repo(|repo| {
        repo.git(&["branch", "-m", "feature", "fix"]);
        tracks_as(repo, "fix", "origin", "feature-x");
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let effects = press(&mut screen, "Fnote\x07");
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::Fetch(Job::Diff(DiffJob::FindPr { .. })))),
        "looked up someone else's PR: {effects:?}"
    );
    assert_eq!(
        warned(&effects),
        [
            "Not posted: fix only tracks feature-x, a branch of another name, so that branch's \
             PR isn't fix's; if feature-x is this work's branch, give fix its name \
             (git branch -m feature-x), else push fix to a branch of its own first \
             (git push -u origin fix)"
        ]
    );
}

#[test]
fn a_detached_head_a_branch_tracking_nothing_or_a_repo_off_github_has_no_pr_to_post_to() {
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
    let untracked = repo(|repo| repo.git(&["config", "--unset", "branch.feature.remote"]));
    assert_eq!(
        refused(&untracked).0,
        [
            "Not posted: feature has no upstream branch on GitHub, so HemLock can't tell \
          which PR is its; git push -u sets one"
        ]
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
        matches!(warned(&effects).as_slice(), [w] if *w == "Not posted: none of app.rs:7's lines is in a hunk of this diff, \
                  and GitHub takes comments only on lines in the hunks; m lists it, \
                  a sends it to the agent"),
        "{effects:?}"
    );
}

/// A repo whose `app.rs` has twenty lines, `line 2` and `line 19` changed:
/// two hunks with a fold of lines 6 to 15 between them. The PR's diff on
/// GitHub, `TWENTY_PR`, is the same.
fn twenty_lines() -> TempRepo {
    let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    let new = old
        .replace("line 2\n", "line two\n")
        .replace("line 19\n", "line nineteen\n");
    repo(|repo| {
        repo.write("app.rs", &old);
        repo.commit("twenty lines");
        repo.write("app.rs", &new);
    })
}

const TWENTY_PR: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
    --- a/app.rs\n+++ b/app.rs\n\
    @@ -1,5 +1,5 @@\n line 1\n-line 2\n+line two\n line 3\n line 4\n line 5\n\
    @@ -16,5 +16,5 @@\n line 16\n line 17\n line 18\n-line 19\n+line nineteen\n line 20\n";

/// The line anchor of a post from `start` to `end`, new side.
fn new_lines(start: u32, end: u32) -> Anchor {
    Anchor::Line {
        commit: "abc123".into(),
        path: "app.rs".into(),
        start_side: DiffSide::New,
        start,
        side: DiffSide::New,
        end,
    }
}

#[test]
fn a_selection_over_two_hunks_posts_on_both_and_the_question_says_github_shows_the_last() {
    let (state, repo) = (tempfile::tempdir().unwrap(), twenty_lines());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(TWENTY_PR);
    let (to_line_1, select_to_line_20) = ("j", "Vjjjjjjjjjj");
    let asking = press(
        &mut screen,
        &[to_line_1, select_to_line_20, "cboth\x07"].concat(),
    );
    assert!(find(&mut screen, &github, &asking).is_empty());
    let question = shown(&screen);
    for line in [
        "│ app.rs:1-20 ",
        "│ posts on app.rs:1-20 ",
        "│ GitHub shows only the last hunk's lines, app.rs:16-20, under",
        "│ y post    n back",
    ] {
        assert!(question.contains(line), "{line:?} in {question}");
    }
    let effects = press(&mut screen, "y");
    let (result, said) = post(&mut screen, state.path(), &github, &effects);
    assert!(result.is_ok(), "{said:?}");
    assert_eq!(github.posted.lock().unwrap()[0].1, new_lines(1, 20));
}

#[test]
fn an_end_in_an_opened_fold_posts_from_the_last_line_in_a_hunk() {
    let (state, repo) = (tempfile::tempdir().unwrap(), twenty_lines());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(TWENTY_PR);
    let (open_the_fold, to_line_1, select_to_line_10) = ("jjjjjj\r", "gj", "Vjjjjjjjjj");
    let asking = press(
        &mut screen,
        &[open_the_fold, to_line_1, select_to_line_10, "cx\x07"].concat(),
    );
    assert!(find(&mut screen, &github, &asking).is_empty());
    let question = shown(&screen);
    assert!(
        question.contains("app.rs:1-10") && question.contains("posts on app.rs:1-5"),
        "{question}"
    );
    let effects = press(&mut screen, "y");
    let (result, said) = post(&mut screen, state.path(), &github, &effects);
    assert!(result.is_ok(), "{said:?}");
    assert_eq!(github.posted.lock().unwrap()[0].1, new_lines(1, 5));
}

#[test]
fn a_two_hunk_selection_whose_second_hunk_differs_on_github_isnt_posted() {
    let (state, repo) = (tempfile::tempdir().unwrap(), twenty_lines());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(&TWENTY_PR.replace("+line nineteen", "+line 19!"));
    let effects = confirmed(&mut screen, &github, "jVjjjjjjjjjjcboth\x07");
    let (result, _) = post(&mut screen, state.path(), &github, &effects);
    assert!(
        result.as_ref().unwrap_err().contains("aren't the same"),
        "{result:?}"
    );
    assert!(github.posted.lock().unwrap().is_empty());
}

/// `screen` loaded again from `repo`'s files as they are now, as the
/// watcher does when they change.
fn reload(screen: &mut DiffScreen, repo: &TempRepo) {
    let effects = screen.done(&Done::Diff(DiffDone::Changed { cwd: repo.path() }));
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
            && text.contains("```diff\n+B\n```\n\nthis B is wrong")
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
            "Not posted: HemLock didn't keep the code the comment on app.rs:2 was written on \
             (an older HemLock saved it, or its lines were outside the diff and not loaded), \
             so it can't tell that code is unchanged; y copies it"
        ]
    );
}

/// app.rs with a line inserted above `B`, so `B` is new line 3 and new
/// line 2 reads `INSERTED`; and GitHub's diff of that.
const INSERTED_ABOVE_B: (&str, &str) = (
    "a\nINSERTED\nB\nc\n",
    "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
     --- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,4 @@\n a\n-b\n+INSERTED\n+B\n c\n",
);

#[test]
fn code_moving_while_the_box_is_open_keeps_the_comment_on_what_it_was_written_on() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let (on_line_b, write) = ("jj", "cthis B is wrong");
    press(&mut screen, &[on_line_b, write].concat());
    repo.write("app.rs", INSERTED_ABOVE_B.0);
    reload(&mut screen, &repo);
    let github = github(INSERTED_ABOVE_B.1);

    let effects = press(&mut screen, "\x07");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the code under the comment on app.rs:2 changed since it was written; \
             m lists it, a sends it to the agent"
        ]
    );
    assert!(
        shown(&screen).contains("this B is wrong"),
        "the box keeps it"
    );

    press(&mut screen, "\r");
    let comment = saved(state.path(), &key_of(&repo));
    assert_eq!(
        comment.lines.as_ref().map(|l| l[0].text.as_str()),
        Some("B"),
        "kept the line it was written on, not INSERTED"
    );
    let effects = press(&mut screen, "mp");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert!(
        shown(&screen).contains("app.rs:2  this B is wrong  draft · code changed"),
        "{}",
        shown(&screen)
    );
    assert!(github.calls.lock().unwrap().is_empty());
}

#[test]
fn code_moving_while_the_question_is_open_isnt_posted() {
    let (state, repo) = (tempfile::tempdir().unwrap(), repo(|_| {}));
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(INSERTED_ABOVE_B.1);
    let asking = press(&mut screen, "jjcthis B is wrong\x07");
    assert!(find(&mut screen, &github, &asking).is_empty());
    repo.write("app.rs", INSERTED_ABOVE_B.0);
    reload(&mut screen, &repo);

    let effects = press(&mut screen, "y");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the code under the comment on app.rs:2 changed since it was written; \
             m lists it, a sends it to the agent"
        ]
    );
    assert_eq!(*github.calls.lock().unwrap(), ["branch_pr"]);
    assert!(github.posted.lock().unwrap().is_empty());
    press(&mut screen, "m");
    assert!(
        shown(&screen).contains("app.rs:2  this B is wrong  draft · code changed"),
        "{}",
        shown(&screen)
    );
}

#[test]
fn lines_that_left_the_diff_are_called_gone_not_changed() {
    let lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
    let old = lines.join("\n") + "\n";
    let repo = repo(|repo| {
        repo.write("app.rs", &old);
        repo.commit("twenty");
        repo.write("app.rs", &old.replace("line 2\n", "line two\n"));
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let (on_line_two, comment_and_save) = ("jj", "cnote\r");
    press(&mut screen, &[on_line_two, comment_and_save].concat());
    assert_eq!(saved(state.path(), &key_of(&repo)).place(), "app.rs:2");
    // Undo that change and change a far line instead: the file stays in
    // the diff, its line 2 doesn't.
    repo.write("app.rs", &old.replace("line 19\n", "line nineteen\n"));
    reload(&mut screen, &repo);
    let rows = shown(&screen);
    assert!(
        rows.contains("app.rs:2 · not in the diff now · note"),
        "{rows}"
    );
    assert!(!rows.contains("its code changed"), "{rows}");
    press(&mut screen, "m");
    let list = shown(&screen);
    assert!(
        list.contains("app.rs:2  note  draft · not in the diff now"),
        "{list}"
    );
}

#[test]
fn a_comment_on_lines_outside_the_hunks_keeps_them_and_knows_when_they_change() {
    let lines: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
    let old = lines.join("\n") + "\n";
    let changed = old
        .replace("line 2\n", "line two\n")
        .replace("line 19\n", "line nineteen\n");
    let repo = repo(|repo| {
        repo.write("app.rs", &old);
        repo.commit("twenty lines");
        repo.write("app.rs", &changed);
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let (to_the_fold, open_it, onto_a_folded_line) = ("jjjjjj", "\r", "j");
    press(
        &mut screen,
        &[to_the_fold, open_it, onto_a_folded_line, "cabout seven\r"].concat(),
    );
    let comment = saved(state.path(), &key_of(&repo));
    assert_eq!(comment.place(), "app.rs:7");
    assert_eq!(
        comment
            .lines
            .as_ref()
            .map(|l| l.iter().map(|q| q.text.as_str()).collect::<Vec<_>>()),
        Some(vec!["line 7"]),
        "kept from the file's contents"
    );
    assert!(
        !shown(&screen).contains("its code changed"),
        "{}",
        shown(&screen)
    );

    repo.write("app.rs", &changed.replace("line 7\n", "line seven\n"));
    reload(&mut screen, &repo);
    assert!(
        shown(&screen).contains("app.rs:7 · its code changed · about seven"),
        "{}",
        shown(&screen)
    );
    let effects = press(&mut screen, "mp");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the code under the comment on app.rs:7 changed since it was written; \
             m lists it, a sends it to the agent"
        ]
    );
    press(&mut screen, "\x1b");
    let copied = press(&mut screen, "my");
    let text = copied
        .iter()
        .find_map(|e| match e {
            Effect::Copy { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("a copy");
    assert!(
        text.contains("line 7") && !text.contains("line seven"),
        "quotes what it was written on: {text}"
    );
}

#[test]
fn a_moved_comments_old_code_keeps_its_marks_and_each_line_once() {
    let repo = repo(|repo| {
        repo.write("app.rs", "a\nb\nb\nc\nd\n");
        repo.commit("five");
        repo.write("app.rs", "a\nNEW\nb\nb\nd\n");
    });
    let state = tempfile::tempdir().unwrap();
    let mut screen = screen(&repo, state.path(), Mode::Inline);
    let (onto_new, select_down_to_c) = ("jj", "Vjjj");
    press(
        &mut screen,
        &[onto_new, select_down_to_c, "cright to left\r"].concat(),
    );
    assert_eq!(
        saved(state.path(), &key_of(&repo)).place(),
        "app.rs:2-4 (old)",
        "from the added line down to the removed one"
    );
    repo.write("app.rs", "TOP\na\nNEW\nb\nb\nd\n");
    reload(&mut screen, &repo);
    let copied = press(&mut screen, "my");
    let text = copied
        .iter()
        .find_map(|e| match e {
            Effect::Copy { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("a copy");
    assert!(text.contains("```diff\n+NEW\n b\n b\n-c\n```"), "{text}");
}

/// A repo whose `app.rs` has three hundred lines, `line 2` and `line 290`
/// changed: two hunks with a fold of lines 6 to 286 between them. The
/// PR's diff on GitHub, `FAR_PR`, is the same.
fn far_apart() -> (TempRepo, String) {
    let old: String = (1..=300).map(|n| format!("line {n}\n")).collect();
    let new = old
        .replace("line 2\n", "line two\n")
        .replace("line 290\n", "line ninety\n");
    let repo = repo(|repo| {
        repo.write("app.rs", &old);
        repo.commit("three hundred lines");
        repo.write("app.rs", &new);
    });
    (repo, new)
}

const FAR_PR: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
    --- a/app.rs\n+++ b/app.rs\n\
    @@ -1,5 +1,5 @@\n line 1\n-line 2\n+line two\n line 3\n line 4\n line 5\n\
    @@ -287,7 +287,7 @@\n line 287\n line 288\n line 289\n-line 290\n+line ninety\n \
    line 291\n line 292\n line 293\n";

/// From line 1 down over the fold to line 290, and a comment on it saved.
const FROM_1_TO_290: &str = "jVjjjjjjjjjcfar apart\r";

#[test]
fn a_comment_over_hunks_far_apart_keeps_every_line_and_posts_on_both() {
    let (state, (repo, _)) = (tempfile::tempdir().unwrap(), far_apart());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    press(&mut screen, FROM_1_TO_290);
    let comment = saved(state.path(), &key_of(&repo));
    assert_eq!(comment.place(), "app.rs:1-290");
    let lines = comment.lines.expect("kept its lines");
    assert_eq!(
        lines.len(),
        290,
        "every line, the 281 between the hunks too"
    );
    assert_eq!(lines[149].text, "line 150");

    let github = github(FAR_PR);
    let effects = confirmed(&mut screen, &github, "mp");
    let (result, said) = post(&mut screen, state.path(), &github, &effects);
    assert!(result.is_ok(), "{said:?}");
    assert_eq!(github.posted.lock().unwrap()[0].1, new_lines(1, 290));
}

#[test]
fn a_comment_over_hunks_far_apart_isnt_posted_once_either_hunk_changes() {
    let (state, (repo, new)) = (tempfile::tempdir().unwrap(), far_apart());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    press(&mut screen, FROM_1_TO_290);
    repo.write("app.rs", &new.replace("line two\n", "line TWO\n"));
    reload(&mut screen, &repo);

    let effects = press(&mut screen, "mp");
    assert!(post_of(&effects).is_none(), "{effects:?}");
    assert_eq!(
        warned(&effects),
        [
            "Not posted: the code under the comment on app.rs:1-290 changed since it was \
             written; m lists it, a sends it to the agent"
        ]
    );
    assert!(
        shown(&screen).contains("app.rs:1-290  far apart  draft · code changed"),
        "{}",
        shown(&screen)
    );
    press(&mut screen, "\x1b");
    let copied = press(&mut screen, "my");
    let text = copied
        .iter()
        .find_map(|e| match e {
            Effect::Copy { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .expect("a copy");
    assert!(
        text.contains("+line two\n line 3\n")
            && text.contains(" line 200\n… cut here: the last 90 lines aren't quoted\n```"),
        "quotes what it was written on, up to the cap: {text}"
    );
}

#[test]
fn the_question_is_as_tall_as_its_lines_wrap_so_its_keys_show() {
    let (state, repo) = (tempfile::tempdir().unwrap(), twenty_lines());
    let mut screen = screen(&repo, state.path(), Mode::Split);
    let github = github(TWENTY_PR);
    let asking = press(&mut screen, "jVjjjjjjjjjjcboth\x07");
    assert!(find(&mut screen, &github, &asking).is_empty());
    for width in 30..=100 {
        let question = shown_at(&screen, width, 40);
        assert!(
            question.contains("GitHub shows only") && question.contains("y post    n back"),
            "width {width}:\n{question}"
        );
    }
}

//! Posting a diff's saved comments to the forge: a line or selection as
//! a review comment at the head commit, a file note as a file comment,
//! and a whole-change note on the conversation. A PR's diff posts to that
//! PR; a local diff posts to the open PR of its branch, as leaf does, but
//! a line comment goes only once its lines are the same in that PR's diff
//! at its head, so it never lands on other code. The viewer posts each
//! comment at most once at a time and records the answer in its review's
//! file, so it's kept whether or not the screen that posted it is open.

use super::ask::{hunk_of, index_in};
use super::comments::{CommentId, LineNo, Review, Side, State, Target};
use super::patch::{self, FileDiff};
use super::screen::Standing;
use super::{Job as DiffJob, Loaded};
use crate::forge::{Anchor, DiffSide, Forge, ItemRef, RepoId};
use crate::view::app::{Effect, Job};
use std::path::Path;

/// Where a diff's comments post.
#[derive(Debug, Clone, Copy)]
pub enum Venue<'a> {
    /// A PR's diff: to that PR, once the diff is GitHub's current one.
    Pr(Standing),
    /// A local diff of the worktree holding this folder: to the open PR
    /// of its branch.
    Local(&'a Path),
    /// A patch file: nowhere.
    Nowhere,
}

/// Where a comment posts, as the viewer's post job takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostTo {
    /// A PR, at the head commit its current diff ends at.
    Pr { item: ItemRef, anchor: Anchor },
    /// The open PR of `branch` in `repo`, at its head. A line comment
    /// goes only if `shown`, its lines as the local diff shows them, are
    /// in one hunk of that PR's diff at its head, the same.
    Branch {
        repo: RepoId,
        branch: String,
        target: Target,
        shown: Vec<Shown>,
    },
}

impl PostTo {
    /// The PR, as the question before posting names it.
    pub fn label(&self) -> String {
        match self {
            PostTo::Pr { item, .. } => item.to_string(),
            PostTo::Branch { repo, branch, .. } => format!("the open PR of {branch} in {repo}"),
        }
    }
}

/// A line a comment is on, numbered on one side, as a diff shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub side: Side,
    pub no: u32,
    pub text: String,
}

/// The lines from `start` to `end` of `file` a comment on them is on, as
/// the diff shows them: each line numbered on `start`'s or `end`'s side,
/// with its number there. `None` when they aren't in one hunk.
fn shown(file: &FileDiff, start: LineNo, end: LineNo) -> Option<Vec<Shown>> {
    let k = hunk_of(file, start.side, start.no)?;
    if hunk_of(file, end.side, end.no) != Some(k) {
        return None;
    }
    let hunk = &file.hunks()[k];
    let (first, last) = (
        index_in(hunk, start.side, start.no)?,
        index_in(hunk, end.side, end.no)?,
    );
    let mut sides = vec![start.side];
    if end.side != start.side {
        sides.push(end.side);
    }
    let lines = &hunk.lines[first.min(last)..=first.max(last)];
    Some(
        lines
            .iter()
            .flat_map(|line| {
                sides.iter().filter_map(move |&side| {
                    let no = match side {
                        Side::Old => line.old_no,
                        Side::New => line.new_no,
                    }?;
                    Some(Shown {
                        side,
                        no,
                        text: line.text.clone(),
                    })
                })
            })
            .collect(),
    )
}

/// Where a comment on `target` posts from the diff `loaded`, or the
/// effects that say why it can't now. A PR diff that isn't known to be
/// GitHub's current one would put it on the wrong lines, and GitHub takes
/// line comments only on lines in one of the PR's hunks. A local diff
/// needs its branch and the repo on GitHub; whether that branch has an
/// open PR, and the lines are the same there, is known only once the post
/// asks GitHub.
pub fn destination(
    loaded: Option<&Loaded>,
    venue: Venue,
    target: &Target,
    posted: Option<&str>,
) -> Result<PostTo, Vec<Effect>> {
    let Some(loaded) = loaded else {
        return Err(vec![Effect::Say("Still loading".into())]);
    };
    if let Some(url) = posted {
        return Err(vec![Effect::Say(format!("Already posted: {url}"))]);
    }
    // The lines a line comment is on, unless they aren't in one hunk.
    let lines = |hunks: &str| match target {
        Target::Line { file, start, end } => {
            let file_diff = loaded.patch.diff.files.iter().find(|f| f.path() == file);
            file_diff
                .and_then(|d| shown(d, *start, *end))
                .ok_or_else(|| {
                    vec![Effect::Warn(format!(
                        "Not posted: GitHub takes a comment only on lines in one hunk {hunks}, \
                     and {} isn't; m lists it, a sends it to the agent",
                        target.place()
                    ))]
                })
        }
        Target::File { .. } | Target::Change => Ok(Vec::new()),
    };
    let (standing, pr) = match (venue, &loaded.patch.pr) {
        (Venue::Pr(standing), Some(pr)) => (standing, pr),
        (Venue::Local(cwd), _) => {
            let (repo, branch) = branch_of(cwd).map_err(|why| vec![Effect::Warn(why)])?;
            return Ok(PostTo::Branch {
                repo,
                branch,
                target: target.clone(),
                shown: lines("of this diff")?,
            });
        }
        (Venue::Pr(_) | Venue::Nowhere, _) => {
            return Err(vec![Effect::Say(
                "A patch file's comments can't be posted: it has no PR".into(),
            )]);
        }
    };
    match standing {
        Standing::Current => {}
        Standing::Checking => {
            return Err(vec![Effect::Say(format!(
                "Not posted yet: still checking that this is {}'s current diff; posting works once that's done",
                pr.item
            ))]);
        }
        Standing::Unsure => {
            return Err(vec![Effect::Warn(format!(
                "Not posted: this may not be {}'s current diff; r reloads it, then post again",
                pr.item
            ))]);
        }
    }
    lines("of the PR's diff")?;
    Ok(PostTo::Pr {
        item: pr.item.clone(),
        anchor: anchor(target, &pr.head),
    })
}

/// The GitHub repo and branch of the worktree holding `cwd`, whose open
/// PR a local diff's comments post to; why there's none otherwise.
fn branch_of(cwd: &Path) -> Result<(RepoId, String), String> {
    let loc = crate::git::RepoLoc::find(cwd)
        .map_err(|err| format!("Not posted: couldn't read the repo ({err:#})"))?
        .ok_or("Not posted: this folder isn't in a git repo")?;
    let repo = loc
        .repo
        .ok_or("Not posted: this repo has no remote on GitHub, so it has no PR to post to")?;
    let branch = loc.branch.ok_or(
        "Not posted: HEAD is detached, so there's no branch whose PR to post to; \
         check out the PR's branch",
    )?;
    Ok((repo, branch))
}

/// The effects that post comment `id` of `review`, the review of the diff
/// `loaded`, unless [`destination`] says why not.
pub fn start(loaded: Option<&Loaded>, venue: Venue, review: &Review, id: CommentId) -> Vec<Effect> {
    let Some(comment) = review.get(id) else {
        return Vec::new();
    };
    let to = match destination(loaded, venue, &comment.target, comment.posted()) {
        Ok(to) => to,
        Err(refusal) => return refusal,
    };
    vec![
        Effect::Fetch(Job::Diff(DiffJob::Post {
            key: review.key.clone(),
            id,
            to,
            body: comment.body.clone(),
        })),
        Effect::Say(format!("Posting the comment on {}…", comment.place())),
    ]
}

/// Posts `body` where `to` says and returns its URL, or why it didn't:
/// GitHub's error, or a refusal. From a local diff, the branch's open PR
/// is looked up first, and a line comment's lines are checked in that
/// PR's diff, paired with its head by a head read after it that agrees.
pub fn send(forge: &dyn Forge, to: &PostTo, body: &str) -> Result<String, String> {
    let said = |err: crate::forge::ForgeError| err.to_string();
    let (repo, branch, target, lines) = match to {
        PostTo::Pr { item, anchor } => return forge.post_comment(item, anchor, body).map_err(said),
        PostTo::Branch {
            repo,
            branch,
            target,
            shown,
        } => (repo, branch, target, shown),
    };
    let Some((item, head)) = forge.branch_pr(repo, branch).map_err(said)? else {
        return Err(format!("{branch} has no open PR in {repo}"));
    };
    if let Target::Line { file, start, end } = target {
        let diff = forge.diff(&item).map_err(said)?;
        if forge.head(&item).map_err(said)?.oid != head.oid {
            return Err(format!(
                "{item} got new commits while it was checked; post again"
            ));
        }
        let diff = patch::parse(&diff).map_err(|err| format!("reading {item}'s patch: {err:#}"))?;
        let there = diff.files.iter().find(|f| f.path() == file);
        if there.and_then(|f| shown(f, *start, *end)).as_ref() != Some(lines) {
            return Err(format!(
                "those lines aren't the same in {item} on GitHub; push first, \
                 or open its diff (hl diff {item}) to post there"
            ));
        }
    }
    forge
        .post_comment(&item, &anchor(target, &head.oid), body)
        .map_err(said)
}

/// Records the answer to posting comment `id` of the review `key` in that
/// review's file under `state`, and says how it went. A screen showing the
/// review takes the link in when it next saves. A posted comment's URL is
/// always said, even when the file can't record it: the viewer keeps it
/// for the run, so the comment isn't posted twice.
pub fn record(
    state: &Path,
    key: &str,
    id: CommentId,
    result: &Result<String, String>,
) -> Vec<Effect> {
    let review = Review::load(state, key);
    let on = review
        .as_ref()
        .ok()
        .and_then(|review| review.get(id))
        .map(|c| format!(" on {}", c.place()))
        .unwrap_or_default();
    let url = match result {
        Ok(url) => url,
        Err(err) => {
            return vec![Effect::Warn(format!(
                "Couldn't post the comment{on}: {err}"
            ))];
        }
    };
    let unrecorded = |err: anyhow::Error| {
        vec![Effect::Warn(format!(
            "Posted the comment{on}: {url}, but couldn't record it ({err:#}); \
             it won't be posted again while HemLock runs"
        ))]
    };
    let mut review = match review {
        Ok(review) => review,
        Err(err) => return unrecorded(err),
    };
    if review.get(id).is_some() {
        review.set_state(id, State::Posted(url.clone()));
        if let Err(err) = review.save(state) {
            return unrecorded(err);
        }
    }
    vec![Effect::Say(format!("Posted the comment{on}: {url}"))]
}

fn anchor(target: &Target, head: &str) -> Anchor {
    match target {
        Target::Line { file, start, end } => {
            let diff_side = |side| match side {
                Side::Old => DiffSide::Old,
                Side::New => DiffSide::New,
            };
            Anchor::Line {
                commit: head.to_owned(),
                path: file.clone(),
                start_side: diff_side(start.side),
                start: start.no,
                side: diff_side(end.side),
                end: end.no,
            }
        }
        Target::File { file } => Anchor::File {
            commit: head.to_owned(),
            path: file.clone(),
        },
        Target::Change => Anchor::Pr,
    }
}

#[cfg(test)]
mod local_tests;

#[cfg(test)]
mod tests {
    use super::super::layout::Mode;
    use super::super::pr::tests::{loaded, pr_patch};
    use super::super::screen::DiffScreen;
    use super::super::source::{Source, Spec};
    use super::super::theme::Theme;
    use super::super::{Done as DiffDone, answer, load};
    use super::*;
    use crate::forge::ItemRef;
    use crate::forge::fake::Fake;
    use crate::view::app::{Done, Screen};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    pub(super) const PATCH: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";

    fn pr_screen(state: &std::path::Path) -> DiffScreen {
        let forge = Fake {
            patch: Some(pr_patch(PATCH, "abc123")),
            ..Fake::default()
        };
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let loaded = loaded(&item, &forge, &state.join("cache"));
        let spec = Spec {
            source: Source::Pr(item),
            paths: Vec::new(),
        };
        let (mut screen, effects) = DiffScreen::new(
            spec,
            state.into(),
            state.into(),
            Mode::Split,
            Theme::default(),
        );
        let current = super::super::current(&effects, &loaded);
        screen.done(&answer(&effects, Ok(loaded)));
        screen.done(&current);
        screen
    }

    pub(super) fn press(screen: &mut DiffScreen, keys: &str) -> Vec<Effect> {
        keys.chars()
            .flat_map(|c| {
                let key = match c {
                    '\r' => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                    '\x1b' => KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                    '\x07' => KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
                    c => KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                };
                screen.key(key)
            })
            .collect()
    }

    /// The post among `effects`: where, what, and its review key and
    /// comment id.
    fn post_of(effects: &[Effect]) -> Option<(&Anchor, &str, (String, CommentId))> {
        effects.iter().find_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::Post {
                to: PostTo::Pr { anchor, .. },
                body,
                key,
                id,
            })) => Some((anchor, body.as_str(), (key.clone(), *id))),
            _ => None,
        })
    }

    /// The answer to the post `posted` as the viewer hands it on: recorded
    /// in its review's file, then given to `screen`.
    pub(super) fn answer_post(
        screen: &mut DiffScreen,
        state: &std::path::Path,
        (key, id): (String, CommentId),
        result: Result<String, String>,
    ) -> Vec<Effect> {
        let mut effects = record(state, &key, id, &result);
        effects.extend(screen.done(&Done::Diff(DiffDone::Posted { key, id, result })));
        effects
    }

    #[test]
    fn ctrl_g_saves_a_line_comment_and_posts_it_at_the_head_commit() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "jjcwhy?\x07y");
        let (anchor, body, posted) = post_of(&effects).expect("a post");
        assert_eq!(
            anchor,
            &Anchor::Line {
                commit: "abc123".into(),
                path: "app.rs".into(),
                start_side: DiffSide::New,
                start: 2,
                side: DiffSide::New,
                end: 2,
            }
        );
        assert_eq!(body, "why?");
        let key = "pr o/r#7 abc123";
        let id = Review::load(state.path(), key).unwrap().comments[0].id;
        assert_eq!(posted, (key.to_owned(), id));
        press(&mut screen, "\x1b");

        let url = "https://github.com/o/r/pull/7#discussion_r1".to_owned();
        let effects = answer_post(&mut screen, state.path(), posted.clone(), Ok(url.clone()));
        assert!(
            matches!(effects.last(), Some(Effect::Say(s)) if s.ends_with(&url)),
            "{effects:?}"
        );
        let saved = Review::load(state.path(), key).unwrap();
        assert_eq!(saved.get(id).unwrap().posted(), Some(url.as_str()));
        let again = press(&mut screen, "mp");
        assert!(
            matches!(again.as_slice(), [Effect::Say(s)] if s.starts_with("Already posted")),
            "{again:?}"
        );
    }

    #[test]
    fn notes_post_on_the_file_or_the_conversation_and_failures_warn() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "Fnote\x07y");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &Anchor::File {
                commit: "abc123".into(),
                path: "app.rs".into()
            }
        );
        let effects = press(&mut screen, "Mall good\x07y");
        let (anchor, _, posted) = post_of(&effects).unwrap();
        assert_eq!(anchor, &Anchor::Pr);
        let posted = posted.clone();
        let effects = answer_post(
            &mut screen,
            state.path(),
            posted,
            Err("GitHub said: no".into()),
        );
        assert!(
            matches!(effects.last(), Some(Effect::Warn(w)) if w.contains("GitHub said: no")),
            "{effects:?}"
        );
    }

    fn line(start_side: DiffSide, start: u32, side: DiffSide, end: u32) -> Anchor {
        Anchor::Line {
            commit: "abc123".into(),
            path: "app.rs".into(),
            start_side,
            start,
            side,
            end,
        }
    }

    #[test]
    fn a_selection_posts_on_the_side_its_lines_are_on() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        // Inline rows: the header, a, -b, +B, c.
        press(&mut screen, "i");
        let effects = press(&mut screen, "jVjcunchanged and removed\x07y");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &line(DiffSide::Old, 1, DiffSide::Old, 2)
        );

        let effects = press(&mut screen, "gjVjjjcacross the change\x07y");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &line(DiffSide::New, 1, DiffSide::New, 3)
        );
    }

    #[test]
    fn a_selection_from_a_removed_to_an_added_line_starts_on_the_left() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "ijjVjcboth sides\x07y");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &line(DiffSide::Old, 2, DiffSide::New, 2)
        );
    }

    #[test]
    fn an_ask_in_a_pr_diff_is_about_the_pr_and_its_head_branch() {
        let state = tempfile::tempdir().unwrap();
        let origin = pr_screen(state.path()).ask_origin();
        let pr = origin.pr.unwrap();
        assert_eq!(
            (pr.item.to_string(), pr.head),
            ("o/r#7".into(), "feature".into())
        );
    }

    #[test]
    fn a_patch_file_has_nowhere_to_post() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.diff");
        std::fs::write(&file, PATCH).unwrap();
        let spec = Spec {
            source: Source::Patch(file),
            paths: Vec::new(),
        };
        let loaded = load(&spec, dir.path()).unwrap();
        let (mut screen, effects) = DiffScreen::new(
            spec,
            dir.path().into(),
            dir.path().into(),
            Mode::Split,
            Theme::default(),
        );
        screen.done(&answer(&effects, Ok(loaded)));
        let effects = press(&mut screen, "jjcx\x07y");
        assert!(post_of(&effects).is_none());
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Say(s) if s.starts_with("A patch file's comments can't be posted"))),
            "{effects:?}"
        );
    }

    /// Overwrites every review file under `state` with what can't be read.
    fn corrupt_reviews(state: &std::path::Path) {
        let mut dirs = vec![state.to_owned()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "json") {
                    std::fs::write(&path, "{").unwrap();
                }
            }
        }
    }

    #[test]
    fn a_post_whose_review_file_cant_be_read_still_says_where_it_went() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "jjcwhy?\x07y");
        let (_, _, (key, id)) = post_of(&effects).expect("a post");
        corrupt_reviews(state.path());
        let url = "https://github.com/o/r/pull/7#discussion_r1";
        let effects = record(state.path(), &key, id, &Ok(url.to_owned()));
        assert!(
            matches!(effects.as_slice(), [Effect::Warn(w)]
                if w.starts_with(&format!("Posted the comment: {url}, but couldn't record it"))
                    && w.ends_with("it won't be posted again while HemLock runs")),
            "{effects:?}"
        );
        let failed = record(state.path(), &key, id, &Err("GitHub said: no".into()));
        assert!(
            matches!(failed.as_slice(), [Effect::Warn(w)] if w == "Couldn't post the comment: GitHub said: no"),
            "{failed:?}"
        );
    }
}

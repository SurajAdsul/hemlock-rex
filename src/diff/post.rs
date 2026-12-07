//! Posting a diff's saved comments to the forge: a line or selection as
//! a review comment at the head commit, a file note as a file comment,
//! and a whole-change note on the conversation. A PR's diff posts to that
//! PR; a local diff posts to the open PR of its branch, as leaf does. A
//! line comment goes only while the diff shows the code it was written on
//! at its lines, and from a local diff only once those lines are the same
//! in that PR's diff at its head, so it never lands on other code. The
//! viewer posts each comment at most once at a time and records the answer
//! in its review's file, so it's kept whether or not the screen that
//! posted it is open.

use super::ask::{agrees, anchored, between, shown, stands};
use super::blobs::Contents;
use super::comments::{self, CommentId, Quoted, Review, Side, State, Target};
use super::layout::Placed;
use super::patch;
use super::screen::Standing;
use super::{Job as DiffJob, Loaded};
use crate::forge::{Anchor, DiffSide, Forge, HeadRef, ItemRef, OpenPr, RepoId};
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
    /// A patch file, a commit or a range: nowhere, for this reason.
    Nowhere(&'static str),
}

/// Where a comment posts, as the viewer's post job takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostTo {
    /// A PR, at the head commit its current diff ends at.
    Pr { item: ItemRef, anchor: Anchor },
    /// A local diff's branch's open PR, as the question before posting
    /// named it after `lookup`, at the head it had then. A line comment
    /// goes only if that PR's diff at that head agrees with `shown`, its
    /// lines as the local diff shows them ([`agrees`]); a file note only
    /// if its file is in that diff.
    Branch {
        lookup: Box<Lookup>,
        pr: OpenPr,
        target: Target,
        shown: Vec<Quoted>,
    },
}

impl PostTo {
    /// The PR, as the viewer names it while the post is out.
    pub fn label(&self) -> String {
        match self {
            PostTo::Pr { item, .. } => item.to_string(),
            PostTo::Branch { pr, .. } => pr.item.to_string(),
        }
    }
}

/// Where a comment goes, as known before the question: a PR's diff knows
/// its PR; a local diff's branch's PR is looked up first, so the question
/// can name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    Ready(PostTo),
    Find {
        lookup: Lookup,
        target: Target,
        shown: Vec<Quoted>,
    },
}

/// The open PR a local diff's comments post to: the one in `repo` from
/// `head`, the branch's upstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub repo: RepoId,
    pub head: HeadRef,
}

impl std::fmt::Display for Lookup {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the open PR of {} in {}", self.head, self.repo)
    }
}

/// The diff of `file` in `loaded`, and its full contents (none while they
/// load).
fn file_in<'a>(loaded: &'a Loaded, file: &str) -> Option<(&'a patch::FileDiff, &'a Contents)> {
    static NONE: Contents = Contents {
        old: None,
        new: None,
    };
    let files = &loaded.patch.diff.files;
    let index = files.iter().position(|f| f.path() == file)?;
    let contents = loaded.contents.as_ref().and_then(|c| c.get(index));
    Some((&files[index], contents.unwrap_or(&NONE)))
}

/// What the question before posting adds about where a line comment on
/// `target` lands in the diff `loaded`, when that isn't just its lines:
/// the lines GitHub anchors it on, and, over more than one hunk, that
/// GitHub shows only the last one's lines under it.
pub fn posts_on(loaded: &Loaded, target: &Target) -> Option<String> {
    let Target::Line { file, start, end } = target else {
        return None;
    };
    let at = anchored(file_in(loaded, file)?.0, *start, *end)?;
    let on = comments::place(file, at.start, at.end);
    match at.last_hunk {
        Some(from) => Some(format!(
            "posts on {on}\nGitHub shows only the last hunk's lines, {}, under it",
            comments::place(file, from, at.end)
        )),
        None if (at.start, at.end) != (*start, *end) => Some(format!("posts on {on}")),
        None => None,
    }
}

/// Where a comment on `target`, written on `written` (its lines as the
/// diff showed them then), posts from the diff `loaded`, or the effects
/// that say why it can't now. A PR diff that isn't known to be GitHub's
/// current one would put it on the wrong lines. GitHub refuses a line
/// outside the PR's hunks (422, "pull_request_review_thread.line could not
/// be resolved", hemlock-sandbox#41, 2026-12-07), so a range posts between
/// its first and last lines in a hunk ([`anchored`]); over two hunks
/// GitHub takes it, showing only the last one's lines under it. A comment
/// whose code has moved since it was written would land on other code. A
/// local diff needs its branch and the repo on GitHub; whether that branch
/// has an open PR, and the lines are the same there, is known only once
/// the post asks GitHub.
pub fn destination(
    loaded: Option<&Loaded>,
    venue: Venue,
    target: &Target,
    written: Option<&[Quoted]>,
    posted: Option<&str>,
) -> Result<Destination, Vec<Effect>> {
    let Some(loaded) = loaded else {
        return Err(vec![Effect::Say("Still loading".into())]);
    };
    if let Some(url) = posted {
        return Err(vec![Effect::Say(format!("Already posted: {url}"))]);
    }
    let local = matches!(venue, Venue::Local(_));
    // The target with its ends where GitHub takes them, and its lines.
    let lines = |hunks: &str| -> Result<(Target, Vec<Quoted>), Vec<Effect>> {
        let Target::Line { file, start, end } = target else {
            return Ok((target.clone(), Vec::new()));
        };
        let warn = |why: String| vec![Effect::Warn(format!("Not posted: {why}"))];
        let outside = || {
            warn(format!(
                "none of {}'s lines is in a hunk {hunks}, and GitHub takes comments \
                 only on lines in the hunks; m lists it, a sends it to the agent",
                target.place()
            ))
        };
        let (diff, contents) = file_in(loaded, file).ok_or_else(outside)?;
        let at = anchored(diff, *start, *end).ok_or_else(outside)?;
        // The full files come after a PR's patch; until then the lines
        // between its hunks can't be checked. A side that never loads (too
        // large, or its fetch failed) leaves them unchecked: the comment
        // posts on what its hunk lines say.
        let loading = loaded.contents.is_none()
            && between(diff, contents, *start, *end)
                .is_some_and(|seen| seen.iter().any(|line| line.text.is_none()));
        match written {
            Some(_) if loading => {
                return Err(vec![Effect::Say(format!(
                    "Not posted yet: the lines between the hunks of {} are still loading; \
                     post again once they're in",
                    target.place()
                ))]);
            }
            Some(written) if stands(diff, contents, *start, *end, written) != Placed::On => {
                return Err(warn(format!(
                    "the code under the comment on {} changed since it was written; \
                     m lists it, a sends it to the agent",
                    target.place()
                )));
            }
            None if local => {
                return Err(warn(format!(
                    "HemLock didn't keep the code the comment on {} was written on \
                     (an older HemLock saved it, or its lines were outside the diff and \
                     not loaded), so it can't tell that code is unchanged; y copies it",
                    target.place()
                )));
            }
            _ => {}
        }
        let posted = Target::Line {
            file: file.clone(),
            start: at.start,
            end: at.end,
        };
        let lines = match local {
            true => shown(diff, contents, at.start, at.end),
            false => Vec::new(),
        };
        Ok((posted, lines))
    };
    let (standing, pr) = match (venue, &loaded.patch.pr) {
        (Venue::Pr(standing), Some(pr)) => (standing, pr),
        (Venue::Local(cwd), _) => {
            let lookup = branch_of(cwd).map_err(|why| vec![Effect::Warn(why)])?;
            let (target, shown) = lines("of this diff")?;
            return Ok(Destination::Find {
                lookup,
                target,
                shown,
            });
        }
        (Venue::Nowhere(why), _) => return Err(vec![Effect::Say(why.into())]),
        (Venue::Pr(_), None) => {
            return Err(vec![Effect::Say("This diff has no PR to post to".into())]);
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
    let (target, _) = lines("of the PR's diff")?;
    Ok(Destination::Ready(PostTo::Pr {
        item: pr.item.clone(),
        anchor: anchor(&target, &pr.head),
    }))
}

/// The open PR a local diff of the worktree holding `cwd` posts to: the
/// one from the branch its branch goes to on GitHub (where git pushes it,
/// else what it tracks), in the repo PRs belong to, which a PR from a fork
/// names as its base. Why there's none otherwise: a branch that only
/// tracks that repo's default branch, as one started from `origin/main`
/// and not pushed does, would find someone else's PR from it.
fn branch_of(cwd: &Path) -> Result<Lookup, String> {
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
    let pushed = crate::git::pushed_to(cwd, &branch)
        .map_err(|err| format!("Not posted: couldn't read {branch}'s upstream ({err:#})"))?
        .ok_or_else(|| {
            format!(
                "Not posted: {branch} has no upstream branch on GitHub, so HemLock can't tell \
                 which PR is its; git push -u sets one"
            )
        })?;
    if pushed.default && pushed.repo == repo {
        return Err(format!(
            "Not posted: {branch} tracks {}, the default branch of {repo}, so it has no PR \
             of its own to post to; push it to a branch of its own first \
             (git push -u origin {branch})",
            pushed.branch
        ));
    }
    if !pushed.own {
        return Err(format!(
            "Not posted: {branch} only tracks {theirs}, a branch of another name, so that \
             branch's PR isn't {branch}'s; if {theirs} is this work's branch, give {branch} \
             its name (git branch -m {theirs}), else push {branch} to a branch of its own \
             first (git push -u origin {branch})",
            theirs = pushed.branch
        ));
    }
    Ok(Lookup {
        repo,
        head: HeadRef {
            owner: pushed.repo.owner().to_owned(),
            branch: pushed.branch,
        },
    })
}

/// The effects that post comment `id` of `review`, the review of the diff
/// `loaded`, unless [`destination`] says why not. From a local diff it
/// posts to `found`, the PR the question named, found by that lookup.
pub fn start(
    loaded: Option<&Loaded>,
    venue: Venue,
    review: &Review,
    id: CommentId,
    found: Option<&(Lookup, OpenPr)>,
) -> Vec<Effect> {
    let Some(comment) = review.get(id) else {
        return vec![Effect::Warn(
            "Not posted: that comment is gone (deleted, or the diff moved on)".into(),
        )];
    };
    let written = comment.lines.as_deref();
    let to = match destination(loaded, venue, &comment.target, written, comment.posted()) {
        Ok(Destination::Ready(to)) => to,
        Ok(Destination::Find {
            lookup,
            target,
            shown,
        }) => match found {
            Some((asked, pr)) if *asked == lookup => PostTo::Branch {
                lookup: Box::new(lookup),
                pr: pr.clone(),
                target,
                shown,
            },
            _ => {
                return vec![Effect::Warn(
                    "Not posted: the branch's upstream changed since the question; post again"
                        .into(),
                )];
            }
        },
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

/// Looks up the open PR `lookup` names, for the question before posting.
pub fn find(forge: &dyn Forge, lookup: &Lookup) -> Result<Option<OpenPr>, String> {
    forge
        .branch_pr(&lookup.repo, &lookup.head)
        .map_err(|err| err.to_string())
}

/// Posts `body` where `to` says and returns its URL, or why it didn't:
/// GitHub's error, or a refusal. From a local diff, a line comment's
/// lines, or a file note's file, are checked in the PR's diff, paired with
/// the head the question named by a head read after it that agrees. That
/// head is the branch's open PR looked up again over REST, so a post
/// costs no GraphQL points.
pub fn send(forge: &dyn Forge, to: &PostTo, body: &str) -> Result<String, String> {
    let said = |err: crate::forge::ForgeError| err.to_string();
    let (lookup, pr, target, lines) = match to {
        PostTo::Pr { item, anchor } => return forge.post_comment(item, anchor, body).map_err(said),
        PostTo::Branch {
            lookup,
            pr,
            target,
            shown,
        } => (lookup, pr, target, shown),
    };
    let item = &pr.item;
    if let Target::Line { file, .. } | Target::File { file } = target {
        let diff = forge.diff(item).map_err(said)?;
        match forge.branch_pr(&lookup.repo, &lookup.head).map_err(said)? {
            Some(now) if now.item == *item && now.head.oid == pr.head.oid => {}
            Some(now) if now.item == *item => {
                return Err(format!(
                    "{item} got new commits since HemLock found it; post again"
                ));
            }
            _ => {
                return Err(format!(
                    "{item} is no longer the open PR of {}; post again",
                    lookup.head
                ));
            }
        }
        let diff = patch::parse(&diff).map_err(|err| format!("reading {item}'s patch: {err:#}"))?;
        let there = diff.files.iter().find(|f| f.path() == file);
        let push_first = format!("push first, or open its diff (hl diff {item}) to post there");
        match target {
            Target::Line { start, end, .. }
                if !there.is_some_and(|f| agrees(f, *start, *end, lines)) =>
            {
                return Err(format!(
                    "those lines aren't the same in {item} on GitHub; {push_first}"
                ));
            }
            Target::File { .. } if there.is_none() => {
                return Err(format!(
                    "{file} isn't in {item}'s diff on GitHub; {push_first}"
                ));
            }
            _ => {}
        }
    }
    forge
        .post_comment(item, &anchor(target, &pr.head.oid), body)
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
        pr_screen_of(state, PATCH, Mode::Split)
    }

    /// o/r#7 showing `patch` at head abc123, laid out in `mode`.
    fn pr_screen_of(state: &std::path::Path, patch: &str, mode: Mode) -> DiffScreen {
        let forge = Fake {
            patch: Some(pr_patch(patch, "abc123")),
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
        let (mut screen, effects) =
            DiffScreen::new(spec, state.into(), state.into(), mode, Theme::default());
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

    /// hemlock-sandbox#40's hunk: an added line above a later removed one.
    const ADDED_ABOVE_REMOVED: &str = "diff --git a/src/app.rs b/src/app.rs\n\
        index 3dd28f1..1111111 100644\n--- a/src/app.rs\n+++ b/src/app.rs\n\
        @@ -1,11 +1,11 @@\n\
        -pub fn greet(name: &str) -> String {\n+pub fn greet(name: &str) -> String { // hi\n\
        \x20   format!(\"Hey, {name}!\")\n }\n \n pub fn add(a: i32, b: i32) -> i32 {\n\
        \x20   a + b\n }\n \n\
        -pub fn shout(text: &str) -> String {\n+pub fn shout(text: &str) -> String { // loud\n\
        \x20   text.to_uppercase()\n-}\n+} // shout\n";

    /// GitHub took this anchor live: hemlock-sandbox#40, discussion
    /// r4818582093 (2026-12-07), start_side RIGHT line 9 to side LEFT line 11.
    #[test]
    fn a_selection_from_an_added_line_down_to_a_later_removed_one_posts_right_to_left() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen_of(state.path(), ADDED_ABOVE_REMOVED, Mode::Inline);
        let effects = press(&mut screen, "jjjjjjjjjjjVjjcboth\x07y");
        let (anchor, ..) = post_of(&effects).expect("a post");
        assert_eq!(
            anchor,
            &Anchor::Line {
                commit: "abc123".into(),
                path: "src/app.rs".into(),
                start_side: DiffSide::New,
                start: 9,
                side: DiffSide::Old,
                end: 11,
            }
        );
    }

    #[test]
    fn posting_a_comment_thats_gone_says_so() {
        let gone = Review::default().add(Target::Change, None, "x".into(), jiff::Timestamp::now());
        let effects = start(
            None,
            Venue::Nowhere("no PR"),
            &Review::default(),
            gone,
            None,
        );
        assert!(
            matches!(&effects[..], [Effect::Warn(w)] if w == "Not posted: that comment is gone (deleted, or the diff moved on)"),
            "{effects:?}"
        );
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
    fn a_selection_over_two_hunks_of_a_pr_posts_from_its_first_line_to_its_last() {
        let state = tempfile::tempdir().unwrap();
        let two = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
            --- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n\
            @@ -10,3 +10,3 @@\n j\n-k\n+K\n l\n";
        let mut screen = pr_screen_of(state.path(), two, Mode::Split);
        // Split rows: the header, a, b|B, c, the fold, j, k|K, l.
        let effects = press(&mut screen, "jVjjjjjjcboth\x07y");
        let (anchor, ..) = post_of(&effects).expect("a post");
        assert_eq!(anchor, &line(DiffSide::New, 1, DiffSide::New, 12));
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

    /// app.rs with two hunks and lines 6 to 8 between them.
    const TWO_HUNKS: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n\
        @@ -3,3 +3,3 @@\n three\n-four\n+FOUR\n five\n\
        @@ -9,2 +9,3 @@\n nine\n+inserted\n ten\n";

    #[test]
    fn a_comment_written_before_the_lines_between_its_hunks_loaded_posts_on_its_hunk_lines() {
        let state = tempfile::tempdir().unwrap();
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let forge = Fake {
            patch: Some(pr_patch(TWO_HUNKS, "abc123")),
            blobs_fail: true,
            ..Fake::default()
        };
        let mut loaded = loaded(&item, &forge, &state.path().join("cache"));
        let (start, end) = (
            comments::LineNo {
                side: Side::New,
                no: 4,
            },
            comments::LineNo {
                side: Side::New,
                no: 10,
            },
        );
        let target = Target::Line {
            file: "app.rs".into(),
            start,
            end,
        };
        let file = &loaded.patch.diff.files[0];
        let written = super::super::ask::kept(file, &Contents::default(), start, end).unwrap();
        assert_eq!(written.len(), 4, "the hunks' lines: {written:?}");
        let to = |loaded: &Loaded| {
            destination(
                Some(loaded),
                Venue::Pr(Standing::Current),
                &target,
                Some(&written),
                None,
            )
        };
        assert!(
            loaded.contents.is_some(),
            "the blobs failed: the lines between never load"
        );
        assert!(
            matches!(to(&loaded), Ok(Destination::Ready(PostTo::Pr { .. }))),
            "{:?}",
            to(&loaded).err()
        );
        let new = "one two three FOUR five six seven eight nine inserted ten";
        loaded.contents = Some(vec![Contents {
            old: None,
            new: Some(new.split(' ').map(str::to_owned).collect()),
        }]);
        assert!(
            matches!(to(&loaded), Ok(Destination::Ready(PostTo::Pr { .. }))),
            "loaded now, the lines it didn't keep can't tell: {:?}",
            to(&loaded).err()
        );
        loaded.contents = None;
        match to(&loaded) {
            Err(said) => assert!(
                matches!(said.as_slice(), [Effect::Say(s)] if s == "Not posted yet: the lines \
                    between the hunks of app.rs:4-10 are still loading; post again once \
                    they're in"),
                "{said:?}"
            ),
            Ok(to) => panic!("posted while loading: {to:?}"),
        }
    }

    /// Posts `target` with `written` kept, on a PR whose diff is now `now`
    /// and whose full files failed to load.
    fn post_with_failed_blobs(
        now: &str,
        target: &Target,
        written: &[super::super::comments::Quoted],
    ) -> Result<Destination, Vec<Effect>> {
        let state = tempfile::tempdir().unwrap();
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let forge = Fake {
            patch: Some(pr_patch(now, "def456")),
            blobs_fail: true,
            ..Fake::default()
        };
        let loaded = loaded(&item, &forge, &state.path().join("cache"));
        destination(
            Some(&loaded),
            Venue::Pr(Standing::Current),
            target,
            Some(written),
            None,
        )
    }

    #[test]
    fn a_comment_whose_change_was_undone_isnt_posted_when_the_files_failed_to_load() {
        let (start, end) = (
            comments::LineNo {
                side: Side::New,
                no: 4,
            },
            comments::LineNo {
                side: Side::New,
                no: 10,
            },
        );
        let target = Target::Line {
            file: "app.rs".into(),
            start,
            end,
        };
        let then = crate::diff::patch::parse(TWO_HUNKS).unwrap();
        let new = "one two three FOUR five six seven eight nine inserted ten";
        let full = Contents {
            old: None,
            new: Some(new.split(' ').map(str::to_owned).collect()),
        };
        let written = super::super::ask::kept(&then.files[0], &full, start, end).unwrap();
        // New commits undo FOUR; the insertion after nine stays.
        let now = "diff --git a/app.rs b/app.rs\nindex 1111111..3333333 100644\n\
            --- a/app.rs\n+++ b/app.rs\n\
            @@ -6,5 +6,6 @@\n six\n seven\n eight\n nine\n+inserted\n ten\n";
        if let Ok(to) = post_with_failed_blobs(now, &target, &written) {
            panic!("posted though FOUR is gone: {to:?}");
        }
    }

    #[test]
    fn a_one_hunk_comment_whose_change_was_undone_isnt_posted_when_the_files_failed_to_load() {
        let (start, end) = (
            comments::LineNo {
                side: Side::New,
                no: 3,
            },
            comments::LineNo {
                side: Side::New,
                no: 5,
            },
        );
        let target = Target::Line {
            file: "app.rs".into(),
            start,
            end,
        };
        let then = crate::diff::patch::parse(TWO_HUNKS).unwrap();
        let written =
            super::super::ask::kept(&then.files[0], &Contents::default(), start, end).unwrap();
        // FOUR undone; a new change at line 8 makes a hunk from line 5.
        let now = "diff --git a/app.rs b/app.rs\nindex 1111111..3333333 100644\n\
            --- a/app.rs\n+++ b/app.rs\n\
            @@ -5,7 +5,7 @@\n five\n six\n seven\n-eight\n+EIGHT\n nine\n ten\n eleven\n";
        if let Ok(to) = post_with_failed_blobs(now, &target, &written) {
            panic!("posted though FOUR is gone: {to:?}");
        }
    }
}

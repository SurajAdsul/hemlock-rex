//! Posting a PR diff's saved comments to the forge: a line or selection
//! as a review comment at the head commit, a file note as a file comment,
//! and a whole-change note on the conversation.

use super::comments::{Review, Side, Target};
use super::{Job as DiffJob, Loaded};
use crate::forge::{Anchor, DiffSide};
use crate::view::app::{Effect, Job};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// The comments on their way to the forge, by the ticket their answer
/// carries: a second key press doesn't post one twice, and only the screen
/// that posted a comment records its answer.
#[derive(Debug, Default)]
pub struct Posts {
    /// The review key and comment id of each.
    in_flight: HashMap<u64, (String, u64)>,
}

/// A ticket no other post in this process has.
fn ticket() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Posts {
    pub fn start(&mut self, loaded: Option<&Loaded>, review: &Review, id: u64) -> Vec<Effect> {
        let Some(loaded) = loaded else {
            return vec![Effect::Say("Still loading".into())];
        };
        let Some(pr) = &loaded.patch.pr else {
            return vec![Effect::Say(
                "Only a PR's comments can be posted; open one with hl diff owner/repo#n".into(),
            )];
        };
        let Some(comment) = review.get(id) else {
            return Vec::new();
        };
        if let Some(url) = &comment.posted {
            return vec![Effect::Say(format!("Already posted: {url}"))];
        }
        let posting = (review.key.clone(), id);
        if self.in_flight.values().any(|post| *post == posting) {
            return vec![Effect::Say(format!(
                "Posting the comment on {}…",
                comment.place()
            ))];
        }
        let ticket = ticket();
        self.in_flight.insert(ticket, posting);
        vec![
            Effect::Fetch(Job::Diff(DiffJob::Post {
                ticket,
                item: pr.item.clone(),
                anchor: anchor(&comment.target, &pr.head),
                body: comment.body.clone(),
            })),
            Effect::Say(format!("Posting the comment on {}…", comment.place())),
        ]
    }

    /// The review key and comment id of the post `ticket`, which this
    /// screen started; `None` for another screen's post.
    pub fn take(&mut self, ticket: u64) -> Option<(String, u64)> {
        self.in_flight.remove(&ticket)
    }

    /// Records the answer to posting comment `id` in `review`.
    pub fn finish(review: &mut Review, id: u64, result: &Result<String, String>) -> Option<Effect> {
        let place = review.get(id)?.place();
        Some(match result {
            Ok(url) => {
                if let Some(comment) = review.comments.iter_mut().find(|c| c.id == id) {
                    comment.posted = Some(url.clone());
                }
                Effect::Say(format!("Posted the comment on {place}: {url}"))
            }
            Err(err) => Effect::Warn(format!("Couldn't post the comment on {place}: {err}")),
        })
    }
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

    const PATCH: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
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
        screen.done(&answer(&effects, Ok(loaded)));
        screen
    }

    fn press(screen: &mut DiffScreen, keys: &str) -> Vec<Effect> {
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

    /// The post among `effects`: where, what, and its ticket.
    fn post_of(effects: &[Effect]) -> Option<(&Anchor, &str, u64)> {
        effects.iter().find_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::Post {
                anchor,
                body,
                ticket,
                ..
            })) => Some((anchor, body.as_str(), *ticket)),
            _ => None,
        })
    }

    #[test]
    fn ctrl_g_saves_a_line_comment_and_posts_it_at_the_head_commit() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "jjcwhy?\x07");
        let (anchor, body, ticket) = post_of(&effects).expect("a post");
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

        assert!(
            post_of(&press(&mut screen, "mp")).is_none(),
            "already on its way"
        );
        press(&mut screen, "\x1b");

        let url = "https://github.com/o/r/pull/7#discussion_r1".to_owned();
        let effects = screen.done(&Done::Diff(DiffDone::Posted {
            ticket,
            result: Ok(url.clone()),
        }));
        assert!(
            matches!(effects.last(), Some(Effect::Say(s)) if s.ends_with(&url)),
            "{effects:?}"
        );
        let saved = Review::load(state.path(), key).unwrap();
        assert_eq!(saved.get(id).unwrap().posted.as_deref(), Some(url.as_str()));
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
        let effects = press(&mut screen, "Fnote\x07");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &Anchor::File {
                commit: "abc123".into(),
                path: "app.rs".into()
            }
        );
        let effects = press(&mut screen, "Mall good\x07");
        let (anchor, _, ticket) = post_of(&effects).unwrap();
        assert_eq!(anchor, &Anchor::Pr);
        let effects = screen.done(&Done::Diff(DiffDone::Posted {
            ticket,
            result: Err("GitHub said: no".into()),
        }));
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
        let effects = press(&mut screen, "jVjcunchanged and removed\x07");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &line(DiffSide::Old, 1, DiffSide::Old, 2)
        );

        let effects = press(&mut screen, "gjVjjjcacross the change\x07");
        assert_eq!(
            post_of(&effects).unwrap().0,
            &line(DiffSide::New, 1, DiffSide::New, 3)
        );
    }

    #[test]
    fn a_selection_from_a_removed_to_an_added_line_starts_on_the_left() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "ijjVjcboth sides\x07");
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
    fn a_local_diff_has_nowhere_to_post() {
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
        let effects = press(&mut screen, "jjcx\x07");
        assert!(post_of(&effects).is_none());
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Say(s) if s.starts_with("Only a PR's comments"))),
            "{effects:?}"
        );
    }
}

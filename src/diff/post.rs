//! Posting a PR diff's saved comments to the forge: a line or selection
//! as a review comment at the head commit, a file note as a file comment,
//! and a whole-change note on the conversation.

use super::comments::{Review, Side, Target};
use super::{Job as DiffJob, Loaded};
use crate::forge::{Anchor, DiffSide};
use crate::view::app::{Effect, Job};
use std::collections::HashSet;

/// The comments on their way to the forge, so a second key press doesn't
/// post one twice.
#[derive(Debug, Default)]
pub struct Posts {
    in_flight: HashSet<u64>,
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
        if let Target::Line {
            start_side: Some(_),
            ..
        } = comment.target
        {
            return vec![Effect::Say(
                "Can't post a comment from a removed line to an added one; \
                 comment on each side's lines (i shows them apart)"
                    .into(),
            )];
        }
        if !self.in_flight.insert(id) {
            return vec![Effect::Say(format!(
                "Posting the comment on {}…",
                comment.place()
            ))];
        }
        vec![
            Effect::Fetch(Job::Diff(DiffJob::Post {
                item: pr.item.clone(),
                key: review.key.clone(),
                id,
                anchor: anchor(&comment.target, &pr.head),
                body: comment.body.clone(),
            })),
            Effect::Say(format!("Posting the comment on {}…", comment.place())),
        ]
    }

    /// Records a post's answer; `None` when it's for another review.
    pub fn finish(
        &mut self,
        review: &mut Review,
        key: &str,
        id: u64,
        result: &Result<String, String>,
    ) -> Option<Effect> {
        if key != review.key {
            return None;
        }
        self.in_flight.remove(&id);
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
        Target::Line {
            file,
            side,
            start,
            end,
            ..
        } => Anchor::Line {
            commit: head.to_owned(),
            path: file.clone(),
            side: match side {
                Side::Old => DiffSide::Old,
                Side::New => DiffSide::New,
            },
            start: *start,
            end: *end,
        },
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
    use super::super::screen::DiffScreen;
    use super::super::source::{Source, Spec};
    use super::super::theme::Theme;
    use super::super::{Done as DiffDone, load};
    use super::*;
    use crate::forge::fake::Fake;
    use crate::forge::{ItemRef, PrPatch};
    use crate::view::app::{Done, Screen};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::Arc;

    const PATCH: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";

    fn pr_screen(state: &std::path::Path) -> DiffScreen {
        let forge = Fake {
            patch: Some(PrPatch {
                diff: PATCH.into(),
                head: "abc123".into(),
                branch: "feature".into(),
            }),
            ..Fake::default()
        };
        let spec = Spec {
            source: Source::Pr(ItemRef {
                repo: "o/r".parse().unwrap(),
                number: 7,
            }),
            paths: Vec::new(),
        };
        let loaded = load(&spec, state, &forge).unwrap();
        let (mut screen, _) = DiffScreen::new(
            spec,
            state.into(),
            state.into(),
            Mode::Split,
            Theme::default(),
        );
        screen.done(&Done::Diff(DiffDone::Loaded {
            generation: 1,
            result: Ok(Arc::new(loaded)),
        }));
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

    fn post_of(effects: &[Effect]) -> Option<(&Anchor, &str, u64, &str)> {
        effects.iter().find_map(|e| match e {
            Effect::Fetch(Job::Diff(DiffJob::Post {
                anchor,
                body,
                id,
                key,
                ..
            })) => Some((anchor, body.as_str(), *id, key.as_str())),
            _ => None,
        })
    }

    #[test]
    fn ctrl_g_saves_a_line_comment_and_posts_it_at_the_head_commit() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "jjcwhy?\x07");
        let (anchor, body, id, key) = post_of(&effects).expect("a post");
        assert_eq!(
            anchor,
            &Anchor::Line {
                commit: "abc123".into(),
                path: "app.rs".into(),
                side: DiffSide::New,
                start: 2,
                end: 2,
            }
        );
        assert_eq!((body, key), ("why?", "pr o/r#7 abc123"));
        let key = key.to_owned();

        assert!(
            post_of(&press(&mut screen, "mp")).is_none(),
            "already on its way"
        );
        press(&mut screen, "\x1b");

        let url = "https://github.com/o/r/pull/7#discussion_r1".to_owned();
        let effects = screen.done(&Done::Diff(DiffDone::Posted {
            key: key.clone(),
            id,
            result: Ok(url.clone()),
        }));
        assert!(
            matches!(effects.last(), Some(Effect::Say(s)) if s.ends_with(&url)),
            "{effects:?}"
        );
        let saved = Review::load(state.path(), &key).unwrap();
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
        let (anchor, _, id, key) = post_of(&effects).unwrap();
        assert_eq!(anchor, &Anchor::Pr);
        let key = key.to_owned();
        let effects = screen.done(&Done::Diff(DiffDone::Posted {
            key,
            id,
            result: Err("GitHub said: no".into()),
        }));
        assert!(
            matches!(effects.last(), Some(Effect::Warn(w)) if w.contains("GitHub said: no")),
            "{effects:?}"
        );
    }

    fn line(side: DiffSide, start: u32, end: u32) -> Anchor {
        Anchor::Line {
            commit: "abc123".into(),
            path: "app.rs".into(),
            side,
            start,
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
        assert_eq!(post_of(&effects).unwrap().0, &line(DiffSide::Old, 1, 2));

        let effects = press(&mut screen, "gjVjjjcacross the change\x07");
        assert_eq!(post_of(&effects).unwrap().0, &line(DiffSide::New, 1, 3));
    }

    #[test]
    fn a_selection_from_a_removed_to_an_added_line_is_saved_but_not_posted() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = pr_screen(state.path());
        let effects = press(&mut screen, "ijjVjcboth sides\x07");
        assert!(post_of(&effects).is_none(), "{effects:?}");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Say(s) if s.starts_with("Can't post"))),
            "{effects:?}"
        );
        let saved = Review::load(state.path(), "pr o/r#7 abc123").unwrap();
        assert_eq!(saved.comments[0].body, "both sides");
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
        let loaded = load(&spec, dir.path(), &Fake::default()).unwrap();
        let (mut screen, _) = DiffScreen::new(
            spec,
            dir.path().into(),
            dir.path().into(),
            Mode::Split,
            Theme::default(),
        );
        screen.done(&Done::Diff(DiffDone::Loaded {
            generation: 1,
            result: Ok(Arc::new(loaded)),
        }));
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

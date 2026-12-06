//! A PR's diff, loaded in stages so it paints from the patch alone: the
//! patch, from the cache when it's kept, then every file's full contents,
//! kept blobs from disk and the rest from GitHub. A patch from the cache
//! is checked against the PR's head once it's shown, and replaced when the
//! PR has moved on.

use super::Loaded;
use super::blobs;
use super::cache::Cache;
use super::source;
use crate::forge::{Forge, ItemRef, PrPatch};
use anyhow::{Result, anyhow};
use std::path::Path;

/// Blobs a prefetch keeps at most: one GraphQL call's worth.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the PR page and list read-ahead will call prefetch"
    )
)]
const PREFETCH_BLOBS: usize = 50;

/// Where a PR diff's first paint may come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reuse {
    /// The kept patch, if it ends at this head commit (any head for
    /// `None`), checked against GitHub once it's shown.
    Cached(Option<String>),
    /// GitHub's patch, fetched now: `r` asks for this, so a reload always
    /// pairs the patch with the head again.
    Fresh,
}

/// Loads `item`'s diff, handing each stage to `send`, which says whether
/// the viewer still listens: the patch without contents, then with them.
/// When the patch came from the cache and the PR's head or base has moved
/// since, the new patch follows in the same two stages. An error ends it.
pub fn load(
    item: &ItemRef,
    forge: &dyn Forge,
    cache: &Cache,
    reuse: &Reuse,
    send: &mut dyn FnMut(Result<Loaded, String>) -> bool,
) {
    let kept = match reuse {
        Reuse::Cached(head) => cache
            .patch(item)
            .filter(|kept| head.as_ref().is_none_or(|head| *head == kept.head.oid)),
        Reuse::Fresh => None,
    };
    std::thread::scope(|s| {
        let (shown, check) = match kept {
            Some(kept) => (kept, Some(s.spawn(|| forge.head(item)))),
            None => match fetch(item, forge, cache) {
                Ok(fetched) => (fetched, None),
                Err(err) => {
                    send(Err(err));
                    return;
                }
            },
        };
        if !show(item, &shown, forge, cache, send) {
            return;
        }
        let Some(check) = check else { return };
        match check.join().expect("a head check doesn't panic") {
            Ok(head) if head == shown.head => {}
            Ok(_) => match fetch(item, forge, cache) {
                Ok(fetched) => {
                    show(item, &fetched, forge, cache, send);
                }
                Err(err) => {
                    send(Err(err));
                }
            },
            Err(err) => {
                send(Err(format!("couldn't check {item} for new commits: {err}")));
            }
        }
    });
}

/// GitHub's patch, kept for the next open.
fn fetch(item: &ItemRef, forge: &dyn Forge, cache: &Cache) -> Result<PrPatch, String> {
    let fetched = forge.patch(item).map_err(|err| err.to_string())?;
    let _ = cache.store_patch(item, &fetched);
    Ok(fetched)
}

/// Sends `fetched` parsed, then again with its files' contents, and keeps
/// the blobs it had to fetch. Returns whether the viewer still listens.
fn show(
    item: &ItemRef,
    fetched: &PrPatch,
    forge: &dyn Forge,
    cache: &Cache,
    send: &mut dyn FnMut(Result<Loaded, String>) -> bool,
) -> bool {
    let patch = match source::pr_patch(item, fetched) {
        Ok(patch) => patch,
        Err(err) => {
            send(Err(format!("{err:#}")));
            return false;
        }
    };
    super::syntax::warm(&patch.diff);
    let first = Loaded {
        patch: patch.clone(),
        contents: None,
    };
    if !send(Ok(first)) {
        return false;
    }
    let kept = cache.blobs(&item.repo);
    let (contents, new) = blobs::load_pr(&patch, &item.repo, forge, &kept);
    let listening = send(Ok(Loaded {
        patch,
        contents: Some(contents),
    }));
    let _ = cache.store_blobs(&item.repo, &new.iter().collect::<Vec<_>>());
    listening
}

/// Keeps `item`'s patch at `head` in the cache under `cache_dir`, so its
/// diff paints with no network when opened. For the PR page and the list's
/// read-ahead to call in the background.
///
/// Makes no call when that patch is already kept. When GitHub's head isn't
/// `head` (the caller's view was stale), the patch at GitHub's head is kept
/// instead. A small PR's blobs, at most one call's worth, are kept too, so
/// its diff opens with colours and expandable folds; a larger PR's blobs
/// load when its diff opens, so resting on PRs in a list spends at most
/// three calls each.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the PR page and list read-ahead will call it")
)]
pub fn prefetch_pr_patch(
    item: &ItemRef,
    head: &str,
    forge: &dyn Forge,
    cache_dir: &Path,
) -> Result<()> {
    let cache = Cache::new(cache_dir);
    let fetched = match cache.patch(item).filter(|kept| kept.head.oid == head) {
        Some(kept) => kept,
        None => fetch(item, forge, &cache).map_err(|err| anyhow!(err))?,
    };
    let patch = source::pr_patch(item, &fetched)?;
    let blobs = patch
        .diff
        .files
        .iter()
        .flat_map(|f| [&f.old_id, &f.new_id])
        .flatten()
        .count();
    if blobs <= PREFETCH_BLOBS {
        let kept = cache.blobs(&item.repo);
        let (_, new) = blobs::load_pr(&patch, &item.repo, forge, &kept);
        cache.store_blobs(&item.repo, &new.iter().collect::<Vec<_>>())?;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A patch from GitHub at `head`, on branch `feature` against `main`.
    pub fn pr_patch(diff: &str, head: &str) -> PrPatch {
        PrPatch {
            diff: diff.into(),
            head: crate::forge::PrHead {
                oid: head.into(),
                branch: "feature".into(),
                base: "main".into(),
            },
        }
    }

    /// `item`'s diff as its last stage leaves it, fetched fresh, with the
    /// caches under `cache_dir`.
    pub fn loaded(item: &ItemRef, forge: &dyn Forge, cache_dir: &Path) -> Loaded {
        let mut last = None;
        load(
            item,
            forge,
            &Cache::new(cache_dir),
            &Reuse::Fresh,
            &mut |stage| {
                last = Some(stage.unwrap());
                true
            },
        );
        last.expect("a stage")
    }

    /// Every stage of `item`'s diff, fetched fresh.
    pub fn staged(item: &ItemRef, forge: &dyn Forge, cache_dir: &Path) -> Vec<Loaded> {
        let mut all = Vec::new();
        load(
            item,
            forge,
            &Cache::new(cache_dir),
            &Reuse::Fresh,
            &mut |stage| {
                all.extend(stage.ok());
                true
            },
        );
        all
    }

    use crate::forge::fake::Fake;

    const PATCH: &str = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
        --- a/app.rs\n+++ b/app.rs\n@@ -2 +2 @@\n-b\n+B\n\
        diff --git a/new.rs b/new.rs\nnew file mode 100644\nindex 0000000..3333333\n\
        --- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fresh\n";

    fn item() -> ItemRef {
        ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        }
    }

    fn github(head: &str) -> Fake {
        Fake {
            patch: Some(pr_patch(PATCH, head)),
            blobs: [
                ("1111111", "a\nb\nc\n"),
                ("2222222", "a\nB\nc\n"),
                ("3333333", "fresh\n"),
            ]
            .map(|(id, text)| (id.to_owned(), text.to_owned()))
            .into(),
            ..Default::default()
        }
    }

    /// Each stage `load` sends.
    fn stages(forge: &dyn Forge, cache: &Path, reuse: Reuse) -> Vec<Result<Loaded, String>> {
        let mut sent = Vec::new();
        load(&item(), forge, &Cache::new(cache), &reuse, &mut |stage| {
            sent.push(stage);
            true
        });
        sent
    }

    /// Each stage's review key and whether contents came, or its error.
    fn summary(sent: &[Result<Loaded, String>]) -> Vec<String> {
        sent.iter()
            .map(|stage| match stage {
                Ok(l) if l.contents.is_some() => format!("{} with contents", l.patch.key),
                Ok(l) => l.patch.key.clone(),
                Err(err) => format!("error: {err}"),
            })
            .collect()
    }

    fn lines(text: &[&str]) -> Option<Vec<String>> {
        Some(text.iter().map(|l| (*l).to_owned()).collect())
    }

    #[test]
    fn the_patch_paints_before_the_blobs_by_the_ids_in_it() {
        let home = tempfile::tempdir().unwrap();
        let sent = stages(&github("abc123"), home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 abc123", "pr o/r#7 abc123 with contents"]
        );
        let loaded = sent[1].as_ref().unwrap();
        assert_eq!(loaded.patch.label, "PR o/r#7");
        assert_eq!(
            loaded.patch.pr,
            Some(source::PrRev {
                item: item(),
                head: "abc123".into(),
                branch: "feature".into(),
            })
        );
        let contents = loaded.contents.as_ref().unwrap();
        assert_eq!(contents[0].old, lines(&["a", "b", "c"]));
        assert_eq!(contents[0].new, lines(&["a", "B", "c"]));
        assert_eq!(contents[1].old, None);
        assert_eq!(contents[1].new, lines(&["fresh"]));
    }

    #[test]
    fn a_kept_patch_and_blobs_paint_with_no_network() {
        let home = tempfile::tempdir().unwrap();
        let online = stages(&github("abc123"), home.path(), Reuse::Cached(None));
        let offline = Fake::default();
        let sent = stages(&offline, home.path(), Reuse::Cached(Some("abc123".into())));
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 abc123",
                "pr o/r#7 abc123 with contents",
                "error: couldn't check o/r#7 for new commits: the fake forge has no patch",
            ]
        );
        assert_eq!(sent[1], online[1], "the same diff and contents");
        assert!(
            offline.asked.lock().unwrap().is_empty(),
            "no blob was asked for"
        );
    }

    #[test]
    fn a_kept_patch_at_an_old_head_paints_then_gives_way_to_the_new_head() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("old"), home.path(), Reuse::Cached(None));
        let moved = github("new");
        let sent = stages(&moved, home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 old",
                "pr o/r#7 old with contents",
                "pr o/r#7 new",
                "pr o/r#7 new with contents",
            ]
        );
        assert!(
            moved.asked.lock().unwrap().is_empty(),
            "blobs came from disk"
        );
        let next = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(summary(&next)[0], "pr o/r#7 new", "the new head is kept");
    }

    #[test]
    fn a_known_head_that_isnt_kept_is_fetched_with_no_head_check() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("old"), home.path(), Reuse::Cached(None));
        let sent = stages(
            &github("new"),
            home.path(),
            Reuse::Cached(Some("new".into())),
        );
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 new", "pr o/r#7 new with contents"]
        );
    }

    #[test]
    fn a_reload_fetches_the_patch_even_when_its_head_is_kept() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("abc"), home.path(), Reuse::Cached(None));
        let mut fixed = github("abc");
        fixed.patch = Some(pr_patch(&PATCH.replace("+fresh", "+fixed"), "abc"));
        fixed.blobs.insert("3333333".into(), "fixed\n".into());
        let sent = stages(&fixed, home.path(), Reuse::Fresh);
        assert_eq!(summary(&sent).len(), 2);
        let diff = &sent[0].as_ref().unwrap().patch.diff;
        let super::super::patch::Body::Text(hunks) = &diff.files[1].body else {
            panic!("text")
        };
        assert_eq!(hunks[0].lines[0].text, "fixed");
    }

    #[test]
    fn a_failed_fetch_is_the_only_stage() {
        let home = tempfile::tempdir().unwrap();
        let sent = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(summary(&sent), ["error: the fake forge has no patch"]);
    }

    #[test]
    fn a_viewer_that_stopped_listening_gets_no_more_stages() {
        let home = tempfile::tempdir().unwrap();
        let mut sent = 0;
        let cache = Cache::new(home.path());
        load(&item(), &github("abc"), &cache, &Reuse::Fresh, &mut |_| {
            sent += 1;
            false
        });
        assert_eq!(sent, 1);
    }

    #[test]
    fn a_prefetch_keeps_the_patch_and_a_small_prs_blobs() {
        let home = tempfile::tempdir().unwrap();
        prefetch_pr_patch(&item(), "abc123", &github("abc123"), home.path()).unwrap();
        let offline = Fake::default();
        prefetch_pr_patch(&item(), "abc123", &offline, home.path())
            .expect("nothing to fetch when it's kept");
        let sent = stages(&offline, home.path(), Reuse::Cached(Some("abc123".into())));
        let contents = sent[1].as_ref().unwrap().contents.as_ref().unwrap();
        assert_eq!(contents[1].new, lines(&["fresh"]));
        assert!(offline.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_prefetch_leaves_a_large_prs_blobs_for_the_diff() {
        let home = tempfile::tempdir().unwrap();
        let diff: String = (0..30)
            .map(|n| {
                format!(
                    "diff --git a/f{n} b/f{n}\nindex {:07x}..{:07x} 100644\n--- a/f{n}\n+++ b/f{n}\n@@ -1 +1 @@\n-a\n+b\n",
                    0x100_0000 + n,
                    0x200_0000 + n
                )
            })
            .collect();
        let forge = Fake {
            patch: Some(pr_patch(&diff, "big")),
            ..Default::default()
        };
        prefetch_pr_patch(&item(), "big", &forge, home.path()).unwrap();
        assert!(
            forge.asked.lock().unwrap().is_empty(),
            "60 blobs: none asked for"
        );
        let kept = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(summary(&kept)[0], "pr o/r#7 big", "the patch is kept");
    }
}

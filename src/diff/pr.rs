//! A PR's diff, loaded in stages so it paints from the patch alone: the
//! patch, from the cache when it's kept, then every file's full contents,
//! kept blobs from disk and the rest from GitHub.
//!
//! GitHub's diff names no commit. A patch is paired with a head read
//! before the diff was asked for, so a commit landing in between leaves a
//! diff newer than its head, never older. A head read after the diff
//! catches that and reads the diff again; a kept patch is never trusted
//! without one either: it paints first, and GitHub's head, read meanwhile,
//! decides whether its blobs load or the PR's new patch does.

use super::Loaded;
use super::blobs;
use super::cache::Cache;
use super::source::{self, Patch};
use crate::forge::{Forge, ItemRef, PrHead, PrPatch};
use anyhow::{Result, anyhow, bail};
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
/// Patches fetched at most for one load, while the PR keeps moving.
const ATTEMPTS: usize = 3;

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

/// A patch from GitHub or the cache, parsed.
struct Fetched {
    raw: PrPatch,
    patch: Patch,
}

impl Fetched {
    fn parse(item: &ItemRef, raw: PrPatch) -> Result<Fetched, String> {
        let patch = source::pr_patch(item, &raw).map_err(|err| format!("{err:#}"))?;
        super::syntax::warm(&patch.diff);
        Ok(Fetched { raw, patch })
    }

    fn stage(&self, contents: Option<Vec<blobs::Contents>>) -> Loaded {
        Loaded {
            patch: self.patch.clone(),
            contents,
        }
    }
}

/// `item`'s kept patch, if it ends at `head` (any head for `None`) and
/// still reads; one that doesn't is dropped.
fn kept(item: &ItemRef, cache: &Cache, head: Option<&str>) -> Option<Fetched> {
    let raw = cache
        .patch(item)
        .filter(|kept| head.is_none_or(|head| head == kept.head.oid))?;
    Fetched::parse(item, raw)
        .inspect_err(|_| cache.forget_patch(item))
        .ok()
}

/// GitHub's diff, paired with `head`, read before it was asked for.
fn fetch(item: &ItemRef, forge: &dyn Forge, head: PrHead) -> Result<Fetched, String> {
    let diff = forge.diff(item).map_err(|err| err.to_string())?;
    Fetched::parse(item, PrPatch { diff, head })
}

/// Loads `item`'s diff, handing each stage to `send` while `wanted` says
/// the viewer still listens: the patch without contents, then with them.
/// A kept patch that GitHub's head has moved past gives way to the new
/// patch, in the same two stages. An error ends it.
pub fn load(
    item: &ItemRef,
    forge: &dyn Forge,
    cache: &Cache,
    reuse: &Reuse,
    send: &mut dyn FnMut(Result<Loaded, String>),
    wanted: &dyn Fn() -> bool,
) {
    let mut emit = |stage: Result<Loaded, String>| {
        if wanted() {
            send(stage);
        }
        wanted()
    };
    let unchecked =
        |err: crate::forge::ForgeError| format!("couldn't check {item} for new commits: {err}");
    let kept = match reuse {
        Reuse::Cached(head) => kept(item, cache, head.as_deref()),
        Reuse::Fresh => None,
    };
    std::thread::scope(|s| {
        // A head read before the next diff is asked for.
        let mut before = None;
        if let Some(kept) = kept {
            let check = s.spawn(|| forge.head(item));
            if !emit(Ok(kept.stage(None))) {
                return;
            }
            // Blobs all on disk cost no call, so they show before the check
            // is back; any GitHub would have to send wait for it.
            let on_disk = blobs::kept_pr(&kept.patch, &cache.blobs(&item.repo));
            let shown = on_disk.is_some();
            if let Some(contents) = on_disk
                && !emit(Ok(kept.stage(Some(contents))))
            {
                return;
            }
            let shown = |emit: &mut dyn FnMut(Result<Loaded, String>) -> bool| {
                shown || contents(item, &kept, forge, cache, emit, wanted)
            };
            match check.join().expect("a head check doesn't panic") {
                Ok(head) if head == kept.raw.head => {
                    shown(&mut emit);
                    return;
                }
                Ok(head) => before = Some(head),
                Err(err) => {
                    if shown(&mut emit) {
                        emit(Err(unchecked(err)));
                    }
                    return;
                }
            }
        }
        // What's shown is a kept patch GitHub's head has moved past.
        let stale = before.is_some();
        for _ in 0..ATTEMPTS {
            if !wanted() {
                return;
            }
            let head = match before.take().map_or_else(|| forge.head(item), Ok) {
                Ok(head) => head,
                Err(err) => {
                    emit(Err(err.to_string()));
                    return;
                }
            };
            let fetched = match fetch(item, forge, head) {
                Ok(fetched) => fetched,
                Err(err) if stale => {
                    emit(Err(format!(
                        "{item} has new commits, but they couldn't be loaded ({err}); r tries again"
                    )));
                    return;
                }
                Err(err) => {
                    emit(Err(err));
                    return;
                }
            };
            let after = s.spawn(|| forge.head(item));
            let listening = emit(Ok(fetched.stage(None)));
            // Kept now, so a diff closed at once still opens warm. Its head
            // was read before the diff, so if a commit landed in between,
            // GitHub's head differs from the kept one at every later check:
            // the read below replaces it now, and each open checks it.
            let _ = cache.store_patch(item, &fetched.raw);
            if !listening || !contents(item, &fetched, forge, cache, &mut emit, wanted) {
                return;
            }
            match after.join().expect("a head check doesn't panic") {
                Ok(head) if head == fetched.raw.head => return,
                Ok(head) => before = Some(head),
                Err(err) => {
                    emit(Err(unchecked(err)));
                    return;
                }
            }
        }
    });
}

/// Sends `fetched` with its files' contents, unless the viewer has gone,
/// and keeps the blobs it had to fetch. When the forge couldn't send them,
/// says so after, and returns false, as when the viewer stopped listening.
fn contents(
    item: &ItemRef,
    fetched: &Fetched,
    forge: &dyn Forge,
    cache: &Cache,
    emit: &mut dyn FnMut(Result<Loaded, String>) -> bool,
    wanted: &dyn Fn() -> bool,
) -> bool {
    if !wanted() {
        return false;
    }
    let kept = cache.blobs(&item.repo);
    let found = blobs::load_pr(&fetched.patch, &item.repo, forge, &kept);
    let listening = emit(Ok(fetched.stage(Some(found.contents))));
    let _ = cache.store_blobs(&item.repo, &found.fetched.iter().collect::<Vec<_>>());
    match found.failed {
        Some(err) => {
            emit(Err(format!(
                "couldn't load the files, so folds don't open ({err}); r tries again"
            )));
            false
        }
        None => listening,
    }
}

/// Keeps `item`'s patch at `head` in the cache under `cache_dir`, so its
/// diff paints with no network when opened. For the PR page and the list's
/// read-ahead to call in the background.
///
/// Makes no call when that patch is already kept. Otherwise the patch is
/// kept at GitHub's head, between two head reads that agree, whether or
/// not that's `head` (the caller's view may be stale). A small PR's blobs,
/// at most one call's worth, are kept too, so its diff opens with colours
/// and expandable folds; a larger PR's blobs load when its diff opens.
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
    let fetched = match kept(item, &cache, Some(head)) {
        Some(kept) => kept,
        None => fetch_confirmed(item, forge, &cache)?,
    };
    let blobs = fetched
        .patch
        .diff
        .files
        .iter()
        .flat_map(|f| [&f.old_id, &f.new_id])
        .flatten()
        .count();
    if blobs <= PREFETCH_BLOBS {
        let kept = cache.blobs(&item.repo);
        let found = blobs::load_pr(&fetched.patch, &item.repo, forge, &kept);
        cache.store_blobs(&item.repo, &found.fetched.iter().collect::<Vec<_>>())?;
        if let Some(err) = found.failed {
            bail!("couldn't load {item}'s files: {err}");
        }
    }
    Ok(())
}

/// GitHub's patch, read between two heads that agree, and kept.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the PR page and list read-ahead will call it")
)]
fn fetch_confirmed(item: &ItemRef, forge: &dyn Forge, cache: &Cache) -> Result<Fetched> {
    let mut head = forge.head(item)?;
    for _ in 0..ATTEMPTS {
        let fetched = fetch(item, forge, head).map_err(|err| anyhow!(err))?;
        let after = forge.head(item)?;
        if after == fetched.raw.head {
            cache.store_patch(item, &fetched.raw)?;
            return Ok(fetched);
        }
        head = after;
    }
    bail!("{item} kept moving while its patch was fetched")
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::forge::fake::Fake;
    use std::cell::Cell;

    /// A patch from GitHub at `head`, on branch `feature` against `main`.
    pub fn pr_patch(diff: &str, head: &str) -> PrPatch {
        PrPatch {
            diff: diff.into(),
            head: head_at(head),
        }
    }

    pub fn head_at(oid: &str) -> PrHead {
        PrHead {
            oid: oid.into(),
            branch: "feature".into(),
            base: "main".into(),
        }
    }

    /// `item`'s diff as its last stage leaves it, fetched fresh, with the
    /// caches under `cache_dir`.
    pub fn loaded(item: &ItemRef, forge: &dyn Forge, cache_dir: &Path) -> Loaded {
        staged(item, forge, cache_dir).pop().expect("a stage")
    }

    /// Every stage of `item`'s diff, fetched fresh.
    pub fn staged(item: &ItemRef, forge: &dyn Forge, cache_dir: &Path) -> Vec<Loaded> {
        let mut all = Vec::new();
        load(
            item,
            forge,
            &Cache::new(cache_dir),
            &Reuse::Fresh,
            &mut |stage| all.extend(stage.ok()),
            &|| true,
        );
        all
    }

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
        load(
            &item(),
            forge,
            &Cache::new(cache),
            &reuse,
            &mut |stage| sent.push(stage),
            &|| true,
        );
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

    fn calls(forge: &Fake) -> Vec<&'static str> {
        forge.calls.lock().unwrap().clone()
    }

    #[test]
    fn the_patch_paints_before_the_blobs_by_the_ids_in_it() {
        let home = tempfile::tempdir().unwrap();
        let forge = github("abc123");
        let sent = stages(&forge, home.path(), Reuse::Cached(None));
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
                base: "main".into(),
            })
        );
        let contents = loaded.contents.as_ref().unwrap();
        assert_eq!(contents[0].old, lines(&["a", "b", "c"]));
        assert_eq!(contents[0].new, lines(&["a", "B", "c"]));
        assert_eq!(contents[1].old, None);
        assert_eq!(contents[1].new, lines(&["fresh"]));
        let mut calls = calls(&forge);
        // The second head read runs alongside the blobs.
        calls[2..].sort_unstable();
        assert_eq!(
            calls,
            ["head", "diff", "blobs", "head"],
            "the head is read before the diff and again after it"
        );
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
        assert_eq!(calls(&offline), ["head"], "no blob was asked for");
    }

    #[test]
    fn a_kept_patch_at_an_old_head_gives_way_to_the_new_head_before_its_blobs_load() {
        let home = tempfile::tempdir().unwrap();
        // The old head's patch is kept, its blobs aren't.
        let cache = Cache::new(home.path());
        cache.store_patch(&item(), &pr_patch(PATCH, "old")).unwrap();
        let moved = github("new");
        let sent = stages(&moved, home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 old", "pr o/r#7 new", "pr o/r#7 new with contents"]
        );
        let mut calls = calls(&moved);
        calls[2..].sort_unstable();
        assert_eq!(
            calls,
            ["head", "diff", "blobs", "head"],
            "the check's head pairs the new diff; only its blobs are fetched"
        );
        let next = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(summary(&next)[0], "pr o/r#7 new", "the new head is kept");
    }

    #[test]
    fn kept_blobs_show_before_the_head_check_and_the_new_head_follows() {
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
        assert_eq!(calls(&moved), ["head", "diff", "head"], "no blob asked for");
    }

    #[test]
    fn a_new_commit_while_the_diff_is_fetched_is_never_kept_under_the_old_head() {
        let home = tempfile::tempdir().unwrap();
        let later = PATCH.replace("+fresh", "+later");
        let mut forge = github("new");
        forge.patch = Some(pr_patch(&later, "new"));
        // The head is read, then a commit lands before the diff is served.
        forge.heads.lock().unwrap().extend([head_at("old")]);
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 old",
                "pr o/r#7 old with contents",
                "pr o/r#7 new",
                "pr o/r#7 new with contents",
            ],
            "the diff, read again, pairs with the head after it"
        );
        assert_eq!(
            Cache::new(home.path()).patch(&item()),
            Some(pr_patch(&later, "new"))
        );
    }

    #[test]
    fn a_prefetch_keeps_a_patch_only_between_heads_that_agree() {
        let home = tempfile::tempdir().unwrap();
        let forge = github("new");
        forge.heads.lock().unwrap().extend([head_at("old")]);
        prefetch_pr_patch(&item(), "old", &forge, home.path()).unwrap();
        assert_eq!(
            Cache::new(home.path()).patch(&item()),
            Some(pr_patch(PATCH, "new"))
        );
        assert_eq!(
            calls(&forge)[..5],
            ["head", "diff", "head", "diff", "head"],
            "read again once the heads disagreed"
        );
    }

    #[test]
    fn a_kept_patch_that_doesnt_read_is_fetched_again() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let broken = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ nope @@\n";
        cache
            .store_patch(&item(), &pr_patch(broken, "abc"))
            .unwrap();
        let sent = stages(&github("abc"), home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 abc", "pr o/r#7 abc with contents"]
        );
        assert_eq!(cache.patch(&item()), Some(pr_patch(PATCH, "abc")));
    }

    #[test]
    fn a_patch_that_doesnt_read_isnt_kept() {
        let home = tempfile::tempdir().unwrap();
        let broken = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ nope @@\n";
        let forge = Fake {
            patch: Some(pr_patch(broken, "abc")),
            ..Default::default()
        };
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].is_err());
        assert_eq!(Cache::new(home.path()).patch(&item()), None);
        assert!(prefetch_pr_patch(&item(), "abc", &forge, home.path()).is_err());
        assert_eq!(Cache::new(home.path()).patch(&item()), None);
    }

    #[test]
    fn a_kept_blob_that_only_shares_the_abbreviation_isnt_used() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        // Another blob whose id starts like the patch's old side.
        let other = crate::forge::Blob {
            oid: "1111111aaaa".into(),
            text: Some("x\ny\nz\n".into()),
        };
        cache.store_blobs(&item().repo, &[&other]).unwrap();
        let forge = github("abc");
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        let contents = sent[1].as_ref().unwrap().contents.as_ref().unwrap();
        assert_eq!(contents[0].old, lines(&["a", "b", "c"]));
        assert_eq!(
            *forge.blob_asks.lock().unwrap(),
            [3],
            "1111111 asked for too"
        );
    }

    #[test]
    fn a_failed_blob_load_says_so() {
        let home = tempfile::tempdir().unwrap();
        let mut forge = github("abc");
        forge.blobs_fail = true;
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 abc",
                "pr o/r#7 abc with contents",
                "error: couldn't load the files, so folds don't open (network error: offline); r tries again",
            ]
        );
        let contents = sent[1].as_ref().unwrap().contents.as_ref().unwrap();
        assert_eq!(contents[0], blobs::Contents::default());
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
    fn a_viewer_that_goes_away_gets_no_more_stages_and_no_blobs_are_fetched() {
        let home = tempfile::tempdir().unwrap();
        let open = Cell::new(true);
        let mut sent = 0;
        let forge = github("abc");
        load(
            &item(),
            &forge,
            &Cache::new(home.path()),
            &Reuse::Fresh,
            &mut |_| {
                sent += 1;
                open.set(false);
            },
            &|| open.get(),
        );
        assert_eq!(sent, 1);
        assert!(
            forge.blob_asks.lock().unwrap().is_empty(),
            "no blobs asked for"
        );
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
        assert!(offline.blob_asks.lock().unwrap().is_empty());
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
            forge.blob_asks.lock().unwrap().is_empty(),
            "60 blobs: none asked for"
        );
        let kept = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(summary(&kept)[0], "pr o/r#7 big", "the patch is kept");
    }

    #[test]
    fn a_viewer_that_goes_away_while_a_kept_patch_is_checked_fetches_no_blobs() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        cache.store_patch(&item(), &pr_patch(PATCH, "abc")).unwrap();
        // The viewer goes once the patch is shown, while the head is read.
        let asked = Cell::new(0);
        let forge = github("abc");
        let mut sent = 0;
        load(
            &item(),
            &forge,
            &cache,
            &Reuse::Cached(None),
            &mut |_| sent += 1,
            &|| {
                asked.set(asked.get() + 1);
                asked.get() <= 2
            },
        );
        assert_eq!(sent, 1);
        assert_eq!(calls(&forge), ["head"], "no blobs asked for");
    }

    #[test]
    fn new_commits_that_cant_be_loaded_say_the_shown_diff_is_behind() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("old"), home.path(), Reuse::Cached(None));
        let moved = Fake::default();
        moved.heads.lock().unwrap().extend([head_at("new")]);
        let sent = stages(&moved, home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 old",
                "pr o/r#7 old with contents",
                "error: o/r#7 has new commits, but they couldn't be loaded \
                 (the fake forge has no patch); r tries again",
            ]
        );
    }

    #[test]
    fn a_diff_closed_as_soon_as_it_paints_still_opens_warm() {
        let home = tempfile::tempdir().unwrap();
        let open = Cell::new(true);
        load(
            &item(),
            &github("abc"),
            &Cache::new(home.path()),
            &Reuse::Fresh,
            &mut |_| open.set(false),
            &|| open.get(),
        );
        let offline = Fake::default();
        let sent = stages(&offline, home.path(), Reuse::Cached(None));
        assert_eq!(summary(&sent)[0], "pr o/r#7 abc", "painted with no call");
    }
}

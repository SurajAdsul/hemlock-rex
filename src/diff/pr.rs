//! A PR's diff, loaded in stages so it paints from the patch alone: the
//! patch, from the cache when it's kept, then every file's full contents,
//! kept blobs from disk and the rest from GitHub.
//!
//! GitHub's diff names no commit. A patch is paired with a head read
//! before the diff was asked for, so a commit landing in between leaves a
//! diff newer than its head, never older. It's kept at once, unconfirmed,
//! and confirmed once a head read after the diff agrees; when that read
//! disagrees, the diff is read again under the new head. A kept patch
//! paints first, while GitHub's head is read: a confirmed one whose head
//! still matches is current, and its blobs load; any other gives way to
//! the diff fetched again, since an unconfirmed pair can name a head its
//! diff isn't at (the branch force-pushed back to it, say).
//!
//! A diff opening while a prefetch of the same PR runs waits for that
//! prefetch's patch, and for it to be confirmed, rather than fetching it
//! too, for at most [`JOIN_WAIT`].

use super::Loaded;
use super::blobs;
use super::cache::{Cache, Pairing};
use super::source::{self, Patch};
use crate::forge::{Forge, ItemRef, PrHead, PrPatch};
use crate::panics;
use anyhow::{Result, anyhow, bail};
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::{Scope, ScopedJoinHandle};
use std::time::{Duration, Instant};

/// Blobs a prefetch keeps at most: one GraphQL call's worth.
const PREFETCH_BLOBS: usize = 50;
/// Patches fetched at most for one load, while the PR keeps moving.
const ATTEMPTS: usize = 3;
/// The longest a diff waits on a prefetch of its PR, in all, before it
/// fetches what it still lacks itself. A 252-file PR's patch takes about
/// 2 s to come, and the prefetch started before the diff opened.
const JOIN_WAIT: Duration = Duration::from_secs(3);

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
    /// Whether a head read after the diff agreed with `raw.head`.
    pairing: Pairing,
}

impl Fetched {
    fn parse(item: &ItemRef, raw: PrPatch, pairing: Pairing) -> Result<Fetched, String> {
        let patch = source::pr_patch(item, &raw).map_err(|err| format!("{err:#}"))?;
        super::syntax::warm(&patch.diff);
        Ok(Fetched {
            raw,
            patch,
            pairing,
        })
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
    let kept = cache
        .patch(item)
        .filter(|kept| head.is_none_or(|head| head == kept.patch.head.oid))?;
    Fetched::parse(item, kept.patch, kept.pairing)
        .inspect_err(|_| cache.forget_patch(item))
        .ok()
}

/// GitHub's diff, paired with `head`, read before it was asked for.
fn fetch(item: &ItemRef, forge: &dyn Forge, head: PrHead) -> Result<Fetched, String> {
    let diff = forge.diff(item).map_err(|err| err.to_string())?;
    Fetched::parse(item, PrPatch { diff, head }, Pairing::Unconfirmed)
}

/// GitHub's head for `item`, read on a thread of `s`; a panic is its error.
fn read_head<'s>(
    s: &'s Scope<'s, '_>,
    item: &'s ItemRef,
    forge: &'s dyn Forge,
) -> ScopedJoinHandle<'s, Result<PrHead, String>> {
    s.spawn(move || {
        panics::catch(|| forge.head(item)).and_then(|head| head.map_err(|err| err.to_string()))
    })
}

fn joined(read: ScopedJoinHandle<'_, Result<PrHead, String>>) -> Result<PrHead, String> {
    read.join()
        .unwrap_or_else(|panic| Err(panics::message(panic.as_ref())))
}

/// What a load shows before the patch it fetches lands.
enum Shown {
    Nothing,
    /// A kept patch at a head GitHub has moved past.
    Behind,
    /// A kept patch at GitHub's head, never confirmed there.
    Unconfirmed,
}

impl Shown {
    /// The error for a fetch that failed with `err`.
    fn fetch_failed(&self, item: &ItemRef, err: String) -> String {
        match self {
            Shown::Nothing => err,
            Shown::Behind => format!(
                "{item} has new commits, but they couldn't be loaded ({err}); r tries again"
            ),
            Shown::Unconfirmed => {
                format!("couldn't check that this is {item}'s current diff ({err}); r tries again")
            }
        }
    }
}

/// Loads `item`'s diff, handing each stage to `send` while `wanted` says
/// the viewer still listens: the patch without contents, then with them.
/// A kept patch that isn't confirmed current gives way to GitHub's patch,
/// in the same two stages. An error ends it.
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
    let unchecked = |err: String| format!("couldn't check {item} for new commits: {err}");
    let join = Join {
        item,
        wanted,
        until: Instant::now() + JOIN_WAIT,
    };
    let kept = match reuse {
        Reuse::Cached(head) => {
            let head = head.as_deref();
            kept(item, cache, head).or_else(|| {
                // A prefetch under way keeps it soon.
                join.wait(|| {
                    cache
                        .patch(item)
                        .is_some_and(|k| head.is_none_or(|head| head == k.patch.head.oid))
                });
                kept(item, cache, head)
            })
        }
        Reuse::Fresh => None,
    };
    std::thread::scope(|s| {
        // A head read before the next diff is asked for.
        let mut before = None;
        let mut shown = Shown::Nothing;
        // The patch on screen, which needn't be sent again.
        let mut painted = None;
        if let Some(kept) = kept {
            let check = read_head(s, item, forge);
            if !emit(Ok(kept.stage(None))) {
                return;
            }
            // Blobs all on disk cost no call, so they show before the check
            // is back; any GitHub would have to send wait for it.
            let on_disk = blobs::kept_pr(&kept.patch, &cache.blobs(&item.repo));
            let blobs_shown = on_disk.is_some();
            if let Some(contents) = on_disk
                && !emit(Ok(kept.stage(Some(contents))))
            {
                return;
            }
            let show_blobs = |emit: &mut dyn FnMut(Result<Loaded, String>) -> bool| {
                blobs_shown || contents(item, &kept, forge, cache, emit, &join)
            };
            // A prefetch under way may confirm it meanwhile.
            let confirmed = kept.pairing == Pairing::Confirmed || {
                let confirms = || {
                    cache
                        .patch(item)
                        .is_some_and(|k| k.pairing == Pairing::Confirmed && k.patch == kept.raw)
                };
                join.wait(confirms);
                confirms()
            };
            match joined(check) {
                Ok(head) if head == kept.raw.head && confirmed => {
                    show_blobs(&mut emit);
                    return;
                }
                Ok(head) => {
                    shown = if head == kept.raw.head {
                        Shown::Unconfirmed
                    } else {
                        Shown::Behind
                    };
                    before = Some(head);
                    painted = Some(kept.raw.clone());
                }
                Err(err) => {
                    if show_blobs(&mut emit) {
                        emit(Err(unchecked(err)));
                    }
                    return;
                }
            }
        }
        for _ in 0..ATTEMPTS {
            if !wanted() {
                return;
            }
            let head = match before
                .take()
                .map_or_else(|| joined(read_head(s, item, forge)), Ok)
            {
                Ok(head) => head,
                Err(err) => {
                    emit(Err(err));
                    return;
                }
            };
            let fetched = match fetch(item, forge, head) {
                Ok(fetched) => fetched,
                Err(err) => {
                    emit(Err(shown.fetch_failed(item, err)));
                    return;
                }
            };
            let after = read_head(s, item, forge);
            // Kept now, so a diff closed at once still paints warm, but
            // unconfirmed: if a commit landed between the head read and the
            // diff, they don't match, and nothing trusts the pair until a
            // head read after the diff agrees.
            let listening = if painted.as_ref() == Some(&fetched.raw) {
                wanted()
            } else {
                emit(Ok(fetched.stage(None)))
            };
            painted = None;
            let _ = cache.store_patch(item, &fetched.raw, Pairing::Unconfirmed);
            let going_on = listening && contents(item, &fetched, forge, cache, &mut emit, &join);
            // The read after was asked for already, so its answer confirms
            // the patch even once the viewer has gone.
            let after = joined(after);
            if after.as_ref().is_ok_and(|head| *head == fetched.raw.head) {
                let _ = cache.store_patch(item, &fetched.raw, Pairing::Confirmed);
                return;
            }
            if !going_on {
                return;
            }
            match after {
                Ok(head) => before = Some(head),
                Err(err) => {
                    emit(Err(unchecked(err)));
                    return;
                }
            }
        }
        emit(Err(format!(
            "{item} kept moving while its diff loaded, so this may not be its current diff; r tries again"
        )));
    });
}

/// Sends `fetched` with its files' contents, unless the viewer has gone,
/// and keeps the blobs it had to fetch. A prefetch of the PR under way
/// keeps them sooner, so it's waited on first. When the forge couldn't
/// send them, says so after, and returns false, as when the viewer stopped
/// listening.
fn contents(
    item: &ItemRef,
    fetched: &Fetched,
    forge: &dyn Forge,
    cache: &Cache,
    emit: &mut dyn FnMut(Result<Loaded, String>) -> bool,
    join: &Join,
) -> bool {
    join.wait(|| false);
    if !(join.wanted)() {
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

/// The prefetches running in this process, by item, so a diff opening
/// meanwhile can wait on one. Each change, a prefetch starting, keeping a
/// patch or ending, wakes every waiter.
static PREFETCHING: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PREFETCH_CHANGED: Condvar = Condvar::new();

/// The one key an item has among the prefetches: GitHub matches owners
/// and names in any case.
fn prefetch_key(item: &ItemRef) -> String {
    item.to_string().to_lowercase()
}

fn prefetching() -> MutexGuard<'static, Vec<String>> {
    PREFETCHING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A prefetch of an item, listed while it lives, even through a panic.
struct Prefetch(String);

impl Prefetch {
    fn start(item: &ItemRef) -> Prefetch {
        let key = prefetch_key(item);
        prefetching().push(key.clone());
        PREFETCH_CHANGED.notify_all();
        Prefetch(key)
    }

    /// Wakes the diffs waiting on it, as when it has kept a patch.
    fn kept(&self) {
        PREFETCH_CHANGED.notify_all();
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        let mut running = prefetching();
        if let Some(at) = running.iter().position(|key| *key == self.0) {
            running.swap_remove(at);
        }
        drop(running);
        PREFETCH_CHANGED.notify_all();
    }
}

/// A diff load's waits on a prefetch of its PR: while the viewer wants the
/// diff, until a shared deadline.
struct Join<'a> {
    item: &'a ItemRef,
    wanted: &'a dyn Fn() -> bool,
    until: Instant,
}

impl Join<'_> {
    /// Waits while a prefetch of the item runs, until `ready` says so.
    fn wait(&self, ready: impl Fn() -> bool) {
        let key = prefetch_key(self.item);
        let mut running = prefetching();
        while running.contains(&key) && !ready() && (self.wanted)() {
            let left = self.until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            // The viewer going away wakes nothing, so look again soon.
            let slice = left.min(Duration::from_millis(100));
            running = PREFETCH_CHANGED
                .wait_timeout(running, slice)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }
}

/// Keeps `item`'s patch at `head` in the cache under `cache_dir`, so its
/// diff paints with no network when opened. The viewer calls it in the
/// background once a PR page's `Detail` is fetched, opened or read ahead.
///
/// `head` is GitHub's, read before this call (a fetched page's, never a
/// saved copy's), so it pairs the diff asked for next. Makes no call when
/// the patch at `head` is kept and confirmed. Otherwise the patch is kept,
/// unconfirmed, as soon as it parses, and confirmed once a head read after
/// the diff agrees; when it doesn't, the diff is read again under that
/// head. A small PR's blobs, at most one call's worth, are kept too, so its
/// diff opens with colours and expandable folds; a larger PR's blobs load
/// when its diff opens.
pub fn prefetch_pr_patch(
    item: &ItemRef,
    head: PrHead,
    forge: &dyn Forge,
    cache_dir: &Path,
) -> Result<()> {
    let cache = Cache::new(cache_dir);
    let running = Prefetch::start(item);
    let fetched = match kept(item, &cache, Some(&head.oid))
        .filter(|kept| kept.pairing == Pairing::Confirmed)
    {
        Some(kept) => kept,
        None => fetch_confirmed(item, forge, &cache, head, &running)?,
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

/// GitHub's patch, paired with `head` (read before it), kept at once, and
/// confirmed once a head read after it agrees.
fn fetch_confirmed(
    item: &ItemRef,
    forge: &dyn Forge,
    cache: &Cache,
    mut head: PrHead,
    running: &Prefetch,
) -> Result<Fetched> {
    for _ in 0..ATTEMPTS {
        let mut fetched = fetch(item, forge, head).map_err(|err| anyhow!(err))?;
        cache.store_patch(item, &fetched.raw, Pairing::Unconfirmed)?;
        running.kept();
        let after = forge.head(item)?;
        if after == fetched.raw.head {
            cache.store_patch(item, &fetched.raw, Pairing::Confirmed)?;
            running.kept();
            fetched.pairing = Pairing::Confirmed;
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
        cache
            .store_patch(&item(), &pr_patch(PATCH, "old"), Pairing::Confirmed)
            .unwrap();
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
            Cache::new(home.path()).patch(&item()).map(|k| k.patch),
            Some(pr_patch(&later, "new"))
        );
    }

    #[test]
    fn a_prefetch_keeps_a_patch_only_between_heads_that_agree() {
        let home = tempfile::tempdir().unwrap();
        let forge = github("new");
        prefetch_pr_patch(&item(), head_at("old"), &forge, home.path()).unwrap();
        assert_eq!(
            Cache::new(home.path()).patch(&item()).map(|k| k.patch),
            Some(pr_patch(PATCH, "new"))
        );
        assert_eq!(
            calls(&forge)[..4],
            ["diff", "head", "diff", "head"],
            "the caller's head pairs the first diff, and it's read again once the heads disagreed"
        );
    }

    #[test]
    fn a_kept_patch_that_doesnt_read_is_fetched_again() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let broken = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ nope @@\n";
        cache
            .store_patch(&item(), &pr_patch(broken, "abc"), Pairing::Confirmed)
            .unwrap();
        let sent = stages(&github("abc"), home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 abc", "pr o/r#7 abc with contents"]
        );
        assert_eq!(
            cache.patch(&item()).map(|k| k.patch),
            Some(pr_patch(PATCH, "abc"))
        );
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
        assert_eq!(
            Cache::new(home.path()).patch(&item()).map(|k| k.patch),
            None
        );
        assert!(prefetch_pr_patch(&item(), head_at("abc"), &forge, home.path()).is_err());
        assert_eq!(
            Cache::new(home.path()).patch(&item()).map(|k| k.patch),
            None
        );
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
        prefetch_pr_patch(&item(), head_at("abc123"), &github("abc123"), home.path()).unwrap();
        let offline = Fake::default();
        prefetch_pr_patch(&item(), head_at("abc123"), &offline, home.path())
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
        prefetch_pr_patch(&item(), head_at("big"), &forge, home.path()).unwrap();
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
        cache
            .store_patch(&item(), &pr_patch(PATCH, "abc"), Pairing::Confirmed)
            .unwrap();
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
        assert_eq!(
            Cache::new(home.path()).patch(&item()).map(|k| k.pairing),
            Some(Pairing::Confirmed),
            "by the head read already asked for"
        );
        let offline = Fake::default();
        let sent = stages(&offline, home.path(), Reuse::Cached(None));
        assert_eq!(summary(&sent)[0], "pr o/r#7 abc", "painted with no call");
    }

    /// Each stage's head and the line new.rs adds, or its error.
    fn shown(sent: &[Result<Loaded, String>]) -> Vec<String> {
        sent.iter()
            .map(|stage| match stage {
                Ok(l) => {
                    let super::super::patch::Body::Text(hunks) = &l.patch.diff.files[1].body else {
                        panic!("text")
                    };
                    let head = &l.patch.pr.as_ref().unwrap().head;
                    let contents = if l.contents.is_some() {
                        " with contents"
                    } else {
                        ""
                    };
                    format!("{head} {}{contents}", hunks[0].lines[0].text)
                }
                Err(err) => format!("error: {err}"),
            })
            .collect()
    }

    #[test]
    fn a_patch_closed_before_its_head_was_confirmed_is_fetched_again_at_that_head() {
        let home = tempfile::tempdir().unwrap();
        // The head is read, a commit lands, the diff is read: the newer
        // diff pairs with the old head. The viewer closes at once and the
        // read after sees the new head, so nothing confirms the pair.
        let mut pushed = github("new");
        pushed.patch = Some(pr_patch(&PATCH.replace("+fresh", "+newer"), "new"));
        pushed.heads.lock().unwrap().extend([head_at("old")]);
        let open = Cell::new(true);
        load(
            &item(),
            &pushed,
            &Cache::new(home.path()),
            &Reuse::Fresh,
            &mut |_| open.set(false),
            &|| open.get(),
        );
        let cache = Cache::new(home.path());
        assert_eq!(
            cache.patch(&item()).map(|k| (k.patch.head.oid, k.pairing)),
            Some(("old".into(), Pairing::Unconfirmed))
        );
        // The branch is force-pushed back to the old head: its check
        // matches, but the pair is never shown as current.
        let back = github("old");
        let sent = stages(&back, home.path(), Reuse::Cached(Some("old".into())));
        assert_eq!(
            shown(&sent),
            ["old newer", "old fresh", "old fresh with contents"]
        );
        let mut calls = calls(&back);
        calls[2..].sort_unstable();
        assert_eq!(calls, ["head", "diff", "blobs", "head"]);
        assert_eq!(
            cache.patch(&item()),
            Some(super::super::cache::KeptPatch {
                patch: pr_patch(PATCH, "old"),
                pairing: Pairing::Confirmed,
            })
        );
        let next = stages(&Fake::default(), home.path(), Reuse::Cached(None));
        assert_eq!(shown(&next)[0], "old fresh", "trusted once confirmed");
    }

    #[test]
    fn an_unconfirmed_patch_that_github_still_sends_isnt_painted_again() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("abc"), home.path(), Reuse::Fresh);
        let cache = Cache::new(home.path());
        cache
            .store_patch(&item(), &pr_patch(PATCH, "abc"), Pairing::Unconfirmed)
            .unwrap();
        let forge = github("abc");
        let sent = stages(&forge, home.path(), Reuse::Cached(None));
        assert_eq!(
            shown(&sent),
            [
                "abc fresh",
                "abc fresh with contents",
                "abc fresh with contents"
            ],
            "its kept blobs, then the same again once the diff matched"
        );
        assert_eq!(calls(&forge)[..2], ["head", "diff"]);
        assert_eq!(
            cache.patch(&item()).map(|k| k.pairing),
            Some(Pairing::Confirmed)
        );
    }

    #[test]
    fn a_pr_that_keeps_moving_says_so_and_its_last_patch_stays_unconfirmed() {
        let home = tempfile::tempdir().unwrap();
        let forge = github("h3");
        forge
            .heads
            .lock()
            .unwrap()
            .extend(["h0", "h1", "h2"].map(head_at));
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        assert_eq!(
            shown(&sent),
            [
                "h0 fresh",
                "h0 fresh with contents",
                "h1 fresh",
                "h1 fresh with contents",
                "h2 fresh",
                "h2 fresh with contents",
                "error: o/r#7 kept moving while its diff loaded, so this may not be \
                 its current diff; r tries again",
            ]
        );
        assert_eq!(
            Cache::new(home.path())
                .patch(&item())
                .map(|k| (k.patch.head.oid, k.pairing)),
            Some(("h2".into(), Pairing::Unconfirmed))
        );
    }

    #[test]
    fn a_head_check_that_panics_is_the_loads_error() {
        let home = tempfile::tempdir().unwrap();
        stages(&github("abc"), home.path(), Reuse::Fresh);
        let crashing = Fake {
            head_crash: true,
            ..github("abc")
        };
        let sent = stages(&crashing, home.path(), Reuse::Cached(None));
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 abc",
                "pr o/r#7 abc with contents",
                "error: couldn't check o/r#7 for new commits: \
                 HemLock hit a bug (the fake forge crashed); please report it",
            ]
        );
    }

    #[test]
    fn a_loader_that_panics_answers_with_the_error() {
        let home = tempfile::tempdir().unwrap();
        let forge = std::sync::Arc::new(Fake {
            diff_crash: true,
            ..github("abc")
        });
        let held = super::super::Load::default();
        let (tx, rx) = std::sync::mpsc::channel();
        super::super::start(
            super::super::Job::Load {
                spec: source::Spec {
                    source: source::Source::Pr(item()),
                    paths: Vec::new(),
                },
                cwd: home.path().into(),
                load: held.handle(),
                reuse: Reuse::Fresh,
            },
            forge,
            home.path().into(),
            move |done| tx.send(done).is_ok(),
        );
        let answer = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("an answer");
        let super::super::Done::Loaded { result, .. } = answer else {
            panic!("a load's answer")
        };
        assert_eq!(
            result.unwrap_err(),
            "HemLock hit a bug (the fake forge crashed); please report it"
        );
    }

    #[test]
    fn a_prefetch_keeps_the_patch_unconfirmed_before_the_head_read_after_it() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let forge = github("abc");
        let gh = forge.gate.lock().unwrap();
        std::thread::scope(|s| {
            let prefetch =
                s.spawn(|| prefetch_pr_patch(&item(), head_at("abc"), &forge, home.path()));
            assert!(reaches(&forge, 2), "the diff, then the head read gh holds");
            assert_eq!(
                cache.patch(&item()).map(|k| (k.patch, k.pairing)),
                Some((pr_patch(PATCH, "abc"), Pairing::Unconfirmed))
            );
            drop(gh);
            prefetch.join().unwrap().unwrap();
        });
        assert_eq!(
            cache.patch(&item()).map(|k| k.pairing),
            Some(Pairing::Confirmed)
        );
    }

    #[test]
    fn a_prefetch_fetches_an_unconfirmed_patch_again() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let newer = pr_patch(&PATCH.replace("+fresh", "+newer"), "abc");
        cache
            .store_patch(&item(), &newer, Pairing::Unconfirmed)
            .unwrap();
        let forge = github("abc");
        prefetch_pr_patch(&item(), head_at("abc"), &forge, home.path()).unwrap();
        assert_eq!(calls(&forge)[..2], ["diff", "head"]);
        assert_eq!(
            cache.patch(&item()),
            Some(super::super::cache::KeptPatch {
                patch: pr_patch(PATCH, "abc"),
                pairing: Pairing::Confirmed,
            })
        );
    }

    /// Whether `forge` has been called `count` times within 5 s.
    fn reaches(forge: &Fake, count: usize) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if forge.calls.lock().unwrap().len() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// `item`'s every stage, read with `forge` and the caches under `home`,
    /// from the patch kept at `head`.
    fn staged_at(item: &ItemRef, forge: &Fake, home: &Path, head: &str) -> Vec<String> {
        let mut sent = Vec::new();
        load(
            item,
            forge,
            &Cache::new(home),
            &Reuse::Cached(Some(head.into())),
            &mut |stage| sent.push(stage),
            &|| true,
        );
        summary(&sent)
    }

    #[test]
    fn a_diff_opened_while_its_patch_is_prefetched_paints_from_the_prefetch() {
        // An item of its own: a prefetch is waited on by any load of it.
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 901,
        };
        let home = tempfile::tempdir().unwrap();
        let forge = github("abc");
        let gh = forge.diff_gate.lock().unwrap();
        std::thread::scope(|s| {
            let prefetch =
                s.spawn(|| prefetch_pr_patch(&item, head_at("abc"), &forge, home.path()));
            assert!(reaches(&forge, 1), "the prefetch asked for the diff");
            let opened = s.spawn(|| staged_at(&item, &forge, home.path(), "abc"));
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(calls(&forge), ["diff"], "the diff waits on the prefetch");
            drop(gh);
            prefetch.join().unwrap().unwrap();
            assert_eq!(
                opened.join().unwrap(),
                ["pr o/r#901 abc", "pr o/r#901 abc with contents"]
            );
        });
        let mut calls = calls(&forge);
        calls.sort_unstable();
        assert_eq!(
            calls,
            ["blobs", "diff", "head", "head"],
            "one diff and one blob call, the prefetch's; the diff's own head check"
        );
    }

    #[test]
    fn a_diff_waits_on_a_stalled_prefetch_only_so_long() {
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 902,
        };
        let home = tempfile::tempdir().unwrap();
        let stalled = github("abc");
        let gh = stalled.diff_gate.lock().unwrap();
        std::thread::scope(|s| {
            let prefetch =
                s.spawn(|| prefetch_pr_patch(&item, head_at("abc"), &stalled, home.path()));
            assert!(reaches(&stalled, 1));
            let started = Instant::now();
            let forge = github("abc");
            assert_eq!(
                staged_at(&item, &forge, home.path(), "abc"),
                ["pr o/r#902 abc", "pr o/r#902 abc with contents"]
            );
            let waited = started.elapsed();
            assert!(
                waited >= JOIN_WAIT && waited < JOIN_WAIT + Duration::from_secs(2),
                "{waited:?}"
            );
            assert_eq!(calls(&forge)[..2], ["head", "diff"], "fetched as ever");
            drop(gh);
            let _ = prefetch.join().unwrap();
        });
    }
}

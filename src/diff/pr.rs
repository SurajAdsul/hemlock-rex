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
//! The load ends by saying the patch shown is current; until then the
//! screen says it's being checked and posts nothing.
//!
//! A diff opening while a prefetch of the same PR runs waits for that
//! prefetch rather than fetching the patch too, for at most [`JOIN_WAIT`]
//! in all: for the patch at the head it knows, or at GitHub's head once a
//! head read says GitHub has moved past it, and for that patch to be
//! confirmed. A prefetch starting while a diff of the same PR loads makes
//! no call: the load fetches and keeps the patch itself.

use super::blobs;
use super::cache::{Cache, Pairing};
use super::source::{self, Patch};
use super::{Loaded, Stage};
use crate::forge::{Forge, ItemRef, PrHead, PrPatch};
use crate::panics;
use anyhow::{Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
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

    fn stage(&self, contents: Option<Vec<blobs::Contents>>) -> Stage {
        Stage::Shown(Box::new(Loaded {
            patch: self.patch.clone(),
            contents,
        }))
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

/// A head read under way on a thread of a load's scope.
struct HeadRead<'s> {
    answer: Arc<OnceLock<Result<PrHead, String>>>,
    thread: ScopedJoinHandle<'s, ()>,
}

/// GitHub's head for `item`, read on a thread of `s`; a panic is its error.
/// Its answer wakes a load waiting on a prefetch, which may be waiting for
/// a head GitHub has moved past.
fn read_head<'s>(s: &'s Scope<'s, '_>, item: &'s ItemRef, forge: &'s dyn Forge) -> HeadRead<'s> {
    let answer = Arc::new(OnceLock::new());
    let set = answer.clone();
    let trigger = crate::forge::record::trigger();
    let thread = s.spawn(move || {
        crate::forge::record::set_trigger(trigger);
        let head =
            panics::catch(|| forge.head(item)).and_then(|head| head.map_err(|err| err.to_string()));
        let _ = set.set(head);
        changed();
    });
    HeadRead { answer, thread }
}

impl HeadRead<'_> {
    /// The answer, once it's back.
    fn peek(&self) -> Option<&Result<PrHead, String>> {
        self.answer.get()
    }

    fn join(self) -> Result<PrHead, String> {
        let _ = self.thread.join();
        self.answer
            .get()
            .cloned()
            .unwrap_or_else(|| Err("the head read stopped".to_owned()))
    }
}

/// What a load shows before the patch it fetches lands.
enum Shown {
    Nothing,
    /// A patch at a head GitHub has moved past.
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

/// How sending a patch's contents went.
enum Sent {
    Listening,
    /// The viewer stopped listening.
    Gone,
    /// The forge couldn't send them; the error says so.
    Failed(String),
}

/// Loads `item`'s diff, handing each stage to `send` while `wanted` says
/// the viewer still listens: the patch without contents, then with them,
/// then that it's current. A kept patch that isn't confirmed current gives
/// way to GitHub's patch, in the same stages; a patch at GitHub's head
/// that a prefetch keeps is as good as one fetched. An error ends it.
pub fn load(
    item: &ItemRef,
    forge: &dyn Forge,
    cache: &Cache,
    reuse: &Reuse,
    send: &mut dyn FnMut(Stage),
    wanted: &dyn Fn() -> bool,
) {
    let _loading = Loading::start(cache, item);
    let mut emit = |stage: Stage| {
        if wanted() {
            send(stage);
        }
        wanted()
    };
    let unchecked = |err: String| format!("couldn't check {item} for new commits: {err}");
    let join = Join {
        key: cache.patch_file(item),
        wanted,
        until: Instant::now() + JOIN_WAIT,
    };
    std::thread::scope(|s| {
        // GitHub's head, asked for at once: it decides whether a kept
        // patch is current, and pairs the diff fetched when it isn't.
        let cached = matches!(reuse, Reuse::Cached(_));
        let check = (cached && wanted()).then(|| read_head(s, item, forge));
        let kept = match reuse {
            Reuse::Cached(head) => {
                let head = head.as_deref();
                kept(item, cache, head).or_else(|| {
                    // A prefetch under way keeps it soon, unless GitHub
                    // has moved past it.
                    let moved = || {
                        let github = check.as_ref().and_then(HeadRead::peek);
                        let github = github.and_then(|read| read.as_ref().ok());
                        github
                            .zip(head)
                            .is_some_and(|(github, head)| github.oid != head)
                    };
                    join.wait(|| {
                        moved()
                            || cache
                                .patch(item)
                                .is_some_and(|k| head.is_none_or(|head| head == k.patch.head.oid))
                    });
                    kept(item, cache, head)
                })
            }
            Reuse::Fresh => None,
        };
        // A head read before the next diff is asked for.
        let mut before = None;
        let mut shown = Shown::Nothing;
        // The patch on screen, which needn't be sent again.
        let mut painted = None;
        match (kept, check) {
            (Some(kept), Some(check)) => {
                if !emit(kept.stage(None)) {
                    return;
                }
                // Blobs all on disk cost no call, so they show before the
                // check is back; any GitHub would have to send wait for it.
                let on_disk = blobs::kept_pr(&kept.patch, &cache.blobs(&item.repo));
                let blobs_shown = on_disk.is_some();
                if let Some(contents) = on_disk
                    && !emit(kept.stage(Some(contents)))
                {
                    return;
                }
                let show_blobs = |emit: &mut dyn FnMut(Stage) -> bool| {
                    if blobs_shown {
                        Sent::Listening
                    } else {
                        contents(item, &kept, forge, cache, emit, &join)
                    }
                };
                let head = match check.join() {
                    Ok(head) => head,
                    Err(err) => {
                        let failed = match show_blobs(&mut emit) {
                            Sent::Gone => return,
                            Sent::Listening => unchecked(err),
                            Sent::Failed(files) => both_failed(item, &err, &files),
                        };
                        emit(Stage::Failed(failed));
                        return;
                    }
                };
                if head == kept.raw.head {
                    // A prefetch under way may confirm it meanwhile.
                    let confirmed = kept.pairing == Pairing::Confirmed || {
                        let confirms = || {
                            cache.patch(item).is_some_and(|k| {
                                k.pairing == Pairing::Confirmed && k.patch == kept.raw
                            })
                        };
                        join.wait(confirms);
                        confirms()
                    };
                    if confirmed {
                        let sent = show_blobs(&mut emit);
                        finish(&mut emit, &kept, sent);
                        return;
                    }
                    shown = Shown::Unconfirmed;
                } else {
                    // No wait for a confirmation that can't come: the
                    // diff at GitHub's head is what's wanted now.
                    shown = Shown::Behind;
                }
                before = Some(head);
                painted = Some(kept.raw);
            }
            (None, Some(check)) => match check.join() {
                Ok(head) => before = Some(head),
                Err(err) => {
                    emit(Stage::Failed(err));
                    return;
                }
            },
            _ => {}
        }
        for _ in 0..ATTEMPTS {
            if !wanted() {
                return;
            }
            let head = match before
                .take()
                .map_or_else(|| read_head(s, item, forge).join(), Ok)
            {
                Ok(head) => head,
                Err(err) => {
                    emit(Stage::Failed(err));
                    return;
                }
            };
            // `r` asks for GitHub's patch; otherwise one kept at this head
            // will do, a prefetch's above all.
            let reused = match reuse {
                Reuse::Cached(_) => at_head(item, cache, &head, painted.as_ref(), &join),
                Reuse::Fresh => None,
            };
            let from_github = reused.is_none();
            let fetched = match reused.map_or_else(|| fetch(item, forge, head), Ok) {
                Ok(fetched) => fetched,
                Err(err) => {
                    emit(Stage::Failed(shown.fetch_failed(item, err)));
                    return;
                }
            };
            // Confirmed, and at GitHub's head: current, with no read after.
            let after =
                (fetched.pairing == Pairing::Unconfirmed).then(|| read_head(s, item, forge));
            let listening = if painted.as_ref() == Some(&fetched.raw) {
                wanted()
            } else {
                emit(fetched.stage(None))
            };
            painted = None;
            if from_github {
                // Kept now, so a diff closed at once still paints warm, but
                // unconfirmed: if a commit landed between the head read and
                // the diff, they don't match, and nothing trusts the pair
                // until a head read after the diff agrees.
                let _ = cache.store_patch(item, &fetched.raw, Pairing::Unconfirmed);
            }
            let sent = if listening {
                contents(item, &fetched, forge, cache, &mut emit, &join)
            } else {
                Sent::Gone
            };
            let Some(after) = after else {
                finish(&mut emit, &fetched, sent);
                return;
            };
            // The read after was asked for already, so its answer confirms
            // the patch even once the viewer has gone.
            let after = after.join();
            if after.as_ref().is_ok_and(|head| *head == fetched.raw.head) {
                let _ = cache.store_patch(item, &fetched.raw, Pairing::Confirmed);
                finish(&mut emit, &fetched, sent);
                return;
            }
            match (sent, after) {
                (Sent::Gone, _) => return,
                (Sent::Listening, Err(err)) => {
                    emit(Stage::Failed(unchecked(err)));
                    return;
                }
                (Sent::Failed(files), Err(err)) => {
                    emit(Stage::Failed(both_failed(item, &err, &files)));
                    return;
                }
                // GitHub has moved past the diff shown, whose files no
                // longer matter: the next diff's are loaded.
                (_, Ok(head)) => {
                    before = Some(head);
                    shown = Shown::Behind;
                }
            }
        }
        emit(Stage::Failed(format!(
            "{item} kept moving while its diff loaded, so this may not be its current diff; r tries again"
        )));
    });
}

/// The error for files that couldn't be loaded, `err` being why.
fn files_failed(err: &str) -> String {
    format!("couldn't load the files, so folds don't open ({err}); r tries again")
}

/// The error for a head read after the diff that failed with `err`, when
/// the files couldn't be loaded either.
fn both_failed(item: &ItemRef, err: &str, files: &str) -> String {
    format!(
        "couldn't check {item} for new commits ({err}) or load the files ({files}); r tries again"
    )
}

/// Ends a load whose patch `fetched` is GitHub's current one: says so,
/// then any error its files had.
fn finish(emit: &mut dyn FnMut(Stage) -> bool, fetched: &Fetched, sent: Sent) {
    match sent {
        Sent::Gone => {}
        Sent::Listening => {
            emit(Stage::Current(fetched.patch.hash));
        }
        Sent::Failed(err) => {
            emit(Stage::Current(fetched.patch.hash));
            emit(Stage::Failed(files_failed(&err)));
        }
    }
}

/// The patch kept and confirmed at `head`, GitHub's head just read,
/// waiting for a prefetch under way to confirm it, if it does in time.
/// Never `shown`, the patch on screen being checked: only the diff read
/// again settles that.
fn at_head(
    item: &ItemRef,
    cache: &Cache,
    head: &PrHead,
    shown: Option<&PrPatch>,
    join: &Join,
) -> Option<Fetched> {
    let usable = |patch: &PrPatch| patch.head == *head && Some(patch) != shown;
    join.wait(|| {
        cache
            .patch(item)
            .is_some_and(|k| usable(&k.patch) && k.pairing == Pairing::Confirmed)
    });
    // Only a confirmed pair: an unconfirmed one may be a viewer's whose
    // read after its diff disagreed, its head matching again only because
    // the branch was pushed back, and a head check can't tell. A running
    // prefetch doesn't vouch for it either, since until that prefetch
    // keeps its own pair the slot holds the one from before.
    kept(item, cache, Some(&head.oid))
        .filter(|kept| usable(&kept.raw) && kept.pairing == Pairing::Confirmed)
}

/// Sends `fetched` with its files' contents, unless the viewer has gone,
/// and keeps the blobs it had to fetch. A prefetch of the PR under way
/// keeps them sooner, so it's waited on first.
fn contents(
    item: &ItemRef,
    fetched: &Fetched,
    forge: &dyn Forge,
    cache: &Cache,
    emit: &mut dyn FnMut(Stage) -> bool,
    join: &Join,
) -> Sent {
    join.wait(|| false);
    if !(join.wanted)() {
        return Sent::Gone;
    }
    let kept = cache.blobs(&item.repo);
    let found = blobs::load_pr(&fetched.patch, &item.repo, forge, &kept);
    let listening = emit(fetched.stage(Some(found.contents)));
    let _ = cache.store_blobs(&item.repo, &found.fetched.iter().collect::<Vec<_>>());
    match found.failed {
        Some(err) => Sent::Failed(err),
        None if listening => Sent::Listening,
        None => Sent::Gone,
    }
}

/// What runs in this process, by the file the item's patch is kept in
/// (`Cache::patch_file`), which both write: patch prefetches, so a diff
/// opening meanwhile can wait on one, and diff loads, so a prefetch
/// starting meanwhile leaves the patch to the load. A prefetch starting,
/// keeping a patch or ending wakes every waiter.
struct Running {
    prefetches: Vec<PathBuf>,
    loads: Vec<PathBuf>,
}

static RUNNING: Mutex<Running> = Mutex::new(Running {
    prefetches: Vec::new(),
    loads: Vec::new(),
});
static PREFETCH_CHANGED: Condvar = Condvar::new();

fn running() -> MutexGuard<'static, Running> {
    RUNNING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Wakes every load waiting on a prefetch, to look again. Taking the lock
/// first means none is between looking and waiting, so none misses it.
fn changed() {
    drop(running());
    PREFETCH_CHANGED.notify_all();
}

/// A prefetch of an item, listed while it lives, even through a panic.
struct Prefetch(PathBuf);

impl Prefetch {
    /// `None` while a diff of the item loads. Looking and listing take one
    /// lock, so a load starting at the same moment either is seen here or
    /// sees this prefetch and waits on it.
    fn start(cache: &Cache, item: &ItemRef) -> Option<Prefetch> {
        let key = cache.patch_file(item);
        let mut running = running();
        if running.loads.contains(&key) {
            return None;
        }
        running.prefetches.push(key.clone());
        drop(running);
        PREFETCH_CHANGED.notify_all();
        Some(Prefetch(key))
    }

    /// Wakes the diffs waiting on it, as when it has kept a patch.
    fn kept(&self) {
        changed();
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        let mut running = running();
        if let Some(at) = running.prefetches.iter().position(|key| *key == self.0) {
            running.prefetches.swap_remove(at);
        }
        drop(running);
        PREFETCH_CHANGED.notify_all();
    }
}

/// A diff load of an item, listed while it lives, even through a panic.
struct Loading(PathBuf);

impl Loading {
    fn start(cache: &Cache, item: &ItemRef) -> Loading {
        let key = cache.patch_file(item);
        running().loads.push(key.clone());
        Loading(key)
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        let mut running = running();
        if let Some(at) = running.loads.iter().position(|key| *key == self.0) {
            running.loads.swap_remove(at);
        }
    }
}

/// A diff load's waits on a prefetch of its PR: while the viewer wants the
/// diff, until a shared deadline.
struct Join<'a> {
    key: PathBuf,
    wanted: &'a dyn Fn() -> bool,
    until: Instant,
}

impl Join<'_> {
    /// Waits while a prefetch of the item runs, until `ready` says so.
    fn wait(&self, ready: impl Fn() -> bool) {
        let mut running = running();
        while running.prefetches.contains(&self.key) && !ready() && (self.wanted)() {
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
/// when its diff opens. Makes no call while a diff of the item loads,
/// which fetches and keeps its patch and blobs itself.
pub fn prefetch_pr_patch(
    item: &ItemRef,
    head: PrHead,
    forge: &dyn Forge,
    cache_dir: &Path,
) -> Result<()> {
    let cache = Cache::new(cache_dir);
    let Some(running) = Prefetch::start(&cache, item) else {
        return Ok(());
    };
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

    /// Every stage of `item`'s diff that shows it, fetched fresh.
    pub fn staged(item: &ItemRef, forge: &dyn Forge, cache_dir: &Path) -> Vec<Loaded> {
        let mut all = Vec::new();
        load(
            item,
            forge,
            &Cache::new(cache_dir),
            &Reuse::Fresh,
            &mut |stage| {
                if let Stage::Shown(loaded) = stage {
                    all.push(*loaded);
                }
            },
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
    fn stages(forge: &dyn Forge, cache: &Path, reuse: Reuse) -> Vec<Stage> {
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

    /// The diff a stage shows.
    fn loaded_at(sent: &[Stage], at: usize) -> &Loaded {
        match &sent[at] {
            Stage::Shown(loaded) => loaded,
            other => panic!("stage {at} shows nothing: {other:?}"),
        }
    }

    /// Each stage's review key and whether contents came, that the patch
    /// before it is current, or its error.
    fn summary(sent: &[Stage]) -> Vec<String> {
        sent.iter()
            .map(|stage| match stage {
                Stage::Shown(l) if l.contents.is_some() => format!("{} with contents", l.patch.key),
                Stage::Shown(l) => l.patch.key.clone(),
                Stage::Current(_) => "current".to_owned(),
                Stage::Failed(err) => format!("error: {err}"),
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
            [
                "pr o/r#7 abc123",
                "pr o/r#7 abc123 with contents",
                "current"
            ]
        );
        let loaded = loaded_at(&sent, 1);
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
            [
                "pr o/r#7 old",
                "pr o/r#7 new",
                "pr o/r#7 new with contents",
                "current"
            ]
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
                "current",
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
                "current",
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
            ["pr o/r#7 abc", "pr o/r#7 abc with contents", "current"]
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
        assert!(matches!(sent[0], Stage::Failed(_)));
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
        let contents = loaded_at(&sent, 1).contents.as_ref().unwrap();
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
                "current",
                "error: couldn't load the files, so folds don't open (network error: offline); r tries again",
            ],
            "the diff is current; only its files are missing"
        );
        let contents = loaded_at(&sent, 1).contents.as_ref().unwrap();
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
        assert_eq!(summary(&sent).len(), 3);
        let diff = &loaded_at(&sent, 0).patch.diff;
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
        let contents = loaded_at(&sent, 1).contents.as_ref().unwrap();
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

    /// Each stage's head and the line new.rs adds, that it's current, or
    /// its error.
    fn shown(sent: &[Stage]) -> Vec<String> {
        sent.iter()
            .map(|stage| match stage {
                Stage::Shown(l) => {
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
                Stage::Current(_) => "current".to_owned(),
                Stage::Failed(err) => format!("error: {err}"),
            })
            .collect()
    }

    #[test]
    fn a_patch_closed_before_its_head_was_confirmed_is_fetched_again_from_another_head() {
        let home = tempfile::tempdir().unwrap();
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
        // Forced back to the old head, opened from a page that knew another:
        // the unconfirmed pair kept at GitHub's head is read again, never
        // taken as current on the head check alone.
        let back = github("old");
        let sent = stages(&back, home.path(), Reuse::Cached(Some("other".into())));
        let shown = shown(&sent);
        assert!(calls(&back).contains(&"diff"), "{shown:?}");
        let at = shown
            .iter()
            .position(|s| s == "current")
            .expect("ends current");
        assert!(shown[at - 1].starts_with("old fresh"), "{shown:?}");
    }

    #[test]
    fn a_patch_closed_before_its_head_was_confirmed_is_fetched_again_even_under_a_hung_prefetch() {
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 951,
        };
        let home = tempfile::tempdir().unwrap();
        let mut pushed = github("new");
        pushed.patch = Some(pr_patch(&PATCH.replace("+fresh", "+newer"), "new"));
        pushed.heads.lock().unwrap().extend([head_at("old")]);
        let open = Cell::new(true);
        load(
            &item,
            &pushed,
            &Cache::new(home.path()),
            &Reuse::Fresh,
            &mut |_| open.set(false),
            &|| open.get(),
        );
        // A prefetch of the PR hangs in gh: it vouches for no pair.
        let _hung = Prefetch::start(&Cache::new(home.path()), &item);
        let back = github("old");
        let mut sent = Vec::new();
        load(
            &item,
            &back,
            &Cache::new(home.path()),
            &Reuse::Cached(Some("other".into())),
            &mut |stage| sent.push(stage),
            &|| true,
        );
        let shown = shown(&sent);
        assert!(calls(&back).contains(&"diff"), "{shown:?}");
        let at = shown
            .iter()
            .position(|s| s == "current")
            .expect("ends current");
        assert!(shown[at - 1].starts_with("old fresh"), "{shown:?}");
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
            [
                "old newer",
                "old fresh",
                "old fresh with contents",
                "current"
            ]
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
                "abc fresh with contents",
                "current"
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
            assert_eq!(
                calls(&forge),
                ["diff", "head"],
                "the diff waits on the prefetch, its head check under way"
            );
            drop(gh);
            prefetch.join().unwrap().unwrap();
            assert_eq!(
                opened.join().unwrap(),
                ["pr o/r#901 abc", "pr o/r#901 abc with contents", "current"]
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
                ["pr o/r#902 abc", "pr o/r#902 abc with contents", "current"]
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

    /// `item`'s every stage, read with `forge` and the caches under `home`.
    fn staged_from(item: &ItemRef, forge: &Fake, home: &Path, reuse: Reuse) -> Vec<String> {
        let mut sent = Vec::new();
        load(
            item,
            forge,
            &Cache::new(home),
            &reuse,
            &mut |stage| sent.push(stage),
            &|| true,
        );
        summary(&sent)
    }

    /// Opens `item`'s diff with the patch at `old` kept as `pairing`, while
    /// a prefetch of GitHub's head, `new`, waits on its diff for `stall`.
    /// Its stages, how long it took, and every call made.
    fn opened_behind_a_prefetch(
        number: u64,
        pairing: Pairing,
        stall: Duration,
    ) -> (Vec<String>, Duration, Vec<&'static str>) {
        let item = ItemRef {
            repo: "o/r".parse().unwrap(),
            number,
        };
        let home = tempfile::tempdir().unwrap();
        let old = pr_patch(&PATCH.replace("+fresh", "+older"), "old");
        Cache::new(home.path())
            .store_patch(&item, &old, pairing)
            .unwrap();
        let forge = github("new");
        let gh = forge.diff_gate.lock().unwrap();
        let (sent, took) = std::thread::scope(|s| {
            let prefetch =
                s.spawn(|| prefetch_pr_patch(&item, head_at("new"), &forge, home.path()));
            assert!(reaches(&forge, 1), "the prefetch asked for the diff");
            let started = Instant::now();
            let opened = s.spawn(|| staged_from(&item, &forge, home.path(), Reuse::Cached(None)));
            std::thread::sleep(stall);
            drop(gh);
            let sent = opened.join().unwrap();
            let took = started.elapsed();
            let _ = prefetch.join().unwrap();
            (sent, took)
        });
        let mut calls = calls(&forge);
        calls.sort_unstable();
        (sent, took, calls)
    }

    #[test]
    fn a_kept_patch_behind_github_gives_way_to_the_prefetch_of_the_new_head() {
        for (number, pairing) in [(903, Pairing::Unconfirmed), (904, Pairing::Confirmed)] {
            let (sent, took, calls) =
                opened_behind_a_prefetch(number, pairing, Duration::from_millis(300));
            let at = |head: &str| format!("pr o/r#{number} {head}");
            assert_eq!(
                sent,
                [
                    at("old"),
                    at("new"),
                    format!("{} with contents", at("new")),
                    "current".into()
                ],
                "{pairing:?}"
            );
            assert_eq!(
                calls,
                ["blobs", "diff", "head", "head"],
                "{pairing:?}: one diff and one blob call, the prefetch's; the diff's own head check"
            );
            assert!(
                took < Duration::from_secs(1),
                "{pairing:?}: as soon as the prefetch has it, not after {JOIN_WAIT:?}: {took:?}"
            );
        }
    }

    #[test]
    fn a_kept_patch_behind_github_waits_on_a_stalled_prefetch_only_so_long() {
        let (sent, took, calls) = opened_behind_a_prefetch(
            905,
            Pairing::Unconfirmed,
            JOIN_WAIT + Duration::from_secs(1),
        );
        assert_eq!(
            sent,
            [
                "pr o/r#905 old",
                "pr o/r#905 new",
                "pr o/r#905 new with contents",
                "current"
            ]
        );
        assert!(
            took >= JOIN_WAIT && took < JOIN_WAIT + Duration::from_secs(2),
            "{took:?}"
        );
        assert_eq!(
            calls.iter().filter(|call| **call == "diff").count(),
            2,
            "its own diff, once the wait was up: {calls:?}"
        );
    }

    #[test]
    fn a_diff_opened_at_a_head_github_moved_past_paints_the_patch_kept_at_the_new_one() {
        let home = tempfile::tempdir().unwrap();
        prefetch_pr_patch(&item(), head_at("new"), &github("new"), home.path()).unwrap();
        // The page that opens it was fetched before the push.
        let forge = github("new");
        let sent = stages(&forge, home.path(), Reuse::Cached(Some("old".into())));
        assert_eq!(
            summary(&sent),
            ["pr o/r#7 new", "pr o/r#7 new with contents", "current"]
        );
        assert_eq!(calls(&forge), ["head"], "the head check alone");
    }

    #[test]
    fn files_that_dont_load_from_a_diff_github_moved_past_give_way_to_the_new_diff() {
        let home = tempfile::tempdir().unwrap();
        let mut forge = github("new");
        forge.blobs_fail = true;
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
                "current",
                "error: couldn't load the files, so folds don't open (network error: offline); r tries again",
            ]
        );
    }

    #[test]
    fn files_that_dont_load_and_a_head_that_cant_be_checked_both_say_so() {
        let home = tempfile::tempdir().unwrap();
        let mut forge = github("abc");
        forge.blobs_fail = true;
        forge.heads_then_fail = true;
        forge.heads.lock().unwrap().extend([head_at("abc")]);
        let sent = stages(&forge, home.path(), Reuse::Fresh);
        assert_eq!(
            summary(&sent),
            [
                "pr o/r#7 abc",
                "pr o/r#7 abc with contents",
                "error: couldn't check o/r#7 for new commits (network error: offline) \
                 or load the files (network error: offline); r tries again",
            ],
            "never current"
        );
    }

    #[test]
    fn the_new_head_paints_once_a_prefetch_confirms_it_before_its_blobs_come() {
        let cases = [
            (906, Some(Pairing::Unconfirmed), Reuse::Cached(None)),
            (907, Some(Pairing::Confirmed), Reuse::Cached(None)),
            // The page that opens it was fetched before the push.
            (908, None, Reuse::Cached(Some("old".into()))),
        ];
        for (number, kept, reuse) in cases {
            let item = ItemRef {
                repo: "o/r".parse().unwrap(),
                number,
            };
            let home = tempfile::tempdir().unwrap();
            if let Some(pairing) = kept {
                let old = pr_patch(&PATCH.replace("+fresh", "+older"), "old");
                Cache::new(home.path())
                    .store_patch(&item, &old, pairing)
                    .unwrap();
            }
            let forge = github("new");
            let diff = forge.diff_gate.lock().unwrap();
            let files = forge.blobs_gate.lock().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::scope(|s| {
                let prefetch =
                    s.spawn(|| prefetch_pr_patch(&item, head_at("new"), &forge, home.path()));
                assert!(reaches(&forge, 1), "the prefetch asked for the diff");
                let opened = s.spawn(|| {
                    load(
                        &item,
                        &forge,
                        &Cache::new(home.path()),
                        &reuse,
                        &mut |stage| tx.send(summary(&[stage]).remove(0)).unwrap(),
                        &|| true,
                    );
                });
                let wait = Duration::from_secs(1);
                if kept.is_some() {
                    assert_eq!(rx.recv_timeout(wait), Ok(format!("pr o/r#{number} old")));
                }
                drop(diff);
                assert_eq!(
                    rx.recv_timeout(wait),
                    Ok(format!("pr o/r#{number} new")),
                    "{kept:?}: painted while the prefetch's blobs are out"
                );
                drop(files);
                opened.join().unwrap();
                prefetch.join().unwrap().unwrap();
            });
            assert_eq!(
                rx.try_iter().collect::<Vec<_>>(),
                [
                    format!("pr o/r#{number} new with contents"),
                    "current".into()
                ]
            );
        }
    }
}

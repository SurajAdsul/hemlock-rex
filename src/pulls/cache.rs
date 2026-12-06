//! What the viewer paints before gh answers: the last listing of each scope,
//! state and kind, and each PR or issue page's parts. A cache file that's
//! missing, unreadable or from another version is no cache. Every file has
//! one kind of writer (a listing's fetch, or one part's fetch for one item),
//! and page parts are written one at a time, only by a fetch of the item's
//! current epoch (`Disk`).

use crate::forge::{
    CheckGroup, Detail, ItemRef, ItemState, JobLog, JobRun, Kind, Listing, Scope, Thread,
};
use crate::paths::write_atomic;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// `<cache>/pulls/repo-<owner>--<name>-open-prs.json`,
/// `queue-closed-issues.json`. GitHub owners can't contain `--`, so the
/// name is unambiguous.
fn path(cache: &Path, scope: &Scope, state: ItemState, kind: Kind) -> PathBuf {
    let scope = match scope {
        Scope::Repo(repo) => format!("repo-{}--{}", repo.owner(), repo.name()),
        Scope::Queue => "queue".to_owned(),
    };
    let state = match state {
        ItemState::Open => "open",
        ItemState::Closed => "closed",
    };
    let kind = match kind {
        Kind::Prs => "prs",
        Kind::Issues => "issues",
    };
    cache
        .join("pulls")
        .join(format!("{scope}-{state}-{kind}.json"))
}

pub fn load(cache: &Path, scope: &Scope, state: ItemState, kind: Kind) -> Option<Listing> {
    let bytes = std::fs::read(path(cache, scope, state, kind)).ok()?;
    let listing: Listing = serde_json::from_slice(&bytes).ok()?;
    (listing.scope == *scope && listing.state == state && listing.kind() == kind).then_some(listing)
}

/// Titles of private repos' PRs are in here, so only this user can read it.
pub fn store(cache: &Path, listing: &Listing) -> Result<()> {
    let file = path(cache, &listing.scope, listing.state, listing.kind());
    write_private(&file, &serde_json::to_vec(listing)?)
}

/// Writes `file` atomically, its folders made readable by this user only:
/// private repos' titles and code end up in the cache.
fn write_private(file: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = file.parent().context("a cache file has a directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    write_atomic(file, bytes)
}

/// A finished job's log file. Bump `LOG_VERSION` when what a log means
/// changes without its shape changing.
#[derive(Serialize, Deserialize)]
struct LogFile<L> {
    version: u32,
    job: u64,
    log: L,
}

const LOG_VERSION: u32 = 1;

/// Disk the kept logs may take; the oldest go past it.
const LOGS_BYTES: u64 = 32 << 20;

/// `<cache>/pulls/logs/<job id>.json`: GitHub's job ids are unique across
/// repos.
fn log_path(cache: &Path, job: u64) -> PathBuf {
    cache.join("pulls").join("logs").join(format!("{job}.json"))
}

/// The log kept for a finished job: it never changes once GitHub has it.
pub fn load_log(cache: &Path, job: u64) -> Option<JobLog> {
    let bytes = std::fs::read(log_path(cache, job)).ok()?;
    let file: LogFile<JobLog> = serde_json::from_slice(&bytes).ok()?;
    (file.version == LOG_VERSION && file.job == job).then_some(file.log)
}

/// Keeps a job's log, then drops the oldest logs past [`LOGS_BYTES`].
/// GitHub serves a job's log only once the job is done, so any log it
/// gave is final. Private repos' logs end up here, so only this user can
/// read them.
pub fn store_log(cache: &Path, job: u64, log: &JobLog) -> Result<()> {
    let file = LogFile {
        version: LOG_VERSION,
        job,
        log,
    };
    let path = log_path(cache, job);
    write_private(&path, &serde_json::to_vec(&file)?)?;
    if let Some(dir) = path.parent() {
        prune_bytes(dir, LOGS_BYTES);
    }
    Ok(())
}

/// `<cache>/pulls/runs/<job id>.json`: a finished job's state and steps.
fn run_path(cache: &Path, job: u64) -> PathBuf {
    cache.join("pulls").join("runs").join(format!("{job}.json"))
}

/// The steps kept for a finished job: they never change once it's done
/// (a re-run is a job of its own id).
pub fn load_run(cache: &Path, job: u64) -> Option<JobRun> {
    let bytes = std::fs::read(run_path(cache, job)).ok()?;
    let file: LogFile<JobRun> = serde_json::from_slice(&bytes).ok()?;
    (file.version == LOG_VERSION && file.job == job).then_some(file.log)
}

/// Keeps a finished job's steps beside its log, pruned the same way.
pub fn store_run(cache: &Path, job: u64, run: &JobRun) -> Result<()> {
    let file = LogFile {
        version: LOG_VERSION,
        job,
        log: run,
    };
    let path = run_path(cache, job);
    write_private(&path, &serde_json::to_vec(&file)?)?;
    if let Some(dir) = path.parent() {
        prune_bytes(dir, LOGS_BYTES);
    }
    Ok(())
}

/// Deletes the least recently written files in `dir` until the rest fit
/// in `bound` bytes.
fn prune_bytes(dir: &Path, bound: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            Some((meta.modified().ok()?, meta.len(), e.path()))
        })
        .collect();
    files.sort_by_key(|(modified, ..)| std::cmp::Reverse(*modified));
    let mut used = 0;
    for (_, len, path) in files {
        used += len;
        if used > bound {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One fetch a page's first screen waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Detail,
    Threads,
    Checks,
}

impl Part {
    fn file(self) -> &'static str {
        match self {
            Part::Detail => "detail.json",
            Part::Threads => "threads.json",
            Part::Checks => "checks.json",
        }
    }
}

/// What one part's fetch brought.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartData {
    Detail(Box<Detail>),
    Threads(Vec<Thread>),
    Checks(Vec<CheckGroup>),
}

impl PartData {
    pub fn part(&self) -> Part {
        match self {
            PartData::Detail(_) => Part::Detail,
            PartData::Threads(_) => Part::Threads,
            PartData::Checks(_) => Part::Checks,
        }
    }
}

/// A part as fetched earlier, painted while a fresh one loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub fetched: jiff::Timestamp,
    pub data: PartData,
}

/// A part's file. Bump `PAGE_VERSION` when what a part means changes
/// without its shape changing; a shape change already fails to parse.
#[derive(Serialize, Deserialize)]
struct PageFile<D> {
    version: u32,
    item: ItemRef,
    fetched: jiff::Timestamp,
    data: D,
}

const PAGE_VERSION: u32 = 1;

/// Pages kept on disk: the most recently fetched, by item.
const PAGES_KEPT: usize = 300;

/// Prune the pages on disk after this many stores (and on the first).
const PRUNE_EVERY: usize = 32;

/// Parts kept in memory, so a page opened again this run doesn't read disk.
const PARTS_IN_MEMORY: usize = 192;

fn pages_dir(cache: &Path) -> PathBuf {
    cache.join("pulls").join("pages")
}

/// The one key an item has here. GitHub matches owners and names in any
/// case and so does the Mac's disk, so `CLI/cli#7` and `cli/cli#7` must be
/// one page, not two copies that forgetting one leaves the other of.
pub fn key(item: &ItemRef) -> ItemRef {
    ItemRef {
        repo: item.repo.lowercase(),
        number: item.number,
    }
}

/// `<cache>/pulls/pages/<owner>--<name>--<number>/`, one folder per item so
/// pruning and forgetting take an item's parts together.
fn page_dir(cache: &Path, item: &ItemRef) -> PathBuf {
    let item = key(item);
    pages_dir(cache).join(format!(
        "{}--{}--{}",
        item.repo.owner(),
        item.repo.name(),
        item.number
    ))
}

fn load_part(cache: &Path, item: &ItemRef, part: Part) -> Option<Saved> {
    let bytes = std::fs::read(page_dir(cache, item).join(part.file())).ok()?;
    let file: PageFile<PartData> = serde_json::from_slice(&bytes).ok()?;
    (file.version == PAGE_VERSION && key(&file.item) == key(item) && file.data.part() == part)
        .then_some(Saved {
            fetched: file.fetched,
            data: file.data,
        })
}

/// Which generation of an item's page is current. An action on the item,
/// or `R` asking for the current copy, starts the next, and what a fetch
/// from an earlier one brings is stale: it is neither kept nor shown.
pub type Epoch = u64;

/// The pages on disk, shared by the UI thread and the fetch threads that
/// save what they brought. One lock holds the items' epochs and every write
/// and removal of a page's folder, so a fetch that went stale can't write
/// after its item was forgotten, and pruning can't remove a folder while a
/// part is being written into it.
#[derive(Clone)]
pub struct Disk {
    cache: PathBuf,
    epochs: Arc<Mutex<HashMap<ItemRef, Epoch>>>,
}

static STORES: AtomicUsize = AtomicUsize::new(0);

impl Disk {
    fn epochs(&self) -> MutexGuard<'_, HashMap<ItemRef, Epoch>> {
        // The map is never left half-changed, so a panic elsewhere while
        // holding it doesn't spoil it.
        self.epochs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Saves a part a fetch from `epoch` brought, unless the item has moved
    /// on since. Runs on the fetch's thread.
    pub fn save(
        &self,
        item: &ItemRef,
        epoch: Epoch,
        fetched: jiff::Timestamp,
        data: &PartData,
    ) -> Result<()> {
        let file = PageFile {
            version: PAGE_VERSION,
            item: item.clone(),
            fetched,
            data,
        };
        let bytes = serde_json::to_vec(&file)?;
        let path = page_dir(&self.cache, item).join(data.part().file());
        {
            let epochs = self.epochs();
            if epochs.get(&key(item)).copied().unwrap_or_default() != epoch {
                return Ok(());
            }
            write_private(&path, &bytes)?;
        }
        if STORES
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(PRUNE_EVERY)
        {
            self.prune(PAGES_KEPT);
        }
        Ok(())
    }

    /// Keeps the `keep` pages written most recently and deletes the rest.
    /// A page written to after the folders were listed may still go: that
    /// costs its next open the instant paint, nothing more.
    fn prune(&self, keep: usize) {
        let Ok(entries) = std::fs::read_dir(pages_dir(&self.cache)) else {
            return;
        };
        let mut pages: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok().filter(|m| m.is_dir())?;
                Some((meta.modified().ok()?, e.path()))
            })
            .collect();
        if pages.len() <= keep {
            return;
        }
        pages.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
        for (_, dir) in &pages[keep..] {
            let _epochs = self.epochs();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Saves a part as a fetch of the item's first epoch would, for tests that
/// start with a saved page.
#[cfg(test)]
pub fn store_part(
    cache: &Path,
    item: &ItemRef,
    fetched: jiff::Timestamp,
    data: &PartData,
) -> Result<()> {
    Pages::new(cache).disk.save(item, 0, fetched, data)
}

/// Pages' parts in memory, read from disk the first time they're asked
/// for. Saved here on the UI thread as fetches land; the fetch's own thread
/// writes the disk.
pub struct Pages {
    disk: Disk,
    memory: HashMap<(ItemRef, Part), Saved>,
    /// When each item's current epoch began here, by its key: a copy
    /// another HemLock fetched before then may predate an action or `R`.
    renewed: HashMap<ItemRef, jiff::Timestamp>,
}

impl Pages {
    pub fn new(cache: &Path) -> Pages {
        Pages {
            disk: Disk {
                cache: cache.to_owned(),
                epochs: Arc::default(),
            },
            memory: HashMap::new(),
            renewed: HashMap::new(),
        }
    }

    /// For a fetch thread to save what it brings.
    pub fn disk(&self) -> Disk {
        self.disk.clone()
    }

    /// The generation of `item`'s page a fetch started now belongs to.
    pub fn epoch(&self, item: &ItemRef) -> Epoch {
        self.disk
            .epochs()
            .get(&key(item))
            .copied()
            .unwrap_or_default()
    }

    /// Starts the next generation of `item`'s page: fetches already running
    /// are stale. The copies kept stay, as the last known.
    pub fn renew(&mut self, item: &ItemRef) {
        *self.disk.epochs().entry(key(item)).or_default() += 1;
        self.renewed.insert(key(item), crate::clock::now());
    }

    /// Starts the next generation and drops every copy of `item`'s page,
    /// as after an action changed it.
    pub fn forget(&mut self, item: &ItemRef) {
        let item = key(item);
        self.memory.retain(|(have, _), _| *have != item);
        self.renewed.insert(item.clone(), crate::clock::now());
        let mut epochs = self.disk.epochs();
        *epochs.entry(item.clone()).or_default() += 1;
        let _ = std::fs::remove_dir_all(page_dir(&self.disk.cache, &item));
    }

    /// The last copy of `item`'s `part`: this run's, else the disk's.
    pub fn get(&mut self, item: &ItemRef, part: Part) -> Option<Saved> {
        let key = (key(item), part);
        if let Some(saved) = self.memory.get(&key) {
            return Some(saved.clone());
        }
        let saved = load_part(&self.disk.cache, item, part)?;
        self.keep(key, saved.clone());
        Some(saved)
    }

    /// Keeps what a fetch of the current epoch brought, for the next open.
    pub fn remember(&mut self, item: &ItemRef, fetched: jiff::Timestamp, data: PartData) {
        self.keep((key(item), data.part()), Saved { fetched, data });
    }

    fn keep(&mut self, key: (ItemRef, Part), saved: Saved) {
        self.memory.insert(key, saved);
        if self.memory.len() > PARTS_IN_MEMORY {
            let oldest = self
                .memory
                .iter()
                .min_by_key(|(_, saved)| saved.fetched)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.memory.remove(&oldest);
            }
        }
    }

    /// Whether a copy of `item`'s `part` fetched within `within` of `now`
    /// is at hand: the one in memory, else one on disk, which another
    /// HemLock on the same home may have just fetched. A disk copy counts
    /// only if its fetch began in the item's current epoch here, so one
    /// from before an action or `R` doesn't, and is taken into memory so
    /// the page paints from it.
    pub fn fresh(
        &mut self,
        item: &ItemRef,
        part: Part,
        now: jiff::Timestamp,
        within: jiff::SignedDuration,
    ) -> bool {
        let young = |saved: &Saved| now.duration_since(saved.fetched) < within;
        let key = (key(item), part);
        if self.memory.get(&key).is_some_and(young) {
            return true;
        }
        let renewed = self.renewed.get(&key.0).copied();
        let Some(saved) = load_part(&self.disk.cache, item, part)
            .filter(|saved| young(saved) && renewed.is_none_or(|at| saved.fetched >= at))
        else {
            return false;
        };
        self.keep(key, saved);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::{Forge, Rows};
    use crate::pulls::section::tests::row;

    fn listing(scope: Scope, state: ItemState, kind: Kind) -> Listing {
        Listing {
            scope,
            state,
            rows: match kind {
                Kind::Prs => Rows::Prs(vec![row(7)]),
                Kind::Issues => Rows::Issues(vec![]),
            },
            quick: false,
            fetched: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
            warning: None,
        }
    }

    #[test]
    fn keeps_one_listing_per_scope_state_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        let cli = Scope::Repo("cli/cli".parse().unwrap());
        assert_eq!(load(dir.path(), &cli, ItemState::Open, Kind::Prs), None);

        let open = listing(cli.clone(), ItemState::Open, Kind::Prs);
        store(dir.path(), &open).unwrap();
        let queue = listing(Scope::Queue, ItemState::Closed, Kind::Prs);
        store(dir.path(), &queue).unwrap();

        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Prs),
            Some(open.clone())
        );
        assert_eq!(
            load(dir.path(), &Scope::Queue, ItemState::Closed, Kind::Prs),
            Some(queue)
        );
        assert_eq!(load(dir.path(), &cli, ItemState::Closed, Kind::Prs), None);
        let other = Scope::Repo("cli/go-gh".parse().unwrap());
        assert_eq!(load(dir.path(), &other, ItemState::Open, Kind::Prs), None);

        assert_eq!(load(dir.path(), &cli, ItemState::Open, Kind::Issues), None);
        let issues = listing(cli.clone(), ItemState::Open, Kind::Issues);
        store(dir.path(), &issues).unwrap();
        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Issues),
            Some(issues)
        );
        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Prs),
            Some(open),
            "kept"
        );
    }

    #[test]
    fn an_unreadable_cache_is_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), &Scope::Queue, ItemState::Open, Kind::Prs);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(
            load(dir.path(), &Scope::Queue, ItemState::Open, Kind::Prs),
            None
        );
    }

    fn item(number: u64) -> ItemRef {
        ItemRef {
            repo: "cli/cli".parse().unwrap(),
            number,
        }
    }

    fn at(second: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_700_000_000 + second).unwrap()
    }

    fn checks(name: &str) -> PartData {
        PartData::Checks(vec![CheckGroup {
            name: name.to_owned(),
            run: Some(1),
            number: None,
            attempt: None,
            commit: "abc".to_owned(),
            jobs: vec![],
        }])
    }

    #[test]
    fn a_stored_part_comes_back_in_a_later_run_and_nothing_else_does() {
        let dir = tempfile::tempdir().unwrap();
        let detail = crate::forge::github::GitHub::with(crate::forge::github::gh::Gh::with(
            Box::new(std::sync::Arc::new(
                crate::forge::github::gh::fixture::Replay::file("detail-pr.json"),
            )),
        ))
        .detail(&item(15111))
        .unwrap()
        .0;
        store_part(
            dir.path(),
            &item(15111),
            at(1),
            &PartData::Detail(Box::new(detail.clone())),
        )
        .unwrap();
        store_part(dir.path(), &item(15111), at(2), &checks("ci")).unwrap();

        let mut later = Pages::new(dir.path());
        assert_eq!(
            later.get(&item(15111), Part::Detail),
            Some(Saved {
                fetched: at(1),
                data: PartData::Detail(Box::new(detail)),
            })
        );
        assert_eq!(
            later.get(&item(15111), Part::Checks),
            Some(Saved {
                fetched: at(2),
                data: checks("ci"),
            })
        );
        assert_eq!(later.get(&item(15111), Part::Threads), None);
        assert_eq!(later.get(&item(1), Part::Detail), None);
    }

    #[test]
    fn page_folders_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        store_part(dir.path(), &item(7), at(0), &checks("ci")).unwrap();
        for folder in [pages_dir(dir.path()), page_dir(dir.path(), &item(7))] {
            let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
        }
    }

    fn job_log(text: &str) -> JobLog {
        JobLog::parse(format!("2026-12-04T19:41:09.2266835Z {text}\n").as_bytes())
    }

    #[test]
    fn a_kept_log_comes_back_privately_and_a_bad_one_is_no_cache() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_log(dir.path(), 7), None);
        store_log(dir.path(), 7, &job_log("##[error]boom")).unwrap();
        assert_eq!(load_log(dir.path(), 7), Some(job_log("##[error]boom")));
        assert_eq!(load_log(dir.path(), 8), None);
        let folder = log_path(dir.path(), 7).parent().unwrap().to_owned();
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        let write = |version: u32, job: u64| {
            let file = LogFile {
                version,
                job,
                log: job_log("ok"),
            };
            std::fs::write(log_path(dir.path(), 7), serde_json::to_vec(&file).unwrap()).unwrap();
        };
        write(LOG_VERSION + 1, 7);
        assert_eq!(load_log(dir.path(), 7), None, "another version");
        write(LOG_VERSION, 8);
        assert_eq!(load_log(dir.path(), 7), None, "another job's");
        std::fs::write(log_path(dir.path(), 7), "{ not json").unwrap();
        assert_eq!(load_log(dir.path(), 7), None, "corrupt");
    }

    #[test]
    fn kept_logs_past_their_bound_lose_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("logs");
        std::fs::create_dir_all(&folder).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for (name, age) in [("1.json", 3), ("2.json", 2), ("3.json", 1)] {
            let path = folder.join(name);
            std::fs::write(&path, vec![b'x'; 100]).unwrap();
            let when = old + std::time::Duration::from_secs(10 * (3 - age));
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
        prune_bytes(&folder, 250);
        let mut left: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["2.json", "3.json"]);
    }

    #[test]
    fn a_corrupt_misplaced_or_old_part_is_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let file = page_dir(dir.path(), &item(7)).join(Part::Checks.file());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let write = |version: u32, of: u64, data: &PartData| {
            let page = PageFile {
                version,
                item: item(of),
                fetched: at(0),
                data,
            };
            std::fs::write(&file, serde_json::to_vec(&page).unwrap()).unwrap();
        };
        let miss = || Pages::new(dir.path()).get(&item(7), Part::Checks);

        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(miss(), None, "corrupt");
        write(PAGE_VERSION + 1, 7, &checks("ci"));
        assert_eq!(miss(), None, "another version");
        write(PAGE_VERSION, 8, &checks("ci"));
        assert_eq!(miss(), None, "another item's");
        write(PAGE_VERSION, 7, &PartData::Threads(vec![]));
        assert_eq!(miss(), None, "another part's");
        write(PAGE_VERSION, 7, &checks("ci"));
        assert!(miss().is_some());
    }

    #[test]
    fn forgetting_an_item_drops_it_from_memory_and_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut pages = Pages::new(dir.path());
        store_part(dir.path(), &item(7), at(0), &checks("ci")).unwrap();
        pages.remember(&item(7), at(0), checks("ci"));
        pages.remember(&item(8), at(0), checks("other"));

        pages.forget(&item(7));
        assert_eq!(pages.get(&item(7), Part::Checks), None);
        assert_eq!(Pages::new(dir.path()).get(&item(7), Part::Checks), None);
        assert!(pages.get(&item(8), Part::Checks).is_some(), "kept");
    }

    #[test]
    fn freshness_is_the_memory_copys_age() {
        let dir = tempfile::tempdir().unwrap();
        let mut pages = Pages::new(dir.path());
        let thirty = jiff::SignedDuration::from_secs(30);
        assert!(!pages.fresh(&item(7), Part::Checks, at(0), thirty));
        pages.remember(&item(7), at(0), checks("ci"));
        assert!(pages.fresh(&item(7), Part::Checks, at(29), thirty));
        assert!(!pages.fresh(&item(7), Part::Checks, at(30), thirty));
        assert!(!pages.fresh(&item(7), Part::Detail, at(1), thirty));
    }

    #[test]
    fn another_hemlocks_young_copy_on_disk_is_fresh_and_taken_into_memory() {
        let dir = tempfile::tempdir().unwrap();
        let thirty = jiff::SignedDuration::from_secs(30);
        let mut pages = Pages::new(dir.path());
        pages.remember(&item(7), at(0), checks("mine"));
        store_part(dir.path(), &item(7), at(40), &checks("theirs")).unwrap();
        assert!(
            !pages.fresh(&item(7), Part::Checks, at(70), thirty),
            "30 s old"
        );
        assert!(pages.fresh(&item(7), Part::Checks, at(69), thirty));
        std::fs::remove_dir_all(page_dir(dir.path(), &item(7))).unwrap();
        assert_eq!(
            pages.get(&item(7), Part::Checks).map(|s| s.data),
            Some(checks("theirs")),
            "the page paints from it"
        );
    }

    #[test]
    fn a_copy_on_disk_from_before_a_renew_here_isnt_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let thirty = jiff::SignedDuration::from_secs(30);
        for start_over in [Pages::renew, Pages::forget] {
            let mut pages = Pages::new(dir.path());
            crate::clock::set(at(10));
            start_over(&mut pages, &item(7));
            store_part(dir.path(), &item(7), at(9), &checks("before")).unwrap();
            assert!(!pages.fresh(&item(7), Part::Checks, at(12), thirty));
            store_part(dir.path(), &item(7), at(10), &checks("after")).unwrap();
            assert!(pages.fresh(&item(7), Part::Checks, at(12), thirty));
        }
    }

    #[test]
    fn memory_keeps_the_most_recently_fetched_parts() {
        let dir = tempfile::tempdir().unwrap();
        let mut pages = Pages::new(dir.path());
        for n in 0..=PARTS_IN_MEMORY as u64 {
            pages.remember(&item(n), at(n as i64), checks("ci"));
        }
        assert_eq!(pages.memory.len(), PARTS_IN_MEMORY);
        assert_eq!(pages.get(&item(0), Part::Checks), None, "the oldest went");
        assert!(
            pages
                .get(&item(PARTS_IN_MEMORY as u64), Part::Checks)
                .is_some()
        );
    }

    #[test]
    fn pruning_keeps_the_pages_written_last() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            store_part(dir.path(), &item(n), at(0), &checks("ci")).unwrap();
            let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + n);
            std::fs::File::open(page_dir(dir.path(), &item(n)))
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
        Pages::new(dir.path()).disk.prune(3);
        let left: Vec<bool> = (0..5)
            .map(|n| page_dir(dir.path(), &item(n)).exists())
            .collect();
        assert_eq!(left, [false, false, true, true, true]);
    }

    #[test]
    fn an_item_is_one_page_whatever_case_its_repo_is_spelled_in() {
        let dir = tempfile::tempdir().unwrap();
        let upper = ItemRef {
            repo: "CLI/Cli".parse().unwrap(),
            number: 7,
        };
        let mut pages = Pages::new(dir.path());
        pages.remember(&item(7), at(0), checks("memory"));
        store_part(dir.path(), &upper, at(0), &checks("disk")).unwrap();
        assert_eq!(
            pages.get(&upper, Part::Checks).map(|s| s.data),
            Some(checks("memory"))
        );
        assert_eq!(
            Pages::new(dir.path())
                .get(&item(7), Part::Checks)
                .map(|s| s.data),
            Some(checks("disk"))
        );

        let epoch = pages.epoch(&item(7));
        pages.forget(&upper);
        assert_eq!(pages.get(&item(7), Part::Checks), None);
        assert_eq!(Pages::new(dir.path()).get(&item(7), Part::Checks), None);
        assert_ne!(pages.epoch(&item(7)), epoch, "a fetch of either is stale");
    }

    #[test]
    fn a_stale_fetch_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut pages = Pages::new(dir.path());
        let started = pages.epoch(&item(7));
        pages.renew(&item(7));
        pages
            .disk()
            .save(&item(7), started, at(0), &checks("ci"))
            .unwrap();
        assert_eq!(Pages::new(dir.path()).get(&item(7), Part::Checks), None);
        let now = pages.epoch(&item(7));
        pages
            .disk()
            .save(&item(7), now, at(0), &checks("ci"))
            .unwrap();
        assert!(Pages::new(dir.path()).get(&item(7), Part::Checks).is_some());
    }

    #[test]
    fn pruning_while_parts_are_written_costs_misses_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let pages = Pages::new(dir.path());
        let (disk, pruner) = (pages.disk(), pages.disk());
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop = done.clone();
        let pruning = std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                pruner.prune(0);
            }
        });
        for round in 0..100 {
            for n in 0..4 {
                disk.save(&item(n), 0, at(round), &checks("ci")).unwrap();
                let got = Pages::new(dir.path()).get(&item(n), Part::Checks);
                assert!(
                    got.as_ref().is_none_or(|s| s.data == checks("ci")),
                    "{got:?}"
                );
            }
        }
        done.store(true, Ordering::Relaxed);
        pruning.join().unwrap();
    }

    #[test]
    fn repo_names_with_dashes_get_their_own_files() {
        let a = Scope::Repo("a-b/c".parse().unwrap());
        let b = Scope::Repo("a/b-c".parse().unwrap());
        assert_ne!(
            path(Path::new("/c"), &a, ItemState::Open, Kind::Prs),
            path(Path::new("/c"), &b, ItemState::Open, Kind::Prs)
        );
    }
}

//! Disk caches for PR diffs, under `<cache>/diff/`: each PR's patch at the
//! head it was fetched at, painted before GitHub is asked whether the head
//! moved, and marked confirmed once a head read after the diff agreed;
//! and blob texts by id, which never change, so a hit is never checked
//! again. A missing, unreadable, truncated or old-version file is
//! a miss. Each cache is bounded in bytes of disk; a hit marks its file
//! used, and pruning removes the least recently used files. Both hold
//! private repos' code, so only this user can read them.

use crate::forge::{Blob, ItemRef, PrHead, PrPatch, RepoId};
use crate::paths::write_atomic;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Patches kept at most, in bytes; a 250-file PR's patch is about 1 MB.
const PATCH_BYTES: u64 = 64 << 20;
/// Blob texts kept at most, in bytes.
const BLOB_BYTES: u64 = 256 << 20;
/// Bumped when a file's format, or what a blob's `none` means, changes.
const VERSION: u32 = 1;
/// The running estimate of a cache folder's size, in bytes of disk.
const USAGE: &str = ".usage";
/// The disk block a file's size is rounded up to in the estimate.
const BLOCK: u64 = 4096;

pub struct Cache {
    dir: PathBuf,
}

/// Whether a kept patch's head was read again after its diff, and agreed.
/// Only then is the pair known to match: the head is read before the diff,
/// so a commit landing in between pairs a newer diff with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Pairing {
    Confirmed,
    #[default]
    Unconfirmed,
}

/// A PR's patch as kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptPatch {
    pub patch: PrPatch,
    pub pairing: Pairing,
}

/// A patch file: the PR it's of, its head, GitHub's patch text, and
/// whether the two are known to match. A file from before `pairing` was
/// kept reads as unconfirmed.
#[derive(Serialize, Deserialize)]
struct PatchFile {
    version: u32,
    repo: String,
    number: u64,
    head: String,
    branch: String,
    base: String,
    diff: String,
    #[serde(default)]
    pairing: Pairing,
}

impl Cache {
    /// The caches under `cache`, HemLock's cache folder.
    pub fn new(cache: &Path) -> Cache {
        Cache {
            dir: cache.join("diff"),
        }
    }

    /// `pr/<owner>--<name>--<number>.json`, in lower case, as GitHub
    /// matches names in any case: one patch per PR, the last fetched, since
    /// an older head's diff is rarely opened again. GitHub owners can't
    /// contain `--`, so the name is unambiguous.
    pub(super) fn patch_file(&self, item: &ItemRef) -> PathBuf {
        let repo = item.repo.lowercase();
        self.dir.join("pr").join(format!(
            "{}--{}--{}.json",
            repo.owner(),
            repo.name(),
            item.number
        ))
    }

    /// `item`'s patch as last kept, whatever head it ends at.
    pub fn patch(&self, item: &ItemRef) -> Option<KeptPatch> {
        let path = self.patch_file(item);
        let bytes = std::fs::read(&path).ok()?;
        let file: PatchFile = serde_json::from_slice(&bytes).ok()?;
        let ours = file.version == VERSION
            && file.repo.eq_ignore_ascii_case(&item.repo.to_string())
            && file.number == item.number;
        if ours {
            touch(&path);
        }
        ours.then_some(KeptPatch {
            patch: PrPatch {
                diff: file.diff,
                head: PrHead {
                    oid: file.head,
                    branch: file.branch,
                    base: file.base,
                },
            },
            pairing: file.pairing,
        })
    }

    /// Drops `item`'s kept patch, as when it no longer reads.
    pub fn forget_patch(&self, item: &ItemRef) {
        let _ = std::fs::remove_file(self.patch_file(item));
    }

    /// Keeps `patch` as `item`'s, unless it alone would take more than a
    /// quarter of the cache.
    pub fn store_patch(&self, item: &ItemRef, patch: &PrPatch, pairing: Pairing) -> Result<()> {
        let file = PatchFile {
            version: VERSION,
            repo: item.repo.to_string(),
            number: item.number,
            head: patch.head.oid.clone(),
            branch: patch.head.branch.clone(),
            base: patch.head.base.clone(),
            diff: patch.diff.clone(),
            pairing,
        };
        let bytes = serde_json::to_vec(&file)?;
        if on_disk(bytes.len()) > PATCH_BYTES / 4 {
            return Ok(());
        }
        let dir = self.dir.join("pr");
        private_dir(&dir)?;
        write_atomic(&self.patch_file(item), &bytes)?;
        grew(&dir, PATCH_BYTES, on_disk(bytes.len()));
        Ok(())
    }

    /// `blobs/<owner>--<name>/`, in lower case: a fork's blobs are kept
    /// apart from its parent's, so an id abbreviated in one repo can't
    /// match a blob of another.
    fn blob_dir(&self, repo: &RepoId) -> PathBuf {
        let repo = repo.lowercase();
        self.dir
            .join("blobs")
            .join(format!("{}--{}", repo.owner(), repo.name()))
    }

    /// The blobs kept for `repo`, listed once so each lookup is a search.
    pub fn blobs(&self, repo: &RepoId) -> Blobs {
        let dir = self.blob_dir(repo);
        let mut oids: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| is_oid(name))
            .collect();
        oids.sort_unstable();
        Blobs { dir, oids }
    }

    /// Keeps `blobs` of `repo`, each in a file named by its full id. One
    /// that can't be written doesn't stop the rest; the first failure is
    /// returned once they're all tried.
    pub fn store_blobs(&self, repo: &RepoId, blobs: &[&Blob]) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let dir = self.blob_dir(repo);
        private_dir(&dir)?;
        let mut first_err = None;
        let mut written = 0;
        for blob in blobs.iter().filter(|b| is_oid(&b.oid)) {
            let bytes = encode(blob.text.as_deref());
            match write_atomic(&dir.join(&blob.oid), &bytes) {
                Ok(()) => written += on_disk(bytes.len()),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }
        grew(&self.dir.join("blobs"), BLOB_BYTES, written);
        first_err.map_or(Ok(()), Err)
    }
}

/// The blobs kept for one repo.
pub struct Blobs {
    dir: PathBuf,
    /// Full ids, sorted.
    oids: Vec<String>,
}

impl Blobs {
    /// The blob `id` abbreviates, if exactly one kept blob starts with it
    /// and its file reads back whole.
    pub fn get(&self, id: &str) -> Option<Blob> {
        if !is_oid(id) {
            return None;
        }
        let at = self.oids.partition_point(|oid| oid.as_str() < id);
        let oid = self.oids.get(at).filter(|oid| oid.starts_with(id))?;
        if self
            .oids
            .get(at + 1)
            .is_some_and(|next| next.starts_with(id))
        {
            return None;
        }
        let path = self.dir.join(oid);
        let text = decode(&std::fs::read(&path).ok()?)?;
        touch(&path);
        Some(Blob {
            oid: oid.clone(),
            text,
        })
    }
}

/// Hex digits only, so a name from the network can't leave its folder.
fn is_oid(name: &str) -> bool {
    name.len() >= 4 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `hemlock-blob 1 <bytes> <fnv-1a>\n` and the text, or
/// `hemlock-blob 1 none\n` for a blob that can't be shown.
fn encode(text: Option<&str>) -> Vec<u8> {
    match text {
        Some(text) => {
            let hash = super::patch::fnv1a(text.as_bytes());
            let mut out =
                format!("hemlock-blob {VERSION} {} {hash:016x}\n", text.len()).into_bytes();
            out.extend_from_slice(text.as_bytes());
            out
        }
        None => format!("hemlock-blob {VERSION} none\n").into_bytes(),
    }
}

/// The text `encode` wrote: `Some(None)` for a blob that can't be shown,
/// `None` when the file isn't whole.
fn decode(bytes: &[u8]) -> Option<Option<String>> {
    let end = bytes.iter().position(|b| *b == b'\n')?;
    let header = std::str::from_utf8(&bytes[..end]).ok()?;
    let body = &bytes[end + 1..];
    let fields: Vec<&str> = header.split(' ').collect();
    let version = VERSION.to_string();
    match fields.as_slice() {
        ["hemlock-blob", v, "none"] if *v == version && body.is_empty() => Some(None),
        ["hemlock-blob", v, len, hash] if *v == version => {
            let whole = len.parse::<usize>().ok()? == body.len()
                && u64::from_str_radix(hash, 16).ok()? == super::patch::fnv1a(body);
            if !whole {
                return None;
            }
            String::from_utf8(body.to_vec()).ok().map(Some)
        }
        _ => None,
    }
}

fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

/// Marks `path` used now, for pruning to keep it.
fn touch(path: &Path) {
    if let Ok(file) = std::fs::File::options().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// The disk a file of `len` bytes takes, about.
fn on_disk(len: usize) -> u64 {
    (len as u64).div_ceil(BLOCK).max(1) * BLOCK
}

/// Adds `bytes` to the estimate of what the cache under `dir` holds. Only
/// when it passes `max`, or there's no estimate yet, is the folder listed
/// and pruned, down to three quarters of `max`, so the next prune is many
/// writes away; the estimate is then what's left. Diff loads and patch
/// prefetches write at once, so one update runs at a time in a process.
fn grew(dir: &Path, max: u64, bytes: u64) {
    static UPDATING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = UPDATING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let usage = dir.join(USAGE);
    let estimate = std::fs::read_to_string(&usage)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok());
    let total = match estimate {
        Some(estimate) if estimate.saturating_add(bytes) <= max => estimate + bytes,
        _ => prune(dir, max, max / 4 * 3),
    };
    let _ = write_atomic(&usage, total.to_string().as_bytes());
}

/// When the files under `dir` take more than `max` bytes of disk, removes
/// the least recently used until they take `to` or less. Returns what they
/// take then. A file that can't be read or removed is skipped.
fn prune(dir: &Path, max: u64, to: u64) -> u64 {
    let mut files = Vec::new();
    collect(dir, &mut files);
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    if total <= max {
        return total;
    }
    files.sort_unstable_by_key(|(used, _, _)| *used);
    for (_, len, path) in files {
        if total <= to {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
    total
}

/// Every file under `dir` but the estimate: when it was last used and the
/// disk it takes.
fn collect(dir: &Path, files: &mut Vec<(SystemTime, u64, PathBuf)>) {
    use std::os::unix::fs::MetadataExt;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect(&entry.path(), files);
        } else if meta.is_file() && entry.file_name() != USAGE {
            let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((used, meta.blocks() * 512, entry.path()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(number: u64) -> ItemRef {
        ItemRef {
            repo: "o/r".parse().unwrap(),
            number,
        }
    }

    fn pr_patch(head: &str) -> PrPatch {
        PrPatch {
            diff: format!("diff at {head}\n"),
            head: PrHead {
                oid: head.into(),
                branch: "feature".into(),
                base: "main".into(),
            },
        }
    }

    fn confirmed(head: &str) -> KeptPatch {
        KeptPatch {
            patch: pr_patch(head),
            pairing: Pairing::Confirmed,
        }
    }

    fn blob(oid: &str, text: Option<&str>) -> Blob {
        Blob {
            oid: oid.into(),
            text: text.map(str::to_owned),
        }
    }

    #[test]
    fn keeps_each_prs_last_patch_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        assert_eq!(cache.patch(&item(7)), None);
        cache
            .store_patch(&item(7), &pr_patch("aaa"), Pairing::Confirmed)
            .unwrap();
        cache
            .store_patch(&item(8), &pr_patch("bbb"), Pairing::Confirmed)
            .unwrap();
        assert_eq!(cache.patch(&item(7)), Some(confirmed("aaa")));
        cache
            .store_patch(&item(7), &pr_patch("ccc"), Pairing::Confirmed)
            .unwrap();
        assert_eq!(cache.patch(&item(7)), Some(confirmed("ccc")));
        assert_eq!(cache.patch(&item(8)), Some(confirmed("bbb")));
        let other = ItemRef {
            repo: "o/elsewhere".parse().unwrap(),
            number: 7,
        };
        assert_eq!(cache.patch(&other), None);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home.path().join("diff/pr")), 0o700);
    }

    #[test]
    fn a_patch_is_kept_unconfirmed_until_confirmed_and_older_files_read_so() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        cache
            .store_patch(&item(7), &pr_patch("aaa"), Pairing::Unconfirmed)
            .unwrap();
        assert_eq!(
            cache.patch(&item(7)).map(|k| k.pairing),
            Some(Pairing::Unconfirmed)
        );
        cache
            .store_patch(&item(7), &pr_patch("aaa"), Pairing::Confirmed)
            .unwrap();
        assert_eq!(cache.patch(&item(7)), Some(confirmed("aaa")));
        let file = cache.patch_file(&item(7));
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace(",\"pairing\":\"confirmed\"", "")).unwrap();
        assert_eq!(
            cache.patch(&item(7)).map(|k| k.pairing),
            Some(Pairing::Unconfirmed),
            "a file from before pairings were kept"
        );
    }

    #[test]
    fn a_pr_and_its_blobs_are_one_whatever_the_case_of_its_name() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let shouted = ItemRef {
            repo: "O/R".parse().unwrap(),
            number: 7,
        };
        cache
            .store_patch(&shouted, &pr_patch("aaa"), Pairing::Confirmed)
            .unwrap();
        assert_eq!(cache.patch(&item(7)), Some(confirmed("aaa")));
        cache
            .store_blobs(&shouted.repo, &[&blob("abcd1234", Some("x\n"))])
            .unwrap();
        assert!(cache.blobs(&item(7).repo).get("abcd").is_some());
    }

    #[test]
    fn the_estimate_counts_every_write_from_threads_at_once() {
        let dir = tempfile::tempdir().unwrap();
        // An estimate to add to, far under the bound.
        grew(dir.path(), u64::MAX, 0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| (0..25).for_each(|_| grew(dir.path(), u64::MAX, BLOCK)));
            }
        });
        let usage = std::fs::read_to_string(dir.path().join(USAGE)).unwrap();
        assert_eq!(usage, (200 * BLOCK).to_string());
    }

    #[test]
    fn a_corrupt_or_old_patch_file_is_a_miss() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        cache
            .store_patch(&item(7), &pr_patch("aaa"), Pairing::Confirmed)
            .unwrap();
        let file = cache.patch_file(&item(7));
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &text[..text.len() / 2]).unwrap();
        assert_eq!(cache.patch(&item(7)), None);
        std::fs::write(&file, text.replace("\"version\":1", "\"version\":0")).unwrap();
        assert_eq!(cache.patch(&item(7)), None);
    }

    #[test]
    fn blobs_are_found_by_any_unique_abbreviation() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let repo: RepoId = "o/r".parse().unwrap();
        let a = blob("abc123ff", Some("one\ntwo\n"));
        let b = blob("abc456ff", None);
        let c = blob("abd00000", Some(""));
        cache.store_blobs(&repo, &[&a, &b, &c]).unwrap();
        let kept = cache.blobs(&repo);
        assert_eq!(kept.get("abc1"), Some(a.clone()));
        assert_eq!(kept.get("abc123ff"), Some(a));
        assert_eq!(kept.get("abc4"), Some(b), "one that can't be shown");
        assert_eq!(kept.get("abd0"), Some(c), "an empty file");
        assert_eq!(kept.get("abc"), None, "ambiguous: two blobs start so");
        assert_eq!(kept.get("abcdef"), None, "not kept");
        assert_eq!(kept.get("../x"), None);
        let elsewhere = cache.blobs(&"o/fork".parse().unwrap());
        assert_eq!(elsewhere.get("abc1"), None, "kept per repo");
    }

    #[test]
    fn a_truncated_or_corrupt_blob_file_is_a_miss() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let repo: RepoId = "o/r".parse().unwrap();
        cache
            .store_blobs(&repo, &[&blob("abcd1234", Some("hello\n"))])
            .unwrap();
        let file = cache.blob_dir(&repo).join("abcd1234");
        let whole = std::fs::read(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() - 2]).unwrap();
        assert_eq!(cache.blobs(&repo).get("abcd"), None, "truncated");
        let mut flipped = whole.clone();
        *flipped.last_mut().unwrap() = b'X';
        std::fs::write(&file, &flipped).unwrap();
        assert_eq!(cache.blobs(&repo).get("abcd"), None, "corrupt");
        std::fs::write(&file, b"garbage").unwrap();
        assert_eq!(cache.blobs(&repo).get("abcd"), None);
    }

    /// Files `a`, `b` and `c` of `len` bytes in `dir`, used in that order.
    fn aged(dir: &Path, len: usize) {
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        for (n, name) in ["a", "b", "c"].iter().enumerate() {
            let path = dir.join(name);
            std::fs::write(&path, vec![0u8; len]).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old + std::time::Duration::from_secs(60 * n as u64))
                .unwrap();
        }
    }

    fn left(dir: &Path) -> Vec<String> {
        let mut left: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != USAGE)
            .collect();
        left.sort();
        left
    }

    #[test]
    fn pruning_counts_the_disk_tiny_files_take() {
        let dir = tempfile::tempdir().unwrap();
        aged(dir.path(), 10);
        // 30 bytes in all, but each file takes a block.
        prune(dir.path(), 2 * BLOCK, 2 * BLOCK);
        assert_eq!(left(dir.path()), ["b", "c"]);
    }

    #[test]
    fn a_hit_keeps_a_blob_from_being_pruned_first() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        let repo: RepoId = "o/r".parse().unwrap();
        let blobs = ["aaaa1111", "bbbb2222", "cccc3333"].map(|oid| blob(oid, Some("x\n")));
        cache
            .store_blobs(&repo, &blobs.iter().collect::<Vec<_>>())
            .unwrap();
        let dir = cache.blob_dir(&repo);
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        for (n, b) in blobs.iter().enumerate() {
            let file = std::fs::File::options()
                .write(true)
                .open(dir.join(&b.oid))
                .unwrap();
            file.set_modified(old + std::time::Duration::from_secs(60 * n as u64))
                .unwrap();
        }
        assert!(cache.blobs(&repo).get("aaaa").is_some());
        prune(&home.path().join("diff/blobs"), 2 * BLOCK, 2 * BLOCK);
        assert_eq!(
            left(&dir),
            ["aaaa1111", "cccc3333"],
            "the least recently used goes"
        );
    }

    #[test]
    fn the_folder_is_listed_only_once_the_estimate_passes_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        aged(dir.path(), 10);
        // No estimate yet: listed, and three blocks fit.
        grew(dir.path(), 3 * BLOCK, 0);
        assert_eq!(left(dir.path()), ["a", "b", "c"]);
        // A file the estimate doesn't know of: nothing is listed until
        // the writes it counts pass the bound.
        std::fs::write(dir.path().join("d"), b"d").unwrap();
        let max = 3 * BLOCK + 100;
        grew(dir.path(), max, 0);
        assert_eq!(
            left(dir.path()),
            ["a", "b", "c", "d"],
            "over, but not listed"
        );
        grew(dir.path(), max, BLOCK);
        assert_eq!(left(dir.path()), ["c", "d"], "pruned to three quarters");
    }

    #[test]
    fn a_patch_too_big_for_the_cache_isnt_kept_and_evicts_nothing() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        cache
            .store_patch(&item(7), &pr_patch("aaa"), Pairing::Confirmed)
            .unwrap();
        let mut huge = pr_patch("bbb");
        huge.diff = "x".repeat(PATCH_BYTES as usize / 4 + 1);
        cache
            .store_patch(&item(8), &huge, Pairing::Confirmed)
            .unwrap();
        assert_eq!(cache.patch(&item(8)), None);
        assert_eq!(cache.patch(&item(7)), Some(confirmed("aaa")));
    }
}

//! Disk caches for PR diffs, under `<cache>/diff/`: each PR's patch at the
//! head it was fetched at, painted before GitHub is asked whether the head
//! moved, and blob texts by id, which never change, so a hit is never
//! checked again. A missing, unreadable, truncated or old-version file is
//! a miss. Each cache is bounded in bytes; writing prunes the oldest
//! files. Both hold private repos' code, so only this user can read them.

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

pub struct Cache {
    dir: PathBuf,
}

/// A patch file: the PR it's of, its head, and GitHub's patch text.
#[derive(Serialize, Deserialize)]
struct PatchFile {
    version: u32,
    repo: String,
    number: u64,
    head: String,
    branch: String,
    base: String,
    diff: String,
}

impl Cache {
    /// The caches under `cache`, HemLock's cache folder.
    pub fn new(cache: &Path) -> Cache {
        Cache {
            dir: cache.join("diff"),
        }
    }

    /// `pr/<owner>--<name>--<number>.json`: one patch per PR, the last
    /// fetched, since an older head's diff is rarely opened again. GitHub
    /// owners can't contain `--`, so the name is unambiguous.
    fn patch_file(&self, item: &ItemRef) -> PathBuf {
        self.dir.join("pr").join(format!(
            "{}--{}--{}.json",
            item.repo.owner(),
            item.repo.name(),
            item.number
        ))
    }

    /// `item`'s patch as last fetched, whatever head it ends at.
    pub fn patch(&self, item: &ItemRef) -> Option<PrPatch> {
        let bytes = std::fs::read(self.patch_file(item)).ok()?;
        let file: PatchFile = serde_json::from_slice(&bytes).ok()?;
        let ours = file.version == VERSION
            && file.repo == item.repo.to_string()
            && file.number == item.number;
        ours.then_some(PrPatch {
            diff: file.diff,
            head: PrHead {
                oid: file.head,
                branch: file.branch,
                base: file.base,
            },
        })
    }

    pub fn store_patch(&self, item: &ItemRef, patch: &PrPatch) -> Result<()> {
        let file = PatchFile {
            version: VERSION,
            repo: item.repo.to_string(),
            number: item.number,
            head: patch.head.oid.clone(),
            branch: patch.head.branch.clone(),
            base: patch.head.base.clone(),
            diff: patch.diff.clone(),
        };
        let dir = self.dir.join("pr");
        private_dir(&dir)?;
        write_atomic(&self.patch_file(item), &serde_json::to_vec(&file)?)?;
        prune(&dir, PATCH_BYTES);
        Ok(())
    }

    /// `blobs/<owner>--<name>/`: a fork's blobs are kept apart from its
    /// parent's, so an id abbreviated in one repo can't match a blob of
    /// another.
    fn blob_dir(&self, repo: &RepoId) -> PathBuf {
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

    /// Keeps `blobs` of `repo`, each in a file named by its full id.
    pub fn store_blobs(&self, repo: &RepoId, blobs: &[&Blob]) -> Result<()> {
        if blobs.is_empty() {
            return Ok(());
        }
        let dir = self.blob_dir(repo);
        private_dir(&dir)?;
        for blob in blobs.iter().filter(|b| is_oid(&b.oid)) {
            write_atomic(&dir.join(&blob.oid), &encode(blob.text.as_deref()))?;
        }
        prune(&self.dir.join("blobs"), BLOB_BYTES);
        Ok(())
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
        let bytes = std::fs::read(self.dir.join(oid)).ok()?;
        Some(Blob {
            oid: oid.clone(),
            text: decode(&bytes)?,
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

/// Removes the oldest files under `dir` until they total `max` bytes or
/// less. A file that can't be read or removed is skipped.
fn prune(dir: &Path, max: u64) {
    let mut files = Vec::new();
    collect(dir, &mut files);
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    if total <= max {
        return;
    }
    files.sort_unstable_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if total <= max {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

fn collect(dir: &Path, files: &mut Vec<(SystemTime, u64, PathBuf)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect(&entry.path(), files);
        } else if meta.is_file() {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((modified, meta.len(), entry.path()));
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
        cache.store_patch(&item(7), &pr_patch("aaa")).unwrap();
        cache.store_patch(&item(8), &pr_patch("bbb")).unwrap();
        assert_eq!(cache.patch(&item(7)), Some(pr_patch("aaa")));
        cache.store_patch(&item(7), &pr_patch("ccc")).unwrap();
        assert_eq!(cache.patch(&item(7)), Some(pr_patch("ccc")));
        assert_eq!(cache.patch(&item(8)), Some(pr_patch("bbb")));
        let other = ItemRef {
            repo: "o/elsewhere".parse().unwrap(),
            number: 7,
        };
        assert_eq!(cache.patch(&other), None);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home.path().join("diff/pr")), 0o700);
    }

    #[test]
    fn a_corrupt_or_old_patch_file_is_a_miss() {
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path());
        cache.store_patch(&item(7), &pr_patch("aaa")).unwrap();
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

    #[test]
    fn writing_past_the_bound_removes_the_oldest_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(3600);
        for (name, age) in [("a", 3), ("b", 2), ("c", 1)] {
            let path = dir.path().join(name);
            std::fs::write(&path, [0u8; 100]).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old + std::time::Duration::from_secs(60 * (3 - age)))
                .unwrap();
        }
        prune(dir.path(), 250);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["b", "c"]);
    }
}

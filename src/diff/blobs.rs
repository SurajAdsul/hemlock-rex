//! Every changed file's full old and new text, so unchanged runs between
//! hunks expand to any length. Git's objects are read by one
//! `git cat-file --batch` process; a working-tree side is read from disk.

use super::cache::Blobs;
use super::patch::{Body, FileDiff, Hunk, Kind, Status};
use super::source::Patch;
use crate::forge::{Blob, Forge, RepoId};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// A side larger than this isn't read; its folds don't expand.
const MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024;

/// One file's lines on each side; `None` where the side doesn't exist or
/// wasn't read (binary, too large, or not in this repo).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    pub old: Option<Vec<String>>,
    pub new: Option<Vec<String>>,
}

/// The contents of every file in a local `patch`, in its order: git's
/// objects, and the working tree's files for a working-tree side.
pub fn load_git(patch: &Patch) -> Vec<Contents> {
    let Some(root) = &patch.root else {
        return vec![Contents::default(); patch.diff.files.len()];
    };
    let text = |f: &FileDiff| matches!(f.body, Body::Text(_));
    let mut ids: Vec<&str> = Vec::new();
    for file in patch.diff.files.iter().filter(|f| text(f)) {
        ids.extend(file.old_id.as_deref());
        if !patch.new_is_worktree {
            ids.extend(file.new_id.as_deref());
        }
    }
    let blobs = cat_file(root, &ids).unwrap_or_default();
    let blob = |id: &Option<String>| -> Option<Vec<String>> {
        blobs
            .get(id.as_deref()?)
            .and_then(|b| b.as_deref())
            .map(lines)
    };
    patch
        .diff
        .files
        .iter()
        .map(|file| {
            if !text(file) {
                return Contents::default();
            }
            let new = if file.status == Status::Deleted {
                None
            } else if patch.new_is_worktree {
                read_worktree(root, file)
            } else {
                blob(&file.new_id)
            };
            Contents {
                old: blob(&file.old_id),
                new,
            }
        })
        .collect()
}

/// What [`load_pr`] found.
pub struct PrContents {
    /// In the patch's file order.
    pub contents: Vec<Contents>,
    /// The blobs fetched, for the caller to keep once they're shown.
    pub fetched: Vec<Blob>,
    /// Why the forge didn't answer, when it didn't: the files it would
    /// have filled have no contents, and their folds don't open.
    pub failed: Option<String>,
}

/// The contents of every file in a PR's `patch`, in its order, by the blob
/// ids in its `index` lines, so they're the blobs GitHub diffed: the ones
/// in `kept` from disk, the rest from the forge in one batch.
pub fn load_pr(patch: &Patch, repo: &RepoId, forge: &dyn Forge, kept: &Blobs) -> PrContents {
    let (mut found, missing) = from_disk(patch, kept);
    let (fetched, failed) = if missing.is_empty() {
        (Vec::new(), None)
    } else {
        match forge.blobs(repo, &missing, MAX_BLOB_BYTES) {
            Ok(fetched) => (fetched, None),
            Err(err) => (Vec::new(), Some(err.to_string())),
        }
    };
    for (id, blob) in missing.iter().zip(&fetched) {
        if let Some(text) = blob.as_ref().and_then(|b| b.text.as_deref()) {
            found.insert(id, lines(text.as_bytes()));
        }
    }
    PrContents {
        contents: assemble(patch, &found),
        fetched: fetched.into_iter().flatten().collect(),
        failed,
    }
}

/// Like [`load_pr`] with no call: the contents when every blob is kept.
pub fn kept_pr(patch: &Patch, kept: &Blobs) -> Option<Vec<Contents>> {
    let (found, missing) = from_disk(patch, kept);
    missing.is_empty().then(|| assemble(patch, &found))
}

/// The lines of each blob `patch` names that `kept` holds, by id, and the
/// ids it doesn't. An id is abbreviated, so a kept blob it names is used
/// only if it holds every line the patch shows of it; another blob sharing
/// the prefix doesn't.
fn from_disk<'p>(patch: &'p Patch, kept: &Blobs) -> (HashMap<&'p str, Vec<String>>, Vec<&'p str>) {
    let text = |f: &&FileDiff| matches!(f.body, Body::Text(_));
    let mut ids: Vec<&str> = patch
        .diff
        .files
        .iter()
        .filter(text)
        .flat_map(|f| [f.old_id.as_deref(), f.new_id.as_deref()])
        .flatten()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let mut found = HashMap::new();
    let mut missing = Vec::new();
    for id in ids {
        // A kept blob that can't be shown has no lines to check it by, so
        // another blob sharing the prefix would pass; see "can't be shown"
        // in docs/pull-requests-architecture.md.
        match kept
            .get(id)
            .map(|blob| blob.text.map(|t| lines(t.as_bytes())))
        {
            Some(None) => {}
            Some(Some(lines)) if shows(&patch.diff.files, id, &lines) => {
                found.insert(id, lines);
            }
            _ => missing.push(id),
        }
    }
    (found, missing)
}

/// Each file's contents from the blob lines `found`.
fn assemble(patch: &Patch, found: &HashMap<&str, Vec<String>>) -> Vec<Contents> {
    let blob = |id: &Option<String>| found.get(id.as_deref()?).cloned();
    patch
        .diff
        .files
        .iter()
        .map(|file| match file.body {
            Body::Text(_) => Contents {
                old: blob(&file.old_id),
                new: blob(&file.new_id),
            },
            _ => Contents::default(),
        })
        .collect()
}

/// Whether `lines` hold every line the patch shows of blob `id`, at its
/// line numbers, on each side that names it: the old side's (`Removed`)
/// context and removed lines, the new side's (`Added`) context and added
/// ones.
fn shows(files: &[FileDiff], id: &str, lines: &[String]) -> bool {
    let at = |no: Option<u32>| {
        no.and_then(|no| (no as usize).checked_sub(1))
            .and_then(|at| lines.get(at))
    };
    let holds = |hunks: &[Hunk], side: Kind| {
        hunks
            .iter()
            .flat_map(|h| &h.lines)
            .all(|line| match (side, line.kind) {
                (Kind::Removed, Kind::Added) | (Kind::Added, Kind::Removed) => true,
                (Kind::Removed, _) => at(line.old_no) == Some(&line.text),
                _ => at(line.new_no) == Some(&line.text),
            })
    };
    files.iter().all(|file| match &file.body {
        Body::Text(hunks) => {
            (file.old_id.as_deref() != Some(id) || holds(hunks, Kind::Removed))
                && (file.new_id.as_deref() != Some(id) || holds(hunks, Kind::Added))
        }
        _ => true,
    })
}

fn read_worktree(root: &Path, file: &FileDiff) -> Option<Vec<String>> {
    let path = root.join(file.new_path.as_deref()?);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.is_symlink() {
        let target = std::fs::read_link(&path).ok()?;
        return Some(vec![target.to_string_lossy().into_owned()]);
    }
    if meta.len() > MAX_BLOB_BYTES {
        return None;
    }
    std::fs::read(&path).ok().map(|bytes| lines(&bytes))
}

fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .split_terminator('\n')
        .map(str::to_owned)
        .collect()
}

/// Reads `ids` with one `git cat-file --batch`. A missing or ambiguous id,
/// or a blob over the size cap, maps to `None`.
fn cat_file(dir: &Path, ids: &[&str]) -> Result<HashMap<String, Option<Vec<u8>>>> {
    let mut found = HashMap::new();
    if ids.is_empty() {
        return Ok(found);
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "--batch"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running git cat-file")?;
    let mut stdin = child.stdin.take().context("cat-file's stdin")?;
    let request: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
    let mut out = BufReader::new(child.stdout.take().context("cat-file's stdout")?);
    for id in ids {
        let mut header = String::new();
        if out.read_line(&mut header)? == 0 {
            bail!("git cat-file stopped early");
        }
        let fields: Vec<&str> = header.split_whitespace().collect();
        let [_, kind, size] = fields.as_slice() else {
            found.insert((*id).to_owned(), None);
            continue;
        };
        let size: u64 = size.parse().context("cat-file's object size")?;
        let body = if *kind == "blob" && size <= MAX_BLOB_BYTES {
            let mut body = vec![0; usize::try_from(size)?];
            out.read_exact(&mut body)?;
            Some(body)
        } else {
            let skipped = std::io::copy(&mut (&mut out).take(size), &mut std::io::sink())?;
            if skipped < size {
                bail!("git cat-file stopped early");
            }
            None
        };
        let mut newline = [0; 1];
        out.read_exact(&mut newline)?;
        found.insert((*id).to_owned(), body);
    }
    let _ = writer.join();
    let _ = child.wait();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::super::source::Source;
    use super::super::source::tests::TempRepo;
    use super::*;

    fn text(lines: &[&str]) -> Option<Vec<String>> {
        Some(lines.iter().map(|l| (*l).to_owned()).collect())
    }

    #[test]
    fn reads_old_sides_from_git_and_new_sides_from_the_worktree() {
        let repo = TempRepo::new();
        repo.write("a.txt", "1\n2\n3\n");
        repo.write("gone.txt", "bye\n");
        repo.commit("init");
        repo.write("a.txt", "1\ntwo\n3\n");
        std::fs::remove_file(repo.path().join("gone.txt")).unwrap();
        repo.write("new.txt", "fresh\n");

        let patch = repo.load(Source::Uncommitted, &[]).unwrap();
        let contents = load_git(&patch);
        let by_path: Vec<(&str, &Contents)> = patch
            .diff
            .files
            .iter()
            .map(|f| f.path())
            .zip(&contents)
            .collect();
        assert_eq!(by_path[0].0, "a.txt");
        assert_eq!(by_path[0].1.old, text(&["1", "2", "3"]));
        assert_eq!(by_path[0].1.new, text(&["1", "two", "3"]));
        assert_eq!(by_path[1].0, "gone.txt");
        assert_eq!(by_path[1].1.old, text(&["bye"]));
        assert_eq!(by_path[1].1.new, None);
        assert_eq!(by_path[2].0, "new.txt");
        assert_eq!(by_path[2].1.old, None);
        assert_eq!(by_path[2].1.new, text(&["fresh"]));
    }

    #[test]
    fn staged_and_committed_new_sides_come_from_git() {
        let repo = TempRepo::new();
        repo.write("a.txt", "1\n");
        repo.commit("init");
        repo.write("a.txt", "staged\n");
        repo.git(&["add", "a.txt"]);
        repo.write("a.txt", "unstaged\n");

        let staged = repo.load(Source::Staged, &[]).unwrap();
        assert_eq!(load_git(&staged)[0].new, text(&["staged"]));

        repo.commit("two");
        let rev = repo.load(Source::Revision("HEAD".into()), &[]).unwrap();
        let contents = load_git(&rev);
        assert_eq!(contents[0].old, text(&["1"]));
        assert_eq!(contents[0].new, text(&["unstaged"]));
    }

    #[test]
    fn binary_files_and_patches_outside_a_repo_load_nothing() {
        let repo = TempRepo::new();
        std::fs::write(repo.path().join("b.bin"), b"a\0b").unwrap();
        repo.commit("init");
        std::fs::write(repo.path().join("b.bin"), b"a\0c").unwrap();
        let patch = repo.load(Source::Uncommitted, &[]).unwrap();
        assert_eq!(load_git(&patch), [Contents::default()]);

        let missing =
            cat_file(&repo.path(), &["0123456789abcdef0123456789abcdef01234567"]).unwrap();
        assert_eq!(missing.values().next(), Some(&None));
    }

    #[test]
    fn a_blob_over_the_cap_is_skipped_and_the_next_still_reads() {
        let repo = TempRepo::new();
        let big = "x".repeat(MAX_BLOB_BYTES as usize + 1);
        repo.write("big.txt", &big);
        repo.write("small.txt", "small\n");
        let id = |path: &str| {
            let out = crate::git::test_git(&repo.path())
                .args(["hash-object", "-w", path])
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        let (big, small) = (id("big.txt"), id("small.txt"));
        let blobs = cat_file(&repo.path(), &[&big, &small]).unwrap();
        assert_eq!(blobs[&big], None);
        assert_eq!(blobs[&small].as_deref(), Some(&b"small\n"[..]));
    }
}

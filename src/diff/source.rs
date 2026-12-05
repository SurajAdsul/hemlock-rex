//! What a diff compares, and the patch git prints for it.
//!
//! Hunks come from git with the user's own diff settings (algorithm,
//! context, renames), so a local diff matches what `git diff` prints. Files
//! git doesn't track yet are read here and added as new files.

use super::patch::{self, Body, Diff, FileDiff, Hunk, Kind, Line, Status};
use crate::forge::{Forge, ItemRef};
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Staged, unstaged and untracked changes against HEAD.
    Uncommitted,
    Staged,
    /// The working tree, untracked files included, against the merge base
    /// with `base`, or with the default base branch.
    Branch {
        base: Option<String>,
    },
    /// Anything `git diff <spec>` takes, such as `main...HEAD`.
    Range(String),
    /// A commit against its first parent.
    Revision(String),
    /// A patch file; `-` reads standard input.
    Patch(PathBuf),
    /// A pull request, from the forge.
    Pr(ItemRef),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub source: Source,
    /// Only these paths, relative to the directory `hl diff` ran in.
    pub paths: Vec<String>,
}

/// The parsed patch and where its files' full contents live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub diff: Diff,
    /// The worktree's top folder; `None` for a patch read outside a repo.
    pub root: Option<PathBuf>,
    /// The new side is the working tree, so its contents are read from disk
    /// rather than from git's objects.
    pub new_is_worktree: bool,
    /// What the diff compares, such as `branch against origin/main`.
    pub label: String,
    /// The repo's common dir and the source: comments are kept per key.
    pub key: String,
    /// Changes whenever the patch does, so an unchanged reload is a no-op.
    pub hash: u64,
    /// The PR and head commit, for a PR's patch: its contents come from
    /// the forge, and its comments can be posted there.
    pub pr: Option<PrRev>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRev {
    pub item: ItemRef,
    /// The head commit's full id.
    pub head: String,
    /// The head branch's name.
    pub branch: String,
}

/// An untracked file larger than this is named but not read.
const MAX_UNTRACKED_BYTES: u64 = 2 * 1024 * 1024;
/// Git's own test for a binary file: a NUL in the first 8000 bytes.
const SNIFF_BYTES: usize = 8000;

impl Source {
    /// Working-tree sources change as files are edited, so they're watched.
    pub fn is_live(&self) -> bool {
        matches!(
            self,
            Source::Uncommitted | Source::Staged | Source::Branch { .. }
        )
    }
}

/// Where `dir` sits in git: its worktree's top and the repo's common dir.
struct Repo {
    root: PathBuf,
    common_dir: PathBuf,
}

fn find_repo(dir: &Path) -> Result<Option<Repo>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(git_missing)?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    match (lines.next(), lines.next()) {
        (Some(root), Some(common)) => Ok(Some(Repo {
            root: PathBuf::from(root),
            common_dir: PathBuf::from(common),
        })),
        _ => bail!("git rev-parse printed {text:?}"),
    }
}

fn git_missing(err: std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::NotFound {
        anyhow!("git isn't installed, so there is no diff to show")
    } else {
        anyhow!("running git: {err}")
    }
}

/// Runs git in `dir` and returns its output. Optional locks are off, so
/// reading never rewrites the index and wakes the file watcher.
pub(super) fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(git_missing)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("git {} failed: {}", args.join(" "), err.trim());
    }
    Ok(out.stdout)
}

fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(dir, args)?).trim().to_owned())
}

/// The full id of `rev` as a commit, if it names one.
fn commit(dir: &Path, rev: &str) -> Option<String> {
    git_text(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .ok()
    .filter(|id| !id.is_empty())
}

/// Whether `arg` names a commit in the repo at `dir`.
pub fn is_revision(dir: &Path, arg: &str) -> bool {
    !arg.starts_with('-') && commit(dir, arg).is_some()
}

/// The tree with nothing in it, for diffs before the first commit.
fn empty_tree(dir: &Path) -> Result<String> {
    git_text(dir, &["hash-object", "-t", "tree", "/dev/null"])
}

fn head_or_empty(dir: &Path) -> Result<String> {
    match commit(dir, "HEAD") {
        Some(head) => Ok(head),
        None => empty_tree(dir),
    }
}

/// The branch this one is compared with: `origin/HEAD`'s target, else
/// main, else master.
pub fn default_base(dir: &Path) -> Result<String> {
    if let Ok(base) = git_text(
        dir,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) && !base.is_empty()
    {
        return Ok(base);
    }
    ["main", "master", "origin/main", "origin/master"]
        .into_iter()
        .find(|base| commit(dir, base).is_some())
        .map(str::to_owned)
        .context(
            "no base branch to compare with: there's no origin/HEAD, main or master; \
             name one with --base <ref>",
        )
}

/// The patch for `spec`, run from `cwd`.
pub fn load(spec: &Spec, cwd: &Path) -> Result<Patch> {
    let repo = find_repo(cwd)?;
    if let Source::Patch(file) = &spec.source {
        return load_patch_file(file, cwd, repo, &mut std::io::stdin());
    }
    if let Source::Pr(item) = &spec.source {
        unreachable!("diff::load reads {item} with load_pr");
    }
    let repo = repo.with_context(|| {
        format!(
            "{} isn't in a git repository, so there is no diff to show",
            cwd.display()
        )
    })?;
    let dir = cwd;
    let (args, new_is_worktree, untracked, label, key): (Vec<String>, bool, bool, String, String) =
        match &spec.source {
            Source::Uncommitted => (
                vec![head_or_empty(dir)?],
                true,
                true,
                "uncommitted changes".to_owned(),
                "uncommitted".to_owned(),
            ),
            Source::Staged => (
                vec!["--cached".to_owned(), head_or_empty(dir)?],
                false,
                false,
                "staged changes".to_owned(),
                "staged".to_owned(),
            ),
            Source::Branch { base } => {
                let base = match base {
                    Some(base) => base.clone(),
                    None => default_base(dir)?,
                };
                if commit(dir, &base).is_none() {
                    bail!("{base} isn't a branch or commit in this repository");
                }
                let merge_base = git_text(dir, &["merge-base", &base, "HEAD"])
                    .map_err(|_| anyhow!("this branch and {base} have no commit in common"))?;
                (
                    vec![merge_base],
                    true,
                    true,
                    format!("branch against {base}"),
                    format!("branch {base}"),
                )
            }
            Source::Range(range) if range.starts_with('-') => {
                bail!(
                    "{range:?} isn't a range: it starts with -, so git would take it as an option"
                )
            }
            Source::Range(range) => (
                vec![range.clone()],
                !range.contains(".."),
                false,
                range.clone(),
                format!("range {range}"),
            ),
            Source::Revision(rev) => {
                let id = commit(dir, rev)
                    .with_context(|| format!("{rev} isn't a commit in this repository"))?;
                let parent = match commit(dir, &format!("{id}^1")) {
                    Some(parent) => parent,
                    None => empty_tree(dir)?,
                };
                let short = &id[..id.len().min(10)];
                (
                    vec![parent, id.clone()],
                    false,
                    false,
                    format!("commit {short}"),
                    format!("revision {id}"),
                )
            }
            Source::Patch(_) | Source::Pr(_) => unreachable!("handled above"),
        };
    let mut cmd: Vec<&str> = vec![
        "--literal-pathspecs",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--find-renames",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--full-index",
        "--no-relative",
    ];
    cmd.extend(args.iter().map(String::as_str));
    cmd.push("--");
    cmd.extend(spec.paths.iter().map(String::as_str));
    let raw = git(dir, &cmd)?;
    let text = String::from_utf8_lossy(&raw);
    let mut diff = patch::parse(&text)?;
    let mut hash = patch::fnv1a(&raw);
    if untracked {
        for file in untracked_files(dir, &repo.root, &spec.paths)? {
            hash ^= file.fingerprint.rotate_left(17);
            diff.files.push(file);
        }
        diff.files.sort_by(|a, b| a.path().cmp(b.path()));
    }
    Ok(Patch {
        diff,
        root: Some(repo.root),
        new_is_worktree,
        label,
        key: format!("{} {key}", repo.common_dir.display()),
        hash,
        pr: None,
    })
}

/// A PR's patch as GitHub shows it. Comments are kept per PR and head
/// commit, so a push starts a fresh review whose lines match the new diff.
pub fn load_pr(item: &ItemRef, forge: &dyn Forge) -> Result<Patch> {
    let fetched = forge.patch(item).map_err(|err| anyhow!("{err}"))?;
    let diff = patch::parse(&fetched.diff).with_context(|| format!("reading {item}'s patch"))?;
    Ok(Patch {
        diff,
        root: None,
        new_is_worktree: false,
        label: format!("PR {item}"),
        key: format!("pr {item} {}", fetched.head),
        hash: patch::fnv1a(fetched.diff.as_bytes()) ^ patch::fnv1a(fetched.head.as_bytes()),
        pr: Some(PrRev {
            item: item.clone(),
            head: fetched.head,
            branch: fetched.branch,
        }),
    })
}

/// A patch file, or `stdin` for `-`. Comments on a patch from standard
/// input are kept per patch text, since it has no name of its own.
fn load_patch_file(
    file: &Path,
    cwd: &Path,
    repo: Option<Repo>,
    stdin: &mut dyn std::io::Read,
) -> Result<Patch> {
    let (text, name) = if file == Path::new("-") {
        let mut text = String::new();
        stdin
            .read_to_string(&mut text)
            .context("reading the patch from standard input")?;
        let name = format!("standard input {:016x}", patch::fnv1a(text.as_bytes()));
        (text, name)
    } else {
        let path = cwd.join(file);
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let path = path.canonicalize().unwrap_or(path);
        (
            String::from_utf8_lossy(&bytes).into_owned(),
            path.display().to_string(),
        )
    };
    let diff = patch::parse(&text)?;
    let shown = file.display().to_string();
    let key = match &repo {
        Some(repo) => format!("{} patch {name}", repo.common_dir.display()),
        None => format!("patch {name}"),
    };
    Ok(Patch {
        diff,
        root: repo.map(|r| r.root),
        new_is_worktree: false,
        label: format!("patch {shown}"),
        key,
        hash: patch::fnv1a(text.as_bytes()),
        pr: None,
    })
}

/// Files git doesn't track yet under `paths`, as new files.
fn untracked_files(dir: &Path, root: &Path, paths: &[String]) -> Result<Vec<FileDiff>> {
    let mut args = vec![
        "--literal-pathspecs",
        "ls-files",
        "--others",
        "--exclude-standard",
        "--full-name",
        "-z",
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    let list = git(dir, &args)?;
    Ok(list
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .filter_map(|name| untracked(root, &String::from_utf8_lossy(name)))
        .collect())
}

/// One untracked file as an added file. A link's content is its target,
/// as git sees it.
pub(super) fn untracked(root: &Path, path: &str) -> Option<FileDiff> {
    use std::os::unix::fs::PermissionsExt;
    let full = root.join(path);
    let meta = std::fs::symlink_metadata(&full).ok()?;
    let (mode, body, bytes) = if meta.is_symlink() {
        let target = std::fs::read_link(&full).ok()?;
        let bytes = target.to_string_lossy().into_owned().into_bytes();
        ("120000", text_body(&bytes), bytes)
    } else if meta.is_file() {
        let mode = if meta.permissions().mode() & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        };
        if meta.len() > MAX_UNTRACKED_BYTES {
            let stamp = format!("{}:{:?}", meta.len(), meta.modified().ok());
            (
                mode,
                Body::TooLarge { bytes: meta.len() },
                stamp.into_bytes(),
            )
        } else {
            let bytes = std::fs::read(&full).ok()?;
            let body = if is_binary(&bytes) {
                Body::Binary
            } else {
                text_body(&bytes)
            };
            (mode, body, bytes)
        }
    } else {
        return None;
    };
    Some(FileDiff {
        old_path: None,
        new_path: Some(path.to_owned()),
        status: Status::Added,
        mode_change: None,
        mode: Some(mode.to_owned()),
        old_id: None,
        new_id: None,
        body,
        fingerprint: patch::fnv1a(path.as_bytes()) ^ patch::fnv1a(&bytes),
    })
}

pub(super) fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(SNIFF_BYTES).any(|b| *b == 0)
}

/// All of a new file's lines as one added hunk.
fn text_body(bytes: &[u8]) -> Body {
    let text = String::from_utf8_lossy(bytes);
    if text.is_empty() {
        return Body::Text(Vec::new());
    }
    let ends_with_newline = text.ends_with('\n');
    let mut lines: Vec<Line> = text
        .split_terminator('\n')
        .zip(1..)
        .map(|(text, n)| Line {
            kind: Kind::Added,
            text: text.to_owned(),
            old_no: None,
            new_no: Some(n),
            no_eol: false,
        })
        .collect();
    if !ends_with_newline && let Some(last) = lines.last_mut() {
        last.no_eol = true;
    }
    let count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    Body::Text(vec![Hunk {
        old_start: 0,
        old_len: 0,
        new_start: 1,
        new_len: count,
        context: String::new(),
        lines,
    }])
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A temp repo with one commit, driven with plain git.
    pub struct TempRepo {
        pub dir: tempfile::TempDir,
    }

    impl TempRepo {
        pub fn new() -> TempRepo {
            let repo = TempRepo {
                dir: tempfile::tempdir().unwrap(),
            };
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.email", "t@example.com"]);
            repo.git(&["config", "user.name", "t"]);
            repo
        }

        pub fn path(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        pub fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(self.dir.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }

        pub fn write(&self, path: &str, text: &str) {
            let full = self.dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }

        pub fn commit(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
        }

        pub fn load(&self, source: Source, paths: &[&str]) -> Result<Patch> {
            let spec = Spec {
                source,
                paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            };
            load(&spec, self.dir.path())
        }
    }

    fn summary(patch: &Patch) -> Vec<(String, Status, (u32, u32))> {
        patch
            .diff
            .files
            .iter()
            .map(|f| (f.path().to_owned(), f.status, f.counts()))
            .collect()
    }

    fn s(path: &str, status: Status, counts: (u32, u32)) -> (String, Status, (u32, u32)) {
        (path.to_owned(), status, counts)
    }

    #[test]
    fn uncommitted_has_staged_unstaged_and_untracked_files() {
        let repo = TempRepo::new();
        repo.write("a.txt", "one\ntwo\n");
        repo.write("b.txt", "bee\n");
        repo.commit("init");
        repo.write("a.txt", "one\n2\n");
        repo.write("b.txt", "bee\nstaged\n");
        repo.git(&["add", "b.txt"]);
        repo.write("new.md", "fresh\nfile");
        repo.write("ignored.log", "x\n");
        repo.write(".gitignore", "*.log\n");

        let patch = repo.load(Source::Uncommitted, &[]).unwrap();
        assert_eq!(
            summary(&patch),
            [
                s(".gitignore", Status::Added, (1, 0)),
                s("a.txt", Status::Modified, (1, 1)),
                s("b.txt", Status::Modified, (1, 0)),
                s("new.md", Status::Added, (2, 0)),
            ]
        );
        assert!(patch.new_is_worktree);
        assert_eq!(patch.root.as_deref(), Some(repo.path().as_path()));
        assert!(patch.key.ends_with(".git uncommitted"), "{}", patch.key);
        let new = &patch.diff.files[3].hunks()[0].lines;
        assert!(new[1].no_eol);

        let staged = repo.load(Source::Staged, &[]).unwrap();
        assert_eq!(summary(&staged), [s("b.txt", Status::Modified, (1, 0))]);
        assert!(!staged.new_is_worktree);

        let only_a = repo.load(Source::Uncommitted, &["a.txt"]).unwrap();
        assert_eq!(summary(&only_a), [s("a.txt", Status::Modified, (1, 1))]);
    }

    #[test]
    fn a_repo_with_no_commits_diffs_against_the_empty_tree() {
        let repo = TempRepo::new();
        repo.write("a.txt", "x\n");
        repo.git(&["add", "a.txt"]);
        repo.write("b.txt", "y\n");
        let patch = repo.load(Source::Uncommitted, &[]).unwrap();
        assert_eq!(
            summary(&patch),
            [
                s("a.txt", Status::Added, (1, 0)),
                s("b.txt", Status::Added, (1, 0))
            ]
        );
        let staged = repo.load(Source::Staged, &[]).unwrap();
        assert_eq!(summary(&staged), [s("a.txt", Status::Added, (1, 0))]);
    }

    #[test]
    fn branch_compares_the_worktree_with_the_merge_base() {
        let repo = TempRepo::new();
        repo.write("a.txt", "base\n");
        repo.commit("init");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo.write("a.txt", "base\nfeature\n");
        repo.commit("feature work");
        repo.git(&["checkout", "-q", "main"]);
        repo.write("main.txt", "moved on\n");
        repo.commit("main moves");
        repo.git(&["checkout", "-q", "feature"]);
        repo.write("wip.txt", "not yet added\n");

        let patch = repo.load(Source::Branch { base: None }, &[]).unwrap();
        assert_eq!(
            summary(&patch),
            [
                s("a.txt", Status::Modified, (1, 0)),
                s("wip.txt", Status::Added, (1, 0))
            ]
        );
        assert_eq!(patch.label, "branch against main");

        let based = repo
            .load(
                Source::Branch {
                    base: Some("main".into()),
                },
                &[],
            )
            .unwrap();
        assert_eq!(summary(&based), summary(&patch));
        let err = repo
            .load(
                Source::Branch {
                    base: Some("nope".into()),
                },
                &[],
            )
            .unwrap_err();
        assert!(err.to_string().contains("isn't a branch"), "{err}");
    }

    #[test]
    fn ranges_revisions_and_renames() {
        let repo = TempRepo::new();
        repo.write("old.txt", "a\nb\nc\nd\ne\n");
        repo.commit("init");
        repo.git(&["mv", "old.txt", "new.txt"]);
        repo.write("new.txt", "a\nb\nc\nd\nE\n");
        repo.commit("rename");

        let rev = repo.load(Source::Revision("HEAD".into()), &[]).unwrap();
        assert_eq!(
            summary(&rev),
            [s("new.txt", Status::Renamed { similarity: 80 }, (1, 1))]
        );
        assert!(rev.label.starts_with("commit "), "{}", rev.label);
        assert!(!rev.new_is_worktree);

        let root = repo.load(Source::Revision("HEAD~1".into()), &[]).unwrap();
        assert_eq!(summary(&root), [s("old.txt", Status::Added, (5, 0))]);

        let range = repo
            .load(Source::Range("HEAD~1..HEAD".into()), &[])
            .unwrap();
        assert_eq!(summary(&range), summary(&rev));
        assert!(!range.new_is_worktree);

        let written = repo.path().join("written");
        let option = format!("--output={}", written.display());
        let err = repo.load(Source::Range(option), &[]).unwrap_err();
        assert!(err.to_string().contains("isn't a range"), "{err}");
        assert!(!written.exists(), "git took the range as an option");
    }

    #[test]
    fn patch_files_and_errors() {
        let repo = TempRepo::new();
        repo.write("a.txt", "x\n");
        repo.commit("init");
        repo.write(
            "change.diff",
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-x\n+y\n",
        );
        let patch = repo.load(Source::Patch("change.diff".into()), &[]).unwrap();
        assert_eq!(summary(&patch), [s("a.txt", Status::Modified, (1, 1))]);
        assert!(patch.label.contains("change.diff"));

        let piped = |text: &str| {
            load_patch_file(Path::new("-"), &repo.path(), None, &mut text.as_bytes()).unwrap()
        };
        let other = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-x\n+z\n";
        let first = piped(&std::fs::read_to_string(repo.path().join("change.diff")).unwrap());
        assert_eq!(summary(&first), summary(&patch));
        // FNV-1a of the text, so the key, and the comments kept under it,
        // stay the same across runs and Rust releases.
        assert_eq!(first.key, "patch standard input 574c4dab658fe801");
        assert_ne!(piped(other).key, first.key);

        let outside = tempfile::tempdir().unwrap();
        let err = load(
            &Spec {
                source: Source::Uncommitted,
                paths: vec![],
            },
            outside.path(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("isn't in a git repository"),
            "{err}"
        );
    }

    #[test]
    fn untracked_binary_large_empty_and_linked_files() {
        let repo = TempRepo::new();
        repo.write("keep", "x\n");
        repo.commit("init");
        std::fs::write(repo.path().join("bin.dat"), b"ab\0cd").unwrap();
        std::fs::write(repo.path().join("empty"), b"").unwrap();
        let big = vec![b'x'; MAX_UNTRACKED_BYTES as usize + 1];
        std::fs::write(repo.path().join("big.txt"), big).unwrap();
        std::os::unix::fs::symlink("keep", repo.path().join("link")).unwrap();

        let patch = repo.load(Source::Uncommitted, &[]).unwrap();
        let bodies: Vec<(&str, &Body, Option<&str>)> = patch
            .diff
            .files
            .iter()
            .map(|f| (f.path(), &f.body, f.mode.as_deref()))
            .collect();
        assert_eq!(bodies[0].0, "big.txt");
        assert_eq!(
            bodies[0].1,
            &Body::TooLarge {
                bytes: MAX_UNTRACKED_BYTES + 1
            }
        );
        assert_eq!(bodies[1], ("bin.dat", &Body::Binary, Some("100644")));
        assert_eq!(bodies[2], ("empty", &Body::Text(vec![]), Some("100644")));
        assert_eq!(bodies[3].0, "link");
        assert_eq!(bodies[3].2, Some("120000"));
        assert_eq!(patch.diff.files[3].hunks()[0].lines[0].text, "keep");
    }

    #[test]
    fn the_hash_changes_with_an_untracked_file() {
        let repo = TempRepo::new();
        repo.write("a", "x\n");
        repo.commit("init");
        repo.write("u", "one\n");
        let first = repo.load(Source::Uncommitted, &[]).unwrap().hash;
        assert_eq!(repo.load(Source::Uncommitted, &[]).unwrap().hash, first);
        repo.write("u", "two\n");
        assert_ne!(repo.load(Source::Uncommitted, &[]).unwrap().hash, first);
    }
}

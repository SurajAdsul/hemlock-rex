//! Reloads a working-tree diff when files change, so edits an agent makes
//! show up while you read. Events are debounced; changes inside `.git`
//! count only where they change the diff (the index, HEAD, refs), and
//! files git ignores (build output) never count.

use anyhow::{Context, Result};
use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, Debouncer, new_debouncer};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::Duration;

const DEBOUNCE: Duration = Duration::from_millis(150);

type Slot = Mutex<Option<Debouncer<RecommendedWatcher>>>;

/// A screen's file watcher: dropping it stops the watching and ends the
/// watcher's thread.
#[derive(Default)]
pub struct Watcher(Arc<Slot>);

/// What the job starting a watcher carries back to its `Watcher`.
#[derive(Clone)]
pub struct WatcherRef(Weak<Slot>);

impl Watcher {
    pub fn handle(&self) -> WatcherRef {
        WatcherRef(Arc::downgrade(&self.0))
    }
}

impl PartialEq for WatcherRef {
    fn eq(&self, other: &WatcherRef) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for WatcherRef {}

impl std::fmt::Debug for WatcherRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WatcherRef")
    }
}

/// Watches the worktree holding `cwd` on a thread of its own and calls
/// `changed` after each burst of relevant changes, until it returns false
/// or `owner`'s `Watcher` is dropped. A panic there stops the watching and
/// is handed to `crashed`.
pub fn watch(
    cwd: &Path,
    owner: &WatcherRef,
    changed: impl Fn() -> bool + Send + 'static,
    crashed: impl FnOnce(String) + Send + 'static,
) -> Result<()> {
    let dirs = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-dir",
            ])
            .stderr(Stdio::null())
            .output()
            .context("running git")?
            .stdout,
    )?;
    let mut lines = dirs.lines();
    let (Some(root), Some(git_dir)) = (lines.next(), lines.next()) else {
        anyhow::bail!("{} isn't in a git worktree", cwd.display());
    };
    let root = canonical(Path::new(root));
    let git_dir = canonical(Path::new(git_dir));
    let (tx, rx) = mpsc::channel::<DebounceEventResult>();
    let mut debouncer = new_debouncer(DEBOUNCE, tx).context("starting the file watcher")?;
    debouncer
        .watcher()
        .watch(&root, RecursiveMode::Recursive)
        .with_context(|| format!("watching {}", root.display()))?;
    if !git_dir.starts_with(&root) {
        // A linked worktree keeps its index and HEAD outside the tree.
        debouncer
            .watcher()
            .watch(&git_dir, RecursiveMode::NonRecursive)
            .with_context(|| format!("watching {}", git_dir.display()))?;
    }
    // The debouncer lives in the `Watcher`, so dropping that stops it,
    // which closes `rx` and ends the thread.
    let Some(slot) = owner.0.upgrade() else {
        return Ok(());
    };
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(debouncer);
    crate::panics::spawn(
        move || {
            for events in rx.iter().flatten() {
                let paths: Vec<PathBuf> = events.into_iter().map(|e| e.path).collect();
                if relevant(&root, &git_dir, &paths) && !changed() {
                    return;
                }
            }
        },
        crashed,
    );
    Ok(())
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// Whether any of `paths` can change the diff.
fn relevant(root: &Path, git_dir: &Path, paths: &[PathBuf]) -> bool {
    let mut candidates = Vec::new();
    for path in paths {
        let path = canonical(path);
        if let Ok(inside) = path.strip_prefix(git_dir) {
            if git_state(inside) {
                return true;
            }
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        if relative.components().any(|c| c.as_os_str() == ".git") {
            continue;
        }
        candidates.push(relative.to_owned());
    }
    !candidates.is_empty() && !all_ignored(root, &candidates)
}

/// The files in a git dir that change what a working-tree diff shows.
fn git_state(inside: &Path) -> bool {
    let first = inside.components().next().map(|c| c.as_os_str());
    inside == Path::new("index")
        || inside == Path::new("HEAD")
        || inside == Path::new("packed-refs")
        || first.is_some_and(|c| c == "refs")
}

/// Whether git ignores every one of `paths` (relative to `root`).
fn all_ignored(root: &Path, paths: &[PathBuf]) -> bool {
    let Ok(mut child) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "--stdin", "-z"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_os_str().as_encoded_bytes());
        input.push(0);
    }
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&input);
    }
    let Ok(out) = child.wait_with_output() else {
        return false;
    };
    let ignored = out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .count();
    ignored >= paths.len()
}

#[cfg(test)]
mod tests {
    use super::super::source::tests::TempRepo;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    #[test]
    fn only_changes_to_tracked_or_new_files_and_git_state_count() {
        let repo = TempRepo::new();
        repo.write(".gitignore", "target/\n");
        repo.commit("init");
        let root = repo.path();
        let git = root.join(".git");
        let rel = |p: &str| root.join(p);
        assert!(relevant(&root, &git, &[rel("src/main.rs")]));
        assert!(!relevant(&root, &git, &[rel("target/debug/x")]));
        assert!(relevant(
            &root,
            &git,
            &[rel("target/debug/x"), rel("a.txt")]
        ));
        assert!(relevant(&root, &git, &[git.join("index")]));
        assert!(relevant(&root, &git, &[git.join("refs/heads/main")]));
        assert!(!relevant(&root, &git, &[git.join("objects/ab/cdef")]));
        assert!(!relevant(&root, &git, &[git.join("index.lock")]));
    }

    #[test]
    #[ignore = "waits on real file events: cargo test watch_ -- --ignored"]
    fn watch_reports_an_edit() {
        let repo = TempRepo::new();
        repo.write("a.txt", "one\n");
        repo.commit("init");
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let watcher = Watcher::default();
        watch(
            &repo.path(),
            &watcher.handle(),
            move || {
                seen.fetch_add(1, Ordering::SeqCst);
                true
            },
            |_| {},
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        repo.write("a.txt", "two\n");
        let deadline = Instant::now() + Duration::from_secs(5);
        while count.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(count.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    #[ignore = "waits on real file events: cargo test watch_ -- --ignored"]
    fn watch_says_when_its_thread_panics() {
        let repo = TempRepo::new();
        repo.write("a.txt", "one\n");
        repo.commit("init");
        let watcher = Watcher::default();
        let (tx, rx) = mpsc::channel();
        watch(
            &repo.path(),
            &watcher.handle(),
            || panic!("bad event"),
            move |bug| tx.send(bug).unwrap(),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        repo.write("a.txt", "two\n");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok("HemLock hit a bug (bad event); please report it".into())
        );
    }
}

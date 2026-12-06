//! Panics in the viewer's background work. ratatui's panic hook gives the
//! terminal back for a panic on any thread, which breaks the screen while
//! the viewer goes on drawing. Work that can panic runs under [`catch`],
//! which turns the panic into an error for its caller to report, and every
//! thread HemLock starts goes through [`spawn`], which hands a panic to
//! whatever waits on the thread, so nothing waits on a dead one. The hook
//! [`install`] sets stays quiet for any thread but the one that draws:
//! only a panic there ends the viewer.
//!
//! Quiet off the drawing thread rather than only inside [`catch`]: a
//! scoped thread's panic reaches the thread that joins it, which handles
//! it, but a flag set by `catch` doesn't follow it there, and a thread a
//! library starts can't be wrapped at all. Neither can give the terminal
//! back while the viewer draws on it, so the hook could only break the
//! screen for a panic that's already handled. [`spawn`] makes the rest
//! report: a test checks that no thread starts any other way.

use std::cell::Cell;
use std::sync::OnceLock;
use std::thread::ThreadId;

thread_local! {
    /// Whether this thread is inside [`catch`].
    static CATCHING: Cell<bool> = const { Cell::new(false) };
}

/// The thread that draws, once [`install`] has run.
static DRAWS: OnceLock<ThreadId> = OnceLock::new();

/// Runs `f`, turning a panic into its message as an error.
pub fn catch<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    let outer = CATCHING.replace(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.set(outer);
    result.map_err(|panic| message(panic.as_ref()))
}

/// Runs `work` on a thread of its own. A panic there runs `crashed` with
/// the message a user sees, on that thread, so whatever waits on the work
/// hears that it ended.
pub fn spawn(work: impl FnOnce() + Send + 'static, crashed: impl FnOnce(String) + Send + 'static) {
    std::thread::spawn(move || {
        if let Err(bug) = catch(work) {
            crashed(bug);
        }
    });
}

/// A panic, as the error a user sees.
pub fn message(panic: &(dyn std::any::Any + Send)) -> String {
    let what = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message");
    format!("HemLock hit a bug ({what}); please report it")
}

/// Wraps the panic hook, ratatui's once it has set it, so it runs only for
/// a panic on this thread, the one that draws, outside [`catch`].
pub fn install() {
    let _ = DRAWS.set(std::thread::current().id());
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if loud() {
            hook(info);
        }
    }));
}

/// Whether a panic here, now, ends the viewer.
fn loud() -> bool {
    DRAWS.get() == Some(&std::thread::current().id()) && !CATCHING.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_its_message_and_nesting_keeps_the_outer_catch() {
        let inner = catch(|| {
            let nested = catch(|| panic!("inner"));
            (nested, CATCHING.get())
        });
        let (nested, still) = inner.unwrap();
        assert_eq!(
            nested,
            Err("HemLock hit a bug (inner); please report it".into())
        );
        assert!(still, "the outer catch still holds");
        assert!(!CATCHING.get());
        assert_eq!(catch(|| 2), Ok(2));
        let owned = catch(|| panic!("{} {}", "with", "args"));
        assert_eq!(
            owned,
            Err("HemLock hit a bug (with args); please report it".into())
        );
    }

    #[test]
    fn a_spawned_threads_panic_reaches_its_waiter() {
        let (tx, rx) = std::sync::mpsc::channel();
        spawn(|| panic!("boom"), move |bug| tx.send(bug).unwrap());
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Ok("HemLock hit a bug (boom); please report it".into())
        );
    }

    /// Every thread HemLock starts reports its panic: none starts with
    /// `std::thread::spawn` but [`spawn`] and a thread its starter joins.
    #[test]
    fn every_thread_starts_through_spawn() {
        // Joined where they're started, so their panic reaches the joiner:
        // a file and how many raw starts it may have.
        let joined = [("src/diff/blobs.rs", 1)];
        let mut raw = Vec::new();
        let mut dirs = vec![std::path::PathBuf::from("src")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                // Tests start threads of their own, which may panic.
                let tests = ["#[cfg(test)]\nmod tests", "#[cfg(test)]\npub mod tests"];
                let end = tests.iter().filter_map(|t| text.find(t)).min();
                let code = &text[..end.unwrap_or(text.len())];
                let name = path.to_string_lossy().into_owned();
                // Every way to start an unscoped thread, spaces dropped so
                // a call split across lines still counts.
                let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
                let starts = ["thread::spawn(", "thread::spawn::<", "thread::Builder"]
                    .iter()
                    .map(|start| flat.matches(start).count())
                    .sum::<usize>()
                    + usize::from(flat.contains("usestd::thread::spawn;"))
                    + flat
                        .split("usestd::thread::{")
                        .skip(1)
                        .filter(|rest| {
                            let group = rest.split('}').next().unwrap_or("");
                            group.split(',').any(|name| name == "spawn")
                        })
                        .count();
                let allowed = match joined.iter().find(|(file, _)| *file == name) {
                    Some((_, count)) => *count,
                    None if name == "src/panics.rs" => usize::MAX,
                    None => 0,
                };
                if starts > allowed {
                    raw.push(name);
                }
            }
        }
        assert_eq!(raw, Vec::<String>::new(), "start these with panics::spawn");
    }
}

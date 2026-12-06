//! Panics in the viewer's background work. ratatui's panic hook gives the
//! terminal back for a panic on any thread, which breaks the screen while
//! the viewer goes on drawing. Work that can panic runs under [`catch`],
//! which turns the panic into an error for its caller to report, and the
//! hook [`install`] sets stays quiet for it, as for any thread but the one
//! that draws: only a panic there ends the viewer.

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
}

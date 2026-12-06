//! The time now. A test sets its own, per thread, so it can move time on
//! for the screens and the viewer without waiting.

pub fn now() -> jiff::Timestamp {
    #[cfg(test)]
    if let Some(at) = CLOCK.with(std::cell::Cell::get) {
        return at;
    }
    jiff::Timestamp::now()
}

#[cfg(test)]
thread_local! {
    static CLOCK: std::cell::Cell<Option<jiff::Timestamp>> = const { std::cell::Cell::new(None) };
}

/// Sets the time this test's thread takes as now.
#[cfg(test)]
pub fn set(at: jiff::Timestamp) {
    CLOCK.with(|c| c.set(Some(at)));
}

/// Moves this test's clock on by `by`, once it set one.
#[cfg(test)]
pub fn advance(by: jiff::SignedDuration) {
    CLOCK.with(|c| c.set(c.get().map(|t| t + by)));
}

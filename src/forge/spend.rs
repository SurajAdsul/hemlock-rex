//! What HemLock has spent of GitHub's GraphQL budget this hour, counted
//! across every HemLock on the machine, since their panes share the
//! person's gh token. Past [`SOFT_CAP`] points, work nobody asked for
//! (reading rows ahead, fetching patches ahead) stops and the Checks
//! tab's refreshes stretch to their longest, until the hour turns; what
//! the person asks for is never held.
//!
//! The count is a file per clock hour under the cache folder, one byte
//! per point: each GraphQL request appends its price
//! (`github::points`), and the hour's spend is the file's length. An
//! append of a few bytes to a file opened for appending lands whole,
//! whichever HemLock writes, so no HemLock reads, adds and writes back a
//! number another may be writing too, and none needs a lock.

use jiff::{SignedDuration, Timestamp};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// GraphQL points an hour past which background work holds. The person
/// chose 1,000 (2026-12-06), a fifth of the 5,000 GitHub gives a token
/// an hour.
pub const SOFT_CAP: u32 = 1_000;

/// Points or requests left under which a reply's counter warns: the
/// person chose 200 (2026-12-06).
pub const LOW: i64 = 200;

pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    /// The count under HemLock's cache folder `cache`.
    pub fn new(cache: &Path) -> Ledger {
        Ledger {
            dir: cache.join("spend"),
        }
    }

    /// Adds `points` to the hour of `now`. A new hour's first charge
    /// clears the hours before it. A count that can't be written is
    /// lost, which only lets background work go on.
    pub fn charge(&self, points: u32, now: Timestamp) {
        if points == 0 || std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.file(now);
        let fresh = !path.exists();
        let appended = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| file.write_all(&vec![b'.'; points as usize]));
        if appended.is_ok() && fresh {
            self.clear_before(&path);
        }
    }

    /// Points spent in the hour of `now`.
    pub fn spent(&self, now: Timestamp) -> u32 {
        std::fs::metadata(self.file(now))
            .map_or(0, |meta| meta.len().try_into().unwrap_or(u32::MAX))
    }

    /// When background work may go on again, while the hour of `now` is
    /// past [`SOFT_CAP`]: the next hour.
    pub fn held_until(&self, now: Timestamp) -> Option<Timestamp> {
        (self.spent(now) >= SOFT_CAP).then(|| next_hour(now))
    }

    fn file(&self, now: Timestamp) -> PathBuf {
        self.dir.join(now.as_second().div_euclid(3600).to_string())
    }

    fn clear_before(&self, keep: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.path() != keep {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// The start of the clock hour after `now`'s.
fn next_hour(now: Timestamp) -> Timestamp {
    let hour = now.as_second().div_euclid(3600) + 1;
    Timestamp::from_second(hour * 3600).unwrap_or(now + SignedDuration::from_hours(1))
}

/// A reply that showed a budget running low: under [`LOW`] left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Low {
    /// GitHub's name for it: `graphql` or `core`.
    pub budget: String,
    pub remaining: i64,
    /// When it fills again, as GitHub said.
    pub reset: Option<Timestamp>,
}

impl Low {
    /// What the status line says: `GitHub: 150 GraphQL points left
    /// until 15:00, shared with your other tools`.
    pub fn note(&self) -> String {
        let what = match self.budget.as_str() {
            "graphql" => "GraphQL points",
            "core" => "REST requests",
            other => other,
        };
        let until = self
            .reset
            .map(|at| {
                let local = at.to_zoned_datetime(jiff::tz::TimeZone::system());
                format!(" until {}", local.strftime("%H:%M"))
            })
            .unwrap_or_default();
        format!(
            "GitHub: {} {what} left{until}, shared with your other tools",
            self.remaining
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    #[test]
    fn every_hemlock_on_the_machine_counts_into_one_hour() {
        let dir = tempfile::tempdir().unwrap();
        let start = at(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    // A HemLock of its own: nothing is shared but the folder.
                    let pane = Ledger::new(dir.path());
                    for _ in 0..50 {
                        pane.charge(3, start);
                    }
                });
            }
        });
        assert_eq!(Ledger::new(dir.path()).spent(start), 8 * 50 * 3);
    }

    #[test]
    fn the_hour_turning_starts_the_count_over_and_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(dir.path());
        let hour = at(0).as_second().div_euclid(3600) * 3600;
        let start = Timestamp::from_second(hour).unwrap();
        ledger.charge(SOFT_CAP - 1, start);
        assert_eq!(ledger.held_until(start), None);
        ledger.charge(1, start + SignedDuration::from_mins(59));
        let next = start + SignedDuration::from_hours(1);
        assert_eq!(ledger.held_until(start), Some(next));
        assert_eq!(ledger.spent(next), 0);
        assert_eq!(ledger.held_until(next), None);
        ledger.charge(2, next);
        assert_eq!(
            std::fs::read_dir(dir.path().join("spend")).unwrap().count(),
            1,
            "the hour before is cleared"
        );
        assert_eq!(ledger.spent(next), 2);
    }
}

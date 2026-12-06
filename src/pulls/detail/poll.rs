//! When the Checks tab asks GitHub for its checks again: every 10 s at
//! first, twice as long after each ask that changed nothing, up to 2 min;
//! never for a check that may never report, past 15 min without a change,
//! nor past 2 h without the person asking; and not before GitHub's rate
//! limit says so. Times come in from outside, so tests use fixed ones.

use jiff::{SignedDuration, Timestamp};
use std::time::Duration;

/// The first wait, and the wait after a change.
pub const FIRST: Duration = Duration::from_secs(10);
/// The longest wait while nothing changes.
const LONGEST: Duration = Duration::from_secs(120);
/// How long checks that are only queued or waiting are watched without a
/// change: a self-hosted runner that's offline, an environment waiting
/// for approval or a status that never reports would be watched forever.
const STUCK: SignedDuration = SignedDuration::from_mins(15);
/// How long checks are watched without the person asking.
const CAP: SignedDuration = SignedDuration::from_hours(2);
/// The first pause after GitHub's rate limit refuses an ask, doubled while
/// it keeps refusing, up to [`LONGEST_PAUSE`].
const FIRST_PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(15 * 60);

/// What's left to watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    /// Every check is done.
    Nothing,
    /// Only checks that are queued or waiting, which may never start.
    Waiting,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Stuck,
    Cap,
}

#[derive(Debug)]
pub struct Poll {
    wait: Duration,
    /// When the next ask is due; `None` while nothing is to be asked.
    next: Option<Timestamp>,
    /// An answer changed what the tab shows since the last ask.
    changed: bool,
    last_change: Timestamp,
    /// When the person last asked for fresh checks.
    last_asked: Timestamp,
    pause: Option<Duration>,
    paused_until: Option<Timestamp>,
    stop: Option<Stop>,
}

fn after(at: Timestamp, wait: Duration) -> Timestamp {
    at + SignedDuration::try_from(wait).unwrap_or(SignedDuration::MAX)
}

impl Poll {
    pub fn new(now: Timestamp) -> Poll {
        Poll {
            wait: FIRST,
            next: None,
            changed: false,
            last_change: now,
            last_asked: now,
            pause: None,
            paused_until: None,
            stop: None,
        }
    }

    /// The person asked for fresh checks: `R`, opening a job, or coming
    /// back to the tab. Watching starts over, though not inside a rate
    /// limit's pause.
    pub fn reset(&mut self, now: Timestamp) {
        self.wait = FIRST;
        self.last_asked = now;
        self.last_change = now;
        self.changed = false;
        self.stop = None;
        self.next = Some(self.not_before(after(now, FIRST)));
    }

    /// An answer changed what the tab shows: the next ask comes soon.
    pub fn changed(&mut self, now: Timestamp) {
        self.wait = FIRST;
        self.changed = true;
        self.last_change = now;
        if self.stop.is_none() {
            let soon = self.not_before(after(now, FIRST));
            self.next = Some(self.next.map_or(soon, |next| next.min(soon)));
        }
    }

    /// GitHub's rate limit refused an ask: nothing is asked until the
    /// pause is over.
    pub fn limited(&mut self, now: Timestamp) {
        let pause = self
            .pause
            .map_or(FIRST_PAUSE, |p| (p * 2).min(LONGEST_PAUSE));
        self.pause = Some(pause);
        let until = after(now, pause);
        self.paused_until = Some(until);
        if self.stop.is_none() {
            self.next = Some(self.next.map_or(until, |next| next.max(until)));
        }
    }

    /// An answer the rate limit didn't refuse. Once it comes after the
    /// pause, the next refusal pauses for the first length again; one
    /// that was on its way during the pause doesn't say the limit is over.
    pub fn answered(&mut self, now: Timestamp) {
        if self.paused_until.is_none_or(|until| until <= now) {
            self.pause = None;
        }
    }

    pub fn next(&self) -> Option<Timestamp> {
        self.next
    }

    pub fn due(&self, now: Timestamp) -> bool {
        self.next.is_some_and(|next| next <= now)
    }

    /// Nothing is asked until the person comes back to the tab.
    pub fn suspend(&mut self) {
        self.next = None;
    }

    /// An ask is due: whether to make it, given what's left to watch. The
    /// wait grows when nothing changed since the last one.
    pub fn tick(&mut self, now: Timestamp, watch: Watch) -> bool {
        self.next = None;
        if watch == Watch::Nothing {
            return false;
        }
        if now.duration_since(self.last_asked) >= CAP {
            self.stop = Some(Stop::Cap);
            return false;
        }
        if watch == Watch::Waiting && now.duration_since(self.last_change) >= STUCK {
            self.stop = Some(Stop::Stuck);
            return false;
        }
        if !self.changed {
            self.wait = (self.wait * 2).min(LONGEST);
        }
        self.changed = false;
        self.next = Some(self.not_before(after(now, self.wait)));
        true
    }

    /// Why the checks aren't being asked for, when it's worth saying.
    pub fn note(&self, now: Timestamp) -> Option<String> {
        if let Some(until) = self.paused_until.filter(|&u| u > now) {
            let secs = until.duration_since(now).as_secs();
            return Some(format!(
                "GitHub's rate limit: checking again in {}",
                super::draw::duration(Some(SignedDuration::from_secs(secs)))
            ));
        }
        match self.stop? {
            Stop::Stuck => {
                Some("Stopped checking: nothing changed in 15 min · R checks again".to_owned())
            }
            Stop::Cap => Some("Stopped checking after 2 h · R checks again".to_owned()),
        }
    }

    /// `at`, or the end of the rate limit's pause if that's later.
    pub fn not_before(&self, at: Timestamp) -> Timestamp {
        self.paused_until.map_or(at, |until| at.max(until))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    /// The waits between asks, ticking each time one is due, with
    /// `changes` at the asks' answers by index.
    fn waits(poll: &mut Poll, asks: usize, changes: &[usize]) -> Vec<i64> {
        let mut out = Vec::new();
        for ask in 0..asks {
            let now = poll.next().unwrap();
            assert!(poll.tick(now, Watch::Running));
            if changes.contains(&ask) {
                poll.changed(now);
            }
            out.push(poll.next().unwrap().duration_since(now).as_secs());
        }
        out
    }

    #[test]
    fn the_wait_doubles_while_nothing_changes_up_to_two_minutes() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        assert_eq!(poll.next(), Some(at(10)));
        assert_eq!(waits(&mut poll, 7, &[]), [20, 40, 80, 120, 120, 120, 120]);
    }

    #[test]
    fn a_change_brings_the_wait_back_to_ten_seconds() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        assert_eq!(waits(&mut poll, 6, &[3]), [20, 40, 80, 10, 10, 20]);
    }

    #[test]
    fn asking_again_starts_at_ten_seconds() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        waits(&mut poll, 4, &[]);
        poll.reset(at(500));
        assert_eq!(poll.next(), Some(at(510)));
    }

    #[test]
    fn nothing_left_to_watch_stops_without_a_note() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        assert!(!poll.tick(at(10), Watch::Nothing));
        assert_eq!(poll.next(), None);
        assert_eq!(poll.note(at(10)), None);
    }

    #[test]
    fn checks_only_waiting_stop_after_fifteen_minutes_without_a_change() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        let mut asks = 0;
        while let Some(next) = poll.next() {
            if !poll.tick(next, Watch::Waiting) {
                break;
            }
            asks += 1;
        }
        assert_eq!(asks, 10, "ten asks in fifteen minutes");
        assert_eq!(
            poll.note(at(2000)).as_deref(),
            Some("Stopped checking: nothing changed in 15 min · R checks again")
        );
        poll.reset(at(2000));
        assert_eq!(poll.note(at(2000)), None);
        assert!(poll.tick(at(2010), Watch::Waiting), "R watches again");
    }

    #[test]
    fn a_refusal_never_brings_a_backed_off_ask_sooner() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        waits(&mut poll, 4, &[]);
        let next = poll.next().unwrap();
        let now = Timestamp::from_second(next.as_second() - 100).unwrap();
        poll.limited(now);
        assert_eq!(
            poll.next(),
            Some(next),
            "the 120 s wait outlasts the 60 s pause"
        );
    }

    #[test]
    fn a_running_check_is_watched_past_fifteen_minutes() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        assert!(poll.tick(at(16 * 60), Watch::Running));
    }

    #[test]
    fn watching_stops_after_two_hours_without_the_person_asking() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        for minute in 1..120 {
            poll.changed(at(minute * 60));
            assert!(poll.tick(at(minute * 60), Watch::Running), "{minute}");
        }
        assert!(!poll.tick(at(7200), Watch::Running));
        assert_eq!(poll.next(), None);
        assert_eq!(
            poll.note(at(7200)).as_deref(),
            Some("Stopped checking after 2 h · R checks again")
        );
        poll.changed(at(7210));
        assert_eq!(poll.next(), None, "a change it hears of doesn't restart it");
    }

    #[test]
    fn the_rate_limit_pauses_a_minute_doubling_up_to_fifteen() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        let mut pauses = Vec::new();
        let mut now = at(10);
        for _ in 0..6 {
            poll.limited(now);
            let next = poll.next().unwrap();
            pauses.push(next.duration_since(now).as_secs());
            now = next;
        }
        assert_eq!(pauses, [60, 120, 240, 480, 900, 900]);
        poll.answered(after(now, Duration::from_secs(1)));
        poll.limited(now);
        assert_eq!(poll.next(), Some(after(now, FIRST_PAUSE)));
    }

    #[test]
    fn nothing_brings_an_ask_inside_the_pause() {
        let mut poll = Poll::new(at(0));
        poll.reset(at(0));
        poll.limited(at(10));
        assert_eq!(
            poll.note(at(10)).as_deref(),
            Some("GitHub's rate limit: checking again in 1m 0s")
        );
        poll.changed(at(20));
        assert_eq!(poll.next(), Some(at(70)), "a change");
        poll.reset(at(30));
        assert_eq!(poll.next(), Some(at(70)), "the person asking");
        poll.answered(at(40));
        poll.limited(at(50));
        assert_eq!(poll.next(), Some(at(170)), "an answer on its way during it");
        assert!(poll.tick(at(170), Watch::Running));
        assert_eq!(poll.note(at(170)), None);
    }
}

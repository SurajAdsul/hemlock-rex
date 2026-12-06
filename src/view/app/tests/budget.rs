//! What everyday use costs GitHub's rate limits, which the person's gh
//! token shares with every other tool. Each test drives the real screens
//! and viewer over the fake forge, charged by `forge::meter`, on a
//! simulated clock, and fails when its GraphQL points or REST requests go
//! over what the code spent when the test was written. A change that
//! spends less should lower the budget with it.

use super::*;
use crate::forge::meter::{Call, Metered, Spend};
use crate::forge::{CheckJob, JobRun, Outcome, PrPatch, Rows, Step};
use jiff::{SignedDuration, Timestamp};
use ratatui::crossterm::event::KeyCode;

fn t0() -> Timestamp {
    "2026-12-06T00:00:00Z".parse().unwrap()
}

fn mins(n: i64) -> SignedDuration {
    SignedDuration::from_mins(n)
}

fn secs(n: i64) -> SignedDuration {
    SignedDuration::from_secs(n)
}

const PRS: u64 = 30;

/// cli/cli with 30 open PRs, each with the recorded page and threads,
/// `checks`, and a patch of its own at the head the page names, whose four
/// blobs are its own too.
fn cli(checks: Vec<CheckGroup>) -> Fake {
    let (page, threads, _, _) = crate::forge::github::sample().unwrap();
    let head = head_of(&page);
    let mut patches = HashMap::new();
    let mut blobs = HashMap::new();
    for n in 1..=PRS {
        let id = |k: u64| format!("{:07x}", 0x100_0000 + n * 4 + k);
        let mut diff = String::new();
        let paths = [
            "pkg/cmd/issue/develop/develop.go",
            "pkg/cmd/issue/develop/develop_test.go",
        ];
        for (k, path) in (0..).zip(paths) {
            let (old, new) = (id(2 * k), id(2 * k + 1));
            diff += &format!(
                "diff --git a/{path} b/{path}\nindex {old}..{new} 100644\n\
                 --- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-before\n+after #{n}\n"
            );
            blobs.insert(old, "before\n".to_owned());
            blobs.insert(new, format!("after #{n}\n"));
        }
        let head = head.clone();
        patches.insert(n, PrPatch { diff, head });
    }
    let rows = (1..=PRS).map(crate::pulls::section::tests::row).collect();
    Fake {
        listing: Some(Listing {
            scope: Scope::Repo("cli/cli".parse().unwrap()),
            state: ItemState::Open,
            rows: Rows::Prs(rows),
            fetched: t0(),
            quick: false,
            warning: None,
        }),
        detail: Some(page),
        threads,
        checks: checks.into(),
        patches,
        blobs,
        ..Fake::default()
    }
}

/// The recorded checks, all finished.
fn finished() -> Vec<CheckGroup> {
    crate::forge::github::sample().unwrap().2
}

const JOB: u64 = 42;
const STEPS: u32 = 15;

/// One workflow run with one job, `JOB`, as `outcome`.
fn one_job(outcome: Outcome) -> Vec<CheckGroup> {
    let done = outcome.finished();
    vec![CheckGroup {
        name: "ci".into(),
        run: Some(9),
        number: Some(1),
        attempt: None,
        commit: head_of(&detail()).oid,
        jobs: vec![CheckJob {
            id: Some(JOB),
            name: "test".into(),
            outcome,
            started: Some(t0()),
            finished: done.then(|| t0() + mins(i64::from(STEPS))),
            url: Some(format!(
                "https://github.com/cli/cli/actions/runs/9/job/{JOB}"
            )),
        }],
    }]
}

/// `JOB` with `step` of its `STEPS` running, a minute each; past the last
/// one, passed.
fn job_at(step: u32) -> JobRun {
    let at = |n: u32| t0() + mins(i64::from(n));
    let steps = (1..=STEPS)
        .map(|n| Step {
            number: n,
            name: format!("Step {n}"),
            outcome: match n.cmp(&step) {
                std::cmp::Ordering::Less => Outcome::Passed,
                std::cmp::Ordering::Equal => Outcome::Running,
                std::cmp::Ordering::Greater => Outcome::Queued,
            },
            started: (n <= step).then(|| at(n - 1)),
            finished: (n < step).then(|| at(n)),
        })
        .collect();
    let done = step > STEPS;
    JobRun {
        outcome: if done {
            Outcome::Passed
        } else {
            Outcome::Running
        },
        started: Some(t0()),
        finished: done.then(|| at(STEPS)),
        steps,
    }
}

/// cli/cli with `JOB` running its first step on every PR, and the log it
/// will have.
fn cli_running() -> Fake {
    let fake = cli(one_job(Outcome::Running));
    fake.runs.lock().unwrap().insert(JOB, job_at(1));
    let log = (1..=STEPS)
        .map(|n| {
            format!(
                "2026-12-06T00:{:02}:01.0000000Z ##[group]Run step {n}\n",
                n - 1
            )
        })
        .collect();
    Fake {
        logs: [(JOB, log)].into(),
        ..fake
    }
}

/// `JOB` moves on to `step`; past the last, it has finished, in its
/// steps and in the checks.
fn move_job(fake: &Fake, step: u32) {
    fake.runs.lock().unwrap().insert(JOB, job_at(step));
    if step > STEPS {
        *fake.checks.lock().unwrap() = one_job(Outcome::Passed);
    }
}

/// One viewer, and when each wake a screen asked for falls due on the
/// simulated clock: the viewer keeps a wake as an `Instant`.
struct Pane {
    app: App,
    rx: Receiver<Msg>,
    due: HashMap<Instant, Timestamp>,
}

impl Pane {
    fn new(
        home: &Path,
        forge: &Arc<Metered>,
        screen: Box<dyn Screen>,
        effects: Vec<Effect>,
    ) -> Pane {
        let (tx, rx) = mpsc::channel();
        let env = Env {
            forge: forge.clone(),
            dirs: Dirs::under(home),
            open: |_| Ok(vec![]),
            block: None,
        };
        let mut pane = Pane {
            app: App::new(screen, env, tx),
            rx,
            due: HashMap::new(),
        };
        pane.run(effects);
        pane
    }

    /// The cli/cli list, once its full listing is in.
    fn list(home: &Path, forge: &Arc<Metered>) -> Pane {
        let (list, effects) = crate::pulls::list::List::new(
            Some("cli/cli".parse().unwrap()),
            &crate::config::PullsConfig::default(),
        );
        let mut pane = Pane::new(home, forge, Box::new(list), effects);
        pane.until(|msg| {
            matches!(msg, Msg::Done(done) if matches!(**done,
                Done::Listing { kind: Kind::Prs, provisional: false, .. }))
        });
        pane
    }

    /// PR `number`'s page, opened alone.
    fn page(home: &Path, forge: &Arc<Metered>, number: u64) -> Pane {
        let (page, effects) = Page::new(item(number), None, None, true);
        Pane::new(home, forge, Box::new(page), effects)
    }

    fn run(&mut self, effects: Vec<Effect>) {
        assert!(self.app.run_effects(effects).unwrap(), "the viewer quit");
        let (now, sim) = (Instant::now(), crate::clock::now());
        for at in self.app.stack.iter().filter_map(|slot| slot.wake) {
            self.due.entry(at).or_insert_with(|| {
                let left = at.saturating_duration_since(now).as_micros().div_ceil(1000);
                sim + SignedDuration::from_millis(i64::try_from(left).unwrap().max(1))
            });
        }
    }

    fn key(&mut self, code: KeyCode) {
        let effects = self
            .app
            .handle(Msg::Input(Event::Key(KeyEvent::from(code))));
        self.run(effects);
    }

    fn keys(&mut self, keys: &str) {
        for c in keys.chars() {
            self.key(match c {
                '\r' => KeyCode::Enter,
                c => KeyCode::Char(c),
            });
        }
    }

    /// When the top screen's wake falls due.
    fn next_due(&self) -> Option<Timestamp> {
        let at = self.app.stack.last()?.wake?;
        Some(self.due[&at])
    }

    fn wake(&mut self) {
        let at = self.app.stack.last().and_then(|s| s.wake).unwrap();
        self.due.remove(&at);
        let effects = self.app.wake_due(at);
        self.run(effects);
    }

    /// Hands the viewer what its jobs bring until none comes for a while;
    /// whether any came.
    fn drain(&mut self) -> bool {
        let mut came = false;
        while let Ok(msg) = self.rx.recv_timeout(Duration::from_millis(50)) {
            let effects = self.app.handle(msg);
            self.run(effects);
            came = true;
        }
        came
    }

    /// Hands the viewer what its jobs bring until one is `wanted`.
    fn until(&mut self, wanted: impl Fn(&Msg) -> bool) {
        loop {
            let msg = self
                .rx
                .recv_timeout(Duration::from_secs(10))
                .expect("what the test waits for came");
            let hit = wanted(&msg);
            let effects = self.app.handle(msg);
            self.run(effects);
            if hit {
                return;
            }
        }
    }

    /// Enter on the Code tab: the PR's diff, once its load says it's
    /// current.
    fn open_diff(&mut self) {
        self.key(KeyCode::Enter);
        self.until(|msg| {
            matches!(msg, Msg::Done(done)
                if matches!(**done, Done::Diff(crate::diff::Done::Current { .. })))
        });
    }

    /// A page part or a patch prefetch is under way.
    fn busy(&self) -> bool {
        !self.app.fetching.is_empty() || self.app.patches.running.is_some()
    }
}

/// Until every pane's jobs are in and nothing more comes.
fn settle(panes: &mut [&mut Pane], meter: &Metered) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mut came = false;
        for pane in panes.iter_mut() {
            came |= pane.drain();
        }
        if !came && meter.idle() && panes.iter().all(|p| !p.busy()) {
            return;
        }
        assert!(Instant::now() < deadline, "the viewer kept working");
    }
}

/// Moves the simulated clock to `until`, waking each pane's top screen
/// when the time it asked for comes, as the viewer's loop does, and
/// handing it what that brings.
fn advance(panes: &mut [&mut Pane], meter: &Metered, until: Timestamp) {
    settle(panes, meter);
    for _ in 0..10_000 {
        let next = (0..panes.len())
            .filter_map(|i| Some((panes[i].next_due()?, i)))
            .min();
        let Some((due, i)) = next.filter(|(due, _)| *due <= until) else {
            crate::clock::set(until);
            return;
        };
        crate::clock::set(due.max(crate::clock::now()));
        panes[i].wake();
        settle(panes, meter);
    }
    panic!("a screen kept asking to be woken at once");
}

fn wait(panes: &mut [&mut Pane], meter: &Metered, by: SignedDuration) {
    advance(panes, meter, crate::clock::now() + by);
}

/// Fails when `spent` goes over `points` or `rest`, saying what it spent.
#[track_caller]
fn within(spent: &Spend, points: u32, rest: u32) {
    assert!(
        spent.points() <= points && spent.rest() <= rest,
        "over budget: spent {spent}; the budget is {points} points and {rest} REST"
    );
}

/// The PRs whose page was read since `from` in `fake`'s record.
fn read_since(fake: &Fake, from: usize) -> Vec<u64> {
    fake.asked.lock().unwrap()[from..]
        .iter()
        .filter_map(|asked| asked.strip_prefix("detail #")?.parse().ok())
        .collect()
}

/// Each of `moves` (`None` for the row the list opened on), then `rest`,
/// noting when each PR's page was read, and failing when one is read
/// again within `READ_AHEAD_FRESH`, 5 min.
fn scroll(
    list: &mut Pane,
    fake: &Fake,
    meter: &Metered,
    moves: impl Iterator<Item = Option<KeyCode>>,
    rest: SignedDuration,
    reads: &mut HashMap<u64, Timestamp>,
) {
    for key in moves {
        if let Some(key) = key {
            list.key(key);
        }
        let (from, at) = (fake.asked.lock().unwrap().len(), crate::clock::now());
        wait(&mut [list], meter, rest);
        for number in read_since(fake, from) {
            if let Some(last) = reads.get(&number) {
                assert!(
                    at.duration_since(*last) >= READ_AHEAD_FRESH,
                    "#{number}'s copy from {last} was read again at {at}"
                );
            }
            reads.insert(number, at);
        }
    }
}

/// The row the list opened on, then down the rest.
fn down() -> impl Iterator<Item = Option<KeyCode>> {
    std::iter::once(None).chain(std::iter::repeat_n(Some(KeyCode::Down), PRS as usize - 1))
}

fn metered(fake: &Arc<Fake>) -> Arc<Metered> {
    Arc::new(Metered::new(fake.clone()))
}

/// The cli/cli list loading with no cache, then the cursor resting 3 s on
/// each of its 30 rows: each rest reads the row's page ahead. 65 points
/// and no REST: the list 5 (quick 1, full 3, issues 1), and per row its
/// page 2 (item with threads, checks). It was 155 and 30 REST when the
/// threads were a call of their own, 3 a page, and each row's patch was
/// fetched ahead too (head check and blobs 2, diff 1 REST); now only an
/// opened page's is.
#[test]
fn scrolling_down_30_rows() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli(finished()));
    let meter = metered(&fake);
    let mut list = Pane::list(home.path(), &meter);
    let mut reads = HashMap::new();
    scroll(&mut list, &fake, &meter, down(), secs(3), &mut reads);
    assert_eq!(reads.len(), 30, "every row was read ahead");
    within(&meter.spent(), 65, 0);
}

/// As [`scrolling_down_30_rows`], then straight back up the rows 1 s on
/// each, so the way back is within 5 min of the way down: a copy read in
/// the last 5 min isn't read again. The way back costs nothing. It cost
/// 46 points while a copy was fresh for 30 s: the 6 rows read in the last
/// 30 s cost nothing, the other 23 their page, 2 each (69 at 3 a page).
#[test]
fn scrolling_back_up_within_5_min() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli(finished()));
    let meter = metered(&fake);
    let mut list = Pane::list(home.path(), &meter);
    let mut reads = HashMap::new();
    scroll(&mut list, &fake, &meter, down(), secs(3), &mut reads);
    let down = meter.spent();
    let up = std::iter::repeat_n(Some(KeyCode::Up), PRS as usize - 1);
    scroll(&mut list, &fake, &meter, up, secs(1), &mut reads);
    within(&meter.spent().since(&down), 0, 0);
}

/// From the loaded list, 5 PRs one after another: each read ahead by the
/// rest, opened, every tab visited 3 s, the diff opened from the Code tab
/// and closed, and back to the list. 35 points and 5 REST, 7 and 1 per
/// PR: the read-ahead 2, its patch's head check and blobs 2 and diff 1
/// REST, opening the page fetches it again 2, and the diff checks its
/// kept patch is current 1. The finished checks are never polled. It was
/// 45, 9 per PR, at 3 a page.
#[test]
fn opening_5_prs_and_every_tab() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli(finished()));
    let meter = metered(&fake);
    let mut list = Pane::list(home.path(), &meter);
    settle(&mut [&mut list], &meter);
    let loaded = meter.spent();
    for pr in 0..5 {
        if pr > 0 {
            list.key(KeyCode::Down);
        }
        wait(&mut [&mut list], &meter, secs(3));
        list.key(KeyCode::Enter);
        for tab in "12345".chars() {
            list.keys(&tab.to_string());
            wait(&mut [&mut list], &meter, secs(3));
        }
        list.open_diff();
        wait(&mut [&mut list], &meter, secs(3));
        list.keys("q");
        wait(&mut [&mut list], &meter, secs(3));
        list.keys("q");
        wait(&mut [&mut list], &meter, secs(3));
    }
    within(&meter.spent().since(&loaded), 35, 5);
}

/// A PR page on the Checks tab with its one running job open for 15 min,
/// the job moving to its next step each minute, then finishing. 12 points
/// and 18 REST: the page 2, its patch 2 and 1 REST, the checks every
/// 2 min while the job is open, 8 points, and the job's steps 54 times on
/// the poll's waits, 16 of them changed at 1 REST each (opened, 14 moves,
/// finished) and 38 unchanged 304s that cost nothing; then the log, once,
/// 1 REST. It was 57 points while the checks came with each ask for the
/// steps, 53 times (58 at 3 a page).
#[test]
fn watching_a_running_job_for_15_min() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli_running());
    let meter = metered(&fake);
    let mut page = Pane::page(home.path(), &meter, 1);
    settle(&mut [&mut page], &meter);
    page.keys("4\r");
    for minute in 1..=STEPS {
        advance(&mut [&mut page], &meter, t0() + mins(i64::from(minute)));
        move_job(&fake, minute + 1);
    }
    advance(&mut [&mut page], &meter, t0() + mins(30));
    let spent = meter.spent();
    assert_eq!(spent.count(Call::JobLog), 1, "its log, once: {spent}");
    within(&spent, 12, 18);
}

/// A PR page on the Checks tab whose only check is a commit status that's
/// pending, so it reads as waiting, left open 30 min. 14 points (15 at 3
/// a page) and 1 REST: the page 2, its patch 2 and 1 REST, and 10 polls
/// of the checks in the first 15 min, none after.
#[test]
fn a_pending_status_watched_for_30_min() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let pending = CheckGroup {
        name: "Statuses".into(),
        run: None,
        number: None,
        attempt: None,
        commit: head_of(&detail()).oid,
        jobs: vec![CheckJob {
            id: None,
            name: "ci/expected".into(),
            outcome: Outcome::Waiting,
            started: None,
            finished: None,
            url: Some("https://ci.example/1".into()),
        }],
    };
    let fake = Arc::new(cli(vec![pending]));
    let meter = metered(&fake);
    let mut page = Pane::page(home.path(), &meter, 1);
    settle(&mut [&mut page], &meter);
    page.keys("4");
    advance(&mut [&mut page], &meter, t0() + mins(30));
    within(&meter.spent(), 14, 1);
}

/// Two panes on cli/cli sharing one cache, the second opened once the
/// first's list is in: both rest 3 s on each of the same 10 rows, then
/// both open the same PR's running job on its Checks tab for 5 min, the
/// job moving to its next step each minute. The
/// lists 9 (the first's quick 1, each full 3 and issues 1), the first
/// pane's read-ahead of the 10 pages 20 (the second finds the first's
/// copies on disk under 5 min old and reads none; it read all 10 again, 129
/// points in all at 3 a page, when only the copy in memory counted), each
/// pane's open of the page 4, the opened PR's patch once 2 and 1 REST
/// (the second pane finds it kept), 4 asks for the checks, 2 a pane, one
/// every 2 min while the job is open, and the job's steps changed 10
/// times, 5 a pane, at 1 REST each: 39 points and 11 REST. It was 69
/// while the checks came with each ask for the steps (34 asks), 99 at 3 a
/// page, and 87 and 20 REST while each of the 10 rows' patches was
/// fetched ahead.
#[test]
fn two_panes_on_one_repo() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli_running());
    let meter = metered(&fake);
    let mut a = Pane::list(home.path(), &meter);
    settle(&mut [&mut a], &meter);
    let mut b = Pane::list(home.path(), &meter);
    for row in 0..10 {
        if row > 0 {
            a.key(KeyCode::Down);
            b.key(KeyCode::Down);
        }
        wait(&mut [&mut a, &mut b], &meter, secs(3));
    }
    for pane in [&mut a, &mut b] {
        pane.keys("\r4\r");
    }
    let opened = crate::clock::now();
    for minute in 1..=5 {
        advance(&mut [&mut a, &mut b], &meter, opened + mins(minute));
        move_job(&fake, u32::try_from(minute).unwrap() + 1);
    }
    within(&meter.spent(), 39, 11);
}

/// Past 1,000 points this hour, spent by this HemLock or any other on the
/// machine: resting on rows reads none ahead, an opened page fetches no
/// patch ahead, and its Checks tab asks for the checks every 2 min, where
/// it asked 8 times in 10 min; opening the page, `R` and the diff still
/// run. The hour turning lifts it.
#[test]
fn past_the_hours_spend_only_what_the_person_asks_for_runs() {
    let home = tempfile::tempdir().unwrap();
    crate::clock::set(t0());
    let fake = Arc::new(cli_running());
    let meter = metered(&fake);
    crate::forge::spend::Ledger::new(&Dirs::under(home.path()).cache)
        .charge(crate::forge::spend::SOFT_CAP, t0());
    let mut list = Pane::list(home.path(), &meter);
    let mut reads = HashMap::new();
    let before = meter.spent();
    let rows = std::iter::once(None).chain(std::iter::repeat_n(Some(KeyCode::Down), 4));
    scroll(&mut list, &fake, &meter, rows, secs(3), &mut reads);
    assert_eq!(
        meter.spent().since(&before),
        Spend::default(),
        "no read-ahead"
    );
    let said = list.app.message.as_ref().map(|m| m.text.clone());
    assert!(
        said.as_deref()
            .is_some_and(|s| s.starts_with("Over 1000 GitHub points this hour")),
        "{said:?}"
    );

    let before = meter.spent();
    list.key(KeyCode::Enter);
    list.keys("4");
    wait(&mut [&mut list], &meter, mins(10));
    let spent = meter.spent().since(&before);
    assert_eq!(spent.count(Call::Detail), 1, "the page, opened: {spent}");
    assert_eq!(spent.count(Call::Diff), 0, "no patch ahead: {spent}");
    assert_eq!(
        spent.count(Call::Checks),
        1 + 5,
        "opened, then every 2 min: {spent}"
    );

    let before = meter.spent();
    list.keys("R");
    settle(&mut [&mut list], &meter);
    list.keys("5");
    list.open_diff();
    let spent = meter.spent().since(&before);
    assert_eq!(
        (spent.count(Call::Detail), spent.count(Call::Diff)),
        (1, 1),
        "R and the diff: {spent}"
    );

    list.keys("qq");
    advance(
        &mut [&mut list],
        &meter,
        t0() + SignedDuration::from_hours(1),
    );
    let before = meter.spent();
    list.key(KeyCode::Down);
    wait(&mut [&mut list], &meter, secs(3));
    assert_eq!(
        meter.spent().since(&before).count(Call::Detail),
        1,
        "read ahead again"
    );
}

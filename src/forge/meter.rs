//! A forge that charges each call to any other forge what it costs on
//! GitHub, for the budget tests: GraphQL points against the hourly 5,000,
//! and REST requests against the core 5,000. The person's gh token shares
//! both with every other tool they run.

use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A call as GitHub prices it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Call {
    ListQuick,
    ListQueueQuick,
    ListRepo,
    ListQueue,
    ListIssues,
    ListQueueIssues,
    Detail,
    Threads,
    Checks,
    Head,
    /// The open PR from a branch: one REST call.
    BranchPr,
    Blobs,
    Diff,
    JobLog,
    /// A job's steps that changed since the tag asked with.
    StepsChanged,
    /// A `304 Not Modified` for a job's steps.
    StepsUnchanged,
    /// A comment, review or merge: none is part of a budget scenario.
    Write,
}

impl Call {
    /// GraphQL points and REST requests. A GraphQL call costs what its
    /// document does (`github::points`, the table the live count charges
    /// by too); a REST call 1, but a 304 moved the core counter by 0 in
    /// 10 tries (2026-12-06).
    fn cost(self) -> (u32, u32) {
        let document = match self {
            Call::Diff | Call::JobLog | Call::StepsChanged | Call::BranchPr => return (0, 1),
            Call::StepsUnchanged | Call::Write => return (0, 0),
            Call::ListQuick => "RepoPrsQuick",
            Call::ListQueueQuick => "QueuePrsQuick",
            Call::ListRepo => "RepoPrs",
            Call::ListQueue => "QueuePrs",
            Call::ListIssues => "RepoIssues",
            Call::ListQueueIssues => "QueueIssues",
            Call::Detail => "Detail",
            Call::Threads => "Threads",
            Call::Checks => "Checks",
            Call::Head => "Head",
            Call::Blobs => "Blobs",
        };
        (super::github::points(document), 0)
    }
}

/// What calls were made, and so what they cost.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spend(BTreeMap<Call, u32>);

impl Spend {
    pub fn points(&self) -> u32 {
        self.0.iter().map(|(call, n)| call.cost().0 * n).sum()
    }

    pub fn rest(&self) -> u32 {
        self.0.iter().map(|(call, n)| call.cost().1 * n).sum()
    }

    pub fn count(&self, call: Call) -> u32 {
        self.0.get(&call).copied().unwrap_or(0)
    }

    /// What was spent after `before`.
    pub fn since(&self, before: &Spend) -> Spend {
        Spend(
            self.0
                .iter()
                .map(|(call, n)| (*call, n - before.count(*call)))
                .filter(|(_, n)| *n > 0)
                .collect(),
        )
    }
}

impl fmt::Display for Spend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} points, {} REST:", self.points(), self.rest())?;
        for (call, n) in &self.0 {
            write!(f, " {call:?} {n}")?;
        }
        Ok(())
    }
}

pub struct Metered {
    inner: Arc<dyn Forge>,
    spent: Mutex<Spend>,
    /// Calls under way, which are charged once they answer.
    running: AtomicUsize,
}

impl Metered {
    pub fn new(inner: Arc<dyn Forge>) -> Metered {
        Metered {
            inner,
            spent: Mutex::default(),
            running: AtomicUsize::new(0),
        }
    }

    pub fn spent(&self) -> Spend {
        self.spent.lock().unwrap().clone()
    }

    /// No call is under way.
    pub fn idle(&self) -> bool {
        self.running.load(Ordering::SeqCst) == 0
    }

    /// Makes a call, then charges what `price` says its answer cost.
    fn charge<T>(&self, call: impl FnOnce() -> T, price: impl FnOnce(&T) -> Call) -> T {
        self.running.fetch_add(1, Ordering::SeqCst);
        let answer = call();
        *self
            .spent
            .lock()
            .unwrap()
            .0
            .entry(price(&answer))
            .or_default() += 1;
        self.running.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}

impl Forge for Metered {
    fn list(
        &self,
        scope: &Scope,
        state: ItemState,
        kind: Kind,
        depth: Depth,
    ) -> Result<Listing, ForgeError> {
        let call = match (kind, depth, scope) {
            (Kind::Issues, _, Scope::Repo(_)) => Call::ListIssues,
            (Kind::Issues, _, Scope::Queue) => Call::ListQueueIssues,
            (Kind::Prs, Depth::Quick, Scope::Repo(_)) => Call::ListQuick,
            (Kind::Prs, Depth::Quick, Scope::Queue) => Call::ListQueueQuick,
            (Kind::Prs, Depth::Full, Scope::Repo(_)) => Call::ListRepo,
            (Kind::Prs, Depth::Full, Scope::Queue) => Call::ListQueue,
        };
        self.charge(|| self.inner.list(scope, state, kind, depth), |_| call)
    }

    fn detail(&self, item: &ItemRef) -> Result<(Detail, ItemThreads), ForgeError> {
        self.charge(|| self.inner.detail(item), |_| Call::Detail)
    }

    fn threads(&self, pr: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        self.charge(|| self.inner.threads(pr), |_| Call::Threads)
    }

    fn running_low(&self) -> Option<spend::Low> {
        self.inner.running_low()
    }

    fn checks(&self, pr: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        self.charge(|| self.inner.checks(pr), |_| Call::Checks)
    }

    fn job_log(&self, pr: &ItemRef, job: u64) -> Result<JobLog, ForgeError> {
        self.charge(|| self.inner.job_log(pr, job), |_| Call::JobLog)
    }

    fn job_run(&self, pr: &ItemRef, job: u64, etag: Option<&str>) -> Result<JobAnswer, ForgeError> {
        self.charge(
            || self.inner.job_run(pr, job, etag),
            |answer| match answer {
                Ok(JobAnswer::Unchanged) => Call::StepsUnchanged,
                _ => Call::StepsChanged,
            },
        )
    }

    fn diff(&self, pr: &ItemRef) -> Result<String, ForgeError> {
        self.charge(|| self.inner.diff(pr), |_| Call::Diff)
    }

    fn head(&self, pr: &ItemRef) -> Result<PrHead, ForgeError> {
        self.charge(|| self.inner.head(pr), |_| Call::Head)
    }

    fn branch_pr(
        &self,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<(ItemRef, PrHead)>, ForgeError> {
        self.charge(|| self.inner.branch_pr(repo, branch), |_| Call::BranchPr)
    }

    fn blobs(
        &self,
        repo: &RepoId,
        ids: &[&str],
        max_bytes: u64,
    ) -> Result<Vec<Option<Blob>>, ForgeError> {
        self.charge(|| self.inner.blobs(repo, ids, max_bytes), |_| Call::Blobs)
    }

    fn act(&self, item: &ItemRef, action: &Action) -> Result<(), ForgeError> {
        self.charge(|| self.inner.act(item, action), |_| Call::Write)
    }

    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String, ForgeError> {
        self.charge(|| self.inner.post_comment(pr, at, body), |_| Call::Write)
    }
}

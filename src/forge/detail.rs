//! One PR or issue in full, its review threads and checks, and the actions
//! taken on it.

use super::{Ci, IssueState, ItemRef, PrState, Review, Size};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    pub item: ItemRef,
    pub url: String,
    pub title: String,
    /// Markdown, as written.
    pub body: String,
    pub author: String,
    pub created: jiff::Timestamp,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    /// Oldest first; the most recent 100 events.
    pub timeline: Vec<Event>,
    pub kind: DetailKind,
    /// GitHub's errors about what it left out of a partial reply.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetailKind {
    Pr(Box<PrDetail>),
    Issue(IssueState),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDetail {
    pub state: PrState,
    pub draft: bool,
    pub head: String,
    /// The head commit's full id, which merges and reviews are pinned to.
    pub head_oid: String,
    pub base: String,
    pub merge: MergeStatus,
    pub review: Review,
    pub ci: Ci,
    pub reviewers: Vec<Reviewer>,
    pub size: Size,
    pub files: Vec<FileChange>,
    /// The methods the repo allows, in GitHub's order.
    pub merge_methods: Vec<MergeMethod>,
}

/// Whether GitHub would merge it now, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeStatus {
    Clean,
    /// Failing checks that aren't required.
    Unstable,
    /// Required reviews or checks are missing.
    Blocked,
    /// The base has moved on and branch protection wants it up to date.
    Behind,
    Conflicting,
    Draft,
    /// Clean, with pre-receive hooks that may still refuse it.
    HasHooks,
    /// GitHub hasn't worked it out yet.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewer {
    pub login: String,
    /// `None` while the review is requested and not yet given.
    pub verdict: Option<ReviewState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub change: Change,
    pub size: Size,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Added,
    Deleted,
    Modified,
    Renamed,
    Copied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub at: jiff::Timestamp,
    pub actor: String,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    Commit { sha: String, headline: String },
    Review { state: ReviewState, body: String },
    Comment { body: String, url: String },
    ReviewRequested { reviewer: String },
    Labeled { label: String, added: bool },
    Assigned { who: String, added: bool },
    Closed { not_planned: bool },
    Reopened,
    Merged { sha: String, into: String },
    ForcePushed { before: String, after: String },
    ReadyForReview,
    ConvertedToDraft,
    Renamed { from: String, to: String },
    Referenced { from: ItemRef, title: String },
}

/// A review thread on a line of the diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// GitHub's node id, which a reply names.
    pub id: String,
    pub path: String,
    /// `None` when the line is gone from the diff (an outdated thread).
    pub line: Option<u32>,
    pub resolved: bool,
    pub outdated: bool,
    /// The end of the diff hunk the thread is on, the commented line last.
    pub hunk: Vec<String>,
    pub comments: Vec<ThreadComment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadComment {
    pub author: String,
    pub body: String,
    pub at: jiff::Timestamp,
    pub url: String,
}

impl Thread {
    /// `src/app.rs:10`, or the bare path for an outdated thread.
    pub fn place(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}", self.path),
            None => self.path.clone(),
        }
    }
}

/// A workflow run's jobs, or the commit statuses other services post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckGroup {
    pub name: String,
    /// The GitHub Actions run, which can be re-run; `None` for statuses
    /// and other apps' checks.
    pub run: Option<u64>,
    /// The run's number in its workflow and which attempt this is, as
    /// GitHub titles a run ("#4512, attempt 2").
    #[serde(default)]
    pub number: Option<u64>,
    #[serde(default)]
    pub attempt: Option<u32>,
    /// The full id of the commit it ran on.
    pub commit: String,
    pub jobs: Vec<CheckJob>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckJob {
    /// The check run's id, which names its log; `None` for a status.
    pub id: Option<u64>,
    pub name: String,
    pub outcome: Outcome,
    pub started: Option<jiff::Timestamp>,
    pub finished: Option<jiff::Timestamp>,
    pub url: Option<String>,
}

/// An Actions job as its own REST answer has it: its state and its steps.
/// The checks list leaves steps out, as they cost 25 points of its 26.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRun {
    pub outcome: Outcome,
    pub started: Option<jiff::Timestamp>,
    pub finished: Option<jiff::Timestamp>,
    pub steps: Vec<Step>,
}

/// A job asked for again with the tag of its last answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobAnswer {
    /// The job as it is now, and the tag to ask with next time.
    Changed { run: JobRun, etag: Option<String> },
    /// Not changed since that tag. GitHub doesn't count it against the
    /// hourly limit.
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub number: u32,
    pub name: String,
    pub outcome: Outcome,
    pub started: Option<jiff::Timestamp>,
    pub finished: Option<jiff::Timestamp>,
}

/// In the order a failing check list is read: failures first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Outcome {
    Failed,
    Cancelled,
    Running,
    Queued,
    /// A commit status that's pending or expected: a service that may
    /// never report, so it isn't taken as running.
    Waiting,
    Passed,
    Neutral,
    Skipped,
}

impl Outcome {
    /// Done, one way or another: not running, queued or waiting.
    pub fn finished(self) -> bool {
        !matches!(self, Outcome::Running | Outcome::Queued | Outcome::Waiting)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeMethod {
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Squash => "Squash and merge",
            MergeMethod::Merge => "Create a merge commit",
            MergeMethod::Rebase => "Rebase and merge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Completed,
    NotPlanned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `head` is the commit the person saw, which the review is pinned to.
    Approve {
        body: Option<String>,
        head: String,
    },
    RequestChanges {
        body: String,
        head: String,
    },
    /// A comment on the conversation, PR or issue.
    Comment {
        body: String,
    },
    Reply {
        thread: String,
        body: String,
    },
    /// Refused if the head moved off `head`, the commit the person saw.
    Merge {
        method: MergeMethod,
        head: String,
    },
    SetDraft(bool),
    /// Closes a PR.
    Close,
    CloseIssue(CloseReason),
    /// Reopens a PR or an issue.
    Reopen,
    /// Re-runs a workflow run's failed jobs. Refused unless `head`, the
    /// commit the run is on, is still the PR's head.
    RerunFailed {
        run: u64,
        head: String,
    },
}

impl Action {
    /// What the status bar says while it runs, once it's done, and when it
    /// fails ("Couldn't …").
    pub fn words(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Action::Approve { .. } => ("Approving", "Approved", "approve"),
            Action::RequestChanges { .. } => (
                "Requesting changes on",
                "Requested changes on",
                "request changes on",
            ),
            Action::Comment { .. } => ("Commenting on", "Commented on", "comment on"),
            Action::Reply { .. } => ("Replying on", "Replied on", "reply on"),
            Action::Merge {
                method: MergeMethod::Squash,
                ..
            } => ("Squashing and merging", "Squashed and merged", "merge"),
            Action::Merge {
                method: MergeMethod::Merge,
                ..
            } => ("Merging", "Merged", "merge"),
            Action::Merge {
                method: MergeMethod::Rebase,
                ..
            } => ("Rebasing and merging", "Rebased and merged", "merge"),
            Action::SetDraft(true) => (
                "Converting to a draft:",
                "Converted to a draft:",
                "convert to a draft",
            ),
            Action::SetDraft(false) => ("Marking ready:", "Marked ready for review:", "mark ready"),
            Action::Close => ("Closing", "Closed", "close"),
            Action::CloseIssue(CloseReason::Completed) => {
                ("Closing", "Closed as completed:", "close")
            }
            Action::CloseIssue(CloseReason::NotPlanned) => {
                ("Closing", "Closed as not planned:", "close")
            }
            Action::Reopen => ("Reopening", "Reopened", "reopen"),
            Action::RerunFailed { .. } => (
                "Re-running the failed jobs of",
                "Re-running the failed jobs of",
                "re-run the failed jobs of",
            ),
        }
    }
}

//! Replies for one PR or issue (detail, threads, checks, job logs) into
//! forge types. As in `parse.rs`, every check on GitHub's data is here.

use crate::forge::{
    Change, CheckGroup, CheckJob, Ci, Detail, DetailKind, Event, EventKind, FileChange, IssueState,
    ItemRef, JobRun, MergeMethod, MergeStatus, Outcome, PrDetail, PrState, RepoId, Review,
    ReviewState, Reviewer, Size, Step, Thread, ThreadComment,
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;

const GHOST: &str = "ghost";

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

/// A user, bot or mannequin has a login; a team has a slug.
#[derive(Deserialize)]
struct Actor {
    login: Option<String>,
    slug: Option<String>,
}

impl Actor {
    fn name(actor: Option<Actor>) -> String {
        actor
            .and_then(|a| a.login.or(a.slug))
            .unwrap_or_else(|| GHOST.to_owned())
    }
}

fn login(author: Option<Login>) -> String {
    author.map_or_else(|| GHOST.to_owned(), |a| a.login)
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    squash_merge_allowed: bool,
    merge_commit_allowed: bool,
    rebase_merge_allowed: bool,
    issue_or_pull_request: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shared {
    title: String,
    url: String,
    body: String,
    created_at: jiff::Timestamp,
    author: Option<Login>,
    labels: Nodes<Name>,
    assignees: Nodes<Login>,
    state: String,
    timeline_items: Nodes<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIssue {
    state_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    is_draft: bool,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    additions: u32,
    deletions: u32,
    merge_state_status: String,
    review_decision: Option<String>,
    review_requests: Nodes<ReviewRequest>,
    latest_reviews: Nodes<LatestReview>,
    files: Option<Nodes<RawFile>>,
    commits: Nodes<CommitNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequest {
    requested_reviewer: Option<Actor>,
}

#[derive(Deserialize)]
struct LatestReview {
    author: Option<Login>,
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    path: String,
    additions: u32,
    deletions: u32,
    change_type: String,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: RollupCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollupCommit {
    status_check_rollup: Option<StateField>,
}

#[derive(Deserialize)]
struct StateField {
    state: String,
}

/// `detail()`'s reply into a [`Detail`], and a PR's review threads as
/// [`threads`] has them, or why they couldn't be read, which doesn't fail
/// the item; `None` for an issue.
pub fn detail(
    repo: &RepoId,
    number: u64,
    data: &Value,
) -> Result<(Detail, Option<Result<Vec<Thread>>>)> {
    let raw: Repo = Deserialize::deserialize(
        data.get("repository")
            .filter(|r| !r.is_null())
            .with_context(|| format!("{repo} isn't a repository you can see"))?,
    )?;
    let node = raw
        .issue_or_pull_request
        .filter(|n| !n.is_null())
        .with_context(|| format!("{repo} has no PR or issue #{number}"))?;
    let shared = Shared::deserialize(&node)?;
    let timeline = shared
        .timeline_items
        .nodes
        .iter()
        .filter_map(|n| event(n).transpose())
        .collect::<Result<Vec<_>>>()?;
    let (kind, threads) = match node.get("__typename").and_then(Value::as_str) {
        Some("Issue") => {
            let issue = RawIssue::deserialize(&node)?;
            let state = issue_state(&shared.state, issue.state_reason.as_deref())?;
            (DetailKind::Issue(state), None)
        }
        Some("PullRequest") => {
            let pr = RawPr::deserialize(&node)?;
            let methods = [
                (raw.squash_merge_allowed, MergeMethod::Squash),
                (raw.merge_commit_allowed, MergeMethod::Merge),
                (raw.rebase_merge_allowed, MergeMethod::Rebase),
            ];
            let threads = node
                .pointer("/reviewThreads/nodes")
                .context("the reply has no review threads")
                .and_then(review_threads)
                .context("couldn't read the review threads");
            let pr = pr_detail(&shared.state, pr, &methods, &timeline)?;
            (DetailKind::Pr(Box::new(pr)), Some(threads))
        }
        other => bail!("#{number} is a {other:?}, not a PR or an issue"),
    };
    let detail = Detail {
        item: ItemRef {
            repo: repo.clone(),
            number,
        },
        url: shared.url,
        title: shared.title,
        body: shared.body,
        author: login(shared.author),
        created: shared.created_at,
        labels: shared.labels.nodes.into_iter().map(|l| l.name).collect(),
        assignees: shared
            .assignees
            .nodes
            .into_iter()
            .map(|a| a.login)
            .collect(),
        timeline,
        kind,
        warning: None,
    };
    Ok((detail, threads))
}

/// Whether `login`'s pending review request was made after their last
/// review. GitHub can still list a request for a moment after the review
/// that answers it, so only a later request (asked again) beats the review.
/// A review older than the timeline's last events leaves the request
/// standing: any request made after it would be on the timeline too.
fn asked_since_review(timeline: &[Event], login: &str) -> bool {
    let last = |is: &dyn Fn(&Event) -> bool| timeline.iter().filter(|e| is(e)).map(|e| e.at).max();
    let Some(reviewed) = last(&|e| matches!(e.kind, EventKind::Review { .. }) && e.actor == login)
    else {
        return true;
    };
    last(&|e| matches!(&e.kind, EventKind::ReviewRequested { reviewer } if reviewer == login))
        .is_some_and(|asked| asked > reviewed)
}

fn issue_state(state: &str, reason: Option<&str>) -> Result<IssueState> {
    Ok(match (state, reason) {
        ("OPEN", _) => IssueState::Open,
        ("CLOSED", Some("NOT_PLANNED" | "DUPLICATE")) => IssueState::NotPlanned,
        ("CLOSED", _) => IssueState::Completed,
        (other, _) => bail!("unknown issue state {other}"),
    })
}

fn pr_detail(
    state: &str,
    pr: RawPr,
    methods: &[(bool, MergeMethod)],
    timeline: &[Event],
) -> Result<PrDetail> {
    let state = match state {
        "OPEN" => PrState::Open,
        "CLOSED" => PrState::Closed,
        "MERGED" => PrState::Merged,
        other => bail!("unknown PR state {other}"),
    };
    let merge = match pr.merge_state_status.as_str() {
        "CLEAN" => MergeStatus::Clean,
        "UNSTABLE" => MergeStatus::Unstable,
        "BLOCKED" => MergeStatus::Blocked,
        "BEHIND" => MergeStatus::Behind,
        "DIRTY" => MergeStatus::Conflicting,
        "DRAFT" => MergeStatus::Draft,
        "HAS_HOOKS" => MergeStatus::HasHooks,
        _ => MergeStatus::Unknown,
    };
    let review = match pr.review_decision.as_deref() {
        Some("APPROVED") => Review::Approved,
        Some("CHANGES_REQUESTED") => Review::ChangesRequested,
        Some("REVIEW_REQUIRED") => Review::Required,
        _ => Review::None,
    };
    let ci = match pr
        .commits
        .nodes
        .last()
        .and_then(|c| c.commit.status_check_rollup.as_ref())
        .map(|s| s.state.as_str())
    {
        Some("SUCCESS") => Ci::Passing,
        Some("FAILURE" | "ERROR") => Ci::Failing,
        Some("PENDING" | "EXPECTED") => Ci::Pending,
        _ => Ci::None,
    };
    let mut reviewers: Vec<Reviewer> = pr
        .latest_reviews
        .nodes
        .into_iter()
        .filter_map(|r| {
            Some(Reviewer {
                verdict: Some(review_state(&r.state)?),
                login: login(r.author),
            })
        })
        .collect();
    for actor in pr
        .review_requests
        .nodes
        .into_iter()
        .filter_map(|r| r.requested_reviewer)
    {
        let login = Actor::name(Some(actor));
        if reviewers.iter().any(|r| r.login == login) && !asked_since_review(timeline, &login) {
            continue;
        }
        reviewers.retain(|r| r.login != login);
        reviewers.push(Reviewer {
            login,
            verdict: None,
        });
    }
    let files = pr
        .files
        .map(|f| f.nodes)
        .unwrap_or_default()
        .into_iter()
        .map(|f| FileChange {
            change: match f.change_type.as_str() {
                "ADDED" => Change::Added,
                "DELETED" => Change::Deleted,
                "RENAMED" => Change::Renamed,
                "COPIED" => Change::Copied,
                _ => Change::Modified,
            },
            path: f.path,
            size: Size {
                added: f.additions,
                removed: f.deletions,
            },
        })
        .collect();
    Ok(PrDetail {
        state,
        draft: pr.is_draft,
        head: pr.head_ref_name,
        head_oid: pr.head_ref_oid,
        base: pr.base_ref_name,
        merge,
        review,
        ci,
        reviewers,
        size: Size {
            added: pr.additions,
            removed: pr.deletions,
        },
        files,
        merge_methods: methods
            .iter()
            .filter(|(allowed, _)| *allowed)
            .map(|&(_, m)| m)
            .collect(),
    })
}

/// A pending review is the viewer's unsent draft, so it isn't shown.
fn review_state(state: &str) -> Option<ReviewState> {
    match state {
        "APPROVED" => Some(ReviewState::Approved),
        "CHANGES_REQUESTED" => Some(ReviewState::ChangesRequested),
        "COMMENTED" => Some(ReviewState::Commented),
        "DISMISSED" => Some(ReviewState::Dismissed),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEvent {
    #[serde(rename = "__typename")]
    typename: String,
    actor: Option<Actor>,
    author: Option<Actor>,
    created_at: Option<jiff::Timestamp>,
    submitted_at: Option<jiff::Timestamp>,
    body: Option<String>,
    url: Option<String>,
    state: Option<String>,
    state_reason: Option<String>,
    requested_reviewer: Option<Actor>,
    assignee: Option<Actor>,
    label: Option<Name>,
    merge_ref_name: Option<String>,
    commit: Option<RawEventCommit>,
    before_commit: Option<Oid>,
    after_commit: Option<Oid>,
    previous_title: Option<String>,
    current_title: Option<String>,
    source: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEventCommit {
    abbreviated_oid: String,
    message_headline: Option<String>,
    committed_date: Option<jiff::Timestamp>,
    author: Option<CommitAuthor>,
}

#[derive(Deserialize)]
struct CommitAuthor {
    name: Option<String>,
    user: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Oid {
    abbreviated_oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    number: u64,
    title: String,
    repository: SourceRepo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceRepo {
    name_with_owner: String,
}

/// One timeline node. `None` for kinds the Timeline tab doesn't show, such
/// as a pending review or a reference from something you can't see.
fn event(node: &Value) -> Result<Option<Event>> {
    let raw = RawEvent::deserialize(node).context("reading a timeline event")?;
    let oid = |o: Option<Oid>| o.map(|o| o.abbreviated_oid).unwrap_or_default();
    let (at, actor, kind) = match raw.typename.as_str() {
        "PullRequestCommit" => {
            let commit = raw.commit.context("a commit event without its commit")?;
            let author = commit
                .author
                .and_then(|a| a.user.map(|u| u.login).or(a.name));
            let kind = EventKind::Commit {
                sha: commit.abbreviated_oid,
                headline: commit.message_headline.unwrap_or_default(),
            };
            (
                commit.committed_date,
                author.unwrap_or_else(|| GHOST.to_owned()),
                kind,
            )
        }
        "PullRequestReview" => {
            let Some(state) = raw.state.as_deref().and_then(review_state) else {
                return Ok(None);
            };
            let body = raw.body.unwrap_or_default();
            // A review started as a draft is created before it's sent.
            (
                raw.submitted_at.or(raw.created_at),
                Actor::name(raw.author),
                EventKind::Review { state, body },
            )
        }
        "IssueComment" => (
            raw.created_at,
            Actor::name(raw.author),
            EventKind::Comment {
                body: raw.body.unwrap_or_default(),
                url: raw.url.unwrap_or_default(),
            },
        ),
        other => {
            let kind = match other {
                "ReviewRequestedEvent" => match raw.requested_reviewer {
                    Some(reviewer) => EventKind::ReviewRequested {
                        reviewer: Actor::name(Some(reviewer)),
                    },
                    None => return Ok(None),
                },
                "LabeledEvent" | "UnlabeledEvent" => EventKind::Labeled {
                    label: raw.label.map(|l| l.name).unwrap_or_default(),
                    added: other == "LabeledEvent",
                },
                "AssignedEvent" | "UnassignedEvent" => EventKind::Assigned {
                    who: Actor::name(raw.assignee),
                    added: other == "AssignedEvent",
                },
                "ClosedEvent" => EventKind::Closed {
                    not_planned: matches!(
                        raw.state_reason.as_deref(),
                        Some("NOT_PLANNED" | "DUPLICATE")
                    ),
                },
                "ReopenedEvent" => EventKind::Reopened,
                "MergedEvent" => EventKind::Merged {
                    sha: raw.commit.map(|c| c.abbreviated_oid).unwrap_or_default(),
                    into: raw.merge_ref_name.unwrap_or_default(),
                },
                "HeadRefForcePushedEvent" => EventKind::ForcePushed {
                    before: oid(raw.before_commit),
                    after: oid(raw.after_commit),
                },
                "ReadyForReviewEvent" => EventKind::ReadyForReview,
                "ConvertToDraftEvent" => EventKind::ConvertedToDraft,
                "RenamedTitleEvent" => EventKind::Renamed {
                    from: raw.previous_title.unwrap_or_default(),
                    to: raw.current_title.unwrap_or_default(),
                },
                "CrossReferencedEvent" => {
                    let Some(source) = raw
                        .source
                        .filter(|s| s.get("number").is_some())
                        .map(Source::deserialize)
                        .transpose()?
                    else {
                        return Ok(None);
                    };
                    EventKind::Referenced {
                        from: ItemRef {
                            repo: source.repository.name_with_owner.parse()?,
                            number: source.number,
                        },
                        title: source.title,
                    }
                }
                _ => return Ok(None),
            };
            (raw.created_at, Actor::name(raw.actor), kind)
        }
    };
    let at = at.with_context(|| format!("a {} event without a time", raw.typename))?;
    Ok(Some(Event { at, actor, kind }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    id: String,
    is_resolved: bool,
    is_outdated: bool,
    path: String,
    line: Option<u32>,
    comments: Nodes<RawThreadComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThreadComment {
    author: Option<Login>,
    body: String,
    created_at: jiff::Timestamp,
    url: String,
    diff_hunk: String,
}

/// Lines of a diff hunk shown above a thread.
const HUNK_LINES: usize = 4;

/// `threads()`' reply: unresolved threads first, then by file and line.
pub fn threads(data: &Value) -> Result<Vec<Thread>> {
    review_threads(
        data.pointer("/repository/pullRequest/reviewThreads/nodes")
            .context("the reply has no review threads; is it a PR?")?,
    )
}

/// A PR's `reviewThreads` nodes, sorted as [`threads`] says.
fn review_threads(nodes: &Value) -> Result<Vec<Thread>> {
    let raw: Vec<RawThread> = Deserialize::deserialize(nodes)?;
    let mut threads: Vec<Thread> = raw
        .into_iter()
        .map(|t| {
            let hunk = t
                .comments
                .nodes
                .first()
                .map(|c| {
                    let lines: Vec<&str> = c
                        .diff_hunk
                        .lines()
                        .filter(|l| !l.starts_with("@@"))
                        .collect();
                    let from = lines.len().saturating_sub(HUNK_LINES);
                    lines[from..].iter().map(|l| l.to_string()).collect()
                })
                .unwrap_or_default();
            Thread {
                id: t.id,
                path: t.path,
                line: t.line,
                resolved: t.is_resolved,
                outdated: t.is_outdated,
                hunk,
                comments: t
                    .comments
                    .nodes
                    .into_iter()
                    .map(|c| ThreadComment {
                        author: login(c.author),
                        body: c.body,
                        at: c.created_at,
                        url: c.url,
                    })
                    .collect(),
            }
        })
        .collect();
    threads.sort_by(|a, b| (a.resolved, &a.path, a.line).cmp(&(b.resolved, &b.path, b.line)));
    Ok(threads)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSuite {
    app: Option<Name>,
    workflow_run: Option<RawWorkflowRun>,
    check_runs: Nodes<RawCheckRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWorkflowRun {
    database_id: u64,
    run_number: Option<u64>,
    run_attempt: Option<u32>,
    workflow: Name,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCheckRun {
    database_id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<jiff::Timestamp>,
    completed_at: Option<jiff::Timestamp>,
    details_url: Option<String>,
}

/// A job's REST answer, `repos/<repo>/actions/jobs/<id>`.
#[derive(Deserialize)]
struct RawJob {
    status: String,
    conclusion: Option<String>,
    started_at: Option<jiff::Timestamp>,
    completed_at: Option<jiff::Timestamp>,
    #[serde(default)]
    steps: Vec<RawStep>,
}

#[derive(Deserialize)]
struct RawStep {
    number: u32,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<jiff::Timestamp>,
    completed_at: Option<jiff::Timestamp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawContext {
    context: String,
    state: String,
    target_url: Option<String>,
    created_at: Option<jiff::Timestamp>,
}

/// A check run's or step's state. GraphQL spells them in capitals and REST
/// in lower case.
fn outcome(status: &str, conclusion: Option<&str>) -> Outcome {
    let status = status.to_ascii_uppercase();
    let conclusion = conclusion.map(str::to_ascii_uppercase);
    match (status.as_str(), conclusion.as_deref()) {
        ("COMPLETED", Some("SUCCESS")) => Outcome::Passed,
        ("COMPLETED", Some("SKIPPED")) => Outcome::Skipped,
        ("COMPLETED", Some("CANCELLED")) => Outcome::Cancelled,
        ("COMPLETED", Some("NEUTRAL" | "STALE")) => Outcome::Neutral,
        ("COMPLETED", _) => Outcome::Failed,
        ("IN_PROGRESS", _) => Outcome::Running,
        _ => Outcome::Queued,
    }
}

/// `CHECKS`' reply: one group per workflow run or app, then one for commit
/// statuses. Groups with a failure come first, and inside a group the
/// failed jobs.
pub fn checks(data: &Value) -> Result<Vec<CheckGroup>> {
    let Some(commit) = data
        .pointer("/repository/pullRequest/commits/nodes")
        .and_then(Value::as_array)
        .and_then(|c| c.last())
        .and_then(|c| c.get("commit"))
    else {
        return Ok(Vec::new());
    };
    let oid = commit
        .get("oid")
        .and_then(Value::as_str)
        .context("the head commit has no id")?;
    let suites: Vec<RawSuite> = match commit.pointer("/checkSuites/nodes") {
        Some(nodes) => Deserialize::deserialize(nodes)?,
        None => Vec::new(),
    };
    let mut groups: Vec<CheckGroup> = suites
        .into_iter()
        .filter(|s| !s.check_runs.nodes.is_empty())
        .map(|s| {
            let (name, run, number, attempt) = match s.workflow_run {
                Some(run) => (
                    run.workflow.name,
                    Some(run.database_id),
                    run.run_number,
                    run.run_attempt,
                ),
                None => (
                    s.app.map_or_else(|| "Checks".to_owned(), |a| a.name),
                    None,
                    None,
                    None,
                ),
            };
            let jobs = s
                .check_runs
                .nodes
                .into_iter()
                .map(|r| CheckJob {
                    id: Some(r.database_id),
                    outcome: outcome(&r.status, r.conclusion.as_deref()),
                    name: r.name,
                    started: r.started_at,
                    finished: r.completed_at,
                    url: r.details_url,
                })
                .collect();
            CheckGroup {
                name,
                run,
                number,
                attempt,
                commit: oid.to_owned(),
                jobs,
            }
        })
        .collect();
    let contexts: Vec<RawContext> = match commit.pointer("/status/contexts") {
        Some(nodes) => Deserialize::deserialize(nodes)?,
        None => Vec::new(),
    };
    if !contexts.is_empty() {
        groups.push(CheckGroup {
            name: "Statuses".to_owned(),
            run: None,
            number: None,
            attempt: None,
            commit: oid.to_owned(),
            jobs: contexts
                .into_iter()
                .map(|c| CheckJob {
                    id: None,
                    outcome: match c.state.as_str() {
                        "SUCCESS" => Outcome::Passed,
                        "FAILURE" | "ERROR" => Outcome::Failed,
                        _ => Outcome::Waiting,
                    },
                    name: c.context,
                    started: c.created_at,
                    finished: None,
                    url: c.target_url,
                })
                .collect(),
        });
    }
    for group in &mut groups {
        group.jobs.sort_by_key(|j| j.outcome);
    }
    groups.sort_by_key(|g| g.jobs.iter().map(|j| j.outcome).min());
    Ok(groups)
}

/// A job's REST answer: its state and its steps.
pub fn job_run(data: &Value) -> Result<JobRun> {
    let job: RawJob = Deserialize::deserialize(data)?;
    Ok(JobRun {
        outcome: outcome(&job.status, job.conclusion.as_deref()),
        started: job.started_at,
        finished: job.completed_at,
        steps: job
            .steps
            .into_iter()
            .map(|s| Step {
                number: s.number,
                outcome: outcome(&s.status, s.conclusion.as_deref()),
                name: s.name,
                started: s.started_at,
                finished: s.completed_at,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const COPILOT: &str = "copilot-pull-request-reviewer";

    /// cli/cli#15111, where copilot was asked to review at 01:54:02 and
    /// commented at 01:57:03, with GitHub still listing copilot's request,
    /// and `change` made to the PR's node first.
    fn copilot(change: impl FnOnce(&mut Value)) -> Option<ReviewState> {
        let text = include_str!("fixtures/detail-pr.json");
        let mut data = serde_json::from_str::<Value>(text).unwrap()["data"].take();
        let pr = data.pointer_mut("/repository/issueOrPullRequest").unwrap();
        pr["reviewRequests"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"requestedReviewer": {"login": COPILOT}}));
        change(pr);
        let (detail, _) = detail(&"cli/cli".parse().unwrap(), 15111, &data).unwrap();
        let DetailKind::Pr(pr) = detail.kind else {
            panic!("a PR")
        };
        let mine: Vec<_> = pr.reviewers.iter().filter(|r| r.login == COPILOT).collect();
        assert_eq!(mine.len(), 1, "{:?}", pr.reviewers);
        mine[0].verdict
    }

    fn events(pr: &mut Value) -> &mut Vec<Value> {
        pr["timelineItems"]["nodes"].as_array_mut().unwrap()
    }

    fn asked_at(at: &str) -> Value {
        json!({"__typename": "ReviewRequestedEvent", "actor": {"login": "lazerg"},
            "createdAt": at, "requestedReviewer": {"login": COPILOT}})
    }

    #[test]
    fn a_request_still_listed_after_the_review_that_answers_it_shows_the_review() {
        assert_eq!(copilot(|_| {}), Some(ReviewState::Commented));
    }

    #[test]
    fn a_request_made_after_the_review_shows_as_asked_again() {
        assert_eq!(
            copilot(|pr| events(pr).push(asked_at("2026-11-20T02:00:00Z"))),
            None
        );
    }

    #[test]
    fn a_review_drafted_before_a_request_and_sent_after_it_answers_it() {
        let verdict = copilot(|pr| {
            events(pr).push(asked_at("2026-11-20T01:58:00Z"));
            for event in events(pr) {
                if event["__typename"] == "PullRequestReview" {
                    event["submittedAt"] = json!("2026-11-20T01:59:00Z");
                }
            }
        });
        assert_eq!(verdict, Some(ReviewState::Commented));
    }

    #[test]
    fn a_review_older_than_the_timeline_leaves_the_request_standing() {
        let verdict = copilot(|pr| events(pr).retain(|e| e["__typename"] != "PullRequestReview"));
        assert_eq!(verdict, None);
    }
}

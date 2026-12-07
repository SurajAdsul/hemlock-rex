//! GraphQL documents. Each listing of PRs or issues is one document, so
//! one round trip.

/// What one request of a document costs in GraphQL points, by its
/// operation name, as GitHub's `rateLimit(dryRun: true)` and
/// `x-ratelimit-used` priced it on cli/cli (scripts/budget-costs.py,
/// 2026-12-06): a full PR listing of a repo 3 and of the queue 6, the
/// queue's issues 2, every other document 1, the least a query costs.
/// Each document has a name of its own, so none is priced as another.
pub fn points(operation: &str) -> u32 {
    match operation {
        "RepoPrs" => 3,
        "QueuePrs" => 6,
        "QueueIssues" => 2,
        _ => 1,
    }
}

/// The fields a PR row needs. `reviewDecision` is the slow one: about a
/// second per 50 PRs on cli/cli (measured 2026-12-05).
pub const PR: &str = "
fragment Pr on PullRequest {
  number title url updatedAt state isDraft headRefName baseRefName additions deletions
  author { login } repository { nameWithOwner }
  mergeable reviewDecision viewerLatestReview { state }
  assignees(first: 10) { nodes { login } }
  reviewThreads(first: 100) { nodes { isResolved } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
}";

/// The fields one line of a PR row needs, without the slow ones.
pub const PR_QUICK: &str = "
fragment Pr on PullRequest {
  number title url updatedAt state isDraft headRefName baseRefName additions deletions
  author { login } repository { nameWithOwner }
}";

const ISSUE: &str = "
fragment Issue on Issue {
  number title url updatedAt state stateReason
  author { login } repository { nameWithOwner }
  labels(first: 10) { nodes { name } }
  comments { totalCount }
}";

/// A repo's PRs, newest activity first, and the open PRs whose review is
/// requested from the viewer or a team of theirs. Named `RepoPrsQuick`
/// with [`PR_QUICK`], so each document has a name of its own to be priced
/// and recorded by.
pub fn repo_prs(fragment: &str) -> String {
    let quick = if fragment == PR_QUICK { "Quick" } else { "" };
    format!(
        "query RepoPrs{quick}($owner: String!, $name: String!, $states: [PullRequestState!]!, $first: Int!,
       $open: Boolean!, $reviewRequested: String!) {{
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    pullRequests(states: $states, first: $first, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ ...Pr }}
    }}
  }}
  reviewRequested: search(type: ISSUE, first: $first, query: $reviewRequested) @include(if: $open) {{
    nodes {{ ...Pr }}
  }}
}}{fragment}"
    )
}

/// A repo's issues, newest activity first.
pub fn repo_issues() -> String {
    format!(
        "query RepoIssues($owner: String!, $name: String!, $states: [IssueState!]!, $first: Int!) {{
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    issues(states: $states, first: $first, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ ...Issue assignees(first: 10) {{ nodes {{ login }} }} }}
    }}
  }}
}}{ISSUE}"
    )
}

/// The aliases of the queue's PR searches, in the order of [`queue`]'s
/// variables.
pub const QUEUE_PRS: [&str; 4] = ["authored", "reviewRequested", "reviewed", "assigned"];
pub const QUEUE_ISSUES: [&str; 3] = ["issuesAssigned", "issuesAuthored", "issuesMentioned"];

/// The viewer's PRs or issues across repos, one aliased search each:
/// `QueuePrs`, `QueuePrsQuick` or `QueueIssues` by the fragment.
pub fn queue(aliases: &[&str], fragment: &str) -> String {
    let vars: Vec<String> = aliases.iter().map(|a| format!("${a}: String!")).collect();
    let mut body = String::new();
    let name = if fragment == ISSUE { "Issue" } else { "Pr" };
    let operation = match fragment {
        ISSUE => "QueueIssues",
        PR_QUICK => "QueuePrsQuick",
        _ => "QueuePrs",
    };
    for alias in aliases {
        body.push_str(&format!(
            "  {alias}: search(type: ISSUE, first: $first, query: ${alias}) {{ nodes {{ ...{name} }} }}\n"
        ));
    }
    format!(
        "query {operation}($first: Int!, {}) {{\n  viewer {{ login }}\n{body}}}{fragment}",
        vars.join(", ")
    )
}

pub fn queue_prs(fragment: &str) -> String {
    queue(&QUEUE_PRS, fragment)
}

pub fn queue_issues() -> String {
    queue(&QUEUE_ISSUES, ISSUE)
}

/// Who an assignment names: a person or a bot.
const ASSIGNEE: &str = "... on User { login } ... on Bot { login } ... on Mannequin { login }";
/// Who a review request names: an assignee or a team.
const REVIEWER: &str =
    "... on User { login } ... on Bot { login } ... on Mannequin { login } ... on Team { slug }";

/// A PR or an issue in full, with the repo's merge settings, and a PR's
/// review threads ([`REVIEW_THREADS`]). Asks for the most recent 100
/// timeline events of the kinds the Timeline tab shows. One point with the
/// threads as without (measured with `rateLimit(dryRun: true)` on
/// cli/cli#15111, 2026-12-06), so a page read asks for its threads here
/// rather than with [`threads`], a point of its own; with [`CHECKS`] in it
/// too it priced 2, so the checks stay apart.
pub fn detail() -> String {
    let shared = "number title url body createdAt author { login }
        labels(first: 20) { nodes { name } } assignees(first: 20) { nodes { login } }";
    let issue_events =
        "ISSUE_COMMENT, LABELED_EVENT, UNLABELED_EVENT, CLOSED_EVENT, REOPENED_EVENT,
        ASSIGNED_EVENT, UNASSIGNED_EVENT, RENAMED_TITLE_EVENT, CROSS_REFERENCED_EVENT";
    format!(
        "query Detail($owner: String!, $name: String!, $number: Int!) {{
  repository(owner: $owner, name: $name) {{
    squashMergeAllowed mergeCommitAllowed rebaseMergeAllowed
    issueOrPullRequest(number: $number) {{
      __typename
      ... on Issue {{
        {shared} state stateReason
        timelineItems(last: 100, itemTypes: [{issue_events}]) {{ nodes {{ ...Event }} }}
      }}
      ... on PullRequest {{
        {shared} state isDraft headRefName headRefOid baseRefName additions deletions
        mergeStateStatus reviewDecision
        reviewRequests(first: 20) {{ nodes {{ requestedReviewer {{ {REVIEWER} }} }} }}
        latestReviews(first: 20) {{ nodes {{ author {{ login }} state }} }}
        files(first: 100) {{ nodes {{ path additions deletions changeType }} }}
        commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ state }} }} }} }}
        {REVIEW_THREADS}
        timelineItems(last: 100, itemTypes: [{issue_events}, PULL_REQUEST_COMMIT,
          PULL_REQUEST_REVIEW, REVIEW_REQUESTED_EVENT, MERGED_EVENT, HEAD_REF_FORCE_PUSHED_EVENT,
          READY_FOR_REVIEW_EVENT, CONVERT_TO_DRAFT_EVENT]) {{ nodes {{ ...Event }} }}
      }}
    }}
  }}
}}
fragment Event on Node {{
  __typename
  ... on PullRequestCommit {{ commit {{ abbreviatedOid messageHeadline committedDate
    author {{ name user {{ login }} }} }} }}
  ... on PullRequestReview {{ author {{ login }} state body createdAt submittedAt }}
  ... on IssueComment {{ author {{ login }} body createdAt url }}
  ... on ReviewRequestedEvent {{ actor {{ login }} createdAt requestedReviewer {{ {REVIEWER} }} }}
  ... on LabeledEvent {{ actor {{ login }} createdAt label {{ name }} }}
  ... on UnlabeledEvent {{ actor {{ login }} createdAt label {{ name }} }}
  ... on AssignedEvent {{ actor {{ login }} createdAt assignee {{ {ASSIGNEE} }} }}
  ... on UnassignedEvent {{ actor {{ login }} createdAt assignee {{ {ASSIGNEE} }} }}
  ... on ClosedEvent {{ actor {{ login }} createdAt stateReason }}
  ... on ReopenedEvent {{ actor {{ login }} createdAt }}
  ... on MergedEvent {{ actor {{ login }} createdAt mergeRefName commit {{ abbreviatedOid }} }}
  ... on HeadRefForcePushedEvent {{ actor {{ login }} createdAt
    beforeCommit {{ abbreviatedOid }} afterCommit {{ abbreviatedOid }} }}
  ... on ReadyForReviewEvent {{ actor {{ login }} createdAt }}
  ... on ConvertToDraftEvent {{ actor {{ login }} createdAt }}
  ... on RenamedTitleEvent {{ actor {{ login }} createdAt previousTitle currentTitle }}
  ... on CrossReferencedEvent {{ actor {{ login }} createdAt source {{
    ... on Issue {{ number title repository {{ nameWithOwner }} }}
    ... on PullRequest {{ number title repository {{ nameWithOwner }} }} }} }}
}}"
    )
}

/// A PR's review threads with their comments and diff hunks.
const REVIEW_THREADS: &str = "reviewThreads(first: 100) {
          nodes {
            id isResolved isOutdated path line originalLine
            comments(first: 50) { nodes { author { login } body createdAt url diffHunk } }
          }
        }";

/// A PR's review threads alone, for what needs only them (a send's
/// `{{pr.comments}}`); a page read has them from [`detail`].
pub fn threads() -> String {
    format!(
        "query Threads($owner: String!, $name: String!, $number: Int!) {{
  repository(owner: $owner, name: $name) {{
    pullRequest(number: $number) {{
      {REVIEW_THREADS}
    }}
  }}
}}"
    )
}

/// The head commit's check suites and their jobs, and its commit statuses.
/// One point (measured with `rateLimit(dryRun: true)` on cli/cli#15111,
/// 2026-12-06); asking for each job's steps here made it 26, so a job's
/// steps come from its own REST call.
pub const CHECKS: &str = "
query Checks($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      commits(last: 1) { nodes { commit {
        oid
        checkSuites(first: 50) { nodes {
          app { name }
          workflowRun { databaseId runNumber runAttempt workflow { name } }
          checkRuns(first: 50) { nodes {
            databaseId name status conclusion startedAt completedAt detailsUrl
          } }
        } }
        status { contexts { context state targetUrl createdAt } }
      } } }
    }
  }
}";

/// A reply in a review thread.
pub const REPLY: &str = "
mutation Reply($thread: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $thread, body: $body}) {
    comment { url }
  }
}";

#[cfg(test)]
mod tests {
    /// Prints every page and list document as JSON, by operation, for
    /// `scripts/budget-costs.py`, which prices each with GitHub's
    /// `rateLimit(dryRun: true)`.
    #[test]
    #[ignore = "prints the documents for scripts/budget-costs.py"]
    fn documents() {
        let docs = serde_json::json!({
            "RepoPrs": super::repo_prs(super::PR),
            "RepoPrsQuick": super::repo_prs(super::PR_QUICK),
            "QueuePrs": super::queue_prs(super::PR),
            "QueuePrsQuick": super::queue_prs(super::PR_QUICK),
            "RepoIssues": super::repo_issues(),
            "QueueIssues": super::queue_issues(),
            "Detail": super::detail(),
            "Threads": super::threads(),
            "Checks": super::CHECKS,
            "Head": super::super::review::HEAD,
        });
        println!("DOCUMENTS {docs}");
    }
}

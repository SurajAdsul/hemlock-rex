//! GraphQL documents. Each listing is one document, so one round trip.

/// The fields a PR row needs. `reviewDecision` is the slow one: about a
/// second per 50 PRs on cli/cli (measured 2026-12-05).
const PR: &str = "
fragment Pr on PullRequest {
  number title url updatedAt state isDraft headRefName baseRefName additions deletions
  author { login } repository { nameWithOwner }
  mergeable reviewDecision viewerLatestReview { state }
  assignees(first: 10) { nodes { login } }
  reviewThreads(first: 100) { nodes { isResolved } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
}";

const ISSUE: &str = "
fragment Issue on Issue {
  number title url updatedAt state stateReason
  author { login } repository { nameWithOwner }
  labels(first: 10) { nodes { name } }
  comments { totalCount }
}";

/// A repo's PRs and issues, newest activity first, and the open PRs whose
/// review is requested from the viewer or a team of theirs.
pub fn repo() -> String {
    format!(
        "query($owner: String!, $name: String!, $prStates: [PullRequestState!]!,
       $issueStates: [IssueState!]!, $first: Int!, $open: Boolean!, $reviewRequested: String!) {{
  viewer {{ login }}
  repository(owner: $owner, name: $name) {{
    pullRequests(states: $prStates, first: $first, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ ...Pr }}
    }}
    issues(states: $issueStates, first: $first, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ ...Issue assignees(first: 10) {{ nodes {{ login }} }} }}
    }}
  }}
  reviewRequested: search(type: ISSUE, first: $first, query: $reviewRequested) @include(if: $open) {{
    nodes {{ ...Pr }}
  }}
}}{PR}{ISSUE}"
    )
}

/// The aliases of the queue's PR searches, in the order of [`queue`]'s
/// variables.
pub const QUEUE_PRS: [&str; 4] = ["authored", "reviewRequested", "reviewed", "assigned"];
pub const QUEUE_ISSUES: [&str; 3] = ["issuesAssigned", "issuesAuthored", "issuesMentioned"];

/// The viewer's PRs and issues across repos, one aliased search each.
pub fn queue() -> String {
    let search = |alias: &str, fragment: &str| {
        format!(
            "  {alias}: search(type: ISSUE, first: $first, query: ${alias}) {{ nodes {{ ...{fragment} }} }}\n"
        )
    };
    let vars: Vec<String> = QUEUE_PRS
        .iter()
        .chain(&QUEUE_ISSUES)
        .map(|alias| format!("${alias}: String!"))
        .collect();
    let mut body = String::new();
    for alias in QUEUE_PRS {
        body.push_str(&search(alias, "Pr"));
    }
    for alias in QUEUE_ISSUES {
        body.push_str(&search(alias, "Issue"));
    }
    format!(
        "query($first: Int!, {}) {{\n  viewer {{ login }}\n{body}}}{PR}{ISSUE}",
        vars.join(", ")
    )
}

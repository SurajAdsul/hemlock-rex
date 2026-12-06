//! GitHub, through the `gh` CLI: HemLock handles no tokens.

mod detail;
pub mod gh;

mod parse;
mod query;
mod review;

use super::{
    Action, Anchor, Blob, CheckGroup, CloseReason, Depth, Detail, Forge, ForgeError, ItemRef,
    ItemState, ItemThreads, JobAnswer, JobLog, Kind, Listing, MergeMethod, PrHead, RepoId, Rows,
    Scope, Thread,
};
use gh::Gh;
pub use query::points;
use serde_json::{Value, json};

/// Rows per list and per search. A whole listing of cli/cli takes 4 to 8 s
/// (measured 2026-12-05); see `query::PR`.
const FIRST: u32 = 50;

pub struct GitHub {
    gh: Gh,
}

impl GitHub {
    pub fn new() -> GitHub {
        GitHub { gh: Gh::new() }
    }

    #[cfg(test)]
    pub fn with(gh: Gh) -> GitHub {
        GitHub { gh }
    }

    pub fn auth_status(&self) -> Result<(), ForgeError> {
        self.gh.auth_status()
    }
}

impl Forge for GitHub {
    fn list(
        &self,
        scope: &Scope,
        state: ItemState,
        kind: Kind,
        depth: Depth,
    ) -> Result<Listing, ForgeError> {
        let (document, variables) = request(scope, state, kind, depth, ME, FIRST);
        let (rows, warning) = self.partial(&document, variables, |data| match (scope, kind) {
            (Scope::Repo(_), Kind::Prs) => parse::repo_prs(data).map(Rows::Prs),
            (Scope::Repo(_), Kind::Issues) => parse::repo_issues(data).map(Rows::Issues),
            (Scope::Queue, Kind::Prs) => parse::queue_prs(data).map(Rows::Prs),
            (Scope::Queue, Kind::Issues) => parse::queue_issues(data).map(Rows::Issues),
        })?;
        Ok(Listing {
            scope: scope.clone(),
            state,
            rows,
            fetched: jiff::Timestamp::now(),
            quick: depth == Depth::Quick && kind == Kind::Prs,
            warning,
        })
    }

    /// Threads GitHub nulled in a partial reply fail with its words.
    fn detail(&self, item: &ItemRef) -> Result<(Detail, ItemThreads), ForgeError> {
        let ((mut detail, threads), warning) =
            self.partial(&query::detail(), item_vars(item), |data| {
                detail::detail(&item.repo, item.number, data)
            })?;
        let threads = threads.map(|threads| {
            threads.map_err(|err| match &warning {
                Some(said) => ForgeError::Failed(said.clone()),
                None => failed(err),
            })
        });
        detail.warning = warning;
        Ok((detail, threads))
    }

    fn threads(&self, pr: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        let data = self.gh.graphql(&query::threads(), item_vars(pr))?;
        detail::threads(&data).map_err(failed)
    }

    fn running_low(&self) -> Option<crate::forge::spend::Low> {
        self.gh.running_low()
    }

    fn checks(&self, pr: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        let data = self.gh.graphql(query::CHECKS, item_vars(pr))?;
        detail::checks(&data).map_err(failed)
    }

    /// The log holds terminal escapes, which gh refuses to print without
    /// `--allow-escape-sequences`; `JobLog::parse` strips them.
    fn job_log(&self, pr: &ItemRef, job: u64) -> Result<JobLog, ForgeError> {
        let path = format!("repos/{}/actions/jobs/{job}/logs", pr.repo);
        let raw = self.gh.text(&["api", "--allow-escape-sequences", &path])?;
        Ok(JobLog::parse(raw.as_bytes()))
    }

    /// One REST call: the REST budget is apart from GraphQL's, and an
    /// answer GitHub says hasn't changed (`304`) isn't counted at all.
    fn job_run(&self, pr: &ItemRef, job: u64, etag: Option<&str>) -> Result<JobAnswer, ForgeError> {
        let path = format!("repos/{}/actions/jobs/{job}", pr.repo);
        match self.gh.get_tagged(&path, etag)? {
            gh::Tagged::Unchanged => Ok(JobAnswer::Unchanged),
            gh::Tagged::Changed { body, etag } => Ok(JobAnswer::Changed {
                run: detail::job_run(&body).map_err(failed)?,
                etag,
            }),
        }
    }

    fn diff(&self, pr: &ItemRef) -> Result<String, ForgeError> {
        review::diff(&self.gh, pr)
    }

    fn head(&self, pr: &ItemRef) -> Result<PrHead, ForgeError> {
        review::head(&self.gh, pr)
    }

    fn branch_pr(
        &self,
        repo: &RepoId,
        branch: &str,
    ) -> Result<Option<(ItemRef, PrHead)>, ForgeError> {
        review::branch_pr(&self.gh, repo, branch)
    }

    fn blobs(
        &self,
        repo: &RepoId,
        ids: &[&str],
        max_bytes: u64,
    ) -> Result<Vec<Option<Blob>>, ForgeError> {
        review::blobs(&self.gh, repo, ids, max_bytes)
    }

    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String, ForgeError> {
        review::post_comment(&self.gh, pr, at, body)
    }

    fn act(&self, item: &ItemRef, action: &Action) -> Result<(), ForgeError> {
        let (repo, n) = (&item.repo, item.number);
        match action {
            Action::Approve { body, head } => self.review(item, "APPROVE", body.as_deref(), head),
            Action::RequestChanges { body, head } => {
                self.review(item, "REQUEST_CHANGES", Some(body), head)
            }
            Action::Comment { body } => self.rest(
                "POST",
                &format!("repos/{repo}/issues/{n}/comments"),
                json!({ "body": body }),
            ),
            Action::Reply { thread, body } => self
                .gh
                .graphql(query::REPLY, json!({ "thread": thread, "body": body }))
                .map(drop),
            Action::Merge { method, head } => self
                .rest(
                    "PUT",
                    &format!("repos/{repo}/pulls/{n}/merge"),
                    json!({ "sha": head, "merge_method": match method {
                        MergeMethod::Squash => "squash",
                        MergeMethod::Merge => "merge",
                        MergeMethod::Rebase => "rebase",
                    } }),
                )
                .map_err(head_moved),
            Action::SetDraft(draft) => {
                let (n, repo) = (n.to_string(), repo.to_string());
                let mut args = vec!["pr", "ready", &n, "-R", &repo];
                if *draft {
                    args.push("--undo");
                }
                self.gh.text(&args).map(drop)
            }
            Action::Close => self.rest(
                "PATCH",
                &format!("repos/{repo}/pulls/{n}"),
                json!({ "state": "closed" }),
            ),
            Action::CloseIssue(reason) => self.rest(
                "PATCH",
                &format!("repos/{repo}/issues/{n}"),
                json!({ "state": "closed", "state_reason": match reason {
                    CloseReason::Completed => "completed",
                    CloseReason::NotPlanned => "not_planned",
                } }),
            ),
            Action::Reopen => self.rest(
                "PATCH",
                &format!("repos/{repo}/issues/{n}"),
                json!({ "state": "open" }),
            ),
            Action::RerunFailed { run, head } => {
                // The re-run API names only the run, so check the head first.
                let pr = self
                    .gh
                    .rest("GET", &format!("repos/{repo}/pulls/{n}"), None)?;
                if pr.pointer("/head/sha").and_then(Value::as_str) != Some(head) {
                    return Err(ForgeError::HeadMoved);
                }
                self.rest(
                    "POST",
                    &format!("repos/{repo}/actions/runs/{run}/rerun-failed-jobs"),
                    json!({}),
                )
            }
        }
    }
}

impl GitHub {
    /// Runs a query whose reply may be partial. It counts if `parse` finds
    /// what it needs, with GitHub's errors as a warning; if not, GitHub's
    /// errors are the failure.
    fn partial<T>(
        &self,
        document: &str,
        variables: Value,
        parse: impl FnOnce(&Value) -> anyhow::Result<T>,
    ) -> Result<(T, Option<String>), ForgeError> {
        let (data, said) = self.gh.graphql_partial(document, variables)?;
        match (parse(&data), said) {
            (Ok(value), said) => Ok((value, said.map(|s| format!("GitHub said: {s}")))),
            (Err(_), Some(said)) => Err(ForgeError::Failed(format!("GitHub said: {said}"))),
            (Err(err), None) => Err(failed(err)),
        }
    }

    fn rest(&self, method: &str, path: &str, body: Value) -> Result<(), ForgeError> {
        self.gh.rest(method, path, Some(&body)).map(drop)
    }

    /// GitHub records a review on an older commit of the PR as given on
    /// that commit; it refuses only a commit that's no longer in the PR.
    fn review(
        &self,
        pr: &ItemRef,
        event: &str,
        body: Option<&str>,
        head: &str,
    ) -> Result<(), ForgeError> {
        let mut review = json!({ "event": event, "commit_id": head });
        if let Some(body) = body.filter(|b| !b.trim().is_empty()) {
            review["body"] = json!(body);
        }
        self.rest(
            "POST",
            &format!("repos/{}/pulls/{}/reviews", pr.repo, pr.number),
            review,
        )
        .map_err(head_moved)
    }
}

/// GitHub's refusals of an action pinned to a head that has moved: a
/// merge's `sha` (409), or a review's `commit_id` after a force-push (422).
fn head_moved(err: ForgeError) -> ForgeError {
    const MOVED: [&str; 2] = [
        "Head branch was modified",
        "The commitOID is not part of the pull request",
    ];
    match err {
        ForgeError::Failed(why) if MOVED.iter().any(|m| why.contains(m)) => ForgeError::HeadMoved,
        err => err,
    }
}

fn item_vars(item: &ItemRef) -> Value {
    json!({
        "owner": item.repo.owner(),
        "name": item.repo.name(),
        "number": item.number,
    })
}

fn failed(err: anyhow::Error) -> ForgeError {
    ForgeError::Failed(format!("{err:#}"))
}

/// Who the searches are about: GitHub reads `@me` as the logged-in account.
const ME: &str = "@me";

/// The document and variables for one listing. `who` is `@me` except when
/// recording fixtures from public accounts.
/// Issue rows are quick to list, so `depth` only changes PR listings.
fn request(
    scope: &Scope,
    state: ItemState,
    kind: Kind,
    depth: Depth,
    who: &str,
    first: u32,
) -> (String, Value) {
    let pr = match depth {
        Depth::Full => query::PR,
        Depth::Quick => query::PR_QUICK,
    };
    let open = state == ItemState::Open;
    let is = if open { "is:open" } else { "is:closed" };
    match (scope, kind) {
        (Scope::Repo(repo), Kind::Prs) => (
            query::repo_prs(pr),
            json!({
                "owner": repo.owner(),
                "name": repo.name(),
                "states": if open { json!(["OPEN"]) } else { json!(["CLOSED", "MERGED"]) },
                "first": first,
                "open": open,
                "reviewRequested": review_requested(repo, who),
            }),
        ),
        (Scope::Repo(repo), Kind::Issues) => (
            query::repo_issues(),
            json!({
                "owner": repo.owner(),
                "name": repo.name(),
                "states": if open { "OPEN" } else { "CLOSED" },
                "first": first,
            }),
        ),
        (Scope::Queue, kind) => {
            let (document, aliases, qualifiers, what) = match kind {
                Kind::Prs => (
                    query::queue_prs(pr),
                    &query::QUEUE_PRS[..],
                    &["author", "review-requested", "reviewed-by", "assignee"][..],
                    "is:pr",
                ),
                Kind::Issues => (
                    query::queue_issues(),
                    &query::QUEUE_ISSUES[..],
                    &["assignee", "author", "mentions"][..],
                    "is:issue",
                ),
            };
            let mut variables = json!({ "first": first });
            for (alias, qualifier) in aliases.iter().zip(qualifiers) {
                variables[*alias] = json!(format!(
                    "{what} {is} archived:false sort:updated-desc {qualifier}:{who}"
                ));
            }
            (document, variables)
        }
    }
}

/// cli/cli#15111's page, review threads and checks, and a failed job's
/// raw log, as GitHub answered them when they were recorded for the tests,
/// the first three parsed as a live answer is: the design preview's bundled
/// sample.
pub fn sample() -> anyhow::Result<(Detail, Vec<Thread>, Vec<CheckGroup>, String)> {
    let data = |text: &str| -> anyhow::Result<Value> {
        Ok(serde_json::from_str::<Value>(text)?["data"].take())
    };
    let repo: RepoId = "cli/cli".parse()?;
    Ok((
        detail::detail(
            &repo,
            15111,
            &data(include_str!("fixtures/detail-pr.json"))?,
        )?
        .0,
        detail::threads(&data(include_str!("fixtures/threads.json"))?)?,
        detail::checks(&data(include_str!("fixtures/checks.json"))?)?,
        include_str!("fixtures/job-log.txt").to_owned(),
    ))
}

/// The REST answers of two of [`sample`]'s jobs, by id: govulncheck,
/// which failed in its fourth step, and the Windows integration tests.
pub fn sample_runs() -> anyhow::Result<std::collections::HashMap<u64, crate::forge::JobRun>> {
    let run = |text: &str| detail::job_run(&serde_json::from_str(text)?);
    Ok([
        (
            145313631391,
            run(include_str!("fixtures/job-145313631391.json"))?,
        ),
        (
            145313665102,
            run(include_str!("fixtures/job-145313665102.json"))?,
        ),
    ]
    .into())
}

fn review_requested(repo: &RepoId, who: &str) -> String {
    format!("repo:{repo} is:pr is:open archived:false sort:updated-desc review-requested:{who}")
}

#[cfg(test)]
mod tests {
    use super::gh::fixture::Replay;
    use super::*;
    use crate::forge::{
        Ci, DetailKind, EventKind, Involvement, IssueState, MergeStatus, Outcome, PrRow, PrState,
        Review, ReviewState, Reviewer, Size,
    };
    use std::sync::Arc;

    /// Both listings of a scope and state, read from one recorded reply
    /// that holds them both, with the request each sent.
    struct Listed {
        prs: Vec<PrRow>,
        issues: Vec<crate::forge::IssueRow>,
        prs_sent: Value,
        issues_sent: Value,
    }

    fn list(fixture: &str, scope: Scope, state: ItemState) -> Listed {
        let run = |kind| {
            let replay = Arc::new(Replay::file(fixture));
            let github = GitHub::with(Gh::with(Box::new(replay.clone())));
            let listing = github.list(&scope, state, kind, Depth::Full).unwrap();
            assert_eq!(listing.kind(), kind);
            let sent = replay.sent.lock().unwrap()[0].clone();
            (listing.rows, sent)
        };
        let (Rows::Prs(prs), prs_sent) = run(Kind::Prs) else {
            unreachable!()
        };
        let (Rows::Issues(issues), issues_sent) = run(Kind::Issues) else {
            unreachable!()
        };
        Listed {
            prs,
            issues,
            prs_sent,
            issues_sent,
        }
    }

    fn cli() -> RepoId {
        "cli/cli".parse().unwrap()
    }

    fn pr(listing: &Listed, number: u64) -> &PrRow {
        listing
            .prs
            .iter()
            .find(|p| p.item.number == number)
            .unwrap_or_else(|| panic!("no PR #{number}"))
    }

    #[test]
    fn the_repo_view_asks_for_one_repo_and_the_viewers_review_requests() {
        let listed = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        let sent = &listed.prs_sent;
        assert!(
            sent["query"]
                .as_str()
                .unwrap()
                .contains("reviewRequested: search")
        );
        let vars = &sent["variables"];
        assert_eq!(
            (vars["owner"].as_str(), vars["name"].as_str()),
            (Some("cli"), Some("cli"))
        );
        assert_eq!(vars["states"], json!(["OPEN"]));
        assert!(
            !listed.issues_sent["query"]
                .as_str()
                .unwrap()
                .contains("pullRequests"),
            "issues are a call of their own"
        );
        assert_eq!(vars["open"], json!(true));
        assert_eq!(
            vars["reviewRequested"],
            "repo:cli/cli is:pr is:open archived:false sort:updated-desc review-requested:@me"
        );
    }

    #[test]
    fn a_quick_pr_listing_skips_the_slow_fields() {
        let reply = r#"{"data":{"viewer":{"login":"me"},"repository":{"pullRequests":{"nodes":[
            {"number":1,"title":"t","url":"u","updatedAt":"2026-12-01T00:00:00Z","state":"OPEN",
             "isDraft":false,"headRefName":"h","baseRefName":"b","additions":1,"deletions":2,
             "author":{"login":"me"},"repository":{"nameWithOwner":"cli/cli"}}]}}}}"#;
        let (github, replay) = replay(Replay::ok(reply));
        let listing = github
            .list(
                &Scope::Repo(cli()),
                ItemState::Open,
                Kind::Prs,
                Depth::Quick,
            )
            .unwrap();
        let query = replay.sent.lock().unwrap()[0]["query"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!query.contains("reviewDecision") && !query.contains("statusCheckRollup"));
        assert!(listing.quick);
        let Rows::Prs(prs) = listing.rows else {
            panic!("PRs")
        };
        assert_eq!(
            (prs[0].ci, prs[0].review, prs[0].unresolved),
            (Ci::None, Review::None, 0)
        );
        assert!(prs[0].you.authored);
    }

    #[test]
    fn reads_the_repo_views_open_prs_with_ci_review_threads_and_size() {
        let listing = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        assert!(
            listing
                .prs
                .iter()
                .all(|p| p.state == PrState::Open && p.item.repo == cli())
        );
        assert!(
            listing.prs.windows(2).all(|w| w[0].updated >= w[1].updated),
            "newest first"
        );
        let first = pr(&listing, 15248);
        assert_eq!(
            first.title,
            "Add per-host account resolution and error-aware HTTP token resolver"
        );
        assert_eq!(
            (first.head.as_str(), first.base.as_str()),
            ("bagtoad/ma-01-authresolve", "trunk")
        );
        assert_eq!(first.url, "https://github.com/cli/cli/pull/15248");
        assert_eq!(
            (first.ci, first.review, first.conflict),
            (Ci::Passing, Review::Required, false)
        );
        assert!(first.size.added > 0 && !first.draft);

        let conflicted = pr(&listing, 14196);
        assert_eq!(
            (conflicted.unresolved, conflicted.conflict, conflicted.draft),
            (4, true, true)
        );
        assert_eq!(pr(&listing, 15111).ci, Ci::Failing);
        assert_eq!(pr(&listing, 15251).ci, Ci::None);
        assert_eq!(listing.issues.len(), 12);
        assert!(listing.issues.iter().all(|i| i.state == IssueState::Open));
    }

    #[test]
    fn marks_rows_from_the_review_request_search_and_adds_older_ones() {
        let listing = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        assert!(
            pr(&listing, 15251).you.review_requested,
            "listed and requested"
        );
        assert!(
            pr(&listing, 10423).you.review_requested,
            "older than the first page"
        );
        assert!(!pr(&listing, 15248).you.review_requested);
        assert_eq!(listing.prs.len(), 12 + 11, "15251 is listed once");
    }

    #[test]
    fn the_viewers_own_prs_read_as_authored() {
        let listing = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        assert!(pr(&listing, 15248).you.authored);
        assert!(!pr(&listing, 15251).you.authored);
    }

    #[test]
    fn the_closed_repo_view_has_merged_and_closed_prs_and_skips_the_search() {
        let listing = list("repo-closed.json", Scope::Repo(cli()), ItemState::Closed);
        let vars = listing.prs_sent["variables"].clone();
        assert_eq!(vars["states"], json!(["CLOSED", "MERGED"]));
        assert_eq!(listing.issues_sent["variables"]["states"], "CLOSED");
        assert_eq!(vars["open"], json!(false));
        assert!(listing.prs.iter().any(|p| p.state == PrState::Merged));
        assert!(listing.prs.iter().any(|p| p.state == PrState::Closed));
        assert!(listing.prs.iter().all(|p| !p.you.review_requested));
        assert!(listing.issues.iter().all(|i| i.state != IssueState::Open));
        assert!(
            listing
                .issues
                .iter()
                .any(|i| i.state == IssueState::Completed)
        );
        assert!(
            listing
                .issues
                .iter()
                .any(|i| i.state == IssueState::NotPlanned)
        );
    }

    #[test]
    fn the_queue_runs_one_search_per_kind_of_involvement() {
        let listed = list("queue-open.json", Scope::Queue, ItemState::Open);
        let want = [
            (
                "authored",
                "is:pr is:open archived:false sort:updated-desc author:@me",
            ),
            (
                "reviewRequested",
                "is:pr is:open archived:false sort:updated-desc review-requested:@me",
            ),
            (
                "reviewed",
                "is:pr is:open archived:false sort:updated-desc reviewed-by:@me",
            ),
            (
                "assigned",
                "is:pr is:open archived:false sort:updated-desc assignee:@me",
            ),
            (
                "issuesAssigned",
                "is:issue is:open archived:false sort:updated-desc assignee:@me",
            ),
            (
                "issuesAuthored",
                "is:issue is:open archived:false sort:updated-desc author:@me",
            ),
            (
                "issuesMentioned",
                "is:issue is:open archived:false sort:updated-desc mentions:@me",
            ),
        ];
        for (alias, query) in want {
            let sent = if alias.starts_with("issues") {
                &listed.issues_sent
            } else {
                &listed.prs_sent
            };
            assert_eq!(sent["variables"][alias], query, "{alias}");
        }
        let closed = list("queue-open.json", Scope::Queue, ItemState::Closed);
        let vars = closed.prs_sent["variables"].clone();
        assert_eq!(
            vars["authored"],
            "is:pr is:closed archived:false sort:updated-desc author:@me"
        );
    }

    #[test]
    fn the_queue_lists_each_pr_once_with_every_search_it_matched() {
        let listing = list("queue-open.json", Scope::Queue, ItemState::Open);
        let keys: std::collections::HashSet<_> = listing.prs.iter().map(|p| &p.item).collect();
        assert_eq!(keys.len(), listing.prs.len(), "deduplicated");
        let none = Involvement::default();
        assert!(
            listing.prs.iter().all(|p| p.you != none),
            "every row matched a search"
        );
        assert!(listing.prs.iter().any(|p| p.you.authored));
        assert!(listing.prs.iter().any(|p| p.you.review_requested));
        assert!(listing.prs.iter().any(|p| p.you.reviewed));
        assert!(
            listing.prs.iter().any(|p| p.you.authored && p.you.reviewed)
                || listing
                    .prs
                    .iter()
                    .any(|p| p.you.review_requested && p.you.reviewed),
            "some PR matched two searches"
        );
        assert!(listing.issues.iter().any(|i| i.assigned_to_you));
        assert!(listing.issues.iter().any(|i| !i.assigned_to_you));
    }

    fn replay(reply: Replay) -> (GitHub, Arc<Replay>) {
        let replay = Arc::new(reply);
        (GitHub::with(Gh::with(Box::new(replay.clone()))), replay)
    }

    fn cli_item(number: u64) -> ItemRef {
        ItemRef {
            repo: cli(),
            number,
        }
    }

    #[test]
    fn a_pr_detail_has_its_branches_reviewers_files_and_timeline() {
        let (github, replay) = replay(Replay::file("detail-pr.json"));
        let (detail, threads) = github.detail(&cli_item(15111)).unwrap();
        let vars = replay.sent.lock().unwrap()[0]["variables"].clone();
        assert_eq!(
            vars,
            json!({"owner": "cli", "name": "cli", "number": 15111})
        );
        assert_eq!(
            detail.title,
            "Mention existing branch when issue develop gets no linked branch"
        );
        assert!(detail.body.starts_with("Fixes #14946"));
        assert_eq!(detail.author, "lazerg");
        assert_eq!(detail.labels, ["external", "ready-for-review"]);
        let DetailKind::Pr(pr) = &detail.kind else {
            panic!("a PR: {:?}", detail.kind)
        };
        assert_eq!(
            (pr.head.as_str(), pr.base.as_str()),
            ("fix/issue-14946-existing-linked-branch", "trunk")
        );
        assert_eq!(pr.head_oid, "0a4c026604c7ea2d24c447e246900b0c004b5757");
        assert_eq!(
            (pr.state, pr.merge, pr.review, pr.ci),
            (
                PrState::Open,
                MergeStatus::Blocked,
                Review::Required,
                Ci::Failing
            )
        );
        assert_eq!(
            pr.reviewers,
            [
                Reviewer {
                    login: "copilot-pull-request-reviewer".into(),
                    verdict: Some(ReviewState::Commented)
                },
                Reviewer {
                    login: "sergiou87".into(),
                    verdict: None
                },
            ]
        );
        assert_eq!(
            pr.size,
            Size {
                added: 35,
                removed: 2
            }
        );
        assert_eq!(pr.files.len(), 2);
        assert_eq!(pr.files[1].path, "pkg/cmd/issue/develop/develop_test.go");
        assert_eq!(
            pr.files[1].size,
            Size {
                added: 32,
                removed: 2
            }
        );
        assert_eq!(
            pr.merge_methods,
            [MergeMethod::Squash, MergeMethod::Merge, MergeMethod::Rebase]
        );
        let kinds: Vec<&EventKind> = detail.timeline.iter().map(|e| &e.kind).collect();
        assert!(matches!(kinds[0], EventKind::Commit { sha, .. } if sha == "f743d78"));
        assert!(kinds.contains(&&EventKind::ReviewRequested {
            reviewer: "sergiou87".into()
        }));
        assert!(kinds.contains(&&EventKind::Labeled {
            label: "needs-triage".into(),
            added: false
        }));
        assert!(kinds.iter().any(
            |k| matches!(k, EventKind::Comment { url, .. } if url.contains("#issuecomment-"))
        ));
        assert!(kinds.iter().any(|k| matches!(
            k,
            EventKind::Review {
                state: ReviewState::Commented,
                ..
            }
        )));
        assert!(
            kinds
                .iter()
                .any(|k| matches!(k, EventKind::Referenced { .. }))
        );
        assert!(
            detail.timeline.windows(2).all(|w| w[0].at <= w[1].at),
            "oldest first"
        );
        let threads = threads
            .expect("a PR's threads come with it")
            .expect("its threads read");
        let resolved: Vec<bool> = threads.iter().map(|t| t.resolved).collect();
        assert_eq!(resolved, [false, false, true, true, true]);
        assert_eq!(threads[1].place(), "skills/gh/SKILL.md:343");
        assert_eq!(replay.sent.lock().unwrap().len(), 1, "in one call");
    }

    #[test]
    fn an_issue_detail_reads_its_close_reason() {
        let (github, _) = replay(Replay::file("detail-issue.json"));
        let (detail, threads) = github.detail(&cli_item(15163)).unwrap();
        assert_eq!(threads, None, "an issue has no threads");
        assert_eq!(detail.kind, DetailKind::Issue(IssueState::NotPlanned));
        assert_eq!(detail.author, "ElliotDrel");
        assert_eq!(detail.labels, ["enhancement", "gh-pr"]);
        assert!(
            detail
                .timeline
                .iter()
                .any(|e| e.kind == EventKind::Closed { not_planned: true })
        );
        assert!(
            detail
                .timeline
                .iter()
                .any(|e| matches!(e.kind, EventKind::Comment { .. }))
        );
    }

    #[test]
    fn a_missing_item_says_which() {
        let (github, _) = replay(Replay::ok(
            r#"{"data":{"repository":{"squashMergeAllowed":true,"mergeCommitAllowed":true,"rebaseMergeAllowed":true,"issueOrPullRequest":null}}}"#,
        ));
        assert_eq!(
            github.detail(&cli_item(999999)),
            Err(ForgeError::Failed(
                "cli/cli has no PR or issue #999999".into()
            ))
        );
    }

    #[test]
    fn threads_list_unresolved_first_with_their_place_and_hunk() {
        let (github, _) = replay(Replay::file("threads.json"));
        let threads = github.threads(&cli_item(15223)).unwrap();
        assert_eq!(threads.len(), 5);
        let resolved: Vec<bool> = threads.iter().map(|t| t.resolved).collect();
        assert_eq!(resolved, [false, false, true, true, true]);
        assert_eq!(
            threads[0].place(),
            "pkg/cmd/api/hint.go",
            "outdated: no line"
        );
        assert!(threads[0].outdated);
        assert_eq!(threads[1].place(), "skills/gh/SKILL.md:343");
        assert!(threads[1].id.starts_with("PRRT_"));
        assert_eq!(threads[1].comments[0].author, "iancanderson");
        assert_eq!(threads[1].comments.len(), 2);
        assert!(!threads[1].hunk.is_empty() && threads[1].hunk.len() <= 4);
        assert!(
            threads
                .iter()
                .all(|t| t.hunk.iter().all(|l| !l.starts_with("@@")))
        );
    }

    #[test]
    fn checks_group_jobs_by_workflow_run_failures_first() {
        let (github, replay) = replay(Replay::file("checks.json"));
        let groups = github.checks(&cli_item(15111)).unwrap();
        let sent = replay.sent.lock().unwrap()[0]["query"].to_string();
        assert!(
            sent.contains("checkRuns(first: 50)") && !sent.contains("steps"),
            "the checks cost one point without each job's steps: {sent}"
        );
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names[0], "Lint", "the failing group first: {names:?}");
        assert!(names.contains(&"GitHub Advanced Security"), "{names:?}");
        let lint = &groups[0];
        assert!(lint.run.is_some());
        assert_eq!(lint.jobs[0].name, "govulncheck");
        assert_eq!(lint.jobs[0].outcome, Outcome::Failed);
        assert_eq!(lint.jobs[1].outcome, Outcome::Passed);
        assert!(lint.jobs[0].finished > lint.jobs[0].started);
        assert!(lint.jobs[0].url.as_deref().unwrap().contains("/job/"));
        let advanced = groups
            .iter()
            .find(|g| g.name == "GitHub Advanced Security")
            .unwrap();
        assert_eq!(advanced.run, None, "not an Actions run");
    }

    /// A commit status that's pending or expected may never report, so
    /// it reads as waiting, not running.
    #[test]
    fn pending_and_expected_statuses_are_waiting() {
        let reply = json!({ "data": { "repository": { "pullRequest": { "commits": { "nodes": [
            { "commit": { "oid": "abc", "checkSuites": { "nodes": [] }, "status": { "contexts": [
                { "context": "ci/pending", "state": "PENDING", "targetUrl": null, "createdAt": null },
                { "context": "ci/expected", "state": "EXPECTED", "targetUrl": null, "createdAt": null },
                { "context": "ci/ok", "state": "SUCCESS", "targetUrl": null, "createdAt": null }
            ] } } }
        ] } } } } });
        let (github, _) = replay(Replay::ok(reply.to_string()));
        let groups = github.checks(&cli_item(15111)).unwrap();
        let outcomes: Vec<(&str, Outcome)> = groups[0]
            .jobs
            .iter()
            .map(|j| (j.name.as_str(), j.outcome))
            .collect();
        assert_eq!(
            outcomes,
            [
                ("ci/pending", Outcome::Waiting),
                ("ci/expected", Outcome::Waiting),
                ("ci/ok", Outcome::Passed)
            ]
        );
    }

    /// `gh api -i`'s output: the status line, headers, a blank line, then
    /// the body.
    fn with_head(status: &str, etag: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/2.0 {status}\nContent-Type: application/json\r\nEtag: {etag}\r\nX-Ratelimit-Remaining: 4996\r\n\r\n{body}"
        )
        .into_bytes()
    }

    #[test]
    fn a_jobs_steps_come_from_its_rest_answer_with_its_tag() {
        let body = include_str!("fixtures/job-145313631391.json");
        let (github, replay) = replay(Replay::ok(with_head("200 OK", "W/\"abc\"", body)));
        let answer = github
            .job_run(&cli_item(15111), 145313631391, None)
            .unwrap();
        let JobAnswer::Changed { run, etag } = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(etag.as_deref(), Some("W/\"abc\""));
        assert_eq!(run.outcome, crate::forge::Outcome::Failed);
        let failed: Vec<&str> = run
            .steps
            .iter()
            .filter(|s| s.outcome == Outcome::Failed)
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(failed, ["Check Go vulnerabilities"]);
        assert_eq!(run.steps.len(), 7);
        assert!(run.steps.iter().all(|s| s.started.is_some()));
        assert_eq!(
            replay.args.lock().unwrap()[0],
            ["api", "-i", "repos/cli/cli/actions/jobs/145313631391"]
        );
    }

    /// gh takes GitHub's 304 as a failure: exit 1, `gh: HTTP 304`, and the
    /// headers alone on stdout (probed 2026-12-06 on hemlock-sandbox).
    #[test]
    fn an_unchanged_job_is_asked_with_its_tag_and_reads_as_unchanged() {
        let reply = Replay::exit(
            Some(1),
            with_head("304 Not Modified", "\"abc\"", ""),
            "gh: HTTP 304\n",
        );
        let (github, replay) = replay(reply);
        let answer = github.job_run(&cli_item(15111), 7, Some("W/\"abc\""));
        assert_eq!(answer, Ok(JobAnswer::Unchanged));
        assert_eq!(
            replay.args.lock().unwrap()[0],
            [
                "api",
                "-i",
                "repos/cli/cli/actions/jobs/7",
                "-H",
                "If-None-Match: W/\"abc\""
            ]
        );
    }

    #[test]
    fn githubs_rate_limit_reads_as_such_and_other_refusals_dont() {
        let limited = Replay::exit(
            Some(1),
            with_head(
                "403 Forbidden",
                "\"x\"",
                r#"{"message":"API rate limit exceeded for user ID 1."}"#,
            ),
            "gh: API rate limit exceeded for user ID 1. (HTTP 403)\n",
        );
        let (github, _) = replay(limited);
        assert!(matches!(
            github.job_run(&cli_item(15111), 7, None),
            Err(ForgeError::RateLimited(why)) if why.contains("API rate limit exceeded")
        ));
        let secondary = Replay::exit(
            Some(1),
            r#"{"errors":[{"type":"RATE_LIMITED","message":"You have exceeded a secondary rate limit."}]}"#,
            "gh: You have exceeded a secondary rate limit.\n",
        );
        let (github, _) = replay(secondary);
        assert!(matches!(
            github.checks(&cli_item(15111)),
            Err(ForgeError::RateLimited(_))
        ));
        let too_many = Replay::exit(Some(1), "", "gh: HTTP 429\n");
        let (github, _) = replay(too_many);
        assert!(matches!(
            github.job_run(&cli_item(15111), 7, None),
            Err(ForgeError::RateLimited(_))
        ));
        let forbidden = Replay::exit(
            Some(1),
            with_head(
                "403 Forbidden",
                "\"x\"",
                r#"{"message":"Resource not accessible by integration"}"#,
            ),
            "gh: Resource not accessible by integration (HTTP 403)\n",
        );
        let (github, _) = replay(forbidden);
        assert!(matches!(
            github.job_run(&cli_item(15111), 7, None),
            Err(ForgeError::Failed(why)) if why.contains("not accessible")
        ));
    }

    /// GitHub's older words for a secondary limit, and a refusal that
    /// says how long to wait, are its rate limit too.
    #[test]
    fn githubs_abuse_wording_and_a_retry_after_read_as_the_rate_limit() {
        let abuse = "You have triggered an abuse detection mechanism. Please wait a few minutes before you try again.";
        let reply = Replay::exit(
            Some(1),
            with_head(
                "403 Forbidden",
                "\"x\"",
                &format!(r#"{{"message":"{abuse}"}}"#),
            ),
            &format!("gh: {abuse} (HTTP 403)\n"),
        );
        let (github, _) = replay(reply);
        assert!(matches!(
            github.job_run(&cli_item(15111), 7, None),
            Err(ForgeError::RateLimited(why)) if why.contains("abuse detection")
        ));
        let (github, _) = replay(Replay::exit(Some(1), "", &format!("gh: {abuse}\n")));
        assert!(matches!(
            github.job_log(&cli_item(15111), 7),
            Err(ForgeError::RateLimited(_))
        ));
        let waiting = Replay::exit(
            Some(1),
            "HTTP/2.0 403 Forbidden\r\nRetry-After: 60\r\n\r\n{\"message\":\"Forbidden\"}",
            "gh: Forbidden (HTTP 403)\n",
        );
        let (github, _) = replay(waiting);
        assert!(matches!(
            github.job_run(&cli_item(15111), 7, None),
            Err(ForgeError::RateLimited(_))
        ));
    }

    #[test]
    fn a_job_log_is_read_with_escapes_allowed_and_parsed() {
        let raw = Replay::file("job-log.txt");
        let parsed = JobLog::parse(&raw.stdout);
        let (github, replay) = replay(raw);
        let log = github.job_log(&cli_item(15111), 145313631391).unwrap();
        assert_eq!(log, parsed);
        assert_eq!(log.lines[0].text, "Current runner version: '2.338.2'");
        assert!(log.lines.iter().all(|l| !l.text.contains('\x1b')));
        assert_eq!(
            replay.args.lock().unwrap()[0],
            [
                "api",
                "-i",
                "--allow-escape-sequences",
                "repos/cli/cli/actions/jobs/145313631391/logs"
            ]
        );
    }

    #[test]
    fn a_long_log_keeps_its_tail() {
        let raw: String = (0..25_000).map(|i| format!("line {i}\n")).collect();
        let log = JobLog::parse(raw.as_bytes());
        assert_eq!(log.dropped, 5_000);
        assert_eq!(log.lines[0].text, "line 5000");
        assert_eq!(log.lines.last().unwrap().text, "line 24999");
    }

    /// What each action sends: `gh` arguments, and the JSON on stdin.
    #[test]
    fn every_action_sends_one_request() {
        let pr = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let cases: Vec<(Action, Vec<&str>, Value)> = vec![
            (
                Action::Approve {
                    body: None,
                    head: "abc".into(),
                },
                vec![
                    "api",
                    "-i",
                    "-X",
                    "POST",
                    "repos/o/r/pulls/7/reviews",
                    "--input",
                    "-",
                ],
                json!({"event": "APPROVE", "commit_id": "abc"}),
            ),
            (
                Action::Approve {
                    body: Some("lgtm".into()),
                    head: "abc".into(),
                },
                vec![
                    "api",
                    "-i",
                    "-X",
                    "POST",
                    "repos/o/r/pulls/7/reviews",
                    "--input",
                    "-",
                ],
                json!({"event": "APPROVE", "body": "lgtm", "commit_id": "abc"}),
            ),
            (
                Action::RequestChanges {
                    body: "fix it".into(),
                    head: "abc".into(),
                },
                vec![
                    "api",
                    "-i",
                    "-X",
                    "POST",
                    "repos/o/r/pulls/7/reviews",
                    "--input",
                    "-",
                ],
                json!({"event": "REQUEST_CHANGES", "body": "fix it", "commit_id": "abc"}),
            ),
            (
                Action::Comment { body: "hi".into() },
                vec![
                    "api",
                    "-i",
                    "-X",
                    "POST",
                    "repos/o/r/issues/7/comments",
                    "--input",
                    "-",
                ],
                json!({"body": "hi"}),
            ),
            (
                Action::Merge {
                    method: MergeMethod::Rebase,
                    head: "abc".into(),
                },
                vec![
                    "api",
                    "-i",
                    "-X",
                    "PUT",
                    "repos/o/r/pulls/7/merge",
                    "--input",
                    "-",
                ],
                json!({"merge_method": "rebase", "sha": "abc"}),
            ),
            (
                Action::Close,
                vec![
                    "api",
                    "-i",
                    "-X",
                    "PATCH",
                    "repos/o/r/pulls/7",
                    "--input",
                    "-",
                ],
                json!({"state": "closed"}),
            ),
            (
                Action::CloseIssue(CloseReason::NotPlanned),
                vec![
                    "api",
                    "-i",
                    "-X",
                    "PATCH",
                    "repos/o/r/issues/7",
                    "--input",
                    "-",
                ],
                json!({"state": "closed", "state_reason": "not_planned"}),
            ),
            (
                Action::CloseIssue(CloseReason::Completed),
                vec![
                    "api",
                    "-i",
                    "-X",
                    "PATCH",
                    "repos/o/r/issues/7",
                    "--input",
                    "-",
                ],
                json!({"state": "closed", "state_reason": "completed"}),
            ),
            (
                Action::Reopen,
                vec![
                    "api",
                    "-i",
                    "-X",
                    "PATCH",
                    "repos/o/r/issues/7",
                    "--input",
                    "-",
                ],
                json!({"state": "open"}),
            ),
        ];
        for (action, args, body) in cases {
            let (github, replay) = replay(Replay::ok("{}"));
            github.act(&pr, &action).unwrap();
            assert_eq!(replay.args.lock().unwrap()[0], args, "{action:?}");
            assert_eq!(replay.sent.lock().unwrap()[0], body, "{action:?}");
        }
        for (draft, args) in [
            (true, vec!["pr", "ready", "7", "-R", "o/r", "--undo"]),
            (false, vec!["pr", "ready", "7", "-R", "o/r"]),
        ] {
            let (github, replay) = replay(Replay::ok(""));
            github.act(&pr, &Action::SetDraft(draft)).unwrap();
            assert_eq!(replay.args.lock().unwrap()[0], args);
        }
        let (github, replay) = replay(Replay::ok(
            r#"{"data":{"addPullRequestReviewThreadReply":{"comment":{"url":"u"}}}}"#,
        ));
        github
            .act(
                &pr,
                &Action::Reply {
                    thread: "PRRT_1".into(),
                    body: "done".into(),
                },
            )
            .unwrap();
        let sent = &replay.sent.lock().unwrap()[0];
        assert!(
            sent["query"]
                .as_str()
                .unwrap()
                .contains("addPullRequestReviewThreadReply")
        );
        assert_eq!(
            sent["variables"],
            json!({"thread": "PRRT_1", "body": "done"})
        );
    }

    /// The re-run API names only the run, so the PR's head is checked
    /// first: a run on an older commit isn't re-run.
    #[test]
    fn a_rerun_goes_only_to_a_run_on_the_prs_head() {
        let pr = ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let rerun = Action::RerunFailed {
            run: 42,
            head: "abc".into(),
        };
        let (github, sent) = replay(Replay::ok(r#"{"head":{"sha":"abc"}}"#));
        github.act(&pr, &rerun).unwrap();
        let args = sent.args.lock().unwrap();
        assert_eq!(args[0], ["api", "-i", "-X", "GET", "repos/o/r/pulls/7"]);
        assert_eq!(
            args[1],
            [
                "api",
                "-i",
                "-X",
                "POST",
                "repos/o/r/actions/runs/42/rerun-failed-jobs",
                "--input",
                "-"
            ]
        );
        let (github, sent) = replay(Replay::ok(r#"{"head":{"sha":"def"}}"#));
        assert_eq!(github.act(&pr, &rerun), Err(ForgeError::HeadMoved));
        assert_eq!(sent.args.lock().unwrap().len(), 1, "nothing re-run");
    }

    /// Recorded from the sandbox repo: approving your own PR.
    #[test]
    fn a_refused_action_reports_githubs_reason() {
        let (github, _) = replay(Replay::exit(
            Some(1),
            r#"{"message":"Unprocessable Entity","errors":["Review Can not approve your own pull request"],"documentation_url":"https://docs.github.com/rest/pulls/reviews#create-a-review-for-a-pull-request","status":"422"}"#,
            "gh: Unprocessable Entity (HTTP 422)",
        ));
        let pr = cli_item(2);
        let head = || "abc".to_owned();
        assert_eq!(
            github.act(
                &pr,
                &Action::Approve {
                    body: None,
                    head: head()
                }
            ),
            Err(ForgeError::Failed(
                "GitHub said: Review Can not approve your own pull request".into()
            ))
        );
        let (github, _) = replay(Replay::exit(
            Some(1),
            r#"{"message":"Pull Request is not mergeable","documentation_url":"https://docs.github.com/rest/pulls/pulls#merge-a-pull-request","status":"405"}"#,
            "gh: Pull Request is not mergeable (HTTP 405)",
        ));
        let merge = Action::Merge {
            method: MergeMethod::Squash,
            head: head(),
        };
        assert_eq!(
            github.act(&pr, &merge),
            Err(ForgeError::Failed(
                "GitHub said: Pull Request is not mergeable".into()
            ))
        );
    }

    /// Recorded from the sandbox repo: a merge pinned to the commit before
    /// the last push, and a review pinned to a commit not in the PR.
    #[test]
    fn an_action_on_a_moved_head_says_to_reload() {
        let pr = cli_item(17);
        let (github, _) = replay(Replay::exit(
            Some(1),
            r#"{"message":"Head branch was modified. Review and try the merge again.","documentation_url":"https://docs.github.com/rest/pulls/pulls#merge-a-pull-request","status":"409"}"#,
            "gh: Head branch was modified. Review and try the merge again. (HTTP 409)",
        ));
        let merge = Action::Merge {
            method: MergeMethod::Squash,
            head: "682c761bfd04657bb193637a72c31687560b3b5a".into(),
        };
        assert_eq!(github.act(&pr, &merge), Err(ForgeError::HeadMoved));
        let (github, _) = replay(Replay::exit(
            Some(1),
            r#"{"message":"Unprocessable Entity","errors":["The commitOID is not part of the pull request"],"documentation_url":"https://docs.github.com/rest/pulls/reviews#create-a-review-for-a-pull-request","status":"422"}"#,
            "gh: Unprocessable Entity (HTTP 422)",
        ));
        let review = Action::RequestChanges {
            body: "fix".into(),
            head: "1111111111111111111111111111111111111111".into(),
        };
        assert_eq!(github.act(&pr, &review), Err(ForgeError::HeadMoved));
        assert_eq!(
            ForgeError::HeadMoved.to_string(),
            "the PR changed since you loaded it; press R to reload"
        );
    }

    /// Re-records the Detail fixtures from public cli/cli items: a PR with
    /// a failing check, a PR with resolved and outdated threads, and an
    /// issue closed as not planned.
    /// `cargo test record_detail_fixtures -- --ignored`
    #[test]
    #[ignore = "calls GitHub through gh"]
    fn record_detail_fixtures() {
        let dir = format!("{}/src/forge/github/fixtures", env!("CARGO_MANIFEST_DIR"));
        let gh = Gh::new();
        let item = |n: u64| ItemRef {
            repo: cli(),
            number: n,
        };
        let graphql = |name: &str, document: &str, n: u64| {
            let data = gh.graphql(document, item_vars(&item(n))).unwrap();
            let text = serde_json::to_string_pretty(&json!({ "data": data })).unwrap();
            std::fs::write(format!("{dir}/{name}"), text + "\n").unwrap();
        };
        graphql("detail-pr.json", &query::detail(), 15111);
        graphql("detail-issue.json", &query::detail(), 15163);
        graphql("threads.json", &query::threads(), 15223);
        graphql("checks.json", query::CHECKS, 15111);
        let log = gh
            .text(&[
                "api",
                "--allow-escape-sequences",
                "repos/cli/cli/actions/jobs/145313631391/logs",
            ])
            .unwrap();
        std::fs::write(format!("{dir}/job-log.txt"), log).unwrap();
    }

    /// A field GitHub refuses to non-collaborators of cli/cli, so a reply
    /// comes back partial: the rest of the data, and `errors`.
    const REFUSED: &str = "refused: repository(owner: \"cli\", name: \"cli\") { collaborators(first: 1) { totalCount } }";

    /// Re-records the partial replies: the queue's PR searches and a PR's
    /// detail with [`REFUSED`] added, and a repo listing of a repo that
    /// doesn't exist. Each file holds gh's exit code and what it printed.
    /// `cargo test record_partial_fixtures -- --ignored`
    #[test]
    #[ignore = "calls GitHub through gh"]
    fn record_partial_fixtures() {
        let dir = format!("{}/src/forge/github/fixtures", env!("CARGO_MANIFEST_DIR"));
        let record = |name: &str, document: String, variables: Value| {
            let body = json!({ "query": document, "variables": variables }).to_string();
            let mut child = std::process::Command::new("gh")
                .args(["api", "graphql", "--input", "-"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), body.as_bytes()).unwrap();
            let out = child.wait_with_output().unwrap();
            let mut reply: Value = serde_json::from_slice(&out.stdout).unwrap();
            if let Some(login) = reply.pointer_mut("/data/viewer/login") {
                *login = json!("hemlock-viewer");
            }
            let text = serde_json::to_string_pretty(&json!({
                "exit": out.status.code(),
                "reply": reply,
            }))
            .unwrap();
            std::fs::write(format!("{dir}/{name}"), text + "\n").unwrap();
        };
        let (document, mut variables) = request(
            &Scope::Queue,
            ItemState::Open,
            Kind::Prs,
            Depth::Full,
            "BagToad",
            3,
        );
        for value in variables.as_object_mut().unwrap().values_mut() {
            if let Some(q) = value.as_str() {
                *value = json!(format!("{q} repo:cli/cli"));
            }
        }
        let document = document.replacen(
            "viewer { login }",
            &format!("viewer {{ login }} {REFUSED}"),
            1,
        );
        record("partial-queue.json", document, variables);
        let document =
            query::detail().replacen("  repository(", &format!("  {REFUSED}\n  repository("), 1);
        record("partial-detail.json", document, item_vars(&cli_item(15163)));
        let nope = Scope::Repo("cli/no-such-repo".parse().unwrap());
        let (document, variables) =
            request(&nope, ItemState::Open, Kind::Prs, Depth::Full, "BagToad", 3);
        record("partial-no-repo.json", document, variables);
    }

    /// A recorded partial reply, as gh printed it with its exit code.
    fn partial(name: &str) -> (GitHub, Arc<Replay>) {
        let path = format!(
            "{}/src/forge/github/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let code = file["exit"].as_i64().map(|c| c as i32);
        replay(Replay::exit(code, file["reply"].to_string(), ""))
    }

    const SAID: &str = "GitHub said: You do not have permission to view repository collaborators.";

    #[test]
    fn a_partial_listing_keeps_its_rows_and_warns() {
        let (github, _) = partial("partial-queue.json");
        let listing = github
            .list(&Scope::Queue, ItemState::Open, Kind::Prs, Depth::Full)
            .unwrap();
        assert!(listing.len() > 0, "{listing:?}");
        assert_eq!(listing.warning.as_deref(), Some(SAID));
    }

    #[test]
    fn a_partial_detail_keeps_the_item_and_warns() {
        let (github, _) = partial("partial-detail.json");
        let (detail, _) = github.detail(&cli_item(15163)).unwrap();
        assert!(matches!(detail.kind, DetailKind::Issue(_)), "{detail:?}");
        assert_eq!(detail.warning.as_deref(), Some(SAID));
    }

    /// cli/cli#15111's recorded page with its review threads as `threads`,
    /// GitHub's `errors` beside them if `said`, and gh's exit code for it.
    fn page_with_threads(threads: Value, said: Option<&str>) -> (GitHub, Arc<Replay>) {
        let path = format!(
            "{}/src/forge/github/fixtures/detail-pr.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut reply: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        reply["data"]["repository"]["issueOrPullRequest"]["reviewThreads"] = threads;
        if let Some(said) = said {
            reply["errors"] = json!([{ "message": said }]);
        }
        let code = if said.is_some() { 1 } else { 0 };
        replay(Replay::exit(Some(code), reply.to_string(), ""))
    }

    /// The item's call brings the threads, but the page doesn't hang on
    /// them: threads GitHub couldn't send, or sent in a shape HemLock
    /// can't read, fail as the Threads part alone.
    #[test]
    fn threads_that_fail_leave_the_page_whole() {
        let said = "Something went wrong while executing your query.";
        let (github, _) = page_with_threads(Value::Null, Some(said));
        let (detail, threads) = github.detail(&cli_item(15111)).unwrap();
        assert!(matches!(detail.kind, DetailKind::Pr(_)), "{detail:?}");
        assert_eq!(
            threads,
            Some(Err(ForgeError::Failed(format!("GitHub said: {said}"))))
        );

        let (github, _) = page_with_threads(json!({ "nodes": [{ "id": 5 }] }), None);
        let (detail, threads) = github.detail(&cli_item(15111)).unwrap();
        assert!(matches!(detail.kind, DetailKind::Pr(_)), "{detail:?}");
        assert_eq!(detail.warning, None);
        assert!(
            matches!(&threads, Some(Err(ForgeError::Failed(why))) if why.contains("review threads")),
            "{threads:?}"
        );
    }

    #[test]
    fn a_partial_reply_without_what_the_call_needs_fails_with_githubs_words() {
        let (github, _) = partial("partial-no-repo.json");
        let nope = Scope::Repo("cli/no-such-repo".parse().unwrap());
        assert_eq!(
            github.list(&nope, ItemState::Open, Kind::Prs, Depth::Full),
            Err(ForgeError::Failed(
                "GitHub said: Could not resolve to a Repository with the name 'cli/no-such-repo'."
                    .into()
            ))
        );
    }

    /// Re-records the fixtures from public cli/cli data, with the same
    /// documents `list` sends and both kinds' replies in one file. Searches
    /// name public accounts in place of `@me`, and the viewer's login is
    /// replaced.
    /// `cargo test record_fixtures -- --ignored`
    #[test]
    #[ignore = "calls GitHub through gh"]
    fn record_fixtures() {
        let dir = format!("{}/src/forge/github/fixtures", env!("CARGO_MANIFEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = Gh::new();
        let record = |name: &str, scope: Scope, state: ItemState, who: &str, first: u32| {
            let mut data = json!({});
            for kind in [Kind::Prs, Kind::Issues] {
                let (document, mut variables) =
                    request(&scope, state, kind, Depth::Full, who, first);
                if let Scope::Queue = scope {
                    for value in variables.as_object_mut().unwrap().values_mut() {
                        if let Some(q) = value.as_str() {
                            *value = json!(format!("{q} repo:cli/cli"));
                        }
                    }
                }
                let reply = gh.graphql(&document, variables).unwrap();
                for (key, value) in reply.as_object().unwrap() {
                    match (data.get_mut(key), value) {
                        (Some(Value::Object(have)), Value::Object(more)) => {
                            have.extend(more.clone());
                        }
                        _ => data[key] = value.clone(),
                    }
                }
            }
            data["viewer"]["login"] = json!("hemlock-viewer");
            let text = serde_json::to_string_pretty(&json!({ "data": data })).unwrap();
            let text = text.replace(&format!("\"{who}\""), "\"hemlock-viewer\"");
            std::fs::write(format!("{dir}/{name}"), text + "\n").unwrap();
        };
        record(
            "repo-open.json",
            Scope::Repo(cli()),
            ItemState::Open,
            "BagToad",
            12,
        );
        record(
            "repo-closed.json",
            Scope::Repo(cli()),
            ItemState::Closed,
            "BagToad",
            12,
        );
        record(
            "queue-open.json",
            Scope::Queue,
            ItemState::Open,
            "BagToad",
            6,
        );
    }
}

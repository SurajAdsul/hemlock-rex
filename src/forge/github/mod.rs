//! GitHub, through the `gh` CLI: HemLock handles no tokens.

pub mod gh;
mod parse;
mod query;

use super::{Forge, ForgeError, ItemState, Listing, RepoId, Scope};
use gh::Gh;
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
    fn list(&self, scope: &Scope, state: ItemState) -> Result<Listing, ForgeError> {
        let (document, variables) = request(scope, state, ME, FIRST);
        let data = self.gh.graphql(&document, variables)?;
        let parsed = match scope {
            Scope::Repo(_) => parse::repo(&data),
            Scope::Queue => parse::queue(&data),
        };
        let (prs, issues) = parsed.map_err(|e| ForgeError::Failed(format!("{e:#}")))?;
        Ok(Listing {
            scope: scope.clone(),
            state,
            prs,
            issues,
            fetched: jiff::Timestamp::now(),
        })
    }
}

/// Who the searches are about: GitHub reads `@me` as the logged-in account.
const ME: &str = "@me";

/// The document and variables for one listing. `who` is `@me` except when
/// recording fixtures from public accounts.
fn request(scope: &Scope, state: ItemState, who: &str, first: u32) -> (String, Value) {
    let open = state == ItemState::Open;
    let is = if open { "is:open" } else { "is:closed" };
    match scope {
        Scope::Repo(repo) => (
            query::repo(),
            json!({
                "owner": repo.owner(),
                "name": repo.name(),
                "prStates": if open { json!(["OPEN"]) } else { json!(["CLOSED", "MERGED"]) },
                "issueStates": if open { "OPEN" } else { "CLOSED" },
                "first": first,
                "open": open,
                "reviewRequested": review_requested(repo, who),
            }),
        ),
        Scope::Queue => {
            let prs = ["author", "review-requested", "reviewed-by", "assignee"];
            let issues = ["assignee", "author", "mentions"];
            let mut variables = json!({ "first": first });
            let searches = query::QUEUE_PRS
                .iter()
                .zip(prs.map(|q| ("is:pr", q)))
                .chain(
                    query::QUEUE_ISSUES
                        .iter()
                        .zip(issues.map(|q| ("is:issue", q))),
                );
            for (alias, (kind, qualifier)) in searches {
                variables[alias] = json!(format!(
                    "{kind} {is} archived:false sort:updated-desc {qualifier}:{who}"
                ));
            }
            (query::queue(), variables)
        }
    }
}

fn review_requested(repo: &RepoId, who: &str) -> String {
    format!("repo:{repo} is:pr is:open archived:false sort:updated-desc review-requested:{who}")
}

#[cfg(test)]
mod tests {
    use super::gh::fixture::Replay;
    use super::*;
    use crate::forge::{Ci, Involvement, IssueState, PrRow, PrState, Review};
    use std::sync::Arc;

    fn list(fixture: &str, scope: Scope, state: ItemState) -> (Listing, Arc<Replay>) {
        let replay = Arc::new(Replay::file(fixture));
        let github = GitHub::with(Gh::with(Box::new(replay.clone())));
        (github.list(&scope, state).unwrap(), replay)
    }

    fn cli() -> RepoId {
        "cli/cli".parse().unwrap()
    }

    fn pr(listing: &Listing, number: u64) -> &PrRow {
        listing
            .prs
            .iter()
            .find(|p| p.item.number == number)
            .unwrap_or_else(|| panic!("no PR #{number}"))
    }

    #[test]
    fn the_repo_view_asks_for_one_repo_and_the_viewers_review_requests() {
        let (_, replay) = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        let sent = &replay.sent.lock().unwrap()[0];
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
        assert_eq!(vars["prStates"], json!(["OPEN"]));
        assert_eq!(vars["open"], json!(true));
        assert_eq!(
            vars["reviewRequested"],
            "repo:cli/cli is:pr is:open archived:false sort:updated-desc review-requested:@me"
        );
    }

    #[test]
    fn reads_the_repo_views_open_prs_with_ci_review_threads_and_size() {
        let (listing, _) = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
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
        let (listing, _) = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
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
        let (listing, _) = list("repo-open.json", Scope::Repo(cli()), ItemState::Open);
        assert!(pr(&listing, 15248).you.authored);
        assert!(!pr(&listing, 15251).you.authored);
    }

    #[test]
    fn the_closed_repo_view_has_merged_and_closed_prs_and_skips_the_search() {
        let (listing, replay) = list("repo-closed.json", Scope::Repo(cli()), ItemState::Closed);
        let vars = replay.sent.lock().unwrap()[0]["variables"].clone();
        assert_eq!(vars["prStates"], json!(["CLOSED", "MERGED"]));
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
        let (_, replay) = list("queue-open.json", Scope::Queue, ItemState::Open);
        let vars = replay.sent.lock().unwrap()[0]["variables"].clone();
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
            assert_eq!(vars[alias], query, "{alias}");
        }
        let (_, closed) = list("queue-open.json", Scope::Queue, ItemState::Closed);
        let vars = closed.sent.lock().unwrap()[0]["variables"].clone();
        assert_eq!(
            vars["authored"],
            "is:pr is:closed archived:false sort:updated-desc author:@me"
        );
    }

    #[test]
    fn the_queue_lists_each_pr_once_with_every_search_it_matched() {
        let (listing, _) = list("queue-open.json", Scope::Queue, ItemState::Open);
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

    /// Re-records the fixtures from public cli/cli data, with the same
    /// documents `list` sends; searches name public accounts in place of
    /// `@me`, and the viewer's login is replaced.
    /// `cargo test record_fixtures -- --ignored`
    #[test]
    #[ignore = "calls GitHub through gh"]
    fn record_fixtures() {
        let dir = format!("{}/src/forge/github/fixtures", env!("CARGO_MANIFEST_DIR"));
        std::fs::create_dir_all(&dir).unwrap();
        let gh = Gh::new();
        let record = |name: &str, scope: Scope, state: ItemState, who: &str, first: u32| {
            let (document, mut variables) = request(&scope, state, who, first);
            if let Scope::Queue = scope {
                for value in variables.as_object_mut().unwrap().values_mut() {
                    if let Some(q) = value.as_str() {
                        *value = json!(format!("{q} repo:cli/cli"));
                    }
                }
            }
            let mut data = gh.graphql(&document, variables).unwrap();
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

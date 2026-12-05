//! GraphQL replies into forge rows. Every check on GitHub's data happens
//! here; past this file the rows are trusted.

use super::query::{QUEUE_ISSUES, QUEUE_PRS};
use crate::forge::{
    Ci, Involvement, IssueRow, IssueState, ItemRef, PrRow, PrState, RepoId, Review, Size,
};
use anyhow::{Context, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Nodes<T> {
        Nodes { nodes: Vec::new() }
    }
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    number: u64,
    title: String,
    url: String,
    updated_at: jiff::Timestamp,
    state: String,
    is_draft: bool,
    head_ref_name: String,
    base_ref_name: String,
    additions: u32,
    deletions: u32,
    author: Option<Login>,
    repository: Repository,
    /// The rest are missing from a quick listing.
    #[serde(default)]
    mergeable: String,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    viewer_latest_review: Option<State>,
    #[serde(default)]
    assignees: Nodes<Login>,
    #[serde(default)]
    review_threads: Nodes<Thread>,
    #[serde(default)]
    commits: Nodes<CommitNode>,
}

#[derive(Deserialize)]
struct State {
    state: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: Commit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Commit {
    status_check_rollup: Option<State>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIssue {
    number: u64,
    title: String,
    url: String,
    updated_at: jiff::Timestamp,
    state: String,
    state_reason: Option<String>,
    author: Option<Login>,
    repository: Repository,
    labels: Nodes<Name>,
    comments: Count,
    assignees: Option<Nodes<Login>>,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u32,
}

/// A deleted account shows as GitHub's placeholder user.
const GHOST: &str = "ghost";

impl RawPr {
    fn into_row(self, viewer: &str) -> Result<PrRow> {
        let state = match self.state.as_str() {
            "OPEN" => PrState::Open,
            "CLOSED" => PrState::Closed,
            "MERGED" => PrState::Merged,
            other => anyhow::bail!("PR #{} has the unknown state {other}", self.number),
        };
        let ci = match self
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
        let review = match self.review_decision.as_deref() {
            Some("APPROVED") => Review::Approved,
            Some("CHANGES_REQUESTED") => Review::ChangesRequested,
            Some("REVIEW_REQUIRED") => Review::Required,
            _ => Review::None,
        };
        let author = self.author.map_or_else(|| GHOST.to_owned(), |a| a.login);
        let you = Involvement {
            review_requested: false,
            authored: author == viewer,
            assigned: self.assignees.nodes.iter().any(|a| a.login == viewer),
            reviewed: self
                .viewer_latest_review
                .is_some_and(|r| r.state != "PENDING"),
        };
        Ok(PrRow {
            item: item(&self.repository, self.number)?,
            unresolved: self
                .review_threads
                .nodes
                .iter()
                .filter(|t| !t.is_resolved)
                .count() as u32,
            title: self.title,
            author,
            url: self.url,
            updated: self.updated_at,
            state,
            draft: self.is_draft,
            head: self.head_ref_name,
            base: self.base_ref_name,
            ci,
            review,
            size: Size {
                added: self.additions,
                removed: self.deletions,
            },
            conflict: self.mergeable == "CONFLICTING",
            you,
        })
    }
}

impl RawIssue {
    fn into_row(self, viewer: &str) -> Result<IssueRow> {
        let state = match (self.state.as_str(), self.state_reason.as_deref()) {
            ("OPEN", _) => IssueState::Open,
            ("CLOSED", Some("NOT_PLANNED" | "DUPLICATE")) => IssueState::NotPlanned,
            ("CLOSED", _) => IssueState::Completed,
            (other, _) => anyhow::bail!("issue #{} has the unknown state {other}", self.number),
        };
        Ok(IssueRow {
            item: item(&self.repository, self.number)?,
            title: self.title,
            author: self.author.map_or_else(|| GHOST.to_owned(), |a| a.login),
            url: self.url,
            updated: self.updated_at,
            state,
            labels: self.labels.nodes.into_iter().map(|l| l.name).collect(),
            comments: self.comments.total_count,
            assigned_to_you: self
                .assignees
                .is_some_and(|a| a.nodes.iter().any(|a| a.login == viewer)),
        })
    }
}

fn item(repo: &Repository, number: u64) -> Result<ItemRef> {
    Ok(ItemRef {
        repo: repo.name_with_owner.parse::<RepoId>()?,
        number,
    })
}

fn viewer(data: &Value) -> Result<String> {
    data.pointer("/viewer/login")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .context("the reply has no viewer login")
}

/// A repo listing needs its repository; a partial reply may null it.
fn repository(data: &Value) -> Result<&Value> {
    data.get("repository")
        .filter(|r| !r.is_null())
        .context("the reply has no repository")
}

/// The nodes at `pointer`. A search returns `{}` for a node that isn't
/// the fragment's type; those are skipped.
fn nodes<T: DeserializeOwned>(data: &Value, pointer: &str) -> Result<Vec<T>> {
    let Some(nodes) = data.pointer(pointer).and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    nodes
        .iter()
        .filter(|n| n.as_object().is_some_and(|o| !o.is_empty()))
        .map(|n| T::deserialize(n).with_context(|| format!("reading a node of {pointer}")))
        .collect()
}

fn newest_first<T>(rows: &mut [T], updated: impl Fn(&T) -> jiff::Timestamp) {
    rows.sort_by_key(|r| std::cmp::Reverse(updated(r)));
}

/// The repo view's PRs, plus open PRs whose review is requested from the
/// viewer, which may be older than the first page.
pub fn repo_prs(data: &Value) -> Result<Vec<PrRow>> {
    let viewer = viewer(data)?;
    repository(data)?;
    let mut prs: Vec<PrRow> = nodes::<RawPr>(data, "/repository/pullRequests/nodes")?
        .into_iter()
        .map(|p| p.into_row(&viewer))
        .collect::<Result<_>>()?;
    let requested: Vec<PrRow> = nodes::<RawPr>(data, "/reviewRequested/nodes")?
        .into_iter()
        .map(|p| p.into_row(&viewer))
        .collect::<Result<_>>()?;
    let numbers: HashSet<u64> = requested.iter().map(|p| p.item.number).collect();
    for pr in &mut prs {
        pr.you.review_requested = numbers.contains(&pr.item.number);
    }
    let listed: HashSet<u64> = prs.iter().map(|p| p.item.number).collect();
    prs.extend(
        requested
            .into_iter()
            .filter(|p| !listed.contains(&p.item.number))
            .map(|mut p| {
                p.you.review_requested = true;
                p
            }),
    );
    newest_first(&mut prs, |p| p.updated);
    Ok(prs)
}

pub fn repo_issues(data: &Value) -> Result<Vec<IssueRow>> {
    let viewer = viewer(data)?;
    repository(data)?;
    let mut issues: Vec<IssueRow> = nodes::<RawIssue>(data, "/repository/issues/nodes")?
        .into_iter()
        .map(|i| i.into_row(&viewer))
        .collect::<Result<_>>()?;
    newest_first(&mut issues, |i| i.updated);
    Ok(issues)
}

/// The queue view's PRs: one search per kind of involvement, merged so each
/// PR appears once with every search it matched.
pub fn queue_prs(data: &Value) -> Result<Vec<PrRow>> {
    let viewer = viewer(data)?;
    let mut prs: BTreeMap<ItemRef, PrRow> = BTreeMap::new();
    for alias in QUEUE_PRS {
        for raw in nodes::<RawPr>(data, &format!("/{alias}/nodes"))? {
            let row = raw.into_row(&viewer)?;
            let entry = prs.entry(row.item.clone()).or_insert(row);
            let you = &mut entry.you;
            match alias {
                "authored" => you.authored = true,
                "reviewRequested" => you.review_requested = true,
                "reviewed" => you.reviewed = true,
                _ => you.assigned = true,
            }
        }
    }
    let mut prs: Vec<PrRow> = prs.into_values().collect();
    newest_first(&mut prs, |p| p.updated);
    Ok(prs)
}

pub fn queue_issues(data: &Value) -> Result<Vec<IssueRow>> {
    let viewer = viewer(data)?;
    let mut issues: BTreeMap<ItemRef, IssueRow> = BTreeMap::new();
    for alias in QUEUE_ISSUES {
        for raw in nodes::<RawIssue>(data, &format!("/{alias}/nodes"))? {
            let row = raw.into_row(&viewer)?;
            let entry = issues.entry(row.item.clone()).or_insert(row);
            entry.assigned_to_you |= alias == "issuesAssigned";
        }
    }
    let mut issues: Vec<IssueRow> = issues.into_values().collect();
    newest_first(&mut issues, |i| i.updated);
    Ok(issues)
}

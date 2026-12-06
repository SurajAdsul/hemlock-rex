//! Code hosts behind one interface, so the list, grouping and actions don't
//! know which host they talk to. GitHub, through `gh`, is the only one.

mod detail;
#[cfg(test)]
pub mod fake;
pub mod github;
pub mod joblog;
#[cfg(test)]
pub mod meter;
pub mod record;
pub mod spend;

pub use detail::*;
pub use joblog::JobLog;

use anyhow::bail;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// `owner/name`, parsed once.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoId {
    owner: String,
    name: String,
}

impl RepoId {
    pub fn new(owner: &str, name: &str) -> anyhow::Result<RepoId> {
        let ok = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        if !ok(owner) || !ok(name) {
            bail!("expected a repository like owner/name, got {owner}/{name}");
        }
        Ok(RepoId {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// GitHub matches owners and names in any case; this is the one
    /// spelling of each repo, for keys that must not split by case.
    pub fn lowercase(&self) -> RepoId {
        RepoId {
            owner: self.owner.to_ascii_lowercase(),
            name: self.name.to_ascii_lowercase(),
        }
    }
}

impl FromStr for RepoId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<RepoId> {
        match s.split_once('/') {
            Some((owner, name)) => RepoId::new(owner, name),
            None => bail!("expected a repository like owner/name, got {s:?}"),
        }
    }
}

impl TryFrom<String> for RepoId {
    type Error = anyhow::Error;

    fn try_from(s: String) -> anyhow::Result<RepoId> {
        s.parse()
    }
}

impl From<RepoId> for String {
    fn from(repo: RepoId) -> String {
        repo.to_string()
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A PR or an issue: GitHub numbers both from one sequence per repo.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemRef {
    pub repo: RepoId,
    pub number: u64,
}

impl ItemRef {
    /// Whether `other` is this item, spelled in any case, as GitHub
    /// matches owners and names.
    pub fn same(&self, other: &ItemRef) -> bool {
        self.number == other.number
            && self.repo.owner.eq_ignore_ascii_case(&other.repo.owner)
            && self.repo.name.eq_ignore_ascii_case(&other.repo.name)
    }
}

impl fmt::Display for ItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.repo, self.number)
    }
}

/// Which items a listing covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// One repo's PRs and issues.
    Repo(RepoId),
    /// The viewer's PRs and issues across repos.
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ItemState {
    Open,
    /// Closed, merged included.
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRow {
    pub item: ItemRef,
    pub title: String,
    pub author: String,
    pub url: String,
    pub updated: jiff::Timestamp,
    pub state: PrState,
    pub draft: bool,
    pub head: String,
    pub base: String,
    pub ci: Ci,
    pub review: Review,
    /// Review threads not yet resolved.
    pub unresolved: u32,
    pub size: Size,
    /// Conflicts with its base branch.
    pub conflict: bool,
    pub you: Involvement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

/// The last commit's combined check status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ci {
    None,
    Pending,
    Passing,
    Failing,
}

/// The review decision branch protection reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Review {
    None,
    Required,
    Approved,
    ChangesRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Size {
    pub added: u32,
    pub removed: u32,
}

/// How the viewer is involved. A review requested from one of the
/// viewer's teams counts as requested from the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Involvement {
    pub review_requested: bool,
    pub authored: bool,
    pub assigned: bool,
    pub reviewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRow {
    pub item: ItemRef,
    pub title: String,
    pub author: String,
    pub url: String,
    pub updated: jiff::Timestamp,
    pub state: IssueState,
    pub labels: Vec<String>,
    pub comments: u32,
    pub assigned_to_you: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueState {
    Open,
    Completed,
    NotPlanned,
}

/// PRs or issues: each is listed by its own call, so the PRs paint without
/// waiting for the issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Prs,
    Issues,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rows {
    Prs(Vec<PrRow>),
    Issues(Vec<IssueRow>),
}

/// One fetch: the PRs or the issues of a scope in one state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub scope: Scope,
    pub state: ItemState,
    pub rows: Rows,
    pub fetched: jiff::Timestamp,
    /// From a [`Depth::Quick`] call: no CI, reviews, threads or conflicts.
    #[serde(default)]
    pub quick: bool,
    /// GitHub's errors about what it left out of a partial reply.
    #[serde(default)]
    pub warning: Option<String>,
}

/// How much of each row a listing asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Depth {
    /// Everything a row shows.
    Full,
    /// What one line needs: about a third of a full PR listing's time, so
    /// the first rows paint before the full listing arrives.
    Quick,
}

impl Listing {
    pub fn kind(&self) -> Kind {
        match self.rows {
            Rows::Prs(_) => Kind::Prs,
            Rows::Issues(_) => Kind::Issues,
        }
    }

    pub fn len(&self) -> usize {
        match &self.rows {
            Rows::Prs(prs) => prs.len(),
            Rows::Issues(issues) => issues.len(),
        }
    }
}

/// Why a host call failed, sorted by what the person can do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeError {
    /// The host's CLI isn't installed.
    Missing {
        cli: &'static str,
        install: &'static str,
    },
    NotLoggedIn {
        cli: &'static str,
        login: &'static str,
    },
    Network(String),
    /// The PR's head moved off the commit an action was pinned to.
    HeadMoved,
    /// GitHub's rate limit, hourly or per minute, in its own words.
    RateLimited(String),
    Failed(String),
}

impl fmt::Display for ForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ForgeError::Missing { cli, install } => {
                write!(f, "{cli} isn't installed; install it with: {install}")
            }
            ForgeError::NotLoggedIn { cli, login } => {
                write!(f, "{cli} isn't logged in; run: {login}")
            }
            ForgeError::Network(why) => write!(f, "network error: {why}"),
            ForgeError::HeadMoved => {
                f.write_str("the PR changed since you loaded it; press R to reload")
            }
            ForgeError::RateLimited(why) => write!(f, "GitHub's rate limit: {why}"),
            ForgeError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ForgeError {}

/// A PR's review threads as its item's call brought them, or why they
/// couldn't be read there, which fails them alone and not the item;
/// `None` for an issue.
pub type ItemThreads = Option<Result<Vec<Thread>, ForgeError>>;

pub trait Forge: Send + Sync {
    /// One call to the host, so a listing is one round trip.
    fn list(
        &self,
        scope: &Scope,
        state: ItemState,
        kind: Kind,
        depth: Depth,
    ) -> Result<Listing, ForgeError>;
    /// A PR or an issue, whichever the number is, and a PR's review
    /// threads as [`Forge::threads`] has them, from the same call.
    fn detail(&self, item: &ItemRef) -> Result<(Detail, ItemThreads), ForgeError>;
    /// Review threads, unresolved first.
    fn threads(&self, pr: &ItemRef) -> Result<Vec<Thread>, ForgeError>;
    /// GitHub's budget the latest replies showed lowest, while it's under
    /// [`spend::LOW`]; read from heads already asked for, so it costs no
    /// call.
    fn running_low(&self) -> Option<spend::Low> {
        None
    }
    /// The checks on the head commit, failing groups first.
    fn checks(&self, pr: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError>;
    /// A finished job's log, its tail kept when it's long. A job that is
    /// still running has none yet.
    fn job_log(&self, pr: &ItemRef, job: u64) -> Result<JobLog, ForgeError>;
    /// An Actions job's state and steps, unless they haven't changed since
    /// the answer `etag` tagged.
    fn job_run(&self, pr: &ItemRef, job: u64, etag: Option<&str>) -> Result<JobAnswer, ForgeError>;
    /// The PR's changes as a unified diff, as GitHub has them when it
    /// answers. It names no commit: a head read before it pairs it with
    /// one, and only a head read after it that agrees confirms the pair.
    fn diff(&self, pr: &ItemRef) -> Result<String, ForgeError>;
    /// The PR's head commit and branches, one quick call.
    fn head(&self, pr: &ItemRef) -> Result<PrHead, ForgeError>;
    /// The open PR in `repo` from the branch `head` names, its head and
    /// its title, in one call; `None` when there's none.
    fn branch_pr(&self, repo: &RepoId, head: &HeadRef) -> Result<Option<OpenPr>, ForgeError>;
    /// Each blob in `ids`, in order; `None` for an id that names no blob,
    /// or whose answer didn't say. An id may be abbreviated, as in a
    /// patch's `index` line.
    fn blobs(
        &self,
        repo: &RepoId,
        ids: &[&str],
        max_bytes: u64,
    ) -> Result<Vec<Option<Blob>>, ForgeError>;
    fn act(&self, item: &ItemRef, action: &Action) -> Result<(), ForgeError>;
    /// Posts a review comment, or a comment on the conversation for
    /// [`Anchor::Pr`], and returns its URL.
    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String, ForgeError>;
}

/// A PR's diff and the head commit it ends at, which review comments name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrPatch {
    pub diff: String,
    pub head: PrHead,
}

/// A branch a PR can come from: `owner:branch`, as GitHub names a PR's
/// head, so a fork's branch of the same name is another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadRef {
    pub owner: String,
    pub branch: String,
}

impl std::fmt::Display for HeadRef {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}:{}", self.owner, self.branch)
    }
}

/// A branch's open PR, as a lookup found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPr {
    pub item: ItemRef,
    pub head: PrHead,
    pub title: String,
}

/// Where a PR's patch ends and what it's compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrHead {
    /// The head commit's full id.
    pub oid: String,
    /// The head branch's name.
    pub branch: String,
    /// The base branch's name.
    pub base: String,
}

/// A blob, by its full id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub oid: String,
    /// `None` for a binary or truncated blob, or one over the size asked
    /// for: it can't be shown, and never will be, since a blob never
    /// changes.
    pub text: Option<String>,
}

/// Where a posted comment goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anchor {
    /// Lines of a file at the head commit, from `start` on `start_side`
    /// to `end` on `side`; the sides differ for lines from a removed one
    /// to an added one.
    Line {
        commit: String,
        path: String,
        start_side: DiffSide,
        start: u32,
        side: DiffSide,
        end: u32,
    },
    /// The whole file, at the head commit.
    File { commit: String, path: String },
    /// The conversation, not the diff.
    Pr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffSide {
    /// The base: removed and unchanged lines, numbered as before.
    Old,
    New,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_ids_parse_and_print_as_owner_slash_name() {
        let repo: RepoId = "cli/cli".parse().unwrap();
        assert_eq!((repo.owner(), repo.name()), ("cli", "cli"));
        assert_eq!(repo.to_string(), "cli/cli");
        assert!("cli".parse::<RepoId>().is_err());
        assert!("cli/".parse::<RepoId>().is_err());
        assert!("a/b/c".parse::<RepoId>().is_err());
        assert!("a b/c".parse::<RepoId>().is_err());
    }
}

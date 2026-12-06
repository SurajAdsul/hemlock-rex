//! What the design preview draws: a repo's PR listing, one PR's page, its
//! threads, checks and diff, held in memory and served by a forge that
//! makes no calls. The bundled one is built from the test fixtures plus
//! made-up rows; `--record` saves one of the user's own repos, read only,
//! under the cache dir.

use crate::forge::{
    Action, Anchor, Blob, CheckGroup, CheckJob, Ci, Depth, Detail, DetailKind, Forge, ForgeError,
    HeadRef, Involvement, IssueRow, IssueState, ItemRef, ItemState, ItemThreads, JobAnswer, JobLog,
    JobRun, Kind, Listing, OpenPr, Outcome, PrHead, PrRow, PrState, RepoId, Review, Rows, Scope,
    Size, Thread,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub repo: RepoId,
    pub prs: Listing,
    pub issues: Listing,
    /// The page every PR opens on, with that PR's own title and state.
    pub page: Detail,
    pub threads: Vec<Thread>,
    pub checks: Vec<CheckGroup>,
    /// Actions jobs' states and steps, by job id.
    #[serde(default)]
    pub runs: BTreeMap<u64, JobRun>,
    pub log: String,
    pub patch: String,
    pub head: Head,
    /// File contents by the id the patch's `index` lines give them.
    pub blobs: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Head {
    pub oid: String,
    pub branch: String,
    pub base: String,
}

/// The snapshots `--record` keeps; the oldest goes beyond this.
const KEPT: usize = 5;

impl Snapshot {
    /// The PR whose page and diff the snapshot holds.
    pub fn item(&self) -> &ItemRef {
        &self.page.item
    }

    pub fn row(&self, item: &ItemRef) -> Option<&PrRow> {
        match &self.prs.rows {
            Rows::Prs(rows) => rows.iter().find(|r| r.item.number == item.number),
            Rows::Issues(_) => None,
        }
    }

    fn issue(&self, item: &ItemRef) -> Option<&IssueRow> {
        match &self.issues.rows {
            Rows::Issues(rows) => rows.iter().find(|r| r.item.number == item.number),
            Rows::Prs(_) => None,
        }
    }

    /// cli/cli#15111's page, threads and checks from the test fixtures,
    /// sixteen made-up PRs in every state around it, and a two-file diff,
    /// dated back from `now`.
    pub fn bundled(now: jiff::Timestamp) -> Result<Snapshot> {
        let (mut page, threads, checks, log) = crate::forge::github::sample()?;
        let runs = crate::forge::github::sample_runs()?.into_iter().collect();
        page.body = BODY.to_owned();
        let repo = page.item.repo.clone();
        let (patch, blobs) = bundled_patch();
        let ago = |minutes: i64| now - jiff::SignedDuration::from_mins(minutes);
        let prs = sample_rows(&repo, &page, ago);
        let issues = sample_issues(&repo, ago);
        let DetailKind::Pr(pr) = &page.kind else {
            anyhow::bail!("the bundled page is a PR");
        };
        let head = Head {
            oid: pr.head_oid.clone(),
            branch: pr.head.clone(),
            base: pr.base.clone(),
        };
        let listing = |rows| Listing {
            scope: Scope::Repo(repo.clone()),
            state: ItemState::Open,
            rows,
            fetched: ago(1),
            quick: false,
            warning: None,
        };
        Ok(Snapshot {
            prs: listing(Rows::Prs(prs)),
            issues: listing(Rows::Issues(issues)),
            repo,
            page,
            threads,
            checks,
            runs,
            log,
            patch,
            head,
            blobs,
        })
    }

    /// `repo` as GitHub has it now, read only: its open PRs and issues,
    /// and the first PR's page, threads, checks, diff and file contents.
    pub fn record(forge: &dyn Forge, repo: &RepoId) -> Result<Snapshot> {
        let scope = Scope::Repo(repo.clone());
        let prs = forge.list(&scope, ItemState::Open, Kind::Prs, Depth::Full)?;
        // A repo with issues turned off still previews.
        let issues = forge
            .list(&scope, ItemState::Open, Kind::Issues, Depth::Full)
            .unwrap_or_else(|_| Listing {
                rows: Rows::Issues(Vec::new()),
                ..prs.clone()
            });
        let Rows::Prs(rows) = &prs.rows else {
            anyhow::bail!("GitHub listed issues for PRs");
        };
        let first = rows.first().context(format!("{repo} has no open PRs"))?;
        let item = first.item.clone();
        let (page, threads) = forge.detail(&item)?;
        let patch = forge.diff(&item)?;
        let head = forge.head(&item)?;
        let ids: Vec<String> = crate::diff::patch::parse(&patch)?
            .files
            .iter()
            .flat_map(|f| [f.old_id.clone(), f.new_id.clone()])
            .flatten()
            .filter(|id| !id.trim_matches('0').is_empty())
            .collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let found = forge.blobs(repo, &refs, MAX_BLOB_BYTES)?;
        let blobs = ids
            .iter()
            .cloned()
            .zip(found.into_iter().map(|b| b.and_then(|b| b.text)))
            .collect();
        let checks = forge.checks(&item).unwrap_or_default();
        // Each job's steps are a REST call: the failed jobs', which the
        // preview opens on, then the next few in the list's order.
        let mut jobs: Vec<&CheckJob> = checks
            .iter()
            .filter(|g| g.run.is_some())
            .flat_map(|g| &g.jobs)
            .filter(|j| j.id.is_some())
            .collect();
        jobs.sort_by_key(|j| !matches!(j.outcome, Outcome::Failed | Outcome::Cancelled));
        let runs = jobs
            .iter()
            .filter_map(|j| j.id)
            .take(RECORDED_RUNS)
            .filter_map(|id| match forge.job_run(&item, id, None) {
                Ok(JobAnswer::Changed { run, .. }) => Some((id, run)),
                _ => None,
            })
            .collect();
        Ok(Snapshot {
            repo: repo.clone(),
            prs,
            issues,
            threads: threads.transpose()?.unwrap_or_default(),
            checks,
            runs,
            page,
            log: String::new(),
            patch,
            head: Head {
                oid: head.oid,
                branch: head.branch,
                base: head.base,
            },
            blobs,
        })
    }

    /// Writes this under `cache`'s `preview` dir, kept to the user (0700),
    /// and prunes all but the newest [`KEPT`]. Returns the file.
    pub fn save(&self, cache: &Path) -> Result<PathBuf> {
        let dir = dir(cache);
        private_dir(&dir)?;
        let path = dir.join(format!("{}--{}.json", self.repo.owner(), self.repo.name()));
        crate::paths::write_atomic(&path, &serde_json::to_vec(self)?)?;
        let mut kept = saved(cache);
        for (old, _) in kept.drain(KEPT.min(kept.len())..) {
            let _ = std::fs::remove_file(old);
        }
        Ok(path)
    }

    /// A saved snapshot; a missing or unreadable one is `None`.
    pub fn load(path: &Path) -> Option<Snapshot> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }
}

const MAX_BLOB_BYTES: u64 = 2 * 1024 * 1024;

/// How many jobs' steps `record` asks for, failed ones first; opening
/// another says the snapshot has none for it.
const RECORDED_RUNS: usize = 5;

fn dir(cache: &Path) -> PathBuf {
    cache.join("preview")
}

/// `dir` and its parents, `dir` itself readable by the user alone.
pub fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} private", dir.display()))
}

/// The snapshots saved under `cache`, newest first.
pub fn saved(cache: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut found: Vec<_> = std::fs::read_dir(dir(cache))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect();
    found.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    found
}

/// The saved snapshot of `repo`.
pub fn saved_of(cache: &Path, repo: &RepoId) -> PathBuf {
    dir(cache).join(format!("{}--{}.json", repo.owner(), repo.name()))
}

/// Serves a snapshot: every PR opens the snapshot's page under its own
/// title, and nothing reaches the network. Actions and posts are refused.
pub struct SnapshotForge {
    snap: Snapshot,
}

impl SnapshotForge {
    pub fn new(snap: Snapshot) -> SnapshotForge {
        SnapshotForge { snap }
    }
}

fn read_only<T>() -> Result<T, ForgeError> {
    Err(ForgeError::Failed(
        "the design preview is read only".to_owned(),
    ))
}

impl Forge for SnapshotForge {
    fn list(
        &self,
        scope: &Scope,
        state: ItemState,
        kind: Kind,
        _: Depth,
    ) -> Result<Listing, ForgeError> {
        let mut listing = match kind {
            Kind::Prs => self.snap.prs.clone(),
            Kind::Issues => self.snap.issues.clone(),
        };
        if state == ItemState::Closed {
            listing.rows = match kind {
                Kind::Prs => Rows::Prs(Vec::new()),
                Kind::Issues => Rows::Issues(Vec::new()),
            };
        }
        listing.scope = scope.clone();
        listing.state = state;
        Ok(listing)
    }

    fn detail(&self, item: &ItemRef) -> Result<(Detail, ItemThreads), ForgeError> {
        if let Some(row) = self.snap.issue(item) {
            let issue = Detail {
                item: item.clone(),
                url: row.url.clone(),
                title: row.title.clone(),
                body: ISSUE_BODY.to_owned(),
                author: row.author.clone(),
                created: row.updated,
                labels: row.labels.clone(),
                assignees: Vec::new(),
                timeline: Vec::new(),
                kind: DetailKind::Issue(row.state),
                warning: None,
            };
            return Ok((issue, None));
        }
        let mut page = self.snap.page.clone();
        if let Some(row) = self.snap.row(item) {
            page.item = item.clone();
            page.title = row.title.clone();
            page.author = row.author.clone();
            page.url = row.url.clone();
            if let DetailKind::Pr(pr) = &mut page.kind {
                pr.state = row.state;
                pr.draft = row.draft;
                pr.review = row.review;
                pr.ci = row.ci;
                pr.size = row.size;
                pr.head = row.head.clone();
            }
        }
        let threads = matches!(page.kind, DetailKind::Pr(_)).then(|| Ok(self.snap.threads.clone()));
        Ok((page, threads))
    }

    fn threads(&self, item: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        match self.snap.issue(item) {
            Some(_) => Ok(Vec::new()),
            None => Ok(self.snap.threads.clone()),
        }
    }

    fn checks(&self, item: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        match self.snap.issue(item) {
            Some(_) => Ok(Vec::new()),
            None => Ok(self.snap.checks.clone()),
        }
    }

    fn job_log(&self, _: &ItemRef, _: u64) -> Result<JobLog, ForgeError> {
        Ok(JobLog::parse(self.snap.log.as_bytes()))
    }

    fn job_run(&self, _: &ItemRef, job: u64, _: Option<&str>) -> Result<JobAnswer, ForgeError> {
        match self.snap.runs.get(&job) {
            Some(run) => Ok(JobAnswer::Changed {
                run: run.clone(),
                etag: None,
            }),
            None => Err(ForgeError::Failed(
                "the snapshot has no steps for this job".to_owned(),
            )),
        }
    }

    fn diff(&self, _: &ItemRef) -> Result<String, ForgeError> {
        Ok(self.snap.patch.clone())
    }

    fn head(&self, _: &ItemRef) -> Result<PrHead, ForgeError> {
        let head = &self.snap.head;
        Ok(PrHead {
            oid: head.oid.clone(),
            branch: head.branch.clone(),
            base: head.base.clone(),
        })
    }

    fn blobs(&self, _: &RepoId, ids: &[&str], _: u64) -> Result<Vec<Option<Blob>>, ForgeError> {
        Ok(ids
            .iter()
            .map(|id| {
                let text = self.snap.blobs.get(*id)?.clone();
                Some(Blob {
                    oid: (*id).to_owned(),
                    text,
                })
            })
            .collect())
    }

    fn act(&self, _: &ItemRef, _: &Action) -> Result<(), ForgeError> {
        read_only()
    }

    fn branch_pr(&self, _: &RepoId, _: &HeadRef) -> Result<Option<OpenPr>, ForgeError> {
        read_only()
    }

    fn post_comment(&self, _: &ItemRef, _: &Anchor, _: &str) -> Result<String, ForgeError> {
        read_only()
    }
}

/// Every issue's page body: the snapshot keeps issues' rows, not their
/// pages.
const ISSUE_BODY: &str = "### Describe the bug

Running the command with `--name` set to a branch that already exists
fails with a message that doesn't say why.

### Steps to reproduce

1. Push a branch named `fix-1`.
2. Run `gh issue develop 1 --name fix-1`.

> The preview keeps each issue's row, not its page, so every issue opens
> on this text.
";

/// A PR body with what PR bodies hold: a template's HTML comment,
/// headings, lists, code, a table, a quote and a details block.
const BODY: &str = r#"<!--
Thank you for contributing! Please describe the change and how you tested it.
-->

Fixes #14946

## Description

When `--name` names a branch that already exists on the remote, the
`createLinkedBranch` mutation returns `linkedBranch: null` with no errors,
and `gh issue develop` fails with *"API returned empty branch name"*. The
error now says the branch **may already exist** in the target repo.

- The old message stays when `--name` wasn't given.
- No extra API call: a lookup before the mutation would slow every run.

### How did you test this change?

```go
func TestDevelopExistingBranch(t *testing.T) {
	reg.Register(httpmock.GraphQL(`mutation CreateLinkedBranch\b`),
		httpmock.StringResponse(`{"data":{"createLinkedBranch":{"linkedBranch":null}}}`))
	_, err := runCommand(reg, "123 --name existing")
	assert.EqualError(t, err, `could not create branch "existing": it may already exist in OWNER/REPO`)
}
```

| Case | Before | After |
|------|--------|-------|
| `--name` taken | empty branch name | may already exist |
| no `--name` | empty branch name | empty branch name |

> The API doesn't say why it returned null, so the message says "may".

<details>
<summary>Full test output</summary>

```
=== RUN   TestDevelopExistingBranch
--- PASS: TestDevelopExistingBranch (0.00s)
PASS
ok  	github.com/cli/cli/v2/pkg/cmd/issue/develop	0.412s
```

</details>
"#;

/// A unified diff of the two bundled files and their contents by the ids
/// its `index` lines give them.
fn bundled_patch() -> (String, BTreeMap<String, Option<String>>) {
    let files = [
        (
            "pkg/cmd/issue/develop/develop.go",
            include_str!("fixtures/develop-old.go"),
            include_str!("fixtures/develop-new.go"),
        ),
        (
            "docs/issue-develop.md",
            include_str!("fixtures/develop-old.md"),
            include_str!("fixtures/develop-new.md"),
        ),
    ];
    let mut patch = String::new();
    let mut blobs = BTreeMap::new();
    for (path, old, new) in files {
        let id = |text: &str| format!("{:016x}", crate::diff::patch::fnv1a(text.as_bytes()));
        let (old_id, new_id) = (id(old), id(new));
        patch.push_str(&format!(
            "diff --git a/{path} b/{path}\nindex {old_id}..{new_id} 100644\n"
        ));
        let diff = similar::TextDiff::from_lines(old, new);
        patch.push_str(
            &diff
                .unified_diff()
                .context_radius(3)
                .header(&format!("a/{path}"), &format!("b/{path}"))
                .to_string(),
        );
        blobs.insert(old_id, Some(old.to_owned()));
        blobs.insert(new_id, Some(new.to_owned()));
    }
    (patch, blobs)
}

/// A row of the bundled listing.
struct Sample {
    number: u64,
    title: &'static str,
    author: &'static str,
    minutes: i64,
    review: Review,
    ci: Ci,
    size: (u32, u32),
    unresolved: u32,
    conflict: bool,
    draft: bool,
    /// You opened it.
    yours: bool,
    /// Your review is asked for.
    asked: bool,
}

const fn sample(number: u64, title: &'static str, author: &'static str, minutes: i64) -> Sample {
    Sample {
        number,
        title,
        author,
        minutes,
        review: Review::Required,
        ci: Ci::Passing,
        size: (10, 2),
        unresolved: 0,
        conflict: false,
        draft: false,
        yours: false,
        asked: false,
    }
}

const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

fn sample_rows(repo: &RepoId, page: &Detail, ago: impl Fn(i64) -> jiff::Timestamp) -> Vec<PrRow> {
    let samples = [
        Sample {
            size: (14, 3),
            ..sample(page.item.number, "", "", 3 * HOUR)
        },
        Sample {
            review: Review::ChangesRequested,
            ci: Ci::Failing,
            size: (312, 41),
            unresolved: 2,
            yours: true,
            ..sample(
                15204,
                "feat(pr): show the merge queue position in `gh pr status`",
                "octocat",
                40,
            )
        },
        Sample {
            review: Review::Approved,
            size: (58, 9),
            yours: true,
            ..sample(
                15198,
                "fix(api): retry GraphQL requests that hit a secondary rate limit",
                "octocat",
                2 * HOUR,
            )
        },
        Sample {
            draft: true,
            ci: Ci::Pending,
            review: Review::None,
            size: (21, 4),
            yours: true,
            ..sample(
                15190,
                "docs: clarify the `--json` fields of `gh run view`",
                "octocat",
                5 * HOUR,
            )
        },
        Sample {
            size: (3, 3),
            asked: true,
            ..sample(
                15187,
                "chore(deps): bump golang.org/x/crypto from 0.31.0 to 0.35.0",
                "dependabot",
                DAY,
            )
        },
        Sample {
            ci: Ci::Failing,
            size: (1840, 96),
            asked: true,
            ..sample(
                15180,
                "Add `gh repo autolink` subcommands to create, list, view and delete a repository's autolinks, with key prefixes and numeric-only references",
                "williammartin",
                DAY + 3 * HOUR,
            )
        },
        Sample {
            size: (88, 12),
            ..sample(
                15172,
                "issue list: 支持按里程碑筛选，并让中文标题正确对齐",
                "liuxin",
                2 * DAY,
            )
        },
        Sample {
            review: Review::Approved,
            conflict: true,
            size: (64, 30),
            ..sample(
                15166,
                "fix(codespace): stop ssh hanging while the codespace shuts down",
                "babakks",
                3 * DAY,
            )
        },
        Sample {
            review: Review::None,
            ci: Ci::None,
            size: (420, 388),
            ..sample(
                15161,
                "refactor: build the API client in the factory",
                "andyfeller",
                4 * DAY,
            )
        },
        Sample {
            ci: Ci::Pending,
            unresolved: 3,
            size: (233, 17),
            ..sample(
                15155,
                "feat(attestation): verify bundles fetched from OCI registries",
                "malancas",
                6 * DAY,
            )
        },
        Sample {
            ci: Ci::Failing,
            size: (12, 10),
            ..sample(
                15149,
                "chore(deps): bump github.com/spf13/cobra from 1.8.1 to 1.9.1",
                "dependabot",
                9 * DAY,
            )
        },
        Sample {
            review: Review::Approved,
            size: (45, 6),
            ..sample(
                15140,
                "fix(pr checkout): respect --force when the local branch has diverged",
                "samcoe",
                12 * DAY,
            )
        },
        Sample {
            draft: true,
            review: Review::None,
            ci: Ci::None,
            size: (2310, 0),
            ..sample(
                15133,
                "WIP: experiment with a full-screen `gh pr list`",
                "mislav",
                18 * DAY,
            )
        },
        Sample {
            review: Review::ChangesRequested,
            ci: Ci::Failing,
            conflict: true,
            unresolved: 1,
            size: (19, 7),
            ..sample(
                15120,
                "fix(auth): don't print the token unless --show-token is given",
                "jtmcg",
                26 * DAY,
            )
        },
        Sample {
            size: (6, 6),
            ..sample(
                15102,
                "chore(deps): bump actions/checkout from 4 to 5 in the github-actions group",
                "dependabot",
                35 * DAY,
            )
        },
        Sample {
            review: Review::Approved,
            size: (77, 0),
            ..sample(
                15090,
                "test: cover `gh release download` with a pattern that matches nothing",
                "BagToad",
                70 * DAY,
            )
        },
    ];
    samples
        .into_iter()
        .map(|s| {
            let item = ItemRef {
                repo: repo.clone(),
                number: s.number,
            };
            let (title, author) = if s.number == page.item.number {
                (page.title.clone(), page.author.clone())
            } else {
                (s.title.to_owned(), s.author.to_owned())
            };
            PrRow {
                url: format!("https://github.com/{repo}/pull/{}", s.number),
                item,
                title,
                author,
                updated: ago(s.minutes),
                state: PrState::Open,
                draft: s.draft,
                head: format!("branch-{}", s.number),
                base: "trunk".to_owned(),
                ci: s.ci,
                review: s.review,
                unresolved: s.unresolved,
                size: Size {
                    added: s.size.0,
                    removed: s.size.1,
                },
                conflict: s.conflict,
                you: Involvement {
                    review_requested: s.asked,
                    authored: s.yours,
                    assigned: false,
                    reviewed: false,
                },
            }
        })
        .collect()
}

fn sample_issues(repo: &RepoId, ago: impl Fn(i64) -> jiff::Timestamp) -> Vec<IssueRow> {
    let issue = |number: u64, title: &str, labels: &[&str], comments, minutes, mine| IssueRow {
        item: ItemRef {
            repo: repo.clone(),
            number,
        },
        title: title.to_owned(),
        author: "octocat".to_owned(),
        url: format!("https://github.com/{repo}/issues/{number}"),
        updated: ago(minutes),
        state: IssueState::Open,
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        comments,
        assigned_to_you: mine,
    };
    vec![
        issue(
            14946,
            "`gh issue develop` fails with \"API returned empty branch name\"",
            &["bug"],
            6,
            4 * HOUR,
            false,
        ),
        issue(
            14931,
            "Support `--json` on `gh codespace list`",
            &["enhancement", "codespaces"],
            2,
            2 * DAY,
            true,
        ),
        issue(
            14902,
            "Docs: the manual's search page doesn't mention qualifiers",
            &[],
            0,
            9 * DAY,
            false,
        ),
    ]
}

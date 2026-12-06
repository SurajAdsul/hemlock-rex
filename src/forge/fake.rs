//! A forge for tests: answers from fields, and keeps what it was asked to
//! post.

use super::*;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    /// What `list` answers for PRs.
    pub listing: Option<Listing>,
    pub detail: Option<Detail>,
    /// The PR's diff and head as GitHub has them.
    pub patch: Option<PrPatch>,
    /// Each PR's own diff and head, by number, in place of `patch`.
    pub patches: HashMap<u64, PrPatch>,
    /// What `head` and `branch_pr` answer first, one per call, as if the
    /// PR was pushed to meanwhile; then `patch`'s head.
    pub heads: Mutex<VecDeque<PrHead>>,
    /// `blobs` fails, as when GitHub can't be reached.
    pub blobs_fail: bool,
    /// Each `diff`, `head` and `blobs` call, in order.
    pub calls: Mutex<Vec<&'static str>>,
    /// Blob texts by the ids a patch names.
    pub blobs: HashMap<String, String>,
    pub threads: Vec<Thread>,
    /// What `checks` answers; a test changes it as a run moves on.
    pub checks: Mutex<Vec<CheckGroup>>,
    /// Raw job logs by job id.
    pub logs: HashMap<u64, String>,
    /// Jobs' states and steps by job id; a test changes them as a job
    /// moves on.
    pub runs: Mutex<HashMap<u64, JobRun>>,
    /// Each job asked for with `job_run`, and the tag it was asked with.
    pub runs_asked: Mutex<Vec<(u64, Option<String>)>>,
    pub posted: Mutex<Vec<(ItemRef, Anchor, String)>>,
    /// The open PR from each branch, by its head (`owner:branch`): its
    /// number and title; its head is the PR's patch's.
    pub branch_prs: HashMap<String, (u64, String)>,
    /// Each page part asked for, in order: `detail #7`, `threads #7`, …
    pub asked: Mutex<Vec<String>>,
    /// Comments posted with `act`, which `detail` shows from then on.
    pub comments: Mutex<Vec<String>>,
    /// A page part's fetch or a head read waits while a test holds this,
    /// as gh does on a slow network; it's counted as asked before it waits.
    pub gate: Mutex<()>,
    /// `detail` panics, as a bug in parsing gh's answer would.
    pub crash: bool,
    /// `diff` panics.
    pub diff_crash: bool,
    /// A `diff` call waits while a test holds this; it's counted first.
    pub diff_gate: Mutex<()>,
    /// `head` panics.
    pub head_crash: bool,
    /// How many ids each `blobs` call asked for.
    pub blob_asks: Mutex<Vec<usize>>,
    /// Once `heads` is used up, `head` fails, as when the network drops.
    pub heads_then_fail: bool,
    /// A `blobs` call waits while a test holds this; it's counted first.
    pub blobs_gate: Mutex<()>,
    /// A post waits while a test holds this, as gh does on a stalled
    /// network; it's counted in `posted` first.
    pub post_gate: Mutex<()>,
    /// What `running_low` says, as GitHub's counters would.
    pub low: Mutex<Option<spend::Low>>,
}

impl Fake {
    fn patch(&self, item: &ItemRef) -> Option<&PrPatch> {
        self.patches.get(&item.number).or(self.patch.as_ref())
    }

    fn ask(&self, what: &str, item: &ItemRef) {
        let asked = format!("{what} #{}", item.number);
        self.asked.lock().unwrap().push(asked);
        drop(self.gate.lock());
    }
}

fn none<T>(what: &str) -> Result<T, ForgeError> {
    Err(ForgeError::Failed(format!("the fake forge has no {what}")))
}

impl Forge for Fake {
    fn list(&self, _: &Scope, _: ItemState, kind: Kind, _: Depth) -> Result<Listing, ForgeError> {
        match (&self.listing, kind) {
            (Some(listing), Kind::Prs) => Ok(listing.clone()),
            _ => none("listing"),
        }
    }

    /// `threads` with a PR, as GitHub's one call brings them.
    fn detail(&self, item: &ItemRef) -> Result<(Detail, ItemThreads), ForgeError> {
        self.ask("detail", item);
        assert!(!self.crash, "the fake forge crashed");
        let mut detail = self.detail.clone().map_or_else(|| none("detail"), Ok)?;
        for body in self.comments.lock().unwrap().iter() {
            detail.timeline.push(Event {
                at: jiff::Timestamp::now(),
                actor: "me".to_owned(),
                kind: EventKind::Comment {
                    body: body.clone(),
                    url: format!("https://github.com/{}/pull/{}#c", item.repo, item.number),
                },
            });
        }
        let threads = matches!(detail.kind, DetailKind::Pr(_)).then(|| Ok(self.threads.clone()));
        Ok((detail, threads))
    }

    fn threads(&self, item: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        self.ask("threads", item);
        Ok(self.threads.clone())
    }

    fn running_low(&self) -> Option<spend::Low> {
        self.low.lock().unwrap().clone()
    }

    fn checks(&self, item: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        self.ask("checks", item);
        Ok(self.checks.lock().unwrap().clone())
    }

    fn job_log(&self, _: &ItemRef, job: u64) -> Result<JobLog, ForgeError> {
        self.logs
            .get(&job)
            .map_or_else(|| none("log"), |raw| Ok(JobLog::parse(raw.as_bytes())))
    }

    /// Tags each answer by the job's id and state, and answers
    /// `Unchanged` when asked with the tag of the job as it is now, as
    /// GitHub's `ETag` does.
    fn job_run(&self, _: &ItemRef, job: u64, etag: Option<&str>) -> Result<JobAnswer, ForgeError> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        self.runs_asked
            .lock()
            .unwrap()
            .push((job, etag.map(str::to_owned)));
        let runs = self.runs.lock().unwrap();
        let Some(run) = runs.get(&job) else {
            return none("job");
        };
        let mut hasher = DefaultHasher::new();
        format!("{run:?}").hash(&mut hasher);
        let tag = format!("{job}-{:x}", hasher.finish());
        if etag == Some(tag.as_str()) {
            return Ok(JobAnswer::Unchanged);
        }
        Ok(JobAnswer::Changed {
            run: run.clone(),
            etag: Some(tag),
        })
    }

    fn diff(&self, item: &ItemRef) -> Result<String, ForgeError> {
        self.calls.lock().unwrap().push("diff");
        drop(self.diff_gate.lock());
        assert!(!self.diff_crash, "the fake forge crashed");
        self.patch(item)
            .map_or_else(|| none("patch"), |p| Ok(p.diff.clone()))
    }

    fn head(&self, item: &ItemRef) -> Result<PrHead, ForgeError> {
        self.calls.lock().unwrap().push("head");
        drop(self.gate.lock());
        assert!(!self.head_crash, "the fake forge crashed");
        if let Some(head) = self.heads.lock().unwrap().pop_front() {
            return Ok(head);
        }
        if self.heads_then_fail {
            return Err(ForgeError::Network("offline".into()));
        }
        self.patch(item)
            .map_or_else(|| none("patch"), |p| Ok(p.head.clone()))
    }

    /// Asked as `branch_pr o/r o:feature`.
    fn branch_pr(&self, repo: &RepoId, head: &HeadRef) -> Result<Option<OpenPr>, ForgeError> {
        self.calls.lock().unwrap().push("branch_pr");
        self.asked
            .lock()
            .unwrap()
            .push(format!("branch_pr {repo} {head}"));
        let Some((number, title)) = self.branch_prs.get(&head.to_string()) else {
            return Ok(None);
        };
        let item = ItemRef {
            repo: repo.clone(),
            number: *number,
        };
        let next = self.heads.lock().unwrap().pop_front();
        let head = match next {
            Some(head) => head,
            None => self
                .patch(&item)
                .map_or_else(|| none("patch"), |p| Ok(p.head.clone()))?,
        };
        Ok(Some(OpenPr {
            item,
            head,
            title: title.clone(),
        }))
    }

    /// A blob's full id is the id it was asked by.
    fn blobs(&self, _: &RepoId, ids: &[&str], _: u64) -> Result<Vec<Option<Blob>>, ForgeError> {
        self.calls.lock().unwrap().push("blobs");
        self.blob_asks.lock().unwrap().push(ids.len());
        drop(self.blobs_gate.lock());
        if self.blobs_fail {
            return Err(ForgeError::Network("offline".into()));
        }
        Ok(ids
            .iter()
            .map(|id| {
                self.blobs.get(*id).map(|text| Blob {
                    oid: (*id).to_owned(),
                    text: Some(text.clone()),
                })
            })
            .collect())
    }

    fn act(&self, _: &ItemRef, action: &Action) -> Result<(), ForgeError> {
        match action {
            Action::Comment { body } => {
                self.comments.lock().unwrap().push(body.clone());
                Ok(())
            }
            _ => none("actions but comments"),
        }
    }

    fn post_comment(&self, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String, ForgeError> {
        let count = {
            let mut posted = self.posted.lock().unwrap();
            posted.push((pr.clone(), at.clone(), body.to_owned()));
            posted.len()
        };
        drop(self.post_gate.lock());
        Ok(format!(
            "https://github.com/{}/pull/{}#c{count}",
            pr.repo, pr.number
        ))
    }
}

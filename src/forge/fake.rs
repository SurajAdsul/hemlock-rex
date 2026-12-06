//! A forge for tests: answers from fields, and keeps what it was asked to
//! post.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    pub detail: Option<Detail>,
    pub patch: Option<PrPatch>,
    /// Blob texts by the ids a patch names.
    pub blobs: HashMap<String, String>,
    pub threads: Vec<Thread>,
    pub checks: Vec<CheckGroup>,
    /// Job logs by job id.
    pub logs: HashMap<u64, String>,
    pub posted: Mutex<Vec<(ItemRef, Anchor, String)>>,
    /// Each page part asked for, in order: `detail #7`, `threads #7`, …
    pub asked: Mutex<Vec<String>>,
    /// Comments posted with `act`, which `detail` shows from then on.
    pub comments: Mutex<Vec<String>>,
    /// A page part's fetch waits while a test holds this, as gh does on a
    /// slow network; it's counted as asked before it waits.
    pub gate: Mutex<()>,
    /// `detail` panics, as a bug in parsing gh's answer would.
    pub crash: bool,
}

impl Fake {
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
    fn list(&self, _: &Scope, _: ItemState, _: Kind, _: Depth) -> Result<Listing, ForgeError> {
        none("listing")
    }

    fn detail(&self, item: &ItemRef) -> Result<Detail, ForgeError> {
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
        Ok(detail)
    }

    fn threads(&self, item: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        self.ask("threads", item);
        Ok(self.threads.clone())
    }

    fn checks(&self, item: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        self.ask("checks", item);
        Ok(self.checks.clone())
    }

    fn job_log(&self, _: &ItemRef, job: u64) -> Result<String, ForgeError> {
        self.logs.get(&job).cloned().map_or_else(|| none("log"), Ok)
    }

    fn patch(&self, _: &ItemRef) -> Result<PrPatch, ForgeError> {
        self.patch.clone().map_or_else(|| none("patch"), Ok)
    }

    fn blobs(&self, _: &RepoId, ids: &[&str], _: u64) -> Result<Vec<Option<String>>, ForgeError> {
        Ok(ids.iter().map(|id| self.blobs.get(*id).cloned()).collect())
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
        let mut posted = self.posted.lock().unwrap();
        posted.push((pr.clone(), at.clone(), body.to_owned()));
        Ok(format!(
            "https://github.com/{}/pull/{}#c{}",
            pr.repo,
            pr.number,
            posted.len()
        ))
    }
}

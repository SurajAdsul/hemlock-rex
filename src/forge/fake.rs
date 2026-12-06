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
}

impl Fake {
    fn ask(&self, what: &str, item: &ItemRef) {
        let asked = format!("{what} #{}", item.number);
        self.asked.lock().unwrap().push(asked);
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
        self.detail.clone().map_or_else(|| none("detail"), Ok)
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

    fn act(&self, _: &ItemRef, _: &Action) -> Result<(), ForgeError> {
        none("actions")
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

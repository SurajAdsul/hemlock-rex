//! A forge for tests: answers from fields, and keeps what it was asked to
//! post.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    pub patch: Option<PrPatch>,
    /// Blob texts by the ids a patch names.
    pub blobs: HashMap<String, String>,
    pub threads: Vec<Thread>,
    pub checks: Vec<CheckGroup>,
    /// Job logs by job id.
    pub logs: HashMap<u64, String>,
    pub posted: Mutex<Vec<(ItemRef, Anchor, String)>>,
    /// How many ids each `blobs` call asked for.
    pub asked: Mutex<Vec<usize>>,
}

fn none<T>(what: &str) -> Result<T, ForgeError> {
    Err(ForgeError::Failed(format!("the fake forge has no {what}")))
}

impl Forge for Fake {
    fn list(&self, _: &Scope, _: ItemState, _: Kind, _: Depth) -> Result<Listing, ForgeError> {
        none("listing")
    }

    fn detail(&self, _: &ItemRef) -> Result<Detail, ForgeError> {
        none("detail")
    }

    fn threads(&self, _: &ItemRef) -> Result<Vec<Thread>, ForgeError> {
        Ok(self.threads.clone())
    }

    fn checks(&self, _: &ItemRef) -> Result<Vec<CheckGroup>, ForgeError> {
        Ok(self.checks.clone())
    }

    fn job_log(&self, _: &ItemRef, job: u64) -> Result<String, ForgeError> {
        self.logs.get(&job).cloned().map_or_else(|| none("log"), Ok)
    }

    fn patch(&self, _: &ItemRef) -> Result<PrPatch, ForgeError> {
        self.patch.clone().map_or_else(|| none("patch"), Ok)
    }

    fn head(&self, pr: &ItemRef) -> Result<PrHead, ForgeError> {
        self.patch(pr).map(|patch| patch.head)
    }

    /// A blob's full id is the id it was asked by.
    fn blobs(&self, _: &RepoId, ids: &[&str], _: u64) -> Result<Vec<Option<Blob>>, ForgeError> {
        self.asked.lock().unwrap().push(ids.len());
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

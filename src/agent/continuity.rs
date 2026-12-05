//! The pane each origin last sent to, so one conversation stays in one
//! pane: `<state>/agent-routes.json`, keyed per session and repo, and per
//! PR for PR sends.

use super::gather::Origin;
use super::rank::{Candidate, RepoMatch};
use crate::paths::write_atomic;
use crate::rex::ids::{BlockId, SessionId};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FILE: &str = "agent-routes.json";
/// Entries untouched for this long are dropped when the file is written.
const KEEP_FOR_DAYS: i64 = 30;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
struct Routes(BTreeMap<String, Entry>);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    block: String,
    /// Unix seconds.
    at: i64,
}

/// The keys an origin records under: a PR send's PR, else its session and
/// repo (or directory, outside a repo). A PR send continues only that PR's
/// conversation: another PR's agent, last sent to from the same pane, is
/// no reason to pass over the agent on this PR's branch.
pub fn keys(origin: &Origin, session: &SessionId) -> Vec<String> {
    let key = match (&origin.pr, &origin.repo) {
        (Some(pr), _) => format!("pr:{}#{}", pr.item.repo, pr.item.number),
        (None, Some(repo)) => format!("repo:{session}:{}", repo.common_dir.display()),
        (None, None) => format!("dir:{session}:{}", origin.cwd.display()),
    };
    vec![key]
}

fn path(state: &Path) -> PathBuf {
    state.join(FILE)
}

fn load(state: &Path) -> Routes {
    std::fs::read(path(state))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The pane last sent to under the first key that has one, if it's still
/// open and still in the origin's repo. A closed pane's entry is ignored.
pub fn target(
    state: &Path,
    keys: &[String],
    origin: &Origin,
    candidates: &[Candidate],
) -> Option<BlockId> {
    let routes = load(state);
    keys.iter().find_map(|key| {
        let entry = routes.0.get(key)?;
        candidates
            .iter()
            .find(|c| {
                c.pane.block.as_str() == entry.block
                    && (c.repo_match != RepoMatch::Unrelated
                        || (origin.repo.is_none() && origin.pr.is_none()))
            })
            .map(|c| c.pane.block.clone())
    })
}

/// Remembers `block` under every key.
pub fn record(state: &Path, keys: &[String], block: &BlockId, now: i64) -> Result<()> {
    let mut routes = load(state);
    routes
        .0
        .retain(|_, e| now - e.at < KEEP_FOR_DAYS * 24 * 60 * 60);
    for key in keys {
        routes.0.insert(
            key.clone(),
            Entry {
                block: block.to_string(),
                at: now,
            },
        );
    }
    write_atomic(&path(state), &serde_json::to_vec_pretty(&routes)?)
}

#[cfg(test)]
mod tests {
    use super::super::clis::named;
    use super::super::gather::PrOrigin;
    use super::super::rank::{Pane, Place};
    use super::*;
    use crate::forge::ItemRef;
    use crate::git::RepoLoc;

    fn origin(repo: bool, pr: bool) -> Origin {
        Origin {
            cwd: "/w/web/src".into(),
            repo: repo.then(|| RepoLoc {
                toplevel: "/w/web".into(),
                common_dir: "/w/web/.git".into(),
                branch: Some("main".into()),
                repo: None,
            }),
            pr: pr.then(|| PrOrigin {
                item: ItemRef {
                    repo: "me/web".parse().unwrap(),
                    number: 4,
                },
                head: "fix".into(),
            }),
            block: None,
        }
    }

    fn cand(block: &str, repo_match: RepoMatch) -> Candidate {
        Candidate {
            pane: Pane {
                session: "session:s".parse().unwrap(),
                session_label: "s".into(),
                block: block.parse().unwrap(),
                tab: 1,
            },
            cli: named("claude").unwrap(),
            state: None,
            updated: None,
            dir: None,
            repo_match,
            place: Place::SameTab,
        }
    }

    fn session() -> SessionId {
        "session:s".parse().unwrap()
    }

    #[test]
    fn keys_name_the_pr_or_the_session_and_repo() {
        assert_eq!(keys(&origin(true, true), &session()), ["pr:me/web#4"]);
        assert_eq!(
            keys(&origin(true, false), &session()),
            ["repo:session:s:/w/web/.git"]
        );
        assert_eq!(
            keys(&origin(false, false), &session()),
            ["dir:session:s:/w/web/src"]
        );
    }

    #[test]
    fn the_last_pane_wins_while_it_is_open_and_in_the_repo() {
        let dir = tempfile::tempdir().unwrap();
        let o = origin(true, false);
        let keys = keys(&o, &session());
        let open = [
            cand("block:a", RepoMatch::SameRepo),
            cand("block:b", RepoMatch::SameRepo),
        ];
        assert_eq!(target(dir.path(), &keys, &o, &open), None);

        record(dir.path(), &keys, &"block:b".parse().unwrap(), 1_000).unwrap();
        assert_eq!(
            target(dir.path(), &keys, &o, &open),
            Some("block:b".parse().unwrap())
        );

        let closed = [cand("block:a", RepoMatch::SameRepo)];
        assert_eq!(target(dir.path(), &keys, &o, &closed), None);
        let moved = [cand("block:b", RepoMatch::Unrelated)];
        assert_eq!(target(dir.path(), &keys, &o, &moved), None);
    }

    #[test]
    fn outside_a_repo_any_open_pane_continues() {
        let dir = tempfile::tempdir().unwrap();
        let o = origin(false, false);
        let keys = keys(&o, &session());
        record(dir.path(), &keys, &"block:a".parse().unwrap(), 1_000).unwrap();
        let open = [cand("block:a", RepoMatch::Unrelated)];
        assert_eq!(
            target(dir.path(), &keys, &o, &open),
            Some("block:a".parse().unwrap())
        );
    }

    #[test]
    fn a_pr_send_continues_only_that_prs_pane() {
        let dir = tempfile::tempdir().unwrap();
        let plain = origin(true, false);
        let pr = origin(true, true);
        record(
            dir.path(),
            &keys(&plain, &session()),
            &"block:a".parse().unwrap(),
            1_000,
        )
        .unwrap();
        let open = [
            cand("block:a", RepoMatch::SameRepo),
            cand("block:b", RepoMatch::SameRepo),
        ];
        assert_eq!(
            target(dir.path(), &keys(&pr, &session()), &pr, &open),
            None,
            "the plain origin's pane doesn't carry over to a PR"
        );
        record(
            dir.path(),
            &keys(&pr, &session()),
            &"block:b".parse().unwrap(),
            1_000,
        )
        .unwrap();
        assert_eq!(
            target(dir.path(), &keys(&pr, &session()), &pr, &open),
            Some("block:b".parse().unwrap())
        );
        assert_eq!(
            target(dir.path(), &keys(&plain, &session()), &plain, &open),
            Some("block:a".parse().unwrap())
        );
    }

    #[test]
    fn old_entries_are_dropped_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let o = origin(false, false);
        record(dir.path(), &["old".into()], &"block:a".parse().unwrap(), 0).unwrap();
        let later = KEEP_FOR_DAYS * 24 * 60 * 60 + 1;
        record(
            dir.path(),
            &keys(&o, &session()),
            &"block:b".parse().unwrap(),
            later,
        )
        .unwrap();
        assert!(!load(dir.path()).0.contains_key("old"));
    }
}

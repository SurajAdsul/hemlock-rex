//! The last listing of each scope and state, painted before the fresh one
//! arrives. A cache that's missing or unreadable is no cache.

use crate::forge::{ItemState, Listing, Scope};
use crate::paths::write_atomic;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// `<cache>/pulls/repo-<owner>--<name>-open.json`, `queue-closed.json`.
/// GitHub owners can't contain `--`, so the name is unambiguous.
fn path(cache: &Path, scope: &Scope, state: ItemState) -> PathBuf {
    let scope = match scope {
        Scope::Repo(repo) => format!("repo-{}--{}", repo.owner(), repo.name()),
        Scope::Queue => "queue".to_owned(),
    };
    let state = match state {
        ItemState::Open => "open",
        ItemState::Closed => "closed",
    };
    cache.join("pulls").join(format!("{scope}-{state}.json"))
}

pub fn load(cache: &Path, scope: &Scope, state: ItemState) -> Option<Listing> {
    let bytes = std::fs::read(path(cache, scope, state)).ok()?;
    let listing: Listing = serde_json::from_slice(&bytes).ok()?;
    (listing.scope == *scope && listing.state == state).then_some(listing)
}

/// Titles of private repos' PRs are in here, so only this user can read it.
pub fn store(cache: &Path, listing: &Listing) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let file = path(cache, &listing.scope, listing.state);
    let dir = file.parent().context("a cache file has a directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    write_atomic(&file, &serde_json::to_vec(listing)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pulls::section::tests::row;

    fn listing(scope: Scope, state: ItemState) -> Listing {
        Listing {
            scope,
            state,
            prs: vec![row(7)],
            issues: vec![],
            fetched: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        }
    }

    #[test]
    fn keeps_one_listing_per_scope_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let cli = Scope::Repo("cli/cli".parse().unwrap());
        assert_eq!(load(dir.path(), &cli, ItemState::Open), None);

        let open = listing(cli.clone(), ItemState::Open);
        store(dir.path(), &open).unwrap();
        let queue = listing(Scope::Queue, ItemState::Closed);
        store(dir.path(), &queue).unwrap();

        assert_eq!(load(dir.path(), &cli, ItemState::Open), Some(open));
        assert_eq!(
            load(dir.path(), &Scope::Queue, ItemState::Closed),
            Some(queue)
        );
        assert_eq!(load(dir.path(), &cli, ItemState::Closed), None);
        let other = Scope::Repo("cli/go-gh".parse().unwrap());
        assert_eq!(load(dir.path(), &other, ItemState::Open), None);
    }

    #[test]
    fn an_unreadable_cache_is_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), &Scope::Queue, ItemState::Open);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(load(dir.path(), &Scope::Queue, ItemState::Open), None);
    }

    #[test]
    fn repo_names_with_dashes_get_their_own_files() {
        let a = Scope::Repo("a-b/c".parse().unwrap());
        let b = Scope::Repo("a/b-c".parse().unwrap());
        assert_ne!(
            path(Path::new("/c"), &a, ItemState::Open),
            path(Path::new("/c"), &b, ItemState::Open)
        );
    }
}

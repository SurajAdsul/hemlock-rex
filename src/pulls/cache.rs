//! The last listing of each scope, state and kind, painted before the fresh
//! one arrives. A cache that's missing or unreadable is no cache. PRs and
//! issues have files of their own, so their fetches never write one file.

use crate::forge::{ItemState, Kind, Listing, Scope};
use crate::paths::write_atomic;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// `<cache>/pulls/repo-<owner>--<name>-open-prs.json`,
/// `queue-closed-issues.json`. GitHub owners can't contain `--`, so the
/// name is unambiguous.
fn path(cache: &Path, scope: &Scope, state: ItemState, kind: Kind) -> PathBuf {
    let scope = match scope {
        Scope::Repo(repo) => format!("repo-{}--{}", repo.owner(), repo.name()),
        Scope::Queue => "queue".to_owned(),
    };
    let state = match state {
        ItemState::Open => "open",
        ItemState::Closed => "closed",
    };
    let kind = match kind {
        Kind::Prs => "prs",
        Kind::Issues => "issues",
    };
    cache
        .join("pulls")
        .join(format!("{scope}-{state}-{kind}.json"))
}

pub fn load(cache: &Path, scope: &Scope, state: ItemState, kind: Kind) -> Option<Listing> {
    let bytes = std::fs::read(path(cache, scope, state, kind)).ok()?;
    let listing: Listing = serde_json::from_slice(&bytes).ok()?;
    (listing.scope == *scope && listing.state == state && listing.kind() == kind).then_some(listing)
}

/// Titles of private repos' PRs are in here, so only this user can read it.
pub fn store(cache: &Path, listing: &Listing) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let file = path(cache, &listing.scope, listing.state, listing.kind());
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
    use crate::forge::Rows;
    use crate::pulls::section::tests::row;

    fn listing(scope: Scope, state: ItemState, kind: Kind) -> Listing {
        Listing {
            scope,
            state,
            rows: match kind {
                Kind::Prs => Rows::Prs(vec![row(7)]),
                Kind::Issues => Rows::Issues(vec![]),
            },
            quick: false,
            fetched: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
            warning: None,
        }
    }

    #[test]
    fn keeps_one_listing_per_scope_state_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        let cli = Scope::Repo("cli/cli".parse().unwrap());
        assert_eq!(load(dir.path(), &cli, ItemState::Open, Kind::Prs), None);

        let open = listing(cli.clone(), ItemState::Open, Kind::Prs);
        store(dir.path(), &open).unwrap();
        let queue = listing(Scope::Queue, ItemState::Closed, Kind::Prs);
        store(dir.path(), &queue).unwrap();

        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Prs),
            Some(open.clone())
        );
        assert_eq!(
            load(dir.path(), &Scope::Queue, ItemState::Closed, Kind::Prs),
            Some(queue)
        );
        assert_eq!(load(dir.path(), &cli, ItemState::Closed, Kind::Prs), None);
        let other = Scope::Repo("cli/go-gh".parse().unwrap());
        assert_eq!(load(dir.path(), &other, ItemState::Open, Kind::Prs), None);

        assert_eq!(load(dir.path(), &cli, ItemState::Open, Kind::Issues), None);
        let issues = listing(cli.clone(), ItemState::Open, Kind::Issues);
        store(dir.path(), &issues).unwrap();
        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Issues),
            Some(issues)
        );
        assert_eq!(
            load(dir.path(), &cli, ItemState::Open, Kind::Prs),
            Some(open),
            "kept"
        );
    }

    #[test]
    fn an_unreadable_cache_is_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), &Scope::Queue, ItemState::Open, Kind::Prs);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(
            load(dir.path(), &Scope::Queue, ItemState::Open, Kind::Prs),
            None
        );
    }

    #[test]
    fn repo_names_with_dashes_get_their_own_files() {
        let a = Scope::Repo("a-b/c".parse().unwrap());
        let b = Scope::Repo("a/b-c".parse().unwrap());
        assert_ne!(
            path(Path::new("/c"), &a, ItemState::Open, Kind::Prs),
            path(Path::new("/c"), &b, ItemState::Open, Kind::Prs)
        );
    }
}

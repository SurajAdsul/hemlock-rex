//! Where a directory sits in git: its worktree, repo, branch and GitHub
//! repo. Reads git's own files through `git`; no network.

use crate::forge::RepoId;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoLoc {
    pub toplevel: PathBuf,
    /// Shared by every worktree of the repo.
    pub common_dir: PathBuf,
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
    /// `None` when no remote is on GitHub.
    pub repo: Option<RepoId>,
}

impl RepoLoc {
    /// `None` outside a git worktree.
    pub fn find(dir: &Path) -> Result<Option<RepoLoc>> {
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .context("running git")
        };
        let paths = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ])?;
        if !paths.status.success() {
            return Ok(None);
        }
        let paths = String::from_utf8_lossy(&paths.stdout);
        let mut lines = paths.lines();
        let (Some(toplevel), Some(common_dir)) = (lines.next(), lines.next()) else {
            bail!("git rev-parse printed {paths:?}");
        };
        let branch = git(&["symbolic-ref", "-q", "--short", "HEAD"])?;
        let remotes = git(&["config", "--get-regexp", r"^remote\."])?;
        Ok(Some(RepoLoc {
            toplevel: PathBuf::from(toplevel),
            common_dir: PathBuf::from(common_dir),
            branch: branch
                .status
                .success()
                .then(|| String::from_utf8_lossy(&branch.stdout).trim().to_owned()),
            repo: github_repo(&String::from_utf8_lossy(&remotes.stdout)),
        }))
    }
}

/// The GitHub repo PRs belong to, from `git config --get-regexp ^remote\.`
/// output: the remote `gh repo set-default` marked `gh-resolved = base`,
/// else `upstream`, else `origin`.
fn github_repo(config: &str) -> Option<RepoId> {
    let mut urls = Vec::new();
    let mut base = None;
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("remote.") else {
            continue;
        };
        if let Some(remote) = rest.strip_suffix(".url") {
            urls.push((remote, value.trim()));
        } else if let Some(remote) = rest.strip_suffix(".gh-resolved")
            && value.trim() == "base"
        {
            base = Some(remote);
        }
    }
    let url_of = |remote: &str| {
        urls.iter()
            .find(|(name, _)| *name == remote)
            .and_then(|(_, url)| parse_github_url(url))
    };
    base.and_then(url_of)
        .or_else(|| url_of("upstream"))
        .or_else(|| url_of("origin"))
}

/// `git@github.com:o/r.git`, `ssh://git@github.com/o/r`, and
/// `https://github.com/o/r.git` into `o/r`; other hosts into `None`.
pub fn parse_github_url(url: &str) -> Option<RepoId> {
    let path = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        let host = host.split(':').next()?;
        is_github(host).then_some(path)?
    } else {
        let (user_host, path) = url.split_once(':')?;
        let host = user_host.rsplit('@').next()?;
        is_github(host).then_some(path)?
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    path.parse().ok()
}

fn is_github(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "www.github.com" | "ssh.github.com"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(s: &str) -> Option<RepoId> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn parses_ssh_https_and_ssh_url_remotes() {
        for url in [
            "git@github.com:cli/cli.git",
            "git@github.com:cli/cli",
            "https://github.com/cli/cli.git",
            "https://github.com/cli/cli",
            "https://github.com/cli/cli/",
            "https://token@github.com/cli/cli.git",
            "ssh://git@github.com/cli/cli.git",
            "ssh://git@ssh.github.com:443/cli/cli.git",
            "git://github.com/cli/cli.git",
        ] {
            assert_eq!(parse_github_url(url), repo("cli/cli"), "{url}");
        }
    }

    #[test]
    fn other_hosts_and_local_paths_are_not_github() {
        for url in [
            "git@gitlab.com:cli/cli.git",
            "https://example.com/cli/cli",
            "/srv/git/cli.git",
            "../cli",
            "https://github.com/cli",
        ] {
            assert_eq!(parse_github_url(url), None, "{url}");
        }
    }

    #[test]
    fn gh_resolved_base_wins_then_upstream_then_origin() {
        let config = "remote.origin.url git@github.com:me/cli.git\n\
                      remote.origin.fetch +refs/heads/*:refs/remotes/origin/*\n\
                      remote.upstream.url https://github.com/cli/cli.git\n\
                      remote.mirror.url https://github.com/mirror/cli\n";
        assert_eq!(github_repo(config), repo("cli/cli"));

        let resolved = format!("{config}remote.mirror.gh-resolved base\n");
        assert_eq!(github_repo(&resolved), repo("mirror/cli"));

        let other = format!("{config}remote.mirror.gh-resolved other\n");
        assert_eq!(github_repo(&other), repo("cli/cli"));

        assert_eq!(
            github_repo("remote.origin.url git@github.com:me/cli.git\n"),
            repo("me/cli")
        );
        assert_eq!(
            github_repo(
                "remote.my.fork.url git@github.com:me/cli.git\nremote.my.fork.gh-resolved base\n"
            ),
            repo("me/cli")
        );
        assert_eq!(github_repo("remote.origin.url /srv/cli.git\n"), None);
        assert_eq!(github_repo(""), None);
    }

    #[test]
    fn finds_the_worktree_branch_and_repo_of_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "feature/x"]);
        git(&["remote", "add", "origin", "https://github.com/cli/cli"]);
        std::fs::create_dir(root.join("sub")).unwrap();

        let loc = RepoLoc::find(&root.join("sub")).unwrap().unwrap();
        assert_eq!(loc.toplevel, root);
        assert_eq!(loc.common_dir, root.join(".git"));
        assert_eq!(loc.branch.as_deref(), Some("feature/x"));
        assert_eq!(loc.repo, repo("cli/cli"));

        let outside = tempfile::tempdir().unwrap();
        assert_eq!(RepoLoc::find(outside.path()).unwrap(), None);
    }
}

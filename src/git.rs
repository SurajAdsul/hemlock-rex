//! Where a directory sits in git: its worktree, repo, branch and GitHub
//! repo. Reads git's own files through `git`; no network.

use crate::forge::RepoId;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

#[cfg(test)]
thread_local! {
    /// How many times this thread ran [`RepoLoc::find`], for tests that
    /// count the git it runs.
    pub static FINDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl RepoLoc {
    /// `None` outside a git worktree.
    pub fn find(dir: &Path) -> Result<Option<RepoLoc>> {
        #[cfg(test)]
        FINDS.with(|n| n.set(n.get() + 1));
        let git = || {
            let mut git = Command::new("git");
            git.arg("-C").arg(dir);
            git
        };
        RepoLoc::find_with(git, None)
    }

    /// [`RepoLoc::find`] with `git_in_dir` making the git command, and an
    /// ssh config file in place of the user's, so tests read neither the
    /// user's config nor a repo the test run inherited.
    fn find_with(
        git_in_dir: impl Fn() -> Command,
        ssh_config: Option<&Path>,
    ) -> Result<Option<RepoLoc>> {
        let git = |args: &[&str]| git_in_dir().args(args).output().context("running git");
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
        let remotes = git(&["config", "--get-regexp", r"^(remote|url)\."])?;
        Ok(Some(RepoLoc {
            toplevel: PathBuf::from(toplevel),
            common_dir: PathBuf::from(common_dir),
            branch: branch
                .status
                .success()
                .then(|| String::from_utf8_lossy(&branch.stdout).trim().to_owned()),
            repo: github_repo(&String::from_utf8_lossy(&remotes.stdout), |host| {
                ssh_hostname(host, ssh_config)
            }),
        }))
    }
}

/// The GitHub repo PRs belong to, from `git config --get-regexp
/// ^(remote|url)\.` output: the remote `gh repo set-default` marked
/// `gh-resolved = base`, else `upstream`, else `origin`. Each URL is
/// rewritten by `url.<base>.insteadOf` as git does, and an ssh host that
/// isn't GitHub's is looked up with `ssh_host`, for a `Host` alias.
fn github_repo(config: &str, ssh_host: impl Fn(&str) -> Option<String>) -> Option<RepoId> {
    let (base, url_of) = remotes(config, ssh_host);
    base.and_then(&url_of)
        .or_else(|| url_of("upstream"))
        .or_else(|| url_of("origin"))
}

/// The remote `gh repo set-default` marked as the base, if any, and the
/// GitHub repo of each remote by name, from `git config --get-regexp
/// ^(remote|url)\.` output (see [`github_repo`]). A remote given as a URL
/// instead of a name, as `branch.<name>.remote` may be (`gh pr checkout`
/// sets one for a fork with no remote), is read from the URL: a remote's
/// name can't hold a colon, and every GitHub URL does.
fn remotes(
    config: &str,
    ssh_host: impl Fn(&str) -> Option<String>,
) -> (Option<&str>, impl Fn(&str) -> Option<RepoId>) {
    let mut urls = Vec::new();
    let mut base = None;
    let mut instead_of = Vec::new();
    for line in config.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        if let Some(url) = key
            .strip_prefix("url.")
            .and_then(|k| k.strip_suffix(".insteadof"))
        {
            instead_of.push((value.trim(), url));
            continue;
        }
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
    let url_of = move |remote: &str| {
        let url = match urls.iter().find(|(name, _)| *name == remote) {
            Some((_, url)) => rewrite(url, &instead_of),
            None if remote.contains(':') => rewrite(remote, &instead_of),
            None => return None,
        };
        parse_github_url(&url).or_else(|| {
            let (host, path) = ssh_host_and_path(&url)?;
            let real = ssh_host(host).filter(|h| is_github(h))?;
            parse_github_url(&format!("{real}:{path}"))
        })
    };
    (base, url_of)
}

/// The branch on GitHub a local branch's commits go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    pub repo: RepoId,
    pub branch: String,
    /// It's that repo's default branch: the one a remote's `HEAD` for the
    /// repo names, or with none known, `main` or `master`.
    pub default: bool,
    /// It's this branch's own: git pushes it there, or it has the local
    /// branch's name. A branch started from another (`git checkout -b fix
    /// origin/feature-x`) only tracks that one, which git's default
    /// `simple` won't push it to, so its PR isn't this branch's.
    pub own: bool,
}

/// Where `branch` of the repo holding `dir` goes on GitHub: where git
/// pushes it, else the branch it tracks. git names the push remote
/// (`branch.<name>.pushRemote`, then `remote.pushDefault`, then
/// `branch.<name>.remote`) and, when it can, its branch there (`%(push)`,
/// a remote-tracking ref). It can't for a push remote other than the one
/// tracked (`%(push)` is empty there under the default `push.default`,
/// git 2.x, 2026-12-07), where `simple`, `current` and `matching` push to
/// the local name; nor for a remote given as a URL, which has no
/// remote-tracking refs: the URL names the repo, and the branch is the
/// one `branch.<name>.merge` names, as `gh pr checkout` sets a fork's
/// (whose upstream atoms are empty too). `None` when it goes nowhere on
/// GitHub. Reads git only.
pub fn pushed_to(dir: &Path, branch: &str) -> Result<Option<Pushed>> {
    let git = || {
        let mut git = Command::new("git");
        git.arg("-C").arg(dir);
        git
    };
    pushed_to_with(git, branch)
}

/// [`pushed_to`] with `git_in_dir` making the git command, so tests read
/// none of the user's config.
fn pushed_to_with(git_in_dir: impl Fn() -> Command, branch: &str) -> Result<Option<Pushed>> {
    let git = |args: &[&str]| -> Result<String> {
        let out = git_in_dir().args(args).output().context("running git")?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let refs = git(&[
        "for-each-ref",
        "--format=%(push:remotename)%00%(push)%00%(upstream:remotename)%00%(upstream:remoteref)",
        &format!("refs/heads/{branch}"),
    ])?;
    let config = git(&["config", "--get-regexp", r"^(remote|url|branch|push)\."])?;
    let heads = git(&[
        "for-each-ref",
        "--format=%(refname)%00%(symref)",
        "refs/remotes/*/HEAD",
    ])?;
    let (_, url_of) = remotes(&config, |host| ssh_hostname(host, None));
    let mut fields = refs.trim_end().split('\0');
    let mut field = || fields.next().unwrap_or_default();
    let (push_remote, push, up_remote, up_ref) = (field(), field(), field(), field());
    // Every value of a key, in the order git reads them.
    let values = |key: &str| {
        let key = key.to_owned();
        config.lines().filter_map(move |line| {
            let (k, v) = line.split_once(' ')?;
            (k == key).then(|| v.trim())
        })
    };
    // A single-value key set twice takes its last value, as git reads it.
    let setting = |key: &str| {
        config.lines().rev().find_map(|line| {
            let (k, v) = line.split_once(' ')?;
            (k == key).then(|| v.trim())
        })
    };
    let of_branch = |name: &str| setting(&format!("branch.{branch}.{name}"));
    // The branch's upstream: the first branch it merges, as git takes it.
    let merged = || values(&format!("branch.{branch}.merge")).next();
    // Where commits sent to `remote` land: git sends them to every
    // pushurl it has, so the first on GitHub; else its url.
    let sent_to = |remote: &str| {
        let mut pushurls = values(&format!("remote.{remote}.pushurl")).peekable();
        if pushurls.peek().is_none() {
            url_of(remote)
        } else {
            pushurls.find_map(&url_of)
        }
    };
    let pushed = push
        .strip_prefix(&format!("refs/remotes/{push_remote}/"))
        .filter(|_| !push_remote.is_empty())
        .and_then(|name| Some((sent_to(push_remote)?, name.to_owned(), true)))
        .or_else(|| {
            if push_remote.is_empty() {
                return None;
            }
            let name = if of_branch("remote") != Some(push_remote) {
                let refuses = ["nothing", "upstream", "tracking"];
                if setting("push.default").is_some_and(|how| refuses.contains(&how)) {
                    return None;
                }
                branch
            } else if push_remote.contains(':') {
                merged()?.strip_prefix("refs/heads/")?
            } else {
                return None;
            };
            Some((sent_to(push_remote)?, name.to_owned(), true))
        })
        .or_else(|| {
            // A single-branch or shallow clone fetches no other branch, so
            // git names no upstream: the branch's settings still do.
            let (remote, merge) = if up_remote.is_empty() {
                (of_branch("remote")?, merged()?)
            } else {
                (up_remote, up_ref)
            };
            let name = merge.strip_prefix("refs/heads/")?;
            Some((sent_to(remote)?, name.to_owned(), name == branch))
        });
    let Some((repo, name, own)) = pushed else {
        return Ok(None);
    };
    let named_default = heads.lines().find_map(|line| {
        let (head, target) = line.split_once('\0')?;
        let remote = head.strip_prefix("refs/remotes/")?.strip_suffix("/HEAD")?;
        if url_of(remote).as_ref() != Some(&repo) {
            return None;
        }
        target.strip_prefix(&format!("refs/remotes/{remote}/"))
    });
    let default = match named_default {
        Some(default) => default == name,
        None => name == "main" || name == "master",
    };
    Ok(Some(Pushed {
        repo,
        branch: name,
        default,
        own,
    }))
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

/// `url` with the longest matching `insteadOf` prefix replaced by its
/// base, as git rewrites it. `rules` are (prefix, base) pairs.
fn rewrite(url: &str, rules: &[(&str, &str)]) -> String {
    rules
        .iter()
        .filter(|(prefix, _)| url.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map_or_else(
            || url.to_owned(),
            |(prefix, base)| format!("{base}{}", &url[prefix.len()..]),
        )
}

/// The host and path of an ssh URL, `[user@]host:path` or
/// `ssh://[user@]host[:port]/path`, when the host is a plain name ssh can
/// look up (never an option).
fn ssh_host_and_path(url: &str) -> Option<(&str, &str)> {
    let (authority, path) = match url.split_once("://") {
        Some(("ssh" | "git+ssh" | "ssh+git", rest)) => rest.split_once('/')?,
        Some(_) => return None,
        // git reads `x:y` as scp-like only when no slash comes before the colon.
        None => url.split_once(':').filter(|(h, _)| !h.contains('/'))?,
    };
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    let plain = !host.starts_with('-')
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    plain.then_some((host, path))
}

/// The host ssh connects to for `host`, from `ssh -G`, which reads the ssh
/// config without connecting. `None` if ssh fails or takes over 500 ms.
fn ssh_hostname(host: &str, config: Option<&Path>) -> Option<String> {
    let mut ssh = Command::new("ssh");
    if let Some(config) = config {
        ssh.arg("-F").arg(config);
    }
    let mut child = ssh
        .args(["-G", host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(500);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let name = text.lines().find_map(|l| l.strip_prefix("hostname "))?;
    Some(name.trim().to_owned())
}

/// git in `dir` for a test, without the user's config or a repo that
/// whatever ran the tests exported: under a hook or `git rebase --exec`,
/// GIT_DIR names the real repo, and `init`, `config` and `commit` would
/// write to it.
#[cfg(test)]
pub fn test_git(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        git.env_remove(var);
    }
    git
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
    use std::ffi::OsStr;

    fn repo(s: &str) -> Option<RepoId> {
        Some(s.parse().unwrap())
    }

    /// An ssh lookup that mustn't happen: the URL is GitHub's already, or
    /// not an ssh URL.
    fn no_ssh(host: &str) -> Option<String> {
        panic!("looked up {host} with ssh")
    }

    /// An ssh config with `gh-work` for GitHub and `lab` for GitLab.
    fn aliases(host: &str) -> Option<String> {
        match host {
            "gh-work" => Some("github.com".into()),
            "lab" => Some("gitlab.com".into()),
            other => Some(other.into()),
        }
    }

    #[test]
    fn insteadof_rewrites_apply_longest_prefix_first() {
        let config = "url.git@github.com:.insteadof gh:\n\
                      url.https://git.example.com/.insteadof gh:mirror/\n\
                      remote.origin.url gh:cli/cli.git\n";
        assert_eq!(github_repo(config, no_ssh), repo("cli/cli"));
        let mirrored = config.replace("gh:cli/cli", "gh:mirror/cli");
        assert_eq!(github_repo(&mirrored, no_ssh), None);
        let away = "url.https://git.example.com/.insteadof https://github.com/\n\
                    remote.origin.url https://github.com/cli/cli\n";
        assert_eq!(github_repo(away, no_ssh), None);
    }

    #[test]
    fn an_ssh_host_alias_for_github_counts_as_github() {
        for url in [
            "git@gh-work:cli/cli.git",
            "gh-work:cli/cli",
            "ssh://git@gh-work/cli/cli.git",
            "ssh://gh-work:22/cli/cli",
        ] {
            let config = format!("remote.origin.url {url}\n");
            assert_eq!(github_repo(&config, aliases), repo("cli/cli"), "{url}");
        }
        assert_eq!(
            github_repo("remote.origin.url git@lab:cli/cli.git\n", aliases),
            None
        );
        let rewritten = "url.git@gh-work:.insteadof work:\nremote.origin.url work:cli/cli\n";
        assert_eq!(github_repo(rewritten, aliases), repo("cli/cli"));
    }

    #[test]
    fn only_a_plain_ssh_host_is_looked_up() {
        for url in [
            "https://example.com/cli/cli",
            "./dir:with/colon",
            "-oProxyCommand=touch /tmp/x:cli/cli",
            "ssh://-oProxyCommand=x/cli/cli",
            "/srv/git/cli.git",
        ] {
            assert_eq!(ssh_host_and_path(url), None, "{url}");
        }
        assert_eq!(
            ssh_host_and_path("git@gh-work:cli/cli.git"),
            Some(("gh-work", "cli/cli.git"))
        );
    }

    /// The real ssh, with a config file of its own in place of the user's.
    #[test]
    fn ssh_g_reads_a_host_alias_from_the_ssh_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("ssh_config");
        std::fs::write(&config, "Host gh-work\n  HostName github.com\n  User git\n").unwrap();
        assert_eq!(
            ssh_hostname("gh-work", Some(&config)).as_deref(),
            Some("github.com")
        );
        assert_eq!(
            ssh_hostname("gitlab.com", Some(&config)).as_deref(),
            Some("gitlab.com")
        );
    }

    /// The whole lookup, with an insteadOf rule in a global git config and
    /// an ssh alias, neither of them the user's.
    #[test]
    fn finds_a_github_repo_behind_insteadof_and_an_ssh_alias() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(&gitconfig, "[url \"git@gh-work:\"]\n\tinsteadOf = work:\n").unwrap();
        let ssh_config = root.join("ssh_config");
        std::fs::write(&ssh_config, "Host gh-work\n  HostName github.com\n").unwrap();
        let repo_dir = root.join("repo");
        std::fs::create_dir(&repo_dir).unwrap();
        let env: [(&str, &OsStr); 2] = [
            ("GIT_CONFIG_GLOBAL", gitconfig.as_os_str()),
            ("GIT_CONFIG_NOSYSTEM", OsStr::new("1")),
        ];
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "work:cli/cli.git"],
        ] {
            let out = test_git(&repo_dir).args(args).envs(env).output().unwrap();
            assert!(out.status.success(), "{args:?}");
        }
        let git = || {
            let mut git = test_git(&repo_dir);
            git.envs(env);
            git
        };
        let loc = RepoLoc::find_with(git, Some(&ssh_config)).unwrap().unwrap();
        assert_eq!(loc.repo, repo("cli/cli"));
    }

    /// A repo of its own, without the user's git config, with remotes
    /// `origin` (o/r) and `upstream` (up/r) and one commit on `main`.
    fn pushing_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
            &["remote", "add", "origin", "https://github.com/o/r.git"],
            &["remote", "add", "upstream", "https://github.com/up/r.git"],
        ] {
            let out = test_git(dir.path()).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        }
        dir
    }

    /// Makes branch `name` in `dir` with these `branch.<name>.*` settings,
    /// and says where it goes: repo, branch, whether that's the default
    /// branch, and whether it's the branch's own.
    fn goes(dir: &Path, name: &str, settings: &[(&str, &str)]) -> Option<Goes> {
        let out = test_git(dir).args(["branch", name]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        for (key, value) in settings {
            let key = format!("branch.{name}.{key}");
            let out = test_git(dir)
                .args(["config", &key, value])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        pushed_to_with(|| test_git(dir), name)
            .unwrap()
            .map(|p| (p.repo.to_string(), p.branch, p.default, p.own))
    }

    type Goes = (String, String, bool, bool);

    /// Goes to `branch` of `repo`, its own.
    fn at(repo: &str, branch: &str, default: bool) -> Option<Goes> {
        Some((repo.to_owned(), branch.to_owned(), default, true))
    }

    /// Only tracks `branch` of `repo`, a branch of another name.
    fn tracked(repo: &str, branch: &str, default: bool) -> Option<Goes> {
        Some((repo.to_owned(), branch.to_owned(), default, false))
    }

    #[test]
    fn a_branch_goes_where_git_pushes_it_then_where_it_tracks() {
        let dir = pushing_repo();
        let dir = dir.path();
        let tracking = |remote, branch| [("remote", remote), ("merge", branch)];
        assert_eq!(
            goes(dir, "feature", &tracking("origin", "refs/heads/feature")),
            at("o/r", "feature", false)
        );
        assert_eq!(
            goes(
                dir,
                "pr-fork",
                &tracking("https://github.com/fork/r.git", "refs/heads/topic")
            ),
            at("fork/r", "topic", false),
            "a fork's URL, as gh pr checkout sets it, and the branch it names there"
        );
        let mut triangular = tracking("upstream", "refs/heads/main").to_vec();
        triangular.push(("pushRemote", "origin"));
        assert_eq!(
            goes(dir, "tri", &triangular),
            at("o/r", "tri", false),
            "pushed to origin, though it tracks upstream's main"
        );
        let mut to_a_url = tracking("upstream", "refs/heads/main").to_vec();
        to_a_url.push(("pushRemote", "git@github.com:fork/r.git"));
        assert_eq!(
            goes(dir, "tri-url", &to_a_url),
            at("fork/r", "tri-url", false)
        );
        assert_eq!(
            goes(dir, "from-main", &tracking("origin", "refs/heads/main")),
            tracked("o/r", "main", true),
            "started from origin/main and not pushed: it tracks the default branch"
        );
        assert_eq!(
            goes(dir, "fix", &tracking("origin", "refs/heads/feature-x")),
            tracked("o/r", "feature-x", false),
            "started from a colleague's branch, which git's simple won't send fix to"
        );
        assert_eq!(goes(dir, "loose", &[]), None);
    }

    #[test]
    fn a_triangular_branch_that_git_wont_send_anywhere_only_tracks() {
        let dir = pushing_repo();
        let dir = dir.path();
        // This temp repo's own config, as a user who set it would have.
        let out = test_git(dir)
            .args(["config", "push.default", "upstream"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let settings = [
            ("remote", "upstream"),
            ("merge", "refs/heads/feature-y"),
            ("pushRemote", "origin"),
        ];
        assert_eq!(
            goes(dir, "tri", &settings),
            tracked("up/r", "feature-y", false)
        );
    }

    #[test]
    fn a_setting_given_twice_takes_its_last_value() {
        let dir = pushing_repo();
        let dir = dir.path();
        // This temp repo's own config: current, then nothing, which wins,
        // so git sends the branch nowhere and it only tracks.
        for how in ["current", "nothing"] {
            let add = ["config", "--add", "push.default", how];
            let out = test_git(dir).args(add).output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let settings = [
            ("remote", "upstream"),
            ("merge", "refs/heads/main"),
            ("pushRemote", "origin"),
        ];
        assert_eq!(goes(dir, "tri", &settings), tracked("up/r", "main", true));
    }

    #[test]
    fn a_single_branch_clones_branch_goes_where_its_settings_say() {
        let dir = pushing_repo();
        let dir = dir.path();
        // As `git clone --single-branch` (or --depth) leaves origin.
        let only_main = [
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/main",
        ];
        let out = test_git(dir).args(only_main).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let settings = [("remote", "origin"), ("merge", "refs/heads/sb")];
        assert_eq!(goes(dir, "sb", &settings), at("o/r", "sb", false));
    }

    #[test]
    fn a_remotes_pushurl_is_where_its_branches_go() {
        let dir = pushing_repo();
        let dir = dir.path();
        let pushurl = ["remote.upstream.pushurl", "https://github.com/fork/r.git"];
        let out = test_git(dir).arg("config").args(pushurl).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let settings = [("remote", "upstream"), ("merge", "refs/heads/pu")];
        assert_eq!(goes(dir, "pu", &settings), at("fork/r", "pu", false));
    }

    #[test]
    fn a_branch_merging_two_takes_the_first_as_its_upstream() {
        let dir = pushing_repo();
        let dir = dir.path();
        let out = test_git(dir).args(["branch", "pr-fork"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        for args in [
            &[
                "config",
                "branch.pr-fork.remote",
                "https://github.com/fork/r.git",
            ][..],
            &[
                "config",
                "--add",
                "branch.pr-fork.merge",
                "refs/heads/topic",
            ],
            &[
                "config",
                "--add",
                "branch.pr-fork.merge",
                "refs/heads/other",
            ],
        ] {
            let out = test_git(dir).args(args).output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let pushed = pushed_to_with(|| test_git(dir), "pr-fork")
            .unwrap()
            .unwrap();
        assert_eq!(pushed.branch, "topic");
    }

    #[test]
    fn of_several_pushurls_the_first_on_github_is_where_branches_go() {
        let dir = pushing_repo();
        let dir = dir.path();
        for url in ["https://github.com/o/r.git", "https://gitlab.com/o/r.git"] {
            let add = ["config", "--add", "remote.upstream.pushurl", url];
            let out = test_git(dir).args(add).output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        let settings = [("remote", "upstream"), ("merge", "refs/heads/pu")];
        assert_eq!(
            goes(dir, "pu", &settings),
            at("o/r", "pu", false),
            "git sends to both; the GitHub one holds the PR"
        );
    }

    #[test]
    fn a_remotes_head_names_its_default_branch() {
        let dir = pushing_repo();
        let dir = dir.path();
        // As a clone leaves them: origin's branches, and its HEAD on trunk.
        for args in [
            &["update-ref", "refs/remotes/origin/trunk", "HEAD"][..],
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        ] {
            assert!(test_git(dir).args(args).output().unwrap().status.success());
        }
        let tracking = |branch| [("remote", "origin"), ("merge", branch)];
        assert_eq!(
            goes(dir, "on-trunk", &tracking("refs/heads/trunk")),
            tracked("o/r", "trunk", true)
        );
        assert_eq!(
            goes(dir, "on-main", &tracking("refs/heads/main")),
            tracked("o/r", "main", false),
            "origin's HEAD says main isn't its default"
        );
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
        assert_eq!(github_repo(config, no_ssh), repo("cli/cli"));

        let resolved = format!("{config}remote.mirror.gh-resolved base\n");
        assert_eq!(github_repo(&resolved, no_ssh), repo("mirror/cli"));

        let other = format!("{config}remote.mirror.gh-resolved other\n");
        assert_eq!(github_repo(&other, no_ssh), repo("cli/cli"));

        assert_eq!(
            github_repo("remote.origin.url git@github.com:me/cli.git\n", no_ssh),
            repo("me/cli")
        );
        assert_eq!(
            github_repo(
                "remote.my.fork.url git@github.com:me/cli.git\nremote.my.fork.gh-resolved base\n",
                no_ssh
            ),
            repo("me/cli")
        );
        assert_eq!(
            github_repo("remote.origin.url /srv/cli.git\n", no_ssh),
            None
        );
        assert_eq!(github_repo("", no_ssh), None);
    }

    #[test]
    fn finds_the_worktree_branch_and_repo_of_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let out = test_git(&root).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "feature/x"]);
        git(&["remote", "add", "origin", "https://github.com/cli/cli"]);
        std::fs::create_dir(root.join("sub")).unwrap();

        let loc = RepoLoc::find_with(|| test_git(&root.join("sub")), None)
            .unwrap()
            .unwrap();
        assert_eq!(loc.toplevel, root);
        assert_eq!(loc.common_dir, root.join(".git"));
        assert_eq!(loc.branch.as_deref(), Some("feature/x"));
        assert_eq!(loc.repo, repo("cli/cli"));

        let outside = tempfile::tempdir().unwrap();
        assert_eq!(
            RepoLoc::find_with(|| test_git(outside.path()), None).unwrap(),
            None
        );
    }
}

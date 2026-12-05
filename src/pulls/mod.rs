//! The pull requests feature: `hl pr`, PRs and issues for this repo or
//! your queue.

pub mod cache;
pub mod list;
pub mod section;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "phase 5 puts these actions on PR rows")
)]
pub mod send;

use crate::config::Config;
use crate::features::{ActionSpec, Feature, MenuEntry};
use crate::forge::github::GitHub;
use crate::forge::{ForgeError, ItemRef, RepoId};
use crate::git::{RepoLoc, parse_github_url};
use crate::paths::Dirs;
use crate::rex::doctor::{Check, Facts, Outcome};
use crate::view::app::{self, Effect, Env};
use anyhow::{Context, Result, bail};
use clap::Args;
use std::str::FromStr;
use std::sync::Arc;

pub const FEATURE: Feature = Feature {
    id: "pulls",
    title: "Pull requests",
    lua: include_str!("../../lua/pulls.lua"),
    actions: &[ActionSpec {
        name: "open",
        default_key: Some("shift+cmd+g"),
    }],
    checks: &[Check {
        name: "gh",
        run: check_gh,
    }],
    menu: Some(MenuEntry {
        title: "Pull requests",
        subtitle: "PRs and issues for this repo or your queue",
        args: &["pr"],
    }),
};

/// `gh` is installed and logged in. Only warns: everything but `hl pr`
/// works without it.
fn check_gh(facts: &Facts) -> Outcome {
    let disable = "or turn the feature off: [features.pulls] enabled = false";
    let Some(status) = &facts.gh else {
        return Outcome::Skip("the pulls feature is off".to_owned());
    };
    match status.clone() {
        Ok(()) => Outcome::Pass("gh is installed and logged in".to_owned()),
        Err(ForgeError::Missing { install, .. }) => Outcome::Warn {
            found: "gh isn't installed, so hl pr can't list PRs".to_owned(),
            fix: format!("{install}  ({disable})"),
        },
        Err(ForgeError::NotLoggedIn { login, .. }) => Outcome::Warn {
            found: "gh isn't logged in to GitHub, so hl pr can't list PRs".to_owned(),
            fix: login.to_owned(),
        },
        Err(err) => Outcome::Warn {
            found: format!("couldn't check gh's login: {err}"),
            fix: "gh auth status".to_owned(),
        },
    }
}

#[derive(Args)]
pub struct PrArgs {
    /// A PR or issue to open: a number in this repo, owner/repo#number, or
    /// a GitHub link. Without one, the list opens.
    target: Option<Target>,
}

/// What `hl pr` was pointed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// In the repo of the current directory.
    Number(u64),
    Item(ItemRef),
}

impl FromStr for Target {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Target> {
        let s = s.trim();
        let number = |n: &str| n.parse::<u64>().ok().filter(|&n| n > 0);
        if let Some(n) = number(s.strip_prefix('#').unwrap_or(s)) {
            return Ok(Target::Number(n));
        }
        if s.contains("github.com/") {
            return item_from_url(s).map(Target::Item);
        }
        if let Some((repo, n)) = s.split_once('#')
            && let (Ok(repo), Some(number)) = (repo.parse::<RepoId>(), number(n))
        {
            return Ok(Target::Item(ItemRef { repo, number }));
        }
        bail!("expected a number, owner/repo#number, or a GitHub link to a PR or issue, got {s:?}")
    }
}

/// `https://github.com/o/r/pull/12/files` into `o/r#12`.
fn item_from_url(url: &str) -> Result<ItemRef> {
    let bad = || anyhow::anyhow!("{url:?} isn't a link to a GitHub PR or issue");
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let after = path.split_once("github.com/").ok_or_else(bad)?.1;
    let parts: Vec<&str> = after.split('/').collect();
    let [owner, name, kind, n, ..] = parts.as_slice() else {
        return Err(bad());
    };
    if !matches!(*kind, "pull" | "pulls" | "issues") {
        return Err(bad());
    }
    let repo = parse_github_url(&format!("https://github.com/{owner}/{name}")).ok_or_else(bad)?;
    let number = n.parse().map_err(|_| bad())?;
    Ok(ItemRef { repo, number })
}

impl Target {
    /// GitHub sends `/issues/<n>` on to `/pull/<n>` for a PR, so one link
    /// form serves both.
    fn url(&self, here: Option<&RepoId>) -> Result<String> {
        let item = match self {
            Target::Item(item) => item.clone(),
            Target::Number(number) => ItemRef {
                repo: here
                    .context("this folder isn't in a GitHub repo; name one: owner/repo#number")?
                    .clone(),
                number: *number,
            },
        };
        Ok(format!(
            "https://github.com/{}/issues/{}",
            item.repo, item.number
        ))
    }
}

fn repo_here() -> Option<RepoId> {
    let cwd = std::env::current_dir().ok()?;
    RepoLoc::find(&cwd).ok().flatten()?.repo
}

/// The effects that show `args` in a viewer: the list, or a PR opened on
/// GitHub. A running viewer's control socket uses this too.
pub fn open(args: PrArgs) -> Result<Vec<Effect>> {
    let here = repo_here();
    match args.target {
        Some(target) => Ok(vec![Effect::OpenBrowser(target.url(here.as_ref())?)]),
        None => {
            let config = Config::load(&Dirs::from_env()?.config_file)?;
            let (list, mut effects) = list::List::new(here, &config.pulls);
            effects.insert(0, Effect::Replace(Box::new(list)));
            Ok(effects)
        }
    }
}

/// `hl pr`: the list in this terminal, or a PR or issue opened on GitHub.
pub fn run(args: PrArgs, open_in_viewer: fn(&[String]) -> Result<Vec<Effect>>) -> Result<()> {
    if let Some(target) = &args.target {
        let url = target.url(repo_here().as_ref())?;
        crate::view::app::open_browser(&url)?;
        println!("Opened {url}");
        return Ok(());
    }
    let mut effects = open(args)?;
    let Effect::Replace(screen) = effects.remove(0) else {
        unreachable!("the list opens with a Replace");
    };
    let env = Env {
        forge: Arc::new(GitHub::new()),
        dirs: Dirs::from_env()?,
        open: open_in_viewer,
        block: std::env::var("REX_BLOCK").ok().and_then(|b| b.parse().ok()),
    };
    app::run(screen, effects, env)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(s: &str) -> Target {
        let (repo, n) = s.split_once('#').unwrap();
        Target::Item(ItemRef {
            repo: repo.parse().unwrap(),
            number: n.parse().unwrap(),
        })
    }

    #[test]
    fn parses_a_number_a_reference_and_links() {
        let cases = [
            ("42", Target::Number(42)),
            ("#42", Target::Number(42)),
            ("cli/cli#15248", item("cli/cli#15248")),
            (
                "https://github.com/cli/cli/pull/15248",
                item("cli/cli#15248"),
            ),
            (
                "https://github.com/cli/cli/pull/15248/files#diff-1",
                item("cli/cli#15248"),
            ),
            ("https://github.com/cli/cli/issues/9?x=1", item("cli/cli#9")),
            ("github.com/cli/cli/pull/7", item("cli/cli#7")),
        ];
        for (arg, want) in cases {
            assert_eq!(arg.parse::<Target>().unwrap(), want, "{arg}");
        }
        for bad in [
            "0",
            "cli/cli",
            "cli#4",
            "https://github.com/cli/cli",
            "https://github.com/cli/cli/tree/7",
            "x",
        ] {
            assert!(bad.parse::<Target>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_bare_number_needs_a_repo() {
        let cli: RepoId = "cli/cli".parse().unwrap();
        assert_eq!(
            Target::Number(5).url(Some(&cli)).unwrap(),
            "https://github.com/cli/cli/issues/5"
        );
        assert!(Target::Number(5).url(None).is_err());
        assert_eq!(
            item("a/b#3").url(Some(&cli)).unwrap(),
            "https://github.com/a/b/issues/3"
        );
    }
}

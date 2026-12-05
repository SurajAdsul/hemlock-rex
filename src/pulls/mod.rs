//! The pull requests feature: `hl pr`, PRs and issues for this repo or
//! your queue.

pub mod cache;
pub mod detail;
pub mod list;
pub mod section;
pub mod send;
pub mod sendmenu;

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
    checks: &[
        Check {
            name: "gh",
            run: check_gh,
        },
        Check {
            name: "pulls-hide",
            run: check_hide,
        },
    ],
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

fn check_hide(facts: &Facts) -> Outcome {
    hide_outcome(&facts.dirs)
}

/// Every id `[pulls] hide` names is a send action, so a typo doesn't
/// silently hide nothing. Reads the prompt library without seeding it.
pub fn hide_outcome(dirs: &Dirs) -> Outcome {
    let Ok(config) = Config::load(&dirs.config_file) else {
        return Outcome::Skip("needs a config.toml that parses (see plan)".to_owned());
    };
    let prompts = crate::prompts::store::read_all(&dirs.prompts)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, prompt)| prompt.ok())
        .collect();
    let library = crate::prompts::store::Library {
        prompts,
        usage: Default::default(),
    };
    let hide = &config.pulls.hide;
    let unknown = send::unknown_hidden(&library, &config.pulls);
    if unknown.is_empty() {
        return Outcome::Pass(if hide.is_empty() {
            "[pulls] hide is empty".to_owned()
        } else {
            format!("[pulls] hide leaves out {}", hide.join(", "))
        });
    }
    let known: Vec<String> = send::actions(&library, &Default::default())
        .into_iter()
        .map(|a| a.id)
        .collect();
    Outcome::Warn {
        found: format!(
            "[pulls] hide names {}, which no send action has, so it hides nothing; the actions are {}",
            unknown.join(", "),
            known.join(", ")
        ),
        fix: format!(
            "${{EDITOR:-vi}} {}",
            crate::rex::doctor::shell_quote(&dirs.config_file.to_string_lossy())
        ),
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
    pub(crate) fn item(self, here: Option<&RepoId>) -> Result<ItemRef> {
        match self {
            Target::Item(item) => Ok(item),
            Target::Number(number) => Ok(ItemRef {
                repo: here
                    .context("this folder isn't in a GitHub repo; name one: owner/repo#number")?
                    .clone(),
                number,
            }),
        }
    }
}

pub(crate) fn repo_here() -> Option<RepoId> {
    let cwd = std::env::current_dir().ok()?;
    RepoLoc::find(&cwd).ok().flatten()?.repo
}

/// The effects that show `args` in a viewer: the list, or one PR or issue.
/// A running viewer's control socket uses this too.
pub fn open(args: PrArgs) -> Result<Vec<Effect>> {
    let here = repo_here();
    let (screen, mut effects): (Box<dyn app::Screen>, _) = match args.target {
        Some(target) => {
            let item = target.item(here.as_ref())?;
            let (detail, effects) = detail::Detail::new(item, None, here, true);
            (Box::new(detail), effects)
        }
        None => {
            let config = Config::load(&Dirs::from_env()?.config_file)?;
            let (list, effects) = list::List::new(here, &config.pulls);
            (Box::new(list), effects)
        }
    };
    effects.insert(0, Effect::Replace(screen));
    Ok(effects)
}

/// `hl pr`: the list in this terminal, or one PR or issue.
pub fn run(args: PrArgs, open_in_viewer: fn(&[String]) -> Result<Vec<Effect>>) -> Result<()> {
    crate::diff::theme::detect();
    let mut effects = open(args)?;
    let Effect::Replace(screen) = effects.remove(0) else {
        unreachable!("open starts with a Replace");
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

    #[test]
    fn an_unknown_hide_id_warns_and_a_known_one_passes() {
        let home = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(home.path());
        assert!(matches!(hide_outcome(&dirs), Outcome::Pass(s) if s == "[pulls] hide is empty"));
        std::fs::create_dir_all(dirs.config_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&dirs.prompts).unwrap();
        std::fs::write(
            dirs.prompts.join("pr-explain.md"),
            "---\ntags: [pr]\n---\nExplain {{pr.title}}.",
        )
        .unwrap();
        std::fs::write(
            &dirs.config_file,
            "[pulls]\nhide = [\"fix-failing-check\", \"pr-explain\"]\n",
        )
        .unwrap();
        assert!(matches!(
            hide_outcome(&dirs),
            Outcome::Pass(s) if s == "[pulls] hide leaves out fix-failing-check, pr-explain"
        ));
        std::fs::write(
            &dirs.config_file,
            "[pulls]\nhide = [\"fix-failing-checks\", \"pr-explain\"]\n",
        )
        .unwrap();
        let Outcome::Warn { found, .. } = hide_outcome(&dirs) else {
            panic!("a warning");
        };
        assert_eq!(
            found,
            "[pulls] hide names fix-failing-checks, which no send action has, so it hides \
             nothing; the actions are address-review-comments, fix-failing-check, pr-explain"
        );
    }

    #[test]
    fn the_hide_check_reads_the_library_without_seeding_it() {
        let home = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(home.path());
        hide_outcome(&dirs);
        assert!(!dirs.prompts.exists());
    }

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
        let want = ItemRef {
            repo: cli.clone(),
            number: 5,
        };
        assert_eq!(Target::Number(5).item(Some(&cli)).unwrap(), want);
        assert!(Target::Number(5).item(None).is_err());
        assert_eq!(item("a/b#3").item(Some(&cli)).unwrap().to_string(), "a/b#3");
    }
}

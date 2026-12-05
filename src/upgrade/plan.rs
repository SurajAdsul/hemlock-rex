//! What `hemlock upgrade` should do, decided from versions and the install
//! method alone. Nothing here reads files or runs commands.

use crate::rex::doctor::shell_quote;
use anyhow::{Context, Result};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

pub const FORMULA: &str = "SurajAdsul/tap/hemlock";
pub const CRATE: &str = "hemlock-rex";
pub const INSTALLER_URL: &str =
    "https://github.com/SurajAdsul/hemlock-rex/releases/latest/download/hemlock-rex-installer.sh";

/// A release version, `MAJOR.MINOR.PATCH`. HemLock doesn't publish
/// pre-releases, so a tag with a suffix is refused rather than guessed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Version> {
        let parse = || -> Option<Version> {
            let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
            let mut next = || parts.next()?.parse().ok();
            let version = Version {
                major: next()?,
                minor: next()?,
                patch: next()?,
            };
            parts.next().is_none().then_some(version)
        };
        parse().with_context(|| format!("{s:?} isn't a MAJOR.MINOR.PATCH version"))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// How the running binary was installed, which decides how to upgrade it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Homebrew,
    Cargo,
    /// HemLock's shell installer, which put the binary in `<prefix>/bin`.
    Shell {
        prefix: PathBuf,
    },
    Unknown,
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Method::Homebrew => write!(f, "Homebrew"),
            Method::Cargo => write!(f, "cargo install"),
            Method::Shell { .. } => write!(f, "the shell installer"),
            Method::Unknown => write!(f, "an unknown method"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpgradePlan {
    /// The latest release is this version or older.
    UpToDate,
    /// Run `command` with `sh -c`; then, when the plugin is in Rex, run the
    /// new binary's `rex install` so the plugin files match it.
    Run {
        command: String,
        then_reinstall: bool,
    },
    /// HemLock can't tell how it was installed: the user picks a command.
    Manual { instructions: Vec<String> },
}

/// `in_rex`: Rex's init.lua has HemLock's managed block.
pub fn plan(current: Version, latest: Version, method: &Method, in_rex: bool) -> UpgradePlan {
    if latest <= current {
        return UpgradePlan::UpToDate;
    }
    let command = match method {
        Method::Homebrew => brew_command(),
        Method::Cargo => cargo_command(),
        Method::Shell { prefix } => format!(
            "{} | HEMLOCK_REX_INSTALL_DIR={} HEMLOCK_REX_NO_MODIFY_PATH=1 sh",
            fetch_installer(),
            shell_quote(&prefix.to_string_lossy())
        ),
        Method::Unknown => {
            return UpgradePlan::Manual {
                instructions: vec![
                    brew_command(),
                    cargo_command(),
                    format!("{} | sh", fetch_installer()),
                ],
            };
        }
    };
    UpgradePlan::Run {
        command,
        then_reinstall: in_rex,
    }
}

fn brew_command() -> String {
    format!("brew upgrade {FORMULA}")
}

fn cargo_command() -> String {
    format!("cargo install {CRATE} --locked")
}

fn fetch_installer() -> String {
    format!("curl --proto '=https' --tlsv1.2 -LsSf {INSTALLER_URL}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    fn command(plan: UpgradePlan) -> String {
        match plan {
            UpgradePlan::Run { command, .. } => command,
            other => panic!("expected a command, got {other:?}"),
        }
    }

    #[test]
    fn versions_compare_as_numbers_not_text() {
        assert!(v("v0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert_eq!(v("v0.1.1"), v("0.1.1"));
        assert_eq!(v("v0.1.1").to_string(), "0.1.1");
        for bad in ["0.1", "0.1.1.1", "0.2.0-rc.1", "v", "latest"] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_same_or_an_older_release_is_up_to_date_whatever_the_method() {
        for method in [
            Method::Homebrew,
            Method::Cargo,
            Method::Shell {
                prefix: "/h/.cargo".into(),
            },
            Method::Unknown,
        ] {
            assert_eq!(
                plan(v("0.1.1"), v("0.1.1"), &method, true),
                UpgradePlan::UpToDate
            );
            // A dev build ahead of the release must not downgrade.
            assert_eq!(
                plan(v("0.2.0"), v("0.1.1"), &method, true),
                UpgradePlan::UpToDate
            );
        }
    }

    #[test]
    fn a_newer_release_runs_the_command_for_the_install_method() {
        let newer = |method| plan(v("0.1.1"), v("0.1.2"), &method, false);
        assert_eq!(
            command(newer(Method::Homebrew)),
            "brew upgrade SurajAdsul/tap/hemlock"
        );
        assert_eq!(
            command(newer(Method::Cargo)),
            "cargo install hemlock-rex --locked"
        );
        assert_eq!(
            command(newer(Method::Shell {
                prefix: "/Users/me/my cargo".into()
            })),
            format!(
                "curl --proto '=https' --tlsv1.2 -LsSf {INSTALLER_URL} \
                 | HEMLOCK_REX_INSTALL_DIR='/Users/me/my cargo' HEMLOCK_REX_NO_MODIFY_PATH=1 sh"
            )
        );
    }

    #[test]
    fn the_plugin_is_reinstalled_only_when_rex_loads_it() {
        for in_rex in [true, false] {
            let UpgradePlan::Run { then_reinstall, .. } =
                plan(v("0.1.1"), v("0.2.0"), &Method::Cargo, in_rex)
            else {
                panic!("expected a command");
            };
            assert_eq!(then_reinstall, in_rex);
        }
    }

    #[test]
    fn an_unknown_method_lists_every_command_and_runs_none() {
        let UpgradePlan::Manual { instructions } =
            plan(v("0.1.1"), v("0.2.0"), &Method::Unknown, true)
        else {
            panic!("expected instructions");
        };
        assert_eq!(instructions.len(), 3);
        assert!(instructions[0].starts_with("brew upgrade"));
        assert!(instructions[1].starts_with("cargo install"));
        assert!(instructions[2].ends_with("| sh"));
    }
}

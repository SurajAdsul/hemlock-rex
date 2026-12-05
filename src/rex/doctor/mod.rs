//! `hemlock rex doctor`: what's wrong with HemLock's setup, and the command
//! that fixes it.
//!
//! Rex runs init.lua with `rex.log` switched off, so a broken setup fails
//! silently. Doctor gathers what it needs once into [`Facts`], the only step
//! that reads files or runs `rex`, then runs a table of checks over it. A
//! feature adds its own checks through its row in `FEATURES`.

mod checks;
mod probe;

pub use checks::{KeyState, key_state, plan_outcome};

use super::client::Keymap;
use super::install::ManagedBlock;
use crate::config::Plan;
use crate::features::{FEATURES, Feature};
use crate::forge::ForgeError;
use crate::paths::Dirs;
use crate::paths::{find_on_path, same_file};
use crate::shortname;
use anyhow::{Result, bail};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// What one check found.
pub enum Outcome {
    Pass(String),
    /// HemLock works, but probably not the way the user expects.
    Warn {
        found: String,
        fix: String,
    },
    Fail {
        found: String,
        fix: String,
    },
    /// Couldn't look, because what it reads is missing; another check
    /// reports that.
    Skip(String),
}

pub struct Check {
    /// Short and stable: `--json` output keys on it.
    pub name: &'static str,
    pub run: fn(&Facts) -> Outcome,
}

/// Everything the checks look at, gathered by [`Facts::gather`].
pub struct Facts {
    /// Rex's init.lua, found the way `hemlock rex install` finds it.
    pub init_lua: PathBuf,
    /// The binary running doctor, as the user invoked it.
    pub self_bin: PathBuf,
    /// The managed block and what it points at; `None` when init.lua has
    /// no block or doesn't exist.
    pub install: Result<Option<Installed>>,
    pub rex: Result<RexState>,
    pub plan: Result<Plan>,
    pub dirs: Dirs,
    /// This binary, spelled for a fix command: `hemlock` when that's what
    /// `PATH` finds, else its full path.
    pub hemlock: String,
    /// Where `hl` belongs and what's there; `None` when the `hemlock` on
    /// `PATH` isn't this binary.
    pub short_name: Result<Option<(PathBuf, shortname::Status)>>,
    /// Where viewers' control sockets go, made and checked private.
    pub control_dir: Result<PathBuf>,
    /// Whether `gh` is installed and logged in; `None` when the pulls
    /// feature is off, so doctor didn't ask.
    pub gh: Option<Result<(), ForgeError>>,
}

pub struct Installed {
    pub block: ManagedBlock,
    pub bin_executable: bool,
    /// The block's `bin` is the file running doctor.
    pub bin_is_self: bool,
    /// Each file `install` writes, next to what the block's `dir` holds.
    pub plugin: Vec<PluginFile>,
}

pub struct PluginFile {
    pub name: String,
    pub embedded: &'static str,
    /// `None` when the file is missing or unreadable.
    pub installed: Option<Vec<u8>>,
}

pub struct RexState {
    pub version: Option<String>,
    pub server: Result<Server>,
}

pub struct Server {
    pub actions: Vec<String>,
    pub keymap: Keymap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Warn,
    Fail,
    Skip,
}

#[derive(Serialize)]
pub struct Report {
    pub hemlock: &'static str,
    pub rex: Option<String>,
    pub ok: bool,
    pub checks: Vec<CheckResult>,
}

#[derive(Serialize)]
pub struct CheckResult {
    pub name: &'static str,
    pub status: Status,
    pub found: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

/// Runs the core checks, then the checks of each feature the plan enables
/// (all of them when there's no plan).
pub fn examine(facts: &Facts) -> Report {
    let enabled = |feature: &&Feature| match &facts.plan {
        Ok(plan) => plan.features.iter().any(|f| f.id == feature.id),
        Err(_) => true,
    };
    let checks = checks::CORE
        .iter()
        .chain(FEATURES.iter().filter(enabled).flat_map(|f| f.checks));
    let results: Vec<CheckResult> = checks
        .map(|check| {
            let (status, found, fix) = match (check.run)(facts) {
                Outcome::Pass(found) => (Status::Pass, found, None),
                Outcome::Warn { found, fix } => (Status::Warn, found, Some(fix)),
                Outcome::Fail { found, fix } => (Status::Fail, found, Some(fix)),
                Outcome::Skip(why) => (Status::Skip, why, None),
            };
            CheckResult {
                name: check.name,
                status,
                found,
                fix,
            }
        })
        .collect();
    Report {
        hemlock: env!("CARGO_PKG_VERSION"),
        rex: facts.rex.as_ref().ok().and_then(|r| r.version.clone()),
        ok: results.iter().all(|r| r.status != Status::Fail),
        checks: results,
    }
}

pub fn run(json: bool) -> Result<()> {
    let report = examine(&Facts::gather()?);
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    let failed = report
        .checks
        .iter()
        .filter(|c| c.status == Status::Fail)
        .count();
    if failed > 0 {
        bail!("{failed} of {} checks failed", report.checks.len());
    }
    Ok(())
}

/// One line per check; a check that didn't pass gets a `fix:` line.
pub fn render(report: &Report) -> String {
    const INDENT: &str = "                      ";
    let mut out = format!(
        "hemlock {}, rex {}\n",
        report.hemlock,
        report.rex.as_deref().unwrap_or("not found")
    );
    for check in &report.checks {
        let status = match check.status {
            Status::Pass => "pass",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
            Status::Skip => "skip",
        };
        let found = check.found.replace('\n', &format!("\n{INDENT}"));
        out.push_str(&format!("{status}  {:<16}{found}\n", check.name));
        if let Some(fix) = &check.fix {
            out.push_str(&format!("{INDENT}fix: {fix}\n"));
        }
    }
    out
}

/// `bin` as a command to type: `hemlock` when that's what `PATH` finds,
/// else its full path. Never `hl`, which another program or an alias may
/// own in the user's shell.
pub fn command_word(bin: &Path) -> String {
    match find_on_path("hemlock".as_ref()) {
        Some(found) if same_file(&found, bin) => "hemlock".to_owned(),
        _ => shell_quote(&bin.to_string_lossy()),
    }
}

/// `s` as one shell word, quoted only when it needs to be.
pub fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c));
    if plain {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

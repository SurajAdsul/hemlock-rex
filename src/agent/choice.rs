//! The agent CLI that receives sends (`hl agents`): stored in
//! `<state>/agent-cli`, overridden by `[agents] cli` in config.toml. No
//! choice means any agent pane.

use super::clis::{self, CLIS, Cli};
use crate::config::Config;
use crate::paths::{Dirs, write_atomic};
use anyhow::{Context, Result, bail};
use std::path::PathBuf;

const FILE: &str = "agent-cli";

/// Where the choice is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetIn {
    Config,
    State,
}

/// The chosen CLI and where it was set; `None` for any agent pane.
pub fn chosen(dirs: &Dirs) -> Result<Option<(&'static Cli, SetIn)>> {
    let config = Config::load(&dirs.config_file)?;
    if let Some(name) = config.agents.cli {
        let cli = known(&name)
            .with_context(|| format!("in {}, [agents] cli", dirs.config_file.display()))?;
        return Ok(Some((cli, SetIn::Config)));
    }
    match std::fs::read_to_string(dirs.state.join(FILE)) {
        Ok(text) if !text.trim().is_empty() => Ok(Some((known(text.trim())?, SetIn::State))),
        _ => Ok(None),
    }
}

pub fn known(name: &str) -> Result<&'static Cli> {
    match clis::named(name) {
        Some(cli) => Ok(cli),
        None => {
            let names: Vec<_> = CLIS.iter().map(|c| c.name).collect();
            bail!(
                "{name:?} isn't an agent CLI HemLock knows: {}",
                names.join(", ")
            )
        }
    }
}

pub fn set(dirs: &Dirs, cli: &Cli) -> Result<()> {
    write_atomic(&dirs.state.join(FILE), format!("{}\n", cli.name).as_bytes())
}

pub fn unset(dirs: &Dirs) -> Result<()> {
    match std::fs::remove_file(dirs.state.join(FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).context("removing the agent choice")
        }
        _ => Ok(()),
    }
}

/// The known CLIs found on this machine, in table order.
pub fn installed() -> Vec<(&'static Cli, PathBuf)> {
    let dirs = clis::search_path();
    CLIS.iter()
        .filter_map(|cli| Some((cli, cli.find(&dirs)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_overrides_the_stored_choice_and_unset_clears_it() {
        let root = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(root.path());
        assert_eq!(chosen(&dirs).unwrap(), None);

        set(&dirs, clis::named("codex").unwrap()).unwrap();
        let (cli, from) = chosen(&dirs).unwrap().unwrap();
        assert_eq!((cli.name, from), ("codex", SetIn::State));

        std::fs::write(&dirs.config_file, "[agents]\ncli = \"claude\"\n").unwrap();
        let (cli, from) = chosen(&dirs).unwrap().unwrap();
        assert_eq!((cli.name, from), ("claude", SetIn::Config));

        std::fs::write(&dirs.config_file, "").unwrap();
        unset(&dirs).unwrap();
        unset(&dirs).unwrap();
        assert_eq!(chosen(&dirs).unwrap(), None);
    }

    #[test]
    fn an_unknown_name_is_an_error_that_lists_the_known_ones() {
        let err = known("clod").unwrap_err().to_string();
        assert!(err.contains("claude, codex"), "{err}");
        let root = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(root.path());
        std::fs::write(&dirs.config_file, "[agents]\ncli = \"clod\"\n").unwrap();
        assert!(chosen(&dirs).is_err());
    }
}

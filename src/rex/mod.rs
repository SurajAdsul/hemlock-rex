//! Talking to Rex: ids, server calls, and the Lua plugin install.

pub mod client;
pub mod doctor;
pub mod ids;
pub mod install;
pub mod job;
pub mod paste;
pub mod place;
pub mod tell;
pub mod theme;

use crate::config::load_plan;
use crate::paths::{Dirs, invoked_binary, rex_init_lua};
use crate::shortname;
use anyhow::Result;
use clap::Subcommand;
use ids::{BlockId, SessionId};

#[derive(Subcommand)]
pub enum Cmd {
    /// Load HemLock into Rex's config, link `hl` to `hemlock`, then reload.
    Install {
        /// Don't run `rex config reload` afterwards.
        #[arg(long)]
        no_reload: bool,
    },
    /// Take HemLock out of Rex's config and remove the `hl` link, then reload.
    Uninstall {
        #[arg(long)]
        no_reload: bool,
    },
    /// Print the enabled features and their keys (what the Lua plugin registers).
    Plan {
        #[arg(long)]
        json: bool,
    },
    /// Check HemLock's setup and print the command that fixes each problem.
    /// Exits 1 when a check fails.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Open a viewer for a pane: switch a HemLock viewer in place, type the
    /// command at a shell prompt, or split a busy pane (run by the Lua
    /// plugin).
    #[command(hide = true)]
    Place {
        block: BlockId,
        /// The label of a pane or tab this opens, `hemlock:<feature>`; the
        /// feature's `open` setting in config.toml decides where.
        label: String,
        /// The pane's session; looked up when left out.
        #[arg(long)]
        session: Option<SessionId>,
        /// What to run, such as `pr`.
        #[arg(last = true, required = true)]
        args: Vec<String>,
    },
    /// Hand a request to the HemLock viewer in a pane, or in another pane
    /// of its tab, and focus that pane (run by the Lua plugin for ⇧⌘A).
    #[command(hide = true)]
    Tell {
        block: BlockId,
        #[arg(value_enum)]
        what: tell::Tell,
        /// The pane's session; looked up when left out.
        #[arg(long)]
        session: Option<SessionId>,
        /// For `ask`: the question, sent at once; without it the viewer
        /// opens its box to type one.
        #[arg(long)]
        question: Option<String>,
    },
}

pub fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Install { no_reload } => {
            let init = rex_init_lua()?;
            let bin = invoked_binary()?;
            let dir = install::install(&init, &bin)?;
            println!(
                "Installed HemLock into {} (plugin in {}).",
                init.display(),
                dir.display()
            );
            shortname::link_on_path();
            reload(no_reload)
        }
        Cmd::Uninstall { no_reload } => {
            let init = rex_init_lua()?;
            install::uninstall(&init)?;
            println!("Removed HemLock from {}.", init.display());
            shortname::unlink_on_path();
            reload(no_reload)
        }
        Cmd::Plan { json } => {
            let plan = load_plan(&Dirs::from_env()?.config_file)?;
            if json {
                println!("{}", serde_json::to_string(&plan)?);
            } else {
                for feature in &plan.features {
                    println!("{} ({})", feature.title, feature.id);
                    for action in &feature.actions {
                        println!(
                            "  {:<28} {}",
                            action.action,
                            action.key.as_deref().unwrap_or("-")
                        );
                    }
                }
            }
            Ok(())
        }
        Cmd::Doctor { json } => doctor::run(json),
        Cmd::Place {
            block,
            label,
            session,
            args,
        } => place::run(block, &label, session, args),
        Cmd::Tell {
            block,
            what,
            session,
            question,
        } => tell::run(block, session, what, question),
    }
}

fn reload(skip: bool) -> Result<()> {
    if skip {
        return Ok(());
    }
    client::Rex::locate()?.config_reload()?;
    println!("Rex reloaded its config.");
    Ok(())
}

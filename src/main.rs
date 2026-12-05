mod config;
mod features;
mod paths;
mod prompts;
mod rex;
mod shortname;
mod upgrade;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::process::ExitCode;

/// Rex features in one binary.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Install, uninstall, or inspect HemLock's Rex plugin.
    #[command(subcommand)]
    Rex(rex::Cmd),
    /// Use and manage the prompt library.
    #[command(subcommand)]
    Prompts(prompts::Cmd),
    /// Show where HemLock's files are, check config.toml, or list keys.
    Config(config::cmd::ConfigArgs),
    /// Install the latest release the way HemLock was installed, then
    /// update Rex's copy of the plugin.
    Upgrade(upgrade::UpgradeArgs),
    /// Print the version, as --version does.
    Version,
}

fn main() -> ExitCode {
    // Help, usage and errors use the name typed: `hl` through the link.
    let name = paths::invoked_name();
    let mut command = Cli::command().name(name.clone());
    let cli = Cli::from_arg_matches(&command.get_matches_mut())
        .unwrap_or_else(|e| e.format(&mut command).exit());
    let result = match cli.cmd {
        Cmd::Version => {
            print!("{}", command.render_version());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Rex(cmd) => rex::run(cmd).map(|()| ExitCode::SUCCESS),
        Cmd::Prompts(cmd) => prompts::run(cmd).map(|()| ExitCode::SUCCESS),
        Cmd::Config(args) => config::cmd::run(args),
        Cmd::Upgrade(args) => upgrade::run(args),
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{name}: {err:#}");
            ExitCode::FAILURE
        }
    }
}

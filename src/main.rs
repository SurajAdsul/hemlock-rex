mod config;
mod features;
mod paths;
mod prompts;
mod rex;

use clap::{Parser, Subcommand};
use std::process::ExitCode;

/// Rex features in one binary.
#[derive(Parser)]
#[command(name = "hemlock", version, about)]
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
}

fn main() -> ExitCode {
    let result = match Cli::parse().cmd {
        Cmd::Rex(cmd) => rex::run(cmd).map(|()| ExitCode::SUCCESS),
        Cmd::Prompts(cmd) => prompts::run(cmd).map(|()| ExitCode::SUCCESS),
        Cmd::Config(args) => config::cmd::run(args),
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("hemlock: {err:#}");
            ExitCode::FAILURE
        }
    }
}

mod agent;
mod clipboard;
mod clock;
mod config;
mod dev;
mod diff;
mod features;
mod forge;
mod git;
mod menu;
mod panics;
mod paths;
mod prompts;
mod pulls;
mod rex;
mod shortname;
mod upgrade;
mod view;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::process::ExitCode;

/// Rex features in one binary.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// With no command, a menu of features opens.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Install, uninstall, or inspect HemLock's Rex plugin.
    #[command(subcommand)]
    Rex(rex::Cmd),
    /// PRs and issues for this repo, or your queue outside one; a number,
    /// owner/repo#number or link opens that PR or issue.
    Pr(pulls::PrArgs),
    /// Review changes in this repo: uncommitted (the default), --staged,
    /// --branch, --range, a revision, a --patch or a PR, side by side or
    /// inline.
    Diff(diff::DiffArgs),
    /// List the review comments saved in hl diff.
    Comments(diff::CommentsArgs),
    /// Pick a prompt to type at this pane's prompt, or manage the library.
    Prompts(prompts::PromptsArgs),
    /// Ask the best agent pane about the text on stdin.
    Ask(agent::AskArgs),
    /// Send a file or stdin to the best agent pane.
    Send(agent::SendArgs),
    /// Choose the agent CLI that receives sends and asks.
    Agents(agent::AgentsArgs),
    /// Show where HemLock's files are, check config.toml, or list keys.
    Config(config::cmd::ConfigArgs),
    /// Install the latest release the way HemLock was installed, then
    /// update Rex's copy of the plugin.
    Upgrade(upgrade::UpgradeArgs),
    /// Print the version, as --version does.
    Version,
    /// Tools for working on HemLock: `dev preview` tries designs.
    #[command(subcommand, hide = true)]
    Dev(dev::Cmd),
}

fn main() -> ExitCode {
    // Help, usage and errors use the name typed: `hl` through the link.
    let name = paths::invoked_name();
    let mut command = Cli::command().name(name.clone());
    let cli = Cli::from_arg_matches(&command.get_matches_mut())
        .unwrap_or_else(|e| e.format(&mut command).exit());
    let result = match cli.cmd {
        None => menu::run().map(|()| ExitCode::SUCCESS),
        Some(Cmd::Version) => {
            print!("{}", command.render_version());
            Ok(ExitCode::SUCCESS)
        }
        Some(Cmd::Rex(cmd)) => rex::run(cmd).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Pr(args)) => pulls::run(args, viewer_open).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Diff(args)) => diff::run(args, viewer_open).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Comments(args)) => diff::run_comments(args).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Prompts(cmd)) => prompts::run(cmd).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Ask(args)) => agent::ask(args),
        Some(Cmd::Send(args)) => agent::send(args),
        Some(Cmd::Agents(args)) => agent::agents(args).map(|()| ExitCode::SUCCESS),
        Some(Cmd::Config(args)) => config::cmd::run(args),
        Some(Cmd::Upgrade(args)) => upgrade::run(args),
        Some(Cmd::Dev(cmd)) => dev::run(cmd).map(|()| ExitCode::SUCCESS),
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("{name}: {err:#}");
            ExitCode::FAILURE
        }
    }
}

/// What a running viewer shows for a control request's arguments, read
/// as this binary's own command line.
fn viewer_open(args: &[String]) -> anyhow::Result<Vec<view::app::Effect>> {
    let argv = std::iter::once("hl".to_owned()).chain(args.iter().cloned());
    match Cli::try_parse_from(argv)?.cmd {
        Some(Cmd::Pr(pr)) => pulls::open(pr),
        Some(Cmd::Diff(args)) => diff::open(args),
        _ => anyhow::bail!("a viewer can't show `{}`", args.join(" ")),
    }
}

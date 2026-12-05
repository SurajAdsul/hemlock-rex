//! `hemlock upgrade`: install the latest release the way this binary was
//! installed, then bring Rex's copy of the plugin up to date.

mod detect;
mod plan;
mod release;

use crate::paths::{cargo_home, config_home, invoked_binary, rex_init_lua};
use crate::rex::doctor::shell_quote;
use crate::rex::install::{read_block, read_or_empty};
use anyhow::{Context, Result, bail};
use clap::Args;
use plan::{UpgradePlan, Version};
use std::path::Path;
use std::process::{Command, ExitCode};

#[derive(Args)]
pub struct UpgradeArgs {
    /// Only report whether a newer release exists, and the command that
    /// would install it. Exits 0 when up to date, 1 when a newer release
    /// exists, 2 when it couldn't find out.
    #[arg(long, conflicts_with = "dry_run")]
    check: bool,
    /// Print what would run, and run nothing.
    #[arg(long)]
    dry_run: bool,
}

pub fn run(args: UpgradeArgs) -> Result<ExitCode> {
    let check = args.check;
    match upgrade(args) {
        // Keep 1 meaning "a newer release exists" for scripts.
        Err(e) if check => {
            eprintln!("{}: {e:#}", crate::paths::invoked_name());
            Ok(ExitCode::from(2))
        }
        result => result,
    }
}

fn upgrade(args: UpgradeArgs) -> Result<ExitCode> {
    let current: Version = env!("CARGO_PKG_VERSION").parse()?;
    let bin = invoked_binary()?;
    let exe = std::env::current_exe().context("finding this binary's path")?;
    let method = detect::detect(&[bin.clone(), exe], &cargo_home()?, &config_home()?)?;
    let latest = release::latest()?;
    let plan = plan::plan(current, latest, &method, plugin_in_rex());

    println!(
        "hemlock {current} at {}, installed with {method}",
        bin.display()
    );
    println!("latest release: {latest}");
    let reinstall = format!("{} rex install", shell_quote(&bin.to_string_lossy()));
    match plan {
        UpgradePlan::UpToDate if latest < current => {
            println!("This build is newer than the latest release; nothing to do.");
            Ok(ExitCode::SUCCESS)
        }
        UpgradePlan::UpToDate => {
            println!("Up to date.");
            Ok(ExitCode::SUCCESS)
        }
        UpgradePlan::Manual { instructions } => {
            println!(
                "{latest} is available. HemLock can't tell how it was installed; upgrade with one of:"
            );
            for line in instructions {
                println!("  {line}");
            }
            println!("then run `hemlock rex install`.");
            Ok(newer_exit(args.check))
        }
        UpgradePlan::Run {
            command,
            then_reinstall,
        } => {
            if args.check || args.dry_run {
                let intro = if args.check {
                    format!("{latest} is available. `hemlock upgrade` would run:")
                } else {
                    "Would run:".to_owned()
                };
                println!("{intro}\n  {command}");
                if then_reinstall {
                    println!("  {reinstall}");
                }
                return Ok(newer_exit(args.check));
            }
            println!("Running: {command}");
            let status = Command::new("sh")
                .args(["-c", &command])
                .status()
                .context("running sh")?;
            if !status.success() {
                bail!("the upgrade command failed ({status}); nothing else was changed");
            }
            report_new_version(&bin, current);
            if then_reinstall {
                // The new binary, not this process: this one embeds the old Lua.
                println!("Running: {reinstall}");
                let status = Command::new(&bin)
                    .args(["rex", "install"])
                    .status()
                    .with_context(|| format!("running {reinstall}"))?;
                if !status.success() {
                    bail!("the upgrade worked, but `{reinstall}` failed ({status})");
                }
            }
            crate::shortname::link_on_path();
            println!("Run `hemlock rex doctor` to check the setup.");
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// `--check` exits 1 when there's a newer release, so scripts can test it.
fn newer_exit(check: bool) -> ExitCode {
    if check {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Whether Rex's init.lua has HemLock's managed block. A broken block
/// counts as absent: `rex install` would refuse it, and doctor reports it.
fn plugin_in_rex() -> bool {
    rex_init_lua()
        .and_then(|init| read_or_empty(&init))
        .and_then(|text| read_block(&text))
        .is_ok_and(|block| block.is_some())
}

/// Says what the binary at `bin` reports now, and warns when the upgrade
/// left it at the old version.
fn report_new_version(bin: &Path, old: Version) {
    let reported = Command::new(bin)
        .arg("--version")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let version = reported
        .as_deref()
        .and_then(|line| line.rsplit(' ').next())
        .and_then(|v| v.parse::<Version>().ok());
    match version {
        Some(new) if new > old => println!("{} is now hemlock {new}.", bin.display()),
        Some(same) => println!(
            "warning: {} still reports hemlock {same}; the upgrade may have installed somewhere else",
            bin.display()
        ),
        None => println!(
            "warning: couldn't read the version of {} after the upgrade",
            bin.display()
        ),
    }
}

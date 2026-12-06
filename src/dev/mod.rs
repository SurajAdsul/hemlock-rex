//! `hemlock dev`: tools for working on HemLock itself, hidden from help.

pub mod preview;
pub mod snapshot;

use crate::forge::RepoId;
use crate::forge::github::GitHub;
use crate::paths::Dirs;
use crate::view::app::{self, Effect, Env};
use crate::view::design::{self, Preset};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use preview::{Preview, View};
use snapshot::{Snapshot, SnapshotForge};
use std::sync::Arc;

#[derive(Subcommand)]
pub enum Cmd {
    /// Draw the PR list, page and diff from a snapshot, with no network,
    /// to try designs: 1-4 pick a preset, tab cycles the screens, and
    /// ui.toml in the config dir reloads on save.
    Preview(PreviewArgs),
}

#[derive(Args)]
pub struct PreviewArgs {
    /// The screen to start on.
    #[arg(value_enum, default_value = "list")]
    view: View,
    /// The preset to start from: current, minimal, dense or exceptions.
    #[arg(long, default_value = "current")]
    preset: Preset,
    /// Print a commented ui.toml for PRESET and exit.
    #[arg(long, value_name = "PRESET")]
    print_config: Option<Preset>,
    /// Save OWNER/REPO's open PRs and its first PR's page and diff, read
    /// only, under the cache dir, then preview them.
    #[arg(long, value_name = "OWNER/REPO")]
    record: Option<RepoId>,
    /// "bundled", or an OWNER/REPO saved with --record. The default is the
    /// one saved last, else the bundled one.
    #[arg(long, value_name = "WHICH")]
    snapshot: Option<String>,
}

pub fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Preview(args) => preview(args),
    }
}

fn preview(args: PreviewArgs) -> Result<()> {
    if let Some(preset) = args.print_config {
        print!("{}", design::print_config(preset));
        return Ok(());
    }
    let dirs = Dirs::from_env()?;
    if let Some(repo) = &args.record {
        let path = Snapshot::record(&GitHub::new(), repo)?.save(&dirs.cache)?;
        eprintln!("Saved {repo} to {}", path.display());
    }
    let which = args
        .snapshot
        .clone()
        .or_else(|| args.record.as_ref().map(RepoId::to_string));
    let (snap, source) = pick(which.as_deref(), &dirs)?;
    // The viewer keeps pages, patches and comments as it goes: in a
    // folder of the preview's own, so none of the snapshot's lands in the
    // real caches.
    let scratch = std::env::temp_dir().join(format!("hemlock-preview-{}", std::process::id()));
    snapshot::private_dir(&scratch)?;
    let mut scratch_dirs = Dirs::under(&scratch);
    scratch_dirs.config_file = dirs.config_file.clone();
    let ui = dirs.config_file.with_file_name("ui.toml");
    let preview = Preview::new(args.preset, ui, args.view, Arc::new(snap.clone()), source);
    let mut effects = preview.start();
    let Effect::Replace(screen) = effects.remove(0) else {
        unreachable!("a preview starts with a Replace");
    };
    let env = Env {
        forge: Arc::new(SnapshotForge::new(snap)),
        dirs: scratch_dirs,
        open: |_| bail!("the design preview takes no control requests"),
        block: None,
    };
    crate::diff::theme::detect();
    let outcome = app::run_preview(screen, effects, env, preview);
    let _ = std::fs::remove_dir_all(&scratch);
    outcome
}

/// The snapshot `which` names, and where it came from.
fn pick(which: Option<&str>, dirs: &Dirs) -> Result<(Snapshot, String)> {
    let now = jiff::Timestamp::now();
    let bundled = || -> Result<(Snapshot, String)> {
        let snap = Snapshot::bundled(now)?;
        let source = format!("bundled {}", snap.repo);
        Ok((snap, source))
    };
    let recorded = |snap: Snapshot| {
        let source = format!(
            "{} recorded {}",
            snap.repo,
            design::short_ago(snap.prs.fetched, now)
        );
        (snap, source)
    };
    match which {
        Some("bundled") => bundled(),
        Some(repo) => {
            let repo: RepoId = repo.parse()?;
            let path = snapshot::saved_of(&dirs.cache, &repo);
            Snapshot::load(&path).map(recorded).with_context(|| {
                format!("no snapshot of {repo} is saved; make one with --record {repo}")
            })
        }
        None => match snapshot::saved(&dirs.cache).first() {
            Some((path, _)) => Snapshot::load(path).map_or_else(bundled, |s| Ok(recorded(s))),
            None => bundled(),
        },
    }
}

#[cfg(test)]
mod tests;

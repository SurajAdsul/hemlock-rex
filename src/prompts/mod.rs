//! The prompts feature: a floating prompt library that pastes into a pane.

pub mod model;
pub mod paste;
pub mod rank;
pub mod store;
pub mod template;
pub mod vars;

use crate::features::{ActionSpec, Feature};
use crate::paths::Dirs;
use anyhow::{Context, Result, bail};
use clap::Subcommand;
use model::PromptId;
use serde::Serialize;
use std::path::Path;
use store::Library;

pub const FEATURE: Feature = Feature {
    id: "prompts",
    title: "Prompts",
    lua: include_str!("../../lua/prompts.lua"),
    actions: &[
        ActionSpec { name: "open", default_key: Some("cmd+'") },
        ActionSpec { name: "paste", default_key: None },
    ],
};

#[derive(Subcommand)]
pub enum Cmd {
    /// List the prompts in the library.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Create a prompt file and open it in $EDITOR.
    New { id: Option<PromptId> },
    /// Open a prompt file in $EDITOR.
    Edit { id: PromptId },
    /// Delete a prompt.
    Rm { id: PromptId },
    /// Print the library's directory.
    Dir,
}

pub fn run(cmd: Cmd) -> Result<()> {
    let dirs = Dirs::from_env()?;
    match cmd {
        Cmd::List { json } => list(&dirs, json),
        Cmd::New { id } => open_in_editor(&store::create(&dirs, id)?),
        Cmd::Edit { id } => {
            let path = store::path_of(&dirs, &id);
            if !path.exists() {
                bail!("there's no prompt {id} in {}", dirs.prompts.display());
            }
            open_in_editor(&path)
        }
        Cmd::Rm { id } => store::remove(&dirs, &id),
        Cmd::Dir => {
            println!("{}", dirs.prompts.display());
            Ok(())
        }
    }
}

#[derive(Serialize)]
struct Listed<'a> {
    id: &'a str,
    title: &'a str,
    tags: &'a [String],
    apps: Vec<&'a str>,
    submit: bool,
    pinned: Option<u8>,
    variables: Vec<&'a str>,
}

fn list(dirs: &Dirs, json: bool) -> Result<()> {
    let (lib, warnings) = Library::load(dirs)?;
    for warning in &warnings {
        eprintln!("hemlock: {warning}");
    }
    let listed: Vec<Listed> = lib
        .prompts
        .iter()
        .map(|p| Listed {
            id: p.id.as_str(),
            title: &p.title,
            tags: &p.tags,
            apps: p.apps.iter().map(|a| a.label()).collect(),
            submit: p.submit,
            pinned: p.pinned,
            variables: template::user_vars(&p.body),
        })
        .collect();
    if json {
        println!("{}", serde_json::to_string(&listed)?);
        return Ok(());
    }
    for p in &listed {
        let pin = p.pinned.map_or("  ".to_owned(), |n| format!("{n} "));
        println!("{pin}{:<24} {}", p.id, p.title);
    }
    Ok(())
}

/// Runs `$VISUAL` or `$EDITOR` (default `vi`) on `path` and waits. The
/// value goes through `sh`, so `EDITOR="code -w"` works.
pub fn open_in_editor(path: &Path) -> Result<()> {
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| "vi".into());
    let mut script = editor;
    script.push(" \"$1\"");
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .arg("hemlock-editor")
        .arg(path)
        .status()
        .context("starting the editor")?;
    if !status.success() {
        bail!("the editor exited with {status}");
    }
    Ok(())
}

/// Now, in Unix seconds.
pub fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

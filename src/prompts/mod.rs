//! The prompts feature: a floating prompt library that pastes into a pane.

pub mod model;
pub mod picker;
pub mod rank;
pub mod store;
pub mod template;
pub mod vars;

use crate::features::{ActionSpec, Feature, MenuEntry};
use crate::paths::{Dirs, invoked_binary, invoked_name};
use crate::rex::client::Rex;
use crate::rex::doctor::{Check, Facts, Outcome, shell_quote};
use crate::rex::ids::{BlockId, SessionId};
use crate::rex::paste::{self, Target};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use model::PromptId;
use picker::state::{Context as PickerContext, Effect, choose};
use serde::Serialize;
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use store::Library;

pub const FEATURE: Feature = Feature {
    id: "prompts",
    title: "Prompts",
    lua: include_str!("../../lua/prompts.lua"),
    actions: &[
        ActionSpec {
            name: "open",
            default_key: Some("cmd+'"),
        },
        ActionSpec {
            name: "paste",
            default_key: None,
        },
    ],
    checks: &[Check {
        name: "prompts-library",
        run: check_library,
    }],
    menu: Some(MenuEntry {
        title: "Prompts",
        subtitle: "pick a prompt and type it at this pane's prompt",
        args: &["prompts"],
    }),
};

/// The library can be read and every prompt file in it parses. A file that
/// doesn't parse only warns: the picker skips it and shows the rest.
fn check_library(facts: &Facts) -> Outcome {
    let dir = &facts.dirs.prompts;
    if !dir.exists() {
        return Outcome::Pass(format!(
            "{} doesn't exist yet; the picker adds three example prompts on first use",
            dir.display()
        ));
    }
    let files = match store::read_all(dir) {
        Ok(files) => files,
        Err(e) => {
            return Outcome::Fail {
                found: format!("{e:#}"),
                fix: format!("chmod u+rwx {}", shell_quote(&dir.to_string_lossy())),
            };
        }
    };
    let broken: Vec<_> = files
        .iter()
        .filter_map(|(path, loaded)| loaded.as_ref().err().map(|e| (path, e)))
        .collect();
    if broken.is_empty() {
        return Outcome::Pass(format!(
            "{}: {} prompts, all parse",
            dir.display(),
            files.len()
        ));
    }
    let listed: Vec<String> = broken
        .iter()
        .map(|(path, e)| format!("{}: {e:#}", path.display()))
        .collect();
    let paths: Vec<String> = broken
        .iter()
        .map(|(path, _)| shell_quote(&path.to_string_lossy()))
        .collect();
    Outcome::Warn {
        found: format!(
            "{} of {} prompt files don't parse, so the picker skips them:\n{}",
            broken.len(),
            files.len(),
            listed.join("\n")
        ),
        fix: format!("${{EDITOR:-vi}} {}", paths.join(" ")),
    }
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct PromptsArgs {
    /// With no command, the picker opens in this pane and types the chosen
    /// prompt at its prompt.
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Run the picker popup for a pane (Rex's ⌘' action runs this).
    Pick {
        #[arg(long)]
        session: SessionId,
        /// The pane to paste into.
        #[arg(long)]
        target: BlockId,
        /// Open straight on this prompt's form.
        #[arg(long)]
        prompt: Option<PromptId>,
    },
    /// Paste a prompt into a pane; one with variables opens the picker's form.
    Paste {
        id: PromptId,
        #[arg(long)]
        session: SessionId,
        #[arg(long)]
        target: BlockId,
    },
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
    /// Show why a paste didn't land (`paste` opens a popup running this).
    #[command(hide = true)]
    Undelivered {
        /// A JSON file, removed once read.
        file: PathBuf,
    },
}

pub fn run(args: PromptsArgs) -> Result<()> {
    let dirs = Dirs::from_env()?;
    let Some(cmd) = args.cmd else {
        return here();
    };
    match cmd {
        Cmd::Pick {
            session,
            target,
            prompt,
        } => {
            let result = Rex::locate().and_then(|rex| {
                let target = Target::probe(&rex, session, target)?;
                picker::run::pick(target, rex, prompt)
            });
            if let Err(err) = &result {
                // The popup closes when this exits; keep the reason on screen.
                eprintln!("{}: {err:#}\n\nPress enter to close.", invoked_name());
                let _ = std::io::stdin().lock().read_line(&mut String::new());
            }
            result
        }
        Cmd::Paste {
            id,
            session,
            target,
        } => paste(&dirs, id, session, target),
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
        Cmd::Undelivered { file } => {
            let read = std::fs::read(&file);
            let _ = std::fs::remove_file(&file);
            let undelivered = serde_json::from_slice(&read?)?;
            picker::run::show_undelivered(&undelivered)
        }
    }
}

/// The picker in this pane. The chosen prompt is written to the pane
/// while the picker still holds the terminal, so it waits in the tty's
/// input and the shell reads it at its next prompt.
fn here() -> Result<()> {
    let block: BlockId = std::env::var("REX_BLOCK")
        .ok()
        .and_then(|b| b.parse().ok())
        .context("this isn't a Rex pane (REX_BLOCK isn't set); the picker types into the Rex pane it runs in")?;
    let rex = Rex::locate()?;
    let target = Target::here(&rex, block)?;
    picker::run::pick(target, rex, None)
}

/// Pastes without the picker when nothing needs asking; otherwise opens
/// the picker on that prompt's form or confirmation.
fn paste(dirs: &Dirs, id: PromptId, session: SessionId, block: BlockId) -> Result<()> {
    let rex = Rex::locate()?;
    let target = Target::probe(&rex, session, block)?;
    let (lib, _) = Library::load(dirs)?;
    let prompt = lib
        .get(&id)
        .with_context(|| format!("there's no prompt {id}"))?;
    let builtins = vars::resolve(prompt.body.builtins(), target.cwd.as_deref());
    let cx = PickerContext {
        lib: &lib,
        target: &target,
        builtins: &builtins,
        now: now(),
        page: 1,
    };
    if let (_, Effect::Deliver(paste)) = choose(prompt, prompt.submit, &cx) {
        return match paste::deliver(&rex, &target, &paste.text, &paste.keys) {
            Ok(()) => store::record_use(dirs, &paste.prompt, now()),
            Err(undelivered) => {
                let file = write_private_temp(&serde_json::to_vec(&undelivered)?)?;
                let file = file.to_string_lossy();
                open_popup(&rex, &target, &["prompts", "undelivered", &file])
            }
        };
    }
    open_popup(
        &rex,
        &target,
        &[
            "prompts",
            "pick",
            "--session",
            target.session.as_str(),
            "--target",
            target.block.as_str(),
            "--prompt",
            id.as_str(),
        ],
    )
}

/// Opens the picker's popup in the target's session, running this binary
/// with `args`.
fn open_popup(rex: &Rex, target: &Target, args: &[&str]) -> Result<()> {
    let bin = invoked_binary()?.to_string_lossy().into_owned();
    let command: Vec<&str> = std::iter::once(bin.as_str())
        .chain(args.iter().copied())
        .collect();
    rex.new_layer(
        &target.session,
        json!({
            "bounds": picker::POPUP_BOUNDS,
            "focus": true,
            "layout": { "block": {
                "flavor": "com.superlogical.terminal.shell",
                "label": picker::POPUP_LABEL,
                "options": { "shell": "none", "command": command },
            }},
        }),
    )
}

/// Writes `bytes` to a new file only this user can read, in the temp dir.
fn write_private_temp(bytes: &[u8]) -> Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(format!(
        "hemlock-undelivered-{}-{}.json",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut f| f.write_all(bytes))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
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
        eprintln!("{}: {warning}", invoked_name());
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

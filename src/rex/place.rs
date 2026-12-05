//! `hemlock rex place`: where a palette action opens a viewer (decision
//! 6). A pane already showing a HemLock viewer switches in place over its
//! control socket; a pane at a shell prompt gets the command typed; a
//! busy pane gets a split to the right.

use super::client::Rex;
use super::client::panes::{Process, Split};
use super::doctor::shell_quote;
use super::ids::{BlockId, SessionId};
use crate::config::{Config, Placement};
use crate::paths::{Dirs, find_on_path, invoked_binary, same_file};
use crate::shortname;
use crate::view::control::{self, Request};
use anyhow::Result;
use serde_json::json;
use std::path::Path;

const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
const POPUP_BOUNDS: [f64; 4] = [0.1, 0.08, 0.8, 0.84];

/// What a pane is doing, as far as placement cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pane {
    /// Running a HemLock viewer that answered on its control socket.
    Viewer,
    AtPrompt,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The viewer already switched; nothing more to do.
    Switched,
    Type,
    SplitRight,
    Popup,
    Tab,
}

fn decide(placement: Placement, pane: Pane) -> Place {
    match (placement, pane) {
        (Placement::Smart, Pane::Viewer) => Place::Switched,
        (Placement::Smart, Pane::AtPrompt) => Place::Type,
        (Placement::Smart, Pane::Busy) | (Placement::Split, _) => Place::SplitRight,
        (Placement::Popup, _) => Place::Popup,
        (Placement::Tab, _) => Place::Tab,
    }
}

/// Where to open the viewer. Only smart placement asks a viewer already in
/// the pane to switch (`switch`, true when it did); a configured placement
/// opens somewhere new and leaves that viewer showing what it shows.
fn choose(placement: Placement, foreground: &Process, switch: impl FnOnce() -> bool) -> Place {
    if placement != Placement::Smart {
        return decide(placement, Pane::Busy);
    }
    let pane = if is_hemlock(foreground) {
        if switch() { Pane::Viewer } else { Pane::Busy }
    } else if is_shell(foreground) {
        Pane::AtPrompt
    } else {
        Pane::Busy
    };
    decide(placement, pane)
}

/// A shell at its prompt. Rex names a shell running a script (`bash
/// ./deploy.sh`) after the shell, with the script set: that one is busy,
/// and could be reading an answer.
fn is_shell(process: &Process) -> bool {
    crate::agent::clis::is_shell(&process.name) && process.script.is_none()
}

fn is_hemlock(process: &Process) -> bool {
    process.name == "hemlock"
        || process
            .path
            .as_deref()
            .is_some_and(|path| std::env::current_exe().is_ok_and(|me| same_file(path, &me)))
}

pub fn run(
    block: BlockId,
    label: &str,
    session: Option<SessionId>,
    args: Vec<String>,
) -> Result<()> {
    let rex = Rex::locate()?;
    let session = match session {
        Some(session) => session,
        None => rex.session_of(&block)?,
    };
    let dirs = Dirs::from_env()?;
    let feature = label.strip_prefix("hemlock:").unwrap_or(label);
    let placement = Config::load(&dirs.config_file)?.placement(feature);
    let bin = invoked_binary()?;
    let foreground = rex
        .process(&session, &block)?
        .foreground
        .unwrap_or_default();
    let place = choose(placement, &foreground, || {
        let socket = control::socket_path(&dirs.state, &block);
        control::send(&socket, &Request::Open(args.clone())).is_ok()
    });
    let command = || command(&bin, &args);
    let layout = || {
        json!({ "block": {
            "flavor": SHELL_FLAVOR,
            "label": label,
            "options": { "command": command(), "cwd": foreground.cwd },
        }})
    };
    match place {
        Place::Switched => rex.focus_block(&session, &block),
        Place::Type => {
            // The shell may have started a command since; then split.
            let now = rex.process(&session, &block)?.foreground;
            if !now.as_ref().is_some_and(is_shell) {
                return rex
                    .new_split(&session, &block, Split::Right, layout(), true)
                    .map(drop);
            }
            // ctrl+u first, so anything half typed at the prompt doesn't
            // run glued to the command; zsh keeps it for ctrl+y.
            let typed = typed_command(&bin, &args);
            rex.write(&session, &block, &format!("\x15{typed}\r"))?;
            rex.focus_block(&session, &block)
        }
        Place::SplitRight => rex
            .new_split(&session, &block, Split::Right, layout(), true)
            .map(drop),
        Place::Tab => rex.new_window(&session, label, layout()).map(drop),
        Place::Popup => rex.new_layer(
            &session,
            json!({ "bounds": POPUP_BOUNDS, "focus": true, "layout": layout() }),
        ),
    }
}

/// The variables that choose HemLock's directories, passed on to a new
/// pane so it reads the same config and cache as this process.
const DIR_VARS: &[&str] = &[
    "HEMLOCK_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
];

/// The argv a new pane runs. Rex starts it without a shell, with its own
/// `PATH`, which finds `gh` in Homebrew's folder.
fn command(bin: &Path, args: &[String]) -> Vec<String> {
    let vars: Vec<String> = DIR_VARS
        .iter()
        .filter_map(|var| {
            let value = std::env::var(var).ok().filter(|v| !v.is_empty())?;
            Some(format!("{var}={value}"))
        })
        .collect();
    let mut argv = Vec::new();
    if !vars.is_empty() {
        argv.push("/usr/bin/env".to_owned());
        argv.extend(vars);
    }
    argv.push(bin.to_string_lossy().into_owned());
    argv.extend(args.iter().cloned());
    argv
}

/// The command line typed at a prompt: `hl pr` when `hl` is this binary,
/// else its full path. `hemlock rex install` puts the `hl` link beside the
/// `hemlock` the user's `PATH` finds, so a link there counts, even though
/// this process (started by Rex) may have a shorter `PATH`.
fn typed_command(bin: &Path, args: &[String]) -> String {
    let short = find_on_path("hl".as_ref()).is_some_and(|hl| same_file(&hl, bin))
        || bin.parent().is_some_and(|dir| {
            bin.file_name() == Some("hemlock".as_ref())
                && shortname::check(dir) == shortname::Status::Linked
        });
    let name = if short {
        "hl".to_owned()
    } else {
        shell_quote(&bin.to_string_lossy())
    };
    let words: Vec<String> = std::iter::once(name)
        .chain(args.iter().map(|a| shell_quote(a)))
        .collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_placement_follows_what_the_pane_is_doing() {
        assert_eq!(decide(Placement::Smart, Pane::Viewer), Place::Switched);
        assert_eq!(decide(Placement::Smart, Pane::AtPrompt), Place::Type);
        assert_eq!(decide(Placement::Smart, Pane::Busy), Place::SplitRight);
    }

    #[test]
    fn a_configured_placement_wins_over_the_pane() {
        for pane in [Pane::Viewer, Pane::AtPrompt, Pane::Busy] {
            assert_eq!(decide(Placement::Split, pane), Place::SplitRight);
            assert_eq!(decide(Placement::Popup, pane), Place::Popup);
            assert_eq!(decide(Placement::Tab, pane), Place::Tab);
        }
    }

    #[test]
    fn only_smart_placement_asks_a_running_viewer_to_switch() {
        let viewer = Process {
            name: "hemlock".into(),
            ..Process::default()
        };
        let untouched = || -> bool { panic!("asked the viewer to switch") };
        assert_eq!(
            choose(Placement::Split, &viewer, untouched),
            Place::SplitRight
        );
        assert_eq!(choose(Placement::Popup, &viewer, untouched), Place::Popup);
        assert_eq!(choose(Placement::Tab, &viewer, untouched), Place::Tab);
        assert_eq!(choose(Placement::Smart, &viewer, || true), Place::Switched);
        assert_eq!(
            choose(Placement::Smart, &viewer, || false),
            Place::SplitRight
        );
    }

    #[test]
    fn shells_at_their_prompt_are_told_from_busy_programs() {
        let named = |name: &str| Process {
            name: name.into(),
            ..Process::default()
        };
        assert!(is_shell(&named("zsh")) && is_shell(&named("bash")) && is_shell(&named("fish")));
        let script = Process {
            script: Some("./deploy.sh".into()),
            ..named("bash")
        };
        assert!(!is_shell(&script));
        assert_eq!(
            choose(Placement::Smart, &script, || false),
            Place::SplitRight
        );
        assert!(!is_shell(&named("sleep")) && !is_shell(&named("claude")));
        assert!(is_hemlock(&named("hemlock")) && !is_hemlock(&named("zsh")));
    }

    #[test]
    fn hl_is_typed_when_its_link_sits_beside_hemlock() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("hemlock");
        std::fs::write(&bin, "").unwrap();
        let args = vec!["pr".to_owned()];
        assert_eq!(typed_command(&bin, &args), format!("{} pr", bin.display()));
        std::os::unix::fs::symlink("hemlock", dir.path().join("hl")).unwrap();
        assert_eq!(typed_command(&bin, &args), "hl pr");
        let spaced = vec!["pr".to_owned(), "a b".to_owned()];
        assert_eq!(typed_command(&bin, &spaced), "hl pr 'a b'");
    }
}

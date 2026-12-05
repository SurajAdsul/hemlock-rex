//! `hemlock rex place`: where a palette action opens a viewer (decision
//! 6). A pane already showing a HemLock viewer switches in place over its
//! control socket; a pane at a shell prompt gets the command typed; a
//! busy pane gets a split to the right.

use super::client::Rex;
use super::client::panes::{Process, Processes, Split};
use super::doctor::{command_word, shell_quote};
use super::ids::{BlockId, SessionId};
use super::job::{Job, Member};
use crate::config::{Config, Placement};
use crate::paths::{Dirs, control_dir, invoked_binary, same_file};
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
fn choose(
    placement: Placement,
    foreground: &Process,
    at_prompt: impl FnOnce() -> bool,
    switch: impl FnOnce() -> bool,
) -> Place {
    if placement != Placement::Smart {
        return decide(placement, Pane::Busy);
    }
    let pane = if is_hemlock(foreground) {
        if switch() { Pane::Viewer } else { Pane::Busy }
    } else if at_prompt() {
        Pane::AtPrompt
    } else {
        Pane::Busy
    };
    decide(placement, pane)
}

fn is_shell(process: &Process) -> bool {
    crate::agent::clis::is_shell(&process.name)
}

/// The foreground is the pane's own interactive shell, waiting at its
/// prompt as far as processes show: no shell started it, it was started
/// with no command or script to run (`job`'s leader, as `ps` shows it), and
/// nothing else runs in its job. Rex reports a pane whose command is
/// `bash -c '…'` just as it reports a pane's own shell, with no ancestors,
/// so only its arguments tell them apart. A command substitution's child
/// (an fzf key binding) runs in the shell's job; a job the shell starts
/// from its prompt gets a job of its own.
fn top_shell(processes: &Processes, job: Option<&Job>) -> bool {
    processes.foreground.as_ref().is_some_and(is_shell)
        && !processes.ancestors.iter().any(is_shell)
        && job.is_some_and(|job| job.alone() && job.leader_process().is_some_and(interactive))
}

/// Flags that only choose a login or interactive shell and which startup
/// files it reads. Anything else, such as `-c`, `-s` or a script, gives the
/// shell something to run in place of its prompt.
const INTERACTIVE_FLAGS: &[&str] = &[
    "--login",
    "--interactive",
    "--norc",
    "--noprofile",
    "--no-rcs",
    "--no-globalrcs",
    "--no-config",
];

fn interactive(shell: &Member) -> bool {
    shell.args().iter().all(|arg| {
        INTERACTIVE_FLAGS.contains(&arg.as_str())
            || arg
                .strip_prefix('-')
                .is_some_and(|flags| !flags.is_empty() && flags.chars().all(|c| "ilfd".contains(c)))
    })
}

/// The pane's shell is at its prompt: its own interactive shell, with a
/// line editor reading keys one at a time. A script's `read -p` reads a
/// line, with the terminal in canonical mode.
fn at_prompt(rex: &Rex, session: &SessionId, block: &BlockId, processes: &Processes) -> bool {
    let job = processes
        .foreground
        .as_ref()
        .and_then(|fg| fg.pid)
        .and_then(|pid| Job::read(&[pid]).remove(&pid));
    top_shell(processes, job.as_ref()) && rex.reads_keys(session, block).unwrap_or(false)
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
    let processes = rex.process(&session, &block)?;
    let foreground = processes.foreground.clone().unwrap_or_default();
    let place = choose(
        placement,
        &foreground,
        || at_prompt(&rex, &session, &block, &processes),
        || {
            control_dir()
                .and_then(|dir| {
                    control::send(
                        &control::socket_path(&dir, &block),
                        &Request::Open(args.clone()),
                    )
                })
                .is_ok()
        },
    );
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
            if !at_prompt(&rex, &session, &block, &rex.process(&session, &block)?) {
                return rex
                    .new_split(&session, &block, Split::Right, layout(), true)
                    .map(drop);
            }
            // ctrl+e then ctrl+u first, so anything half typed at the
            // prompt, after the cursor too, doesn't run glued to the
            // command; zsh keeps it for ctrl+y.
            let typed = typed_command(&bin, &args);
            rex.write(&session, &block, &format!("\x05\x15{typed}\r"))?;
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

/// The command line typed at a prompt, such as `hemlock pr`.
fn typed_command(bin: &Path, args: &[String]) -> String {
    let words: Vec<String> = std::iter::once(command_word(bin))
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
            choose(Placement::Split, &viewer, || true, untouched),
            Place::SplitRight
        );
        assert_eq!(
            choose(Placement::Popup, &viewer, || true, untouched),
            Place::Popup
        );
        assert_eq!(
            choose(Placement::Tab, &viewer, || true, untouched),
            Place::Tab
        );
        assert_eq!(
            choose(Placement::Smart, &viewer, || true, || true),
            Place::Switched
        );
        assert_eq!(
            choose(Placement::Smart, &viewer, || true, || false),
            Place::SplitRight
        );
    }

    fn named(name: &str) -> Process {
        Process {
            name: name.into(),
            ..Process::default()
        }
    }

    #[test]
    fn a_pane_at_its_prompt_gets_the_command_typed_and_a_busy_one_a_split() {
        let no_viewer = || -> bool { panic!("no viewer to switch") };
        assert_eq!(
            choose(Placement::Smart, &named("zsh"), || true, no_viewer),
            Place::Type
        );
        assert_eq!(
            choose(Placement::Smart, &named("bash"), || false, no_viewer),
            Place::SplitRight
        );
        assert!(is_hemlock(&named("hemlock")) && !is_hemlock(&named("zsh")));
    }

    #[test]
    fn only_the_panes_own_interactive_shell_alone_in_its_job_counts_as_at_its_prompt() {
        // As Rex and ps reported each case (probed 2026-12-06).
        let pane = |foreground: &str, ancestors: &[&str]| Processes {
            foreground: Some(Process {
                pid: Some(10),
                ..named(foreground)
            }),
            ancestors: ancestors.iter().map(|a| named(a)).collect(),
            ..Processes::default()
        };
        let job = |lines: &[&str]| Job {
            leader: 10,
            members: lines
                .iter()
                .enumerate()
                .map(|(i, line)| Member {
                    pid: 10 + u32::try_from(i).unwrap(),
                    ppid: if i == 0 { 1 } else { 10 },
                    words: line.split(' ').map(str::to_owned).collect(),
                })
                .collect(),
        };
        let prompt = [
            (
                "a default pane's login shell",
                pane("zsh", &["login"]),
                job(&["-zsh"]),
            ),
            (
                "a pane running zsh -f -i",
                pane("zsh", &[]),
                job(&["/bin/zsh -f -i"]),
            ),
            (
                "shell = \"none\"",
                pane("zsh", &["login"]),
                job(&["-zsh -f -i"]),
            ),
            (
                "bash --login",
                pane("bash", &[]),
                job(&["bash --noprofile --norc -il"]),
            ),
        ];
        for (why, processes, job) in prompt {
            assert!(top_shell(&processes, Some(&job)), "{why}");
        }
        let busy = [
            (
                "a pane whose command is bash -c 'read -e'",
                pane("bash", &[]),
                job(&["/bin/bash -c read -e -p 'deploy? ' x"]),
            ),
            (
                "a pane whose command is a wrapper running an agent",
                pane("bash", &[]),
                job(&["/bin/bash -c python3 agent.py; true", "python3 agent.py"]),
            ),
            ("a script", pane("bash", &[]), job(&["bash ./deploy.sh"])),
            ("a script on stdin", pane("bash", &[]), job(&["bash -s"])),
            (
                "a picker in $(…) at the prompt",
                pane("zsh", &["login"]),
                job(&["-zsh", "python3 picker.py"]),
            ),
            (
                "a bash typed at zsh's prompt",
                pane("bash", &["zsh", "login"]),
                job(&["bash"]),
            ),
            ("not a shell", pane("sleep", &["zsh"]), job(&["sleep 600"])),
            (
                "a path with a space",
                pane("fish", &[]),
                job(&["/opt/my tools/fish"]),
            ),
        ];
        for (why, processes, job) in busy {
            assert!(!top_shell(&processes, Some(&job)), "{why}");
        }
        assert!(!top_shell(&pane("zsh", &[]), None), "ps failed");
        assert!(!top_shell(&Processes::default(), Some(&job(&["-zsh"]))));
    }

    #[test]
    fn the_typed_command_is_never_the_short_name() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("hemlock");
        std::fs::write(&bin, "").unwrap();
        std::os::unix::fs::symlink("hemlock", dir.path().join("hl")).unwrap();
        let args = vec!["pr".to_owned(), "a b".to_owned()];
        assert_eq!(
            typed_command(&bin, &args),
            format!("{} pr 'a b'", bin.display())
        );
    }
}

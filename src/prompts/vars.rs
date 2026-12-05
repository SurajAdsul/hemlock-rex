//! Resolving the builtin variables for a paste, and the system clipboard.
//!
//! `{{clipboard}}` reads the system clipboard. Rex's terminal method
//! `clipboard_read` only holds text a program copied with OSC 52, for about
//! a minute, which isn't what someone means by "the clipboard".

use super::template::{Builtin, Builtins};
use anyhow::{Result, bail};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// A clipboard tool's read and write commands.
struct ClipboardTool {
    read: &'static [&'static str],
    write: &'static [&'static str],
}

/// Tried in order; the first that runs wins.
const CLIPBOARD: &[ClipboardTool] = if cfg!(target_os = "macos") {
    &[ClipboardTool {
        read: &["pbpaste"],
        write: &["pbcopy"],
    }]
} else {
    &[
        ClipboardTool {
            read: &["wl-paste", "--no-newline"],
            write: &["wl-copy"],
        },
        ClipboardTool {
            read: &["xclip", "-selection", "clipboard", "-o"],
            write: &["xclip", "-selection", "clipboard"],
        },
        ClipboardTool {
            read: &["xsel", "--clipboard", "--output"],
            write: &["xsel", "--clipboard", "--input"],
        },
    ]
};

/// Values for just the builtins asked for, so the clipboard is only read
/// when a prompt uses it. Anything that can't be found resolves empty.
pub fn resolve(needed: impl IntoIterator<Item = Builtin>, cwd: Option<&Path>) -> Builtins {
    needed
        .into_iter()
        .map(|builtin| {
            let value = match builtin {
                Builtin::Cwd => cwd.map(|c| c.display().to_string()),
                Builtin::Branch => cwd.and_then(branch),
                Builtin::Clipboard => clipboard(),
                Builtin::Date => Some(jiff::ZonedDateTime::now().date().to_string()),
            };
            (builtin, value.unwrap_or_default())
        })
        .collect()
}

fn branch(cwd: &Path) -> Option<String> {
    let git = |args: &[&str]| output(Command::new("git").arg("-C").arg(cwd).args(args));
    git(&["branch", "--show-current"]).or_else(|| git(&["rev-parse", "--short", "HEAD"]))
}

fn clipboard() -> Option<String> {
    CLIPBOARD.iter().find_map(|tool| {
        let out = Command::new(tool.read[0])
            .args(&tool.read[1..])
            .output()
            .ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        })
    })
}

/// Puts `text` on the system clipboard.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    copy_with(CLIPBOARD.iter().map(|tool| tool.write), text)
}

/// Pipes `text` into the first writer that runs and succeeds. Its output is
/// discarded rather than captured: xclip and wl-copy leave a child running
/// to serve the selection, and capturing would wait for that child.
fn copy_with<'a>(writers: impl IntoIterator<Item = &'a [&'a str]>, text: &str) -> Result<()> {
    let mut tried = Vec::new();
    for argv in writers {
        tried.push(argv[0]);
        let child = Command::new(argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { continue };
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        if child.wait().is_ok_and(|status| status.success()) && written {
            return Ok(());
        }
    }
    bail!("no clipboard tool worked (tried {})", tried.join(", "))
}

/// Trimmed stdout of a command that succeeded with something to say.
fn output(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_cwd_branch_and_date_for_the_target() {
        let repo = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(["init", "-q", "-b", "feat/popup"])
            .output()
            .unwrap();
        assert!(init.status.success());

        let values = resolve(
            [Builtin::Cwd, Builtin::Branch, Builtin::Date],
            Some(repo.path()),
        );

        assert_eq!(values[&Builtin::Cwd], repo.path().display().to_string());
        assert_eq!(values[&Builtin::Branch], "feat/popup");
        let date = values[&Builtin::Date].as_bytes();
        assert!(
            date.len() == 10 && date[4] == b'-' && date[7] == b'-',
            "{:?}",
            values[&Builtin::Date]
        );
        assert!(
            !values.contains_key(&Builtin::Clipboard),
            "only what was asked for"
        );
    }

    #[test]
    fn copying_falls_through_to_the_first_tool_that_works() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("clip");
        let script = format!("cat > '{}'", out.display());
        let writers: [&[&str]; 3] = [
            &["hemlock-no-such-tool"],
            &["sh", "-c", "exit 1"],
            &["sh", "-c", &script],
        ];
        copy_with(writers, "line 1\nline 2").unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "line 1\nline 2");

        let err = copy_with([&["hemlock-no-such-tool"][..]], "x").unwrap_err();
        assert!(err.to_string().contains("hemlock-no-such-tool"), "{err}");
    }

    #[test]
    fn no_target_directory_resolves_empty() {
        let values = resolve([Builtin::Cwd, Builtin::Branch], None);
        assert_eq!(values[&Builtin::Cwd], "");
        assert_eq!(values[&Builtin::Branch], "");
    }
}

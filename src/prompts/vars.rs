//! Resolving the builtin variables for a paste.
//!
//! `{{clipboard}}` reads the system clipboard. Rex's terminal method
//! `clipboard_read` only holds text a program copied with OSC 52, for about
//! a minute, which isn't what someone means by "the clipboard".

use super::template::{Builtin, Builtins};
use std::path::Path;
use std::process::Command;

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
    let readers: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["pbpaste"]]
    } else {
        &[
            &["wl-paste", "--no-newline"],
            &["xclip", "-selection", "clipboard", "-o"],
            &["xsel", "--clipboard", "--output"],
        ]
    };
    readers.iter().find_map(|argv| {
        let out = Command::new(argv[0]).args(&argv[1..]).output().ok()?;
        out.status.success().then(|| {
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        })
    })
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
    fn no_target_directory_resolves_empty() {
        let values = resolve([Builtin::Cwd, Builtin::Branch], None);
        assert_eq!(values[&Builtin::Cwd], "");
        assert_eq!(values[&Builtin::Branch], "");
    }
}

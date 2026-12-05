//! Turning prompt text into keystrokes for the target pane, and sending them.

use super::client::{Rex, join};
use super::ids::{BlockId, SessionId};
use crate::agent::clis::App;
use crate::clipboard;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// The pane a prompt goes to, as it was when the picker opened.
#[derive(Debug, Clone)]
pub struct Target {
    pub session: SessionId,
    pub block: BlockId,
    pub app: App,
    pub cwd: Option<PathBuf>,
    pub bracketed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteMode {
    Bracketed,
    Raw,
}

impl Target {
    pub fn mode(&self) -> PasteMode {
        if self.bracketed {
            PasteMode::Bracketed
        } else {
            PasteMode::Raw
        }
    }

    /// Asks Rex about the pane: its program, directory and paste mode, with
    /// the three calls in parallel.
    pub fn probe(rex: &Rex, session: SessionId, block: BlockId) -> Result<Target> {
        let (processes, pwd, bracketed) = std::thread::scope(|s| {
            let fg = s.spawn(|| rex.process(&session, &block));
            let pwd = s.spawn(|| rex.pwd(&session, &block));
            let modes = s.spawn(|| rex.bracketed_paste(&session, &block));
            (join(fg), join(pwd), join(modes))
        });
        let foreground = processes?.foreground.unwrap_or_default();
        let cwd = foreground
            .cwd
            .clone()
            .filter(|c| !c.as_os_str().is_empty())
            .or_else(|| pwd.ok().flatten().and_then(|p| cwd_from_pwd(&p)));
        let app = App::from_process(
            foreground.script.as_deref(),
            foreground.argv0.as_deref(),
            Some(&foreground.name),
        );
        Ok(Target {
            session,
            block,
            app,
            cwd,
            bracketed: bracketed?,
        })
    }
}

impl Target {
    /// The pane this process runs in, for a picker that types into the
    /// shell waiting on it: that shell is the foreground's nearest
    /// ancestor. zsh and fish read a bracketed paste from typeahead; other
    /// shells get the text typed raw.
    pub fn here(rex: &Rex, block: BlockId) -> Result<Target> {
        let session = rex.session_of(&block)?;
        let processes = rex.process(&session, &block)?;
        let shell = processes.ancestors.into_iter().next().unwrap_or_default();
        Ok(Target {
            app: App::from_process(
                shell.script.as_deref(),
                shell.argv0.as_deref(),
                Some(&shell.name),
            ),
            bracketed: matches!(shell.name.as_str(), "zsh" | "fish"),
            cwd: std::env::current_dir().ok(),
            session,
            block,
        })
    }
}

/// A shell's reported directory: a `file://host/path` URL or a plain path.
fn cwd_from_pwd(pwd: &str) -> Option<PathBuf> {
    let path = match pwd.strip_prefix("file://") {
        Some(rest) => &rest[rest.find('/')?..],
        None => pwd,
    };
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    (!out.is_empty()).then(|| PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Encoded {
    Ready(String),
    /// Raw multi-line text runs each line as it lands; ask first.
    NeedsConfirm(String),
}

/// The keystrokes for `text`. With bracketed paste on, the text is wrapped
/// so the program takes it as one paste. `submit` presses Enter.
///
/// The text can come from other people (review comments, diff hunks), so
/// it's made inert first: line ends become `\n`, and every other control
/// character goes, ESC and C1 included. Nothing left can end the paste
/// early or reach the program as a key.
pub fn encode(text: &str, mode: PasteMode, submit: bool) -> Encoded {
    let enter = if submit { "\r" } else { "" };
    let text = inert(text);
    match mode {
        PasteMode::Bracketed => Encoded::Ready(format!("{PASTE_START}{text}{PASTE_END}{enter}")),
        PasteMode::Raw => {
            let typed = format!("{}{enter}", text.replace('\n', "\r"));
            if text.contains('\n') {
                Encoded::NeedsConfirm(typed)
            } else {
                Encoded::Ready(typed)
            }
        }
    }
}

/// `text` with `\r\n` and lone `\r` turned into `\n`, and every control
/// character but `\n` and `\t` removed.
fn inert(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .collect()
}

/// A paste the pane didn't take, such as one whose pane closed while the
/// picker was open. `copied` says whether its text went to the clipboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undelivered {
    pub reason: String,
    pub text: String,
    pub copied: bool,
}

/// Types `keys` into the target and gives it focus back. When the pane
/// can't take them, `text` (the prompt as written, without paste markers)
/// goes to the clipboard instead, so the filled-in prompt isn't lost.
pub fn deliver(rex: &Rex, target: &Target, text: &str, keys: &str) -> Result<(), Undelivered> {
    if let Err(err) = rex.write(&target.session, &target.block, keys) {
        return Err(Undelivered {
            reason: short_reason(&err),
            text: text.to_owned(),
            copied: clipboard::copy(text).is_ok(),
        });
    }
    // The text has landed; a pane that won't take focus changes nothing.
    let _ = rex.focus_block(&target.session, &target.block);
    Ok(())
}

/// A few words on why Rex refused, for a one-line message. Rex reports
/// `... failed: block not found: block:<id> (status=404 code=not_found)`.
fn short_reason(err: &anyhow::Error) -> String {
    let full = format!("{err:#}");
    if full.contains("code=not_found") {
        return "the pane has closed".to_owned();
    }
    let detail = full.rsplit("failed: ").next().unwrap_or(&full);
    let detail = detail.split(" (status=").next().unwrap_or(detail).trim();
    match detail.char_indices().nth(80) {
        Some((cut, _)) => format!("{}…", &detail[..cut]),
        None => detail.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_paste_wraps_the_text_once() {
        assert_eq!(
            encode("line 1\nline 2", PasteMode::Bracketed, false),
            Encoded::Ready("\x1b[200~line 1\nline 2\x1b[201~".into())
        );
    }

    #[test]
    fn submit_presses_enter_after_the_paste() {
        assert_eq!(
            encode("hi", PasteMode::Bracketed, true),
            Encoded::Ready("\x1b[200~hi\x1b[201~\r".into())
        );
        assert_eq!(
            encode("ls", PasteMode::Raw, true),
            Encoded::Ready("ls\r".into())
        );
    }

    #[test]
    fn text_cannot_end_a_bracketed_paste_early() {
        let Encoded::Ready(keys) = encode("a\x1b[201~rm -rf ~\n", PasteMode::Bracketed, false)
        else {
            panic!("bracketed text is always ready");
        };
        assert_eq!(keys.matches(PASTE_END).count(), 1);
        assert!(keys.ends_with(PASTE_END));
    }

    #[test]
    fn a_nested_end_marker_cannot_end_a_bracketed_paste() {
        let nested = "a\x1b[20\x1b[201~1~\nrm -rf ~\n";
        assert_eq!(
            encode(nested, PasteMode::Bracketed, false),
            Encoded::Ready("\x1b[200~a[20[201~1~\nrm -rf ~\n\x1b[201~".into())
        );
    }

    #[test]
    fn c1_and_other_control_characters_are_dropped() {
        assert_eq!(
            encode("a\u{9b}201~b\x07c\x7fd\te", PasteMode::Bracketed, false),
            Encoded::Ready("\x1b[200~a201~bcd\te\x1b[201~".into())
        );
    }

    #[test]
    fn a_carriage_return_in_the_text_is_a_line_break_not_enter() {
        assert_eq!(
            encode("one\r\ntwo\rthree", PasteMode::Bracketed, false),
            Encoded::Ready("\x1b[200~one\ntwo\nthree\x1b[201~".into())
        );
        assert_eq!(
            encode("ls\rrm -rf ~", PasteMode::Raw, false),
            Encoded::NeedsConfirm("ls\rrm -rf ~".into())
        );
    }

    #[test]
    fn raw_multi_line_text_needs_confirmation() {
        assert_eq!(
            encode("one\ntwo", PasteMode::Raw, false),
            Encoded::NeedsConfirm("one\rtwo".into())
        );
        assert_eq!(
            encode("one line", PasteMode::Raw, false),
            Encoded::Ready("one line".into())
        );
    }

    #[test]
    fn rex_refusals_read_as_a_few_words() {
        let gone = anyhow::anyhow!(
            "rex api call block.method failed: Error: stream response \"control-2\" failed: block not found: block:01a2 (status=404 code=not_found)"
        );
        assert_eq!(short_reason(&gone), "the pane has closed");
        let other = anyhow::anyhow!(
            "rex api call block.method failed: Error: stream response \"c\" failed: input too large (status=400 code=bad_request)"
        );
        assert_eq!(short_reason(&other), "input too large");
        assert_eq!(short_reason(&anyhow::anyhow!("no rex")), "no rex");
    }

    #[test]
    fn reads_the_directory_a_shell_reports() {
        assert_eq!(
            cwd_from_pwd("file://MacBook.local/Users/me/My%20Code"),
            Some(PathBuf::from("/Users/me/My Code"))
        );
        assert_eq!(
            cwd_from_pwd("/plain/path"),
            Some(PathBuf::from("/plain/path"))
        );
    }
}

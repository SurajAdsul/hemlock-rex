//! `hemlock rex tell <block> ask`: hands a request to the HemLock viewer
//! in a pane, over its control socket (the client side of
//! `view/control.rs`). ⇧⌘A runs it on the focused pane; when that pane
//! runs no viewer, the other panes in its tab are tried. The one that
//! answers is focused when it opened its box for a question; one asked a
//! question outright is left where it is, as leaf does. A viewer from
//! before questions could be asked outright can't read one: it's asked to
//! open its box instead, and the user is told to type the question there.

use super::client::Rex;
use super::ids::{BlockId, SessionId};
use crate::paths::control_dir;
use crate::view::control::{self, Request};
use anyhow::{Result, anyhow, bail};
use clap::ValueEnum;
use std::os::unix::net::UnixStream;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tell {
    /// Ask an agent about the viewer's line or selection.
    Ask,
}

impl Tell {
    fn request(self, question: Option<String>) -> Request {
        match self {
            Tell::Ask => Request::Ask(question.filter(|q| !q.trim().is_empty())),
        }
    }
}

/// What reaching one pane's viewer came to.
enum Reached {
    /// No viewer listens there.
    Nothing,
    /// The viewer answered; `focus` when it opened its box, so its pane
    /// should take the keys.
    Answered { answer: Result<()>, focus: bool },
}

/// What a user is told when an older viewer opened its box in place of
/// taking the question.
const OLD_VIEWER: &str = "that viewer runs an older HemLock, which can't take a question: \
    it opened its box instead, so type the question there (restarting hl diff updates it)";

fn reach(socket: &Path, request: &Request) -> Reached {
    if UnixStream::connect(socket).is_err() {
        return Reached::Nothing;
    }
    let answer = match control::send(socket, request) {
        Err(e) if e.is::<control::Unreadable>() && matches!(request, Request::Ask(Some(_))) => {
            let boxed = control::send(socket, &Request::Ask(None));
            let focus = boxed.is_ok();
            let answer = boxed.and(Err(anyhow!(OLD_VIEWER)));
            return Reached::Answered { answer, focus };
        }
        answer => answer,
    };
    let focus = answer.is_ok() && matches!(request, Request::Ask(None));
    Reached::Answered { answer, focus }
}

pub fn run(
    block: BlockId,
    session: Option<SessionId>,
    what: Tell,
    question: Option<String>,
) -> Result<()> {
    let dir = control_dir()?;
    let request = what.request(question);
    if let Reached::Answered { answer, .. } = reach(&control::socket_path(&dir, &block), &request) {
        return answer;
    }
    let rex = Rex::locate()?;
    let session = match session {
        Some(session) => session,
        None => rex.session_of(&block)?,
    };
    let blocks = rex.list_blocks(&session)?;
    let tab = blocks
        .iter()
        .find(|b| b.id == block)
        .and_then(|b| b.window.clone());
    for other in blocks
        .iter()
        .filter(|b| b.id != block && tab.is_some() && b.window == tab)
    {
        if let Reached::Answered { answer, focus } =
            reach(&control::socket_path(&dir, &other.id), &request)
        {
            if focus {
                rex.focus_block(&session, &other.id)?;
            }
            return answer;
        }
    }
    bail!(
        "no HemLock viewer in this tab: open hl diff first, then ⇧⌘A asks about its line or selection"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::control::Incoming;

    #[test]
    fn a_pane_without_a_viewer_is_told_from_one_that_answers() {
        let dir = tempfile::Builder::new()
            .prefix("hl")
            .tempdir_in("/tmp")
            .unwrap();
        let block: BlockId = "block:01a2474b-67cc-7298-bb41-8afb3aeefc9f"
            .parse()
            .unwrap();
        let socket = control::socket_path(dir.path(), &block);
        assert!(matches!(
            reach(&socket, &Request::Ask(None)),
            Reached::Nothing
        ));

        let _server = control::serve(socket.clone(), |incoming: Incoming| {
            let answer = match incoming.request {
                Request::Ask(_) => Err("nothing to ask about".to_owned()),
                Request::Open(_) => Ok(()),
            };
            let _ = incoming.reply.send(answer);
        })
        .unwrap();
        let Reached::Answered {
            answer: Err(err),
            focus: false,
        } = reach(&socket, &Request::Ask(None))
        else {
            panic!("the viewer answers");
        };
        assert_eq!(err.to_string(), "the viewer said: nothing to ask about");
    }

    /// A viewer from before questions: it reads only bare `"ask"`, and
    /// answers anything else as unreadable. It returns the lines it got.
    fn old_viewer(socket: &Path) -> std::sync::mpsc::Receiver<String> {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let (heard, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut writer = stream.try_clone().unwrap();
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let reply = if line == "\"ask\"" {
                        r#"{"ok":true}"#
                    } else {
                        r#"{"error":"unreadable request: unknown variant `ask`, expected `open`"}"#
                    };
                    let _ = heard.send(line);
                    let _ = writeln!(writer, "{reply}");
                }
            }
        });
        lines
    }

    #[test]
    fn an_old_viewer_asked_a_question_opens_its_box_and_the_user_is_told_to_type_it() {
        let dir = tempfile::Builder::new()
            .prefix("hl")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("old.sock");
        let lines = old_viewer(&socket);
        let Reached::Answered { answer, focus } =
            reach(&socket, &Request::Ask(Some("why?".into())))
        else {
            panic!("the viewer answers");
        };
        assert_eq!(answer.unwrap_err().to_string(), OLD_VIEWER);
        assert!(focus, "its pane takes the keys to type the question");
        let heard: Vec<String> = lines.try_iter().collect();
        assert_eq!(heard, [r#"{"ask":"why?"}"#, r#""ask""#]);
    }
}

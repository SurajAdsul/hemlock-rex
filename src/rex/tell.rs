//! `hemlock rex tell <block> ask`: hands a request to the HemLock viewer
//! in a pane, over its control socket (the client side of
//! `view/control.rs`). ⇧⌘A runs it on the focused pane; when that pane
//! runs no viewer, the other panes in its tab are tried. The one that
//! answers is focused when it opened its box for a question; one asked a
//! question outright is left where it is, as leaf does.

use super::client::Rex;
use super::ids::{BlockId, SessionId};
use crate::paths::control_dir;
use crate::view::control::{self, Request};
use anyhow::{Result, bail};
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
    Answered(Result<()>),
}

fn reach(socket: &Path, request: &Request) -> Reached {
    if UnixStream::connect(socket).is_err() {
        return Reached::Nothing;
    }
    Reached::Answered(control::send(socket, request))
}

pub fn run(
    block: BlockId,
    session: Option<SessionId>,
    what: Tell,
    question: Option<String>,
) -> Result<()> {
    let dir = control_dir()?;
    let request = what.request(question);
    let typing = matches!(request, Request::Ask(None));
    if let Reached::Answered(answer) = reach(&control::socket_path(&dir, &block), &request) {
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
        if let Reached::Answered(answer) = reach(&control::socket_path(&dir, &other.id), &request) {
            answer?;
            return if typing {
                rex.focus_block(&session, &other.id)
            } else {
                Ok(())
            };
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
        let Reached::Answered(Err(err)) = reach(&socket, &Request::Ask(None)) else {
            panic!("the viewer answers");
        };
        assert_eq!(err.to_string(), "the viewer said: nothing to ask about");
    }
}

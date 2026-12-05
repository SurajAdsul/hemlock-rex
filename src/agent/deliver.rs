//! Getting text to an agent: plan the route, then paste into a pane, start
//! an agent beside the origin, or copy to the clipboard.

use super::choice;
use super::clis::{self, App, Cli};
use super::continuity;
use super::gather::{self, Origin};
use super::rank::{self, Pane, Ranking, Target, Why};
use crate::clipboard;
use crate::paths::Dirs;
use crate::rex::client::Rex;
use crate::rex::client::panes::{ProgramState, Split, Wait};
use crate::rex::ids::{BlockId, SessionId};
use crate::rex::paste::{self, Encoded, PasteMode};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;
use std::time::Duration;

const PIN_VAR: &str = "HEMLOCK_AGENT_PANE";
const SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
/// Between the paste and its Enter, so the agent has taken the paste in.
const ENTER_AFTER: Duration = Duration::from_millis(60);

/// The pane HemLock runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Here {
    pub session: SessionId,
    pub block: BlockId,
}

/// Where the text can go, before anything is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// `HEMLOCK_AGENT_PANE` names this pane, open and not waiting on you.
    Pinned(Target),
    Ranked(Ranking),
    NotInRex,
}

/// What happened to the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Sent(Target),
    Started {
        cli: &'static Cli,
        pane: Pane,
        dir: Option<String>,
    },
    /// It became blocked after the box opened; nothing was sent.
    Waiting(Target, Wait),
    Copied(Why),
}

impl Outcome {
    /// The one-line confirmation.
    pub fn line(&self) -> String {
        match self {
            Outcome::Sent(target) => format!("Sent to {}", target.describe()),
            Outcome::Started { cli, dir, .. } => {
                let mut line = format!("Started {} beside you, already asked", cli.name);
                if let Some(dir) = dir {
                    line.push_str(" · ");
                    line.push_str(dir);
                }
                line
            }
            Outcome::Waiting(target, wait) => {
                format!("{}, so nothing was sent", target.waiting_line(*wait))
            }
            Outcome::Copied(why) => format!("{why}, so the text was copied to the clipboard"),
        }
    }

    /// The pane to jump to, if the text went to one.
    pub fn pane(&self) -> Option<&Pane> {
        match self {
            Outcome::Sent(target) | Outcome::Waiting(target, _) => Some(&target.pane),
            Outcome::Started { pane, .. } => Some(pane),
            Outcome::Copied(_) => None,
        }
    }
}

/// Everything a send needs once planned: shared with the send box's
/// background work, so it holds no mutable state.
pub struct Router {
    rex: Option<Rex>,
    dirs: Dirs,
    origin: Origin,
    here: Option<Here>,
    pub chosen: Option<&'static Cli>,
}

impl Router {
    /// Gathers and ranks the candidates (or reads the pin) for `origin`.
    pub fn prepare(origin: Origin) -> Result<(Router, Plan)> {
        let dirs = Dirs::from_env()?;
        let chosen = choice::chosen(&dirs)?.map(|(cli, _)| cli);
        let pin = std::env::var(PIN_VAR).ok().filter(|p| !p.trim().is_empty());
        let mut router = Router {
            rex: Rex::locate().ok(),
            dirs,
            origin,
            here: None,
            chosen,
        };
        let (Some(rex), true) = (&router.rex, router.origin.block.is_some() || pin.is_some())
        else {
            return Ok((router, Plan::NotInRex));
        };
        if let Some(pin) = pin {
            let (target, here) = pinned(rex, pin.trim(), router.origin.block.as_ref())?;
            router.here = here;
            return Ok((router, Plan::Pinned(target)));
        }
        let block = router.origin.block.clone().context("in Rex")?;
        let gathered = gather::gather(rex, &router.origin, &block)?;
        let keys = continuity::keys(&router.origin, &gathered.session);
        let last = continuity::target(
            &router.dirs.state,
            &keys,
            &router.origin,
            &gathered.candidates,
        );
        let ranking = rank::rank(gathered.candidates, last.as_ref(), router.chosen);
        router.here = Some(Here {
            session: gathered.session,
            block,
        });
        Ok((router, Plan::Ranked(ranking)))
    }

    fn rex(&self) -> Result<&Rex> {
        self.rex.as_ref().context("couldn't find the rex CLI")
    }

    /// Pastes `text` into the target and presses Enter, unless it has
    /// started waiting on you since it was ranked.
    pub fn send(&self, target: &Target, text: &str) -> Result<Outcome> {
        let rex = self.rex()?;
        let (session, block) = (&target.pane.session, &target.pane.block);
        if let Some(ProgramState::Blocked(wait)) =
            rex.program_status(session, block)?.map(|s| s.state)
        {
            return Ok(Outcome::Waiting(target.clone(), wait));
        }
        let Encoded::Ready(keys) = paste::encode(text, PasteMode::Bracketed, false) else {
            bail!("a bracketed paste never needs confirming");
        };
        rex.write(session, block, &keys)?;
        std::thread::sleep(ENTER_AFTER);
        rex.write(session, block, "\r")?;
        self.remember(block)?;
        Ok(Outcome::Sent(target.clone()))
    }

    /// Starts `cli` in a split right of the origin pane, in the repo's top
    /// folder, with `text` as its first message. Copies to the clipboard
    /// when it can't.
    pub fn start(&self, cli: &'static Cli, text: &str) -> Result<Outcome> {
        match self.try_start(cli, text) {
            Ok(outcome) => Ok(outcome),
            Err(err) => self.copy(Why::StartFailed(format!("{err:#}")), text),
        }
    }

    fn try_start(&self, cli: &'static Cli, text: &str) -> Result<Outcome> {
        let rex = self.rex()?;
        let here = self.here.as_ref().context("HemLock isn't in a Rex pane")?;
        let path = clis::search_path();
        let exe = cli
            .find(&path)
            .with_context(|| format!("{} isn't installed", cli.name))?;
        let argv = cli
            .start_argv(&exe, text)
            .with_context(|| format!("HemLock can't start {}", cli.name))?;
        let joined = std::env::join_paths(&path).context("joining PATH")?;
        let mut command = vec![
            "/usr/bin/env".to_owned(),
            format!("PATH={}", joined.to_string_lossy()),
        ];
        command.extend(argv);
        let dir = self
            .origin
            .repo
            .as_ref()
            .map_or(&self.origin.cwd, |r| &r.toplevel);
        let layout = json!({ "block": {
            "flavor": SHELL_FLAVOR,
            "label": cli.name,
            "options": { "command": command, "cwd": dir },
        }});
        let block = rex.new_split(&here.session, &here.block, Split::Right, layout, false)?;
        self.remember(&block)?;
        Ok(Outcome::Started {
            cli,
            pane: Pane {
                session: here.session.clone(),
                session_label: String::new(),
                block,
                tab: 0,
            },
            dir: dir.file_name().map(|n| n.to_string_lossy().into_owned()),
        })
    }

    pub fn copy(&self, why: Why, text: &str) -> Result<Outcome> {
        clipboard::copy(text)
            .map_err(|err| anyhow!("{why}, and copying to the clipboard failed: {err:#}"))?;
        Ok(Outcome::Copied(why))
    }

    /// Makes `cli` the chosen CLI, as answering "which agent?" does.
    pub fn choose(&self, cli: &Cli) -> Result<()> {
        choice::set(&self.dirs, cli)
    }

    pub fn focus(&self, pane: &Pane) -> Result<()> {
        self.rex()?.focus_block(&pane.session, &pane.block)
    }

    fn remember(&self, block: &BlockId) -> Result<()> {
        let Some(here) = &self.here else {
            return Ok(());
        };
        let keys = continuity::keys(&self.origin, &here.session);
        continuity::record(
            &self.dirs.state,
            &keys,
            block,
            jiff::Timestamp::now().as_second(),
        )
    }
}

/// The pane `HEMLOCK_AGENT_PANE` names (a block id or its end), if it's
/// open and not waiting on you; also the origin pane's session, if any.
fn pinned(rex: &Rex, pin: &str, origin: Option<&BlockId>) -> Result<(Target, Option<Here>)> {
    let sessions = gather::list_everything(rex)?;
    let mut found = sessions.iter().flat_map(|(session, blocks)| {
        blocks
            .iter()
            .filter(|b| b.id.as_str() == pin || b.id.as_str().ends_with(pin))
            .map(move |b| (session, b))
    });
    let (session, block) = found
        .next()
        .with_context(|| format!("{PIN_VAR}={pin} names no open pane, so nothing was sent"))?;
    if found.next().is_some() {
        bail!("{PIN_VAR}={pin} matches more than one pane; give more of its id");
    }
    let here = origin.and_then(|origin| {
        sessions
            .iter()
            .find(|(_, blocks)| blocks.iter().any(|b| &b.id == origin))
            .map(|(s, _)| Here {
                session: s.id.clone(),
                block: origin.clone(),
            })
    });
    let processes = rex.process(&session.id, &block.id)?;
    let fg = processes.foreground.unwrap_or_default();
    let name = App::from_process(fg.script.as_deref(), fg.argv0.as_deref(), Some(&fg.name))
        .label()
        .to_owned();
    let tab = rex
        .inspect_session(&session.id)?
        .windows
        .iter()
        .position(|w| Some(&w.window) == block.window.as_ref())
        .map_or(0, |i| i + 1);
    let target = Target {
        pane: Pane {
            session: session.id.clone(),
            session_label: session.label.clone(),
            block: block.id.clone(),
            tab,
        },
        name,
        whereabouts: format!("tab {tab} of {}", session.label),
        dir: None,
    };
    if let Some(ProgramState::Blocked(wait)) =
        rex.program_status(&session.id, &block.id)?.map(|s| s.state)
    {
        bail!(
            "{}; {PIN_VAR} pins it, so nothing was sent",
            target.waiting_line(wait)
        );
    }
    Ok((target, here))
}

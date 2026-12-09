//! Getting text to an agent: plan the route, then paste into a pane, start
//! an agent beside the origin, or copy to the clipboard.

use super::choice;
use super::clis::{self, Cli};
use super::continuity;
use super::gather::{self, Origin};
use super::rank::{self, Pane, Ranking, Route, Target, Why};
use crate::clipboard;
use crate::paths::Dirs;
use crate::rex::client::Rex;
use crate::rex::client::panes::{ProgramState, Split, Wait};
use crate::rex::ids::{BlockId, SessionId};
use crate::rex::paste::{self, Encoded, PasteMode};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;
use std::path::Path;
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

impl Plan {
    /// Whether HemLock can't pick where the text goes, so a person must:
    /// agent panes tie, or there's none and no CLI is chosen to start.
    pub fn needs_pick(&self) -> bool {
        matches!(self, Plan::Ranked(ranking)
            if matches!(ranking.route, Route::Choose(_) | Route::Start(None)))
    }
}

/// Where a send from a screen stands once planned.
pub enum Delivery {
    /// Sent, started or copied; or why not.
    Done(Result<Outcome, String>),
    /// HemLock can't pick for the user ([`Plan::needs_pick`]): the send
    /// box asks, with this plan.
    Pick(Box<Router>, Plan),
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
    /// Its agent quit after the box opened; nothing was sent.
    Gone(Target),
    /// Pasted, but before Enter the agent began waiting on you (`Some`) or
    /// quit (`None`), so the text sits there unsent.
    Unsent(Target, Option<Wait>),
    Copied(Why),
    /// The send box closed before an agent was picked, as asked; nothing
    /// was sent or copied.
    Cancelled,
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
            Outcome::Gone(target) => format!("{}, so nothing was sent", target.gone_line()),
            Outcome::Unsent(target, wait) => {
                let why = match wait {
                    Some(wait) => target.waiting_line(*wait),
                    None => target.gone_line(),
                };
                format!("{why}, so the text was pasted but Enter wasn't pressed")
            }
            Outcome::Copied(why) => format!("{why}, so the text was copied to the clipboard"),
            Outcome::Cancelled => "No agent was picked, so nothing was sent".to_owned(),
        }
    }

    /// The pane to jump to, if the text went to one.
    pub fn pane(&self) -> Option<&Pane> {
        match self {
            Outcome::Sent(target)
            | Outcome::Waiting(target, _)
            | Outcome::Gone(target)
            | Outcome::Unsent(target, _) => Some(&target.pane),
            Outcome::Started { pane, .. } => Some(pane),
            Outcome::Copied(_) | Outcome::Cancelled => None,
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
}

impl Router {
    /// Gathers and ranks the candidates (or reads the pin) for `origin`,
    /// with HemLock's state in `dirs`.
    pub fn prepare(origin: Origin, dirs: Dirs) -> Result<(Router, Plan)> {
        let chosen = choice::chosen(&dirs)?.map(|(cli, _)| cli);
        let pin = std::env::var(PIN_VAR).ok().filter(|p| !p.trim().is_empty());
        let mut router = Router {
            rex: Rex::locate().ok(),
            dirs,
            origin,
            here: None,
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
        let gathered = gather::gather(rex, &router.origin, &block, chosen)?;
        let keys = continuity::keys(&router.origin, &gathered.session);
        let last = continuity::target(
            &router.dirs.state,
            &keys,
            &router.origin,
            &gathered.candidates,
        );
        let ranking = rank::rank(gathered.candidates, last.as_ref(), chosen);
        router.here = Some(Here {
            session: gathered.session,
            block,
        });
        Ok((router, Plan::Ranked(ranking)))
    }

    /// Sends `text` where `plan` leads without asking anyone: the pinned
    /// pane, the agent pane ranked first (the first of a tie), or a new
    /// agent beside the origin when one was chosen; otherwise it copies.
    /// An agent waiting on you gets nothing.
    pub fn unasked(&self, plan: &Plan, text: &str) -> Result<Outcome> {
        let ranking = match plan {
            Plan::NotInRex => return self.copy(Why::NotInRex, text),
            Plan::Pinned(target) => return self.send(target, text),
            Plan::Ranked(ranking) => ranking,
        };
        match &ranking.route {
            Route::Send(c) => self.send(&c.target(), text),
            Route::Choose(tied) => self.send(&tied[0].target(), text),
            Route::Waiting(c) => Ok(Outcome::Waiting(
                c.target(),
                c.waiting().context("a waiting route's pane is blocked")?,
            )),
            Route::Start(Some(cli)) => self.start(cli, text),
            Route::Start(None) => self.copy(Why::NoCliChosen, text),
            Route::Clipboard(why) => self.copy(why.clone(), text),
        }
    }

    /// Sends `text` as [`Router::unasked`] does where HemLock can pick
    /// the agent, and leaves the pick to the user where it can't.
    pub fn deliver(self, plan: Plan, text: &str) -> Delivery {
        if plan.needs_pick() {
            return Delivery::Pick(Box::new(self), plan);
        }
        Delivery::Done(self.unasked(&plan, text).map_err(|err| format!("{err:#}")))
    }

    /// A router with no Rex to reach, for tests that plan by hand.
    #[cfg(test)]
    pub fn offline(origin: Origin, dirs: Dirs) -> Router {
        Router {
            rex: None,
            dirs,
            origin,
            here: None,
        }
    }

    fn rex(&self) -> Result<&Rex> {
        self.rex.as_ref().context("couldn't find the rex CLI")
    }

    /// Pastes `text` into the target and presses Enter, while the agent it
    /// was ranked for still runs there and doesn't wait on you. Both are
    /// read again right before the paste and right before the Enter: a pane
    /// whose agent quit is back at a shell, which would run the text.
    pub fn send(&self, target: &Target, text: &str) -> Result<Outcome> {
        let rex = self.rex()?;
        let (session, block) = (&target.pane.session, &target.pane.block);
        match agent_state(rex, target)? {
            Ready::Yes => {}
            Ready::Gone => return Ok(Outcome::Gone(target.clone())),
            Ready::Waiting(wait) => return Ok(Outcome::Waiting(target.clone(), wait)),
        }
        let Encoded::Ready(keys) = paste::encode(text, PasteMode::Bracketed, false) else {
            bail!("a bracketed paste never needs confirming");
        };
        rex.write(session, block, &keys)?;
        std::thread::sleep(ENTER_AFTER);
        match agent_state(rex, target)? {
            Ready::Yes => {}
            Ready::Gone => return Ok(Outcome::Unsent(target.clone(), None)),
            Ready::Waiting(wait) => return Ok(Outcome::Unsent(target.clone(), Some(wait))),
        }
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
        let (dir, label) = start_dir(&self.origin);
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
            dir: label,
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
        let near = self.here.as_ref().map(|h| &h.block);
        self.rex()?.show_block(&pane.session, &pane.block, near)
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

/// Where an agent started for the text runs, and how the confirmation
/// names it: the top folder of the repo the text is about, else the
/// directory. A PR whose repo isn't here starts in the directory, and the
/// label says so.
fn start_dir(origin: &Origin) -> (&Path, Option<String>) {
    let dir = origin.subject_repo().map_or(&origin.cwd, |r| &r.toplevel);
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    let label = match &origin.pr {
        Some(pr) if origin.subject_repo().is_none() => Some(format!(
            "{}, not a clone of {}",
            name.unwrap_or_else(|| dir.display().to_string()),
            pr.item.repo
        )),
        _ => name,
    };
    (dir, label)
}

/// Whether the target's agent can take text now.
enum Ready {
    Yes,
    /// The agent it was ranked for no longer runs in the pane.
    Gone,
    Waiting(Wait),
}

fn agent_state(rex: &Rex, target: &Target) -> Result<Ready> {
    let agent = gather::agent_in(rex, &target.pane.session, &target.pane.block)?;
    Ok(ready(agent, target))
}

/// `agent` is what runs in the target's pane now.
fn ready(agent: Option<gather::Detected>, target: &Target) -> Ready {
    match agent {
        Some(agent) if agent.cli.name == target.name => match agent.status.map(|s| s.state) {
            Some(ProgramState::Blocked(wait)) => Ready::Waiting(wait),
            _ => Ready::Yes,
        },
        _ => Ready::Gone,
    }
}

/// The pane `HEMLOCK_AGENT_PANE` names (a block id or its end), if it's
/// open, runs an agent and isn't waiting on you; also the origin pane's
/// session, if any.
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
    let Some(agent) = gather::agent_in(rex, &session.id, &block.id)? else {
        bail!("{PIN_VAR}={pin} names a pane that runs no agent CLI, so nothing was sent");
    };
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
        name: agent.cli.name.to_owned(),
        whereabouts: format!("tab {tab} of {}", session.label),
        dir: None,
    };
    if let Some(ProgramState::Blocked(wait)) = agent.status.map(|s| s.state) {
        bail!(
            "{}; {PIN_VAR} pins it, so nothing was sent",
            target.waiting_line(wait)
        );
    }
    Ok((target, here))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::ItemRef;
    use crate::git::RepoLoc;
    use crate::rex::client::panes::ProgramStatus;
    use gather::PrOrigin;

    fn target() -> Target {
        Target {
            pane: Pane {
                session: "session:s".parse().unwrap(),
                session_label: "work".into(),
                block: "block:b".parse().unwrap(),
                tab: 2,
            },
            name: "claude".into(),
            whereabouts: "tab 2".into(),
            dir: None,
        }
    }

    fn agent(cli: &str, state: Option<ProgramState>) -> Option<gather::Detected> {
        Some(gather::Detected {
            cli: clis::named(cli).unwrap(),
            cwd: None,
            status: state.map(|state| ProgramStatus {
                app: None,
                state,
                updated_at: "2026-12-05T10:00:00Z".parse().unwrap(),
                msg: None,
                owner: None,
            }),
        })
    }

    #[test]
    fn text_goes_only_to_the_ranked_agent_while_it_runs_and_doesnt_wait() {
        let t = target();
        assert!(matches!(
            ready(agent("claude", Some(ProgramState::Idle)), &t),
            Ready::Yes
        ));
        assert!(matches!(ready(agent("claude", None), &t), Ready::Yes));
        assert!(matches!(
            ready(
                agent("claude", Some(ProgramState::Blocked(Wait::Question))),
                &t
            ),
            Ready::Waiting(Wait::Question)
        ));
        assert!(matches!(ready(None, &t), Ready::Gone));
        assert!(matches!(
            ready(agent("codex", Some(ProgramState::Idle)), &t),
            Ready::Gone
        ));
    }

    #[test]
    fn a_prs_agent_starts_in_its_repo_never_in_an_unrelated_one() {
        let loc = |top: &str, repo: &str| RepoLoc {
            toplevel: top.into(),
            common_dir: format!("{top}/.git").into(),
            branch: Some("main".into()),
            repo: Some(repo.parse().unwrap()),
        };
        let pr = Some(PrOrigin {
            item: ItemRef {
                repo: "me/web".parse().unwrap(),
                number: 4,
            },
            head: "fix-x".into(),
        });
        let origin = |repo: Option<RepoLoc>, pr: Option<PrOrigin>| Origin {
            cwd: "/w/api/src".into(),
            repo,
            pr,
            block: None,
        };
        let own = |o: &Origin| {
            let (dir, label) = start_dir(o);
            (dir.to_path_buf(), label)
        };
        assert_eq!(
            own(&origin(Some(loc("/w/web", "me/web")), pr.clone())),
            ("/w/web".into(), Some("web".into()))
        );
        assert_eq!(
            own(&origin(Some(loc("/w/api", "me/api")), pr.clone())),
            (
                "/w/api/src".into(),
                Some("src, not a clone of me/web".into())
            )
        );
        assert_eq!(
            own(&origin(Some(loc("/w/api", "me/api")), None)),
            ("/w/api".into(), Some("api".into()))
        );
    }

    #[test]
    fn an_unsent_paste_says_why_enter_wasnt_pressed() {
        let t = target();
        assert_eq!(
            Outcome::Gone(t.clone()).line(),
            "claude in tab 2 is no longer running, so nothing was sent"
        );
        assert_eq!(
            Outcome::Unsent(t.clone(), None).line(),
            "claude in tab 2 is no longer running, so the text was pasted but Enter wasn't pressed"
        );
        assert_eq!(
            Outcome::Unsent(t, Some(Wait::Permission)).line(),
            "claude in tab 2 is waiting for your permission, so the text was pasted but Enter wasn't pressed"
        );
    }

    #[test]
    fn a_tie_is_left_for_the_user_to_pick_and_a_clear_winner_is_sent_to() {
        use crate::agent::rank::{RepoMatch, rank};
        use crate::agent::sendbox::tests::cand;
        let dir = std::env::temp_dir();
        let router = || {
            let origin = Origin {
                cwd: dir.clone(),
                repo: None,
                pr: None,
                block: None,
            };
            Router::offline(origin, Dirs::under(&dir))
        };
        let tie = Plan::Ranked(rank(
            vec![
                cand("a", RepoMatch::SameRepo, ProgramState::Idle),
                cand("b", RepoMatch::SameRepo, ProgramState::Idle),
            ],
            None,
            None,
        ));
        assert!(matches!(router().deliver(tie, "x"), Delivery::Pick(..)));
        let clear = Plan::Ranked(rank(
            vec![
                cand("a", RepoMatch::SameWorktree, ProgramState::Idle),
                cand("b", RepoMatch::Unrelated, ProgramState::Idle),
            ],
            None,
            None,
        ));
        assert!(
            matches!(router().deliver(clear, "x"), Delivery::Done(Err(e)) if e == "couldn't find the rex CLI"),
            "sent to the winner, which this router can't reach"
        );
    }
}

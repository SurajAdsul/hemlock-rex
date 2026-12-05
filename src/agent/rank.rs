//! Which agent pane gets a send or an ask (decision 9), as a pure function
//! of the candidates, the continuity target and the chosen CLI.

use super::clis::Cli;
use crate::rex::client::panes::{ProgramState, Wait};
use crate::rex::ids::{BlockId, SessionId};
use std::cmp::Reverse;

/// How a pane's directory relates to the origin. Later is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoMatch {
    Unrelated,
    /// The same GitHub repo by remote, in another clone.
    SameRemote,
    /// Another worktree of the same repo (same git common dir).
    SameRepo,
    /// The origin's worktree, or on the PR's head branch.
    SameWorktree,
}

/// Where a pane is, seen from the origin. Later is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    OtherSession,
    SameSession,
    SameTab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    pub session: SessionId,
    pub session_label: String,
    pub block: BlockId,
    /// Its tab's position in the session, from 1.
    pub tab: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub pane: Pane,
    pub cli: &'static Cli,
    /// `None` for a CLI that reports no status to Rex.
    pub state: Option<ProgramState>,
    pub updated: Option<jiff::Timestamp>,
    /// Such as `web (feature-x)`: the repo and branch, or the directory.
    pub dir: Option<String>,
    pub repo_match: RepoMatch,
    pub place: Place,
}

impl Candidate {
    /// Set when the pane waits on you; nothing is ever pasted into it.
    pub fn waiting(&self) -> Option<Wait> {
        match self.state {
            Some(ProgramState::Blocked(wait)) => Some(wait),
            _ => None,
        }
    }

    /// The pane as delivery and the confirmation line name it.
    pub fn target(&self) -> Target {
        Target {
            pane: self.pane.clone(),
            name: self.cli.name.to_owned(),
            whereabouts: match self.place {
                Place::OtherSession => {
                    format!("tab {} of {}", self.pane.tab, self.pane.session_label)
                }
                _ => format!("tab {}", self.pane.tab),
            },
            dir: self.dir.clone(),
        }
    }

    /// `claude in tab 2 is waiting for your answer`, for a blocked pane.
    pub fn waiting_line(&self) -> Option<String> {
        Some(self.target().waiting_line(self.waiting()?))
    }

    fn readiness(&self) -> Readiness {
        match self.state {
            Some(ProgramState::Idle | ProgramState::Done) => Readiness::Ready,
            Some(ProgramState::Blocked(_)) => Readiness::Blocked,
            _ => Readiness::Busy,
        }
    }
}

/// A pane text can go to: a ranked candidate, or the pinned pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub pane: Pane,
    /// The agent CLI, or the pinned pane's program.
    pub name: String,
    /// `tab 2`, or `tab 1 of api` for another session's pane.
    pub whereabouts: String,
    pub dir: Option<String>,
}

impl Target {
    /// `claude · tab 2 · web (feature-x)`.
    pub fn describe(&self) -> String {
        let mut parts = vec![self.name.clone(), self.whereabouts.clone()];
        parts.extend(self.dir.clone());
        parts.join(" · ")
    }

    pub fn waiting_line(&self, wait: Wait) -> String {
        let what = match wait {
            Wait::Question => "waiting for your answer",
            Wait::Permission => "waiting for your permission",
            Wait::Auth => "waiting for you to sign in",
            Wait::Unknown => "waiting on you",
        };
        format!("{} in {} is {what}", self.name, self.whereabouts)
    }

    /// `claude in tab 2 is no longer running`.
    pub fn gone_line(&self) -> String {
        format!("{} in {} is no longer running", self.name, self.whereabouts)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Readiness {
    Blocked,
    /// Working, erroring, or reporting nothing: the text queues.
    Busy,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Send(Candidate),
    /// A real tie on continuity, repo and place; best first.
    Choose(Vec<Candidate>),
    /// The pane that would have won waits on you.
    Waiting(Candidate),
    /// No candidate: start this CLI beside the origin, or ask which one
    /// when none is chosen.
    Start(Option<&'static Cli>),
    Clipboard(Why),
}

/// Why text went to the clipboard instead of an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// The chosen CLI has no pane and HemLock can't start it.
    CantStart(&'static Cli),
    NotInRex,
    /// No CLI is chosen and none could be asked for.
    NoCliChosen,
    NoCliInstalled,
    StartFailed(String),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::CantStart(cli) => write!(
                f,
                "no {0} pane is open, and HemLock can't start {0}; open it first",
                cli.name
            ),
            Why::NotInRex => f.write_str("this isn't running in Rex, so there's no agent pane"),
            Why::NoCliChosen => f.write_str(
                "no agent pane is open and no agent CLI is chosen; choose one with `hl agents`",
            ),
            Why::NoCliInstalled => f.write_str(
                "no agent pane is open, and no agent CLI HemLock can start is installed",
            ),
            Why::StartFailed(err) => write!(f, "couldn't start an agent: {err}"),
        }
    }
}

/// The candidates best first (blocked ones kept in place, for cycling
/// through), and where the text goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranking {
    pub candidates: Vec<Candidate>,
    pub route: Route,
}

/// Decision 9: drop panes not running the chosen CLI and other sessions'
/// panes with no repo match; order by continuity, repo match, place,
/// readiness and recency. A blocked pane never receives text: if it would
/// have won, the route says so.
pub fn rank(
    candidates: Vec<Candidate>,
    continuity: Option<&BlockId>,
    chosen: Option<&'static Cli>,
) -> Ranking {
    let mut candidates: Vec<Candidate> = candidates
        .into_iter()
        .filter(|c| chosen.is_none_or(|cli| c.cli == cli))
        .filter(|c| c.place != Place::OtherSession || c.repo_match != RepoMatch::Unrelated)
        .collect();
    let tier = |c: &Candidate| (Some(&c.pane.block) == continuity, c.repo_match, c.place);
    candidates.sort_by_key(|c| Reverse((tier(c), c.readiness(), c.updated)));

    let route = match candidates.first() {
        None => match chosen {
            Some(cli) if cli.start.is_none() => Route::Clipboard(Why::CantStart(cli)),
            _ => Route::Start(chosen),
        },
        Some(best) if best.waiting().is_some() => Route::Waiting(best.clone()),
        Some(best) => {
            let tied: Vec<Candidate> = candidates
                .iter()
                .filter(|c| tier(c) == tier(best) && c.waiting().is_none())
                .cloned()
                .collect();
            if tied.len() > 1 {
                Route::Choose(tied)
            } else {
                Route::Send(best.clone())
            }
        }
    };
    Ranking { candidates, route }
}

#[cfg(test)]
mod tests {
    use super::super::clis::named;
    use super::*;
    use ProgramState::{Blocked, Done, Error, Idle, Working};
    use RepoMatch::{SameRemote, SameRepo, SameWorktree, Unrelated};

    fn cand(block: &str, repo_match: RepoMatch, place: Place, state: ProgramState) -> Candidate {
        Candidate {
            pane: Pane {
                session: "session:s".parse().unwrap(),
                session_label: "work".into(),
                block: format!("block:{block}").parse().unwrap(),
                tab: 1,
            },
            cli: named("claude").unwrap(),
            state: Some(state),
            updated: Some("2026-12-05T10:00:00Z".parse().unwrap()),
            dir: None,
            repo_match,
            place,
        }
    }

    fn at(mut c: Candidate, time: &str) -> Candidate {
        c.updated = Some(time.parse().unwrap());
        c
    }

    fn running(mut c: Candidate, cli: &str) -> Candidate {
        c.cli = named(cli).unwrap();
        c
    }

    fn block(s: &str) -> BlockId {
        format!("block:{s}").parse().unwrap()
    }

    /// The route, with candidates named by their block suffix.
    #[derive(Debug, PartialEq, Eq)]
    enum R {
        Send(String),
        Choose(Vec<String>),
        Waiting(String),
        Start(Option<&'static str>),
        Clipboard(Why),
    }

    fn name(c: &Candidate) -> String {
        c.pane
            .block
            .as_str()
            .trim_start_matches("block:")
            .to_owned()
    }

    fn route(cands: Vec<Candidate>, continuity: Option<&str>, chosen: Option<&str>) -> R {
        let continuity = continuity.map(block);
        let chosen = chosen.map(|n| named(n).unwrap());
        match rank(cands, continuity.as_ref(), chosen).route {
            Route::Send(c) => R::Send(name(&c)),
            Route::Choose(cs) => R::Choose(cs.iter().map(name).collect()),
            Route::Waiting(c) => R::Waiting(name(&c)),
            Route::Start(cli) => R::Start(cli.map(|c| c.name)),
            Route::Clipboard(why) => R::Clipboard(why),
        }
    }

    #[test]
    fn the_origins_repo_beats_a_nearer_pane_in_another_repo() {
        let cases = [
            (
                vec![
                    cand("b-same-tab", Unrelated, Place::SameTab, Idle),
                    cand("a-other-tab", SameWorktree, Place::SameSession, Idle),
                ],
                R::Send("a-other-tab".into()),
            ),
            (
                vec![
                    cand("remote", SameRemote, Place::SameTab, Idle),
                    cand("repo", SameRepo, Place::SameSession, Working),
                ],
                R::Send("repo".into()),
            ),
            (
                vec![
                    cand("worktree", SameWorktree, Place::SameSession, Working),
                    cand("repo", SameRepo, Place::SameTab, Idle),
                ],
                R::Send("worktree".into()),
            ),
            (
                vec![
                    cand("unrelated", Unrelated, Place::SameTab, Idle),
                    cand("remote", SameRemote, Place::SameSession, Working),
                ],
                R::Send("remote".into()),
            ),
        ];
        for (cands, want) in cases {
            assert_eq!(route(cands, None, None), want);
        }
    }

    #[test]
    fn with_the_same_repo_match_the_nearer_place_wins() {
        let cases = [
            (Place::SameTab, Place::SameSession),
            (Place::SameSession, Place::OtherSession),
            (Place::SameTab, Place::OtherSession),
        ];
        for (near, far) in cases {
            let cands = vec![
                cand("far", SameRepo, far, Idle),
                cand("near", SameRepo, near, Working),
            ];
            assert_eq!(
                route(cands, None, None),
                R::Send("near".into()),
                "{near:?} {far:?}"
            );
        }
    }

    #[test]
    fn continuity_beats_repo_match_and_place() {
        let cands = vec![
            cand("best-by-rank", SameWorktree, Place::SameTab, Idle),
            cand("last-used", SameRepo, Place::SameSession, Working),
        ];
        assert_eq!(
            route(cands.clone(), Some("last-used"), None),
            R::Send("last-used".into())
        );
        assert_eq!(
            route(cands.clone(), Some("closed"), None),
            R::Send("best-by-rank".into())
        );
        assert_eq!(route(cands, None, None), R::Send("best-by-rank".into()));
    }

    #[test]
    fn a_tie_on_continuity_repo_and_place_is_a_choice_ordered_by_readiness_then_recency() {
        let cands = vec![
            at(
                cand("old-idle", SameRepo, Place::SameTab, Idle),
                "2026-12-05T09:00:00Z",
            ),
            at(
                cand("working", SameRepo, Place::SameTab, Working),
                "2026-12-05T11:00:00Z",
            ),
            at(
                cand("new-done", SameRepo, Place::SameTab, Done),
                "2026-12-05T10:00:00Z",
            ),
            cand("other-repo", Unrelated, Place::SameTab, Idle),
        ];
        assert_eq!(
            route(cands, None, None),
            R::Choose(vec!["new-done".into(), "old-idle".into(), "working".into()])
        );
    }

    #[test]
    fn readiness_and_recency_never_break_a_tie_alone() {
        let cands = vec![
            cand("idle", SameWorktree, Place::SameTab, Idle),
            cand("working", SameWorktree, Place::SameTab, Working),
        ];
        assert_eq!(
            route(cands, None, None),
            R::Choose(vec!["idle".into(), "working".into()])
        );
        let errored = vec![
            cand("error", SameWorktree, Place::SameTab, Error),
            cand("idle", SameWorktree, Place::SameTab, Idle),
        ];
        assert_eq!(
            route(errored, None, None),
            R::Choose(vec!["idle".into(), "error".into()])
        );
    }

    #[test]
    fn a_blocked_pane_never_receives_text_and_is_reported_when_it_would_have_won() {
        let perm = Blocked(Wait::Permission);
        let cases = [
            (
                vec![
                    cand("blocked", SameWorktree, Place::SameSession, perm.clone()),
                    cand("other", Unrelated, Place::SameTab, Idle),
                ],
                None,
                R::Waiting("blocked".into()),
            ),
            (
                vec![
                    cand("blocked", SameRepo, Place::SameTab, perm.clone()),
                    cand("ready", SameRepo, Place::SameTab, Working),
                ],
                None,
                R::Send("ready".into()),
            ),
            (
                vec![
                    cand("blocked", Unrelated, Place::SameTab, perm.clone()),
                    cand("ready", SameRepo, Place::SameSession, Idle),
                ],
                None,
                R::Send("ready".into()),
            ),
            (
                vec![
                    cand(
                        "last-used",
                        SameRepo,
                        Place::SameSession,
                        Blocked(Wait::Question),
                    ),
                    cand("ready", SameWorktree, Place::SameTab, Idle),
                ],
                Some("last-used"),
                R::Waiting("last-used".into()),
            ),
            (
                vec![cand(
                    "only",
                    Unrelated,
                    Place::SameSession,
                    Blocked(Wait::Unknown),
                )],
                None,
                R::Waiting("only".into()),
            ),
        ];
        for (cands, continuity, want) in cases {
            assert_eq!(route(cands, continuity, None), want);
        }
    }

    #[test]
    fn blocked_panes_stay_in_the_order_for_cycling() {
        let ranking = rank(
            vec![
                cand("ready", Unrelated, Place::SameTab, Idle),
                cand("blocked", SameRepo, Place::SameTab, Blocked(Wait::Auth)),
            ],
            None,
            None,
        );
        let order: Vec<_> = ranking.candidates.iter().map(name).collect();
        assert_eq!(order, ["blocked", "ready"]);
    }

    #[test]
    fn another_sessions_pane_counts_only_with_a_repo_match() {
        let cands = vec![
            cand("unrelated", Unrelated, Place::OtherSession, Idle),
            cand("remote", SameRemote, Place::OtherSession, Idle),
        ];
        assert_eq!(route(cands, None, None), R::Send("remote".into()));
        let lone = vec![cand("unrelated", Unrelated, Place::OtherSession, Idle)];
        assert_eq!(route(lone, Some("unrelated"), None), R::Start(None));
    }

    #[test]
    fn the_chosen_cli_filters_and_decides_what_starts() {
        let codex = running(cand("codex", SameWorktree, Place::SameTab, Idle), "codex");
        let claude = cand("claude", Unrelated, Place::SameSession, Working);
        let both = vec![codex.clone(), claude];
        assert_eq!(
            route(both.clone(), None, Some("claude")),
            R::Send("claude".into())
        );
        assert_eq!(route(both.clone(), None, None), R::Send("codex".into()));
        assert_eq!(
            route(vec![codex.clone()], None, Some("claude")),
            R::Start(Some("claude"))
        );
        assert_eq!(
            route(vec![codex], None, Some("aider")),
            R::Clipboard(Why::CantStart(named("aider").unwrap()))
        );
        assert_eq!(route(vec![], None, None), R::Start(None));
    }

    #[test]
    fn a_pane_without_status_ranks_as_busy() {
        let mut silent = cand("silent", SameRepo, Place::SameTab, Idle);
        silent.state = None;
        let ranking = rank(
            vec![silent, cand("idle", SameRepo, Place::SameTab, Idle)],
            None,
            None,
        );
        assert_eq!(
            ranking.candidates.iter().map(name).collect::<Vec<_>>(),
            ["idle", "silent"]
        );
    }

    #[test]
    fn describes_where_a_pane_is() {
        let mut c = cand("x", SameRepo, Place::SameSession, Blocked(Wait::Question));
        c.pane.tab = 2;
        c.dir = Some("web (feature-x)".into());
        assert_eq!(c.target().describe(), "claude · tab 2 · web (feature-x)");
        assert_eq!(
            c.waiting_line().unwrap(),
            "claude in tab 2 is waiting for your answer"
        );
        c.place = Place::OtherSession;
        assert_eq!(
            c.target().describe(),
            "claude · tab 2 of work · web (feature-x)"
        );
        c.state = Some(Idle);
        assert_eq!(c.waiting_line(), None);
    }
}

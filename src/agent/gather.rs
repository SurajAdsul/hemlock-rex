//! Agent panes from Rex: which panes run an agent, what state it's in, and
//! how its directory and place relate to the origin. The Rex calls run in
//! parallel, one thread each.

use super::clis::{self, App, Cli};
use super::rank::{Candidate, Pane, Place, RepoMatch};
use crate::forge::{ItemRef, RepoId};
use crate::git::RepoLoc;
use crate::rex::client::panes::{
    BlockInfo, Owner, Processes, ProgramStatus, SessionInfo, SessionView,
};
use crate::rex::client::{Rex, join};
use crate::rex::ids::{BlockId, SessionId, WindowId};
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const TERMINAL: &str = "com.superlogical.terminal";

/// What a send or an ask is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub cwd: PathBuf,
    pub repo: Option<RepoLoc>,
    pub pr: Option<PrOrigin>,
    /// The Rex pane HemLock runs in; `None` outside Rex.
    pub block: Option<BlockId>,
}

/// A PR the text is about, for PR sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrOrigin {
    pub item: ItemRef,
    pub head: String,
}

impl Origin {
    /// This process's directory and Rex pane.
    pub fn here() -> Result<Origin> {
        let cwd = std::env::current_dir().context("reading the current directory")?;
        Ok(Origin {
            repo: RepoLoc::find(&cwd)?,
            cwd,
            pr: None,
            block: std::env::var("REX_BLOCK").ok().and_then(|b| b.parse().ok()),
        })
    }
}

impl Origin {
    /// The origin's repo when it's the one the text is about: always for a
    /// plain send, and for a PR send only when it's a clone of the PR's
    /// repo. A PR opened from the queue while the pane sits in another
    /// repo is about that other repo.
    pub fn subject_repo(&self) -> Option<&RepoLoc> {
        let repo = self.repo.as_ref()?;
        match &self.pr {
            Some(pr)
                if !repo
                    .repo
                    .as_ref()
                    .is_some_and(|r| same_repo_id(r, &pr.item.repo)) =>
            {
                None
            }
            _ => Some(repo),
        }
    }
}

/// The origin pane's session, and the agent panes found.
pub struct Gathered {
    pub session: SessionId,
    pub candidates: Vec<Candidate>,
}

/// This session's agent panes, and other sessions' only when none here
/// running the chosen CLI relates to the origin's repo.
pub fn gather(
    rex: &Rex,
    origin: &Origin,
    block: &BlockId,
    chosen: Option<&'static Cli>,
) -> Result<Gathered> {
    let sessions = list_everything(rex)?;
    let (home, blocks) = sessions
        .iter()
        .find(|(_, blocks)| blocks.iter().any(|b| &b.id == block))
        .ok_or_else(|| anyhow!("no Rex session has the pane {block}"))?;
    let tab = blocks
        .iter()
        .find(|b| &b.id == block)
        .and_then(|b| b.window.clone());
    let place = |window: Option<&WindowId>| match (window, &tab) {
        (Some(w), Some(t)) if w == t => Place::SameTab,
        _ => Place::SameSession,
    };
    let mut candidates = session_candidates(rex, origin, home, blocks, Some(block), &place)?;
    if search_elsewhere(&candidates, origin, chosen) {
        let others = std::thread::scope(|s| {
            let handles: Vec<_> = sessions
                .iter()
                .filter(|(session, _)| session.id != home.id)
                .map(|(session, blocks)| {
                    s.spawn(move || {
                        session_candidates(rex, origin, session, blocks, None, &|_| {
                            Place::OtherSession
                        })
                    })
                })
                .collect();
            handles.into_iter().map(join).collect::<Result<Vec<_>>>()
        })?;
        candidates.extend(
            others
                .into_iter()
                .flatten()
                .filter(|c| c.repo_match != RepoMatch::Unrelated),
        );
    }
    Ok(Gathered {
        session: home.id.clone(),
        candidates,
    })
}

/// Whether to look in other sessions: the origin has a repo or a PR, and
/// no pane here that ranking would keep (one running the chosen CLI)
/// relates to it.
fn search_elsewhere(here: &[Candidate], origin: &Origin, chosen: Option<&'static Cli>) -> bool {
    let related = here
        .iter()
        .any(|c| chosen.is_none_or(|cli| c.cli == cli) && c.repo_match != RepoMatch::Unrelated);
    !related && (origin.repo.is_some() || origin.pr.is_some())
}

/// Every session and its blocks, listed in parallel.
pub(super) fn list_everything(rex: &Rex) -> Result<Vec<(SessionInfo, Vec<BlockInfo>)>> {
    let sessions = rex.list_sessions()?;
    let blocks = std::thread::scope(|s| {
        let handles: Vec<_> = sessions
            .iter()
            .map(|session| s.spawn(|| rex.list_blocks(&session.id)))
            .collect();
        handles.into_iter().map(join).collect::<Result<Vec<_>>>()
    })?;
    Ok(sessions.into_iter().zip(blocks).collect())
}

/// A pane HemLock could paste into: a placed terminal.
fn is_terminal(block: &BlockInfo) -> bool {
    block.window.is_some() && block.creator.as_deref() == Some(TERMINAL)
}

struct Probe {
    block: BlockInfo,
    status: Result<Option<ProgramStatus>>,
    processes: Result<Processes>,
}

fn session_candidates(
    rex: &Rex,
    origin: &Origin,
    session: &SessionInfo,
    blocks: &[BlockInfo],
    exclude: Option<&BlockId>,
    place: &dyn Fn(Option<&WindowId>) -> Place,
) -> Result<Vec<Candidate>> {
    let panes: Vec<&BlockInfo> = blocks
        .iter()
        .filter(|b| is_terminal(b) && Some(&b.id) != exclude)
        .collect();
    if panes.is_empty() {
        return Ok(vec![]);
    }
    let (view, probes) = std::thread::scope(|s| {
        let view = s.spawn(|| rex.inspect_session(&session.id));
        let probes: Vec<_> = panes
            .iter()
            .map(|b| {
                let status = s.spawn(|| rex.program_status(&session.id, &b.id));
                let processes = s.spawn(|| rex.process(&session.id, &b.id));
                (b, status, processes)
            })
            .collect();
        let probes: Vec<Probe> = probes
            .into_iter()
            .map(|(b, status, processes)| Probe {
                block: (*b).clone(),
                status: join(status),
                processes: join(processes),
            })
            .collect();
        (join(view), probes)
    });
    let view = view?;
    // A pane that closed between listing and probing just drops out.
    let agents: Vec<(BlockInfo, Detected)> = probes
        .into_iter()
        .filter_map(|p| {
            let processes = p.processes.ok()?;
            Some((
                p.block,
                detect(p.status.ok().flatten(), &processes, job_runs_more)?,
            ))
        })
        .collect();
    let repos = find_repos(agents.iter().filter_map(|(_, d)| d.cwd.as_deref()));
    Ok(agents
        .into_iter()
        .map(|(block, Detected { cli, cwd, status })| {
            let repo = cwd
                .as_ref()
                .and_then(|c| repos.get(c))
                .and_then(Option::as_ref);
            Candidate {
                place: place(block.window.as_ref()),
                pane: Pane {
                    session: session.id.clone(),
                    session_label: session.label.clone(),
                    tab: tab_number(&view, block.window.as_ref()),
                    block: block.id,
                },
                cli,
                state: status.as_ref().map(|s| s.state.clone()),
                updated: status.map(|s| s.updated_at),
                dir: dir_label(repo, cwd.as_deref()),
                repo_match: repo_match(origin, repo),
            }
        })
        .collect())
}

/// The agent running in a pane.
pub(super) struct Detected {
    pub cli: &'static Cli,
    /// The agent process's directory.
    pub cwd: Option<PathBuf>,
    /// `None` when the CLI reports none, or the last one is stale.
    pub status: Option<ProgramStatus>,
}

/// The agent running in one pane now, from fresh probes; `None` when the
/// pane runs none.
pub(super) fn agent_in(
    rex: &Rex,
    session: &SessionId,
    block: &BlockId,
) -> Result<Option<Detected>> {
    let (status, processes) = std::thread::scope(|s| {
        let status = s.spawn(|| rex.program_status(session, block));
        let processes = s.spawn(|| rex.process(session, block));
        (join(status), join(processes))
    });
    Ok(detect(status?, &processes?, job_runs_more))
}

/// The foreground process is the agent: the one Rex's status names as its
/// owner (Rex's own `app`), or one that is an agent CLI by its name. Rex
/// keeps a status after its program exits, and an agent can hand the
/// terminal to an editor or a shell; either way a paste would land in
/// something else, so an agent anywhere but the foreground doesn't count.
///
/// The owner is the foreground job's leader when the report arrived, not
/// the reporter. For an agent a wrapper script started, that's the
/// script's shell, which outlives the agent: it goes on to a `read`, or
/// `exec`s a shell under the same pid. So a shell owner counts only while
/// another process still runs in its job (`job_runs_more`).
fn detect(
    status: Option<ProgramStatus>,
    processes: &Processes,
    job_runs_more: impl FnOnce(u32) -> bool,
) -> Option<Detected> {
    let fg = processes.foreground.as_ref()?;
    let owns = |owner: &Owner| {
        Some(owner.pid) == fg.pid
            && owner.name == fg.name
            && (!clis::is_shell(&fg.name) || job_runs_more(owner.pid))
    };
    if let Some(status) = status.filter(|s| s.owner.as_ref().is_some_and(owns))
        && let Some(cli) = status.app.as_deref().and_then(clis::by_app)
    {
        return Some(Detected {
            cli,
            cwd: fg.cwd.clone(),
            status: Some(status),
        });
    }
    match App::from_process(fg.script.as_deref(), fg.argv0.as_deref(), Some(&fg.name)) {
        App::Agent(cli) => Some(Detected {
            cli,
            cwd: fg.cwd.clone(),
            status: None,
        }),
        _ => None,
    }
}

/// Whether a process other than `leader` runs in the process group it
/// leads. `pgrep` reads this machine's processes, as the `git` runs on an
/// agent's directory do; when it can't run, the answer is no.
fn job_runs_more(leader: u32) -> bool {
    let leader = leader.to_string();
    std::process::Command::new("pgrep")
        .args(["-g", &leader])
        .output()
        .is_ok_and(|out| {
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .any(|pid| pid != leader)
        })
}

/// Each directory's repo, found with one `git` run per directory, in
/// parallel.
fn find_repos<'a>(dirs: impl Iterator<Item = &'a Path>) -> HashMap<PathBuf, Option<RepoLoc>> {
    let mut unique: Vec<&Path> = dirs.collect();
    unique.sort();
    unique.dedup();
    std::thread::scope(|s| {
        let handles: Vec<_> = unique
            .iter()
            .map(|dir| (dir, s.spawn(|| RepoLoc::find(dir).ok().flatten())))
            .collect();
        handles
            .into_iter()
            .map(|(dir, h)| (dir.to_path_buf(), h.join().ok().flatten()))
            .collect()
    })
}

fn tab_number(view: &SessionView, window: Option<&WindowId>) -> usize {
    view.windows
        .iter()
        .position(|w| Some(&w.window) == window)
        .map_or(0, |i| i + 1)
}

/// `web (feature-x)`: the worktree's folder and branch, or the folder.
fn dir_label(repo: Option<&RepoLoc>, cwd: Option<&Path>) -> Option<String> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    match repo {
        Some(repo) => {
            let folder = name(&repo.toplevel)?;
            Some(match &repo.branch {
                Some(branch) => format!("{folder} ({branch})"),
                None => folder,
            })
        }
        None => cwd.and_then(name),
    }
}

/// How the pane's repo relates to the origin (decision 9, rule 3.2). For
/// a PR from a repo other than the origin's, only the PR's remote and head
/// branch count.
pub fn repo_match(origin: &Origin, pane: Option<&RepoLoc>) -> RepoMatch {
    let Some(pane) = pane else {
        return RepoMatch::Unrelated;
    };
    let here = origin.subject_repo();
    let same_repo = here.is_some_and(|o| o.common_dir == pane.common_dir);
    let same_remote = pane.repo.as_ref().is_some_and(|remote| {
        here.and_then(|o| o.repo.as_ref())
            .is_some_and(|r| same_repo_id(r, remote))
            || origin
                .pr
                .as_ref()
                .is_some_and(|pr| same_repo_id(&pr.item.repo, remote))
    });
    let on_head = origin
        .pr
        .as_ref()
        .is_some_and(|pr| pane.branch.as_deref() == Some(pr.head.as_str()));
    if here.is_some_and(|o| o.toplevel == pane.toplevel) || (on_head && (same_repo || same_remote))
    {
        RepoMatch::SameWorktree
    } else if same_repo {
        RepoMatch::SameRepo
    } else if same_remote {
        RepoMatch::SameRemote
    } else {
        RepoMatch::Unrelated
    }
}

/// GitHub ignores case in owner and repo names: a clone of `Me/Web` is
/// a clone of `me/web`.
fn same_repo_id(a: &RepoId, b: &RepoId) -> bool {
    a.owner().eq_ignore_ascii_case(b.owner()) && a.name().eq_ignore_ascii_case(b.name())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rex::client::panes::{Process, ProgramState};

    fn loc(top: &str, common: &str, branch: Option<&str>, repo: Option<&str>) -> RepoLoc {
        RepoLoc {
            toplevel: top.into(),
            common_dir: common.into(),
            branch: branch.map(str::to_owned),
            repo: repo.map(|r| r.parse().unwrap()),
        }
    }

    fn origin(repo: Option<RepoLoc>, pr: Option<(&str, &str)>) -> Origin {
        Origin {
            cwd: "/w/web".into(),
            repo,
            pr: pr.map(|(item, head)| {
                let (repo, n) = item.split_once('#').unwrap();
                PrOrigin {
                    item: ItemRef {
                        repo: repo.parse().unwrap(),
                        number: n.parse().unwrap(),
                    },
                    head: head.into(),
                }
            }),
            block: None,
        }
    }

    #[test]
    fn repo_match_follows_worktree_common_dir_then_remote() {
        let web = loc("/w/web", "/w/web/.git", Some("main"), Some("me/web"));
        let o = origin(Some(web.clone()), None);
        let cases = [
            (Some(web.clone()), RepoMatch::SameWorktree),
            (
                Some(loc("/w/web-x", "/w/web/.git", Some("x"), Some("me/web"))),
                RepoMatch::SameRepo,
            ),
            (
                Some(loc("/c/web", "/c/web/.git", Some("main"), Some("me/web"))),
                RepoMatch::SameRemote,
            ),
            (
                Some(loc("/w/api", "/w/api/.git", Some("main"), Some("me/api"))),
                RepoMatch::Unrelated,
            ),
            (
                Some(loc("/w/scratch", "/w/scratch/.git", None, None)),
                RepoMatch::Unrelated,
            ),
            (None, RepoMatch::Unrelated),
        ];
        for (pane, want) in cases {
            assert_eq!(repo_match(&o, pane.as_ref()), want, "{pane:?}");
        }
    }

    #[test]
    fn a_pane_on_the_prs_head_branch_counts_as_its_worktree() {
        let web = loc("/w/web", "/w/web/.git", Some("main"), Some("me/web"));
        let o = origin(Some(web), Some(("me/web#4", "fix-x")));
        let on_head = loc("/w/web-fix", "/w/web/.git", Some("fix-x"), Some("me/web"));
        assert_eq!(repo_match(&o, Some(&on_head)), RepoMatch::SameWorktree);

        let queue = origin(None, Some(("me/web#4", "fix-x")));
        let clone = loc("/c/web", "/c/web/.git", Some("fix-x"), Some("me/web"));
        assert_eq!(repo_match(&queue, Some(&clone)), RepoMatch::SameWorktree);
        let other_branch = loc("/c/web", "/c/web/.git", Some("main"), Some("me/web"));
        assert_eq!(
            repo_match(&queue, Some(&other_branch)),
            RepoMatch::SameRemote
        );
        let same_branch_elsewhere = loc("/c/api", "/c/api/.git", Some("fix-x"), Some("me/api"));
        assert_eq!(
            repo_match(&queue, Some(&same_branch_elsewhere)),
            RepoMatch::Unrelated
        );
    }

    #[test]
    fn a_pr_from_another_repo_ranks_by_its_own_remote_and_head() {
        let api = loc("/w/api", "/w/api/.git", Some("main"), Some("me/api"));
        let o = origin(Some(api.clone()), Some(("me/web#4", "fix-x")));
        let cases = [
            (api.clone(), RepoMatch::Unrelated),
            (
                loc("/w/api-x", "/w/api/.git", Some("x"), Some("me/api")),
                RepoMatch::Unrelated,
            ),
            (
                loc("/w/api-fix", "/w/api/.git", Some("fix-x"), Some("me/api")),
                RepoMatch::Unrelated,
            ),
            (
                loc("/c/web", "/c/web/.git", Some("main"), Some("me/web")),
                RepoMatch::SameRemote,
            ),
            (
                loc("/c/web-fix", "/c/web/.git", Some("fix-x"), Some("me/web")),
                RepoMatch::SameWorktree,
            ),
        ];
        for (pane, want) in cases {
            assert_eq!(repo_match(&o, Some(&pane)), want, "{pane:?}");
        }
        assert_eq!(o.subject_repo(), None);

        let scratch = loc("/w/notes", "/w/notes/.git", Some("fix-x"), None);
        let o = origin(Some(scratch.clone()), Some(("me/web#4", "fix-x")));
        assert_eq!(repo_match(&o, Some(&scratch)), RepoMatch::Unrelated);
    }

    #[test]
    fn a_prs_repo_matches_a_remote_whatever_its_case() {
        let web = loc("/w/web", "/w/web/.git", Some("main"), Some("me/web"));
        let o = origin(Some(web.clone()), Some(("Me/Web#4", "fix-x")));
        assert_eq!(o.subject_repo(), Some(&web));
        assert_eq!(repo_match(&o, Some(&web)), RepoMatch::SameWorktree);

        let queue = origin(None, Some(("Me/Web#4", "fix-x")));
        let clone = loc("/c/web", "/c/web/.git", Some("main"), Some("ME/WEB"));
        assert_eq!(repo_match(&queue, Some(&clone)), RepoMatch::SameRemote);
        let elsewhere = loc("/c/web2", "/c/web2/.git", Some("main"), Some("Me/Web2"));
        assert_eq!(repo_match(&queue, Some(&elsewhere)), RepoMatch::Unrelated);

        let mixed = origin(
            Some(loc("/w/web", "/w/web/.git", Some("main"), Some("Me/web"))),
            None,
        );
        assert_eq!(repo_match(&mixed, Some(&clone)), RepoMatch::SameRemote);
    }

    fn process(pid: u32, name: &str, argv0: &str, cwd: &str) -> Process {
        Process {
            pid: Some(pid),
            name: name.into(),
            argv0: Some(argv0.into()),
            cwd: Some(cwd.into()),
            ..Process::default()
        }
    }

    fn status(app: &str, pid: u32, name: &str) -> ProgramStatus {
        ProgramStatus {
            app: Some(app.into()),
            state: ProgramState::Idle,
            updated_at: "2026-12-05T10:00:00Z".parse().unwrap(),
            msg: None,
            owner: Some(Owner {
                pid,
                name: name.into(),
            }),
        }
    }

    fn detected(
        status: Option<ProgramStatus>,
        processes: &Processes,
    ) -> Option<(&str, String, bool)> {
        detected_with_job(status, processes, false)
    }

    /// `job_runs_more`: whether the owner's job runs another process.
    fn detected_with_job(
        status: Option<ProgramStatus>,
        processes: &Processes,
        job_runs_more: bool,
    ) -> Option<(&str, String, bool)> {
        detect(status, processes, |_| job_runs_more).map(|d| {
            (
                d.cli.name,
                d.cwd.unwrap().display().to_string(),
                d.status.is_some(),
            )
        })
    }

    #[test]
    fn detects_an_agent_by_its_reported_app_while_it_runs() {
        let running = Processes {
            foreground: Some(process(10, "2.1.337", "claude", "/w/web")),
            ancestors: vec![process(5, "zsh", "-zsh", "/w")],
            ..Processes::default()
        };
        assert_eq!(
            detected(Some(status("claude-code", 10, "2.1.337")), &running),
            Some(("claude", "/w/web".into(), true))
        );
    }

    #[test]
    fn a_status_left_by_a_program_that_exited_is_ignored() {
        let at_prompt = Processes {
            foreground: Some(process(5, "zsh", "-zsh", "/w")),
            ..Processes::default()
        };
        assert_eq!(
            detected(Some(status("claude-code", 10, "2.1.337")), &at_prompt),
            None
        );
    }

    #[test]
    fn an_agent_that_handed_the_terminal_to_another_program_is_not_detected() {
        for (pid, name) in [(20, "vim"), (21, "bash")] {
            let editing = Processes {
                foreground: Some(process(pid, name, name, "/w/web")),
                ancestors: vec![
                    process(10, "2.1.337", "claude", "/w/web"),
                    process(5, "zsh", "-zsh", "/w"),
                ],
                ..Processes::default()
            };
            assert_eq!(
                detected(Some(status("claude-code", 10, "2.1.337")), &editing),
                None
            );
            assert_eq!(detected(None, &editing), None);
        }
    }

    #[test]
    fn a_status_counts_only_while_its_owner_keeps_its_name() {
        let reused = Processes {
            foreground: Some(process(10, "Python", "python3", "/w/web")),
            ..Processes::default()
        };
        assert_eq!(
            detected(Some(status("claude-code", 10, "2.1.337")), &reused),
            None
        );
    }

    #[test]
    fn an_agent_under_a_wrapper_shell_counts_only_while_the_shells_job_runs_it() {
        // `sh -c 'claude; exec $SHELL'`: Rex records the wrapper's shell as
        // the owner (sh is bash on macOS).
        let wrapper = |name: &str| Processes {
            foreground: Some(process(30, name, name, "/w/web")),
            ancestors: vec![process(5, "zsh", "-zsh", "/w")],
            ..Processes::default()
        };
        let reported = || Some(status("claude-code", 30, "bash"));
        assert_eq!(
            detected_with_job(reported(), &wrapper("bash"), true),
            Some(("claude", "/w/web".into(), true)),
            "the agent still runs in the wrapper's job"
        );
        assert_eq!(
            detected_with_job(reported(), &wrapper("bash"), false),
            None,
            "the agent quit; the wrapper reads a line or exec'd bash"
        );
        assert_eq!(
            detected_with_job(reported(), &wrapper("zsh"), true),
            None,
            "the wrapper exec'd zsh under its pid"
        );
    }

    #[test]
    fn a_job_runs_more_while_its_leader_waits_on_a_command() {
        use std::os::unix::process::CommandExt;
        let leader = |script: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .process_group(0)
                .spawn()
                .unwrap()
        };
        let mut wrapper = leader("sleep 5; true");
        let mut alone = leader("exec sleep 5");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !job_runs_more(wrapper.id()) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(job_runs_more(wrapper.id()), "sh waits on sleep");
        assert!(!job_runs_more(alone.id()), "sleep alone in its job");
        for child in [&mut wrapper, &mut alone] {
            let group = -i32::try_from(child.id()).unwrap();
            // SAFETY: kill(2) with a negative pid signals that process group.
            unsafe { libc::kill(group, libc::SIGKILL) };
            child.wait().unwrap();
        }
    }

    #[test]
    fn a_cli_that_reports_nothing_is_found_by_its_process() {
        let aider = Processes {
            foreground: Some(Process {
                script: Some("/opt/bin/aider".into()),
                ..process(20, "Python", "python3", "/w/api")
            }),
            ancestors: vec![process(5, "zsh", "-zsh", "/w")],
            ..Processes::default()
        };
        assert_eq!(
            detected(None, &aider),
            Some(("aider", "/w/api".into(), false))
        );

        let behind_a_shell = Processes {
            foreground: Some(process(30, "vim", "vim", "/w")),
            ancestors: vec![
                process(5, "zsh", "-zsh", "/w"),
                process(2, "2.1.3", "claude", "/w"),
            ],
            ..Processes::default()
        };
        assert_eq!(detected(None, &behind_a_shell), None);
        assert_eq!(
            detected(Some(status("make", 30, "vim")), &behind_a_shell),
            None
        );
    }

    #[test]
    fn a_related_pane_running_another_cli_doesnt_stop_the_search() {
        let o = origin(Some(loc("/w/web", "/w/web/.git", Some("main"), None)), None);
        let codex = Candidate {
            pane: Pane {
                session: "session:s".parse().unwrap(),
                session_label: "work".into(),
                block: "block:b".parse().unwrap(),
                tab: 1,
            },
            cli: clis::named("codex").unwrap(),
            state: None,
            updated: None,
            dir: None,
            repo_match: RepoMatch::SameWorktree,
            place: Place::SameTab,
        };
        let here = [codex];
        assert!(!search_elsewhere(&here, &o, None));
        assert!(!search_elsewhere(&here, &o, clis::named("codex")));
        assert!(search_elsewhere(&here, &o, clis::named("claude")));
        assert!(!search_elsewhere(
            &[],
            &origin(None, None),
            clis::named("claude")
        ));
    }

    #[test]
    fn labels_a_pane_by_its_worktree_and_branch() {
        let web = loc("/w/web", "/w/web/.git", Some("feature-x"), None);
        assert_eq!(
            dir_label(Some(&web), None).as_deref(),
            Some("web (feature-x)")
        );
        let detached = loc("/w/web", "/w/web/.git", None, None);
        assert_eq!(dir_label(Some(&detached), None).as_deref(), Some("web"));
        assert_eq!(
            dir_label(None, Some(Path::new("/tmp/notes"))).as_deref(),
            Some("notes")
        );
    }
}

use super::*;
use crate::forge::github::GitHub;
use crate::forge::github::gh::Gh;
use crate::forge::github::gh::fixture::Replay;
use crate::forge::{Forge, JobAnswer, JobRun, Outcome};
use crate::pulls::section::tests::row;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::sync::Arc;

/// Sets the time this test's Detail takes as now.
fn clock(at: jiff::Timestamp) {
    crate::clock::set(at);
}

fn cli() -> RepoId {
    "cli/cli".parse().unwrap()
}

fn item(number: u64) -> ItemRef {
    ItemRef {
        repo: cli(),
        number,
    }
}

fn github(fixture: &str) -> GitHub {
    GitHub::with(Gh::with(Box::new(Arc::new(Replay::file(fixture)))))
}

/// The item a recorded Detail reply holds, without its threads.
fn recorded(fixture: &str, number: u64) -> Result<forge::Detail, ForgeError> {
    github(fixture)
        .detail(&item(number))
        .map(|(detail, _)| detail)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(d: &mut Detail, keys: &str) -> Vec<Effect> {
    keys.chars()
        .flat_map(|c| {
            d.key(match c {
                '\r' => key(KeyCode::Enter),
                '\t' => key(KeyCode::Tab),
                '\x1b' => key(KeyCode::Esc),
                c => key(KeyCode::Char(c)),
            })
        })
        .collect()
}

/// cli/cli#15111's head commit in the recorded fixtures.
const HEAD: &str = "0a4c026604c7ea2d24c447e246900b0c004b5757";

fn approve() -> Action {
    Action::Approve {
        body: None,
        head: HEAD.into(),
    }
}

fn squash() -> Action {
    Action::Merge {
        method: MergeMethod::Squash,
        head: HEAD.into(),
    }
}

fn now() -> jiff::Timestamp {
    "2026-12-06T00:00:00Z".parse().unwrap()
}

/// cli/cli#15111, loaded with its threads and checks as recorded.
fn pr() -> Detail {
    let (mut d, _) = Detail::new(item(15111), None, None, false);
    d.done(&Done::Detail {
        item: item(15111),
        result: recorded("detail-pr.json", 15111),
    });
    d.done(&Done::Threads {
        item: item(15111),
        result: github("threads.json").threads(&item(15111)),
    });
    d.done(&Done::Checks {
        item: item(15111),
        result: github("checks.json").checks(&item(15111)),
    });
    d
}

fn issue() -> Detail {
    let (mut d, _) = Detail::new(item(15163), None, Some(cli()), false);
    d.done(&Done::Detail {
        item: item(15163),
        result: recorded("detail-issue.json", 15163),
    });
    d
}

fn screen(d: &Detail, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| d.draw(f, f.area(), crate::view::app::Paint::at(now())))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn acts(effects: &[Effect]) -> Vec<Action> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Fetch(Job::Act { action, .. }) => Some(action.clone()),
            _ => None,
        })
        .collect()
}

fn fetches(effects: &[Effect]) -> Vec<Job> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Fetch(job) => Some(job.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn opening_fetches_the_item_threads_and_checks_at_once() {
    let (_, effects) = Detail::new(item(7), None, None, true);
    assert_eq!(
        fetches(&effects),
        [Job::Detail(item(7)), Job::Checks(item(7))]
    );
    let mut seed = row(7);
    seed.title = "Seeded title".into();
    let issue_row = crate::forge::IssueRow {
        item: item(8),
        title: "An issue".into(),
        author: "a".into(),
        url: "u".into(),
        updated: now(),
        state: IssueState::Open,
        labels: vec![],
        comments: 0,
        assigned_to_you: false,
    };
    let (_, effects) = Detail::new(item(8), Some(Seed::Issue(issue_row)), None, false);
    assert_eq!(
        fetches(&effects),
        [Job::Detail(item(8))],
        "an issue has no checks"
    );
    let (d, _) = Detail::new(item(7), Some(Seed::Pr(seed)), None, false);
    let shown = screen(&d, 80, 12);
    assert!(
        shown.contains("Seeded title"),
        "the row paints first:\n{shown}"
    );
    assert!(shown.contains("Loading…"), "{shown}");
}

#[test]
fn summary_shows_status_branch_reviewers_labels_failures_and_the_body() {
    let shown = screen(&pr(), 100, 30);
    for want in [
        "Mention existing branch when issue develop gets no linked branch",
        "● Open   cli/cli#15111 · lazerg · opened",
        "+35 −2",
        "Summary    Timeline    Comments 7    Checks    Code 2",
        "✗ 1 of 11 failing",
        "Status     Blocked by required reviews or checks",
        "Branch     fix/issue-14946-existing-linked-branch → trunk",
        "◆ copilot-pull-request-reviewer commented",
        "○ sergiou87 requested",
        "Labels     external  ready-for-review",
        "✗ Lint / govulncheck",
        "Threads    2 unresolved review threads",
        "Fixes #14946",
        "Description",
    ] {
        assert!(shown.contains(want), "{want:?} in\n{shown}");
    }
}

#[test]
fn timeline_lists_events_oldest_first() {
    let mut d = pr();
    press(&mut d, "2");
    let shown = screen(&d, 100, 40);
    let opened = shown.find("lazerg opened this pull request").expect(&shown);
    let commit = shown.find("f743d78 Mention existing branch").expect(&shown);
    assert!(opened < commit, "{shown}");
    assert!(
        shown.contains("lazerg asked sergiou87 for a review"),
        "{shown}"
    );
    assert!(
        shown.contains("github-actions removed the label needs-triage"),
        "{shown}"
    );
    assert!(
        !shown.contains("ghost"),
        "requests from unknown reviewers are skipped"
    );
}

#[test]
fn comments_put_unresolved_threads_first_and_enter_replies_to_the_picked_one() {
    let mut d = pr();
    press(&mut d, "]");
    assert_eq!(d.tab, Tab::Comments);
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("▶  pkg/cmd/api/hint.go  unresolved · outdated"),
        "{shown}"
    );
    assert!(shown.contains("enter replies"), "{shown}");
    press(&mut d, "]\r");
    assert!(
        matches!(&d.mode, Mode::Compose { what: Compose::Reply { place, .. }, .. } if place == "skills/gh/SKILL.md:343")
    );
    let thread = d.threads.value.as_ref().unwrap()[1].id.clone();
    let shown = screen(&d, 100, 30);
    assert!(shown.contains("Reply on skills/gh/SKILL.md:343"), "{shown}");
    let effects = press(&mut d, "Done\r");
    assert_eq!(
        acts(&effects),
        [Action::Reply {
            thread,
            body: "Done".into()
        }]
    );
    assert!(
        d.key(key(KeyCode::Char('c')))
            .iter()
            .any(|e| matches!(e, Effect::Say(s) if s.contains("one action at a time")))
    );
}

#[test]
fn replying_to_a_conversation_comment_quotes_it() {
    let mut d = issue();
    press(&mut d, "]");
    let Some(Entry::Said { body, .. }) = d.entries().first().copied() else {
        panic!("a comment first")
    };
    let first_line = body.trim().lines().next().unwrap().to_owned();
    press(&mut d, "\r");
    let effects = press(&mut d, "thanks\r");
    let sent = acts(&effects);
    let [Action::Comment { body }] = sent.as_slice() else {
        panic!("a comment: {effects:?}")
    };
    assert!(body.starts_with(&format!("> {first_line}")), "{body}");
    assert!(body.ends_with("\n\nthanks"), "{body}");
}

#[test]
fn merging_chooses_an_allowed_method_then_confirms() {
    let mut d = pr();
    assert!(press(&mut d, "m").is_empty());
    let shown = screen(&d, 120, 30);
    assert!(
        shown.contains("Merge cli/cli#15111 into trunk   s Squash and merge   m Create a merge commit   r Rebase and merge"),
        "{shown}"
    );
    assert!(press(&mut d, "s").is_empty());
    assert!(
        screen(&d, 120, 30).contains("Squash and merge cli/cli#15111 into trunk?   enter confirm")
    );
    assert_eq!(
        acts(&press(&mut d, "\r")),
        [squash()],
        "pinned to the head shown"
    );

    let mut d = pr();
    if let Some(DetailKind::Pr(pr)) = d.detail.value.as_mut().map(|d| &mut d.kind) {
        pr.merge_methods = vec![MergeMethod::Rebase];
    }
    press(&mut d, "m");
    assert!(press(&mut d, "s").is_empty(), "squash isn't allowed here");
    press(&mut d, "r");
    assert_eq!(acts(&press(&mut d, "\x1b")), []);
    assert!(matches!(d.mode, Mode::Browse), "esc cancels");
}

#[test]
fn draft_close_and_rerun_confirm_first() {
    let mut d = pr();
    press(&mut d, "r");
    assert!(
        matches!(&d.mode, Mode::Confirm { question, .. } if question == "Convert cli/cli#15111 to a draft?")
    );
    assert_eq!(acts(&press(&mut d, "y")), [Action::SetDraft(true)]);
    d.done(&Done::Acted {
        item: item(15111),
        action: Action::SetDraft(true),
        result: Ok(()),
    });
    assert!(
        matches!(press(&mut d, "x").as_slice(), [Effect::Say(s)] if s == "Refreshing cli/cli#15111… actions wait for the current copy"),
        "no action works from the state before the last one"
    );
    d.done(&Done::Detail {
        item: item(15111),
        result: recorded("detail-pr.json", 15111),
    });

    press(&mut d, "x");
    assert_eq!(acts(&press(&mut d, "\r")), [Action::Close]);
    d.done(&Done::Acted {
        item: item(15111),
        action: Action::Close,
        result: Ok(()),
    });
    d.done(&Done::Detail {
        item: item(15111),
        result: recorded("detail-pr.json", 15111),
    });

    press(&mut d, "4");
    assert!(
        matches!(press(&mut d, "r").as_slice(), [Effect::Say(s)] if s.starts_with("Refreshing")),
        "a re-run waits for the current checks"
    );
    d.done(&Done::Checks {
        item: item(15111),
        result: github("checks.json").checks(&item(15111)),
    });
    press(&mut d, "r");
    let run = d.checks.value.as_ref().unwrap()[0].run.unwrap();
    assert!(
        matches!(&d.mode, Mode::Confirm { question, .. } if question == "Re-run the failed jobs of Lint on 0a4c026?")
    );
    assert_eq!(
        acts(&press(&mut d, "\r")),
        [Action::RerunFailed {
            run,
            head: HEAD.into()
        }]
    );
}

#[test]
fn rerun_refuses_checks_from_another_commit_than_the_head() {
    let mut d = pr();
    if let Some(groups) = d.checks.value.as_mut() {
        for group in groups {
            group.commit = "1234567890abcdef1234567890abcdef12345678".into();
        }
    }
    press(&mut d, "4");
    let effects = press(&mut d, "r");
    assert!(
        matches!(effects.as_slice(), [Effect::Say(s)] if s == "Lint ran on 1234567, not the PR's head 0a4c026; press R to reload first"),
        "{effects:?}"
    );
    assert!(matches!(d.mode, Mode::Browse));
}

#[test]
fn approve_takes_an_optional_comment_and_request_changes_needs_one() {
    let mut d = pr();
    press(&mut d, "a");
    assert!(screen(&d, 100, 30).contains("Approve cli/cli#15111: an optional comment"));
    assert_eq!(acts(&press(&mut d, "\r")), [approve()]);
    d.done(&Done::Acted {
        item: item(15111),
        action: approve(),
        result: Err(ForgeError::Failed(
            "GitHub said: Review Can not approve your own pull request".into(),
        )),
    });
    assert!(d.busy.is_none());

    let effects = press(&mut d, "A\r");
    assert!(matches!(effects.as_slice(), [Effect::Warn(w)] if w.starts_with("Nothing to send")));
    assert!(
        matches!(d.mode, Mode::Compose { .. }),
        "stays open to write in"
    );
    assert_eq!(
        acts(&press(&mut d, "fix\r")),
        [Action::RequestChanges {
            body: "fix".into(),
            head: HEAD.into()
        }]
    );
}

#[test]
fn an_action_reports_its_result_and_reloads() {
    let mut d = pr();
    let effects = d.done(&Done::Acted {
        item: item(15111),
        action: approve(),
        result: Err(ForgeError::Failed(
            "GitHub said: Review Can not approve your own pull request".into(),
        )),
    });
    assert!(
        matches!(effects.as_slice(), [Effect::Warn(w)] if w == "Couldn't approve cli/cli#15111: GitHub said: Review Can not approve your own pull request"),
        "{effects:?}"
    );
    let effects = d.done(&Done::Acted {
        item: item(15111),
        action: squash(),
        result: Ok(()),
    });
    assert!(matches!(&effects[0], Effect::Say(s) if s == "Squashed and merged cli/cli#15111"));
    assert_eq!(
        fetches(&effects),
        [Job::Detail(item(15111)), Job::Checks(item(15111))]
    );
    let other = d.done(&Done::Acted {
        item: item(1),
        action: Action::Close,
        result: Ok(()),
    });
    assert!(other.is_empty(), "another item's result is ignored");
}

#[test]
fn issues_close_as_completed_or_not_planned_and_have_no_pr_actions() {
    let mut d = issue();
    assert_eq!(d.tabs(), ISSUE_TABS);
    press(&mut d, "x");
    assert!(
        matches!(&d.mode, Mode::Confirm { question, .. } if question == "Reopen #15163?"),
        "it's closed: reopen"
    );
    press(&mut d, "\x1b");
    if let Some(detail) = d.detail.value.as_mut() {
        detail.kind = DetailKind::Issue(IssueState::Open);
    }
    press(&mut d, "x");
    assert!(screen(&d, 100, 30).contains("c Completed   n Not planned"));
    press(&mut d, "n");
    assert_eq!(
        acts(&press(&mut d, "\r")),
        [Action::CloseIssue(CloseReason::NotPlanned)]
    );
    d.done(&Done::Acted {
        item: item(15163),
        action: Action::CloseIssue(CloseReason::NotPlanned),
        result: Ok(()),
    });
    d.done(&Done::Detail {
        item: item(15163),
        result: recorded("detail-issue.json", 15163),
    });
    assert!(
        matches!(press(&mut d, "m").as_slice(), [Effect::Say(s)] if s.contains("Issues can be"))
    );
    assert!(
        matches!(press(&mut d, "y").as_slice(), [Effect::Copy { text, .. }] if text == "https://github.com/cli/cli/issues/15163")
    );
}

/// The id of the recorded govulncheck job, the first failing one.
fn govulncheck(d: &Detail) -> u64 {
    d.checks.value.as_ref().unwrap()[0].jobs[0].id.unwrap()
}

fn log_came(d: &mut Detail, job: u64) {
    let raw = Replay::file("job-log.txt");
    d.done(&Done::Log {
        item: item(15111),
        job,
        result: Ok(crate::forge::JobLog::parse(&raw.stdout)),
    });
}

/// The rows of a screen from the first one holding `from`.
fn rows_from(shown: &str, from: &str) -> Vec<String> {
    shown
        .lines()
        .skip_while(|l| !l.contains(from))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_checks_list_tallies_them_and_lists_each_workflow_failing_first() {
    let mut d = pr();
    press(&mut d, "4");
    let shown = screen(&d, 100, 40);
    let rows = rows_from(&shown, "1 failing ·");
    assert_eq!(rows[0], "   1 failing · 10 passed", "{shown}");
    assert_eq!(rows[2], "   LINT  2  ✗ 1 failed");
    assert!(rows[4].starts_with(" ▌ ✗  govulncheck") && rows[4].ends_with("42s"));
    assert!(rows[5].starts_with("   ✓  lint") && rows[5].ends_with("2m 51s"));
    assert_eq!(rows[7], "   CODE SCANNING  2");
}

#[test]
fn a_running_check_counts_its_time_and_sorts_before_the_passed_ones() {
    let mut d = pr();
    let mut checks = d.checks.value.clone().unwrap();
    let lint = &mut checks[0].jobs[1];
    lint.outcome = Outcome::Running;
    lint.started = Some("2026-12-05T23:58:30Z".parse().unwrap());
    lint.finished = None;
    checks[0].jobs.sort_by_key(|j| j.outcome);
    d.done(&Done::Checks {
        item: item(15111),
        result: Ok(checks),
    });
    press(&mut d, "4");
    let shown = screen(&d, 100, 40);
    let rows = rows_from(&shown, "1 failing ·");
    assert_eq!(rows[0], "   1 failing · 1 running · 9 passed", "{shown}");
    assert!(
        rows[5].starts_with("   ●  lint") && rows[5].ends_with("1m 30s"),
        "{shown}"
    );
}

/// govulncheck's steps as its REST answer had them when recorded.
fn govulncheck_run() -> JobRun {
    crate::forge::github::sample_runs().unwrap()[&145313631391].clone()
}

fn steps_came(d: &mut Detail, job: u64, run: JobRun) -> Vec<Effect> {
    d.done(&Done::Steps {
        item: item(15111),
        job,
        result: Ok(JobAnswer::Changed {
            run,
            etag: Some(format!("W/\"{job}\"")),
        }),
    })
}

/// Opens the recorded govulncheck job from the Checks tab, and its steps
/// come.
fn open_govulncheck(d: &mut Detail) -> u64 {
    press(d, "4\r");
    let job = govulncheck(d);
    steps_came(d, job, govulncheck_run());
    job
}

fn steps_job(job: u64, etag: Option<&str>) -> Job {
    Job::Steps {
        item: item(15111),
        job,
        etag: etag.map(str::to_owned),
    }
}

#[test]
fn opening_a_failed_job_paints_it_then_its_steps_then_only_the_failed_steps_log() {
    let mut d = pr();
    press(&mut d, "4");
    let effects = press(&mut d, "\r");
    let job = govulncheck(&d);
    assert_eq!(
        fetches(&effects),
        [
            steps_job(job, None),
            Job::Log {
                item: item(15111),
                job
            }
        ],
        "its steps from its own answer, its log as it's done"
    );
    let shown = screen(&d, 100, 40);
    assert!(shown.contains("   Lint · govulncheck"), "{shown}");
    assert!(shown.contains("   ✗ Failed after 42s"), "{shown}");
    assert!(shown.contains("Loading the steps…"), "{shown}");

    steps_came(&mut d, job, govulncheck_run());
    let shown = screen(&d, 100, 40);
    let rows = rows_from(&shown, "Set up job");
    assert!(rows[0].starts_with("   ▸ ✓  Set up job"), "{shown}");
    assert!(rows[3].starts_with(" ▌ ▾ ✗  Check Go vulnerabilities") && rows[3].ends_with("36s"));
    assert_eq!(
        rows[4].trim(),
        "Loading the log…",
        "the steps paint before the log"
    );
    assert!(rows[6].starts_with("   ▸ –  Post Set up Go"));

    log_came(&mut d, job);
    let shown = screen(&d, 100, 60);
    assert!(
        shown.contains("40  Error: Process completed with exit code 1."),
        "opens on the last error:\n{shown}"
    );
    assert!(
        shown.contains(" ▌ ▾ ✗  Check Go vulnerabilities"),
        "{shown}"
    );
    assert!(
        shown.contains("1  ▸ Run govulncheck_version=$(grep -E") && shown.contains("· 5 lines"),
        "the step's command is a closed group:\n{shown}"
    );
    for elsewhere in [
        "Current runner version",
        "Post job cleanup.",
        "Syncing repository",
    ] {
        assert!(
            !shown.contains(elsewhere),
            "{elsewhere} is in a closed step:\n{shown}"
        );
    }
    press(&mut d, "\x1b");
    assert!(d.log.is_none());
    assert!(screen(&d, 100, 40).contains(" ▌ ✗  govulncheck"));
}

#[test]
fn a_log_that_comes_before_the_steps_waits_for_them() {
    let mut d = pr();
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    log_came(&mut d, job);
    assert!(screen(&d, 100, 40).contains("Loading the steps…"));
    steps_came(&mut d, job, govulncheck_run());
    let shown = screen(&d, 100, 60);
    assert!(
        shown.contains("40  Error: Process completed with exit code 1."),
        "{shown}"
    );
}

#[test]
fn steps_that_failed_to_load_show_the_whole_log() {
    let mut d = pr();
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    d.done(&Done::Steps {
        item: item(15111),
        job,
        result: Err(ForgeError::Failed("HTTP 502".into())),
    });
    log_came(&mut d, job);
    let shown = screen(&d, 100, 60);
    assert!(
        shown.contains("Process completed with exit code 1."),
        "{shown}"
    );
    press(&mut d, "g");
    let shown = screen(&d, 100, 60);
    assert!(
        shown.contains("Couldn't load the steps: HTTP 502"),
        "{shown}"
    );
    assert!(shown.contains("▾ ✗  Log"), "{shown}");
    assert_eq!(
        fetches(&press(&mut d, "R")).last(),
        Some(&steps_job(job, None)),
        "R asks again"
    );
}

#[test]
fn steps_and_groups_open_and_close() {
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    log_came(&mut d, job);
    press(&mut d, "kk\r");
    let shown = screen(&d, 100, 40);
    assert!(shown.contains(" ▌ ▾ ✓  Check out code"), "{shown}");
    assert!(
        shown.contains(
            "1  ▸ Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 · 15 lines"
        ),
        "{shown}"
    );
    assert!(shown.contains("17  Syncing repository: cli/cli"), "{shown}");
    press(&mut d, "j ");
    let shown = screen(&d, 100, 40);
    assert!(
        shown.contains(" ▌    1  ▾ Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"),
        "the group's row takes the cursor and opens:\n{shown}"
    );
    assert!(shown.contains("3      repository: cli/cli"), "{shown}");
    press(&mut d, "k\r");
    let shown = screen(&d, 100, 40);
    assert!(shown.contains(" ▌ ▸ ✓  Check out code"), "{shown}");
    assert!(!shown.contains("Syncing repository"), "{shown}");
}

#[test]
fn n_and_n_shifted_go_between_error_lines() {
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    log_came(&mut d, job);
    let effects = press(&mut d, "n");
    assert!(
        matches!(effects.as_slice(), [Effect::Say(s)] if s == "Back at the first error"),
        "{effects:?}"
    );
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("Error:       #1: internal/codespaces/connection/connection.go:118:33:"),
        "{shown}"
    );
    press(&mut d, "n");
    assert!(screen(&d, 100, 30).contains("#2: internal/codespaces"));
    press(&mut d, "NN");
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("Process completed with exit code 1."),
        "{shown}"
    );
}

#[test]
fn y_in_a_job_copies_the_picked_steps_log() {
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    assert!(
        matches!(press(&mut d, "y").as_slice(), [Effect::Say(s)] if s == "Still loading the log…")
    );
    log_came(&mut d, job);
    match press(&mut d, "y").as_slice() {
        [Effect::Copy { text, what }] => {
            assert_eq!(what, "the log of Check Go vulnerabilities");
            assert!(text.starts_with("Run govulncheck_version="), "{text}");
            assert!(text.ends_with("Error: Process completed with exit code 1.\n"));
            assert!(!text.contains("Current runner version"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn esc_goes_back_to_the_check_that_was_open_even_after_the_list_reorders() {
    let mut d = pr();
    press(&mut d, "4j\r");
    assert!(screen(&d, 100, 40).contains("   Lint · lint"));
    let mut checks = d.checks.value.clone().unwrap();
    checks[0].jobs.reverse();
    d.done(&Done::Checks {
        item: item(15111),
        result: Ok(checks),
    });
    press(&mut d, "q");
    let shown = screen(&d, 100, 40);
    assert!(shown.contains(" ▌ ✓  lint"), "{shown}");
    assert!(shown.contains("   ✗  govulncheck"), "{shown}");
}

/// A commit status from another service: `outcome` as it stands.
fn status(name: &str, outcome: Outcome) -> CheckGroup {
    CheckGroup {
        name: "Statuses".into(),
        run: None,
        number: None,
        attempt: None,
        commit: HEAD.into(),
        jobs: vec![CheckJob {
            id: None,
            name: name.into(),
            outcome,
            started: None,
            finished: None,
            url: Some("https://ci.example/1".into()),
        }],
    }
}

#[test]
fn a_check_from_outside_actions_says_so_and_o_opens_it() {
    let mut d = pr();
    if let Some(groups) = d.checks.value.as_mut() {
        groups.insert(0, status("ci/external", Outcome::Failed));
    }
    press(&mut d, "4");
    assert!(fetches(&press(&mut d, "\r")).is_empty());
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("   ✗ Failed · not a GitHub Actions job"),
        "{shown}"
    );
    assert!(
        shown.contains("This check isn't a GitHub Actions job, so its log isn't here. o opens"),
        "{shown}"
    );
    assert!(
        matches!(press(&mut d, "o").as_slice(), [Effect::OpenBrowser(u)] if u == "https://ci.example/1")
    );
}

#[test]
fn a_pending_status_is_waiting_not_running() {
    let mut d = pr();
    let mut checks = d.checks.value.clone().unwrap();
    checks.push(status("ci/expected", Outcome::Waiting));
    checks_came(&mut d, checks);
    press(&mut d, "4");
    let shown = screen(&d, 100, 60);
    assert!(
        rows_from(&shown, "1 failing ·")[0].ends_with("1 waiting · 10 passed"),
        "{shown}"
    );
    assert!(shown.contains("   ○  ci/expected"), "{shown}");
    assert!(!shown.contains("running"), "{shown}");
}

#[test]
fn the_job_header_names_the_run_and_a_later_attempt() {
    let mut d = pr();
    if let Some(groups) = d.checks.value.as_mut() {
        groups[0].number = Some(4512);
        groups[0].attempt = Some(2);
    }
    press(&mut d, "4\r");
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("   ✗ Failed after 42s · run #4512, attempt 2"),
        "{shown}"
    );
}

/// The recorded checks with govulncheck still running.
fn running_checks() -> Vec<CheckGroup> {
    let (_, _, mut checks, _) = crate::forge::github::sample().unwrap();
    let job = &mut checks[0].jobs[0];
    job.outcome = Outcome::Running;
    job.finished = None;
    checks
}

/// govulncheck's steps with `step` running and those after it queued.
fn running(step: u32) -> JobRun {
    let mut run = govulncheck_run();
    run.outcome = Outcome::Running;
    run.finished = None;
    for s in &mut run.steps {
        if s.number == step {
            s.outcome = Outcome::Running;
            s.finished = None;
        } else if s.number > step {
            s.outcome = Outcome::Queued;
            s.started = None;
            s.finished = None;
        } else {
            s.outcome = Outcome::Passed;
        }
    }
    run
}

fn checks_came(d: &mut Detail, checks: Vec<CheckGroup>) -> Vec<Effect> {
    d.done(&Done::Checks {
        item: item(15111),
        result: Ok(checks),
    })
}

fn wakes_in(effects: &[Effect]) -> Option<Duration> {
    effects.iter().find_map(|e| match e {
        Effect::WakeIn(t) => Some(*t),
        _ => None,
    })
}

/// Moves this test's clock on by `secs`.
fn later(secs: i64) {
    crate::clock::advance(jiff::SignedDuration::from_secs(secs));
}

#[test]
fn a_running_job_refreshes_keeping_its_folds_and_opens_the_failure_when_done() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4");
    let effects = press(&mut d, "\r");
    let job = govulncheck(&d);
    assert_eq!(
        fetches(&effects),
        [steps_job(job, None)],
        "no log while it runs"
    );
    assert_eq!(wakes_in(&effects), Some(POLL));
    steps_came(&mut d, job, running(3));
    let shown = screen(&d, 100, 40);
    assert!(shown.contains(" ▌ ▾ ●  Set up Go"), "{shown}");
    assert!(
        shown.contains("Running. Its log shows once the job finishes"),
        "{shown}"
    );
    assert!(
        shown.contains("   ▸ ○  Check Go vulnerabilities"),
        "{shown}"
    );
    press(&mut d, "kk\r");

    later(10);
    assert_eq!(
        fetches(&d.wake()),
        [steps_job(job, Some("W/\"145313631391\""))],
        "the Checks tab asks again for the open job's steps, with their tag; the checks wait their 2 min"
    );
    let effects = steps_came(&mut d, job, running(4));
    assert_eq!(wakes_in(&effects), Some(POLL), "a change");
    let shown = screen(&d, 100, 40);
    assert!(
        shown.contains(" ▌ ▾ ✓  Set up job"),
        "the person's fold stays:\n{shown}"
    );
    assert!(
        shown.contains("   ▾ ●  Check Go vulnerabilities"),
        "{shown}"
    );

    press(&mut d, "1");
    later(10);
    assert!(
        fetches(&d.wake()).is_empty(),
        "another tab asks for nothing"
    );
    let effects = press(&mut d, "4");
    assert_eq!(wakes_in(&effects), Some(POLL), "coming back starts over");

    let (_, _, done, _) = crate::forge::github::sample().unwrap();
    let effects = checks_came(&mut d, done);
    assert_eq!(
        fetches(&effects),
        [
            Job::Log {
                item: item(15111),
                job
            },
            steps_job(job, Some("W/\"145313631391\""))
        ],
        "its log, and its steps as they ended"
    );
    let effects = steps_came(&mut d, job, govulncheck_run());
    assert!(fetches(&effects).is_empty(), "the log is on its way");
    log_came(&mut d, job);
    let shown = screen(&d, 100, 40);
    assert!(
        shown.contains(" ▌ ▾ ✗  Check Go vulnerabilities"),
        "{shown}"
    );
    assert!(
        shown.contains("Process completed with exit code 1."),
        "{shown}"
    );
    press(&mut d, "gg");
    let shown = screen(&d, 100, 40);
    assert!(
        shown.contains("1  Current runner version: '2.338.2'"),
        "Set up job is still open:\n{shown}"
    );
    later(10);
    assert!(fetches(&d.wake()).is_empty(), "nothing runs now");
}

#[test]
fn only_the_open_jobs_steps_are_asked_for() {
    clock(now());
    let mut d = pr();
    let mut checks = running_checks();
    checks[0].jobs[1].outcome = Outcome::Running;
    checks_came(&mut d, checks);
    press(&mut d, "4");
    later(10);
    assert_eq!(fetches(&d.wake()), [Job::Checks(item(15111))]);
    let effects = press(&mut d, "\r");
    let job = govulncheck(&d);
    assert_eq!(fetches(&effects), [steps_job(job, None)]);
    steps_came(&mut d, job, running(3));
    later(10);
    let lint = d.checks.value.as_ref().unwrap()[0].jobs[1].id.unwrap();
    let asked = fetches(&d.wake());
    assert!(
        asked.contains(&steps_job(job, Some("W/\"145313631391\""))),
        "{asked:?}"
    );
    assert!(
        !asked
            .iter()
            .any(|j| matches!(j, Job::Steps { job, .. } if *job == lint)),
        "{asked:?}"
    );
    press(&mut d, "q");
    later(30);
    assert_eq!(
        fetches(&d.wake()),
        [Job::Checks(item(15111))],
        "none once closed"
    );
}

/// Wakes this test's Detail when it asked to be woken, `answer` answering
/// each ask it makes; the waits it asked for, until it stops asking or
/// `limit` asks.
fn poll_waits(
    d: &mut Detail,
    first: Option<Duration>,
    limit: usize,
    answer: &mut dyn FnMut(&mut Detail) -> Vec<Effect>,
) -> Vec<u64> {
    let mut waits = Vec::new();
    let mut wait = first;
    for _ in 0..limit {
        let Some(t) = wait else { break };
        later(t.as_secs() as i64);
        let effects = d.wake();
        if fetches(&effects).is_empty() {
            break;
        }
        let answered = answer(d);
        wait = wakes_in(&answered).or(wakes_in(&effects));
        if let Some(t) = wait {
            waits.push(t.as_secs());
        }
    }
    waits
}

#[test]
fn polls_wait_longer_while_nothing_changes_and_start_over_when_asked() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    let first = wakes_in(&press(&mut d, "4"));
    let mut same = |d: &mut Detail| checks_came(d, running_checks());
    assert_eq!(
        poll_waits(&mut d, first, 6, &mut same),
        [20, 40, 80, 120, 120, 120]
    );
    let mut changed = running_checks();
    changed[0].jobs[1].outcome = Outcome::Running;
    assert_eq!(
        wakes_in(&checks_came(&mut d, changed)),
        Some(POLL),
        "a change"
    );
    later(120);
    assert_eq!(wakes_in(&press(&mut d, "R")), Some(POLL), "R");
}

#[test]
fn a_check_that_may_never_report_stops_being_asked_for_after_15_min() {
    clock(now());
    let mut d = pr();
    let (_, _, mut checks, _) = crate::forge::github::sample().unwrap();
    checks.push(status("ci/expected", Outcome::Waiting));
    checks_came(&mut d, checks.clone());
    let first = wakes_in(&press(&mut d, "4"));
    let mut same = |d: &mut Detail| checks_came(d, checks.clone());
    let waits = poll_waits(&mut d, first, 50, &mut same);
    assert_eq!(waits.len(), 10, "{waits:?}");
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("Stopped checking: nothing changed in 15 min · R checks again"),
        "{shown}"
    );
    let effects = press(&mut d, "R");
    assert_eq!(wakes_in(&effects), Some(POLL));
    assert!(!screen(&d, 100, 30).contains("Stopped checking"));
}

#[test]
fn watching_stops_after_two_hours_without_the_person_asking() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    let first = wakes_in(&press(&mut d, "4"));
    let mut minute = 0i64;
    let mut moving = |d: &mut Detail| {
        minute += 1;
        let mut checks = running_checks();
        checks[0].jobs[0].started = Some(now() + jiff::SignedDuration::from_mins(minute));
        checks_came(d, checks)
    };
    let waits = poll_waits(&mut d, first, 2000, &mut moving);
    assert!(waits.iter().all(|&w| w == 10), "it keeps changing");
    assert_eq!(waits.len(), 719, "two hours of asks every 10 s");
    assert!(screen(&d, 100, 30).contains("Stopped checking after 2 h · R checks again"));
}

#[test]
fn githubs_rate_limit_pauses_the_polls() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4");
    let job = govulncheck(&d);
    press(&mut d, "\r");
    steps_came(&mut d, job, running(3));
    later(10);
    assert!(!fetches(&d.wake()).is_empty());
    let limited = Err(ForgeError::RateLimited("API rate limit exceeded".into()));
    let effects = d.done(&Done::Checks {
        item: item(15111),
        result: limited.clone(),
    });
    assert_eq!(wakes_in(&effects), Some(Duration::from_secs(60)));
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("GitHub's rate limit: checking again in"),
        "{shown}"
    );
    let effects = steps_came(&mut d, job, running(4));
    assert_eq!(
        wakes_in(&effects),
        Some(Duration::from_secs(60)),
        "a change doesn't ask sooner"
    );
    later(30);
    assert!(
        fetches(&d.wake()).is_empty(),
        "nor does a wake inside the pause"
    );
    later(30);
    assert!(!fetches(&d.wake()).is_empty());
    let effects = d.done(&Done::Checks {
        item: item(15111),
        result: limited,
    });
    assert_eq!(
        wakes_in(&effects),
        Some(Duration::from_secs(120)),
        "again: twice as long"
    );
}

/// While a job is open, its steps are asked for on the poll's waits, an
/// unchanged answer counting as no change, and the checks under it every
/// 2 min; closed, the checks go back to the poll's waits.
#[test]
fn an_open_jobs_steps_keep_the_polls_waits_and_its_checks_come_every_2_min() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4");
    let job = govulncheck(&d);
    press(&mut d, "\r");
    steps_came(&mut d, job, running(3));
    let (mut steps, mut checks) = (Vec::new(), Vec::new());
    let mut wait = Some(POLL);
    while let Some(t) = wait.filter(|_| crate::clock::now().duration_since(now()).as_secs() < 300) {
        later(t.as_secs() as i64);
        let at = crate::clock::now().duration_since(now()).as_secs();
        let mut effects = d.wake();
        let asked = fetches(&effects);
        for asked in &asked {
            match asked {
                Job::Checks(_) => {
                    checks.push(at);
                    effects.extend(checks_came(&mut d, running_checks()));
                }
                Job::Steps { .. } => {
                    steps.push(at);
                    effects.extend(d.done(&Done::Steps {
                        item: item(15111),
                        job,
                        result: Ok(JobAnswer::Unchanged),
                    }));
                }
                other => panic!("{other:?}"),
            }
        }
        wait = effects.iter().rev().find_map(|e| match e {
            Effect::WakeIn(t) => Some(*t),
            _ => None,
        });
    }
    assert_eq!(
        steps,
        [10, 20, 40, 80, 160, 280],
        "the steps on the poll's waits"
    );
    assert_eq!(checks, [120, 240, 360], "the checks every 2 min");
    assert!(screen(&d, 100, 40).contains(" ▌ ▾ ●  Set up Go"));

    press(&mut d, "\x1b");
    let tick = d.poll.next().unwrap();
    clock(tick);
    assert_eq!(
        fetches(&d.wake()),
        [Job::Checks(item(15111))],
        "the list's checks on the poll's waits"
    );
}

#[test]
fn o_opens_only_web_links() {
    let mut d = pr();
    press(&mut d, "4");
    let mut open = |url: &str| {
        if let Some(groups) = d.checks.value.as_mut() {
            groups[0].jobs[0].url = Some(url.into());
        }
        press(&mut d, "o")
    };
    for url in ["https://ci.example/1", "HTTP://ci.example/1"] {
        assert!(
            matches!(open(url).as_slice(), [Effect::OpenBrowser(u)] if u == url),
            "{url}"
        );
    }
    for url in [
        "-a Calculator",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ci.example/1",
        "",
    ] {
        let effects = open(url);
        assert!(
            matches!(effects.as_slice(), [Effect::Warn(w)] if w.starts_with("Not opening")),
            "{url}: {effects:?}"
        );
    }
}

#[test]
fn copy_keys_give_the_checkout_command_link_and_number() {
    let copied = |d: &mut Detail, c: &str| match press(d, c).as_slice() {
        [Effect::Copy { text, .. }] => text.clone(),
        other => panic!("{other:?}"),
    };
    let mut d = pr();
    assert_eq!(copied(&mut d, "y"), "gh pr checkout 15111 -R cli/cli");
    assert_eq!(copied(&mut d, "Y"), "https://github.com/cli/cli/pull/15111");
    assert_eq!(copied(&mut d, "n"), "cli/cli#15111");
    d.here = Some(cli());
    assert_eq!(copied(&mut d, "y"), "gh pr checkout 15111");
    assert_eq!(copied(&mut d, "n"), "#15111");
}

#[test]
fn going_back_pops_or_quits_when_opened_alone() {
    let mut d = pr();
    assert!(matches!(press(&mut d, "q").as_slice(), [Effect::Pop]));
    let (mut alone, _) = Detail::new(item(1), None, None, true);
    assert!(matches!(
        press(&mut alone, "\x1b").as_slice(),
        [Effect::Quit]
    ));
}

#[test]
fn the_code_tab_opens_the_prs_diff_here_at_the_picked_file() {
    let mut d = pr();
    press(&mut d, "5");
    let shown = screen(&d, 100, 20);
    assert!(shown.contains("▌ 2 files changed  +35 −2"), "{shown}");
    assert!(
        shown.contains("   M  pkg/cmd/issue/develop/develop_test.go"),
        "{shown}"
    );
    let opened = |effects: Vec<Effect>| {
        let [Effect::Open(open)] = <[Effect; 1]>::try_from(effects).unwrap() else {
            panic!("an opener");
        };
        let home = tempfile::tempdir().unwrap();
        open(&crate::paths::Dirs::under(home.path())).unwrap()
    };
    let effects = opened(press(&mut d, "\r"));
    assert!(matches!(effects[0], Effect::Push(_)), "{effects:?}");
    assert!(
        matches!(&fetches(&effects)[..], [Job::Diff(crate::diff::Job::Load { spec, .. })]
            if spec.source == crate::diff::source::Source::Pr(item(15111))),
        "{effects:?}"
    );

    press(&mut d, "j");
    let shown = screen(&d, 100, 20);
    assert!(
        shown.contains("▌ M  pkg/cmd/issue/develop/develop.go"),
        "{shown}"
    );
    assert!(matches!(opened(press(&mut d, "\r"))[0], Effect::Push(_)));
    assert!(
        matches!(press(&mut d, "o").as_slice(), [Effect::OpenBrowser(u)] if u.ends_with("/pull/15111/files"))
    );
}

#[test]
fn s_offers_the_send_actions_that_apply_to_the_pr() {
    let mut d = pr();
    let [Effect::ToAgent(crate::view::app::ToAgent::Menu(facts))] =
        <[Effect; 1]>::try_from(press(&mut d, "s")).unwrap()
    else {
        panic!("the send menu");
    };
    let home = tempfile::tempdir().unwrap();
    let dirs = crate::paths::Dirs::under(home.path());
    let Some(Effect::Push(menu)) = crate::pulls::sendmenu::open(facts, &dirs).unwrap().pop() else {
        panic!("a menu");
    };
    let mut terminal = Terminal::new(TestBackend::new(70, 6)).unwrap();
    terminal
        .draw(|f| menu.draw(f, f.area(), crate::view::app::Paint::at(now())))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let text: String = (0..6)
        .flat_map(|y| (0..70).map(move |x| (x, y)))
        .map(|(x, y)| buffer[(x, y)].symbol().to_owned())
        .collect();
    assert!(text.contains("1  Address review comments"), "{text}");
    assert!(text.contains("2  Fix failing check"), "{text}");
    assert!(
        matches!(press(&mut issue(), "s").as_slice(), [Effect::Say(s)] if s == "Sending to an agent works on PRs")
    );
}

#[test]
fn pasted_text_goes_into_the_comment_box() {
    let mut d = pr();
    press(&mut d, "c");
    d.paste("line one\nline two");
    assert_eq!(
        acts(&press(&mut d, "\r")),
        [Action::Comment {
            body: "line one\nline two".into()
        }]
    );
}

#[test]
fn a_partial_detail_shows_githubs_warning() {
    let mut d = pr();
    assert_eq!(
        draw::status(&d, crate::view::app::Paint::at(now())).to_string(),
        ""
    );
    if let Some(detail) = d.detail.value.as_mut() {
        detail.warning = Some("GitHub said: You do not have permission".into());
    }
    assert_eq!(
        draw::status(&d, crate::view::app::Paint::at(now())).to_string(),
        "   GitHub said: You do not have permission"
    );
}

#[test]
fn a_merge_refused_because_the_head_moved_says_to_reload() {
    let mut d = pr();
    let effects = d.done(&Done::Acted {
        item: item(15111),
        action: squash(),
        result: Err(ForgeError::HeadMoved),
    });
    assert!(
        matches!(effects.as_slice(), [Effect::Warn(w)] if w == "Couldn't merge cli/cli#15111: the PR changed since you loaded it; press R to reload"),
        "{effects:?}"
    );
}

/// cli/cli#15111 opened with a copy saved five minutes before `now()`.
fn opened_on_a_saved_copy() -> Detail {
    let (mut d, effects) = Detail::new(item(15111), None, None, false);
    assert_eq!(effects.len(), 2, "it still fetches both: {effects:?}");
    let fetched = now() - jiff::SignedDuration::from_mins(5);
    let saved = [
        PartData::Detail(Box::new(recorded("detail-pr.json", 15111).unwrap())),
        PartData::Threads(github("threads.json").threads(&item(15111)).unwrap()),
        PartData::Checks(github("checks.json").checks(&item(15111)).unwrap()),
    ];
    for data in saved {
        d.done(&Done::Saved {
            item: item(15111),
            saved: crate::pulls::cache::Saved { fetched, data },
        });
    }
    d
}

#[test]
fn a_saved_copy_paints_at_once_and_says_its_refreshing() {
    let mut d = opened_on_a_saved_copy();
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("Status") && !shown.contains("Loading…"),
        "{shown}"
    );
    assert_eq!(
        d.status(crate::view::app::Paint::at(now())).to_string(),
        "   Refreshing… showing the copy saved 5m ago"
    );
    let relative = crate::view::app::Paint {
        now: now(),
        design: crate::view::design::Design {
            dates: crate::view::design::Dates::Relative,
            ..crate::view::design::Design::default()
        },
    };
    assert_eq!(
        d.status(relative).to_string(),
        "   Refreshing… showing the copy saved 5m",
        "dates as the design has them"
    );

    for key in ["m", "x", "a", "4r"] {
        assert!(
            matches!(press(&mut d, key).last(), Some(Effect::Say(s)) if s == "Refreshing cli/cli#15111… actions wait for the current copy"),
            "{key} waits for the fresh copy"
        );
        d.tab = Tab::Summary;
    }
    assert!(matches!(d.mode, Mode::Browse));

    d.done(&Done::Detail {
        item: item(15111),
        result: recorded("detail-pr.json", 15111),
    });
    d.done(&Done::Threads {
        item: item(15111),
        result: github("threads.json").threads(&item(15111)),
    });
    d.done(&Done::Checks {
        item: item(15111),
        result: github("checks.json").checks(&item(15111)),
    });
    assert_eq!(d.status(crate::view::app::Paint::at(now())).to_string(), "");
    press(&mut d, "m");
    assert!(matches!(d.mode, Mode::Choose { .. }), "merge works now");
}

#[test]
fn a_failed_refresh_keeps_the_saved_copy_and_says_why() {
    let mut d = opened_on_a_saved_copy();
    d.done(&Done::Detail {
        item: item(15111),
        result: Err(ForgeError::Network("couldn't reach GitHub".into())),
    });
    assert!(screen(&d, 100, 30).contains("Status"), "still shown");
    assert_eq!(
        d.status(crate::view::app::Paint::at(now())).to_string(),
        "   Couldn't refresh cli/cli#15111: network error: couldn't reach GitHub · showing the copy saved 5m ago"
    );
    assert!(
        matches!(press(&mut d, "x").as_slice(), [Effect::Say(s)] if s == "cli/cli#15111 shows a saved copy; R loads the current one before acting"),
        "closing waits for a current copy"
    );
    press(&mut d, "c");
    assert!(
        matches!(
            d.mode,
            Mode::Compose {
                what: Compose::Comment,
                ..
            }
        ),
        "a comment depends on nothing that changes, so it works on a saved copy"
    );
}

#[test]
fn a_saved_copy_never_replaces_a_fresh_one() {
    let mut d = pr();
    d.done(&Done::Saved {
        item: item(15111),
        saved: crate::pulls::cache::Saved {
            fetched: now(),
            data: PartData::Threads(vec![]),
        },
    });
    assert!(!d.threads.value.as_ref().unwrap().is_empty());
    assert_eq!(d.status(crate::view::app::Paint::at(now())).to_string(), "");
}

#[test]
fn a_long_title_wraps_to_two_lines_above_its_state_and_the_tabs() {
    let mut d = pr();
    d.detail.value.as_mut().unwrap().title = "word ".repeat(40);
    let shown = screen(&d, 60, 20);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[0], "", "{shown}");
    assert!(
        lines[1].starts_with("   word word") && !lines[1].contains('…'),
        "{shown}"
    );
    assert!(
        lines[2].starts_with("   word") && lines[2].ends_with('…'),
        "{shown}"
    );
    assert!(lines[3].contains("cli/cli#15111"), "{shown}");
    assert!(lines[4].trim_start().starts_with("Summary"), "{shown}");
    d.detail.value.as_mut().unwrap().title = "Short".into();
    let shown = screen(&d, 60, 20);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines[1], "   Short", "{shown}");
    assert!(lines[2].contains("cli/cli#15111"), "{shown}");
}

#[test]
fn the_summary_drops_template_comments_and_rules_off_code() {
    let mut d = pr();
    d.detail.value.as_mut().unwrap().body =
        "<!--\nDescribe the change.\n-->\n\n## Change\n\n```rust\nfn main() {}\n```\n".into();
    let shown = screen(&d, 80, 40);
    assert!(!shown.contains("Describe the change"), "{shown}");
    let lines: Vec<&str> = shown.lines().collect();
    let heading = lines.iter().position(|l| *l == "   Change").expect(&shown);
    assert!(lines[heading + 1].starts_with("   ────"), "{shown}");
    assert!(lines.contains(&"   ┃ fn main() {}"), "{shown}");
}

#[test]
fn a_wide_pane_centres_the_page_and_its_key_line() {
    let d = pr();
    let mut terminal = Terminal::new(TestBackend::new(160, 30)).unwrap();
    terminal
        .draw(|f| {
            crate::view::app::draw_screen(f, f.area(), &d, None, crate::view::app::Paint::at(now()))
        })
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let row = |y: u16| -> String { (0..160).map(|x| buffer[(x, y)].symbol()).collect() };
    let title = d.detail.value.as_ref().unwrap().title.clone();
    assert_eq!(row(1).trim_end(), format!("{}{title}", " ".repeat(33)));
    let keys = row(29);
    assert!(
        keys.starts_with(&format!("{}←→ tabs", " ".repeat(33))),
        "{keys}"
    );
    assert!(
        (130..160).all(|x| buffer[(x, 2)].symbol() == " "),
        "nothing right of the column"
    );
}

#[test]
fn the_key_line_stays_in_the_column_dropping_whole_hints_and_keeping_the_help_key() {
    let d = pr();
    for width in [30, 40, 60, 80, 100, 160, 235] {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        terminal
            .draw(|f| {
                crate::view::app::draw_screen(
                    f,
                    f.area(),
                    &d,
                    None,
                    crate::view::app::Paint::at(now()),
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let keys: String = (0..width).map(|x| buffer[(x, 19)].symbol()).collect();
        let full = draw::keys(&d).to_string();
        let hints: Vec<&str> = full.trim().split(" · ").collect();
        let parts: Vec<&str> = keys.trim().split(" · ").collect();
        assert_eq!(parts.last(), Some(&"? keys"), "{keys:?}");
        assert!(parts.len() < hints.len(), "{keys:?}");
        let (shown, help) = parts.split_at(parts.len() - 1);
        assert_eq!(shown, &hints[..shown.len()], "{keys:?}");
        assert_eq!(help, ["? keys"]);
        let right = (width - width.min(100)) / 2 + width.min(100);
        for y in 0..20 {
            assert!(
                (right..width).all(|x| buffer[(x, y)].symbol() == " "),
                "nothing right of the column at {width}, row {y}"
            );
        }
    }
}

#[test]
fn a_title_without_spaces_still_wraps_to_its_second_line() {
    let mut d = pr();
    let cjk = "日本語のタイトルを二行目まで折り返して表示するためのとても長いテキストです";
    let long_word = format!("{} and more", "x".repeat(70));
    for title in [cjk.to_owned(), long_word] {
        d.detail.value.as_mut().unwrap().title = title.clone();
        let shown = screen(&d, 40, 20);
        let lines: Vec<&str> = shown.lines().collect();
        // A wide character's second cell reads as a space.
        assert!(
            lines[1].chars().count() >= 38 && !lines[1].contains('…'),
            "the first line fills up: {shown}"
        );
        assert!(
            lines[2].starts_with("   ") && lines[2].ends_with('…'),
            "{shown}"
        );
        assert!(lines[3].contains("cli/cli#15111"), "{shown}");
    }
    d.detail.value.as_mut().unwrap().title =
        "Fix 日本語 handling in the very long title here".into();
    let shown = screen(&d, 40, 20);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(
        lines[1], "   Fix 日 本 語  handling in the very long",
        "{shown}"
    );
    assert_eq!(lines[2], "   title here", "{shown}");
}

#[test]
fn a_step_scrolled_to_the_top_shows_its_own_row_there() {
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    log_came(&mut d, job);
    let rows = rows_from(&screen(&d, 100, 80), "Set up job");
    let post = rows
        .iter()
        .position(|r| r.contains("Post Set up Go"))
        .unwrap();
    d.log.as_ref().unwrap().scroll_to(post);
    let shown = screen(&d, 100, 11);
    let body = rows_from(&shown, "Failed after");
    assert!(body[2].contains("▸ –  Post Set up Go"), "{shown}");
    assert!(!shown.contains("Check Go vulnerabilities"), "{shown}");
    d.log.as_ref().unwrap().scroll_to(post - 1);
    let shown = screen(&d, 100, 11);
    assert!(
        rows_from(&shown, "Failed after")[2].contains("▾ ✗  Check Go vulnerabilities"),
        "inside a step, its row stays on top:\n{shown}"
    );
}

#[test]
fn a_poll_while_the_log_downloads_doesnt_ask_for_it_again() {
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    steps_came(&mut d, job, running(3));
    let (_, _, mut done, _) = crate::forge::github::sample().unwrap();
    let lint = &mut done[0].jobs[1];
    lint.outcome = Outcome::Running;
    lint.finished = None;
    let log = Job::Log {
        item: item(15111),
        job,
    };
    let effects = checks_came(&mut d, done.clone());
    assert!(fetches(&effects).contains(&log), "it finished");
    let effects = checks_came(&mut d, done);
    assert!(fetches(&effects).is_empty(), "the log is on its way");
    assert!(
        effects.iter().any(|e| matches!(e, Effect::WakeIn(_))),
        "lint still runs"
    );
}

#[test]
fn a_finished_jobs_log_that_failed_to_load_is_asked_for_again_a_few_times() {
    clock(now());
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    let log = Job::Log {
        item: item(15111),
        job,
    };
    let failed = |d: &mut Detail| {
        d.done(&Done::Log {
            item: item(15111),
            job,
            result: Err(ForgeError::Failed("HTTP 404: Not Found".into())),
        })
    };
    for _ in 0..3 {
        let effects = failed(&mut d);
        assert!(
            matches!(effects.as_slice(), [Effect::WakeIn(t)] if *t == POLL),
            "not uploaded yet, perhaps: {effects:?}"
        );
        later(10);
        assert_eq!(fetches(&d.wake()), std::slice::from_ref(&log));
    }
    assert!(failed(&mut d).is_empty(), "a log that isn't there stops");
    later(10);
    assert!(fetches(&d.wake()).is_empty());
    assert!(screen(&d, 100, 40).contains("Couldn't load the log: HTTP 404"));
    assert_eq!(
        fetches(&press(&mut d, "R")).last(),
        Some(&log),
        "R still does"
    );
}

/// The README's tables for a PR or an issue: rows of `|` lines, split at
/// any other line.
fn readme_tables() -> Vec<Vec<&'static str>> {
    let readme = include_str!("../../../README.md");
    let section = readme
        .split("### A PR or an issue")
        .nth(1)
        .and_then(|s| s.split("\n### ").next())
        .unwrap();
    let mut tables: Vec<Vec<&str>> = vec![];
    let mut in_table = false;
    for line in section.lines() {
        match (line.starts_with('|'), in_table) {
            (true, false) => tables.push(vec![line]),
            (true, true) => tables.last_mut().unwrap().push(line),
            _ => {}
        }
        in_table = line.starts_with('|');
    }
    tables
}

#[test]
fn the_readme_lists_the_page_keys_in_one_table_and_an_open_checks_after_it() {
    let tables = readme_tables();
    let has = |table: &[&str], key: &str| table.iter().any(|r| r.starts_with(key));
    assert!(tables[0][0].starts_with("| Key | Action |"), "{tables:?}");
    for key in ["| n |", "| R |", "| q, Esc |", "| Y |"] {
        assert!(has(&tables[0], key), "{key} in the page's keys: {tables:?}");
    }
    assert!(tables[1][0].starts_with("| Key in an open check |"));
    assert!(!has(&tables[1], "| R |"), "{:?}", tables[1]);
}

/// govulncheck finished, as the checks say; lint still runs.
fn lint_running() -> Vec<CheckGroup> {
    let (_, _, mut checks, _) = crate::forge::github::sample().unwrap();
    let lint = &mut checks[0].jobs[1];
    lint.outcome = Outcome::Running;
    lint.finished = None;
    checks
}

/// govulncheck runs with its job open at step 3, the tick 2 min on asks
/// for the checks and its steps, and the checks come back with it done.
fn ended_while_its_steps_were_asked(d: &mut Detail) -> u64 {
    checks_came(d, running_checks());
    press(d, "4\r");
    let job = govulncheck(d);
    steps_came(d, job, running(3));
    later(120);
    let asked = fetches(&d.wake());
    assert_eq!(
        asked,
        [
            Job::Checks(item(15111)),
            steps_job(job, Some("W/\"145313631391\""))
        ]
    );
    let (_, _, done, _) = crate::forge::github::sample().unwrap();
    let effects = checks_came(d, done);
    assert_eq!(
        fetches(&effects),
        [Job::Log {
            item: item(15111),
            job
        }],
        "its steps are on their way already"
    );
    job
}

/// The tick's steps answer was read a moment before the job ended (or
/// GitHub's REST lags its GraphQL): the checks say it failed, its own
/// answer has it running.
#[test]
fn steps_read_just_before_the_job_ended_are_asked_for_again() {
    clock(now());
    let mut d = pr();
    let job = ended_while_its_steps_were_asked(&mut d);
    let effects = steps_came(&mut d, job, running(4));
    assert_eq!(wakes_in(&effects), Some(POLL), "asked again soon");
    log_came(&mut d, job);
    later(10);
    assert_eq!(
        fetches(&d.wake()),
        [steps_job(job, Some("W/\"145313631391\""))],
        "its steps alone: every check is done"
    );
    steps_came(&mut d, job, govulncheck_run());
    let shown = screen(&d, 100, 60);
    assert!(shown.contains("▾ ✗  Check Go vulnerabilities"), "{shown}");
    assert!(shown.contains("▸ –  Post Set up Go"), "{shown}");
    assert!(
        !rows_from(&shown, "Failed after").concat().contains('●'),
        "nothing runs:\n{shown}"
    );
    for _ in 0..3 {
        later(120);
        assert!(fetches(&d.wake()).is_empty(), "nothing is left to ask");
    }
}

#[test]
fn steps_that_stay_behind_the_checks_are_asked_for_three_times_then_the_whole_log_shows() {
    clock(now());
    let mut d = pr();
    let job = ended_while_its_steps_were_asked(&mut d);
    steps_came(&mut d, job, running(4));
    log_came(&mut d, job);
    for _ in 0..3 {
        later(10);
        assert_eq!(
            fetches(&d.wake()),
            [steps_job(job, Some("W/\"145313631391\""))]
        );
        d.done(&Done::Steps {
            item: item(15111),
            job,
            result: Ok(JobAnswer::Unchanged),
        });
    }
    for _ in 0..3 {
        later(120);
        assert!(fetches(&d.wake()).is_empty(), "three times at most");
    }
    let shown = screen(&d, 100, 60);
    assert!(
        !rows_from(&shown, "Failed after").concat().contains('●'),
        "nothing runs:\n{shown}"
    );
    assert!(shown.contains("▾ ✗  Log"), "{shown}");
    assert!(
        shown.contains("Process completed with exit code 1."),
        "at its last error:\n{shown}"
    );
    press(&mut d, "g");
    assert!(
        screen(&d, 100, 60).contains("Couldn't load the steps:"),
        "{shown}"
    );
    assert_eq!(
        fetches(&press(&mut d, "R")).last(),
        Some(&steps_job(job, None)),
        "R asks again"
    );
}

/// The checks see the job end and its log and steps go out together; the
/// log lands first, while the steps still have it at step 3.
#[test]
fn a_log_that_comes_before_the_final_steps_opens_at_their_last_error() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    steps_came(&mut d, job, running(3));
    let (_, _, done, _) = crate::forge::github::sample().unwrap();
    let effects = checks_came(&mut d, done);
    assert_eq!(
        fetches(&effects),
        [
            Job::Log {
                item: item(15111),
                job
            },
            steps_job(job, Some("W/\"145313631391\""))
        ]
    );
    log_came(&mut d, job);
    steps_came(&mut d, job, govulncheck_run());
    let shown = screen(&d, 100, 30);
    assert!(
        shown.contains("40  Error: Process completed with exit code 1."),
        "{shown}"
    );
    assert!(
        shown.contains(" ▌ ▾ ✗  Check Go vulnerabilities"),
        "the failed step opens, picked:\n{shown}"
    );
}

/// A fork's job (404) or a token without Actions read (403): the steps of
/// a finished job that won't load are asked for once a tick at most, and
/// three times again by themselves, then its log shows under one row.
#[test]
fn a_finished_jobs_steps_that_fail_are_asked_for_once_a_tick_three_times_at_most() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, lint_running());
    press(&mut d, "4");
    let effects = press(&mut d, "\r");
    let job = govulncheck(&d);
    assert_eq!(fetches(&effects)[0], steps_job(job, None));
    log_came(&mut d, job);
    let gone = |d: &mut Detail| {
        d.done(&Done::Steps {
            item: item(15111),
            job,
            result: Err(ForgeError::Failed("GitHub said: Not Found".into())),
        })
    };
    gone(&mut d);
    let mut asks = 0;
    for _ in 0..30 {
        later(10);
        let mut queue = fetches(&d.wake());
        let mut asked = Vec::new();
        while let Some(fetch) = queue.pop() {
            let effects = match &fetch {
                Job::Steps { .. } => gone(&mut d),
                Job::Checks(_) => checks_came(&mut d, lint_running()),
                _ => vec![],
            };
            queue.extend(fetches(&effects));
            asked.push(fetch);
        }
        let steps = asked
            .iter()
            .filter(|j| matches!(j, Job::Steps { .. }))
            .count();
        assert!(steps <= 1, "{asked:?}");
        asks += steps;
    }
    assert_eq!(asks, 3, "three times again, then no more");
    let shown = screen(&d, 100, 60);
    assert!(shown.contains("▾ ✗  Log"), "{shown}");
    assert!(
        shown.contains("Process completed with exit code 1."),
        "{shown}"
    );
    press(&mut d, "g");
    assert!(
        screen(&d, 100, 60).contains("Couldn't load the steps: GitHub said: Not Found"),
        "{shown}"
    );
    assert_eq!(
        fetches(&press(&mut d, "R")).last(),
        Some(&steps_job(job, None)),
        "R asks again"
    );
}

#[test]
fn a_log_the_rate_limit_refused_is_asked_for_again_after_the_pause() {
    clock(now());
    let mut d = pr();
    let job = open_govulncheck(&mut d);
    let log = Job::Log {
        item: item(15111),
        job,
    };
    let effects = d.done(&Done::Log {
        item: item(15111),
        job,
        result: Err(ForgeError::RateLimited("API rate limit exceeded".into())),
    });
    assert_eq!(wakes_in(&effects), Some(Duration::from_secs(60)));
    assert!(
        screen(&d, 100, 30).contains("GitHub's rate limit: checking again in"),
        "the tab says so"
    );
    later(10);
    assert!(fetches(&d.wake()).is_empty(), "not inside the pause");
    later(50);
    assert_eq!(fetches(&d.wake()), std::slice::from_ref(&log));

    // A log retry already due waits out a pause another answer started.
    d.done(&Done::Log {
        item: item(15111),
        job,
        result: Err(ForgeError::Failed("HTTP 404: Not Found".into())),
    });
    later(5);
    d.done(&Done::Checks {
        item: item(15111),
        result: Err(ForgeError::RateLimited("API rate limit exceeded".into())),
    });
    later(5);
    assert!(fetches(&d.wake()).is_empty(), "inside the pause");
    later(120);
    assert_eq!(fetches(&d.wake()), [log]);
}

/// The head moved: the checks are the new commit's, without the open job,
/// which still runs; it's watched until it finishes.
#[test]
fn an_open_job_gone_from_the_checks_is_watched_until_it_finishes() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    steps_came(&mut d, job, running(3));
    let (_, _, mut moved, _) = crate::forge::github::sample().unwrap();
    moved[0].jobs.remove(0);
    checks_came(&mut d, moved.clone());
    later(120);
    assert_eq!(
        fetches(&d.wake()),
        [
            Job::Checks(item(15111)),
            steps_job(job, Some("W/\"145313631391\""))
        ]
    );
    checks_came(&mut d, moved);
    let effects = steps_came(&mut d, job, govulncheck_run());
    assert_eq!(
        fetches(&effects),
        [Job::Log {
            item: item(15111),
            job
        }],
        "it finished"
    );
    for _ in 0..3 {
        later(120);
        assert!(fetches(&d.wake()).is_empty(), "nothing is left to watch");
    }
}

/// The last check finishing doesn't bring the next wake sooner: there's
/// nothing left to ask for.
#[test]
fn the_last_check_finishing_doesnt_wake_the_tab_sooner() {
    clock(now());
    let mut d = pr();
    checks_came(&mut d, running_checks());
    let first = wakes_in(&press(&mut d, "4"));
    let mut same = |d: &mut Detail| checks_came(d, running_checks());
    assert_eq!(poll_waits(&mut d, first, 3, &mut same), [20, 40, 80]);
    later(5);
    let (_, _, done, _) = crate::forge::github::sample().unwrap();
    let effects = checks_came(&mut d, done);
    assert_eq!(wakes_in(&effects), Some(Duration::from_secs(75)));
}

/// A steps ask that failed once leaves the log under a stand-in row; the
/// retry's real steps then open the failed step at its last error, as if
/// the ask had never failed.
#[test]
fn steps_that_come_after_a_failed_ask_open_at_the_last_error() {
    clock(now());
    let mut d = pr();
    press(&mut d, "4\r");
    let job = govulncheck(&d);
    log_came(&mut d, job);
    d.done(&Done::Steps {
        item: item(15111),
        job,
        result: Err(ForgeError::Failed("HTTP 502".into())),
    });
    later(10);
    d.wake();
    steps_came(&mut d, job, govulncheck_run());
    let shown = screen(&d, 100, 30);
    let fresh = {
        let mut e = pr();
        press(&mut e, "4\r");
        log_came(&mut e, job);
        steps_came(&mut e, job, govulncheck_run());
        screen(&e, 100, 30)
    };
    assert!(
        shown.contains("40  Error: Process completed with exit code 1."),
        "{shown}"
    );
    assert_eq!(shown, fresh);
}

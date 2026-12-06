use super::*;
use crate::forge::{CheckJob, Outcome, Step};

/// A job of cli/cli#15111's recorded checks, by id.
fn job(id: u64) -> CheckJob {
    let (_, _, checks, _) = crate::forge::github::sample().unwrap();
    checks
        .into_iter()
        .flat_map(|g| g.jobs)
        .find(|j| j.id == Some(id))
        .unwrap()
}

/// cli/cli's govulncheck job on Linux: failed in its fourth step, with a
/// skipped post step.
const GOVULNCHECK: u64 = 145313631391;
/// cli/cli's integration tests on Windows: `\r\n` line ends, colour
/// escapes, and a composite action whose inner steps repeat `Run` and
/// `Post job cleanup.`.
const WINDOWS: u64 = 145313665102;

fn govulncheck() -> (CheckJob, JobLog) {
    let log = JobLog::parse(include_bytes!("../github/fixtures/job-log.txt"));
    (job(GOVULNCHECK), log)
}

fn windows() -> (CheckJob, JobLog) {
    let log = JobLog::parse(include_bytes!("../github/fixtures/job-log-windows.txt"));
    (job(WINDOWS), log)
}

/// Each step's name, and the first and last thing shown in it: a line's
/// text, or a group's title.
fn outline(job: &CheckJob, steps: &[StepLog]) -> Vec<(String, String, String)> {
    let shown = |item: &Item| match item {
        Item::Line(line) => line.text.clone(),
        Item::Group { title, .. } => format!("▸ {title}"),
    };
    let cut = |text: String| text.chars().take(40).collect::<String>();
    job.steps
        .iter()
        .zip(steps)
        .map(|(step, log)| {
            (
                step.name.clone(),
                log.items.first().map(shown).map(cut).unwrap_or_default(),
                log.items.last().map(shown).map(cut).unwrap_or_default(),
            )
        })
        .collect()
}

fn errors(log: &StepLog) -> Vec<&str> {
    log.items
        .iter()
        .flat_map(|item| match item {
            Item::Line(line) => std::slice::from_ref(line),
            Item::Group { lines, .. } => lines.as_slice(),
        })
        .filter(|l| l.kind == LineKind::Error)
        .map(|l| l.text.as_str())
        .collect()
}

#[test]
fn a_failed_linux_job_splits_into_its_steps() {
    let (job, log) = govulncheck();
    let steps = log.split(&job.steps);
    let s = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(
        outline(&job, &steps),
        [
            s(
                "Set up job",
                "Current runner version: '2.338.2'",
                "Complete job name: govulncheck"
            ),
            s(
                "Check out code",
                "▸ Run actions/checkout@3d3c42e5aac5ba805",
                "181e00e700ce0becc1c08f04a0d68b2a39939b8b"
            ),
            s(
                "Set up Go",
                "▸ Run actions/setup-go@b7ad1dad31e06c592",
                "▸ go env"
            ),
            s(
                "Check Go vulnerabilities",
                "▸ Run govulncheck_version=$(grep -E '^v[",
                "Process completed with exit code 1."
            ),
            s("Post Set up Go", "", ""),
            s(
                "Post Check out code",
                "Post job cleanup.",
                "Removing credentials config '/home/runne"
            ),
            s(
                "Complete job",
                "Cleaning up orphan processes",
                "Cleaning up orphan processes"
            ),
        ]
    );
    let failed = &steps[3];
    assert_eq!(errors(failed).len(), 13);
    assert!(errors(failed)[0].contains("connection.go:118:33"));
    assert!(steps.iter().all(|s| !s.cut));
}

#[test]
fn a_composite_actions_inner_steps_stay_in_its_step_on_windows() {
    let (job, log) = windows();
    assert!(
        log.lines
            .iter()
            .all(|l| !l.text.contains('\r') && !l.text.contains('\x1b')),
        "line ends and escapes are gone"
    );
    let steps = log.split(&job.steps);
    let names: Vec<&str> = job.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Set up job",
            "Check out code",
            "Set up Go",
            "Build executable",
            "Run attestation command set integration tests",
            "Post Set up Go",
            "Post Check out code",
            "Complete job"
        ]
    );
    let titles = |log: &StepLog| -> Vec<String> {
        log.items
            .iter()
            .filter_map(|i| match i {
                Item::Group { title, .. } => Some(title.chars().take(30).collect()),
                Item::Line(_) => None,
            })
            .collect()
    };
    assert_eq!(
        titles(&steps[2]),
        [
            "Run ./.github/actions/setup-go",
            "Run actions/setup-go@b7ad1dad3",
            "go env",
            "Run restore_prefix=\"${PREFIX}-",
            "Run actions/cache/restore@caa2"
        ],
        "the composite's own Run line and its inner steps' are one step"
    );
    assert_eq!(titles(&steps[3]), ["Run make"]);
    assert!(
        matches!(&steps[2].items[0], Item::Line(l) if l.text == "Prepare all required actions"),
        "the composite fetches its actions in its own step: {:?}",
        steps[2].items[0]
    );
    assert!(
        steps[0]
            .items
            .iter()
            .any(|i| matches!(i, Item::Line(l) if l.text == "Prepare all required actions")),
        "as Set up job does"
    );
    let lines = |log: &StepLog| -> Vec<String> {
        log.items
            .iter()
            .filter_map(|i| match i {
                Item::Line(line) => Some(line.text.chars().take(30).collect()),
                Item::Group { .. } => None,
            })
            .collect()
    };
    assert_eq!(
        lines(&steps[5]),
        ["Post job cleanup.", "Post job cleanup."],
        "the inner action's post runs inside the composite's post step"
    );
    assert_eq!(lines(&steps[6])[0], "Post job cleanup.");
    assert!(lines(&steps[6])[1].starts_with("\"C:\\Program Files\\Git"));
    assert_eq!(lines(&steps[7]), ["Cleaning up orphan processes"]);
}

fn step(number: u32, name: &str, outcome: Outcome, from: &str, to: &str) -> Step {
    let at = |s: &str| Some(format!("2026-11-13T16:00:{s}Z").parse().unwrap());
    Step {
        number,
        name: name.into(),
        outcome,
        started: at(from),
        finished: at(to),
    }
}

fn raw(lines: &[&str]) -> JobLog {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    JobLog::parse(text.as_bytes())
}

/// An older runner writes no `##[start-action]`: a composite's inner `Run`
/// lines are told apart by time alone, and steps with the same name keep
/// their own lines.
#[test]
fn without_action_markers_time_tells_inner_runs_from_the_next_step() {
    let steps = [
        step(1, "Set up job", Outcome::Passed, "00", "01"),
        step(2, "Set up toolchain", Outcome::Passed, "01", "05"),
        step(3, "Run cargo test", Outcome::Failed, "05", "20"),
        step(4, "Run cargo test", Outcome::Skipped, "20", "20"),
        step(5, "Run cargo test", Outcome::Passed, "21", "22"),
        step(6, "Complete job", Outcome::Passed, "22", "22"),
    ];
    let log = raw(&[
        "2026-11-13T16:00:00.5Z Current runner version: '2.338.2'",
        "2026-11-13T16:00:01.2Z ##[group]Run ./.github/actions/setup",
        "2026-11-13T16:00:01.3Z ##[endgroup]",
        "2026-11-13T16:00:02.0Z ##[group]Run rustup toolchain install",
        "2026-11-13T16:00:02.1Z ##[endgroup]",
        "2026-11-13T16:00:04.0Z installed",
        "2026-11-13T16:00:05.4Z ##[group]Run cargo test",
        "2026-11-13T16:00:05.5Z ##[endgroup]",
        "2026-11-13T16:00:19.0Z ##[error]test parse ... FAILED",
        "2026-11-13T16:00:21.1Z ##[group]Run cargo test",
        "2026-11-13T16:00:21.2Z ##[endgroup]",
        "2026-11-13T16:00:21.9Z ok",
        "2026-11-13T16:00:22.1Z Cleaning up orphan processes",
    ]);
    let split = log.split(&steps);
    let count = |s: &StepLog| s.items.len();
    assert_eq!(
        split.iter().map(count).collect::<Vec<_>>(),
        [1, 3, 2, 0, 2, 1]
    );
    assert_eq!(errors(&split[2]), ["test parse ... FAILED"]);
    assert!(
        matches!(&split[1].items[1], Item::Group { title, .. } if title == "Run rustup toolchain install")
    );
}

#[test]
fn a_cut_log_starts_in_the_step_its_first_kept_line_is_in() {
    let (job, _) = govulncheck();
    let log = JobLog::parse_keeping(include_bytes!("../github/fixtures/job-log.txt"), 60);
    assert_eq!(log.dropped, 273 - 60);
    let steps = log.split(&job.steps);
    let cut: Vec<bool> = steps.iter().map(|s| s.cut).collect();
    assert_eq!(cut, [true, true, true, true, false, false, false]);
    assert!(steps[..3].iter().all(|s| s.items.is_empty()));
    assert_eq!(errors(&steps[3]).len(), 13, "the failure is in the tail");
    assert!(log.text().starts_with("… 213 earlier lines not shown\n"));
}

#[test]
fn a_log_without_timestamps_splits_by_its_markers() {
    let (job, log) = govulncheck();
    let plain = JobLog::parse(log.text().as_bytes());
    assert!(plain.lines.iter().all(|l| l.at.is_none()));
    let steps = plain.split(&job.steps);
    assert_eq!(errors(&steps[3]).len(), 13);
    assert!(
        matches!(&steps[6].items[0], Item::Line(l) if l.text == "Cleaning up orphan processes")
    );
}

#[test]
fn lines_lose_escapes_and_keep_a_progress_bars_last_drawing() {
    let log = raw(&[
        "2026-11-13T16:00:00.5Z \x1b[31mred\x1b[0m\tthen a tab",
        "2026-11-13T16:00:00.6Z  10%\r 50%\r100%\r",
        "2026-11-13T16:00:00.7Z ##[warning]careful",
        "no stamp here",
        "2026-11-13T16:00:00.8Z",
    ]);
    let shown: Vec<(&str, LineKind, bool)> = log
        .lines
        .iter()
        .map(|l| (l.text.as_str(), l.kind, l.at.is_some()))
        .collect();
    assert_eq!(
        shown,
        [
            ("red    then a tab", LineKind::Plain, true),
            ("100%", LineKind::Plain, true),
            ("careful", LineKind::Warning, true),
            ("no stamp here", LineKind::Plain, false),
            ("", LineKind::Plain, true),
        ]
    );
}

#[test]
fn a_running_jobs_queued_steps_and_an_empty_step_list_get_no_lines() {
    let steps = [
        step(1, "Set up job", Outcome::Passed, "00", "01"),
        Step {
            started: None,
            finished: None,
            ..step(2, "Run make", Outcome::Queued, "00", "00")
        },
    ];
    let log = raw(&["2026-11-13T16:00:00.5Z Current runner version: '2.338.2'"]);
    let split = log.split(&steps);
    assert_eq!(split[0].items.len(), 1);
    assert!(split[1].items.is_empty());
    assert!(log.split(&[]).is_empty());
}

#[test]
fn a_steps_text_is_its_lines_with_group_titles_and_labels() {
    let (job, log) = govulncheck();
    let steps = log.split(&job.steps);
    let text = steps[3].text();
    assert!(text.starts_with("Run govulncheck_version="), "{text}");
    assert!(text.ends_with("Error: Process completed with exit code 1.\n"));
    assert!(!text.contains("##["));
}

/// A step of the person's own named "Post …" is a main step: the runner
/// names a post step "Post " and the name of a step before it.
#[test]
fn a_main_step_named_post_gets_its_own_run_line() {
    let steps = [
        step(1, "Set up job", Outcome::Passed, "00", "01"),
        step(2, "Run tests", Outcome::Passed, "01", "05"),
        step(3, "Post coverage comment", Outcome::Failed, "05", "07"),
        step(4, "Post Run tests", Outcome::Passed, "07", "08"),
        step(5, "Complete job", Outcome::Passed, "08", "08"),
    ];
    let log = raw(&[
        "2026-11-13T16:00:00.5Z Current runner version: '2.338.2'",
        "2026-11-13T16:00:01.2Z ##[group]Run cargo test",
        "2026-11-13T16:00:01.3Z ##[endgroup]",
        "2026-11-13T16:00:04.0Z ok",
        "2026-11-13T16:00:05.4Z ##[group]Run gh pr comment --body-file coverage.md",
        "2026-11-13T16:00:05.5Z ##[endgroup]",
        "2026-11-13T16:00:06.0Z ##[error]HTTP 403",
        "2026-11-13T16:00:07.2Z Post job cleanup.",
        "2026-11-13T16:00:08.1Z Cleaning up orphan processes",
    ]);
    let split = log.split(&steps);
    assert!(
        matches!(&split[2].items[0], Item::Group { title, .. } if title.starts_with("Run gh pr comment")),
        "{:?}",
        split[2]
    );
    assert_eq!(errors(&split[2]), ["HTTP 403"]);
    assert_eq!(split[1].items.len(), 2, "{:?}", split[1]);
    assert!(matches!(&split[3].items[0], Item::Line(l) if l.text == "Post job cleanup."));
}

/// A log cut inside a step still moves on at the next step's `Run` line,
/// though the step's own `Run` line wasn't kept.
#[test]
fn a_cut_log_moves_on_at_the_next_steps_run_line() {
    let steps = [
        step(1, "Set up job", Outcome::Passed, "00", "01"),
        step(2, "Build", Outcome::Passed, "01", "05"),
        step(3, "Test", Outcome::Failed, "05", "09"),
        step(4, "Complete job", Outcome::Passed, "09", "09"),
    ];
    let text: String = [
        "2026-11-13T16:00:00.5Z Current runner version: '2.338.2'",
        "2026-11-13T16:00:01.2Z ##[group]Run make",
        "2026-11-13T16:00:01.3Z ##[endgroup]",
        "2026-11-13T16:00:03.0Z building",
        "2026-11-13T16:00:05.4Z ##[group]Run make test",
        "2026-11-13T16:00:05.5Z ##[endgroup]",
        "2026-11-13T16:00:08.0Z ##[error]test failed",
        "2026-11-13T16:00:09.1Z Cleaning up orphan processes",
    ]
    .iter()
    .map(|l| format!("{l}\n"))
    .collect();
    let log = JobLog::parse_keeping(text.as_bytes(), 5);
    assert_eq!(log.dropped, 3);
    let split = log.split(&steps);
    assert_eq!(split[1].items.len(), 1, "{:?}", split[1]);
    assert!(
        matches!(&split[2].items[0], Item::Group { title, .. } if title == "Run make test"),
        "{:?}",
        split[2]
    );
    assert_eq!(errors(&split[2]), ["test failed"]);
}

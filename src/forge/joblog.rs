//! A GitHub Actions job's log: the raw text parsed into timed, marked
//! lines, then dealt out to the job's steps the way GitHub's checks page
//! shows them, each step's `##[group]` sections folded inside it.

use super::{Outcome, Step};
use serde::{Deserialize, Serialize};

/// Lines of a log kept: the tail, where a failure is. A step whose start
/// falls before them says its earlier lines weren't kept.
const KEPT_LINES: usize = 20_000;

/// A job's log as the runner wrote it, its tail past [`KEPT_LINES`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLog {
    /// Lines left out before `lines`.
    pub dropped: usize,
    pub lines: Vec<LogLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    /// When the runner wrote it, for a line with a timestamp.
    pub at: Option<jiff::Timestamp>,
    pub kind: LineKind,
    /// Without its timestamp, marker or terminal escapes; a group's title.
    pub text: String,
}

/// What the runner marked a line as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineKind {
    Plain,
    /// A command a step ran, which the runner echoes.
    Command,
    Error,
    Warning,
    Notice,
    Debug,
    /// `##[group]`: opens a section titled by the line's text.
    Group,
    EndGroup,
    /// `##[start-action …]` and `##[end-action …]`: around a composite
    /// action's inner step, whose own `Run` and `Post job cleanup.` lines
    /// don't open a step of the job.
    StartAction,
    EndAction,
}

/// One step's share of a log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepLog {
    /// The log was cut inside or after this step's start, so its first
    /// lines weren't kept.
    pub cut: bool,
    pub items: Vec<Item>,
}

/// A line of a step, or a `##[group]` of them under a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Line(LogLine),
    Group { title: String, lines: Vec<LogLine> },
}

impl StepLog {
    /// The step's text as copied: each group's title, then its lines.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for item in &self.items {
            match item {
                Item::Line(line) => push_shown(&mut out, line),
                Item::Group { title, lines } => {
                    out.push_str(title);
                    out.push('\n');
                    for line in lines {
                        push_shown(&mut out, line);
                    }
                }
            }
        }
        out
    }
}

fn push_shown(out: &mut String, line: &LogLine) {
    let label = match line.kind {
        LineKind::Error => "Error: ",
        LineKind::Warning => "Warning: ",
        LineKind::Notice => "Notice: ",
        _ => "",
    };
    out.push_str(label);
    out.push_str(&line.text);
    out.push('\n');
}

impl JobLog {
    /// A raw log as `gh api …/actions/jobs/<id>/logs` gives it: a byte-order
    /// mark, then a timestamp on each line, `\r\n` from Windows runners,
    /// terminal escapes and carriage-return progress bars.
    pub fn parse(raw: &[u8]) -> JobLog {
        Self::parse_keeping(raw, KEPT_LINES)
    }

    fn parse_keeping(raw: &[u8], keep: usize) -> JobLog {
        let text = String::from_utf8_lossy(raw);
        let text = text.trim_start_matches('\u{feff}');
        let mut raw_lines: Vec<&str> = text.split('\n').collect();
        if raw_lines.last() == Some(&"") {
            raw_lines.pop();
        }
        let dropped = raw_lines.len().saturating_sub(keep);
        JobLog {
            dropped,
            lines: raw_lines[dropped..].iter().map(|l| line(l)).collect(),
        }
    }

    /// The log as plain text with GitHub's markers, as `##[error]` and
    /// `##[group]Run …`, for a send's excerpt.
    pub fn text(&self) -> String {
        let mut out = String::new();
        if self.dropped > 0 {
            out.push_str(&format!("… {} earlier lines not shown\n", self.dropped));
        }
        for line in &self.lines {
            let marker = match line.kind {
                LineKind::StartAction | LineKind::EndAction => continue,
                LineKind::Plain => "",
                LineKind::Command => "[command]",
                LineKind::Error => "##[error]",
                LineKind::Warning => "##[warning]",
                LineKind::Notice => "##[notice]",
                LineKind::Debug => "##[debug]",
                LineKind::Group => "##[group]",
                LineKind::EndGroup => "##[endgroup]",
            };
            out.push_str(marker);
            out.push_str(&line.text);
            out.push('\n');
        }
        out
    }

    /// Deals the lines out to `steps`, one [`StepLog`] each, in order.
    ///
    /// The runner opens each step with a line of its own: `##[group]Run …`,
    /// `Post job cleanup.` for a post step, `Cleaning up orphan processes`
    /// for "Complete job", and `Prepare all required actions` before a
    /// composite action's own `Run` line. A composite action repeats the first two for its
    /// inner steps, so an opening line moves to the next step only when
    /// that step had started by the line's time and hadn't finished, and
    /// never inside `##[start-action]`; an opening line no step of its kind
    /// takes goes by its time, as any line does. Steps carry whole seconds
    /// and lines fractions, so a line stays with its step through its last
    /// second. A skipped or queued step has no lines.
    pub fn split(&self, steps: &[Step]) -> Vec<StepLog> {
        let mut out: Vec<StepLog> = vec![StepLog::default(); steps.len()];
        let Some(first) = (0..steps.len()).find(|&i| ran(&steps[i])) else {
            return out;
        };
        let post = posts(steps);
        let main = |i: usize| steps[i].name != SETUP && steps[i].name != COMPLETE && !post[i];
        let second = |at: Option<jiff::Timestamp>| at.map(|t| t.as_second());
        let fits = |i: usize, t: Option<i64>| {
            let step = &steps[i];
            ran(step)
                && t.is_none_or(|t| {
                    second(step.started).is_none_or(|s| s <= t)
                        && second(step.finished).is_none_or(|e| t <= e)
                })
        };
        // A cut log starts in whichever step its first line's time is in.
        let mut at = if self.dropped == 0 {
            first
        } else {
            let t = self.lines.iter().find_map(|l| second(l.at));
            let at = (first..steps.len()).find(|&i| fits(i, t)).unwrap_or(first);
            for step in &mut out[..=at] {
                step.cut = true;
            }
            at
        };
        // A cut log starts after its step's opening line.
        let mut begun = self.dropped > 0;
        let mut nested = 0usize;
        let mut group: Option<(String, Vec<LogLine>)> = None;
        for line in &self.lines {
            match line.kind {
                LineKind::StartAction => {
                    nested += 1;
                    continue;
                }
                LineKind::EndAction => {
                    nested = nested.saturating_sub(1);
                    continue;
                }
                _ => {}
            }
            let t = second(line.at);
            let opens = if nested == 0 { opener(line) } else { None };
            let after = |want: &dyn Fn(usize) -> bool| {
                (at + 1..steps.len()).find(|&i| want(i) && fits(i, t))
            };
            let by_time = || {
                t.filter(|&t| second(steps[at].finished).is_some_and(|end| t > end))
                    .and_then(|_| after(&|_| true))
            };
            let by_marker = match opens {
                Some(Opens::Run) if begun || steps[at].name == SETUP => Some(after(&main)),
                Some(Opens::Prepare) if begun => Some(after(&main)),
                Some(Opens::Post) if begun || !post[at] => Some(after(&|i| post[i])),
                Some(Opens::Complete) => Some(after(&|i| steps[i].name == COMPLETE)),
                _ => None,
            };
            let next = by_marker.flatten().or_else(by_time);
            if let Some(next) = next {
                close(&mut group, &mut out[at]);
                at = next;
                begun = false;
            }
            // A composite step's `Run` line comes after its downloads.
            if opens.is_some_and(|o| !matches!(o, Opens::Prepare)) {
                begun = true;
            }
            match line.kind {
                LineKind::Group => {
                    close(&mut group, &mut out[at]);
                    group = Some((line.text.clone(), Vec::new()));
                }
                LineKind::EndGroup => close(&mut group, &mut out[at]),
                _ => match &mut group {
                    Some((_, lines)) => lines.push(line.clone()),
                    None => out[at].items.push(Item::Line(line.clone())),
                },
            }
        }
        close(&mut group, &mut out[at]);
        out
    }
}

const SETUP: &str = "Set up job";
const COMPLETE: &str = "Complete job";

fn ran(step: &Step) -> bool {
    !matches!(step.outcome, Outcome::Skipped | Outcome::Queued)
}

/// Which steps are post steps: the runner names one "Post " and the name
/// of a step before it, so a step of the person's own named "Post …" isn't
/// one.
fn posts(steps: &[Step]) -> Vec<bool> {
    steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            step.name
                .strip_prefix("Post ")
                .is_some_and(|main| steps[..i].iter().any(|s| s.name == main))
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Opens {
    Run,
    /// `Prepare all required actions`: a composite action's step fetching
    /// its actions before its own `Run` line, as "Set up job" does first.
    Prepare,
    Post,
    Complete,
}

fn opener(line: &LogLine) -> Option<Opens> {
    match (line.kind, line.text.as_str()) {
        (LineKind::Group, title) if title.starts_with("Run ") => Some(Opens::Run),
        (LineKind::Plain, "Prepare all required actions") => Some(Opens::Prepare),
        (LineKind::Plain, "Post job cleanup.") => Some(Opens::Post),
        (LineKind::Plain, "Cleaning up orphan processes") => Some(Opens::Complete),
        _ => None,
    }
}

fn close(group: &mut Option<(String, Vec<LogLine>)>, step: &mut StepLog) {
    if let Some((title, lines)) = group.take() {
        step.items.push(Item::Group { title, lines });
    }
}

/// One raw line: its timestamp, then its marker.
fn line(raw: &str) -> LogLine {
    let raw = raw.strip_suffix('\r').unwrap_or(raw);
    let (at, rest) = match raw.split_once(' ') {
        Some((stamp, rest)) => match timestamp(stamp) {
            Some(at) => (Some(at), rest),
            None => (None, raw),
        },
        None => match timestamp(raw) {
            Some(at) => (Some(at), ""),
            None => (None, raw),
        },
    };
    // A progress bar redraws its line after a carriage return; the last
    // drawing is what a terminal would show.
    let rest = rest.rsplit('\r').find(|s| !s.is_empty()).unwrap_or("");
    let text = strip_escapes(rest);
    let marked = [
        ("##[error]", LineKind::Error),
        ("##[warning]", LineKind::Warning),
        ("##[notice]", LineKind::Notice),
        ("##[debug]", LineKind::Debug),
        ("##[command]", LineKind::Command),
        ("[command]", LineKind::Command),
        ("##[group]", LineKind::Group),
        ("##[endgroup]", LineKind::EndGroup),
        ("##[start-action", LineKind::StartAction),
        ("##[end-action", LineKind::EndAction),
    ];
    for (marker, kind) in marked {
        if let Some(rest) = text.strip_prefix(marker) {
            return LogLine {
                at,
                kind,
                text: rest.to_owned(),
            };
        }
    }
    LogLine {
        at,
        kind: LineKind::Plain,
        text,
    }
}

/// `2026-12-05T18:00:23.4424723Z`, the runner's stamp on each line.
fn timestamp(stamp: &str) -> Option<jiff::Timestamp> {
    let bytes = stamp.as_bytes();
    let shaped =
        bytes.len() >= 20 && bytes[4] == b'-' && bytes[10] == b'T' && bytes.last() == Some(&b'Z');
    shaped.then(|| stamp.parse().ok()).flatten()
}

/// Drops CSI and OSC sequences and other control characters but tabs,
/// which become four spaces.
fn strip_escapes(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests;

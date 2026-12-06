//! Drawing the Detail screen: the header, each tab's lines, and the prompt
//! at the bottom. Every tab is built as lines for the current width and
//! then scrolled.

use super::{Compose, Detail, Entry, LogView, Mode, Seed, Tab};
use crate::forge::{
    Change, CheckGroup, Ci, DetailKind, EventKind, IssueState, MergeStatus, Outcome, PrDetail,
    PrState, ReviewState, Size, Thread,
};
use crate::pulls::list::ago;
use crate::view::app::Paint;
use crate::view::design::{Density, Design};
use crate::view::line::{spread, truncate};
use crate::view::markdown;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use std::cell::Cell;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const INDENT: &str = "   ";

fn dim(text: impl Into<String>) -> Span<'static> {
    Span::raw(text.into()).fg(Color::DarkGray)
}

/// Markdown under a bar, as comments and timeline bodies are shown.
fn body(md: &markdown::Cache, text: &str, bar: Span<'static>, width: usize) -> Vec<Line<'static>> {
    let lead = INDENT.width() + 4;
    md.render(text, width.saturating_sub(lead).max(10) as u16)
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw(INDENT), bar.clone(), Span::raw("   ")];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

pub fn draw(d: &Detail, frame: &mut Frame, area: Rect, paint: Paint) {
    let prompt = prompt_height(d, area.width);
    let width = usize::from(area.width);
    let header = header(d, width, paint);
    let [head, tabs, content, bottom] = Layout::vertical([
        Constraint::Length(header.len() as u16),
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(prompt),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(header), head);
    frame.render_widget(tab_bar(d, width, &paint.design), tabs);
    d.page.set(usize::from(content.height).max(1));
    match (d.tab, &d.log) {
        (Tab::Checks, Some(view)) => draw_log(view, frame, content),
        (Tab::Checks, None) => {
            let (lines, picked) = checks_lines(d, width);
            let scroll = &d.scroll[Tab::Checks.index()];
            if let Some(at) = picked {
                keep_in_view(scroll, at, at + 1, content.height);
            }
            scrolled(frame, content, lines, scroll);
        }
        (Tab::Comments, _) => {
            let (lines, spans) = comments_lines(d, width, paint);
            let scroll = &d.scroll[Tab::Comments.index()];
            if d.follow.replace(false)
                && let Some(&(start, end)) = d.pick.and_then(|at| spans.get(at))
            {
                keep_in_view(scroll, start, end, content.height);
            }
            scrolled(frame, content, lines, scroll);
        }
        (Tab::Code, _) => {
            let (lines, picked) = code_lines(d, width);
            let scroll = &d.scroll[Tab::Code.index()];
            if let Some(at) = picked {
                keep_in_view(scroll, at, at + 1, content.height);
            }
            scrolled(frame, content, lines, scroll);
        }
        (tab, _) => {
            let lines = match tab {
                Tab::Summary => summary_lines(d, width, &paint.design),
                _ => timeline_lines(d, width, paint),
            };
            scrolled(frame, content, lines, &d.scroll[tab.index()]);
        }
    }
    draw_prompt(d, frame, bottom);
    if let Mode::Help = d.mode {
        draw_help(d, frame, area);
    }
}

/// Shows `lines` from the scroll position, clamped so the last line can't
/// leave the bottom.
fn scrolled(frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>, scroll: &Cell<usize>) {
    let height = usize::from(area.height);
    let top = scroll.get().min(lines.len().saturating_sub(height));
    scroll.set(top);
    let shown: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(shown), area);
}

/// Scrolls so lines `start..end` show, their top first if they don't fit.
fn keep_in_view(scroll: &Cell<usize>, start: usize, end: usize, height: u16) {
    let height = usize::from(height).max(1);
    let top = scroll.get();
    if start < top || end - start > height {
        scroll.set(start);
    } else if end > top + height {
        scroll.set(end - height);
    }
}

struct Head {
    title: String,
    state: (&'static str, &'static str, Color),
    author: String,
    since: Option<jiff::Timestamp>,
    size: Option<Size>,
}

fn head(d: &Detail) -> Option<Head> {
    let pr_state = |state: PrState, draft: bool| match (state, draft) {
        (PrState::Merged, _) => ("◆", "Merged", Color::Magenta),
        (PrState::Closed, _) => ("✕", "Closed", Color::Red),
        (PrState::Open, true) => ("○", "Draft", Color::DarkGray),
        (PrState::Open, false) => ("●", "Open", Color::Green),
    };
    let issue_state = |state: IssueState| match state {
        IssueState::Open => ("●", "Open", Color::Green),
        IssueState::Completed => ("✓", "Closed as completed", Color::Magenta),
        IssueState::NotPlanned => ("⊘", "Closed as not planned", Color::DarkGray),
    };
    if let Some(detail) = &d.detail.value {
        let (state, size) = match &detail.kind {
            DetailKind::Pr(pr) => (pr_state(pr.state, pr.draft), Some(pr.size)),
            DetailKind::Issue(state) => (issue_state(*state), None),
        };
        return Some(Head {
            title: detail.title.clone(),
            state,
            author: detail.author.clone(),
            since: Some(detail.created),
            size,
        });
    }
    match d.seed.as_ref()? {
        Seed::Pr(row) => Some(Head {
            title: row.title.clone(),
            state: pr_state(row.state, row.draft),
            author: row.author.clone(),
            since: None,
            size: Some(row.size),
        }),
        Seed::Issue(row) => Some(Head {
            title: row.title.clone(),
            state: issue_state(row.state),
            author: row.author.clone(),
            since: None,
            size: None,
        }),
    }
}

/// A blank line, the title in bold on up to two lines, then its state and
/// who opened it, with the size at the right.
fn header(d: &Detail, width: usize, paint: Paint) -> Vec<Line<'static>> {
    let Some(head) = head(d) else {
        return vec![
            Line::default(),
            Line::from(vec![Span::raw(INDENT), dim(format!("Loading {}…", d.item))]),
            Line::default(),
        ];
    };
    let design = paint.design;
    let (icon, word, color) = head.state;
    let compact = design.page_meta == Density::Compact;
    // Compact: `#12 · octo · 3d`, the repo and "opened" left to the
    // context.
    let (item, opened) = match compact {
        true => (format!("#{}", d.item.number), ""),
        false => (d.item.to_string(), "opened "),
    };
    let mut meta = vec![
        Span::raw(INDENT),
        Span::styled(format!("{icon} {word}"), design.plain(color)).bold(),
        Span::raw("   "),
        dim(format!("{item} · {}", head.author)),
    ];
    if let Some(since) = head.since {
        meta.push(dim(format!(" · {opened}{}", design.ago(since, paint.now))));
    }
    let right = head.size.map_or_else(Vec::new, |size| {
        let mut spans = design.size(size.added, size.removed);
        spans.push(Span::raw(" "));
        spans
    });
    let mut lines = vec![Line::default()];
    let room = width.saturating_sub(INDENT.width() + 1).max(1);
    lines.extend(
        title_rows(&head.title, room)
            .into_iter()
            .map(|row| Line::from(vec![Span::raw(INDENT), Span::raw(row).bold()])),
    );
    lines.push(spread(meta, right, width));
    lines
}

/// `title` wrapped to `room` columns on at most two rows, the second cut
/// with `…` when it doesn't all fit. The first row ends at a space, or
/// between two wide characters, as CJK has no spaces; failing both, it
/// breaks inside a word.
fn title_rows(title: &str, room: usize) -> Vec<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.width() <= room {
        return vec![title];
    }
    let (mut used, mut fit, mut wide, mut cut) = (0, 0, false, None);
    for (at, ch) in title.char_indices() {
        let width = ch.width().unwrap_or(0);
        if at > 0 && (ch == ' ' || wide && width == 2) {
            cut = Some(at);
        }
        if used + width > room {
            break;
        }
        (used, fit, wide) = (used + width, at + ch.len_utf8(), width == 2);
    }
    let first_char = title.chars().next().map_or(0, char::len_utf8);
    let (first, rest) = title.split_at(cut.unwrap_or(fit.max(first_char)));
    [first.trim_end(), rest.trim_start()]
        .iter()
        .filter(|row| !row.is_empty())
        .map(|row| truncate(row, room))
        .collect()
}

fn tab_bar(d: &Detail, width: usize, design: &Design) -> Paragraph<'static> {
    let mut spans = vec![Span::raw(INDENT)];
    for &tab in d.tabs() {
        let count = match tab {
            Tab::Comments => Some(d.entries().len()).filter(|&n| n > 0),
            Tab::Code => d.pr().map(|pr| pr.files.len()),
            _ => None,
        };
        let name = match tab {
            Tab::Summary => "Summary",
            Tab::Timeline => "Timeline",
            Tab::Comments => "Comments",
            Tab::Checks => "Checks",
            Tab::Code => "Code",
        };
        let label = match count {
            Some(n) => format!("{name} {n}"),
            None => name.to_owned(),
        };
        let style = if tab == d.tab {
            Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::new().fg(Color::DarkGray)
        };
        spans.push(Span::styled(label, style));
        spans.push(Span::raw("    "));
    }
    let right = check_summary(d, design).map_or_else(Vec::new, |s| vec![s, Span::raw(" ")]);
    Paragraph::new(spread(spans, right, width))
}

/// `✗ 1 of 11 failing`, `● 2 of 5 running`, `✓ All 11 passed`.
fn check_summary(d: &Detail, design: &Design) -> Option<Span<'static>> {
    if let Some(groups) = &d.checks.value {
        let outcomes: Vec<Outcome> = groups
            .iter()
            .flat_map(|g| g.jobs.iter().map(|j| j.outcome))
            .collect();
        let total = outcomes.len();
        let count = |o: Outcome| outcomes.iter().filter(|&&x| x == o).count();
        return Some(
            match (
                count(Outcome::Failed),
                count(Outcome::Running) + count(Outcome::Queued),
            ) {
                _ if total == 0 => dim("No checks"),
                (0, 0) => Span::styled(format!("✓ All {total} passed"), design.calm(Color::Green)),
                (0, running) => Span::styled(
                    format!("● {running} of {total} running"),
                    design.calm(Color::Yellow),
                ),
                (failed, _) => Span::raw(format!("✗ {failed} of {total} failing")).fg(Color::Red),
            },
        );
    }
    match d.pr()?.ci {
        Ci::Passing => Some(Span::styled("✓ Checks passed", design.calm(Color::Green))),
        Ci::Failing => Some(Span::raw("✗ Checks failing").fg(Color::Red)),
        Ci::Pending => Some(Span::styled("● Checks running", design.calm(Color::Yellow))),
        Ci::None => None,
    }
}

/// A field under its label, or, compact, alone.
fn field(name: &str, value: Vec<Span<'static>>, design: &Design) -> Line<'static> {
    let mut spans = vec![Span::raw(INDENT)];
    if design.page_meta == Density::Full {
        spans.push(dim(format!("{name:<11}")));
    }
    spans.extend(value);
    Line::from(spans)
}

fn merge_status(pr: &PrDetail, design: &Design) -> Span<'static> {
    let base = &pr.base;
    let note = |text: String, colour| Span::styled(text, design.plain(colour));
    match (pr.state, pr.merge) {
        (PrState::Merged, _) => note("Merged".into(), Color::Magenta),
        (PrState::Closed, _) => note("Closed without merging".into(), Color::Red),
        (_, MergeStatus::Draft) => dim("Draft: not ready for review"),
        (_, MergeStatus::Clean | MergeStatus::HasHooks) => {
            note("Ready to merge".into(), Color::Green)
        }
        (_, MergeStatus::Unstable) => note(
            "Mergeable, with failing checks that aren't required".into(),
            Color::Yellow,
        ),
        (_, MergeStatus::Blocked) => note(
            "Blocked by required reviews or checks".into(),
            Color::Yellow,
        ),
        (_, MergeStatus::Behind) => note(
            format!("Behind {base}: the branch needs updating"),
            Color::Yellow,
        ),
        (_, MergeStatus::Conflicting) => Span::raw(format!("Conflicts with {base}")).fg(Color::Red),
        (_, MergeStatus::Unknown) => dim("GitHub is still checking whether it can merge"),
    }
}

fn review_mark(state: Option<ReviewState>, design: &Design) -> Span<'static> {
    match state {
        Some(ReviewState::Approved) => Span::styled("✓", design.calm(Color::Green)),
        Some(ReviewState::ChangesRequested) => Span::raw("✗").fg(Color::Red),
        Some(ReviewState::Commented) => dim("◆"),
        Some(ReviewState::Dismissed) => dim("–"),
        None => Span::styled("○", design.calm(Color::Yellow)),
    }
}

fn review_word(state: Option<ReviewState>) -> &'static str {
    match state {
        Some(ReviewState::Approved) => "approved",
        Some(ReviewState::ChangesRequested) => "requested changes",
        Some(ReviewState::Commented) => "commented",
        Some(ReviewState::Dismissed) => "dismissed",
        None => "requested",
    }
}

fn names(names: &[String], color: Color) -> Vec<Span<'static>> {
    vec![Span::raw(names.join("  ")).fg(color)]
}

fn summary_lines(d: &Detail, width: usize, design: &Design) -> Vec<Line<'static>> {
    let field = |name: &str, value: Vec<Span<'static>>| field(name, value, design);
    let compact = design.page_meta == Density::Compact;
    let Some(detail) = &d.detail.value else {
        return vec![Line::from(vec![Span::raw(INDENT), dim(loading_text(d))])];
    };
    let mut lines = Vec::new();
    match &detail.kind {
        DetailKind::Pr(pr) => {
            let branch = vec![
                Span::styled(pr.head.clone(), design.plain(Color::Cyan)),
                dim(" → "),
                Span::raw(pr.base.clone()),
            ];
            if compact {
                // One line: where it goes, then whether it can.
                let mut spans = branch;
                spans.extend([dim(" · "), merge_status(pr, design)]);
                lines.push(field("", spans));
            } else {
                lines.push(field("Status", vec![merge_status(pr, design)]));
                lines.push(field("Branch", branch));
            }
            if !pr.reviewers.is_empty() {
                let mut spans = Vec::new();
                for r in &pr.reviewers {
                    spans.extend([
                        review_mark(r.verdict, design),
                        Span::raw(format!(" {} ", r.login)),
                        dim(format!("{}   ", review_word(r.verdict))),
                    ]);
                }
                lines.push(field("Reviewers", spans));
            }
        }
        DetailKind::Issue(state) => {
            let status = match state {
                IssueState::Open => Span::raw("Open").fg(Color::Green),
                IssueState::Completed => Span::raw("Closed as completed").fg(Color::Magenta),
                IssueState::NotPlanned => dim("Closed as not planned"),
            };
            lines.push(field("Status", vec![status]));
        }
    }
    if !detail.assignees.is_empty() {
        let mut spans = names(&detail.assignees, Color::Reset);
        if compact {
            spans.insert(0, dim("assigned to "));
        }
        lines.push(field("Assignees", spans));
    }
    if !detail.labels.is_empty() {
        lines.push(field(
            "Labels",
            vec![Span::styled(
                detail.labels.join("  "),
                design.calm(Color::Blue),
            )],
        ));
    }
    if let Some(groups) = &d.checks.value {
        let failing: Vec<Line> = groups
            .iter()
            .flat_map(|g| g.jobs.iter().map(move |j| (g, j)))
            .filter(|(_, j)| j.outcome == Outcome::Failed)
            .enumerate()
            .map(|(i, (g, j))| {
                field(
                    if i == 0 { "Failing" } else { "" },
                    vec![Span::raw(format!("✗ {} / {}", g.name, j.name)).fg(Color::Red)],
                )
            })
            .collect();
        lines.extend(failing);
    }
    let unresolved = d
        .threads
        .value
        .iter()
        .flatten()
        .filter(|t| !t.resolved)
        .count();
    if unresolved > 0 {
        let s = if unresolved == 1 { "" } else { "s" };
        lines.push(field(
            "Threads",
            vec![
                Span::raw(format!("{unresolved} unresolved review thread{s}")).fg(Color::Yellow),
                dim("   ] reads them"),
            ],
        ));
    }
    lines.push(Line::default());
    let text = d.markdown.render(
        &detail.body,
        width.saturating_sub(INDENT.width() * 2) as u16,
    );
    if text.is_empty() {
        lines.push(Line::from(vec![Span::raw(INDENT), dim("No description.")]));
    }
    lines.extend(text.into_iter().map(|line| {
        let mut spans = vec![Span::raw(INDENT)];
        spans.extend(line.spans);
        Line::from(spans)
    }));
    lines
}

fn loading_text(d: &Detail) -> String {
    match &d.detail.error {
        Some(err) => format!("Couldn't load {}: {err}", d.item),
        None => "Loading…".to_owned(),
    }
}

fn event_line(
    mark: Span<'static>,
    text: Vec<Span<'static>>,
    at: jiff::Timestamp,
    paint: Paint,
    width: usize,
) -> Line<'static> {
    let mut left = vec![Span::raw(INDENT), mark, Span::raw("  ")];
    left.extend(text);
    spread(
        left,
        vec![dim(paint.design.ago(at, paint.now)), Span::raw(" ")],
        width,
    )
}

fn timeline_lines(d: &Detail, width: usize, paint: Paint) -> Vec<Line<'static>> {
    let Some(detail) = &d.detail.value else {
        return vec![Line::from(vec![Span::raw(INDENT), dim(loading_text(d))])];
    };
    let noun = match detail.kind {
        DetailKind::Pr(_) => "pull request",
        DetailKind::Issue(_) => "issue",
    };
    let bar = || Line::from(vec![Span::raw(INDENT), dim("│")]);
    let mut lines = vec![event_line(
        Span::raw("●").fg(Color::Green),
        vec![
            Span::raw(detail.author.clone()).bold(),
            Span::raw(format!(" opened this {noun}")),
        ],
        detail.created,
        paint,
        width,
    )];
    for event in &detail.timeline {
        let who = Span::raw(event.actor.clone()).bold();
        let plain = |s: String| Span::raw(s);
        let (mark, text, text_body) = match &event.kind {
            EventKind::Commit { sha, headline } => (
                dim("○"),
                vec![
                    Span::raw(sha.clone()).fg(Color::Yellow),
                    plain(format!(" {headline}")),
                ],
                None,
            ),
            EventKind::Review { state, body } => (
                review_mark(Some(*state), &paint.design),
                vec![
                    who,
                    plain(match state {
                        ReviewState::Approved => " approved".to_owned(),
                        ReviewState::ChangesRequested => " requested changes".to_owned(),
                        ReviewState::Commented => " reviewed".to_owned(),
                        ReviewState::Dismissed => "'s review was dismissed".to_owned(),
                    }),
                ],
                Some(body),
            ),
            EventKind::Comment { body, .. } => {
                (dim("◆"), vec![who, plain(" commented".into())], Some(body))
            }
            EventKind::ReviewRequested { reviewer } => (
                dim("·"),
                vec![who, plain(format!(" asked {reviewer} for a review"))],
                None,
            ),
            EventKind::Labeled { label, added } => {
                let verb = if *added { "added" } else { "removed" };
                (
                    dim("·"),
                    vec![
                        who,
                        plain(format!(" {verb} the label ")),
                        Span::raw(label.clone()).fg(Color::Blue),
                    ],
                    None,
                )
            }
            EventKind::Assigned { who: whom, added } => {
                let verb = if *added { "assigned" } else { "unassigned" };
                (dim("·"), vec![who, plain(format!(" {verb} {whom}"))], None)
            }
            EventKind::Closed { not_planned } => {
                let how = if *not_planned { " as not planned" } else { "" };
                (
                    Span::raw("✕").fg(Color::Red),
                    vec![who, plain(format!(" closed this{how}"))],
                    None,
                )
            }
            EventKind::Reopened => (
                Span::raw("●").fg(Color::Green),
                vec![who, plain(" reopened this".into())],
                None,
            ),
            EventKind::Merged { sha, into } => (
                Span::raw("◆").fg(Color::Magenta),
                vec![who, plain(format!(" merged {sha} into {into}"))],
                None,
            ),
            EventKind::ForcePushed { before, after } => (
                Span::raw("↻").fg(Color::Yellow),
                vec![who, plain(format!(" force-pushed {before} → {after}"))],
                None,
            ),
            EventKind::ReadyForReview => (
                Span::raw("●").fg(Color::Green),
                vec![who, plain(" marked this ready for review".into())],
                None,
            ),
            EventKind::ConvertedToDraft => (
                dim("○"),
                vec![who, plain(" converted this to a draft".into())],
                None,
            ),
            EventKind::Renamed { from, to } => (
                dim("·"),
                vec![who, plain(format!(" renamed this from “{from}” to “{to}”"))],
                None,
            ),
            EventKind::Referenced { from, title } => (
                dim("·"),
                vec![who, plain(format!(" mentioned this in {from} {title}"))],
                None,
            ),
        };
        lines.push(bar());
        lines.push(event_line(mark, text, event.at, paint, width));
        if let Some(text) = text_body.filter(|b| !b.trim().is_empty()) {
            lines.extend(body(&d.markdown, text, dim("│"), width));
        }
    }
    lines
}

/// The Comments tab's lines, and each entry's first and past-last line.
fn comments_lines(
    d: &Detail,
    width: usize,
    paint: Paint,
) -> (Vec<Line<'static>>, Vec<(usize, usize)>) {
    let entries = d.entries();
    let mut lines = Vec::new();
    if entries.is_empty() {
        let text = match (&d.threads.error, d.threads.loading || d.detail.loading) {
            (Some(err), _) => format!("Couldn't load the review threads: {err}"),
            (None, true) if d.detail.value.is_none() => "Loading…".to_owned(),
            _ => "No comments yet. c writes one.".to_owned(),
        };
        lines.push(Line::from(vec![Span::raw(INDENT), dim(text)]));
        return (lines, vec![]);
    }
    let mut spans = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let picked = d.pick == Some(i);
        let bar = if picked {
            Span::raw("┃").fg(Color::Cyan)
        } else {
            dim("│")
        };
        let start = lines.len();
        let hint = if picked { "enter replies · " } else { "" };
        match entry {
            Entry::Thread(thread) => {
                thread_lines(&d.markdown, thread, picked, bar, width, paint, &mut lines);
            }
            Entry::Said {
                author,
                at,
                body: text,
                review,
                ..
            } => {
                let mark = if picked {
                    Span::raw("▶").fg(Color::Cyan)
                } else {
                    review.map_or_else(|| dim("◆"), |s| review_mark(Some(s), &paint.design))
                };
                let verb = match review {
                    None => "commented".to_owned(),
                    Some(state) => format!("reviewed: {}", review_word(Some(*state))),
                };
                lines.push(spread(
                    vec![
                        Span::raw(INDENT),
                        mark,
                        Span::raw("  "),
                        Span::raw(author.to_string()).bold(),
                        Span::raw(format!(" {verb}")),
                    ],
                    vec![
                        dim(format!("{hint}{}", paint.design.ago(*at, paint.now))),
                        Span::raw(" "),
                    ],
                    width,
                ));
                lines.extend(body(&d.markdown, text, bar.clone(), width));
            }
        }
        spans.push((start, lines.len()));
        lines.push(Line::default());
    }
    (lines, spans)
}

fn thread_lines(
    md: &markdown::Cache,
    thread: &Thread,
    picked: bool,
    bar: Span<'static>,
    width: usize,
    paint: Paint,
    lines: &mut Vec<Line<'static>>,
) {
    let hint = if picked { "enter replies · " } else { "" };
    let mark = match (picked, thread.resolved) {
        (true, _) => Span::raw("▶").fg(Color::Cyan),
        (false, false) => Span::raw("●").fg(Color::Yellow),
        (false, true) => dim("✓"),
    };
    let mut state = vec![];
    if thread.resolved {
        state.push("resolved");
    } else {
        state.push("unresolved");
    }
    if thread.outdated {
        state.push("outdated");
    }
    let at = thread.comments.first().map(|c| c.at);
    let place = if thread.resolved {
        dim(thread.place())
    } else {
        Span::raw(thread.place()).bold()
    };
    lines.push(spread(
        vec![
            Span::raw(INDENT),
            mark,
            Span::raw("  "),
            place,
            dim(format!("  {}", state.join(" · "))),
        ],
        vec![
            dim(format!(
                "{hint}{}",
                at.map(|at| paint.design.ago(at, paint.now))
                    .unwrap_or_default()
            )),
            Span::raw(" "),
        ],
        width,
    ));
    if thread.resolved && !picked {
        if let Some(first) = thread.comments.first() {
            let line = first.body.lines().next().unwrap_or_default();
            lines.push(Line::from(vec![
                Span::raw(INDENT),
                bar,
                dim(format!(
                    "   {}: {}",
                    first.author,
                    truncate(line, width.saturating_sub(12 + first.author.width()))
                )),
            ]));
        }
        return;
    }
    for code in &thread.hunk {
        let style = match code.chars().next() {
            Some('+') => Style::new().fg(Color::Green),
            Some('-') => Style::new().fg(Color::Red),
            _ => Style::new().fg(Color::DarkGray),
        };
        lines.push(Line::from(vec![
            Span::raw(INDENT),
            bar.clone(),
            Span::raw("   "),
            Span::styled(truncate(code, width.saturating_sub(8)), style),
        ]));
    }
    for comment in &thread.comments {
        lines.push(Line::from(vec![Span::raw(INDENT), bar.clone()]));
        lines.push(Line::from(vec![
            Span::raw(INDENT),
            bar.clone(),
            Span::raw("   "),
            Span::raw(comment.author.clone()).bold(),
            dim(format!(" · {}", paint.design.ago(comment.at, paint.now))),
        ]));
        lines.extend(body(md, &comment.body, bar.clone(), width));
    }
}

fn outcome_mark(outcome: Outcome) -> Span<'static> {
    match outcome {
        Outcome::Passed => Span::raw("✓").fg(Color::Green),
        Outcome::Failed => Span::raw("✗").fg(Color::Red),
        Outcome::Cancelled => dim("⊘"),
        Outcome::Running => Span::raw("●").fg(Color::Yellow),
        Outcome::Queued => dim("○"),
        Outcome::Skipped => dim("–"),
        Outcome::Neutral => dim("◇"),
    }
}

/// `42s`, `2m 51s`, `1h 3m`.
fn duration(d: Option<jiff::SignedDuration>) -> String {
    let Some(d) = d else {
        return String::new();
    };
    let secs = d.as_secs().max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// The Checks tab's job list, and the picked job's line.
fn checks_lines(d: &Detail, width: usize) -> (Vec<Line<'static>>, Option<usize>) {
    let Some(groups) = &d.checks.value else {
        let text = match &d.checks.error {
            Some(err) => format!("Couldn't load the checks: {err}"),
            None => "Loading checks…".to_owned(),
        };
        return (vec![Line::from(vec![Span::raw(INDENT), dim(text)])], None);
    };
    if groups.is_empty() {
        return (
            vec![Line::from(vec![
                Span::raw(INDENT),
                dim("No checks ran on the head commit."),
            ])],
            None,
        );
    }
    let mut lines = Vec::new();
    let mut picked = None;
    let mut index = 0;
    for group in groups {
        lines.push(group_line(group));
        lines.push(Line::default());
        for job in &group.jobs {
            let marked = index == d.job;
            if marked {
                picked = Some(lines.len());
            }
            let marker = if marked {
                Span::raw(" ▌ ").fg(Color::Cyan)
            } else {
                Span::raw("   ")
            };
            let name = if marked {
                Span::raw(job.name.clone()).bold()
            } else {
                Span::raw(job.name.clone())
            };
            lines.push(spread(
                vec![marker, outcome_mark(job.outcome), Span::raw("  "), name],
                vec![dim(duration(job.duration())), Span::raw(" ")],
                width,
            ));
            index += 1;
        }
        lines.push(Line::default());
    }
    (lines, picked)
}

fn group_line(group: &CheckGroup) -> Line<'static> {
    let failed = group
        .jobs
        .iter()
        .filter(|j| j.outcome == Outcome::Failed)
        .count();
    let mut spans = vec![
        Span::raw(INDENT),
        Span::raw(group.name.to_uppercase()).bold(),
        dim(format!("  {}", group.jobs.len())),
    ];
    if failed > 0 {
        spans.push(Span::raw(format!("  ✗ {failed} failed")).fg(Color::Red));
    }
    Line::from(spans)
}

fn draw_log(view: &LogView, frame: &mut Frame, area: Rect) {
    let width = usize::from(area.width);
    let mut head = vec![Line::from(vec![
        Span::raw(INDENT),
        Span::raw(format!("{} · ", view.group)).fg(Color::DarkGray),
        Span::raw(view.job.name.clone()).bold(),
        dim(match view.job.duration() {
            Some(d) => format!(
                " · {} after {}",
                outcome_word(view.job.outcome),
                duration(Some(d))
            ),
            None => format!(" · {}", outcome_word(view.job.outcome)),
        }),
    ])];
    head.push(Line::default());
    let failing = view
        .job
        .steps
        .iter()
        .find(|s| s.outcome == Outcome::Failed)
        .map(|s| s.number);
    for step in &view.job.steps {
        let mark = if Some(step.number) == failing {
            Span::raw(" ▌ ").fg(Color::Red)
        } else {
            Span::raw("   ")
        };
        let name = if Some(step.number) == failing {
            Span::raw(step.name.clone()).bold()
        } else {
            Span::raw(step.name.clone())
        };
        head.push(spread(
            vec![mark, outcome_mark(step.outcome), Span::raw("  "), name],
            vec![dim(duration(step.duration())), Span::raw(" ")],
            width,
        ));
    }
    let room = (usize::from(area.height) / 3).max(3);
    let steps = head.split_off(2);
    let failing_at = view
        .job
        .steps
        .iter()
        .position(|s| Some(s.number) == failing);
    let from = match failing_at {
        Some(at) if at >= room => at + 1 - room,
        _ => 0,
    };
    head.extend(steps.into_iter().skip(from).take(room));
    head.push(Line::from(vec![
        Span::raw(INDENT),
        dim("─".repeat(width.saturating_sub(6))),
    ]));
    let [top, rest] =
        Layout::vertical([Constraint::Length(head.len() as u16), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(head), top);
    let lines: Vec<Line> = match (&view.log.value, &view.log.error) {
        (Some(text), _) => log_lines(text, width),
        (None, Some(err)) => vec![Line::from(vec![Span::raw(INDENT), dim(err.to_string())])],
        (None, None) => vec![Line::from(vec![Span::raw(INDENT), dim("Loading the log…")])],
    };
    if view.log.value.is_some() && !view.placed.replace(true) {
        let error = lines.iter().position(|l| l.style.fg == Some(Color::Red));
        let height = usize::from(rest.height);
        view.scroll.set(match error {
            Some(at) => at.saturating_sub(height / 3),
            None => lines.len().saturating_sub(height),
        });
    }
    scrolled(frame, rest, lines, &view.scroll);
}

fn outcome_word(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Failed => "failed",
        Outcome::Cancelled => "cancelled",
        Outcome::Running => "running",
        Outcome::Queued => "queued",
        Outcome::Skipped => "skipped",
        Outcome::Neutral => "neutral",
    }
}

/// A log's lines, wrapped, with GitHub's markers turned into styles.
fn log_lines(text: &str, width: usize) -> Vec<Line<'static>> {
    let room = width.saturating_sub(INDENT.width()).max(10);
    let mut lines = Vec::new();
    for raw in text.lines() {
        let (style, shown) = if let Some(rest) = raw.strip_prefix("##[error]") {
            (Style::new().fg(Color::Red), rest.to_owned())
        } else if let Some(rest) = raw.strip_prefix("##[warning]") {
            (Style::new().fg(Color::Yellow), rest.to_owned())
        } else if let Some(rest) = raw.strip_prefix("##[group]") {
            (
                Style::new().add_modifier(Modifier::BOLD),
                format!("▸ {rest}"),
            )
        } else if raw.starts_with("##[endgroup]") {
            continue;
        } else if raw.starts_with("[command]") {
            (Style::new().fg(Color::DarkGray), raw.to_owned())
        } else {
            (Style::new(), raw.to_owned())
        };
        let mut rest = shown.as_str();
        loop {
            let mut cut = rest.len();
            let mut used = 0;
            for (i, c) in rest.char_indices() {
                let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                if used + w > room {
                    cut = i;
                    break;
                }
                used += w;
            }
            lines.push(
                Line::from(vec![Span::raw(INDENT), Span::raw(rest[..cut].to_owned())]).style(style),
            );
            rest = &rest[cut..];
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
}

/// The changed files, and the line of the picked one: the summary line
/// opens the whole diff.
fn code_lines(d: &Detail, width: usize) -> (Vec<Line<'static>>, Option<usize>) {
    let Some(pr) = d.pr() else {
        return (
            vec![Line::from(vec![Span::raw(INDENT), dim(loading_text(d))])],
            None,
        );
    };
    let marker = |picked: bool| {
        if picked {
            Span::raw(" ▌ ").fg(Color::Cyan)
        } else {
            Span::raw("   ")
        }
    };
    let s = if pr.files.len() == 1 { "" } else { "s" };
    let mut lines = vec![Line::from(vec![
        marker(d.code == 0),
        Span::raw(format!("{} file{s} changed  ", pr.files.len())).bold(),
        Span::raw(format!("+{}", pr.size.added)).fg(Color::Green),
        Span::raw(" "),
        Span::raw(format!("−{}", pr.size.removed)).fg(Color::Red),
    ])];
    lines.push(Line::default());
    let mut picked = (d.code == 0).then_some(0);
    for (n, file) in pr.files.iter().enumerate() {
        let here = d.code == n + 1;
        if here {
            picked = Some(lines.len());
        }
        let (mark, color) = match file.change {
            Change::Added => ("A", Color::Green),
            Change::Deleted => ("D", Color::Red),
            Change::Renamed => ("R", Color::Cyan),
            Change::Copied => ("C", Color::Cyan),
            Change::Modified => ("M", Color::Yellow),
        };
        let path = if here {
            Span::raw(file.path.clone()).bold()
        } else {
            Span::raw(file.path.clone())
        };
        lines.push(spread(
            vec![
                marker(here),
                Span::raw(mark).fg(color),
                Span::raw("  "),
                path,
            ],
            vec![
                Span::raw(format!("+{}", file.size.added)).fg(Color::Green),
                Span::raw(" "),
                Span::raw(format!("−{} ", file.size.removed)).fg(Color::Red),
            ],
            width,
        ));
    }
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::raw(INDENT),
        dim("enter reviews the picked file, or from the top · o opens the changes on GitHub"),
    ]));
    (lines, picked)
}

fn prompt_height(d: &Detail, width: u16) -> u16 {
    match &d.mode {
        Mode::Browse | Mode::Help => 0,
        Mode::Choose { .. } | Mode::Confirm { .. } => 2,
        Mode::Compose { input, .. } => {
            let rows = input.rows(usize::from(width.saturating_sub(4))).0.len();
            (rows as u16).clamp(1, 8) + 2
        }
    }
}

fn compose_title(d: &Detail, what: &Compose) -> String {
    let n = d.number();
    match what {
        Compose::Comment => format!(" Comment on {n} "),
        Compose::Approve { .. } => {
            format!(" Approve {n}: an optional comment, or enter to approve ")
        }
        Compose::RequestChanges { .. } => {
            format!(" Request changes on {n}: say what should change ")
        }
        Compose::Reply { place, .. } => format!(" Reply on {place} "),
        Compose::Quote { author, .. } => format!(" Reply to {author}, quoting them "),
    }
}

fn draw_prompt(d: &Detail, frame: &mut Frame, area: Rect) {
    match &d.mode {
        Mode::Browse | Mode::Help => {}
        Mode::Choose { title, options } => {
            let mut spans = vec![Span::raw(INDENT), Span::raw(title.clone()).bold()];
            for option in options {
                spans.push(Span::raw("   "));
                spans.push(Span::raw(option.key.to_string()).fg(Color::Cyan).bold());
                spans.push(Span::raw(format!(" {}", option.label)));
            }
            spans.push(dim("   esc cancel"));
            frame.render_widget(
                Paragraph::new(vec![Line::default(), Line::from(spans)]),
                area,
            );
        }
        Mode::Confirm { question, .. } => {
            let line = Line::from(vec![
                Span::raw(INDENT),
                Span::raw(question.clone()).fg(Color::Yellow).bold(),
                dim("   enter confirm · esc cancel"),
            ]);
            frame.render_widget(Paragraph::new(vec![Line::default(), line]), area);
        }
        Mode::Compose { what, input } => {
            let block = Block::bordered()
                .title(compose_title(d, what))
                .border_style(Style::new().fg(Color::Cyan));
            let inner = block.inner(area);
            frame.render_widget(block, area);
            let (rows, (col, row)) = input.rows(usize::from(inner.width.saturating_sub(1)));
            let height = usize::from(inner.height).max(1);
            let top = row.saturating_sub(height - 1);
            let shown: Vec<Line> = rows
                .into_iter()
                .skip(top)
                .take(height)
                .map(Line::from)
                .collect();
            frame.render_widget(Paragraph::new(shown), inner);
            frame.set_cursor_position((inner.x + col as u16, inner.y + (row - top) as u16));
        }
    }
}

const HELP: &[(&str, &str)] = &[
    ("←→, tab, 1-5", "switch tabs"),
    ("↑↓ j k", "scroll; on Checks and Code, pick a job or file"),
    ("space b, PgDn PgUp", "scroll a page"),
    ("^d ^u", "scroll half a page"),
    ("g G, Home End", "go to the top or the bottom"),
    (
        "enter",
        "Comments: reply · Checks: steps and log · Code: review the diff here",
    ),
    ("] [", "pick the next or previous comment"),
    (
        "m",
        "merge: squash, merge commit or rebase, as the repo allows",
    ),
    (
        "x",
        "close, or reopen; an issue closes as completed or not planned",
    ),
    (
        "r",
        "ready for review or back to draft · on Checks, re-run the failed jobs",
    ),
    (
        "a, A",
        "approve (with an optional comment), request changes",
    ),
    ("c", "comment"),
    (
        "s",
        "send to an agent: address the review comments, fix the failing check, or a pr prompt",
    ),
    ("o", "open on GitHub: the item, the picked comment or job"),
    (
        "y, Y, n",
        "copy the checkout command (an issue's link), the link, the number",
    ),
    ("R", "reload"),
    ("q, esc", "back to the list, or quit"),
];

fn draw_help(_d: &Detail, frame: &mut Frame, area: Rect) {
    crate::view::help::draw(frame, area, HELP);
}

pub fn status(d: &Detail, now: jiff::Timestamp) -> Line<'static> {
    let n = d.number();
    if let Some(action) = &d.busy {
        return Line::from(format!("{INDENT}{} {n}…", action.words().0)).fg(Color::Cyan);
    }
    // The oldest saved copy on screen, while any part is one.
    let saved = [d.detail.saved, d.threads.saved, d.checks.saved]
        .into_iter()
        .flatten()
        .min();
    if let Some(err) = &d.detail.error {
        let (verb, shown) = match (d.detail.saved, &d.detail.value) {
            (Some(at), _) => (
                "refresh",
                format!(" · showing the copy saved {}", ago(at, now)),
            ),
            (None, Some(_)) => ("load", " · showing what loaded before".to_owned()),
            (None, None) => ("load", String::new()),
        };
        return Line::from(vec![
            Span::raw(format!("{INDENT}Couldn't {verb} {n}: {err}")).fg(Color::Red),
            dim(shown),
        ]);
    }
    let loading = d.detail.loading || d.threads.loading || d.checks.loading;
    if let Some(at) = saved.filter(|_| loading) {
        return Line::from(format!(
            "{INDENT}Refreshing… showing the copy saved {}",
            ago(at, now)
        ))
        .fg(Color::DarkGray);
    }
    let mut problems = vec![];
    if let Some(err) = &d.threads.error {
        problems.push(format!("threads: {err}"));
    }
    if let Some(err) = &d.checks.error {
        problems.push(format!("checks: {err}"));
    }
    if !problems.is_empty() {
        return Line::from(format!("{INDENT}Couldn't load the {}", problems.join("; ")))
            .fg(Color::Red);
    }
    if loading {
        return Line::from(format!("{INDENT}Loading…")).fg(Color::DarkGray);
    }
    match d.detail.value.as_ref().and_then(|v| v.warning.as_ref()) {
        Some(warning) => Line::from(format!("{INDENT}{warning}")).fg(Color::Yellow),
        None => Line::default(),
    }
}

/// The hints for what's on screen, most important first: a narrow key
/// line keeps the first that fit, then `? keys`.
pub fn keys(d: &Detail) -> Line<'static> {
    let keys: Vec<&str> = match (&d.mode, d.tab, d.log.is_some(), d.is_pr()) {
        (Mode::Help, ..) => vec!["any key closes"],
        (Mode::Choose { .. }, ..) => vec!["press a letter to choose", "esc cancel"],
        (Mode::Confirm { .. }, ..) => vec!["enter confirm", "esc cancel"],
        (Mode::Compose { .. }, ..) => vec!["enter send", "alt+enter new line", "esc cancel"],
        (_, Tab::Comments, ..) => {
            vec![
                "] [ pick",
                "enter reply",
                "c comment",
                "←→ tabs",
                "q back",
                "o open",
                "? keys",
            ]
        }
        (_, Tab::Checks, false, _) => vec![
            "↑↓ pick",
            "enter steps and log",
            "r re-run failed",
            "←→ tabs",
            "q back",
            "o open",
            "? keys",
        ],
        (_, Tab::Checks, true, _) => {
            vec![
                "↑↓ scroll",
                "r re-run failed",
                "o open",
                "esc jobs",
                "? keys",
            ]
        }
        (_, Tab::Code, ..) => vec![
            "↑↓ pick",
            "enter review",
            "←→ tabs",
            "q back",
            "o open on GitHub",
            "y copy checkout",
            "? keys",
        ],
        (_, _, _, Some(false)) => vec![
            "←→ tabs",
            "c comment",
            "x close/reopen",
            "q back",
            "o browser",
            "y copy link",
            "R reload",
            "? keys",
        ],
        _ => vec![
            "←→ tabs",
            "s send to agent",
            "c comment",
            "a approve",
            "m merge",
            "q back",
            "o browser",
            "r ready/draft",
            "x close",
            "y copy",
            "? keys",
        ],
    };
    Line::from(format!("{INDENT}{}", keys.join(" · "))).fg(Color::DarkGray)
}

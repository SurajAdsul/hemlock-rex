//! Drawing the picker. Reads the screen; decides nothing.

use super::state::{Context, Screen, visible};
use crate::prompts::model::Prompt;
use crate::prompts::paste::Undelivered;
use crate::prompts::template::{Segment, Var};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

/// The header, body and hint line.
fn frame_areas(area: Rect) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area)
}

pub fn draw(frame: &mut Frame, screen: &Screen, cx: &Context, warning: Option<&str>) {
    let [header, body, footer] = frame_areas(frame.area());
    frame.render_widget(header_line(cx), header);
    draw_body(frame, body, screen, cx);
    frame.render_widget(footer_line(screen, warning), footer);
}

fn draw_body(frame: &mut Frame, body: Rect, screen: &Screen, cx: &Context) {
    match screen {
        Screen::Browse(state) => browse(frame, body, &state.query, state.selected, cx),
        Screen::Fill {
            prompt,
            fields,
            focus,
            ..
        } => {
            if let Some(prompt) = cx.lib.get(prompt) {
                fill(frame, body, prompt, fields, *focus, cx);
            }
        }
        Screen::Confirm(paste) => confirm(frame, body, &paste.keys),
        Screen::Failed(undelivered) => failed(frame, body, undelivered),
        Screen::ConfirmDelete { prompt, .. } => {
            let title = cx.lib.get(prompt).map_or(prompt.as_str(), |p| &p.title);
            frame.render_widget(
                Paragraph::new(Line::from(format!("Delete '{title}'? y/n")).bold())
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered()),
                body,
            );
        }
        Screen::Notice { back, .. } => draw_body(frame, body, back, cx),
    }
}

fn footer_line(screen: &Screen, warning: Option<&str>) -> Line<'static> {
    match (warning, screen) {
        (_, Screen::Notice { message, .. }) => Line::from(message.clone()).fg(Color::Yellow),
        (Some(w), _) => Line::from(w.to_owned()).fg(Color::Yellow),
        (None, Screen::Browse(_)) => {
            hint("⏎ paste · ⇧⏎ submit · ^e edit · ^n new · ^y dup · ^p pin · ^d del · esc quit")
        }
        (None, Screen::Fill { .. }) => {
            hint("tab next field · enter next/paste · ⇧enter/^s paste+submit · esc back")
        }
        (None, Screen::Confirm(_)) => hint("y/enter paste anyway · n/esc back"),
        (None, Screen::Failed(_)) => hint("any key closes"),
        (None, Screen::ConfirmDelete { .. }) => hint("y delete · n/esc keep"),
    }
}

/// The failure screen on its own, for the popup `hemlock prompts paste`
/// opens when its paste didn't land.
pub fn draw_undelivered(frame: &mut Frame, undelivered: &Undelivered) {
    let [header, body, footer] = frame_areas(frame.area());
    frame.render_widget(
        Line::from(" HemLock prompts ").add_modifier(Modifier::BOLD),
        header,
    );
    failed(frame, body, undelivered);
    frame.render_widget(hint("any key closes"), footer);
}

fn hint(text: &str) -> Line<'static> {
    Line::from(text.to_owned()).fg(Color::DarkGray)
}

fn header_line(cx: &Context) -> Line<'static> {
    let cwd = cx
        .target
        .cwd
        .as_ref()
        .map(|c| tilde(&c.display().to_string()))
        .unwrap_or_default();
    Line::from(vec![
        Span::styled(
            " HemLock prompts ",
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("→ {} ", cx.target.app.label()),
            Style::new().fg(Color::Cyan),
        ),
        Span::styled(cwd, Style::new().fg(Color::DarkGray)),
    ])
}

fn tilde(path: &str) -> String {
    match std::env::home_dir().map(|h| h.display().to_string()) {
        Some(home) if path.starts_with(&home) => format!("~{}", &path[home.len()..]),
        _ => path.to_owned(),
    }
}

/// The search box, the list and the preview.
fn browse_areas(area: Rect) -> [Rect; 3] {
    let [search, rest] = Layout::vertical([Constraint::Length(3), Constraint::Fill(1)]).areas(area);
    let [list, preview] =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(rest);
    [search, list, preview]
}

/// How many rows the list shows in a frame of this size.
pub fn page_size(area: Rect) -> usize {
    let [_, body, _] = frame_areas(area);
    let [_, list, _] = browse_areas(body);
    usize::from(list.height.saturating_sub(2)).max(1)
}

fn browse(frame: &mut Frame, area: Rect, query: &str, selected: usize, cx: &Context) {
    let [search, list_area, preview_area] = browse_areas(area);
    frame.render_widget(
        Paragraph::new(format!("> {query}")).block(Block::bordered()),
        search,
    );
    frame.set_cursor_position((search.x + 3 + query.chars().count() as u16, search.y + 1));

    let shown = visible(query, cx);
    let items: Vec<ListItem> = shown
        .iter()
        .map(|p| {
            let slot = p.pinned.map_or("  ".to_owned(), |n| format!("{n} "));
            let mut row = Line::from(vec![
                Span::raw(slot).fg(Color::DarkGray),
                Span::raw(p.title.clone()),
            ]);
            if !p.apps.is_empty() {
                let badges: Vec<String> = p.apps.iter().map(|a| a.badge()).collect();
                row.push_span(Span::raw(format!("  {}", badges.join(" "))).fg(Color::DarkGray));
            }
            ListItem::new(row)
        })
        .collect();
    let empty = items.is_empty();
    let list = List::new(items)
        .block(Block::bordered())
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default()
        .with_selected((!empty).then_some(selected.min(shown.len().saturating_sub(1))));
    frame.render_stateful_widget(list, list_area, &mut state);

    let preview = match state.selected().and_then(|i| shown.get(i)) {
        Some(prompt) => {
            let mut text = Text::from(details(prompt, cx));
            text.extend(preview_text(prompt, &[], cx));
            text
        }
        None if cx.lib.prompts.is_empty() => Text::from("No prompts yet. Press ^n to write one."),
        None => Text::from("Nothing matches."),
    };
    frame.render_widget(
        Paragraph::new(preview)
            .wrap(Wrap { trim: false })
            .block(Block::bordered()),
        preview_area,
    );
}

fn fill(
    frame: &mut Frame,
    area: Rect,
    prompt: &Prompt,
    fields: &[(String, String)],
    focus: usize,
    cx: &Context,
) {
    let [form, preview] = Layout::vertical([
        Constraint::Length(fields.len() as u16 + 2),
        Constraint::Fill(1),
    ])
    .areas(area);
    let width = fields
        .iter()
        .map(|(n, _)| n.chars().count())
        .max()
        .unwrap_or(0);
    let lines: Vec<Line> = fields
        .iter()
        .enumerate()
        .map(|(i, (name, value))| {
            let style = if i == focus {
                Style::new().fg(Color::Yellow)
            } else {
                Style::new()
            };
            Line::from(vec![
                Span::styled(format!("{name:>width$}: "), style),
                Span::raw(value.clone()),
            ])
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(prompt.title.clone())),
        form,
    );
    let value = &fields[focus].1;
    frame.set_cursor_position((
        form.x + 1 + width as u16 + 2 + value.chars().count() as u16,
        form.y + 1 + focus as u16,
    ));
    frame.render_widget(
        Paragraph::new(preview_text(prompt, fields, cx))
            .wrap(Wrap { trim: false })
            .block(Block::bordered()),
        preview,
    );
}

fn confirm(frame: &mut Frame, area: Rect, keys: &str) {
    let lines = keys.matches('\r').count() + 1;
    let text = Text::from(vec![
        Line::from("This pane isn't in bracketed-paste mode.").bold(),
        Line::from(""),
        Line::from(format!(
            "Its program would take each of the {lines} lines as typed, and a shell runs each one as it lands."
        )),
        Line::from("Paste anyway?"),
    ]);
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .block(Block::bordered()),
        area,
    );
}

/// Says the paste didn't land and where the text went. When the clipboard
/// couldn't take it either, shows the text so it can be selected.
fn failed(frame: &mut Frame, area: Rect, undelivered: &Undelivered) {
    let Undelivered {
        reason,
        text,
        copied,
    } = undelivered;
    let mut lines = vec![Line::from(format!("Couldn't paste into that pane ({reason}).")).bold()];
    if *copied {
        lines.push(Line::from("Copied to your clipboard. Press any key."));
    } else {
        lines.push(Line::from(
            "Couldn't copy it to the clipboard either. Select the text below to copy it, then press any key.",
        ));
        lines.push(Line::from(""));
        lines.extend(text.lines().map(|l| Line::from(l.to_owned())));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(Block::bordered()),
        area,
    );
}

/// Tags, apps and usage, dimmed, above the preview's body.
fn details(prompt: &Prompt, cx: &Context) -> Vec<Line<'static>> {
    let mut facts = Vec::new();
    if !prompt.tags.is_empty() {
        facts.push(format!("tags: {}", prompt.tags.join(", ")));
    }
    if !prompt.apps.is_empty() {
        let apps: Vec<&str> = prompt.apps.iter().map(|a| a.label()).collect();
        facts.push(format!("apps: {}", apps.join(", ")));
    }
    let usage = match cx.lib.usage.of(&prompt.id) {
        Some(used) => format!(
            "used {}× · last {}",
            used.count,
            ago(cx.now - used.last_used)
        ),
        None => "never used".to_owned(),
    };
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines: Vec<Line> = facts.into_iter().map(|f| Line::styled(f, dim)).collect();
    lines.push(Line::styled(usage, dim));
    lines.push(Line::default());
    lines
}

/// How long ago, roughly: "just now", "5m ago", "3h ago", "2d ago" and so on.
fn ago(seconds: i64) -> String {
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    if minutes < 1 {
        "just now".to_owned()
    } else if hours < 1 {
        format!("{minutes}m ago")
    } else if days < 1 {
        format!("{hours}h ago")
    } else if days < 14 {
        format!("{days}d ago")
    } else if days < 60 {
        format!("{}w ago", days / 7)
    } else if days < 365 {
        format!("{}mo ago", days / 30)
    } else {
        format!("{}y ago", days / 365)
    }
}

/// The prompt's body with builtins shown as their values and user variables
/// as typed so far, each highlighted.
fn preview_text(prompt: &Prompt, fields: &[(String, String)], cx: &Context) -> Text<'static> {
    let mut lines = vec![Line::default()];
    let mut push = |text: &str, style: Style| {
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                lines.push(Line::default());
            }
            if !part.is_empty() {
                lines
                    .last_mut()
                    .expect("starts with a line")
                    .push_span(Span::styled(part.to_owned(), style));
            }
        }
    };
    for segment in prompt.body.segments() {
        match segment {
            Segment::Text(text) => push(text, Style::new()),
            Segment::Var(Var::Builtin(b)) => push(
                cx.builtins.get(b).map_or("", String::as_str),
                Style::new().fg(Color::Cyan),
            ),
            Segment::Var(Var::User(name)) => match fields.iter().find(|(n, _)| n == name) {
                Some((_, value)) if !value.is_empty() => {
                    push(value, Style::new().fg(Color::Yellow))
                }
                _ => push(
                    &format!("{{{{{name}}}}}"),
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::DIM),
                ),
            },
        }
    }
    Text::from(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_read_in_the_largest_whole_unit() {
        let cases = [
            (-5, "just now"),
            (59, "just now"),
            (60, "1m ago"),
            (3_599, "59m ago"),
            (3_600, "1h ago"),
            (86_399, "23h ago"),
            (86_400, "1d ago"),
            (13 * 86_400, "13d ago"),
            (14 * 86_400, "2w ago"),
            (90 * 86_400, "3mo ago"),
            (800 * 86_400, "2y ago"),
        ];
        for (seconds, want) in cases {
            assert_eq!(ago(seconds), want, "{seconds}s");
        }
    }
}

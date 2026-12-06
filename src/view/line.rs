//! Helpers for building one line of a screen.

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// `left` and `right` on one line `width` wide, `right` against the edge
/// and one column in from it; `left` is cut to make room.
pub fn spread(left: Vec<Span<'static>>, right: Vec<Span<'static>>, width: usize) -> Line<'static> {
    let right_width: usize = right.iter().map(|s| s.content.width()).sum();
    let mut room = width.saturating_sub(right_width + 1);
    let mut spans = Vec::new();
    for span in left {
        let w = span.content.width();
        if w <= room {
            room -= w;
            spans.push(span);
            continue;
        }
        let cut = truncate(&span.content, room);
        room = room.saturating_sub(cut.width());
        spans.push(Span::styled(cut, span.style));
        break;
    }
    spans.push(Span::raw(" ".repeat(room + 1)));
    spans.extend(right);
    Line::from(spans)
}

/// The start of `text` that fits `room` columns, with `…` when it's cut.
pub fn truncate(text: &str, room: usize) -> String {
    if text.width() <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.to_string().width() + 1 > room {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// `line` without its leading spaces, and how many there were.
pub fn unindent(mut line: Line<'static>) -> (usize, Line<'static>) {
    let mut indent = 0;
    for span in &mut line.spans {
        let text = span.content.trim_start_matches(' ');
        indent += span.content.len() - text.len();
        let rest = !text.is_empty();
        span.content = text.to_owned().into();
        if rest {
            break;
        }
    }
    line.spans.retain(|span| !span.content.is_empty());
    (indent, line)
}

/// A key line, one style with its hints joined by ` · `, cut to `room`
/// columns, and to `most` hints when it has `? keys`, by dropping whole
/// hints from its end; `? keys`, which lists them all, stays last.
pub fn fit_hints(keys: Line<'static>, room: usize, most: usize) -> Line<'static> {
    let style = keys
        .spans
        .first()
        .map_or(keys.style, |s| keys.style.patch(s.style));
    let text: String = keys.spans.iter().map(|s| s.content.as_ref()).collect();
    let mut hints: Vec<&str> = text.split(HINT_GAP).collect();
    let help = hints
        .iter()
        .position(|&hint| hint == HELP)
        .map(|at| hints.remove(at));
    // Only a line with `? keys` can leave hints out while there's room.
    let most = if help.is_some() { most } else { usize::MAX };
    if keys.width() <= room && hints.len() <= most {
        return keys;
    }
    let line = |n: usize| {
        hints[..n]
            .iter()
            .copied()
            .chain(help)
            .collect::<Vec<_>>()
            .join(HINT_GAP)
    };
    let shown = (0..=hints.len().min(most))
        .rev()
        .map(line)
        .find(|line| line.width() <= room)
        .unwrap_or_default();
    Line::from(Span::styled(shown, style))
}

const HINT_GAP: &str = " · ";
const HELP: &str = "? keys";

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

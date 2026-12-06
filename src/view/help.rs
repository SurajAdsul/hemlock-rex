//! The keys overlay a screen opens with `?`: every key it takes, in a box
//! over its middle, closed by any key.

use super::line::truncate;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

/// The key column's least width; a longer key widens it for every row.
const KEY_COLUMN: usize = 22;

/// `keys`, each a key and what it does, boxed in the middle of `area`. A
/// row too long for the area is cut with `…`.
pub fn draw(frame: &mut Frame, area: Rect, keys: &[(&str, &str)]) {
    let column = keys
        .iter()
        .map(|(k, _)| k.width() + 1)
        .max()
        .unwrap_or(0)
        .max(KEY_COLUMN);
    let values = keys.iter().map(|(_, v)| v.width()).max().unwrap_or(0);
    // A space either side of the rows, inside the border.
    let inner = (1 + column + values + 1).min(usize::from(area.width.saturating_sub(2)));
    let height = (keys.len() as u16 + 2).min(area.height);
    let width = inner as u16 + 2;
    let box_area = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width: width.min(area.width),
        height,
    };
    let room = inner.saturating_sub(1);
    let lines: Vec<Line> = keys
        .iter()
        .map(|(k, v)| {
            let key = truncate(&format!(" {k:<column$}"), room + 1);
            let value = truncate(v, (room + 1).saturating_sub(key.width()));
            Line::from(vec![Span::raw(key).fg(Color::Cyan), Span::raw(value)])
        })
        .collect();
    frame.render_widget(Clear, box_area);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Keys · any key closes ")),
        box_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn shown(keys: &[(&str, &str)], width: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
        terminal.draw(|f| draw(f, f.area(), keys)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..6)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    const KEYS: &[(&str, &str)] = &[
        ("type", "filter by title, number, author or branch"),
        ("↑↓ PgUp PgDn Home End + more", "move"),
    ];

    #[test]
    fn every_row_shows_whole_with_a_long_key_and_a_long_value() {
        let rows = shown(KEYS, 100).join("\n");
        assert!(
            rows.contains(
                "type                         filter by title, number, author or branch │"
            ),
            "{rows}"
        );
        assert!(
            rows.contains("│ ↑↓ PgUp PgDn Home End + more move"),
            "{rows}"
        );
    }

    #[test]
    fn a_pane_too_narrow_cuts_rows_with_an_ellipsis_inside_the_box() {
        let rows = shown(KEYS, 50);
        let row = rows.iter().find(|r| r.contains("type")).unwrap();
        assert!(row.contains("filter by title, …│"), "{rows:#?}");
        assert!(row.starts_with('│') && row.ends_with('│'), "{rows:#?}");
    }
}

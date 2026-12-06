//! The keys overlay a screen opens with `?`: every key it takes, in a box
//! over its middle, closed by any key.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

/// `keys`, each a key and what it does, boxed in the middle of `area`.
pub fn draw(frame: &mut Frame, area: Rect, keys: &[(&str, &str)]) {
    let width = keys
        .iter()
        .map(|(k, v)| k.width() + v.width() + 4)
        .max()
        .unwrap_or(40)
        .min(usize::from(area.width.saturating_sub(4))) as u16;
    let height = (keys.len() as u16 + 2).min(area.height);
    let box_area = Rect {
        x: area.x + (area.width.saturating_sub(width + 2)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width: width + 2,
        height,
    };
    let lines: Vec<Line> = keys
        .iter()
        .map(|(k, v)| {
            Line::from(vec![
                Span::raw(format!(" {k:<22}")).fg(Color::Cyan),
                Span::raw(v.to_string()),
            ])
        })
        .collect();
    frame.render_widget(Clear, box_area);
    frame.render_widget(
        Paragraph::new(lines).block(Block::bordered().title(" Keys · any key closes ")),
        box_area,
    );
}

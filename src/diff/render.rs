//! Rows into screen lines: gutters, tints, changed-word marks, wrapping
//! and sideways scrolling. Only rows on screen are drawn, so the cost
//! follows the pane's height, not the diff's length.

use super::comments::{CommentId, Review, Side, State, Target};
use super::layout::{Cell, Code, Layout, Mode, Placed, Row};
use super::patch::{Diff, FileDiff, Kind, Status};
use super::syntax::{Scope, Span as Token, Syntax};
use super::theme::Theme;
use crate::view::design::DiffNumbers;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

const TAB: usize = 4;
/// Columns of one line turned into glyphs at most, so a minified line
/// megabytes long draws as fast as a short one; the rest is marked cut.
const MAX_COLUMNS: usize = 4096;

/// Everything a row needs to be drawn.
pub struct Look<'a> {
    pub layout: &'a Layout,
    pub diff: &'a Diff,
    pub review: &'a Review,
    pub syntax: &'a Syntax,
    pub theme: Theme,
    pub width: u16,
    pub mode: Mode,
    pub wrap: bool,
    /// Columns of code scrolled off to the left.
    pub hscroll: usize,
    /// The files' full contents are still loading, so no fold opens yet.
    pub loading: bool,
    pub numbers: DiffNumbers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    Cursor,
    Selected,
}

/// One column-counted piece of text.
#[derive(Debug, Clone)]
struct Glyph {
    text: String,
    width: usize,
    style: Style,
}

impl Look<'_> {
    fn num_width(&self) -> usize {
        self.layout.num_width
    }

    /// Marker, number and a space.
    fn gutter_width(&self, mode: Mode) -> usize {
        match mode {
            Mode::Split => 1 + self.num_width() + 1,
            Mode::Inline => 1 + 2 * (self.num_width() + 1),
        }
    }

    /// Where code text starts, for notes and comments to line up with.
    fn text_column(&self) -> usize {
        self.gutter_width(self.mode)
    }

    /// The width of each side's code in split, or of the code in inline.
    fn text_width(&self, mode: Mode) -> usize {
        let width = usize::from(self.width);
        match mode {
            Mode::Split => width.saturating_sub(1 + 2 * self.gutter_width(mode)) / 2,
            Mode::Inline => width.saturating_sub(self.gutter_width(mode)),
        }
        .max(1)
    }

    /// A new or deleted file has one side only, so even the split layout
    /// gives its code the full width.
    fn code_mode(&self, file: usize) -> Mode {
        let one_sided = self
            .diff
            .files
            .get(file)
            .is_some_and(|f| matches!(f.status, Status::Added | Status::Deleted));
        if one_sided { Mode::Inline } else { self.mode }
    }

    pub fn lines(&self, row: usize, mark: Mark) -> Vec<Line<'static>> {
        match &self.layout.rows[row] {
            Row::Spacer => vec![Line::default()],
            Row::Header {
                file,
                folded,
                viewed,
            } => {
                vec![self.header(&self.diff.files[*file], *folded, *viewed, mark)]
            }
            Row::Note { text, .. } => {
                let pad = " ".repeat(self.text_column());
                vec![self.marked(
                    Line::from(vec![
                        Span::raw(pad),
                        Span::styled(text.clone(), Style::new().fg(Color::DarkGray).italic()),
                    ]),
                    mark,
                )]
            }
            Row::Fold {
                file,
                new,
                lines,
                label,
                expandable,
                ..
            } => {
                let label = self.fold_label(*file, new + lines, label);
                vec![self.fold(*lines, &label, *expandable, mark)]
            }
            Row::Code(code) => match self.code_mode(code.file) {
                Mode::Split => self.split(code, mark),
                Mode::Inline => self.inline(code, mark),
            },
            Row::Comment { id, placed } => self.comment(*id, *placed),
        }
    }

    /// How many screen lines a row takes.
    pub fn height(&self, row: usize) -> usize {
        match &self.layout.rows[row] {
            Row::Code(_) if !self.wrap => 1,
            Row::Code(_) | Row::Comment { .. } => self.lines(row, Mark::None).len(),
            _ => 1,
        }
    }

    fn marked(&self, line: Line<'static>, mark: Mark) -> Line<'static> {
        match mark {
            Mark::None => line,
            Mark::Cursor => line.patch_style(self.theme.cursor()),
            Mark::Selected => line.patch_style(self.theme.selected()),
        }
    }

    fn header(&self, file: &FileDiff, folded: bool, viewed: bool, mark: Mark) -> Line<'static> {
        let path = file.path();
        let (dir, name) = match path.rfind('/') {
            Some(at) => (&path[..=at], &path[at + 1..]),
            None => ("", path),
        };
        let marker = match (mark, folded) {
            (Mark::Cursor, _) => Span::styled("▌ ", Style::new().fg(Color::Blue).bold()),
            (_, true) => Span::styled("▸ ", Style::new().fg(Color::DarkGray)),
            (_, false) => Span::styled("▎ ", Style::new().fg(Color::Blue)),
        };
        let mut spans = vec![
            marker,
            Span::styled(dir.to_owned(), Style::new().fg(Color::DarkGray)),
            Span::styled(name.to_owned(), Style::new().bold()),
        ];
        let (added, removed) = file.counts();
        if added > 0 {
            spans.push(Span::styled(
                format!(" +{added}"),
                Style::new().fg(Color::Green),
            ));
        }
        if removed > 0 {
            spans.push(Span::styled(
                format!(" −{removed}"),
                Style::new().fg(Color::Red),
            ));
        }
        let dim = Style::new().fg(Color::DarkGray);
        let old = file.old_path.as_deref().unwrap_or("");
        let status = match file.status {
            Status::Modified => None,
            Status::Added => Some("new file".to_owned()),
            Status::Deleted => Some("deleted".to_owned()),
            Status::Renamed { similarity } if similarity < 100 => {
                Some(format!("renamed from {old} ({similarity}% similar)"))
            }
            Status::Renamed { .. } => Some(format!("renamed from {old}")),
            Status::Copied { .. } => Some(format!("copied from {old}")),
        };
        if let Some(status) = status {
            spans.push(Span::styled(format!("  {status}"), dim));
        }
        if matches!(file.body, super::patch::Body::Binary) {
            spans.push(Span::styled("  binary", dim));
        }
        let notes = self
            .review
            .comments
            .iter()
            .filter(|c| c.file() == Some(path))
            .count();
        if folded && notes > 0 {
            let s = if notes == 1 { "" } else { "s" };
            spans.push(Span::styled(
                format!("  {notes} comment{s}"),
                Style::new().fg(Color::Yellow),
            ));
        }
        if viewed {
            spans.push(Span::styled("  ✓ viewed", Style::new().fg(Color::Green)));
        }
        self.marked(Line::from(spans), mark)
    }

    /// What a folded run is labelled with: the scope the code below it sits
    /// in, from the parse tree, or git's function context for a language
    /// with no structure.
    fn fold_label(&self, file: usize, below: u32, git: &str) -> String {
        match self.syntax.get(file, Side::New) {
            Some(parsed) if parsed.structured() => parsed
                .enclosing(below)
                .map(|scope| scope.header.clone())
                .unwrap_or_default(),
            _ => git.to_owned(),
        }
    }

    /// A scope's first line, pinned above the code while it scrolls: its
    /// number and coloured text across the full width, underlined when
    /// it's the last pinned line.
    pub fn sticky(&self, file: usize, side: Side, scope: &Scope, last: bool) -> Line<'static> {
        let w = self.num_width();
        let text = self
            .syntax
            .line(file, side, scope.start)
            .unwrap_or_default();
        let tokens = self
            .syntax
            .get(file, side)
            .map_or(&[][..], |p| p.tokens(scope.start));
        let pad = self.text_column().saturating_sub(w + 1);
        let mut spans = vec![Span::styled(
            format!("{}{:>w$} ", " ".repeat(pad), scope.start),
            Style::new().fg(Color::DarkGray),
        )];
        let width = usize::from(self.width).saturating_sub(self.text_column());
        let glyphs = glyphs(text, &[], tokens, Style::new(), Style::new());
        spans.extend(padded(&window(&glyphs, 0, width), width, Style::new()));
        let line = Line::from(spans);
        if last {
            line.patch_style(Style::new().add_modifier(Modifier::UNDERLINED))
        } else {
            line
        }
    }

    fn fold(&self, lines: u32, label: &str, expandable: bool, mark: Mark) -> Line<'static> {
        let dim = Style::new().fg(Color::DarkGray);
        let s = if lines == 1 { "" } else { "s" };
        let mut spans = vec![
            Span::raw(" ".repeat(self.text_column().saturating_sub(2))),
            Span::styled(format!("⋯ {lines} unmodified line{s}"), dim),
        ];
        if !label.is_empty() {
            spans.push(Span::styled(" · ", dim));
            spans.push(Span::styled(label.to_owned(), dim.italic()));
        }
        if mark == Mark::Cursor {
            let hint = if expandable {
                "   enter shows them"
            } else if self.loading {
                "   loading the full files…"
            } else {
                "   not loaded, so they can't be shown"
            };
            spans.push(Span::styled(hint, Style::new().fg(Color::Blue)));
        }
        self.marked(Line::from(spans), mark)
    }

    fn comment(&self, id: CommentId, placed: Placed) -> Vec<Line<'static>> {
        let Some(comment) = self.review.get(id) else {
            return vec![Line::default()];
        };
        let lead = match (&comment.target, placed) {
            (_, Placed::Gone) => format!("{} · not in the diff now · ", comment.place()),
            (_, Placed::Moved) => format!("{} · its code changed · ", comment.place()),
            (Target::File { .. }, _) => "note on this file · ".to_owned(),
            (Target::Change, _) => "note on the whole change · ".to_owned(),
            (Target::Line { .. }, _) => String::new(),
        };
        let indent = self.text_column().saturating_sub(2);
        let width = usize::from(self.width).saturating_sub(indent + 2).max(10);
        let bar = Span::styled("▍ ", Style::new().fg(state_colour(&comment.state)));
        let text_style = Style::new().fg(Color::Yellow);
        let mut glyphs = glyphs(
            &lead,
            &[],
            &[],
            Style::new().fg(Color::DarkGray),
            Style::new(),
        );
        for (n, line) in comment.body.lines().enumerate() {
            if n > 0 {
                glyphs.push(Glyph {
                    text: "\n".to_owned(),
                    width: 0,
                    style: text_style,
                });
            }
            glyphs.extend(super::render::glyphs(
                line,
                &[],
                &[],
                text_style,
                text_style,
            ));
        }
        let mut out = Vec::new();
        for chunk in wrap_glyphs(&glyphs, width) {
            let mut spans = vec![Span::raw(" ".repeat(indent)), bar.clone()];
            spans.extend(spans_of(&chunk));
            out.push(Line::from(spans));
        }
        if out.is_empty() {
            out.push(Line::from(vec![Span::raw(" ".repeat(indent)), bar]));
        }
        out
    }

    /// A cell's code as glyphs, with its syntax colours, tint and word
    /// marks. Without tints a changed line keeps git's red or green text,
    /// so only unchanged lines take syntax colours.
    fn cell_glyphs(
        &self,
        file: usize,
        side: Side,
        cell: &Cell,
        marks: &[Range<usize>],
        mark: Mark,
    ) -> Vec<Glyph> {
        let tokens = if self.theme.has_tints() || cell.kind == Kind::Context {
            self.syntax
                .get(file, side)
                .map_or(&[][..], |p| p.tokens(cell.no))
        } else {
            &[]
        };
        let mut base = self.theme.line(cell.kind);
        if cell.kind == Kind::Context {
            base = base.patch(match mark {
                Mark::Cursor => self.theme.cursor(),
                Mark::Selected => self.theme.selected(),
                Mark::None => Style::new(),
            });
        }
        let word = base.patch(self.theme.word(cell.kind));
        let mut out = glyphs(&cell.text, marks, tokens, base, word);
        if cell.no_eol {
            out.extend(glyphs(
                " ⊘ no newline at end of file",
                &[],
                &[],
                base.fg(Color::DarkGray).italic(),
                base,
            ));
        }
        out
    }

    fn marks(&self, code: &Code) -> (&[Range<usize>], &[Range<usize>]) {
        match code.pair.and_then(|p| self.layout.marks(p)) {
            Some(marks) => (&marks.old, &marks.new),
            None => (&[], &[]),
        }
    }

    /// The state of the comment whose dot sits on `cell`'s line.
    fn dot(&self, file: usize, side: Side, cell: Option<&Cell>) -> Option<&State> {
        let id = self.layout.dots.get(&(file, side, cell?.no))?;
        self.review.get(*id).map(|c| &c.state)
    }

    /// The marker and line number before a side's code. A comment's dot
    /// takes the marker's place on its line's first screen line.
    fn gutter(
        &self,
        cell: Option<&Cell>,
        mark: Mark,
        first: bool,
        dot: Option<&State>,
    ) -> Vec<Span<'static>> {
        let w = self.num_width();
        let Some(cell) = cell else {
            return vec![Span::raw(" ".repeat(w + 2))];
        };
        let accent = Theme::accent(cell.kind);
        let marker = match (mark, dot) {
            (_, Some(state)) if first => Span::styled(
                "●",
                Style::new()
                    .fg(state_colour(state))
                    .patch(self.mark_bg(mark)),
            ),
            (mark, _) => self.marker(mark, cell, accent),
        };
        let number = if first {
            format!("{:>w$} ", cell.no)
        } else {
            " ".repeat(w + 1)
        };
        let style = match (mark, self.numbers) {
            (Mark::Cursor, _) => Style::new().bold(),
            (Mark::Selected, _) => Style::new().fg(Color::Yellow),
            (Mark::None, DiffNumbers::Coloured) => Style::new().fg(accent),
            (Mark::None, DiffNumbers::Dim) => Style::new().fg(Color::DarkGray),
        };
        vec![
            marker,
            Span::styled(number, style.patch(self.mark_bg(mark))),
        ]
    }

    fn marker(&self, mark: Mark, cell: &Cell, accent: Color) -> Span<'static> {
        match mark {
            Mark::Cursor => Span::styled("▌", Style::new().fg(Color::Blue).bold()),
            Mark::Selected => Span::styled("┃", Style::new().fg(Color::Yellow).bold()),
            Mark::None if cell.kind == Kind::Context => Span::raw(" "),
            Mark::None => Span::styled("▌", Style::new().fg(accent)),
        }
    }

    fn mark_bg(&self, mark: Mark) -> Style {
        match mark {
            Mark::Cursor => self.theme.cursor(),
            Mark::Selected => self.theme.selected(),
            Mark::None => Style::new(),
        }
    }

    /// A side's code cut into screen lines: wrapped, or one line scrolled
    /// sideways with `‹` and `›` where it's cut.
    fn side_lines(&self, glyphs: &[Glyph], width: usize, fill: Style) -> Vec<Vec<Span<'static>>> {
        if self.wrap {
            let chunks = wrap_glyphs(glyphs, width);
            if chunks.is_empty() {
                return vec![vec![Span::styled(" ".repeat(width), fill)]];
            }
            return chunks
                .iter()
                .map(|chunk| padded(chunk, width, fill))
                .collect();
        }
        vec![padded(&window(glyphs, self.hscroll, width), width, fill)]
    }

    fn split(&self, code: &Code, mark: Mark) -> Vec<Line<'static>> {
        let width = self.text_width(Mode::Split);
        let (old_marks, new_marks) = self.marks(code);
        let column =
            |cell: Option<&Cell>, side: Side, marks: &[Range<usize>]| -> Vec<Vec<Span<'static>>> {
                match cell {
                    Some(cell) => {
                        let fill = self.fill(cell, mark);
                        let glyphs = self.cell_glyphs(code.file, side, cell, marks, mark);
                        self.side_lines(&glyphs, width, fill)
                    }
                    None => vec![vec![Span::raw(" ".repeat(width))]],
                }
            };
        let left = column(code.old.as_ref(), Side::Old, old_marks);
        let right = column(code.new.as_ref(), Side::New, new_marks);
        let height = left.len().max(right.len());
        let blank = vec![Span::raw(" ".repeat(width))];
        let old_dot = self.dot(code.file, Side::Old, code.old.as_ref());
        let new_dot = self.dot(code.file, Side::New, code.new.as_ref());
        (0..height)
            .map(|k| {
                let mut spans = self.gutter(code.old.as_ref(), mark, k == 0, old_dot);
                spans.extend(left.get(k).cloned().unwrap_or_else(|| {
                    code.old
                        .as_ref()
                        .map(|c| vec![Span::styled(" ".repeat(width), self.fill(c, mark))])
                        .unwrap_or_else(|| blank.clone())
                }));
                spans.push(Span::styled("│", Style::new().fg(Color::DarkGray)));
                spans.extend(self.gutter(code.new.as_ref(), mark, k == 0, new_dot));
                spans.extend(right.get(k).cloned().unwrap_or_else(|| {
                    code.new
                        .as_ref()
                        .map(|c| vec![Span::styled(" ".repeat(width), self.fill(c, mark))])
                        .unwrap_or_else(|| blank.clone())
                }));
                Line::from(spans)
            })
            .collect()
    }

    fn inline(&self, code: &Code, mark: Mark) -> Vec<Line<'static>> {
        let width = self.text_width(Mode::Inline);
        let (old_marks, new_marks) = self.marks(code);
        let (cell, side, marks) = match (&code.old, &code.new) {
            (Some(old), None) => (old, Side::Old, old_marks),
            (_, Some(new)) => (new, Side::New, new_marks),
            (None, None) => return vec![Line::default()],
        };
        let w = self.num_width();
        let num = |c: &Option<Cell>| match c {
            Some(c) => format!("{:>w$} ", c.no),
            None => " ".repeat(w + 1),
        };
        let fill = self.fill(cell, mark);
        let glyphs = self.cell_glyphs(code.file, side, cell, marks, mark);
        let lines = self.side_lines(&glyphs, width, fill);
        let first = self.gutter(
            Some(cell),
            mark,
            true,
            self.dot(code.file, side, Some(cell)),
        );
        let rest = self.gutter(Some(cell), mark, false, None);
        let number_style = match mark {
            Mark::Cursor => Style::new().bold(),
            Mark::Selected => Style::new().fg(Color::Yellow),
            Mark::None => Style::new().fg(Theme::accent(cell.kind)),
        }
        .patch(self.mark_bg(mark));
        lines
            .into_iter()
            .enumerate()
            .map(|(k, text)| {
                let mut spans = vec![if k == 0 {
                    first[0].clone()
                } else {
                    rest[0].clone()
                }];
                if k == 0 {
                    spans.push(Span::styled(
                        format!("{}{}", num(&code.old), num(&code.new)),
                        number_style,
                    ));
                } else {
                    spans.push(Span::styled(" ".repeat(2 * (w + 1)), number_style));
                }
                spans.extend(text);
                Line::from(spans)
            })
            .collect()
    }

    /// The background a side's empty columns get, so a tint runs the full width.
    fn fill(&self, cell: &Cell, mark: Mark) -> Style {
        let base = self.theme.line(cell.kind);
        let base = Style {
            fg: None,
            add_modifier: Modifier::empty(),
            ..base
        };
        if cell.kind == Kind::Context {
            base.patch(self.mark_bg(mark))
        } else {
            base
        }
    }
}

/// `text` as glyphs: tabs to the next stop, control characters made
/// visible, wide and combining characters counted right, cut after
/// `MAX_COLUMNS`. Bytes inside `marks` get `marked`, the rest `base`, each
/// with the colour of the syntax token they're in.
fn glyphs(
    text: &str,
    marks: &[Range<usize>],
    tokens: &[Token],
    base: Style,
    marked: Style,
) -> Vec<Glyph> {
    let text = text.strip_suffix('\r').unwrap_or(text);
    let mut out: Vec<Glyph> = Vec::with_capacity(text.len().min(MAX_COLUMNS));
    let mut column = 0;
    let mut token = tokens.iter().peekable();
    for (at, c) in text.char_indices() {
        if column >= MAX_COLUMNS {
            let cut = format!(" … {} more bytes", text.len() - at);
            out.push(Glyph {
                width: cut.chars().count(),
                text: cut,
                style: base.fg(Color::DarkGray),
            });
            break;
        }
        let mut style = if marks.iter().any(|r| r.contains(&at)) {
            marked
        } else {
            base
        };
        while token.next_if(|t| t.end <= at).is_some() {}
        if let Some(t) = token.peek()
            && t.start <= at
        {
            style = style.fg(t.token.colour());
        }
        if c == '\t' {
            let spaces = TAB - column % TAB;
            out.push(Glyph {
                text: " ".repeat(spaces),
                width: spaces,
                style,
            });
            column += spaces;
            continue;
        }
        if c.is_control() {
            let shown = char::from_u32(0x2400 + c as u32).unwrap_or('�');
            out.push(Glyph {
                text: shown.to_string(),
                width: 1,
                style: style.fg(Color::DarkGray),
            });
            column += 1;
            continue;
        }
        let width = c.width().unwrap_or(0);
        if width == 0 {
            if let Some(last) = out.last_mut() {
                last.text.push(c);
            }
            continue;
        }
        out.push(Glyph {
            text: c.to_string(),
            width,
            style,
        });
        column += width;
    }
    out
}

/// Glyphs cut into lines of at most `width` columns; `\n` glyphs break.
fn wrap_glyphs(glyphs: &[Glyph], width: usize) -> Vec<Vec<Glyph>> {
    let mut lines: Vec<Vec<Glyph>> = Vec::new();
    let mut line: Vec<Glyph> = Vec::new();
    let mut used = 0;
    for glyph in glyphs {
        if glyph.text == "\n" {
            lines.push(std::mem::take(&mut line));
            used = 0;
            continue;
        }
        if used + glyph.width > width && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        used += glyph.width;
        line.push(glyph.clone());
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The glyphs between columns `from` and `from + width`, with `‹` where
/// text is cut on the left and `›` where it's cut on the right.
fn window(glyphs: &[Glyph], from: usize, width: usize) -> Vec<Glyph> {
    let total: usize = glyphs.iter().map(|g| g.width).sum();
    let mut out = Vec::new();
    let mut column = 0;
    let mut used = 0;
    for glyph in glyphs {
        let start = column;
        column += glyph.width;
        if column <= from {
            continue;
        }
        if start < from {
            let shown = column - from;
            out.push(Glyph {
                text: " ".repeat(shown),
                width: shown,
                style: glyph.style,
            });
            used += shown;
            continue;
        }
        if used + glyph.width > width {
            break;
        }
        used += glyph.width;
        out.push(glyph.clone());
    }
    let cut = Style::new().fg(Color::DarkGray);
    if from > 0
        && total > 0
        && let Some(first) = out.first_mut()
    {
        let style = first.style.patch(cut);
        *first = Glyph {
            text: format!("‹{}", " ".repeat(first.width.saturating_sub(1))),
            width: first.width,
            style,
        };
    }
    if total > from + width && width > 0 {
        while out.iter().map(|g| g.width).sum::<usize>() > width - 1 {
            out.pop();
        }
        let style = out.last().map_or(Style::new(), |g| g.style).patch(cut);
        let used: usize = out.iter().map(|g| g.width).sum();
        if used < width - 1 {
            out.push(Glyph {
                text: " ".repeat(width - 1 - used),
                width: width - 1 - used,
                style,
            });
        }
        out.push(Glyph {
            text: "›".to_owned(),
            width: 1,
            style,
        });
    }
    out
}

/// Spans for `glyphs`, padded with `fill` to `width` columns.
fn padded(glyphs: &[Glyph], width: usize, fill: Style) -> Vec<Span<'static>> {
    let mut spans = spans_of(glyphs);
    let used: usize = glyphs.iter().map(|g| g.width).sum();
    if used < width {
        spans.push(Span::styled(" ".repeat(width - used), fill));
    }
    spans
}

/// Neighbouring glyphs with one style become one span.
fn spans_of(glyphs: &[Glyph]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut text = String::new();
    let mut style = None;
    for glyph in glyphs {
        if style != Some(glyph.style) {
            if let Some(style) = style {
                spans.push(Span::styled(std::mem::take(&mut text), style));
            }
            style = Some(glyph.style);
        }
        text.push_str(&glyph.text);
    }
    if let Some(style) = style {
        spans.push(Span::styled(text, style));
    }
    spans
}

/// The colour of a comment's dot, bar and state: grey while it's a draft,
/// cyan once sent to an agent, green once posted.
pub fn state_colour(state: &State) -> Color {
    match state {
        State::Draft => Color::DarkGray,
        State::Agent => Color::Cyan,
        State::Posted(_) => Color::Green,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::layout::Folds;
    use crate::diff::patch;

    const PATCH: &str = "diff --git a/src/app.rs b/src/app.rs
--- a/src/app.rs
+++ b/src/app.rs
@@ -1,3 +1,3 @@ fn main() {
 \tlet a = 1;
-let retries = 3;
+let retries = 5;
 done
";

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn render(mode: Mode, width: u16, wrap: bool, hscroll: usize) -> Vec<String> {
        let diff = patch::parse(PATCH).unwrap();
        let review = Review::default();
        let layout = Layout::build(&diff, &[], &review, &Folds::default(), mode);
        let look = Look {
            layout: &layout,
            diff: &diff,
            review: &review,
            syntax: &Syntax::default(),
            theme: Theme::default(),
            width,
            mode,
            wrap,
            hscroll,
            loading: false,
            numbers: DiffNumbers::Coloured,
        };
        (0..layout.rows.len())
            .flat_map(|row| look.lines(row, Mark::None))
            .map(|line| text(&line).trim_end().to_owned())
            .collect()
    }

    #[test]
    fn split_rows_put_old_and_new_side_by_side() {
        assert_eq!(
            render(Mode::Split, 50, false, 0),
            [
                "▎ src/app.rs +1 −1",
                "  1     let a = 1;      │  1     let a = 1;",
                "▌ 2 let retries = 3;    │▌ 2 let retries = 5;",
                "  3 done                │  3 done",
            ]
        );
    }

    #[test]
    fn inline_rows_show_both_line_numbers() {
        assert_eq!(
            render(Mode::Inline, 40, false, 0),
            [
                "▎ src/app.rs +1 −1",
                "  1  1     let a = 1;",
                "▌ 2    let retries = 3;",
                "▌    2 let retries = 5;",
                "  3  3 done",
            ]
        );
    }

    #[test]
    fn long_lines_are_cut_with_a_marker_or_wrapped() {
        let narrow = render(Mode::Split, 30, false, 0);
        assert_eq!(narrow[2], "▌ 2 let retri›│▌ 2 let retri›");
        let scrolled = render(Mode::Split, 30, false, 4);
        assert_eq!(scrolled[2], "▌ 2 ‹etries =›│▌ 2 ‹etries =›");
        let wrapped = render(Mode::Split, 30, true, 0);
        assert_eq!(
            &wrapped[3..5],
            ["▌ 2 let retrie│▌ 2 let retrie", "▌   s = 3;    │▌   s = 5;"]
        );
    }

    #[test]
    fn changed_words_get_their_own_style() {
        let diff = patch::parse(PATCH).unwrap();
        let review = Review::default();
        let layout = Layout::build(&diff, &[], &review, &Folds::default(), Mode::Split);
        let look = Look {
            layout: &layout,
            diff: &diff,
            review: &review,
            syntax: &Syntax::default(),
            theme: Theme::default(),
            width: 60,
            mode: Mode::Split,
            wrap: false,
            hscroll: 0,
            loading: false,
            numbers: DiffNumbers::Coloured,
        };
        let line = &look.lines(2, Mark::None)[0];
        let reversed: Vec<&str> = line
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(reversed, ["3", "5"]);
    }

    #[test]
    fn glyphs_expand_tabs_and_show_control_characters() {
        let g = glyphs("\tx\u{1}é\r", &[], &[], Style::new(), Style::new());
        let shown: String = g.iter().map(|g| g.text.as_str()).collect();
        assert_eq!(shown, "    x␁é");
        assert_eq!(g.iter().map(|g| g.width).sum::<usize>(), 7);
        let wide = glyphs("日本", &[], &[], Style::new(), Style::new());
        assert_eq!(wide.iter().map(|g| g.width).sum::<usize>(), 4);
    }

    #[test]
    fn a_line_megabytes_long_is_cut_after_max_columns() {
        let line = "a".repeat(1 << 20);
        let g = glyphs(&line, &[], &[], Style::new(), Style::new());
        let shown: String = g.iter().map(|g| g.text.as_str()).collect();
        let rest = (1 << 20) - MAX_COLUMNS;
        assert_eq!(
            shown,
            format!("{} … {rest} more bytes", "a".repeat(MAX_COLUMNS))
        );
    }
}

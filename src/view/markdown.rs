//! GitHub-flavoured Markdown (PR descriptions, issue bodies, comments) as styled terminal lines.
//!
//! Prose wraps at spaces and code lines at their last space that fits; a run with no space
//! to break at is split by characters. No line is wider than `width` unless the list and
//! quote nesting alone is.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::take;

use crate::diff::syntax::{self, Snippet};
use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkType};
use pulldown_cmark::{Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const CODE: Style = Style::new().fg(Color::Yellow);
const LINK: Style = Style::new()
    .fg(Color::Blue)
    .add_modifier(Modifier::UNDERLINED);
const DIM: Style = Style::new().fg(Color::DarkGray);
const IMAGE: Style = Style::new().fg(Color::Magenta);
const QUOTE_TEXT: Style = Style::new().fg(Color::Gray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
const ITALIC: Style = Style::new().add_modifier(Modifier::ITALIC);
const STRIKE: Style = Style::new().add_modifier(Modifier::CROSSED_OUT);
const BULLETS: [&str; 3] = ["•", "◦", "▪"];
/// The rule down the left of a code block, and the columns it takes.
const CODE_RULE: &str = "┃ ";
const SUMMARY_MARK: &str = "▾ ";
const DETAILS_INDENT: usize = 2;
const TABLE_GAP: &str = "  ";

/// GitHub-flavoured Markdown as terminal lines, wrapped to `width` columns,
/// and whether they're final: `false` while a code block shows plain
/// because its language's colours are still compiling.
fn render(markdown: &str, width: u16) -> (Vec<Line<'static>>, bool) {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut renderer = Renderer::new(usize::from(width));
    for event in Parser::new_ext(markdown, options) {
        renderer.event(event);
    }
    let complete = !renderer.compiling;
    (renderer.finish(), complete)
}

/// Rendered texts kept by width and text, so a screen redrawn every tick
/// doesn't parse the same Markdown again.
#[derive(Default)]
pub struct Cache {
    lines: RefCell<HashMap<u16, HashMap<String, Vec<Line<'static>>>>>,
    kept: Cell<usize>,
    #[cfg(test)]
    parses: Cell<usize>,
}

impl Cache {
    /// Renderings kept before the cache starts over, so resizes and
    /// reloaded texts don't pile up.
    const MAX: usize = 1000;

    /// The text's lines at this width, from the cache when it has them.
    pub fn render(&self, markdown: &str, width: u16) -> Vec<Line<'static>> {
        let mut lines = self.lines.borrow_mut();
        if let Some(rendered) = lines.get(&width).and_then(|texts| texts.get(markdown)) {
            return rendered.clone();
        }
        if self.kept.get() >= Self::MAX {
            lines.clear();
            self.kept.set(0);
        }
        #[cfg(test)]
        self.parses.set(self.parses.get() + 1);
        let (rendered, complete) = render(markdown, width);
        if !complete {
            return rendered;
        }
        let texts = lines.entry(width).or_default();
        texts.insert(markdown.to_owned(), rendered.clone());
        self.kept.set(self.kept.get() + 1);
        rendered
    }
}

/// Inline content of the block being collected, wrapped once the block ends.
enum Inline {
    Text(String, Style),
    Break,
}

/// What every line of a block is prefixed with: quote bars and list indents.
enum Container {
    Quote,
    /// A `<details>`: its content indents once its summary has ended.
    Details {
        summarised: bool,
    },
    /// `marker` is shown on the item's first line, then `indent` spaces under it.
    Item {
        marker: Option<Span<'static>>,
        indent: usize,
    },
}

struct LinkStart {
    url: String,
    first_inline: usize,
    show_url: bool,
}

/// Rows of a table; the first row is the header.
#[derive(Default)]
struct Table {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    row: Vec<Vec<Span<'static>>>,
}

#[derive(Default)]
struct Renderer {
    width: usize,
    lines: Vec<Line<'static>>,
    last_blank: bool,
    pending_blank: bool,
    containers: Vec<Container>,
    lists: Vec<Option<u64>>,
    styles: Vec<Style>,
    html_styles: Vec<(String, Style)>,
    in_html_comment: bool,
    inline: Vec<Inline>,
    links: Vec<LinkStart>,
    code: Option<String>,
    /// The language a fenced code block names, such as `rust`.
    code_language: Option<String>,
    /// A code block showed plain while its language compiles.
    compiling: bool,
    table: Option<Table>,
}

impl Renderer {
    fn new(width: usize) -> Self {
        Self {
            width,
            ..Self::default()
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.code {
                Some(code) => code.push_str(&text),
                None => self.push_text(text.into_string(), self.style()),
            },
            Event::Code(text) => self.push_text(text.into_string(), self.style().patch(CODE)),
            Event::Html(html) | Event::InlineHtml(html) => self.html(&html),
            Event::SoftBreak => self.push_text(" ".into(), self.style()),
            Event::HardBreak => self.inline.push(Inline::Break),
            Event::Rule => self.rule(),
            Event::TaskListMarker(done) => self.task_marker(done),
            Event::FootnoteReference(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.open_block(),
            Tag::Heading { level, .. } => {
                self.open_block();
                self.styles.push(heading_style(level));
            }
            Tag::BlockQuote(kind) => {
                self.open_block();
                self.containers.push(Container::Quote);
                self.styles.push(QUOTE_TEXT);
                if let Some(kind) = kind {
                    let (label, color) = alert_label(kind);
                    self.push_text(label.into(), BOLD.fg(color));
                }
            }
            Tag::CodeBlock(kind) => {
                self.open_block();
                self.code_language = match kind {
                    CodeBlockKind::Fenced(info) => fence_language(&info),
                    CodeBlockKind::Indented => None,
                };
                self.code = Some(String::new());
            }
            Tag::HtmlBlock => self.flush(),
            Tag::List(start) => {
                if !self.lists.is_empty() {
                    self.flush();
                } else {
                    self.open_block();
                }
                self.lists.push(start);
            }
            Tag::Item => self.start_item(),
            Tag::Table(aligns) => {
                self.open_block();
                self.table = Some(Table {
                    aligns,
                    ..Table::default()
                });
            }
            Tag::Emphasis => self.styles.push(ITALIC),
            Tag::Strong => self.styles.push(BOLD),
            Tag::Strikethrough => self.styles.push(STRIKE),
            Tag::Link {
                link_type,
                dest_url,
                ..
            } => {
                self.styles.push(LINK);
                self.links.push(LinkStart {
                    url: dest_url.into_string(),
                    first_inline: self.inline.len(),
                    show_url: !matches!(link_type, LinkType::Autolink | LinkType::Email),
                });
            }
            Tag::Image { .. } => {
                self.styles.push(IMAGE);
                self.links.push(LinkStart {
                    url: String::new(),
                    first_inline: self.inline.len(),
                    show_url: false,
                });
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.close_block(),
            TagEnd::Heading(level) => {
                self.flush();
                if let Some(rule) = heading_rule(level) {
                    self.emit(vec![Span::styled(rule.0.repeat(self.available()), rule.1)]);
                }
                self.pending_blank = true;
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.close_block();
                self.end_container(|c| matches!(c, Container::Quote));
                self.styles.pop();
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();
                let language = self.code_language.take();
                self.code_block(&code, language.as_deref());
                self.pending_blank = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.pending_blank |= self.lists.is_empty();
            }
            TagEnd::Item => {
                self.flush();
                self.end_container(|c| matches!(c, Container::Item { .. }));
            }
            TagEnd::TableCell => {
                let cell = single_row(take(&mut self.inline));
                if let Some(table) = &mut self.table {
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(table);
                }
                self.pending_blank = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                self.end_link();
            }
            TagEnd::Image => {
                self.styles.pop();
                self.end_image();
            }
            _ => {}
        }
    }

    /// Ends the innermost container `is` picks, with any `<details>` left
    /// open inside it: a `<details>` can't outlive the quote or list item
    /// it opened in.
    fn end_container(&mut self, is: fn(&Container) -> bool) {
        if let Some(at) = self.containers.iter().rposition(is) {
            self.containers.truncate(at);
        }
    }

    /// Closes the nearest open `<details>`, as HTML's end tag does, even
    /// from inside a list item or quote opened after it; those stay until
    /// Markdown ends them, so their own ends still pair. With none open,
    /// the tag is stray and does nothing.
    fn close_details(&mut self) {
        let details = |c: &Container| matches!(c, Container::Details { .. });
        if let Some(at) = self.containers.iter().rposition(details) {
            self.containers.remove(at);
        }
    }

    /// The innermost `<details>` open in the current quote or list item.
    fn open_details(&mut self) -> Option<&mut bool> {
        match self.containers.last_mut() {
            Some(Container::Details { summarised }) => Some(summarised),
            _ => None,
        }
    }

    fn start_item(&mut self) {
        self.flush();
        let depth = self.lists.len().saturating_sub(1);
        let marker = match self.lists.last_mut() {
            Some(Some(number)) => {
                let marker = format!("{number}. ");
                *number += 1;
                marker
            }
            _ => format!("{} ", BULLETS[depth % BULLETS.len()]),
        };
        self.containers.push(Container::Item {
            indent: marker.width(),
            marker: Some(Span::styled(marker, DIM)),
        });
    }

    fn task_marker(&mut self, done: bool) {
        let checkbox = if done {
            Span::styled("☑ ", Style::new().fg(Color::Green))
        } else {
            Span::styled("☐ ", DIM)
        };
        if let Some(Container::Item { marker, indent }) = self.containers.last_mut() {
            *indent = checkbox.width();
            *marker = Some(checkbox);
        }
    }

    fn end_link(&mut self) {
        let Some(link) = self.links.pop() else { return };
        let text = inline_text(&self.inline[link.first_inline..]);
        if link.show_url
            && !link.url.is_empty()
            && !link.url.starts_with('#')
            && text.trim() != link.url
        {
            self.push_text(format!(" ({})", link.url), DIM);
        }
    }

    fn end_image(&mut self) {
        let Some(image) = self.links.pop() else {
            return;
        };
        let alt = inline_text(&self.inline[image.first_inline..]);
        if is_placeholder_alt(&alt) {
            self.inline.truncate(image.first_inline);
            self.push_text("[image]".into(), IMAGE);
        } else {
            self.inline
                .insert(image.first_inline, Inline::Text("[image: ".into(), IMAGE));
            self.push_text("]".into(), IMAGE);
        }
    }

    fn style(&self) -> Style {
        let markdown = self.styles.iter();
        let html = self.html_styles.iter().map(|(_, style)| style);
        markdown
            .chain(html)
            .fold(Style::new(), |acc, style| acc.patch(*style))
    }

    fn push_text(&mut self, text: String, style: Style) {
        if !text.is_empty() {
            self.inline.push(Inline::Text(text, style));
        }
    }

    /// HTML in a body: comments dropped, tags stripped to their text, a few kept as styling or breaks.
    fn html(&mut self, mut rest: &str) {
        while !rest.is_empty() {
            if self.in_html_comment {
                let Some(end) = rest.find("-->") else { return };
                rest = &rest[end + 3..];
                self.in_html_comment = false;
                continue;
            }
            let Some(open) = rest.find('<') else { break };
            self.html_text(&rest[..open]);
            rest = &rest[open..];
            if let Some(after) = rest.strip_prefix("<!--") {
                self.in_html_comment = true;
                rest = after;
                continue;
            }
            let Some(close) = rest.find('>') else { break };
            self.html_tag(&rest[1..close]);
            rest = &rest[close + 1..];
        }
        self.html_text(rest);
    }

    fn html_text(&mut self, text: &str) {
        if !self.in_html_comment {
            self.push_text(decode_entities(text), self.style());
        }
    }

    fn html_tag(&mut self, inner: &str) {
        let closing = inner.starts_with('/');
        let inner = inner.trim_start_matches('/');
        let name_end = inner
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(inner.len());
        let (name, attrs) = (inner[..name_end].to_ascii_lowercase(), &inner[name_end..]);
        match name.as_str() {
            "br" => self.inline.push(Inline::Break),
            "hr" => self.rule(),
            "img" => match attr(attrs, "alt").filter(|alt| !is_placeholder_alt(alt)) {
                Some(alt) => self.push_text(format!("[image: {}]", decode_entities(alt)), IMAGE),
                None => self.push_text("[image]".into(), IMAGE),
            },
            "summary" => {
                self.html_boundary();
                self.html_style(name, BOLD, closing);
                if !closing {
                    self.push_text(SUMMARY_MARK.into(), DIM);
                } else if self.table.is_none()
                    && let Some(summarised) = self.open_details()
                {
                    *summarised = true;
                }
            }
            // A table's cells are one row each, so a `<details>` there
            // shapes nothing.
            "details" if self.table.is_none() => {
                self.html_boundary();
                if !closing {
                    self.containers
                        .push(Container::Details { summarised: false });
                } else {
                    self.close_details();
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.html_boundary();
                self.html_style(name, BOLD, closing);
            }
            "p" | "div" | "blockquote" | "ul" | "ol" | "li" | "table" | "tr" | "pre" => {
                self.html_boundary();
            }
            "b" | "strong" => self.html_style(name, BOLD, closing),
            "i" | "em" => self.html_style(name, ITALIC, closing),
            "code" | "kbd" => self.html_style(name, CODE, closing),
            "s" | "del" | "strike" => self.html_style(name, STRIKE, closing),
            _ => {}
        }
    }

    fn html_style(&mut self, name: String, style: Style, closing: bool) {
        if !closing {
            self.html_styles.push((name, style));
        } else if let Some(at) = self.html_styles.iter().rposition(|(open, _)| *open == name) {
            self.html_styles.remove(at);
        }
    }

    fn html_boundary(&mut self) {
        if self.table.is_none() {
            self.close_block();
        }
    }

    fn rule(&mut self) {
        self.open_block();
        self.emit(vec![Span::styled("─".repeat(self.available()), DIM)]);
        self.pending_blank = true;
    }

    /// Code as written, beside a rule, coloured by its language when
    /// HemLock knows it; a line too long for the width wraps.
    fn code_block(&mut self, code: &str, language: Option<&str>) {
        let lines: Vec<String> = code
            .split_terminator('\n')
            .map(|line| line.replace('\t', "    "))
            .collect();
        let colours = match language.map(|language| code_colours(language, &lines)) {
            Some(Snippet::Coloured(colours)) => Some(colours),
            Some(Snippet::Partial(colours)) => {
                self.compiling = true;
                Some(colours)
            }
            Some(Snippet::Compiling) => {
                self.compiling = true;
                None
            }
            Some(Snippet::Plain) | None => None,
        };
        let width = self.available().saturating_sub(CODE_RULE.width()).max(1);
        for (no, line) in lines.iter().enumerate() {
            let runs = colours
                .as_ref()
                .and_then(|lines| lines.get(no))
                .map_or(&[][..], Vec::as_slice);
            for row in code_rows(line, width) {
                if row.is_empty() {
                    self.emit(vec![Span::styled(CODE_RULE.trim_end(), DIM)]);
                    continue;
                }
                let start = row.as_ptr() as usize - line.as_ptr() as usize;
                let mut spans = vec![Span::styled(CODE_RULE, DIM)];
                spans.extend(coloured(row, start, runs));
                self.emit(spans);
            }
        }
    }

    fn table(&mut self, table: Table) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        let widths: Vec<usize> = (0..columns)
            .map(|c| {
                table
                    .rows
                    .iter()
                    .filter_map(|row| row.get(c))
                    .map(|cell| spans_width(cell))
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        let total = widths.iter().sum::<usize>() + TABLE_GAP.len() * columns.saturating_sub(1);
        let fits = total <= self.available();
        for (index, row) in table.rows.into_iter().enumerate() {
            let header = index == 0;
            let cells = row.into_iter().map(|cell| match header {
                true => cell
                    .into_iter()
                    .map(|span| span.patch_style(BOLD))
                    .collect(),
                false => cell,
            });
            if fits {
                let line = aligned_row(cells.collect(), &widths, &table.aligns);
                self.emit(line);
                if header {
                    self.emit(vec![Span::styled("─".repeat(total), DIM)]);
                }
            } else {
                if !header {
                    self.containers.push(Container::Item {
                        marker: Some(Span::styled("• ", DIM)),
                        indent: 2,
                    });
                }
                for (column, cell) in cells.enumerate() {
                    if column > 0 {
                        self.push_text(" · ".into(), DIM);
                    }
                    let spans = cell
                        .into_iter()
                        .map(|s| Inline::Text(s.content.into_owned(), s.style));
                    self.inline.extend(spans);
                }
                self.flush();
                if !header {
                    self.containers.pop();
                }
            }
        }
    }

    fn available(&self) -> usize {
        let prefix: usize = self
            .containers
            .iter()
            .map(|container| match container {
                Container::Quote => 2,
                Container::Details { summarised } => details_indent(*summarised),
                Container::Item { indent, .. } => *indent,
            })
            .sum();
        self.width.saturating_sub(prefix).max(1)
    }

    fn prefix(&mut self, first_line: bool) -> Vec<Span<'static>> {
        self.containers
            .iter_mut()
            .map(|container| match container {
                Container::Quote => Span::styled("▎ ", DIM),
                Container::Details { summarised } => {
                    Span::raw(" ".repeat(details_indent(*summarised)))
                }
                Container::Item { marker, indent } => match marker.take_if(|_| first_line) {
                    Some(marker) => marker,
                    None => Span::raw(" ".repeat(*indent)),
                },
            })
            .collect()
    }

    fn emit(&mut self, content: Vec<Span<'static>>) {
        let mut spans = self.prefix(true);
        spans.extend(content);
        self.lines.push(Line::from(spans));
        self.last_blank = false;
    }

    fn blank(&mut self) {
        if self.lines.is_empty() || self.last_blank {
            return;
        }
        let mut spans = self.prefix(false);
        while spans
            .last()
            .is_some_and(|span| span.content.trim().is_empty())
        {
            spans.pop();
        }
        if let Some(last) = spans.last_mut() {
            *last = Span::styled(last.content.trim_end().to_owned(), last.style);
        }
        self.lines.push(Line::from(spans));
        self.last_blank = true;
    }

    fn open_block(&mut self) {
        self.flush();
        if take(&mut self.pending_blank) {
            self.blank();
        }
    }

    fn close_block(&mut self) {
        self.flush();
        self.pending_blank = true;
    }

    /// Wraps the collected inline content into lines under the current prefix.
    fn flush(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let mut wrapper = Wrapper::new(self.available());
        for item in take(&mut self.inline) {
            match item {
                Inline::Text(text, style) => wrapper.words(&text, style),
                Inline::Break => wrapper.hard_break(),
            }
        }
        let mut rows = wrapper.finish();
        while rows.last().is_some_and(Vec::is_empty) {
            rows.pop();
        }
        if rows.is_empty() {
            return;
        }
        if take(&mut self.pending_blank) {
            self.blank();
        }
        for row in rows {
            self.emit(row);
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.flush();
        while self
            .lines
            .last()
            .is_some_and(|line| line.spans.iter().all(|s| s.content.trim().is_empty()))
        {
            self.lines.pop();
        }
        self.lines
    }
}

/// Greedy word wrap into rows of at most `width` columns; a word wider than that is split.
#[derive(Default)]
struct Wrapper {
    width: usize,
    rows: Vec<Vec<Span<'static>>>,
    row: Vec<Span<'static>>,
    row_width: usize,
    word: Vec<Span<'static>>,
    space: Option<Style>,
}

impl Wrapper {
    fn new(width: usize) -> Self {
        Self {
            width,
            ..Self::default()
        }
    }

    fn words(&mut self, text: &str, style: Style) {
        for ch in text.chars() {
            if ch.is_whitespace() {
                self.end_word();
                if self.row_width > 0 {
                    self.space.get_or_insert(style);
                }
            } else {
                push_char(&mut self.word, ch, style);
            }
        }
    }

    fn hard_break(&mut self) {
        self.end_word();
        if !self.row.is_empty() || !self.rows.is_empty() {
            self.break_row();
        }
    }

    fn end_word(&mut self) {
        let word = take(&mut self.word);
        if word.is_empty() {
            return;
        }
        let width = spans_width(&word);
        let space = self.space.take().filter(|_| self.row_width > 0);
        if self.row_width > 0 && self.row_width + usize::from(space.is_some()) + width > self.width
        {
            self.break_row();
        } else if let Some(style) = space {
            push_char(&mut self.row, ' ', style);
            self.row_width += 1;
        }
        if width > self.width {
            for span in word {
                self.split_chars(&span.content, span.style);
            }
        } else {
            self.row.extend(word);
            self.row_width += width;
        }
    }

    fn split_chars(&mut self, text: &str, style: Style) {
        for ch in text.chars() {
            let width = ch.width().unwrap_or(0);
            if self.row_width > 0 && self.row_width + width > self.width {
                self.break_row();
            }
            push_char(&mut self.row, ch, style);
            self.row_width += width;
        }
    }

    fn break_row(&mut self) {
        self.rows.push(take(&mut self.row));
        self.row_width = 0;
        self.space = None;
    }

    fn finish(mut self) -> Vec<Vec<Span<'static>>> {
        self.end_word();
        if !self.row.is_empty() {
            self.break_row();
        }
        self.rows
    }
}

fn inline_text(inline: &[Inline]) -> String {
    inline
        .iter()
        .filter_map(|item| match item {
            Inline::Text(text, _) => Some(text.as_str()),
            Inline::Break => None,
        })
        .collect()
}

/// Empty alt text, or the `image` GitHub fills in for pasted screenshots.
fn is_placeholder_alt(alt: &str) -> bool {
    let alt = alt.trim();
    alt.is_empty() || alt.eq_ignore_ascii_case("image")
}

/// A code line cut into rows of at most `width` columns, at the last space that fits if there is one.
fn code_rows(mut line: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    while line.width() > width {
        let (mut fit, mut used, mut space) = (0, 0, None);
        for (at, ch) in line.char_indices() {
            used += ch.width().unwrap_or(0);
            if used > width {
                break;
            }
            fit = at + ch.len_utf8();
            if ch == ' ' && !line[..at].trim().is_empty() {
                space = Some(at);
            }
        }
        let first_char = line.chars().next().map_or(1, char::len_utf8);
        let (row, rest) = match space {
            Some(at) => (&line[..at], &line[at + 1..]),
            None => line.split_at(fit.max(first_char)),
        };
        rows.push(row);
        line = rest;
    }
    rows.push(line);
    rows
}

fn push_char(spans: &mut Vec<Span<'static>>, ch: char, style: Style) {
    match spans.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push(ch),
        _ => spans.push(Span::styled(ch.to_string(), style)),
    }
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

/// A table cell's content on one row, breaks read as spaces.
fn single_row(inline: Vec<Inline>) -> Vec<Span<'static>> {
    let mut wrapper = Wrapper::new(usize::MAX);
    for item in inline {
        match item {
            Inline::Text(text, style) => wrapper.words(&text, style),
            Inline::Break => wrapper.words(" ", Style::new()),
        }
    }
    wrapper.finish().into_iter().next().unwrap_or_default()
}

fn aligned_row(
    cells: Vec<Vec<Span<'static>>>,
    widths: &[usize],
    aligns: &[Alignment],
) -> Vec<Span<'static>> {
    let mut line = Vec::new();
    let columns = widths.len();
    let mut cells = cells.into_iter();
    for (column, &width) in widths.iter().enumerate() {
        let cell = cells.next().unwrap_or_default();
        let slack = width - spans_width(&cell);
        let (left, right) = match aligns.get(column) {
            Some(Alignment::Right) => (slack, 0),
            Some(Alignment::Center) => (slack / 2, slack - slack / 2),
            _ => (0, slack),
        };
        let last = column + 1 == columns;
        line.push(Span::raw(" ".repeat(left)));
        line.extend(cell);
        if !last {
            line.push(Span::raw(" ".repeat(right) + TABLE_GAP));
        }
    }
    line.retain(|span| !span.content.is_empty());
    line
}

fn details_indent(summarised: bool) -> usize {
    if summarised { DETAILS_INDENT } else { 0 }
}

/// H1 to H3 in the accent colour, H4 and below bold; H1 and H2 also take
/// a rule under them, heavy for H1, as GitHub draws them.
fn heading_style(level: HeadingLevel) -> Style {
    match level {
        HeadingLevel::H1 | HeadingLevel::H2 | HeadingLevel::H3 => BOLD.fg(Color::Cyan),
        _ => BOLD,
    }
}

fn heading_rule(level: HeadingLevel) -> Option<(&'static str, Style)> {
    match level {
        HeadingLevel::H1 => Some(("━", Style::new().fg(Color::Cyan))),
        HeadingLevel::H2 => Some(("─", DIM)),
        _ => None,
    }
}

/// The language a fence's info string names: its first word, as in
/// `rust,ignore` or `js title="a.js"`, with a few common aliases.
fn fence_language(info: &str) -> Option<String> {
    let word = info
        .trim()
        .trim_start_matches(['{', '.'])
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}'))
        .next()?
        .to_ascii_lowercase();
    let name = match word.as_str() {
        "" => return None,
        "shell" | "shellscript" => "bash",
        "golang" => "go",
        "py" | "python3" => "python",
        "patch" => "diff",
        _ => &word,
    };
    Some(name.to_owned())
}

/// A colour for each run of each line, in bytes from the line's start: a
/// diff's added and removed lines, or tree-sitter tokens.
fn code_colours(language: &str, lines: &[String]) -> Snippet<Vec<Vec<(usize, usize, Style)>>> {
    if language == "diff" {
        let colour = |line: &str| match line.as_bytes().first() {
            Some(b'+') => Some(Color::Green),
            Some(b'-') => Some(Color::Red),
            Some(b'@') => Some(Color::Cyan),
            _ => None,
        };
        let runs = lines.iter().map(|line| {
            colour(line).map_or_else(Vec::new, |c| vec![(0, line.len(), Style::new().fg(c))])
        });
        return Snippet::Coloured(runs.collect());
    }
    match syntax::snippet(language, lines) {
        syntax::Snippet::Coloured(tokens) => Snippet::Coloured(runs(tokens)),
        syntax::Snippet::Partial(tokens) => Snippet::Partial(runs(tokens)),
        syntax::Snippet::Plain => Snippet::Plain,
        syntax::Snippet::Compiling => Snippet::Compiling,
    }
}

fn runs(tokens: Vec<Vec<syntax::Span>>) -> Vec<Vec<(usize, usize, Style)>> {
    let line = |line: Vec<syntax::Span>| {
        line.into_iter()
            .map(|s| (s.start, s.end, Style::new().fg(s.token.colour())))
            .collect()
    };
    tokens.into_iter().map(line).collect()
}

/// `row`, which starts `start` bytes into its line, split into spans by the line's coloured runs.
fn coloured(row: &str, start: usize, runs: &[(usize, usize, Style)]) -> Vec<Span<'static>> {
    let end = start + row.len();
    let mut spans = Vec::new();
    let mut at = start;
    for &(from, to, style) in runs {
        let (from, to) = (from.max(at), to.min(end));
        if from >= to {
            continue;
        }
        if from > at {
            spans.push(Span::raw(row[at - start..from - start].to_owned()));
        }
        spans.push(Span::styled(
            row[from - start..to - start].to_owned(),
            style,
        ));
        at = to;
    }
    if at < end {
        spans.push(Span::raw(row[at - start..].to_owned()));
    }
    spans
}

fn alert_label(kind: BlockQuoteKind) -> (&'static str, Color) {
    match kind {
        BlockQuoteKind::Note => ("Note", Color::Blue),
        BlockQuoteKind::Tip => ("Tip", Color::Green),
        BlockQuoteKind::Important => ("Important", Color::Magenta),
        BlockQuoteKind::Warning => ("Warning", Color::Yellow),
        BlockQuoteKind::Caution => ("Caution", Color::Red),
    }
}

/// The value of `key="..."` or `key='...'` in a tag's attribute text.
fn attr<'a>(attrs: &'a str, key: &str) -> Option<&'a str> {
    ['"', '\''].into_iter().find_map(|quote| {
        let start = attrs.find(&format!("{key}={quote}"))? + key.len() + 2;
        let len = attrs[start..].find(quote)?;
        Some(&attrs[start..start + len])
    })
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let ch = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                code => {
                    let number = code.strip_prefix('#')?;
                    let value = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(value)?
                }
            };
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The final lines, once any code block's colours have compiled.
    fn render(markdown: &str, width: u16) -> Vec<Line<'static>> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let (lines, complete) = super::render(markdown, width);
            if complete || std::time::Instant::now() > deadline {
                return lines;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_cache_parses_a_text_once_per_width() {
        let cache = Cache::default();
        let body = "A **bold** claim, and a list:\n\n- one\n- two";
        let first = cache.render(body, 40);
        assert_eq!(first, render(body, 40));
        assert_eq!(cache.render(body, 40), first);
        assert_eq!(cache.parses.get(), 1, "the same text and width again");
        cache.render("another", 40);
        assert_eq!(cache.parses.get(), 2);
        let narrow = cache.render(body, 12);
        assert_eq!(narrow, render(body, 12));
        assert_ne!(narrow, first);
        assert_eq!(cache.parses.get(), 3, "a new width renders again");
        assert_eq!(cache.render(body, 40), first);
        assert_eq!(cache.parses.get(), 3);
    }

    fn text(markdown: &str, width: u16) -> Vec<String> {
        render(markdown, width)
            .iter()
            .map(|line| line.to_string())
            .collect()
    }

    fn span<'a>(lines: &'a [Line<'static>], content: &str) -> &'a Span<'static> {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|span| span.content.contains(content))
            .unwrap_or_else(|| panic!("no span containing {content:?}"))
    }

    fn has(style: Style, modifier: Modifier) -> bool {
        style.add_modifier.contains(modifier)
    }

    #[test]
    fn empty_and_whitespace_input_render_nothing() {
        assert!(render("", 40).is_empty());
        assert!(render("  \n\n\t \n", 40).is_empty());
        assert!(render("<!-- only a comment -->\n\n", 40).is_empty());
    }

    #[test]
    fn paragraphs_reflow_with_one_blank_line_between() {
        let md = "The quick brown fox\njumps over the lazy dog.\n\n\n\nSecond paragraph.\n";
        assert_eq!(
            text(md, 20),
            [
                "The quick brown fox",
                "jumps over the lazy",
                "dog.",
                "",
                "Second paragraph."
            ]
        );
    }

    #[test]
    fn hard_breaks_start_a_new_line() {
        assert_eq!(text("one  \ntwo\\\nthree", 40), ["one", "two", "three"]);
    }

    #[test]
    fn headings_rank_by_rule_and_colour_with_blank_lines_around() {
        let md = "intro\n# Title\n## Section\n### Detail\n#### Minor\nbody";
        let lines = render(md, 12);
        assert_eq!(
            text(md, 12),
            [
                "intro",
                "",
                "Title",
                "━━━━━━━━━━━━",
                "",
                "Section",
                "────────────",
                "",
                "Detail",
                "",
                "Minor",
                "",
                "body"
            ]
        );
        let style = |content| span(&lines, content).style;
        for heading in ["Title", "Section", "Detail", "Minor"] {
            assert!(has(style(heading), Modifier::BOLD), "{heading}");
        }
        assert_eq!(
            style("━").fg,
            style("Title").fg,
            "H1's rule is in its colour"
        );
        assert_ne!(style("─").fg, style("Section").fg, "H2's rule is quieter");
        assert_ne!(
            style("Detail").fg,
            style("Minor").fg,
            "H3 is in colour, H4 isn't"
        );
        assert_ne!(style("Detail").fg, style("body").fg);
        assert!(!has(style("body"), Modifier::BOLD));
    }

    #[test]
    fn inline_styles() {
        let lines = render("*soft* **loud** ~~gone~~ `code` plain", 80);
        assert_eq!(lines[0].to_string(), "soft loud gone code plain");
        assert!(has(span(&lines, "soft").style, Modifier::ITALIC));
        assert!(has(span(&lines, "loud").style, Modifier::BOLD));
        assert!(has(span(&lines, "gone").style, Modifier::CROSSED_OUT));
        assert_ne!(
            span(&lines, "code").style.fg,
            span(&lines, "plain").style.fg
        );
    }

    #[test]
    fn links_show_their_url_unless_the_text_is_the_url() {
        assert_eq!(
            text("see [the docs](https://x.dev/d)", 80),
            ["see the docs (https://x.dev/d)"]
        );
        assert_eq!(text("<https://x.dev>", 80), ["https://x.dev"]);
        assert_eq!(
            text("[https://x.dev](https://x.dev)", 80),
            ["https://x.dev"]
        );
        let lines = render("[the docs](https://x.dev/d)", 80);
        assert_ne!(span(&lines, "docs").style, span(&lines, "https").style);
    }

    #[test]
    fn images_show_their_alt_text() {
        assert_eq!(
            text("![a cat](cat.png) ![](x.png) ![Image](y.png)", 80),
            ["[image: a cat] [image] [image]"]
        );
        assert_eq!(
            text(
                r#"<img width="300" alt="Screenshot" src="s.png"> <img alt="image" src="t.png" />"#,
                80
            ),
            ["[image: Screenshot] [image]"]
        );
    }

    #[test]
    fn lists_nest_and_align_wrapped_lines_under_the_item_text() {
        let md = "- first item wraps here\n  - nested\n- second\n\n1. one\n2. two\n";
        assert_eq!(
            text(md, 16),
            [
                "• first item",
                "  wraps here",
                "  ◦ nested",
                "• second",
                "",
                "1. one",
                "2. two"
            ]
        );
    }

    #[test]
    fn ordered_lists_keep_their_start_and_widen_the_indent() {
        let md = "9. nine\n10. ten wraps\n";
        assert_eq!(text(md, 10), ["9. nine", "10. ten", "    wraps"]);
    }

    #[test]
    fn task_lists_show_checkboxes() {
        assert_eq!(text("- [ ] todo\n- [x] done", 40), ["☐ todo", "☑ done"]);
    }

    #[test]
    fn block_quotes_have_a_bar_and_alerts_a_label() {
        assert_eq!(
            text("> quoted words here\n>\n> more", 12),
            ["▎ quoted", "▎ words here", "▎", "▎ more"]
        );
        assert_eq!(
            text("> [!WARNING]\n> careful", 40),
            ["▎ Warning", "▎ careful"]
        );
    }

    #[test]
    fn code_blocks_keep_lines_beside_a_rule_and_wrap_what_does_not_fit() {
        let md = "```rust\nfn main() {\n\n    let x = 1;\n}\n```\nafter";
        assert_eq!(
            text(md, 40),
            ["┃ fn main() {", "┃", "┃     let x = 1;", "┃ }", "", "after"]
        );
        assert_eq!(text("    abcdefghij", 8), ["┃ abcdef", "┃ ghij"]);
        assert_eq!(
            text("```\nwarning: needs the scope\n```", 13),
            ["┃ warning:", "┃ needs the", "┃ scope"]
        );
    }

    #[test]
    fn fenced_code_takes_its_languages_colours() {
        let lines = render("```rs,ignore\nfn main() { let s = \"hi\"; }\n```", 40);
        assert_eq!(span(&lines, "fn").style.fg, Some(Color::Magenta));
        assert_eq!(span(&lines, "\"hi\"").style.fg, Some(Color::Green));
        assert_eq!(span(&lines, "┃").style, DIM);
        let wrapped = render("```python\nx = 'a long string that wraps'\n```", 16);
        assert_eq!(
            wrapped.iter().map(Line::to_string).collect::<Vec<_>>(),
            ["┃ x = 'a long", "┃ string that", "┃ wraps'"]
        );
        assert_eq!(span(&wrapped, "wraps'").style.fg, Some(Color::Green));
        assert_eq!(span(&wrapped, "string").style.fg, Some(Color::Green));
        let diff = render("```diff\n@@ -1 +1 @@\n-old\n+new\n same\n```", 40);
        assert_eq!(span(&diff, "-old").style.fg, Some(Color::Red));
        assert_eq!(span(&diff, "+new").style.fg, Some(Color::Green));
        assert_eq!(span(&diff, "same").style.fg, None);
        for plain in ["```text\nfn main() {}\n```", "```\nfn main() {}\n```"] {
            assert_eq!(span(&render(plain, 40), "fn main").style, Style::new());
        }
    }

    #[test]
    fn long_words_are_split_to_the_width() {
        assert_eq!(
            text("go https://example.com/a/b", 10),
            ["go", "https://ex", "ample.com/", "a/b"]
        );
    }

    #[test]
    fn rules_span_the_width() {
        assert_eq!(text("a\n\n---\n\nb", 5), ["a", "", "─────", "", "b"]);
    }

    #[test]
    fn tables_align_columns_or_fall_back_to_dotted_rows() {
        let md = "| Name | Count |\n|------|------:|\n| apple | 3 |\n| fig | 12 |\n";
        assert_eq!(
            text(md, 40),
            [
                "Name   Count",
                "────────────",
                "apple      3",
                "fig       12"
            ]
        );
        assert!(has(span(&render(md, 40), "Name").style, Modifier::BOLD));
        assert_eq!(
            text(md, 11),
            ["Name ·", "Count", "• apple · 3", "• fig · 12"]
        );
    }

    #[test]
    fn html_comments_are_dropped_and_tags_stripped_to_their_text() {
        let md = "<!--\nTemplate help\n-->\n\nText <!-- inline --> stays<br>below &amp; <sub>small</sub>\n\n<p>Para &lt;3</p>";
        assert_eq!(text(md, 40), ["Text stays", "below & small", "", "Para <3"]);
    }

    #[test]
    fn details_show_the_summary_open_with_the_content_indented_under_it() {
        let md =
            "<details>\n<summary>More &amp; more</summary>\n\nHidden text.\n\n</details>\n\nAfter.";
        let lines = render(md, 40);
        assert_eq!(
            text(md, 40),
            ["▾ More & more", "", "  Hidden text.", "", "After."]
        );
        assert!(has(span(&lines, "More").style, Modifier::BOLD));
        assert!(!has(span(&lines, "Hidden").style, Modifier::BOLD));
        assert_eq!(
            text(
                "<details><summary>Logs</summary>\n\n```\nok\n```\n</details>",
                40
            ),
            ["▾ Logs", "", "  ┃ ok"]
        );
    }

    #[test]
    fn details_end_with_the_quote_or_list_item_they_open_in() {
        let quoted = "> <details><summary>S</summary>\n>\n> quoted\n\nafter\n\nmore";
        assert_eq!(
            text(quoted, 40),
            ["▎ ▾ S", "▎", "▎   quoted", "", "after", "", "more"]
        );
        let item = "- <details><summary>S</summary>\n\n  body\n- next\n\nafter";
        assert_eq!(
            text(item, 40),
            ["• ▾ S", "", "    body", "", "• next", "", "after"]
        );
        let closed_outside =
            "- <details><summary>S</summary>\n\n  body\n\n</details>\n\nafter\n\n- next";
        assert_eq!(
            text(closed_outside, 40),
            ["• ▾ S", "", "    body", "", "after", "", "• next"]
        );
    }

    #[test]
    fn a_details_end_inside_a_list_item_or_quote_closes_it_there() {
        let listed = "<details><summary>S</summary>\n\n- a\n- b\n  </details>\n\nafter";
        assert_eq!(text(listed, 40), ["▾ S", "", "  • a", "  • b", "", "after"]);
        let quoted = "<details><summary>S</summary>\n\nbody\n\n> </details>\n\nafter";
        assert_eq!(text(quoted, 40), ["▾ S", "", "  body", "", "after"]);
        let nested = "<details><summary>A</summary>\n\n<details><summary>B</summary>\n\n- b\n  </details>\n\nin A\n\n</details>\n\nafter";
        assert_eq!(
            text(nested, 40),
            ["▾ A", "", "  ▾ B", "", "    • b", "", "  in A", "", "after"]
        );
    }

    #[test]
    fn stray_or_misplaced_details_tags_leave_the_rest_alone() {
        let table = "| a | b |\n|---|---|\n| <details><summary>x</summary> | y |\n\nafter";
        assert_eq!(text(table, 40), ["a    b", "──────", "▾ x  y", "", "after"]);
        assert_eq!(
            text("text</summary>\n\nmore\n\n</details>\n\nafter", 40),
            ["text", "", "more", "", "after"]
        );
        let unsummarised = "<details><summary>Outer</summary>\n\n<details>\n\ninner\n\n</details>\n\nouter rest\n\n</details>\n\nafter";
        assert_eq!(
            text(unsummarised, 40),
            ["▾ Outer", "", "  inner", "", "  outer rest", "", "after"]
        );
    }

    #[test]
    fn nested_release_notes_indent_each_level() {
        let md = "<details>\n<summary>Release Notes</summary>\n\n<details>\n<summary>owner/repo (pkg)</summary>\n\n### v1\n\n- fix\n\n</details>\n\n</details>\n\nafter";
        assert_eq!(
            text(md, 40),
            [
                "▾ Release Notes",
                "",
                "  ▾ owner/repo (pkg)",
                "",
                "    v1",
                "",
                "    • fix",
                "",
                "after"
            ]
        );
    }

    #[test]
    fn a_pr_template_shows_only_what_the_author_wrote() {
        let md = "<!--\nThank you for contributing!\n\nKeep it short.\n-->\n\n<!-- List related issues. -->\n\nRelated to #1.\n\n### Description\n\n<!--\nWhat's the problem?\n-->\n\nIt revokes the token.\n\n### How did you test this change?\n\n<!--\nReport only what you ran.\n-->\n\nI ran it.\n";
        assert_eq!(
            text(md, 40),
            [
                "Related to #1.",
                "",
                "Description",
                "",
                "It revokes the token.",
                "",
                "How did you test this change?",
                "",
                "I ran it."
            ]
        );
    }

    #[test]
    fn issue_template_headings_and_comments() {
        let md = "### Describe the bug\n\n<!-- A clear description -->\nIt crashes.\n\n### Steps\n\n1. Run it\n";
        assert_eq!(
            text(md, 40),
            [
                "Describe the bug",
                "",
                "It crashes.",
                "",
                "Steps",
                "",
                "1. Run it"
            ]
        );
    }

    const DEPENDABOT: &str = "Bumps charm.land/glamour/v2 from 2.0.2 to 2.1.0.

[![Dependabot compatibility score](https://badges.example/score?d=glamour)](https://docs.example/about)

Dependabot will resolve any conflicts with this PR. You can also comment `@dependabot rebase`.

[//]: # (dependabot-automerge-start)
[//]: # (dependabot-automerge-end)

---

<details>
<summary>Dependabot commands and options</summary>
<br />

You can trigger Dependabot actions by commenting on this PR:
- `@dependabot rebase` will rebase this PR
- `@dependabot ignore this dependency` will close this PR and stop Dependabot


</details>";

    #[test]
    fn dependabot_body() {
        assert_eq!(
            text(DEPENDABOT, 50),
            [
                "Bumps charm.land/glamour/v2 from 2.0.2 to 2.1.0.",
                "",
                "[image: Dependabot compatibility score]",
                "(https://docs.example/about)",
                "",
                "Dependabot will resolve any conflicts with this",
                "PR. You can also comment @dependabot rebase.",
                "",
                "──────────────────────────────────────────────────",
                "",
                "▾ Dependabot commands and options",
                "",
                "  You can trigger Dependabot actions by commenting",
                "  on this PR:",
                "",
                "  • @dependabot rebase will rebase this PR",
                "  • @dependabot ignore this dependency will close",
                "    this PR and stop Dependabot",
            ]
        );
    }

    #[test]
    fn no_line_is_wider_than_the_width() {
        let md = format!(
            "{DEPENDABOT}\n\n> - [ ] quoted task with words\n\n| a | b |\n|---|---|\n| one | two |\n\n```\n{}\n```",
            "x".repeat(300)
        );
        for width in [12, 20, 33, 70, 200] {
            for line in render(&md, width) {
                assert!(line.width() <= usize::from(width), "{width}: {line}");
            }
        }
        for width in 0..12 {
            render(&md, width);
        }
    }
}

//! The List screen: a repo's PRs and issues or your queue, open or closed,
//! grouped by what needs you, with type-to-filter.

use super::detail::{Detail, Seed};
use super::section::{Section, group};
use super::send::PrFacts;
use crate::config::{Order, PullsConfig, View};
use crate::forge::{
    Ci, ForgeError, IssueRow, IssueState, ItemRef, ItemState, Kind, Listing, PrRow, PrState,
    RepoId, Review, Rows, Scope,
};
use crate::view::app::{Done, Effect, Job, Paint, Screen, ToAgent};
use crate::view::design::{self, CiMark, Design, Dot, Neutral};
use crate::view::line::spread;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{List as ListWidget, ListItem, ListState, Paragraph, Wrap};
use std::cell::Cell;
use std::collections::HashMap;
use unicode_width::UnicodeWidthStr;

/// One scope, state and kind's rows, and how fresh they are.
#[derive(Debug, Default)]
struct Slot {
    listing: Option<Listing>,
    loading: bool,
    error: Option<ForgeError>,
    /// Fetched since this screen opened, not only read from the cache.
    fresh: bool,
}

pub struct List {
    repo: Option<RepoId>,
    view: View,
    tab: Kind,
    state: ItemState,
    order: Order,
    filter: String,
    /// Follows the item, not the position, across refreshes and filters.
    selected: Option<ItemRef>,
    slots: HashMap<(Scope, ItemState, Kind), Slot>,
    /// Rows a page holds and the first line shown, as last drawn.
    page: Cell<usize>,
    offset: Cell<usize>,
    /// The row the cursor came to rest on, read ahead after `REST`.
    rest: Option<ItemRef>,
    /// The keys overlay is open.
    help: bool,
}

/// How long the cursor stays on a row before its page is read ahead: long
/// enough that moving through rows reads none of them.
const REST: std::time::Duration = std::time::Duration::from_millis(150);

/// A line of the list: a section header, or a PR or issue.
enum Entry<'a> {
    Header(Section, usize),
    Pr(&'a PrRow),
    Issue(&'a IssueRow),
}

impl Entry<'_> {
    fn item(&self) -> Option<&ItemRef> {
        match self {
            Entry::Header(..) => None,
            Entry::Pr(pr) => Some(&pr.item),
            Entry::Issue(issue) => Some(&issue.item),
        }
    }

    fn url(&self) -> Option<&str> {
        match self {
            Entry::Header(..) => None,
            Entry::Pr(pr) => Some(&pr.url),
            Entry::Issue(issue) => Some(&issue.url),
        }
    }
}

impl List {
    /// The repo view when `repo` is set and the config doesn't ask for the
    /// queue; the queue otherwise. Starts the first fetch.
    pub fn new(repo: Option<RepoId>, config: &PullsConfig) -> (List, Vec<Effect>) {
        let view = match repo {
            Some(_) => config.default_view,
            None => View::Queue,
        };
        let mut list = List {
            repo,
            view,
            tab: Kind::Prs,
            state: ItemState::Open,
            order: config.order,
            filter: String::new(),
            selected: None,
            slots: HashMap::new(),
            page: Cell::new(10),
            offset: Cell::new(0),
            rest: None,
            help: false,
        };
        let fetch = list.fetch();
        (list, fetch)
    }

    fn scope(&self) -> Scope {
        match (&self.view, &self.repo) {
            (View::Repo, Some(repo)) => Scope::Repo(repo.clone()),
            _ => Scope::Queue,
        }
    }

    fn slot(&self) -> Option<&Slot> {
        self.slot_of(self.tab)
    }

    fn slot_of(&self, kind: Kind) -> Option<&Slot> {
        self.slots.get(&(self.scope(), self.state, kind))
    }

    /// Fetches the PRs and the issues of the current scope and state, the
    /// shown tab's first. They're separate calls, so each paints as soon
    /// as its own arrives.
    fn fetch(&mut self) -> Vec<Effect> {
        self.fetch_kinds(|_| true)
    }

    fn fetch_kinds(&mut self, wanted: impl Fn(Option<&Slot>) -> bool) -> Vec<Effect> {
        let (scope, state) = (self.scope(), self.state);
        let order = match self.tab {
            Kind::Prs => [Kind::Prs, Kind::Issues],
            Kind::Issues => [Kind::Issues, Kind::Prs],
        };
        let mut effects = Vec::new();
        for kind in order {
            if !wanted(self.slot_of(kind)) {
                continue;
            }
            self.slots
                .entry((scope.clone(), state, kind))
                .or_default()
                .loading = true;
            effects.push(Effect::Fetch(Job::List {
                scope: scope.clone(),
                state,
                kind,
            }));
        }
        effects
    }

    /// Fetches what of the current scope and state isn't done or under way.
    fn ensure(&mut self) -> Vec<Effect> {
        self.fetch_kinds(|slot| !slot.is_some_and(|s| s.fresh || s.loading))
    }

    fn entries(&self) -> Vec<Entry<'_>> {
        let Some(listing) = self.slot().and_then(|s| s.listing.as_ref()) else {
            return vec![];
        };
        let words: Vec<String> = self
            .filter
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let matches = |hay: String| {
            let hay = hay.to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        };
        match &listing.rows {
            Rows::Prs(prs) => {
                let rows: Vec<&PrRow> = prs
                    .iter()
                    .filter(|p| {
                        matches(format!(
                            "{} #{} {} {} {}",
                            p.title, p.item.number, p.author, p.item.repo, p.head
                        ))
                    })
                    .collect();
                // Closed PRs need nothing from anyone, so they aren't grouped.
                let order = match self.state {
                    ItemState::Open => self.order,
                    ItemState::Closed => Order::Updated,
                };
                let mut entries = Vec::new();
                for (section, rows) in group(&rows, order) {
                    if let Some(section) = section {
                        entries.push(Entry::Header(section, rows.len()));
                    }
                    entries.extend(rows.into_iter().map(Entry::Pr));
                }
                entries
            }
            Rows::Issues(issues) => issues
                .iter()
                .filter(|i| {
                    matches(format!(
                        "{} #{} {} {} {}",
                        i.title,
                        i.item.number,
                        i.author,
                        i.item.repo,
                        i.labels.join(" ")
                    ))
                })
                .map(Entry::Issue)
                .collect(),
        }
    }

    /// The selected entry's index in `entries`: the remembered item if it's
    /// shown, else the first row.
    fn selected_index(&self, entries: &[Entry]) -> Option<usize> {
        let remembered = self
            .selected
            .as_ref()
            .and_then(|sel| entries.iter().position(|e| e.item() == Some(sel)));
        remembered.or_else(|| entries.iter().position(|e| e.item().is_some()))
    }

    fn move_by(&mut self, delta: isize) {
        let entries = self.entries();
        let rows: Vec<usize> = (0..entries.len())
            .filter(|&i| entries[i].item().is_some())
            .collect();
        if rows.is_empty() {
            return;
        }
        let at = self
            .selected_index(&entries)
            .and_then(|i| rows.iter().position(|&r| r == i))
            .unwrap_or(0);
        let to = (at as isize + delta).clamp(0, rows.len() as isize - 1) as usize;
        self.selected = entries[rows[to]].item().cloned();
    }

    /// Asks to be woken after `REST` when the cursor came to another row
    /// (a key moved it, a filter or a refresh changed the rows under it).
    /// The wake replaces any earlier one, so a row left sooner reads
    /// nothing.
    fn rest(&mut self, mut effects: Vec<Effect>) -> Vec<Effect> {
        let on = self.current().map(|(item, _)| item);
        if on != self.rest {
            self.rest = on;
            if self.rest.is_some() {
                effects.push(Effect::WakeIn(REST));
            }
        }
        effects
    }

    fn current(&self) -> Option<(ItemRef, String)> {
        let entries = self.entries();
        let entry = &entries[self.selected_index(&entries)?];
        Some((entry.item()?.clone(), entry.url()?.to_owned()))
    }

    /// Pushes the selected row's Detail, seeded with the row so its header
    /// paints at once.
    fn open_detail(&self) -> Vec<Effect> {
        let entries = self.entries();
        let Some(entry) = self.selected_index(&entries).map(|i| &entries[i]) else {
            return vec![];
        };
        let (item, seed) = match entry {
            Entry::Header(..) => return vec![],
            Entry::Pr(pr) => (pr.item.clone(), Seed::Pr((*pr).clone())),
            Entry::Issue(issue) => (issue.item.clone(), Seed::Issue((*issue).clone())),
        };
        let (detail, mut effects) = Detail::new(item, Some(seed), self.repo.clone(), false);
        effects.insert(0, Effect::Push(Box::new(detail)));
        effects
    }

    /// The send-to-agent menu for the selected PR. A quick listing hasn't
    /// read CI or threads yet, so every action shows.
    fn send_menu(&self) -> Vec<Effect> {
        let entries = self.entries();
        let Some(Entry::Pr(row)) = self.selected_index(&entries).map(|i| &entries[i]) else {
            return vec![Effect::Say("Sending to an agent works on PRs".to_owned())];
        };
        let quick = self
            .slot()
            .and_then(|s| s.listing.as_ref())
            .is_some_and(|l| l.quick);
        let facts = PrFacts {
            item: row.item.clone(),
            title: row.title.clone(),
            branch: row.head.clone(),
            failing: quick || row.ci == Ci::Failing,
            unresolved: quick || row.unresolved > 0,
        };
        vec![Effect::ToAgent(ToAgent::Menu(facts))]
    }

    fn delete_word(&mut self) {
        let kept = self.filter.trim_end().rfind(' ').map_or(0, |i| i + 1);
        self.filter.truncate(kept);
    }

    fn toggle_view(&mut self) -> Vec<Effect> {
        if self.repo.is_none() {
            return vec![Effect::Say(
                "This folder isn't in a GitHub repo, so only your queue is shown".to_owned(),
            )];
        }
        self.view = match self.view {
            View::Repo => View::Queue,
            View::Queue => View::Repo,
        };
        self.selected = None;
        self.ensure()
    }

    fn where_label(&self) -> String {
        match self.scope() {
            Scope::Repo(repo) => repo.to_string(),
            Scope::Queue => "Your queue".to_owned(),
        }
    }

    fn noun(&self) -> &'static str {
        match self.tab {
            Kind::Prs => "pull requests",
            Kind::Issues => "issues",
        }
    }
}

impl List {
    fn handle_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = self.page.get().max(1) as isize;
        if self.help {
            self.help = false;
            return vec![];
        }
        match key.code {
            KeyCode::Char('c') if ctrl => return vec![Effect::Quit],
            KeyCode::Char('t') if ctrl => return self.toggle_view(),
            KeyCode::Char('r') if ctrl => return self.fetch(),
            KeyCode::Char('y') if ctrl => {
                return self
                    .current()
                    .map(|(_, url)| Effect::Copy {
                        text: url,
                        what: "link".to_owned(),
                    })
                    .into_iter()
                    .collect();
            }
            KeyCode::Char('n') if ctrl => {
                let queue = self.scope() == Scope::Queue;
                return self
                    .current()
                    .map(|(item, _)| Effect::Copy {
                        text: if queue {
                            item.to_string()
                        } else {
                            format!("#{}", item.number)
                        },
                        what: "number".to_owned(),
                    })
                    .into_iter()
                    .collect();
            }
            KeyCode::Char('o') if ctrl => {
                return self
                    .current()
                    .map(|(_, url)| Effect::OpenBrowser(url))
                    .into_iter()
                    .collect();
            }
            KeyCode::Char('s') if ctrl => return self.send_menu(),
            KeyCode::Char('u') if ctrl => self.filter.clear(),
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Backspace if ctrl || alt => self.delete_word(),
            // A filter can't start with `?`, so it opens the keys instead.
            KeyCode::Char('?') if !ctrl && !alt && self.filter.is_empty() => self.help = true,
            KeyCode::Char(c) if !ctrl && !alt => self.filter.push(c),
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Esc if !self.filter.is_empty() => self.filter.clear(),
            KeyCode::Esc => return vec![Effect::Quit],
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.move_by(isize::MIN / 2),
            KeyCode::End => self.move_by(isize::MAX / 2),
            KeyCode::Left | KeyCode::Right => {
                self.tab = match self.tab {
                    Kind::Prs => Kind::Issues,
                    Kind::Issues => Kind::Prs,
                };
                self.selected = None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.state = match self.state {
                    ItemState::Open => ItemState::Closed,
                    ItemState::Closed => ItemState::Open,
                };
                self.selected = None;
                return self.ensure();
            }
            KeyCode::Enter => return self.open_detail(),
            _ => {}
        }
        vec![]
    }

    fn handle_done(&mut self, done: &Done) -> Vec<Effect> {
        let (scope, state, kind, provisional, result) = match done {
            Done::Listing {
                scope,
                state,
                kind,
                provisional,
                result,
            } => (scope, state, kind, provisional, result),
            // A PR or issue changed under a Detail screen: the rows are stale.
            Done::Acted { result: Ok(()), .. } => {
                self.slots.values_mut().for_each(|slot| slot.fresh = false);
                return self.fetch();
            }
            _ => return vec![],
        };
        let slot = self
            .slots
            .entry((scope.clone(), *state, *kind))
            .or_default();
        match result {
            Ok(listing) => {
                let newer = slot
                    .listing
                    .as_ref()
                    .is_none_or(|have| listing.fetched > have.fetched);
                // A quick listing that lost the race never hides a full one.
                if newer && !(*provisional && slot.fresh) {
                    slot.listing = Some(listing.clone());
                }
                if !provisional {
                    slot.loading = false;
                    slot.error = None;
                    slot.fresh = true;
                }
            }
            Err(err) => {
                slot.loading = false;
                slot.error = Some(err.clone());
            }
        }
        vec![]
    }
}

impl Screen for List {
    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let effects = self.handle_key(key);
        self.rest(effects)
    }

    fn done(&mut self, done: &Done) -> Vec<Effect> {
        let effects = self.handle_done(done);
        // Only a listing changes the rows under the cursor.
        if matches!(done, Done::Listing { .. }) {
            self.rest(effects)
        } else {
            effects
        }
    }

    /// The cursor rested on a row: read its page ahead, so Enter paints it
    /// at once.
    fn wake(&mut self) -> Vec<Effect> {
        let entries = self.entries();
        let (item, kind) = match self.selected_index(&entries).map(|i| &entries[i]) {
            Some(Entry::Pr(pr)) => (&pr.item, Kind::Prs),
            Some(Entry::Issue(issue)) => (&issue.item, Kind::Issues),
            _ => return vec![],
        };
        if self.rest.as_ref() != Some(item) {
            return vec![];
        }
        vec![Effect::Fetch(Job::ReadAhead {
            item: item.clone(),
            kind,
        })]
    }

    fn draw(&self, frame: &mut Frame, area: Rect, paint: Paint) {
        let design = paint.design;
        // A short pane loses the blank lines, top first, then the blank
        // after each row and then the details, before the cursor's row
        // would no longer fit.
        let lines = match design.rows {
            design::Rows::TwoLine => 2,
            design::Rows::OneLine => 1,
        } + u16::from(design.gap);
        let row_height: u16 = match area.height {
            5.. => lines,
            4 => lines.min(2),
            _ => 1,
        };
        let blanks = area.height.saturating_sub(2 + row_height).min(3);
        let blank = |kept: bool| Constraint::Length(u16::from(kept));
        let [_, header, _, filter, _, body] = Layout::vertical([
            blank(blanks >= 3),
            Constraint::Length(1),
            blank(blanks >= 2),
            Constraint::Length(1),
            blank(blanks >= 1),
            Constraint::Fill(1),
        ])
        .areas(area);
        frame.render_widget(self.header(usize::from(area.width), &design), header);
        let prompt = Span::raw(format!("{GUTTER}/  ")).fg(Color::DarkGray);
        let typed = if self.filter.is_empty() {
            Span::raw("Filter by title, number, author or branch").fg(Color::DarkGray)
        } else {
            Span::raw(self.filter.clone())
        };
        let typed_at = filter.x + prompt.width() as u16;
        let fresh = match (design.updated, self.slot().and_then(|s| s.listing.as_ref())) {
            (design::Updated::Header, Some(listing)) => vec![
                Span::raw(format!(
                    "updated {}",
                    design.ago(listing.fetched, paint.now)
                ))
                .fg(Color::DarkGray),
            ],
            _ => vec![],
        };
        let line = match fresh.is_empty() {
            true => Line::from(vec![prompt, typed]),
            false => spread(vec![prompt, typed], fresh, usize::from(filter.width)),
        };
        frame.render_widget(line, filter);
        frame.set_cursor_position((typed_at + self.filter.width() as u16, filter.y));

        let mut entries = self.entries();
        let headers = entries
            .iter()
            .filter(|e| matches!(e, Entry::Header(..)))
            .count();
        if headers == 1 && !design.lone_section {
            entries.retain(|e| !matches!(e, Entry::Header(..)));
        }
        if entries.is_empty() {
            frame.render_widget(
                Paragraph::new(self.empty_text())
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                body.inner(ratatui::layout::Margin::new(2, 1)),
            );
            self.draw_help(frame, area);
            return;
        }
        let queue = self.scope() == Scope::Queue;
        let width = usize::from(body.width);
        let style = RowStyle::new(&entries, queue, width, paint);
        let selected = self.selected_index(&entries);
        let items: Vec<ListItem> = entries
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let marked = Some(i) == selected;
                let mut lines = match entry {
                    Entry::Header(section, count) => {
                        section_line(*section, *count, width, &design).into()
                    }
                    Entry::Pr(pr) => pr_lines(pr, marked, &style),
                    Entry::Issue(issue) => issue_lines(issue, marked, &style),
                };
                lines.lines.truncate(usize::from(row_height));
                ListItem::new(lines)
            })
            .collect();
        self.page.set(usize::from(body.height / row_height).max(1));
        let mut state = ListState::default()
            .with_offset(self.offset.get())
            .with_selected(selected);
        frame.render_stateful_widget(ListWidget::new(items), body, &mut state);
        self.offset.set(state.offset());
        self.draw_help(frame, area);
    }

    fn status(&self, paint: Paint) -> Line<'static> {
        let Some(slot) = self.slot() else {
            return Line::default();
        };
        let age = slot
            .listing
            .as_ref()
            .map(|l| paint.design.ago(l.fetched, paint.now))
            .unwrap_or_default();
        // The header says how fresh the rows are, so this needn't.
        let header = paint.design.updated == design::Updated::Header;
        let dim = |text: String| Line::from(format!("{GUTTER}{text}")).fg(Color::DarkGray);
        match (&slot.error, &slot.listing, slot.loading) {
            (_, None, true) => dim("Loading…".to_owned()),
            (_, Some(l), true) if l.quick => dim("loading CI, reviews and threads…".to_owned()),
            (_, Some(_), true) => dim(format!("from {age} · refreshing…")),
            (Some(err), Some(_), false) => Line::from(vec![
                Span::raw(format!("{GUTTER}{err}")).fg(Color::Red),
                Span::raw(format!(" · showing rows from {age}")).fg(Color::DarkGray),
            ]),
            (Some(err), None, false) => Line::from(format!("{GUTTER}{err}")).fg(Color::Red),
            (None, Some(l), false) => match &l.warning {
                Some(warning) if header => {
                    Line::from(format!("{GUTTER}{warning}")).fg(Color::Yellow)
                }
                None if header => Line::default(),
                Some(warning) => Line::from(vec![
                    Span::raw(format!("{GUTTER}{warning}")).fg(Color::Yellow),
                    Span::raw(format!(" · updated {age}")).fg(Color::DarkGray),
                ]),
                None => dim(format!("updated {age}")),
            },
            (None, None, false) => Line::default(),
        }
    }

    /// The hints, most important first: a narrow key line keeps the
    /// first that fit, then `? keys`.
    fn keys(&self) -> Line<'static> {
        if self.help {
            return Line::from(format!("{GUTTER}any key closes")).fg(Color::DarkGray);
        }
        let other = match (self.view, &self.repo) {
            (View::Repo, _) => "queue",
            (View::Queue, Some(_)) => "repo",
            (View::Queue, None) => "",
        };
        let state = match self.state {
            ItemState::Open => "closed",
            ItemState::Closed => "open",
        };
        let tab = match self.tab {
            Kind::Prs => "issues",
            Kind::Issues => "PRs",
        };
        let mut keys = vec!["⏎ open".to_owned(), "↑↓ move".to_owned()];
        if self.tab == Kind::Prs {
            keys.push("^s send to agent".to_owned());
        }
        keys.push("^r refresh".to_owned());
        keys.push(
            if self.filter.is_empty() {
                "esc quit"
            } else {
                "esc clear"
            }
            .to_owned(),
        );
        keys.push(format!("tab {state}"));
        keys.push(format!("←→ {tab}"));
        if !other.is_empty() {
            keys.push(format!("^t {other}"));
        }
        keys.extend(["^o browser", "^y copy link", "^n copy number"].map(String::from));
        // While filtering, `?` types into the filter.
        if self.filter.is_empty() {
            keys.push("? keys".to_owned());
        }
        Line::from(format!("{GUTTER}{}", keys.join(" · "))).fg(Color::DarkGray)
    }

    fn page(&self) -> bool {
        true
    }
}

impl List {
    fn draw_help(&self, frame: &mut Frame, area: Rect) {
        if self.help {
            crate::view::help::draw(frame, area, HELP);
        }
    }

    /// Where, the PR and issue tabs with their counts, and the open or
    /// closed switch at the right.
    fn header(&self, width: usize, design: &Design) -> Line<'static> {
        let count = |n: Option<usize>| n.map(|n| format!(" {n}")).unwrap_or_default();
        let len = |kind| {
            self.slot_of(kind)
                .and_then(|s| s.listing.as_ref())
                .map(Listing::len)
        };
        let tab = |label: &str, n: Option<usize>, on: bool| {
            let style = if on {
                Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::new().fg(Color::DarkGray)
            };
            Span::styled(format!("{label}{}", count(n)), style)
        };
        let state = |label: &str, on: bool, colour: Color| {
            if on {
                Span::styled(label.to_owned(), design.plain(colour))
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Span::raw(label.to_owned()).fg(Color::DarkGray)
            }
        };
        let left = vec![
            Span::raw(format!("{GUTTER}{}    ", self.where_label())).bold(),
            tab("Pull requests", len(Kind::Prs), self.tab == Kind::Prs),
            Span::raw("    "),
            tab("Issues", len(Kind::Issues), self.tab == Kind::Issues),
        ];
        let right = vec![
            state("Open", self.state == ItemState::Open, Color::Green),
            Span::raw("  ·  ").fg(Color::DarkGray),
            state("Closed", self.state == ItemState::Closed, Color::Magenta),
        ];
        spread(left, right, width)
    }

    fn empty_text(&self) -> Text<'static> {
        let slot = self.slot();
        let state = match self.state {
            ItemState::Open => "open",
            ItemState::Closed => "closed",
        };
        let place = match self.scope() {
            Scope::Repo(repo) => format!(" in {repo}"),
            Scope::Queue => " in your queue".to_owned(),
        };
        let text = match slot {
            Some(Slot {
                listing: None,
                error: Some(err),
                ..
            }) => match err {
                ForgeError::Missing { .. } | ForgeError::NotLoggedIn { .. } => {
                    format!("HemLock reads PRs and issues through the GitHub CLI.\n\n{err}")
                }
                _ => format!("Couldn't load {}{place}: {err}", self.noun()),
            },
            Some(Slot { listing: None, .. }) | None => {
                format!("Loading {state} {}{place}…", self.noun())
            }
            Some(_) if !self.filter.is_empty() => format!("Nothing matches “{}”.", self.filter),
            Some(_) => format!("No {state} {}{place}.", self.noun()),
        };
        Text::from(text).fg(Color::Gray)
    }
}

/// "just now", "5m ago", "3h ago", "2d ago", or the date.
pub fn ago(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let secs = (now.as_second() - then.as_second()).max(0);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        86400..2592000 => format!("{}d ago", secs / 86400),
        _ => then
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .date()
            .to_string(),
    }
}

/// Every key the list takes, for its keys overlay.
const HELP: &[(&str, &str)] = &[
    ("⏎", "open the PR or issue"),
    ("↑↓ PgUp PgDn Home End", "move"),
    ("type", "filter by title, number, author or branch"),
    ("^u, ^w", "clear the filter, delete a word of it"),
    ("esc", "clear the filter, or quit"),
    ("←→", "PRs or issues"),
    ("tab", "open or closed"),
    ("^t", "this repo or your queue"),
    ("^s", "send the PR to an agent"),
    ("^o", "open on GitHub"),
    ("^y, ^n", "copy the link, the number"),
    ("^r", "refresh"),
    ("?", "these keys, while the filter is empty"),
];

const GAP: &str = " · ";
/// The columns left of the header, the filter and each row's icon; the
/// cursor's bar sits in it.
const GUTTER: &str = "   ";

/// A section's name, how many rows it has, and a rule to the edge.
fn section_line(section: Section, count: usize, width: usize, design: &Design) -> Line<'static> {
    let colour = match section {
        Section::NeedsYourReview => Color::Cyan,
        Section::YourPrsNeedAction => Color::Yellow,
        Section::ReadyToMerge => Color::Green,
        Section::WaitingOnOthers | Section::Everything => Color::Reset,
    };
    let title = section.title();
    let count = count.to_string();
    let rule = width.saturating_sub(GUTTER.len() + title.width() + count.width() + 3);
    Line::from(vec![
        Span::raw(GUTTER),
        Span::styled(title, design.plain(colour)).bold(),
        Span::raw(format!(" {count} ")).fg(Color::DarkGray),
        Span::raw("─".repeat(rule)).fg(Color::DarkGray),
    ])
}

/// The cursor's bar, or the blank gutter, for each line of a row.
fn bar(marked: bool) -> Span<'static> {
    if marked {
        Span::raw(" ▌ ").fg(Color::Cyan)
    } else {
        Span::raw(GUTTER)
    }
}

/// `#n`, after the repo's name in the queue, which mixes repos.
fn number(item: &ItemRef, queue: bool) -> String {
    if queue {
        format!("{} #{}", item.repo.name(), item.number)
    } else {
        format!("#{}", item.number)
    }
}

/// What every row of one frame is drawn with.
struct RowStyle {
    queue: bool,
    width: usize,
    paint: Paint,
    /// The widest number and right-hand figures of the rows, so one-line
    /// rows line them up; 0 for two-line rows, which don't.
    numbers: usize,
    rights: usize,
}

impl RowStyle {
    fn new(entries: &[Entry], queue: bool, width: usize, paint: Paint) -> RowStyle {
        let one_line = paint.design.rows == design::Rows::OneLine;
        let widest = |f: &dyn Fn(&Entry) -> usize| match one_line {
            true => entries.iter().map(f).max().unwrap_or(0),
            false => 0,
        };
        RowStyle {
            numbers: widest(&|e| e.item().map_or(0, |item| number(item, queue).width())),
            rights: widest(&|e| match e {
                Entry::Header(..) => 0,
                Entry::Pr(pr) => cells(&pr_right(pr, &paint.design)),
                Entry::Issue(issue) => cells(&issue_right(issue)),
            }),
            queue,
            width,
            paint,
        }
    }

    fn design(&self) -> &Design {
        &self.paint.design
    }

    /// The row's state glyph, or the blank that keeps titles in line;
    /// `None` when the design has no glyph column.
    fn icon(&self, glyph: &'static str, colour: Color, draft: bool) -> Option<Span<'static>> {
        match self.design().dot {
            Dot::Always => Some(Span::styled(glyph, self.design().calm(colour))),
            Dot::Draft if draft => Some(Span::raw("○").fg(Color::DarkGray)),
            Dot::Draft => Some(Span::raw(" ")),
            Dot::None => None,
        }
    }

    /// The row's number; on one line, padded to line up with the others.
    fn number(&self, item: &ItemRef) -> Span<'static> {
        let text = match self.design().rows {
            design::Rows::TwoLine => number(item, self.queue),
            design::Rows::OneLine => format!("{:>w$}", number(item, self.queue), w = self.numbers),
        };
        match self.design().figures {
            design::Figures::Plain => Span::raw(text),
            _ => Span::raw(text).fg(Color::DarkGray),
        }
    }
}

fn cells(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

/// A PR or an issue, in the parts a row lays out.
struct Row {
    icon: Option<Span<'static>>,
    title: String,
    number: Span<'static>,
    author: String,
    when: String,
    /// What it needs, each part one or more spans.
    attention: Vec<Vec<Span<'static>>>,
    /// The size and CI, or the comment count.
    right: Vec<Span<'static>>,
}

/// The fewest columns a one-line row leaves its title before it drops
/// what the row needs.
const TITLE_ROOM: usize = 24;

/// A row. Two-line: the title with the number at the right; under it the
/// author, when and what it needs on the left and `right` against the
/// edge. One-line: the title, then what it needs, when, `right` and the
/// number, each lined up down the list. Then a blank line, if the design
/// has one.
fn row_lines(row: Row, marked: bool, style: &RowStyle) -> Text<'static> {
    let width = style.width;
    let dim = |s: String| Span::raw(s).fg(Color::DarkGray);
    let title = if marked {
        Span::raw(row.title).bold()
    } else {
        Span::raw(row.title)
    };
    let mut lead = vec![bar(marked)];
    if let Some(icon) = row.icon {
        lead.extend([icon, Span::raw("  ")]);
    }
    let text_at = cells(&lead);
    let joined = |parts: Vec<Vec<Span<'static>>>| {
        let mut spans = Vec::new();
        for (i, part) in parts.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(GAP).fg(Color::DarkGray));
            }
            spans.extend(part);
        }
        spans
    };
    // On one line, set off from the title it follows.
    let after_title = |parts: Vec<Vec<Span<'static>>>| {
        let mut spans = joined(parts);
        if !spans.is_empty() {
            spans.insert(0, Span::raw(" "));
        }
        spans
    };
    let mut lines = match style.design().rows {
        design::Rows::TwoLine => {
            let mut parts = vec![vec![dim(row.author)], vec![dim(row.when)]];
            parts.extend(row.attention);
            let mut left = vec![bar(marked), Span::raw(" ".repeat(text_at - GUTTER.len()))];
            left.extend(joined(parts));
            lead.push(title);
            vec![
                spread(lead, vec![row.number], width),
                spread(left, row.right, width),
            ]
        }
        // No author: what it needs and how old it is say more on one line.
        design::Rows::OneLine => {
            let pad = style.rights.saturating_sub(cells(&row.right));
            let mut fixed = vec![
                dim(format!("{:>5}", row.when)),
                Span::raw(" ".repeat(pad + 3)),
            ];
            fixed.extend(row.right);
            fixed.extend([Span::raw("  "), row.number]);
            // A narrow pane drops what the row needs, last first, before
            // the title.
            let mut attention = row.attention;
            let mut end = after_title(attention.clone());
            while !attention.is_empty()
                && width.saturating_sub(text_at + cells(&end) + cells(&fixed)) < TITLE_ROOM
            {
                attention.pop();
                end = after_title(attention.clone());
            }
            end.extend(fixed);
            lead.push(title);
            vec![spread(lead, end, width)]
        }
    };
    if style.design().gap {
        lines.push(Line::default());
    }
    Text::from(lines)
}

/// The CI glyph or label in a slot of its own width, so CI lines up down
/// the right edge.
fn ci_mark(ci: Ci, design: &Design) -> Span<'static> {
    let slot = match design.ci {
        CiMark::Glyph => 1,
        CiMark::Label | CiMark::HidePassing => 4,
    };
    let (glyph, style) = match ci {
        Ci::None => return Span::raw(" ".repeat(slot)),
        Ci::Passing if design.ci == CiMark::HidePassing => return Span::raw(" ".repeat(slot)),
        Ci::Passing => ("✓", design.calm(Color::Green)),
        Ci::Failing => ("✗", Style::new().fg(Color::Red)),
        Ci::Pending => ("●", design.calm(Color::Yellow)),
    };
    match design.ci {
        CiMark::Glyph => Span::styled(glyph, style),
        CiMark::Label | CiMark::HidePassing => Span::styled(format!("{glyph} CI"), style),
    }
}

/// A PR's size, then its CI in a slot of its own.
fn pr_right(pr: &PrRow, design: &Design) -> Vec<Span<'static>> {
    let mut right = design.size(pr.size.added, pr.size.removed);
    right.extend([Span::raw("   "), ci_mark(pr.ci, design)]);
    right
}

fn issue_right(issue: &IssueRow) -> Vec<Span<'static>> {
    let comments = match issue.comments {
        0 => return vec![],
        1 => "1 comment".to_owned(),
        n => format!("{n} comments"),
    };
    vec![Span::raw(comments).fg(Color::DarkGray)]
}

fn pr_lines(pr: &PrRow, marked: bool, style: &RowStyle) -> Text<'static> {
    let design = style.design();
    let (glyph, colour) = match (pr.state, pr.draft) {
        (PrState::Merged, _) => ("◆", Color::Magenta),
        (PrState::Closed, _) => ("✕", Color::Red),
        (PrState::Open, true) => ("○", Color::DarkGray),
        (PrState::Open, false) => ("●", Color::Green),
    };
    let mut attention = Vec::new();
    if pr.draft {
        attention.push(vec![Span::raw("draft").fg(Color::DarkGray)]);
    }
    if pr.state == PrState::Open {
        let review = match (pr.you.review_requested && !pr.you.authored, pr.review) {
            (_, Review::Approved) => Some(Span::styled("approved", design.calm(Color::Green))),
            (_, Review::ChangesRequested) => Some(Span::raw("changes requested").fg(Color::Red)),
            (true, _) => {
                Some(Span::styled("your review requested", design.plain(Color::Cyan)).bold())
            }
            (false, Review::Required) => match design.neutral {
                Neutral::Coloured => Some(Span::raw("review required").fg(Color::Yellow)),
                Neutral::Dim => Some(Span::raw("review required").fg(Color::DarkGray)),
                Neutral::Hidden => None,
            },
            (false, Review::None) => None,
        };
        attention.extend(review.map(|r| vec![r]));
    }
    if pr.unresolved > 0 {
        attention.push(vec![
            Span::raw(format!("{} unresolved", pr.unresolved)).fg(Color::Yellow),
        ]);
    }
    if pr.conflict && pr.state == PrState::Open {
        attention.push(vec![Span::raw("conflict").fg(Color::Red).bold()]);
    }
    let row = Row {
        icon: style.icon(glyph, colour, pr.draft && pr.state == PrState::Open),
        title: pr.title.clone(),
        number: style.number(&pr.item),
        author: pr.author.clone(),
        when: design.ago(pr.updated, style.paint.now),
        attention,
        right: pr_right(pr, design),
    };
    row_lines(row, marked, style)
}

fn issue_lines(issue: &IssueRow, marked: bool, style: &RowStyle) -> Text<'static> {
    let design = style.design();
    let (glyph, colour) = match issue.state {
        IssueState::Open => ("●", Color::Green),
        IssueState::Completed => ("✓", Color::Magenta),
        IssueState::NotPlanned => ("⊘", Color::DarkGray),
    };
    let mut attention = Vec::new();
    if issue.assigned_to_you {
        attention.push(vec![Span::styled(
            "assigned to you",
            design.plain(Color::Cyan),
        )]);
    }
    if !issue.labels.is_empty() {
        attention.push(vec![Span::styled(
            issue.labels.join(", "),
            design.calm(Color::Blue),
        )]);
    }
    let row = Row {
        icon: style.icon(glyph, colour, false),
        title: issue.title.clone(),
        number: style.number(&issue.item),
        author: issue.author.clone(),
        when: design.ago(issue.updated, style.paint.now),
        attention,
        right: issue_right(issue),
    };
    row_lines(row, marked, style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pulls::section::tests::row;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn cli() -> RepoId {
        "cli/cli".parse().unwrap()
    }

    fn now() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_700_000_000 + 7200).unwrap()
    }

    fn listing(scope: Scope, state: ItemState, prs: Vec<PrRow>, fetched: i64) -> Listing {
        Listing {
            scope,
            state,
            rows: Rows::Prs(prs),
            quick: false,
            fetched: jiff::Timestamp::from_second(fetched).unwrap(),
            warning: None,
        }
    }

    fn done(listing: Listing, provisional: bool) -> Done {
        Done::Listing {
            scope: listing.scope.clone(),
            state: listing.state,
            kind: listing.kind(),
            provisional,
            result: Ok(listing),
        }
    }

    /// The PR listings fetched; issue listings go with them.
    fn fetches(effects: &[Effect]) -> Vec<(Scope, ItemState)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Fetch(Job::List {
                    scope,
                    state,
                    kind: Kind::Prs,
                }) => Some((scope.clone(), *state)),
                _ => None,
            })
            .collect()
    }

    fn screen(list: &List, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| list.draw(f, f.area(), crate::view::app::Paint::at(now())))
            .unwrap();
        text_of(&terminal, width, height)
    }

    fn text_of(terminal: &Terminal<TestBackend>, width: u16, height: u16) -> String {
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn loaded(rows: Vec<PrRow>) -> List {
        let (mut list, _) = List::new(Some(cli()), &PullsConfig::default());
        list.done(&done(
            listing(Scope::Repo(cli()), ItemState::Open, rows, 100),
            false,
        ));
        list
    }

    #[test]
    fn ctrl_s_opens_the_send_menu_with_the_rows_ci_and_threads() {
        let mut failing = row(1);
        failing.ci = Ci::Failing;
        failing.head = "fix-x".into();
        let mut list = loaded(vec![failing]);
        let [Effect::ToAgent(ToAgent::Menu(facts))] =
            <[Effect; 1]>::try_from(list.key(ctrl('s'))).unwrap()
        else {
            panic!("the send menu")
        };
        let home = tempfile::tempdir().unwrap();
        let dirs = crate::paths::Dirs::under(home.path());
        let Some(Effect::Push(menu)) = crate::pulls::sendmenu::open(facts, &dirs).unwrap().pop()
        else {
            panic!("a menu")
        };
        let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
        terminal
            .draw(|f| menu.draw(f, f.area(), crate::view::app::Paint::at(now())))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text: String = (0..6)
            .flat_map(|y| (0..60).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol().to_owned())
            .collect();
        assert!(text.contains("Fix failing check"), "{text}");
        assert!(!text.contains("Address review comments"), "{text}");
        assert_eq!(
            menu.status(crate::view::app::Paint::at(now())).to_string(),
            " PR 1 · fix-x"
        );
    }

    #[test]
    fn opens_on_the_repo_view_or_the_queue() {
        let (_, effects) = List::new(Some(cli()), &PullsConfig::default());
        assert_eq!(fetches(&effects), [(Scope::Repo(cli()), ItemState::Open)]);

        let (_, effects) = List::new(None, &PullsConfig::default());
        assert_eq!(fetches(&effects), [(Scope::Queue, ItemState::Open)]);

        let queue_first = PullsConfig {
            default_view: View::Queue,
            ..PullsConfig::default()
        };
        let (_, effects) = List::new(Some(cli()), &queue_first);
        assert_eq!(fetches(&effects), [(Scope::Queue, ItemState::Open)]);
    }

    #[test]
    fn prs_and_issues_load_in_parallel_and_paint_on_their_own() {
        let (mut list, effects) = List::new(Some(cli()), &PullsConfig::default());
        let kinds: Vec<Kind> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Fetch(Job::List { kind, .. }) => Some(*kind),
                _ => None,
            })
            .collect();
        assert_eq!(kinds, [Kind::Prs, Kind::Issues], "the shown tab first");
        list.done(&done(
            listing(Scope::Repo(cli()), ItemState::Open, vec![row(1)], 100),
            false,
        ));
        let shown = screen(&list, 80, 12);
        assert!(
            shown.contains("PR 1") && shown.contains("Pull requests 1    Issues "),
            "{shown}"
        );
        list.key(key(KeyCode::Right));
        assert!(screen(&list, 80, 12).contains("Loading open issues in cli/cli…"));
        assert_eq!(list.key(ctrl('r')).len(), 2, "a refresh fetches both");
    }

    #[test]
    fn toggling_view_and_state_fetches_each_once() {
        let mut list = loaded(vec![row(1)]);
        assert_eq!(
            fetches(&list.key(ctrl('t'))),
            [(Scope::Queue, ItemState::Open)]
        );
        assert_eq!(fetches(&list.key(ctrl('t'))), [], "the repo view is fresh");
        assert_eq!(
            fetches(&list.key(key(KeyCode::Tab))),
            [(Scope::Repo(cli()), ItemState::Closed)]
        );
        assert_eq!(fetches(&list.key(key(KeyCode::Tab))), []);
        assert_eq!(
            fetches(&list.key(ctrl('r'))),
            [(Scope::Repo(cli()), ItemState::Open)]
        );
    }

    #[test]
    fn outside_a_repo_the_view_doesnt_toggle() {
        let (mut list, _) = List::new(None, &PullsConfig::default());
        let effects = list.key(ctrl('t'));
        assert!(
            matches!(effects.as_slice(), [Effect::Say(_)]),
            "{effects:?}"
        );
        assert!(!list.keys().to_string().contains("^t"));
    }

    #[test]
    fn a_cached_listing_shows_until_the_fresh_one_replaces_it() {
        let (mut list, _) = List::new(Some(cli()), &PullsConfig::default());
        let scope = Scope::Repo(cli());
        list.done(&done(
            listing(scope.clone(), ItemState::Open, vec![row(1)], 1_700_000_000),
            true,
        ));
        assert_eq!(
            list.status(crate::view::app::Paint::at(now())).to_string(),
            "   from 2h ago · refreshing…"
        );
        assert!(screen(&list, 80, 12).contains("PR 1"));

        let fresh = listing(scope.clone(), ItemState::Open, vec![row(2)], 1_700_007_000);
        list.done(&done(fresh, false));
        let shown = screen(&list, 80, 12);
        assert!(shown.contains("PR 2") && !shown.contains("PR 1"), "{shown}");
        assert_eq!(
            list.status(crate::view::app::Paint::at(now())).to_string(),
            "   updated 3m ago"
        );

        let older = listing(scope, ItemState::Open, vec![row(3)], 1_700_000_000);
        list.done(&done(older, true));
        assert!(
            screen(&list, 80, 12).contains("PR 2"),
            "an older listing never wins"
        );
    }

    #[test]
    fn a_quick_listing_paints_first_and_never_hides_the_full_one() {
        let (mut list, _) = List::new(Some(cli()), &PullsConfig::default());
        let scope = Scope::Repo(cli());
        let mut quick = listing(scope.clone(), ItemState::Open, vec![row(1)], 100);
        quick.quick = true;
        list.done(&done(quick.clone(), true));
        assert!(screen(&list, 80, 12).contains("PR 1"));
        assert_eq!(
            list.status(crate::view::app::Paint::at(now())).to_string(),
            "   loading CI, reviews and threads…"
        );
        let mut full = row(1);
        full.ci = Ci::Failing;
        list.done(&done(
            listing(scope, ItemState::Open, vec![full], 150),
            false,
        ));
        quick.fetched = jiff::Timestamp::from_second(200).unwrap();
        list.done(&done(quick, true));
        assert!(screen(&list, 80, 12).contains("✗ CI"), "the full rows stay");
    }

    #[test]
    fn a_network_error_keeps_the_rows_and_says_so() {
        let mut list = loaded(vec![row(1)]);
        list.key(ctrl('r'));
        list.done(&Done::Listing {
            scope: Scope::Repo(cli()),
            state: ItemState::Open,
            kind: Kind::Prs,
            provisional: false,
            result: Err(ForgeError::Network(
                "error connecting to api.github.com".into(),
            )),
        });
        assert!(screen(&list, 80, 12).contains("PR 1"));
        let status = list.status(crate::view::app::Paint::at(now())).to_string();
        assert!(
            status.contains("network error: error connecting to api.github.com"),
            "{status}"
        );
        assert!(status.contains("showing rows from"), "{status}");
    }

    #[test]
    fn a_partial_listing_shows_its_rows_and_githubs_warning() {
        let (mut list, _) = List::new(Some(cli()), &PullsConfig::default());
        let mut partial = listing(Scope::Repo(cli()), ItemState::Open, vec![row(1)], 100);
        partial.warning = Some("GitHub said: You do not have permission".into());
        list.done(&done(partial, false));
        assert!(screen(&list, 80, 12).contains("PR 1"));
        let status = list.status(crate::view::app::Paint::at(now())).to_string();
        assert!(
            status.starts_with("   GitHub said: You do not have permission · updated"),
            "{status}"
        );
    }

    #[test]
    fn says_what_to_do_when_gh_is_missing_or_logged_out() {
        let (mut list, _) = List::new(Some(cli()), &PullsConfig::default());
        list.done(&Done::Listing {
            scope: Scope::Repo(cli()),
            state: ItemState::Open,
            kind: Kind::Prs,
            provisional: false,
            result: Err(ForgeError::NotLoggedIn {
                cli: "gh",
                login: "gh auth login",
            }),
        });
        let shown = screen(&list, 80, 12);
        assert!(
            shown.contains("gh isn't logged in; run: gh auth login"),
            "{shown}"
        );
    }

    #[test]
    fn loading_and_empty_states_say_which() {
        let (list, _) = List::new(Some(cli()), &PullsConfig::default());
        assert!(screen(&list, 80, 12).contains("Loading open pull requests in cli/cli…"));
        let mut list = loaded(vec![]);
        assert!(screen(&list, 80, 12).contains("No open pull requests in cli/cli."));
        list = loaded(vec![row(1)]);
        for c in "zzz".chars() {
            list.key(key(KeyCode::Char(c)));
        }
        assert!(screen(&list, 80, 12).contains("Nothing matches “zzz”."));
    }

    #[test]
    fn rows_show_ci_review_threads_size_and_conflicts() {
        let mut pr = row(42);
        pr.title = "Fix the thing".into();
        pr.author = "octo".into();
        pr.ci = Ci::Failing;
        pr.review = Review::ChangesRequested;
        pr.unresolved = 3;
        pr.size.added = 120;
        pr.size.removed = 4;
        pr.conflict = true;
        pr.draft = true;
        pr.you.authored = true;
        let mut asked = row(7);
        asked.you.review_requested = true;
        asked.ci = Ci::Pending;
        asked.review = Review::Required;
        let shown = screen(&loaded(vec![pr, asked]), 100, 16);
        let lines: Vec<&str> = shown.lines().collect();
        let at = |text: &str| {
            lines
                .iter()
                .position(|l| l.contains(text))
                .unwrap_or_else(|| panic!("no {text:?} in\n{shown}"))
        };
        let review = at("Needs your review 1 ─");
        let action = at("Your PRs needing action 1 ─");
        assert!(review < action, "{shown}");
        // The cursor's row: title, details under it, both behind the bar, then a blank line.
        assert!(lines[review + 1].starts_with(" ▌ ●  PR 7"), "{shown}");
        assert!(lines[review + 1].ends_with("#7"), "{shown}");
        assert!(
            lines[review + 2].starts_with(" ▌    someone · 1h ago · your review requested"),
            "{shown}"
        );
        assert!(lines[review + 2].ends_with("+0 −0   ● CI"), "{shown}");
        assert_eq!(lines[review + 3], "", "{shown}");
        assert!(
            lines[action + 1].starts_with("   ○  Fix the thing"),
            "{shown}"
        );
        assert!(lines[action + 1].ends_with("#42"), "{shown}");
        let details = lines[action + 2];
        assert!(
            details.starts_with(
                "      octo · 1h ago · draft · changes requested · 3 unresolved · conflict"
            ),
            "{shown}"
        );
        assert!(details.ends_with("+120 −4   ✗ CI"), "{shown}");
    }

    #[test]
    fn a_wide_pane_centres_the_list_and_its_lines_in_the_page_column() {
        let list = loaded(vec![row(3)]);
        let draw = |width: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
            terminal
                .draw(|f| {
                    crate::view::app::draw_screen(
                        f,
                        f.area(),
                        &list,
                        None,
                        crate::view::app::Paint::at(now()),
                    )
                })
                .unwrap();
            text_of(&terminal, width, 12)
        };
        let narrow = draw(80);
        let wide = draw(200);
        let margin = " ".repeat(50);
        for (i, (n, w)) in narrow.lines().zip(wide.lines()).enumerate() {
            if n.is_empty() {
                assert!(w.is_empty(), "{wide}");
                continue;
            }
            assert!(w.starts_with(&margin), "{w:?} isn't centred in\n{wide}");
            assert!(
                w.width() <= 50 + 100,
                "line {i} is wider than the column: {w:?}"
            );
        }
        let line = |shown: &str, text: &str| -> String {
            shown.lines().find(|l| l.contains(text)).unwrap().to_owned()
        };
        assert_eq!(
            line(&wide, "PR 3").width(),
            150,
            "#3 ends at the column's margin"
        );
        assert!(line(&wide, "⏎ open").starts_with(&format!("{margin}   ⏎ open")));
        assert!(line(&narrow, "⏎ open").starts_with("   ⏎ open"));
        assert!(
            line(&wide, "⏎ open").ends_with("? keys"),
            "the key line drops hints to stay in the column"
        );
    }

    #[test]
    fn a_short_pane_drops_blank_lines_before_it_hides_the_cursor_row() {
        let mut list = loaded(vec![row(3), row(4), row(5)]);
        list.key(key(KeyCode::Down));
        for height in 5..=14 {
            let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
            terminal
                .draw(|f| {
                    crate::view::app::draw_screen(
                        f,
                        f.area(),
                        &list,
                        None,
                        crate::view::app::Paint::at(now()),
                    )
                })
                .unwrap();
            let shown = text_of(&terminal, 80, height);
            let marked: Vec<&str> = shown.lines().filter(|l| l.contains('▌')).collect();
            assert!(
                marked.first().is_some_and(|l| l.contains("PR ")),
                "the cursor's title at 80×{height}:\n{shown}"
            );
            if height >= 6 {
                assert!(
                    marked.get(1).is_some_and(|l| l.contains("someone")),
                    "the cursor's details at 80×{height}:\n{shown}"
                );
            }
            assert!(shown.contains("Pull requests"), "{shown}");
        }
    }

    fn drawn(list: &List, message: Option<(&str, bool)>, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                crate::view::app::draw_screen(
                    f,
                    f.area(),
                    list,
                    message,
                    crate::view::app::Paint::at(now()),
                )
            })
            .unwrap();
        text_of(&terminal, width, height)
    }

    /// The key line's cells at `width`: where it starts and ends, and its
    /// hints.
    fn key_line_at(list: &List, width: u16) -> (usize, usize, Vec<String>) {
        let shown = drawn(list, None, width, 12);
        let keys = shown.lines().last().unwrap();
        let start = keys.width() - keys.trim_start().width();
        let hints = keys.trim().split(" · ").map(str::to_owned).collect();
        (start, keys.width(), hints)
    }

    #[test]
    fn the_key_line_stays_in_the_column_keeping_its_most_important_hints_whole() {
        let list = loaded(vec![row(3)]);
        let priority = [
            "⏎ open",
            "↑↓ move",
            "^s send to agent",
            "^r refresh",
            "esc quit",
            "tab closed",
            "←→ issues",
            "^t queue",
            "^o browser",
            "^y copy link",
            "^n copy number",
        ];
        for width in (24..=240).chain([235]) {
            let column = width.min(100);
            let left = usize::from((width - column) / 2);
            let right = left + usize::from(column);
            let (start, end, hints) = key_line_at(&list, width);
            assert!(
                start > left,
                "{width}: starts in the column, after its edge"
            );
            assert!(
                end <= right,
                "{width}: nothing right of the column: {hints:?}"
            );
            let (help, kept) = hints.split_last().unwrap();
            assert_eq!(help, "? keys", "{width}: ends with ? keys: {hints:?}");
            assert_eq!(
                kept,
                &priority[..kept.len()],
                "{width}: whole hints, in order"
            );
            // As many as fit one column in from the column's edge.
            let room = right - left - 1;
            let fits = |n: usize| {
                let mut line = priority[..n].to_vec();
                line.push("? keys");
                line.join(" · ").width() <= room
            };
            let most = (0..=priority.len()).rev().find(|&n| fits(n)).unwrap_or(0);
            assert_eq!(kept.len(), most, "{width}: {hints:?}");
        }
        let (_, _, hints) = key_line_at(&list, 235);
        assert_eq!(
            hints,
            [
                "⏎ open",
                "↑↓ move",
                "^s send to agent",
                "^r refresh",
                "esc quit",
                "tab closed",
                "←→ issues",
                "? keys"
            ],
            "a 235-wide pane"
        );
    }

    #[test]
    fn question_mark_opens_the_lists_keys_unless_it_is_filtering() {
        let mut list = loaded(vec![row(3)]);
        list.key(key(KeyCode::Char('?')));
        let shown = drawn(&list, None, 100, 24);
        assert!(shown.contains("Keys · any key closes"), "{shown}");
        assert!(shown.contains("send the PR to an agent"), "{shown}");
        assert!(shown.lines().last().unwrap().contains("any key closes"));
        list.key(key(KeyCode::Down));
        let shown = drawn(&list, None, 100, 24);
        assert!(!shown.contains("Keys · any key closes"), "{shown}");
        list.key(key(KeyCode::Char('x')));
        list.key(key(KeyCode::Char('?')));
        assert_eq!(list.filter, "x?");
        let shown = drawn(&list, None, 100, 24);
        let keys = shown.lines().last().unwrap();
        assert!(keys.contains("esc clear"), "{shown}");
        // `?` types into the filter now, so the line doesn't offer it.
        assert!(!keys.contains("? keys"), "{shown}");
        list.key(key(KeyCode::Esc));
        let shown = drawn(&list, None, 100, 24);
        assert!(shown.lines().last().unwrap().contains("? keys"), "{shown}");
    }

    #[test]
    fn a_long_message_wraps_with_every_line_indented() {
        let list = loaded(vec![row(3)]);
        let message = "Couldn't send: the agent pane closed before the prompt arrived there";
        let shown = drawn(&list, Some((message, true)), 40, 14);
        let lines: Vec<&str> = shown
            .lines()
            .filter(|l| {
                ["Couldn't", "closed", "arrived"]
                    .iter()
                    .any(|w| l.contains(w))
            })
            .collect();
        assert!(lines.len() >= 2, "{shown}");
        for line in lines {
            assert!(
                line.starts_with("   ") && !line.starts_with("    "),
                "{shown}"
            );
        }
    }

    #[test]
    fn long_titles_are_cut_to_keep_the_number_in_view() {
        let mut pr = row(9);
        pr.title = "a very long title ".repeat(10);
        let shown = screen(&loaded(vec![pr]), 50, 8);
        let line = shown.lines().find(|l| l.contains("#9")).unwrap();
        assert!(line.contains('…') && line.ends_with("#9"), "{line}");
    }

    #[test]
    fn typing_filters_and_esc_clears_then_quits() {
        let mut a = row(1);
        a.title = "Add login".into();
        let mut b = row(2);
        b.title = "Fix logout".into();
        let mut list = loaded(vec![a, b]);
        for c in "fix".chars() {
            let effects = list.key(key(KeyCode::Char(c)));
            assert!(
                effects.iter().all(|e| matches!(e, Effect::WakeIn(_))),
                "typing fetches nothing: {effects:?}"
            );
        }
        let shown = screen(&list, 80, 12);
        assert!(
            shown.contains("Fix logout") && !shown.contains("Add login"),
            "{shown}"
        );
        list.key(ctrl('u'));
        list.key(key(KeyCode::Char('#')));
        list.key(key(KeyCode::Char('1')));
        assert!(screen(&list, 80, 12).contains("Add login"));
        assert!(
            list.key(key(KeyCode::Esc))
                .iter()
                .all(|e| matches!(e, Effect::WakeIn(_)))
        );
        assert!(matches!(
            list.key(key(KeyCode::Esc)).as_slice(),
            [Effect::Quit]
        ));
    }

    fn read_ahead(effects: &[Effect]) -> Vec<u64> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Fetch(Job::ReadAhead {
                    item,
                    kind: Kind::Prs,
                }) => Some(item.number),
                _ => None,
            })
            .collect()
    }

    fn wakes(effects: &[Effect]) -> usize {
        effects
            .iter()
            .filter(|e| matches!(e, Effect::WakeIn(d) if *d == REST))
            .count()
    }

    #[test]
    fn resting_on_a_row_reads_its_page_ahead() {
        let mut list = List::new(Some(cli()), &PullsConfig::default()).0;
        let first = list.done(&done(
            listing(
                Scope::Repo(cli()),
                ItemState::Open,
                vec![row(1), row(2), row(3)],
                0,
            ),
            false,
        ));
        let on = |list: &List| list.current().unwrap().0.number;
        assert_eq!(wakes(&first), 1, "the cursor lands on the first row");
        assert_eq!(read_ahead(&list.wake()), [on(&list)]);

        assert_eq!(wakes(&list.key(key(KeyCode::Down))), 1);
        let passed = on(&list);
        assert_eq!(wakes(&list.key(key(KeyCode::Down))), 1);
        let rested = read_ahead(&list.wake());
        assert_eq!(rested, [on(&list)]);
        assert_ne!(
            rested,
            [passed],
            "the row passed over reads nothing: its wake was replaced"
        );

        assert_eq!(
            wakes(&list.key(key(KeyCode::Down))),
            0,
            "the cursor stayed on the last row"
        );
        let refreshed = list.done(&done(
            listing(
                Scope::Repo(cli()),
                ItemState::Open,
                vec![row(1), row(2), row(3)],
                9,
            ),
            false,
        ));
        assert_eq!(wakes(&refreshed), 0, "a refresh that keeps the row");
        assert_eq!(wakes(&list.key(key(KeyCode::Enter))), 0);
    }

    #[test]
    fn enter_opens_the_detail_and_ctrl_keys_open_or_copy_the_selected_row() {
        let mut list = loaded(vec![row(1), row(2)]);
        list.key(key(KeyCode::Down));
        let effects = list.key(key(KeyCode::Enter));
        assert!(
            matches!(effects.as_slice(), [Effect::Push(_), Effect::Fetch(Job::Detail(item)), ..] if item.number == 1),
            "{effects:?}"
        );
        let effects = list.key(ctrl('o'));
        assert!(
            matches!(effects.as_slice(), [Effect::OpenBrowser(url)] if url == "https://github.com/cli/cli/pull/1"),
            "{effects:?}"
        );
        let effects = list.key(ctrl('y'));
        assert!(
            matches!(effects.as_slice(), [Effect::Copy { text, .. }] if text.ends_with("/pull/1"))
        );
        let effects = list.key(ctrl('n'));
        assert!(matches!(effects.as_slice(), [Effect::Copy { text, .. }] if text == "#1"));
    }

    #[test]
    fn the_selection_follows_its_row_across_a_refresh() {
        let mut list = loaded(vec![row(1), row(2), row(3)]);
        list.key(key(KeyCode::Down));
        let refreshed = listing(
            Scope::Repo(cli()),
            ItemState::Open,
            vec![row(1), row(2), row(4), row(3)],
            200,
        );
        list.done(&done(refreshed, false));
        let effects = list.key(ctrl('o'));
        assert!(matches!(effects.as_slice(), [Effect::OpenBrowser(url)] if url.ends_with("/2")));
    }

    #[test]
    fn closed_prs_are_one_list_and_the_updated_order_drops_headers() {
        let mut asked = row(1);
        asked.you.review_requested = true;
        let mut list = loaded(vec![asked.clone()]);
        list.key(key(KeyCode::Tab));
        list.done(&done(
            listing(
                Scope::Repo(cli()),
                ItemState::Closed,
                vec![asked.clone()],
                100,
            ),
            false,
        ));
        assert!(!screen(&list, 80, 12).contains("Needs your review"));

        let flat = PullsConfig {
            order: Order::Updated,
            ..PullsConfig::default()
        };
        let (mut list, _) = List::new(Some(cli()), &flat);
        list.done(&done(
            listing(Scope::Repo(cli()), ItemState::Open, vec![asked], 100),
            false,
        ));
        let shown = screen(&list, 80, 12);
        assert!(
            shown.contains("PR 1") && !shown.contains("Needs your review"),
            "{shown}"
        );
    }

    #[test]
    fn ages_read_as_people_say_them() {
        let t = |s: i64| jiff::Timestamp::from_second(s).unwrap();
        let now = 1_700_000_000;
        assert_eq!(ago(t(now - 10), t(now)), "just now");
        assert_eq!(ago(t(now - 300), t(now)), "5m ago");
        assert_eq!(ago(t(now - 3 * 3600), t(now)), "3h ago");
        assert_eq!(ago(t(now - 2 * 86400), t(now)), "2d ago");
        assert_eq!(ago(t(now - 90 * 86400), t(now)).len(), 10);
    }
}

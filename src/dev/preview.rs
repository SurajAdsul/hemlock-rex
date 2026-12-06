//! The design preview: the real list, page and diff screens drawn from a
//! snapshot. Ctrl+X leads the preview's own keys (1-4 pick a preset, Tab
//! cycles the screens), so every bare key stays the screen's, and
//! `ui.toml`, laid over the preset, reloads when it's saved.

use super::snapshot::Snapshot;
use crate::config::PullsConfig;
use crate::pulls::detail::{Detail, Seed};
use crate::pulls::list::List;
use crate::view::app::Effect;
use crate::view::design::{self, Design, Preset};
use crate::view::line::truncate;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum View {
    List,
    Page,
    Diff,
}

impl View {
    const ALL: [View; 3] = [View::List, View::Page, View::Diff];

    fn step(self, by: isize) -> View {
        let at = View::ALL.iter().position(|&v| v == self).unwrap_or(0) as isize;
        View::ALL[(at + by).rem_euclid(3) as usize]
    }

    fn name(self) -> &'static str {
        match self {
            View::List => "list",
            View::Page => "page",
            View::Diff => "diff",
        }
    }
}

pub struct Preview {
    preset: Preset,
    /// `ui.toml`'s keys as last read without error.
    overrides: toml::Table,
    design: Design,
    /// Why the last read of `ui.toml` failed, while it still does.
    error: Option<String>,
    ui: PathBuf,
    /// `ui.toml`'s modified time and length when last read; `None` when
    /// there's none.
    seen: Option<(SystemTime, u64)>,
    view: View,
    snap: Arc<Snapshot>,
    /// Where the snapshot came from, for the preview's line.
    source: String,
    /// Ctrl+X was pressed: 1-4 and Tab are the preview's until Esc or
    /// another key.
    armed: bool,
}

impl Preview {
    pub fn new(
        preset: Preset,
        ui: PathBuf,
        view: View,
        snap: Arc<Snapshot>,
        source: String,
    ) -> Preview {
        let mut preview = Preview {
            preset,
            overrides: toml::Table::new(),
            design: preset.design(),
            error: None,
            ui,
            seen: None,
            view,
            snap,
            source,
            armed: false,
        };
        preview.read();
        preview
    }

    pub fn design(&self) -> Design {
        self.design
    }

    /// The effects that show the starting screen.
    pub fn start(&self) -> Vec<Effect> {
        self.open(self.view)
    }

    /// Takes Ctrl+X, which no screen binds, and after it 1-4 (a preset)
    /// and Tab or Shift+Tab (the next or previous screen) until Esc, Ctrl+X
    /// again, or another key, which goes on to the screen. `None` leaves
    /// the key to the screen.
    pub fn key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        let lead = key.code == KeyCode::Char('x') && key.modifiers == KeyModifiers::CONTROL;
        if !self.armed {
            self.armed = lead;
            return lead.then(Vec::new);
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            _ if lead => {
                self.armed = false;
                Some(Vec::new())
            }
            KeyCode::Esc => {
                self.armed = false;
                Some(Vec::new())
            }
            KeyCode::Char(c @ '1'..='4') if plain => {
                self.preset = Preset::ALL[usize::from(c as u8 - b'1')];
                self.apply();
                Some(Vec::new())
            }
            KeyCode::Tab => {
                self.view = self.view.step(1);
                Some(self.open(self.view))
            }
            KeyCode::BackTab => {
                self.view = self.view.step(-1);
                Some(self.open(self.view))
            }
            _ => {
                self.armed = false;
                None
            }
        }
    }

    /// Reads `ui.toml` again if its modified time or length changed since
    /// it was last read: two saves within one tick share a modified time.
    pub fn poll(&mut self) {
        if stamp(&std::fs::metadata(&self.ui)) != self.seen {
            self.read();
        }
    }

    fn read(&mut self) {
        let meta = std::fs::metadata(&self.ui);
        self.seen = stamp(&meta);
        let not_found = |err: &std::io::Error| err.kind() == std::io::ErrorKind::NotFound;
        let text = match meta {
            Err(err) if not_found(&err) => Ok(String::new()),
            Err(err) => Err(err.to_string()),
            // A FIFO would block the viewer until something writes to it.
            Ok(meta) if !meta.is_file() => Err("not a regular file".to_owned()),
            Ok(_) => match std::fs::read_to_string(&self.ui) {
                Err(err) if not_found(&err) => Ok(String::new()),
                read => read.map_err(|err| err.to_string()),
            },
        };
        let text = match text {
            Ok(text) => text,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };
        let read = design::read_ui(&text).and_then(|(preset, overrides)| {
            let preset = preset.unwrap_or(self.preset);
            let design = Design::over(preset.design(), overrides.clone())?;
            Ok((preset, design, overrides))
        });
        match read {
            Ok((preset, design, overrides)) => {
                (self.preset, self.design, self.overrides) = (preset, design, overrides);
                self.error = None;
            }
            Err(err) => self.error = Some(err),
        }
    }

    /// The preset with the last good overrides; they fit any preset, as
    /// every preset has every key.
    fn apply(&mut self) {
        if let Ok(design) = Design::over(self.preset.design(), self.overrides.clone()) {
            self.design = design;
        }
    }

    /// How to reach the preview's keys, or them while they're on.
    fn keys_hint(&self) -> Span<'static> {
        match self.armed {
            true => Span::raw("· 1-4 preset · tab list/page/diff · esc done ").fg(Color::Magenta),
            false => Span::raw("· ^x preview keys ").fg(Color::DarkGray),
        }
    }

    /// The preview's own line, under the screen: the preset, `ui.toml`
    /// and the snapshot, or what's wrong with `ui.toml`.
    pub fn line(&self, width: usize) -> Line<'static> {
        let number = Preset::ALL
            .iter()
            .position(|&p| p == self.preset)
            .unwrap_or(0)
            + 1;
        let ui = home_relative(&self.ui);
        let mut spans = vec![
            Span::raw(" preview ").fg(Color::Black).on_magenta(),
            Span::raw(format!(" {number} {} ", self.preset.name())).bold(),
        ];
        let rest = match &self.error {
            Some(err) => {
                // The error first, as a narrow line cuts the end.
                spans.push(self.keys_hint());
                spans.push(Span::raw("· ").fg(Color::DarkGray));
                spans.push(Span::raw(format!("ui.toml: {err}")).fg(Color::Red));
                spans.push(Span::raw(" · kept the last good look").fg(Color::DarkGray));
                return Line::from(fit(spans, width));
            }
            None if self.overrides.is_empty() => format!("· {ui} "),
            None => format!("+ {} from {ui} ", self.overrides.len()),
        };
        spans.push(Span::raw(rest).fg(Color::DarkGray));
        // The keys first, as a narrow line cuts the end.
        spans.insert(2, self.keys_hint());
        spans.push(
            Span::raw(format!("· {} · {}", self.view.name(), self.source)).fg(Color::DarkGray),
        );
        Line::from(fit(spans, width))
    }

    fn open(&self, view: View) -> Vec<Effect> {
        let repo = self.snap.repo.clone();
        let (list, mut effects) = List::new(Some(repo.clone()), &PullsConfig::default());
        effects.insert(0, Effect::Replace(Box::new(list)));
        if view >= View::Page {
            let item = self.snap.item().clone();
            let seed = self.snap.row(&item).cloned().map(Seed::Pr);
            let (page, more) = Detail::new(item, seed, Some(repo), false);
            effects.push(Effect::Push(Box::new(page)));
            effects.extend(more);
        }
        if view == View::Diff {
            let item = self.snap.item().clone();
            let head = self.snap.head.oid.clone();
            effects.push(Effect::Open(Box::new(move |dirs| {
                crate::diff::open_pr(item, Some(head), None, dirs)
            })));
        }
        effects
    }
}

/// A file's modified time and length, which change when it's saved.
fn stamp(meta: &std::io::Result<std::fs::Metadata>) -> Option<(SystemTime, u64)> {
    let meta = meta.as_ref().ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// `spans` cut to `width` columns.
fn fit(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    use unicode_width::UnicodeWidthStr;
    let mut room = width;
    let mut out = Vec::new();
    for span in spans {
        let text = truncate(&span.content, room);
        room = room.saturating_sub(text.width());
        out.push(Span::styled(text, span.style));
    }
    out
}

/// `path` with the home dir as `~`.
pub fn home_relative(path: &std::path::Path) -> String {
    match std::env::home_dir().and_then(|home| path.strip_prefix(home).ok().map(PathBuf::from)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

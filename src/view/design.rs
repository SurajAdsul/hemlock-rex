//! Every visual choice the PR list, the PR page and the diff make that
//! someone may want to vary, in one plain struct the drawing code reads.
//! Presets name a few good sets. `hemlock dev preview` switches between
//! them and lays `ui.toml` over the one picked; the viewer ships with
//! [`SHIPPED`].

use ratatui::style::{Color, Style, Stylize};
use serde::{Deserialize, Serialize};

/// The design the viewer ships with: change this line to ship another.
pub const SHIPPED: Preset = Preset::Current;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Design {
    /// The page column's width in cells, its 3-cell gutter and 1-cell
    /// margin included.
    pub width: u16,
    pub rows: Rows,
    /// A blank line after each row.
    pub gap: bool,
    pub colour: Colour,
    /// How "review required", which needs nothing from anyone yet, shows.
    pub neutral: Neutral,
    pub ci: CiMark,
    pub dot: Dot,
    /// The section's header when the list has only one section.
    pub lone_section: bool,
    /// The `+12 −3` size; `plain` also draws the row's number in the
    /// text's colour rather than grey.
    pub figures: Figures,
    pub dates: Dates,
    /// Where the list's "updated 3m ago" goes.
    pub updated: Updated,
    pub keys: Keys,
    /// The PR page's header and its Summary's fields.
    pub page_meta: Density,
    /// The diff's line numbers.
    pub diff_numbers: DiffNumbers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rows {
    /// The title, then who, when and what it needs under it.
    TwoLine,
    /// The title with the rest at the right.
    OneLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Colour {
    /// Every state its colour.
    All,
    /// Colour only what needs action: changes requested, a conflict,
    /// failing CI, unresolved threads.
    Exceptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Neutral {
    Coloured,
    Dim,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CiMark {
    /// `✓ CI`
    Label,
    /// `✓`
    Glyph,
    /// Nothing while CI passes; `✗ CI` and `● CI` otherwise.
    HidePassing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dot {
    /// `●` open, `○` draft, `◆` merged, `✕` closed.
    Always,
    /// `○` for a draft only, the column kept so titles line up.
    Draft,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Figures {
    /// Added green, removed red.
    Coloured,
    Dim,
    /// The text's own colour.
    Plain,
    /// A five-cell bar: its length the size, on a log scale, split
    /// between added and removed.
    Bar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dates {
    /// "3h ago" for a month, then the date.
    Mixed,
    /// "3h", "2w", "4mo" everywhere.
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Updated {
    Status,
    /// Dim at the right of the filter line.
    Header,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Keys {
    /// As many hints as fit.
    Full,
    /// The four most important, then `? keys`.
    Short,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Density {
    /// A field per line under a label.
    Full,
    /// Fewer lines and no labels.
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiffNumbers {
    /// Green beside an added line, red beside a removed one.
    Coloured,
    Dim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    Current,
    Minimal,
    Dense,
    Exceptions,
}

impl Preset {
    pub const ALL: [Preset; 4] = [
        Preset::Current,
        Preset::Minimal,
        Preset::Dense,
        Preset::Exceptions,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Preset::Current => "current",
            Preset::Minimal => "minimal",
            Preset::Dense => "dense",
            Preset::Exceptions => "exceptions",
        }
    }

    pub fn design(self) -> Design {
        let current = Design {
            width: 100,
            rows: Rows::TwoLine,
            gap: true,
            colour: Colour::All,
            neutral: Neutral::Coloured,
            ci: CiMark::Label,
            dot: Dot::Always,
            lone_section: true,
            figures: Figures::Coloured,
            dates: Dates::Mixed,
            updated: Updated::Status,
            keys: Keys::Full,
            page_meta: Density::Full,
            diff_numbers: DiffNumbers::Coloured,
        };
        match self {
            Preset::Current => current,
            // leaf's restraint: no dots, glyphs for CI, grey figures, the
            // freshness up top and a short key line.
            Preset::Minimal => Design {
                width: 96,
                colour: Colour::Exceptions,
                neutral: Neutral::Dim,
                ci: CiMark::Glyph,
                dot: Dot::None,
                lone_section: false,
                figures: Figures::Dim,
                dates: Dates::Relative,
                updated: Updated::Header,
                keys: Keys::Short,
                page_meta: Density::Compact,
                diff_numbers: DiffNumbers::Dim,
                ..current
            },
            // Twice the rows on screen: one line each, no blank lines.
            Preset::Dense => Design {
                width: 88,
                rows: Rows::OneLine,
                gap: false,
                neutral: Neutral::Hidden,
                ci: CiMark::Glyph,
                dot: Dot::Draft,
                lone_section: false,
                dates: Dates::Relative,
                updated: Updated::Header,
                keys: Keys::Short,
                page_meta: Density::Compact,
                ..current
            },
            // Today's layout, with colour kept for what needs someone.
            Preset::Exceptions => Design {
                width: 96,
                colour: Colour::Exceptions,
                neutral: Neutral::Hidden,
                ci: CiMark::HidePassing,
                dot: Dot::Draft,
                lone_section: false,
                figures: Figures::Dim,
                dates: Dates::Relative,
                ..current
            },
        }
    }
}

impl std::str::FromStr for Preset {
    type Err = String;

    fn from_str(name: &str) -> Result<Preset, String> {
        Preset::ALL
            .into_iter()
            .find(|p| p.name() == name)
            .ok_or_else(|| {
                format!(
                    "no preset {name:?}; the presets are current, minimal, dense and exceptions"
                )
            })
    }
}

impl Default for Design {
    fn default() -> Design {
        SHIPPED.design()
    }
}

/// The narrowest and widest page column `ui.toml` may ask for.
const WIDTHS: std::ops::RangeInclusive<u16> = 40..=300;

impl Design {
    /// `base` with the keys of `overrides` (a `ui.toml`) laid over it. A
    /// key it doesn't know, or a value it can't take, is an error.
    pub fn over(base: Design, overrides: toml::Table) -> Result<Design, String> {
        let mut table = toml::Table::try_from(base).map_err(|err| err.to_string())?;
        table.extend(overrides);
        let design = Design::deserialize(toml::Value::Table(table))
            .map_err(|err| err.message().to_owned())?;
        if !WIDTHS.contains(&design.width) {
            return Err(format!(
                "width {} isn't between {} and {}",
                design.width,
                WIDTHS.start(),
                WIDTHS.end()
            ));
        }
        Ok(design)
    }

    /// `colour` where every state shows its colour, else grey: for what
    /// needs no one.
    pub fn calm(&self, colour: Color) -> Style {
        match self.colour {
            Colour::All => Style::new().fg(colour),
            Colour::Exceptions => Style::new().fg(Color::DarkGray),
        }
    }

    /// `colour` where every state shows its colour, else the text's own:
    /// for what matters but needs no action.
    pub fn plain(&self, colour: Color) -> Style {
        match self.colour {
            Colour::All => Style::new().fg(colour),
            Colour::Exceptions => Style::new(),
        }
    }

    /// How long ago `then` was.
    pub fn ago(&self, then: jiff::Timestamp, now: jiff::Timestamp) -> String {
        match self.dates {
            Dates::Mixed => crate::pulls::list::ago(then, now),
            Dates::Relative => short_ago(then, now),
        }
    }

    /// The `+12 −3` of a change, or its bar.
    pub fn size(&self, added: u32, removed: u32) -> Vec<ratatui::text::Span<'static>> {
        use ratatui::text::Span;
        let (plus, minus) = match self.figures {
            Figures::Coloured => (Style::new().fg(Color::Green), Style::new().fg(Color::Red)),
            Figures::Dim => (
                Style::new().fg(Color::DarkGray),
                Style::new().fg(Color::DarkGray),
            ),
            Figures::Plain => (Style::new(), Style::new()),
            Figures::Bar => return size_bar(added, removed),
        };
        vec![
            Span::styled(format!("+{added}"), plus),
            Span::raw(" "),
            Span::styled(format!("−{removed}"), minus),
        ]
    }
}

/// "now", "5m", "3h", "2d", "3w", "4mo", "2y".
pub fn short_ago(then: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let secs = (now.as_second() - then.as_second()).max(0);
    let (minute, hour, day) = (60, 3600, 86400);
    match secs {
        s if s < minute => "now".to_owned(),
        s if s < hour => format!("{}m", s / minute),
        s if s < day => format!("{}h", s / hour),
        s if s < 14 * day => format!("{}d", s / day),
        s if s < 60 * day => format!("{}w", s / (7 * day)),
        s if s < 365 * day => format!("{}mo", s / (30 * day)),
        s => format!("{}y", s / (365 * day)),
    }
}

/// Five cells: as many filled as the size has digits, split between
/// added (green) and removed (red) by their share.
fn size_bar(added: u32, removed: u32) -> Vec<ratatui::text::Span<'static>> {
    use ratatui::text::Span;
    const CELLS: usize = 5;
    let total = u64::from(added) + u64::from(removed);
    let filled = (total.checked_ilog10().map_or(0, |d| d as usize + 1)).min(CELLS);
    let green = (filled as u64 * u64::from(added) + total / 2)
        .checked_div(total)
        .unwrap_or(0) as usize;
    let red = filled - green;
    vec![
        Span::raw("━".repeat(green)).fg(Color::Green),
        Span::raw("━".repeat(red)).fg(Color::Red),
        Span::raw("─".repeat(CELLS - filled)).fg(Color::DarkGray),
    ]
}

/// `ui.toml`'s `preset`, if it names one, and its other keys, which
/// [`Design::over`] lays over a preset.
pub fn read_ui(text: &str) -> Result<(Option<Preset>, toml::Table), String> {
    let mut table: toml::Table = text
        .parse()
        .map_err(|err: toml::de::Error| match err.span() {
            Some(span) => format!(
                "line {}: {}",
                text[..span.start].lines().count().max(1),
                err.message()
            ),
            None => err.message().to_owned(),
        })?;
    let preset = table
        .remove("preset")
        .map(|value| Preset::deserialize(value).map_err(|err| format!("preset: {}", err.message())))
        .transpose()?;
    Ok((preset, table))
}

/// A `ui.toml` for `preset`: it names the preset, then lists every key
/// commented out at the preset's value, with what else it takes.
pub fn print_config(preset: Preset) -> String {
    let design = preset.design();
    let table = toml::Table::try_from(design).expect("a design is a table");
    let mut out = format!(
        "# HemLock's look, read by `hemlock dev preview` (it reloads on save).\n\
         # Keys 1-4 there pick a preset; uncomment a line below to override it.\n\n\
         preset = \"{}\"  # current, minimal, dense, exceptions\n",
        preset.name()
    );
    for (key, help) in KEYS {
        let value = table.get(*key).expect("every key is in the table");
        out.push_str(&format!("\n# {help}\n# {key} = {value}\n"));
    }
    out
}

/// Each key of [`Design`] and what it takes, for [`print_config`].
const KEYS: &[(&str, &str)] = &[
    (
        "width",
        "The page column's width in cells, gutter and margin included: 40 to 300.",
    ),
    (
        "rows",
        "\"two-line\": title, then the details under it; \"one-line\": all on one line.",
    ),
    ("gap", "A blank line after each row: true or false."),
    (
        "colour",
        "\"all\": every state its colour; \"exceptions\": colour only changes requested,\n# conflicts, failing CI and unresolved threads.",
    ),
    (
        "neutral",
        "\"review required\": \"coloured\", \"dim\" or \"hidden\".",
    ),
    (
        "ci",
        "\"label\" (✓ CI), \"glyph\" (✓) or \"hide-passing\" (✗ CI only when it fails or runs).",
    ),
    (
        "dot",
        "The state dot before a title: \"always\", \"draft\" (○ for drafts only) or \"none\".",
    ),
    (
        "lone-section",
        "The section header when there's only one section: true or false.",
    ),
    (
        "figures",
        "The +12 −3 size: \"coloured\", \"dim\", \"plain\" or \"bar\".",
    ),
    (
        "dates",
        "\"mixed\" (3h ago, then the date after a month) or \"relative\" (3h, 2w, 4mo).",
    ),
    (
        "updated",
        "Where \"updated 3m ago\" goes: \"status\" (the status line) or \"header\".",
    ),
    (
        "keys",
        "The key line: \"full\" (as many hints as fit) or \"short\" (four, then ? keys).",
    ),
    (
        "page-meta",
        "The PR page's header and fields: \"full\" or \"compact\".",
    ),
    (
        "diff-numbers",
        "The diff's line numbers: \"coloured\" or \"dim\".",
    ),
];

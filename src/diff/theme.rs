//! Colours. Text and markers use the terminal's 16-colour palette, so they
//! follow the Rex theme in light and dark. Only the added and removed line
//! tints need real colours: they blend the theme's green and red into the
//! real background. Inside Rex that comes from the Rex app's preferences;
//! elsewhere it's asked from the terminal (OSC 11) as the viewer starts.
//! Neither answering gets git's look instead: red and green text, with
//! changed words in reverse video.

use ratatui::style::{Color, Modifier, Style};
use std::sync::OnceLock;
use std::time::Duration;

use super::patch::Kind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Theme {
    tints: Option<Tints>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tints {
    removed: Color,
    added: Color,
    removed_word: Color,
    added_word: Color,
    cursor: Color,
    selected: Color,
}

/// How much of the theme colour goes into the background.
const LINE_TINT: f32 = 0.16;
const WORD_TINT: f32 = 0.38;
const CURSOR_TINT: f32 = 0.14;
/// leaf's focus tint: a selection is the theme's blue at 30%.
const SELECTED_TINT: f32 = 0.30;

/// Used when the terminal reports a background but not its palette.
const RED: Rgb = Rgb(0xcc, 0x66, 0x66);
const GREEN: Rgb = Rgb(0xb5, 0xbd, 0x68);
const BLUE: Rgb = Rgb(0x81, 0xa2, 0xbe);

/// A selection's background when the terminal's colours aren't known:
/// leaf's dark focus colour, which reads on light and dark alike.
pub const SELECTED_FALLBACK: Color = Color::Rgb(0x00, 0x5f, 0x87);

fn blend(bg: Rgb, colour: Rgb, amount: f32) -> Color {
    let mix = |b: u8, c: u8| (f32::from(b) + (f32::from(c) - f32::from(b)) * amount).round() as u8;
    Color::Rgb(
        mix(bg.0, colour.0),
        mix(bg.1, colour.1),
        mix(bg.2, colour.2),
    )
}

/// What the terminal said about its colours.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    pub background: Option<Rgb>,
    /// Palette entries 0-15, where answered.
    pub palette: [Option<Rgb>; 16],
}

impl Theme {
    pub fn from_answers(answers: &Answers) -> Theme {
        let Some(bg) = answers.background else {
            return Theme::default();
        };
        let ansi = |n: usize, fallback: Rgb| answers.palette[n].unwrap_or(fallback);
        let (red, green) = (ansi(1, RED), ansi(2, GREEN));
        Theme {
            tints: Some(Tints {
                removed: blend(bg, red, LINE_TINT),
                added: blend(bg, green, LINE_TINT),
                removed_word: blend(bg, red, WORD_TINT),
                added_word: blend(bg, green, WORD_TINT),
                cursor: blend(bg, ansi(4, BLUE), CURSOR_TINT),
                selected: blend(bg, ansi(4, BLUE), SELECTED_TINT),
            }),
        }
    }

    /// Whether line tints were worked out; without them changed lines are
    /// told apart by their text colour.
    pub fn has_tints(&self) -> bool {
        self.tints.is_some()
    }

    /// The colour of a changed line's marker and number.
    pub fn accent(kind: Kind) -> Color {
        match kind {
            Kind::Removed => Color::Red,
            Kind::Added => Color::Green,
            Kind::Context => Color::DarkGray,
        }
    }

    pub fn line(&self, kind: Kind) -> Style {
        match (kind, self.tints) {
            (Kind::Context, _) => Style::new(),
            (Kind::Removed, Some(t)) => Style::new().bg(t.removed),
            (Kind::Added, Some(t)) => Style::new().bg(t.added),
            (kind, None) => Style::new().fg(Theme::accent(kind)),
        }
    }

    pub fn word(&self, kind: Kind) -> Style {
        match (kind, self.tints) {
            (Kind::Context, _) => Style::new(),
            (Kind::Removed, Some(t)) => Style::new().bg(t.removed_word),
            (Kind::Added, Some(t)) => Style::new().bg(t.added_word),
            (kind, None) => Style::new()
                .fg(Theme::accent(kind))
                .add_modifier(Modifier::REVERSED),
        }
    }

    /// The row under the cursor, over its unchanged parts.
    pub fn cursor(&self) -> Style {
        match self.tints {
            Some(t) => Style::new().bg(t.cursor),
            None => Style::new(),
        }
    }

    /// A selected row, or the range `m` jumped to, over everything else
    /// it shows: tints, changed words and the cursor's wash.
    pub fn selected(&self) -> Style {
        Style::new().bg(self.tints.map_or(SELECTED_FALLBACK, |t| t.selected))
    }
}

static DETECTED: OnceLock<Theme> = OnceLock::new();

/// Reads Rex's theme, else asks the terminal, once, before the viewer
/// takes the terminal over. Later calls get the first answer.
pub fn detect() -> Theme {
    *DETECTED.get_or_init(|| {
        Theme::from_answers(&rex_answers().unwrap_or_else(|| query(Duration::from_millis(150))))
    })
}

/// The detected theme. A viewer that didn't detect one, such as `hl pr`
/// opening a diff over its control socket, reads Rex's theme now: the
/// terminal can't be asked while the viewer reads its keys.
pub fn current() -> Theme {
    *DETECTED.get_or_init(|| Theme::from_answers(&rex_answers().unwrap_or_default()))
}

fn rex_answers() -> Option<Answers> {
    let theme = crate::rex::theme::active()?;
    let rgb = |[r, g, b]: [u8; 3]| Rgb(r, g, b);
    Some(Answers {
        background: Some(rgb(theme.background)),
        palette: theme.ansi.map(|c| c.map(rgb)),
    })
}

/// Asks the background (OSC 11) and the palette entries the tints use
/// (OSC 4), then the device attributes (DA1), which every terminal answers,
/// so a terminal that ignores the colour questions costs one round trip.
#[cfg(unix)]
fn query(timeout: Duration) -> Answers {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    let Ok(mut tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return Answers::default();
    };
    let fd = tty.as_raw_fd();
    // SAFETY: termios is plain data, filled by tcgetattr before use.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
        return Answers::default();
    }
    let mut raw = saved;
    unsafe { libc::cfmakeraw(&mut raw) };
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
        return Answers::default();
    }
    let mut reply = Vec::new();
    if tty
        .write_all(b"\x1b]11;?\x1b\\\x1b]4;1;?\x1b\\\x1b]4;2;?\x1b\\\x1b]4;3;?\x1b\\\x1b]4;4;?\x1b\\\x1b[c")
        .is_ok()
    {
        let deadline = std::time::Instant::now() + timeout;
        let mut buf = [0u8; 512];
        while !answered(&reply) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
            if unsafe { libc::poll(&mut poll, 1, ms) } <= 0 {
                break;
            }
            match tty.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => reply.extend_from_slice(&buf[..n]),
            }
        }
    }
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    parse_answers(&String::from_utf8_lossy(&reply))
}

#[cfg(not(unix))]
fn query(_: Duration) -> Answers {
    Answers::default()
}

/// The DA1 answer (`ESC [ ? … c`) comes last.
fn answered(reply: &[u8]) -> bool {
    let text = String::from_utf8_lossy(reply);
    text.rfind("\x1b[?")
        .is_some_and(|at| text[at..].contains('c'))
}

/// Picks the colours out of the terminal's replies, such as
/// `ESC ] 11 ; rgb:1d1d/1f1f/2121 ESC \`.
pub fn parse_answers(reply: &str) -> Answers {
    let mut answers = Answers::default();
    for part in reply.split("\x1b]").skip(1) {
        let body = part.split(['\x07', '\x1b']).next().unwrap_or_default();
        if let Some(colour) = body.strip_prefix("11;") {
            answers.background = parse_rgb(colour);
        } else if let Some(entry) = body.strip_prefix("4;")
            && let Some((n, colour)) = entry.split_once(';')
            && let Ok(n) = n.parse::<usize>()
            && n < 16
        {
            answers.palette[n] = parse_rgb(colour);
        }
    }
    answers
}

/// `rgb:RRRR/GGGG/BBBB`, with 1 to 4 hex digits a channel.
fn parse_rgb(text: &str) -> Option<Rgb> {
    let channels = text.strip_prefix("rgb:")?;
    let mut out = [0u8; 3];
    let mut parts = channels.split('/');
    for slot in &mut out {
        let hex = parts.next()?;
        if hex.is_empty() || hex.len() > 4 {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let max = (1u32 << (4 * hex.len() as u32)) - 1;
        *slot = ((value * 255 + max / 2) / max) as u8;
    }
    Some(Rgb(out[0], out[1], out[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_background_and_palette_from_terminal_replies() {
        let reply = "\x1b]11;rgb:1d1d/1f1f/2121\x1b\\\x1b]4;1;rgb:cccc/6666/6666\x07\x1b]4;2;rgb:b5/bd/68\x07\x1b[?62;22c";
        let answers = parse_answers(reply);
        assert_eq!(answers.background, Some(Rgb(0x1d, 0x1f, 0x21)));
        assert_eq!(answers.palette[1], Some(Rgb(0xcc, 0x66, 0x66)));
        assert_eq!(answers.palette[2], Some(Rgb(0xb5, 0xbd, 0x68)));
        assert_eq!(answers.palette[3], None);
        assert!(answered(reply.as_bytes()));
        assert!(!answered(b"\x1b]11;rgb:0/0/0\x07"));
    }

    #[test]
    fn tints_blend_the_theme_colours_into_the_background() {
        let mut answers = Answers {
            background: Some(Rgb(0, 0, 0)),
            ..Answers::default()
        };
        answers.palette[1] = Some(Rgb(200, 100, 0));
        let theme = Theme::from_answers(&answers);
        assert_eq!(
            theme.line(Kind::Removed),
            Style::new().bg(Color::Rgb(32, 16, 0))
        );
        assert_eq!(
            theme.word(Kind::Removed),
            Style::new().bg(Color::Rgb(76, 38, 0))
        );

        let light = Theme::from_answers(&Answers {
            background: Some(Rgb(255, 255, 255)),
            ..answers.clone()
        });
        let Some(Color::Rgb(r, g, b)) = light.line(Kind::Removed).bg else {
            panic!()
        };
        assert!(
            r > g && g > b && b < 255 && r > 240,
            "a light red: {r} {g} {b}"
        );
    }

    #[test]
    fn without_a_background_it_falls_back_to_gits_colours() {
        let theme = Theme::from_answers(&parse_answers("\x1b]4;1;rgb:cc/66/66\x07\x1b[?62c"));
        assert_eq!(theme, Theme::default());
        assert_eq!(theme.line(Kind::Added), Style::new().fg(Color::Green));
        assert_eq!(
            theme.word(Kind::Removed),
            Style::new().fg(Color::Red).add_modifier(Modifier::REVERSED)
        );
        assert_eq!(theme.line(Kind::Context), Style::new());
    }
}

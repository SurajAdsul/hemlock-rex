//! What an ask sends, a comment carries to an agent and a copy puts on the
//! clipboard: where the lines are, the real hunks around them, then the
//! question. One text for all three, so the agent always sees the diff as
//! the reviewer did.
//!
//! A range of lines runs as the diff reads with every fold open: from one
//! end to the other, through each hunk it crosses and the unchanged lines
//! between them, so every line selected is in what's sent.

use super::blobs::Contents;
use super::comments::{Comment, CommentId, LineNo, Quoted, Review, Side, State, Target};
use super::layout::{Placed, span};
use super::patch::{FileDiff, Hunk, Kind, Status};
use crate::agent::deliver::Outcome;
use crate::view::app::Effect;
use std::path::Path;

/// Lines of the hunk kept on each side of the asked ones, as leaf does.
pub const AROUND: usize = 8;

/// The most lines an ask or a comment quotes, the lines around the asked
/// ones included. What a comment keeps has no such cap.
pub const MAX_QUOTED_LINES: usize = 200;

/// The line that ends a quote cut at [`MAX_QUOTED_LINES`], `left_out` of
/// its lines not quoted.
pub fn cut_note(left_out: usize) -> String {
    let lines = if left_out == 1 {
        "line isn't".to_owned()
    } else {
        format!("{left_out} lines aren't")
    };
    format!("… cut here: the last {lines} quoted")
}

/// A line of a file as the diff reads with every fold open: one of a
/// hunk's, or an unchanged line between hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen<'a> {
    /// The hunk it's in; `None` for a fold's line.
    pub hunk: Option<usize>,
    pub kind: Kind,
    /// Its old and new line numbers. An added line has no old one, so this
    /// is the old line after it; a removed line's new one likewise.
    pub old: u32,
    pub new: u32,
    /// `None` for a fold's line while the file's contents load, or past
    /// their end.
    pub text: Option<&'a str>,
    pub no_eol: bool,
}

impl Seen<'_> {
    /// Its number on `side`, if it has one there.
    pub fn no(&self, side: Side) -> Option<u32> {
        match (side, self.kind) {
            (Side::Old, Kind::Added) | (Side::New, Kind::Removed) => None,
            (Side::Old, _) => Some(self.old),
            (Side::New, _) => Some(self.new),
        }
    }
}

/// Where a line sits in its file as the diff reads with every fold open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    /// Line `i` of hunk `k`.
    Hunk { k: usize, i: usize },
    /// In the unchanged run before hunk `k` (after the last when `k` is the
    /// hunk count), at old line `old` and new line `new`.
    Fold { k: usize, old: u32, new: u32 },
}

impl At {
    /// The section it's in (fold `k` is `2k`, hunk `k` is `2k + 1`), and
    /// how far into it.
    fn order(self) -> (usize, u32) {
        match self {
            At::Fold { k, new, .. } => (2 * k, new),
            At::Hunk { k, i } => (2 * k + 1, u32::try_from(i).unwrap_or(u32::MAX)),
        }
    }
}

/// The hunk of `file` that holds line `no` of `side`; `None` for a line
/// outside every hunk, such as one of an opened fold.
pub fn hunk_of(file: &FileDiff, side: Side, no: u32) -> Option<usize> {
    file.hunks()
        .iter()
        .position(|hunk| index_in(hunk, side, no).is_some())
}

fn index_in(hunk: &Hunk, side: Side, no: u32) -> Option<usize> {
    hunk.lines.iter().position(|line| {
        let at = match side {
            Side::Old => line.old_no,
            Side::New => line.new_no,
        };
        at == Some(no)
    })
}

/// The unchanged run before hunk `k` of `hunks`: its first old and new
/// line, and its length, `None` after the last hunk, where it runs to the
/// file's end.
fn fold(hunks: &[Hunk], k: usize) -> (u32, u32, Option<u32>) {
    let (old, new) = match k.checked_sub(1).and_then(|j| hunks.get(j)) {
        Some(h) => (
            span(h.old_start, h.old_len).1,
            span(h.new_start, h.new_len).1,
        ),
        None => (1, 1),
    };
    let len = hunks
        .get(k)
        .map(|h| span(h.old_start, h.old_len).0.saturating_sub(old));
    (old, new, len)
}

/// Where line `no` of `side` sits in `file`; `None` when the diff shows no
/// such line: a file without hunks, or past a new or deleted file's one.
fn at(file: &FileDiff, side: Side, no: u32) -> Option<At> {
    let hunks = file.hunks();
    if let Some(k) = hunk_of(file, side, no) {
        return Some(At::Hunk {
            k,
            i: index_in(&hunks[k], side, no)?,
        });
    }
    if hunks.is_empty() || matches!(file.status, Status::Added | Status::Deleted) {
        return None;
    }
    (0..=hunks.len()).find_map(|k| {
        let (old, new, len) = fold(hunks, k);
        let first = match side {
            Side::Old => old,
            Side::New => new,
        };
        let d = no.checked_sub(first)?;
        len.is_none_or(|len| d < len).then_some(At::Fold {
            k,
            old: old + d,
            new: new + d,
        })
    })
}

/// Hunk `k`'s lines, numbered.
fn hunk_lines(hunk: &Hunk, k: usize) -> impl Iterator<Item = Seen<'_>> {
    let (mut old, mut new) = (
        span(hunk.old_start, hunk.old_len).0,
        span(hunk.new_start, hunk.new_len).0,
    );
    hunk.lines.iter().map(move |line| {
        let seen = Seen {
            hunk: Some(k),
            kind: line.kind,
            old: line.old_no.unwrap_or(old),
            new: line.new_no.unwrap_or(new),
            text: Some(&line.text),
            no_eol: line.no_eol,
        };
        old = seen.old + u32::from(line.kind != Kind::Added);
        new = seen.new + u32::from(line.kind != Kind::Removed);
        seen
    })
}

/// Every line of `file` from `start` to `end`, either way round, in order:
/// the lines of each hunk crossed, and between hunks the unchanged lines,
/// with their text from `contents` when it's loaded. `None` when either
/// end isn't a line the diff shows.
pub fn between<'a>(
    file: &'a FileDiff,
    contents: &'a Contents,
    start: LineNo,
    end: LineNo,
) -> Option<Vec<Seen<'a>>> {
    let (a, b) = (at(file, start.side, start.no)?, at(file, end.side, end.no)?);
    let (lo, hi) = if a.order() <= b.order() {
        (a, b)
    } else {
        (b, a)
    };
    let hunks = file.hunks();
    fn line(side: &Option<Vec<String>>, no: u32) -> Option<&str> {
        side.as_ref()?
            .get(no.checked_sub(1)? as usize)
            .map(String::as_str)
    }
    let text = |old: u32, new: u32| line(&contents.new, new).or_else(|| line(&contents.old, old));
    let mut out = Vec::new();
    let (first, last) = (lo.order().0, hi.order().0);
    for section in first..=last {
        let k = section / 2;
        if section % 2 == 0 {
            let (old, new, len) = fold(hunks, k);
            let from = match lo {
                At::Fold { new: at, .. } if section == first => at - new,
                _ => 0,
            };
            let to = match hi {
                At::Fold { new: at, .. } if section == last => at - new + 1,
                _ => len?,
            };
            out.extend((from..to).map(|d| Seen {
                hunk: None,
                kind: Kind::Context,
                old: old + d,
                new: new + d,
                text: text(old + d, new + d),
                no_eol: false,
            }));
        } else {
            let from = match lo {
                At::Hunk { i, .. } if section == first => i,
                _ => 0,
            };
            let to = match hi {
                At::Hunk { i, .. } if section == last => i + 1,
                _ => hunks[k].lines.len(),
            };
            out.extend(hunk_lines(&hunks[k], k).skip(from).take(to - from));
        }
    }
    Some(out)
}

/// Each of `seen`, the lines from `start` to `end`, once for each of
/// `start`'s and `end`'s sides it has a number on, with that number.
fn numbered<'a, 'b>(
    seen: &'b [Seen<'a>],
    start: LineNo,
    end: LineNo,
) -> impl Iterator<Item = (Side, u32, &'b Seen<'a>)> {
    let sides = if end.side == start.side {
        vec![start.side]
    } else {
        vec![start.side, end.side]
    };
    seen.iter().flat_map(move |line| {
        sides
            .clone()
            .into_iter()
            .filter_map(move |side| Some((side, line.no(side)?, line)))
    })
}

/// `seen`, the lines from `start` to `end`, as a comment on them keeps
/// them: each line numbered on `start`'s or `end`'s side, with its number
/// there. A fold's line that isn't loaded is left out.
fn quote(seen: &[Seen], start: LineNo, end: LineNo) -> Vec<Quoted> {
    numbered(seen, start, end)
        .filter_map(|(side, no, line)| {
            Some(Quoted {
                side,
                no,
                text: line.text?.to_owned(),
                kind: line.kind,
            })
        })
        .collect()
}

/// The lines from `start` to `end` of `file` as the diff shows them now,
/// those outside the hunks from `contents` when they're loaded: what a
/// comment on them is checked against. Empty when the diff shows no such
/// lines.
pub fn shown(file: &FileDiff, contents: &Contents, start: LineNo, end: LineNo) -> Vec<Quoted> {
    between(file, contents, start, end).map_or_else(Vec::new, |seen| quote(&seen, start, end))
}

/// Where a comment on `start..=end` of a diff's file posts on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchored {
    /// GitHub takes only lines in the diff's hunks (422, "could not be
    /// resolved", hemlock-sandbox#41), so an end outside them moves in to
    /// the nearest line of the range in one.
    pub start: LineNo,
    pub end: LineNo,
    /// Where the last hunk's lines start, when the range is over more than
    /// one: GitHub shows only those under the comment.
    pub last_hunk: Option<LineNo>,
}

/// Where a comment on `start..=end` of `file` posts; `None` when no line
/// of the range is in a hunk.
pub fn anchored(file: &FileDiff, start: LineNo, end: LineNo) -> Option<Anchored> {
    let none = Contents::default();
    let seen = between(file, &none, start, end)?;
    let inside: Vec<&Seen> = seen.iter().filter(|line| line.hunk.is_some()).collect();
    let (first, last) = (*inside.first()?, *inside.last()?);
    // A changed line has its one side; an unchanged one keeps the end's.
    let at = |line: &Seen, side: Side| {
        let side = match line.kind {
            Kind::Removed => Side::Old,
            Kind::Added => Side::New,
            Kind::Context => side,
        };
        Some(LineNo {
            side,
            no: line.no(side)?,
        })
    };
    let inward = |end: LineNo, line: &Seen| match hunk_of(file, end.side, end.no) {
        Some(_) => Some(end),
        None => at(line, end.side),
    };
    let last_hunk = match inside.iter().find(|line| line.hunk == last.hunk) {
        Some(line) if first.hunk != last.hunk => Some(at(line, end.side)?),
        _ => None,
    };
    Some(Anchored {
        start: inward(start, first)?,
        end: inward(end, last)?,
        last_hunk,
    })
}

/// Whether `there`, another diff of the same file read from its patch
/// alone (a PR's), shows lines `start..=end` as `shown` has them: both
/// ends in its hunks, each of its lines between them the same in `shown`,
/// and each changed line of `shown` in its hunks. Its patch has no text
/// for the lines outside its hunks, which are unchanged there.
pub fn agrees(there: &FileDiff, start: LineNo, end: LineNo, shown: &[Quoted]) -> bool {
    if hunk_of(there, start.side, start.no).is_none() || hunk_of(there, end.side, end.no).is_none()
    {
        return false;
    }
    let none = Contents::default();
    let Some(seen) = between(there, &none, start, end) else {
        return false;
    };
    let inside: Vec<Seen> = seen
        .into_iter()
        .filter(|line| line.hunk.is_some())
        .collect();
    let theirs = quote(&inside, start, end);
    theirs.iter().all(|line| shown.contains(line))
        && shown
            .iter()
            .all(|line| line.kind == Kind::Context || theirs.contains(line))
}

/// The lines a new comment from `start` to `end` keeps: every line from
/// one to the other in a hunk, and every one between hunks whose text
/// `contents` has. `None` when it can keep none.
pub fn kept(
    file: &FileDiff,
    contents: &Contents,
    start: LineNo,
    end: LineNo,
) -> Option<Vec<Quoted>> {
    let lines = quote(&between(file, contents, start, end)?, start, end);
    (!lines.is_empty()).then_some(lines)
}

/// Where `comment` stands against `file` now, `contents` its full text,
/// as [`stands`] has it. A comment that kept no lines can't tell, so it's
/// on.
pub fn placed(file: &FileDiff, contents: &Contents, comment: &Comment) -> Placed {
    match (&comment.target, &comment.lines) {
        (Target::Line { start, end, .. }, Some(lines)) => {
            stands(file, contents, *start, *end, lines)
        }
        _ => Placed::On,
    }
}

/// Where a comment on `start..=end` that kept `kept` stands against `file`
/// now: on the code it was written on, on other code (some of its lines
/// are in a hunk, reading otherwise), or gone (they're all outside the
/// hunks and read otherwise, or aren't there). Only the lines known both
/// then and now are compared: a line between hunks that wasn't loaded
/// then, or isn't now, can't tell. A line in a hunk now that wasn't kept
/// counts as reading otherwise, since what it read then isn't known.
pub fn stands(
    file: &FileDiff,
    contents: &Contents,
    start: LineNo,
    end: LineNo,
    kept: &[Quoted],
) -> Placed {
    let loaded = contents.old.is_some() || contents.new.is_some();
    let Some(seen) = between(file, contents, start, end) else {
        return if loaded { Placed::Gone } else { Placed::On };
    };
    let now: Vec<_> = numbered(&seen, start, end).collect();
    let gone = kept.iter().any(|was| {
        !now.iter()
            .any(|(side, no, _)| *side == was.side && *no == was.no)
    });
    let differs = now.iter().any(|(side, no, line)| {
        match (
            kept.iter().find(|was| was.side == *side && was.no == *no),
            line.text,
        ) {
            (Some(was), Some(text)) => was.text != text || was.kind != line.kind,
            // A line with no text yet is unchanged code: a kept change
            // there was undone.
            (Some(was), None) => was.kind != line.kind,
            (None, _) => line.hunk.is_some(),
        }
    });
    match (gone || differs, seen.iter().any(|line| line.hunk.is_some())) {
        (false, _) => Placed::On,
        (true, true) => Placed::Moved,
        (true, false) => Placed::Gone,
    }
}

/// The code an ask about `start..=end` quotes, as patch text: every line
/// from one to the other, and up to [`AROUND`] more of their hunks either
/// side. The unchanged lines between hunks come from `contents`, making
/// one hunk; while they load, each part shown is a hunk of its own. Past
/// [`MAX_QUOTED_LINES`] lines it's cut, and says how many were left out.
/// `None` when no line can be quoted.
pub fn code(file: &FileDiff, contents: &Contents, start: LineNo, end: LineNo) -> Option<String> {
    let mut seen = between(file, contents, start, end)?;
    let hunks = file.hunks();
    let around = |line: &Seen| -> Vec<Seen> {
        match line.hunk {
            Some(k) => hunk_lines(&hunks[k], k).collect(),
            None => Vec::new(),
        }
    };
    let first = *seen.first()?;
    let lines = around(&first);
    let i = lines.iter().position(|l| *l == first).unwrap_or(0);
    let before = lines[i.saturating_sub(AROUND)..i].to_vec();
    let last = *seen.last()?;
    let lines = around(&last);
    let after = match lines.iter().position(|l| *l == last) {
        Some(j) => lines[j + 1..(j + 1 + AROUND).min(lines.len())].to_vec(),
        None => Vec::new(),
    };
    // The cap counts every line quoted, those around the asked ones too;
    // lines whose text hasn't loaded aren't quoted, so they don't count.
    let quoted = |lines: &[Seen]| lines.iter().filter(|l| l.text.is_some()).count();
    let room = MAX_QUOTED_LINES.saturating_sub(before.len());
    let cut = seen
        .iter()
        .scan(0, |n, line| {
            *n += usize::from(line.text.is_some());
            Some(*n)
        })
        .position(|n| n > room)
        .unwrap_or(seen.len());
    let left_out = quoted(&seen[cut..]);
    seen.truncate(cut);
    let room = room - quoted(&seen);
    let after = after.into_iter().take(room).collect::<Vec<_>>();
    let all: Vec<Seen> = before.into_iter().chain(seen).chain(after).collect();
    let mut parts: Vec<String> = all
        .split(|line| line.text.is_none())
        .filter(|run| !run.is_empty())
        .map(|run| patch_text(run, hunks))
        .collect();
    if parts.is_empty() {
        return None;
    }
    if left_out > 0 {
        parts.push(cut_note(left_out));
    }
    Some(parts.join("\n"))
}

/// `run`, lines in order that all have their text, as one hunk of patch
/// text under its `@@` header.
fn patch_text(run: &[Seen], hunks: &[Hunk]) -> String {
    let count = |kind: Kind| run.iter().filter(|line| line.kind != kind).count();
    let (old_len, new_len) = (count(Kind::Added), count(Kind::Removed));
    // A side with no lines starts at the line before, as git writes it.
    let start = |at: u32, len: usize| if len == 0 { at.saturating_sub(1) } else { at };
    let scope = run[0].hunk.map_or("", |k| hunks[k].context.as_str());
    let mut out = header(
        (start(run[0].old, old_len), old_len),
        (start(run[0].new, new_len), new_len),
        scope,
    );
    for line in run {
        let mark = match line.kind {
            Kind::Context => ' ',
            Kind::Removed => '-',
            Kind::Added => '+',
        };
        out.push('\n');
        out.push(mark);
        out.push_str(line.text.unwrap_or_default());
        if line.no_eol {
            out.push_str("\n\\ No newline at end of file");
        }
    }
    out
}

/// `@@ -7,5 +7,9 @@ fn add() {`, with git's count left off a one-line side.
fn header(old: (u32, usize), new: (u32, usize), scope: &str) -> String {
    let side = |(start, len): (u32, usize)| {
        if len == 1 {
            start.to_string()
        } else {
            format!("{start},{len}")
        }
    };
    let mut out = format!("@@ -{} +{} @@", side(old), side(new));
    if !scope.is_empty() {
        out.push(' ');
        out.push_str(scope);
    }
    out
}

/// What a line range is called in an ask: `src/app.rs lines 10-12 (new
/// side)`, or from a removed line to an added one, `src/app.rs old line
/// 10 to new line 11`. A renamed file names its old path too.
pub fn title(file: &FileDiff, target: &Target) -> Option<String> {
    let Target::Line {
        file: path,
        start,
        end,
    } = target
    else {
        return None;
    };
    let name = |side| match side {
        Side::Old => "old",
        Side::New => "new",
    };
    let lines = if start == end {
        format!("line {} ({} side)", start.no, name(end.side))
    } else if start.side == end.side {
        format!("lines {}-{} ({} side)", start.no, end.no, name(end.side))
    } else {
        format!(
            "{} line {} to {} line {}",
            name(start.side),
            start.no,
            name(end.side),
            end.no
        )
    };
    let renamed = match (&file.status, &file.old_path) {
        (Status::Renamed { .. } | Status::Copied { .. }, Some(old)) if old != path => {
            format!(" (renamed from {old})")
        }
        _ => String::new(),
    };
    Some(format!("{path}{renamed} {lines}"))
}

/// The whole text: `heading` (where the lines are and where the diff comes
/// from), the scope they sit in, the hunk around them (or, for lines outside
/// every hunk, the lines themselves; nothing for a note on a file or the
/// change), then `body` when there is one.
pub fn payload(heading: &str, scope: Option<&str>, code: Option<&str>, body: &str) -> String {
    let mut out = heading.to_owned();
    if let Some(scope) = scope {
        out.push_str(&format!(", in {}", crate::agent::code_span(scope)));
    }
    out.push(':');
    if let Some(code) = code {
        out.push_str("\n\n");
        out.push_str(&crate::agent::fence_tagged("diff", code));
    }
    let body = body.trim();
    if !body.is_empty() {
        out.push_str("\n\n");
        out.push_str(body);
    }
    out.push('\n');
    out
}

/// Records where comments `ids` of the review `key` went in that review's
/// file under `state`, and says so, naming `what` went when it's more than
/// one comment (a review). Sent, or handed to an agent started for them,
/// they're "sent to agent"; otherwise they stay drafts and `text` is
/// copied, so nothing written is lost. A picker closed on purpose copies
/// nothing: the clipboard keeps what the user put there.
pub fn record(
    state: &Path,
    key: &str,
    ids: &[CommentId],
    what: &str,
    text: &str,
    result: &Result<Outcome, String>,
) -> Vec<Effect> {
    let kept = if what.is_empty() {
        "the comment kept as a draft"
    } else {
        "the notes kept as drafts"
    };
    let said = |line: String| {
        if what.is_empty() {
            line
        } else {
            format!("{what}: {line}")
        }
    };
    let copied = |why: String| {
        vec![
            Effect::Copy {
                text: text.to_owned(),
                what: "the text".to_owned(),
            },
            Effect::Warn(format!("{why}; the text is copied and {kept}")),
        ]
    };
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(err) => return copied(format!("Couldn't send it: {err}")),
    };
    match outcome {
        Outcome::Sent(_) | Outcome::Started { .. } => {
            let saved = Review::load(state, key).and_then(|mut review| {
                for id in ids {
                    review.set_state(*id, State::Agent);
                }
                review.save(state)
            });
            let mut effects = vec![Effect::Say(said(outcome.line()))];
            if let Err(err) = saved {
                effects.push(Effect::Warn(format!(
                    "{}, but couldn't record it ({err:#})",
                    outcome.line()
                )));
            }
            effects
        }
        Outcome::Copied(_) => vec![Effect::Warn(format!("{}; {kept}", outcome.line()))],
        Outcome::Cancelled => vec![Effect::Say(said(format!("Not sent; {kept}")))],
        Outcome::Waiting(..) | Outcome::Gone(_) | Outcome::Unsent(..) => copied(outcome.line()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::patch;

    const PATCH: &str = "diff --git a/src/main.rs b/src/main.rs\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -10,3 +10,4 @@ fn main() {\n let a = 1;\n-let b = 2;\n+let b = 3;\n+let c = 4;\n }\n";

    fn new(no: u32) -> LineNo {
        LineNo {
            side: Side::New,
            no,
        }
    }

    fn old(no: u32) -> LineNo {
        LineNo {
            side: Side::Old,
            no,
        }
    }

    #[test]
    fn the_payload_quotes_the_range_and_fences_the_hunk() {
        let diff = patch::parse(PATCH).unwrap();
        let file = &diff.files[0];
        let code = code(file, &Contents::default(), new(11), new(12)).unwrap();
        let target = Target::Line {
            file: "src/main.rs".into(),
            start: new(11),
            end: new(12),
        };
        let heading = title(file, &target).unwrap();
        assert_eq!(
            payload(&heading, None, Some(&code), " both new \n"),
            "src/main.rs lines 11-12 (new side):\n\n```diff\n@@ -10,3 +10,4 @@ fn main() {\n let a = 1;\n-let b = 2;\n+let b = 3;\n+let c = 4;\n }\n```\n\nboth new\n"
        );
    }

    #[test]
    fn a_scope_with_backticks_in_it_reads_back_whole_as_inline_code() {
        use pulldown_cmark::{Event, Parser};
        for scope in ["fn plain()", "## Run `hl diff`", "`tick` and ``two``"] {
            let text = payload("src/a.md line 3 (new side)", Some(scope), None, "");
            let code: Vec<String> = Parser::new(&text)
                .filter_map(|event| match event {
                    Event::Code(code) => Some(code.into_string()),
                    _ => None,
                })
                .collect();
            assert_eq!(code, [scope], "{text}");
        }
    }

    #[test]
    fn the_hunk_is_cut_eight_lines_either_side_and_never_leaves_its_hunk() {
        let mut text =
            String::from("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,30 +1,30 @@\n");
        for n in 1..=30 {
            if n == 15 {
                text.push_str("-old 15\n+new 15\n");
            } else {
                text.push_str(&format!(" line {n}\n"));
            }
        }
        text.push_str("@@ -50,2 +50,2 @@ fn later() {\n-x\n+y\n z\n");
        let diff = patch::parse(&text).unwrap();
        let file = &diff.files[0];
        let none = Contents::default();
        let quoted = code(file, &none, old(15), new(15)).unwrap();
        let lines: Vec<&str> = quoted.lines().collect();
        assert_eq!(
            lines[0], "@@ -7,17 +7,17 @@",
            "the header counts the lines quoted"
        );
        assert_eq!(lines[1], " line 7");
        assert_eq!(lines.last(), Some(&" line 23"));
        assert_eq!(lines.len(), 1 + 8 + 2 + 8);

        let quoted = code(file, &none, old(50), new(51)).unwrap();
        assert_eq!(quoted, "@@ -50,2 +50,2 @@ fn later() {\n-x\n+y\n z");
        assert_eq!(hunk_of(file, Side::New, 40), None);
        assert_eq!(
            code(file, &none, new(40), new(40)),
            None,
            "a fold's line, not loaded"
        );
    }

    #[test]
    fn a_comment_outside_the_hunks_stands_on_its_lines_until_they_read_otherwise() {
        let diff = patch::parse(PATCH).unwrap();
        let file = &diff.files[0];
        let contents = |line_3: &str| Contents {
            old: None,
            new: Some(vec!["one".into(), "two".into(), line_3.into()]),
        };
        let lines = kept(file, &contents("three"), new(3), new(3));
        assert_eq!(
            lines,
            Some(vec![Quoted {
                side: Side::New,
                no: 3,
                text: "three".into(),
                kind: Kind::Context,
            }])
        );
        let target = Target::Line {
            file: "src/main.rs".into(),
            start: new(3),
            end: new(3),
        };
        let mut review = Review::default();
        let id = review.add(target, lines, "b".into(), jiff::Timestamp::UNIX_EPOCH);
        let comment = review.get(id).unwrap().clone();
        assert_eq!(placed(file, &contents("three"), &comment), Placed::On);
        assert_eq!(placed(file, &contents("THREE"), &comment), Placed::Gone);
        assert_eq!(
            placed(file, &Contents::default(), &comment),
            Placed::On,
            "contents still loading can't tell"
        );
    }

    /// Two hunks with three unchanged lines, 6 to 8, between them.
    const TWO_HUNKS: &str = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n\
        @@ -3,3 +3,3 @@ fn one() {\n three\n-let retries = 3;\n+let retries = 5;\n five\n\
        @@ -9,2 +9,3 @@ fn two() {\n nine\n+inserted\n ten\n";

    /// The new file of `TWO_HUNKS`, with `six` as line 6.
    fn two_hunks_contents(six: &str) -> Contents {
        let mut new: Vec<String> = [
            "one",
            "two",
            "three",
            "let retries = 5;",
            "five",
            six,
            "seven",
            "eight",
            "nine",
            "inserted",
            "ten",
        ]
        .map(str::to_owned)
        .to_vec();
        new.push("eleven".into());
        Contents {
            old: None,
            new: Some(new),
        }
    }

    #[test]
    fn a_range_over_two_hunks_is_one_hunk_with_the_lines_between_once_theyre_loaded() {
        let diff = patch::parse(TWO_HUNKS).unwrap();
        let file = &diff.files[0];
        let loaded = code(file, &two_hunks_contents("six"), new(4), new(10)).unwrap();
        assert_eq!(
            loaded,
            "@@ -3,8 +3,9 @@ fn one() {\n three\n-let retries = 3;\n+let retries = 5;\n five\n six\n seven\n eight\n nine\n+inserted\n ten"
        );
        let loading = code(file, &Contents::default(), new(4), new(10)).unwrap();
        assert_eq!(
            loading,
            "@@ -3,3 +3,3 @@ fn one() {\n three\n-let retries = 3;\n+let retries = 5;\n five\n@@ -9,2 +9,3 @@ fn two() {\n nine\n+inserted\n ten",
            "each hunk's part, whole, while the lines between load"
        );
    }

    #[test]
    fn a_range_posts_from_its_first_line_in_a_hunk_to_its_last() {
        let diff = patch::parse(TWO_HUNKS).unwrap();
        let file = &diff.files[0];
        assert_eq!(
            anchored(file, new(4), new(10)),
            Some(Anchored {
                start: new(4),
                end: new(10),
                last_hunk: Some(new(9)),
            }),
            "both ends in hunks: the whole range; GitHub shows the last hunk's lines"
        );
        assert_eq!(
            anchored(file, new(7), new(10)),
            Some(Anchored {
                start: new(9),
                end: new(10),
                last_hunk: None,
            }),
            "a start in the fold moves down to the next hunk"
        );
        assert_eq!(
            anchored(file, old(4), new(7)),
            Some(Anchored {
                start: old(4),
                end: new(5),
                last_hunk: None,
            }),
            "an end in the fold moves up to the hunk before"
        );
        assert_eq!(anchored(file, new(6), new(8)), None, "all in the fold");
    }

    #[test]
    fn another_diff_agrees_when_its_hunks_read_the_same_and_it_has_every_change() {
        let diff = patch::parse(TWO_HUNKS).unwrap();
        let file = &diff.files[0];
        let lines = shown(file, &two_hunks_contents("six"), new(4), new(10));
        assert!(agrees(file, new(4), new(10), &lines));
        let mut changed_between = lines.clone();
        changed_between[3].kind = Kind::Added;
        assert!(
            !agrees(file, new(4), new(10), &changed_between),
            "a change the other diff has as unchanged: {:?}",
            changed_between[3]
        );
        let mut other_text = lines.clone();
        other_text.last_mut().unwrap().text = "TEN".into();
        assert!(!agrees(file, new(4), new(10), &other_text));
        assert!(
            !agrees(file, new(6), new(10), &lines),
            "an end outside its hunks"
        );
    }

    #[test]
    fn a_comment_over_two_hunks_is_on_its_lines_until_either_hunk_reads_otherwise() {
        let diff = patch::parse(TWO_HUNKS).unwrap();
        let contents = two_hunks_contents("six");
        let lines = kept(&diff.files[0], &contents, new(4), new(10));
        assert_eq!(
            lines
                .as_ref()
                .map(|l| l.iter().map(|q| q.no).collect::<Vec<_>>()),
            Some(vec![4, 5, 6, 7, 8, 9, 10]),
            "every line, the fold's between"
        );
        let target = Target::Line {
            file: "a.rs".into(),
            start: new(4),
            end: new(10),
        };
        let mut review = Review::default();
        let id = review.add(target, lines, "b".into(), jiff::Timestamp::UNIX_EPOCH);
        let comment = review.get(id).unwrap().clone();
        assert_eq!(placed(&diff.files[0], &contents, &comment), Placed::On);
        for (from, to) in [
            ("+let retries = 5;", "+let retries = 6;"),
            ("+inserted", "+inserted twice"),
        ] {
            let changed = patch::parse(&TWO_HUNKS.replace(from, to)).unwrap();
            assert_eq!(
                placed(&changed.files[0], &contents, &comment),
                Placed::Moved,
                "{to}"
            );
        }
        assert_eq!(
            placed(&diff.files[0], &two_hunks_contents("SIX"), &comment),
            Placed::Moved,
            "a line between changed"
        );
        assert_eq!(
            placed(&diff.files[0], &Contents::default(), &comment),
            Placed::On,
            "the lines between still loading can't tell"
        );
    }

    /// A comment on `lines` from `start` to `end` of `file`.
    fn comment_on(file: &str, start: LineNo, end: LineNo, lines: Option<Vec<Quoted>>) -> Comment {
        let target = Target::Line {
            file: file.into(),
            start,
            end,
        };
        let mut review = Review::default();
        let id = review.add(target, lines, "b".into(), jiff::Timestamp::UNIX_EPOCH);
        review.get(id).unwrap().clone()
    }

    #[test]
    fn a_comment_over_hunks_far_apart_keeps_every_line_and_moves_when_either_changes() {
        let patch = |five: &str, three_hundred: &str| {
            format!(
                "diff --git a/f b/f\n--- a/f\n+++ b/f\n\
                 @@ -4,3 +4,3 @@\n line 4\n-line 5\n+{five}\n line 6\n\
                 @@ -299,3 +299,3 @@\n line 299\n-line 300\n+{three_hundred}\n line 301\n"
            )
        };
        let contents = |five: &str, mid: &str, three_hundred: &str| {
            let mut new: Vec<String> = (1..=400).map(|n| format!("line {n}")).collect();
            new[4] = five.into();
            new[149] = mid.into();
            new[299] = three_hundred.into();
            Contents {
                old: None,
                new: Some(new),
            }
        };
        let diff = patch::parse(&patch("LINE 5", "LINE 300")).unwrap();
        let loaded = contents("LINE 5", "line 150", "LINE 300");
        let lines = kept(&diff.files[0], &loaded, new(5), new(300));
        assert_eq!(
            lines
                .as_ref()
                .map(|l| l.iter().map(|q| q.no).collect::<Vec<_>>()),
            Some((5..=300).collect()),
            "every line, the 292 between the hunks too"
        );
        let comment = comment_on("f", new(5), new(300), lines);
        assert_eq!(placed(&diff.files[0], &loaded, &comment), Placed::On);
        for (five, three_hundred) in [("LINE 5!", "LINE 300"), ("LINE 5", "LINE 300!")] {
            let changed = patch::parse(&patch(five, three_hundred)).unwrap();
            assert_eq!(
                placed(
                    &changed.files[0],
                    &contents(five, "line 150", three_hundred),
                    &comment
                ),
                Placed::Moved,
                "{five} {three_hundred}"
            );
        }
        assert_eq!(
            placed(
                &diff.files[0],
                &contents("LINE 5", "LINE 150", "LINE 300"),
                &comment
            ),
            Placed::Moved,
            "a line between changed"
        );
    }

    #[test]
    fn a_comment_written_while_the_lines_between_load_keeps_its_hunk_lines_and_sees_them_change() {
        let diff = patch::parse(TWO_HUNKS).unwrap();
        let lines = kept(&diff.files[0], &Contents::default(), new(4), new(10));
        assert_eq!(
            lines
                .as_ref()
                .map(|l| l.iter().map(|q| q.no).collect::<Vec<_>>()),
            Some(vec![4, 5, 9, 10]),
            "the hunks' lines, without the fold's"
        );
        let comment = comment_on("a.rs", new(4), new(10), lines);
        for contents in [Contents::default(), two_hunks_contents("six")] {
            assert_eq!(
                placed(&diff.files[0], &contents, &comment),
                Placed::On,
                "{contents:?}"
            );
            let changed = patch::parse(&TWO_HUNKS.replace("+inserted", "+other")).unwrap();
            assert_eq!(
                placed(&changed.files[0], &contents, &comment),
                Placed::Moved,
                "{contents:?}"
            );
        }
        assert_eq!(
            placed(&diff.files[0], &two_hunks_contents("SIX"), &comment),
            Placed::On,
            "a line it never kept can't tell"
        );
        let grown = TWO_HUNKS
            .replace(" nine\n", " eight\n nine\n")
            .replace("@@ -9,2 +9,3 @@", "@@ -8,3 +8,4 @@");
        let grown = patch::parse(&grown).unwrap();
        assert_eq!(
            placed(&grown.files[0], &two_hunks_contents("six"), &comment),
            Placed::Moved,
            "a line in a hunk now that it didn't keep isn't known to read the same"
        );
    }

    #[test]
    fn the_cap_counts_the_lines_quoted_around_the_selection_too() {
        let mut text =
            String::from("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,300 +1,300 @@\n");
        text.push_str("-old 1\n+new 1\n");
        for n in 2..=300 {
            text.push_str(&format!(" line {n}\n"));
        }
        let diff = patch::parse(&text).unwrap();
        let quoted = code(&diff.files[0], &Contents::default(), new(10), new(300)).unwrap();
        let lines: Vec<&str> = quoted.lines().collect();
        assert_eq!(lines[0], "@@ -2,200 +2,200 @@");
        assert_eq!(lines[1], " line 2", "the eight lines before stay");
        assert_eq!(lines[200], " line 201");
        assert_eq!(
            lines[201..],
            ["… cut here: the last 99 lines aren't quoted"],
            "200 lines quoted in all; 291 asked, 192 of them quoted"
        );

        let quoted = code(&diff.files[0], &Contents::default(), new(10), new(200)).unwrap();
        let lines: Vec<&str> = quoted.lines().collect();
        assert_eq!(
            (lines[0], lines[1], *lines.last().unwrap()),
            ("@@ -2,200 +2,200 @@", " line 2", " line 201"),
            "191 asked, with 8 before and the 1 after there's room for"
        );
    }

    #[test]
    fn a_one_line_side_and_a_missing_newline_read_as_git_writes_them() {
        let text = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n";
        let diff = patch::parse(text).unwrap();
        let code = code(&diff.files[0], &Contents::default(), old(1), new(1)).unwrap();
        assert_eq!(code, "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b");
    }

    #[test]
    fn a_renamed_file_names_its_old_path_and_backticks_cant_close_the_fence() {
        let text = "diff --git a/old.md b/new.md\nsimilarity index 90%\nrename from old.md\nrename to new.md\n--- a/old.md\n+++ b/new.md\n@@ -1,2 +1,2 @@\n-```\n+````\n x\n";
        let diff = patch::parse(text).unwrap();
        let file = &diff.files[0];
        let target = Target::Line {
            file: "new.md".into(),
            start: old(1),
            end: new(1),
        };
        let heading = title(file, &target).unwrap();
        assert_eq!(
            heading,
            "new.md (renamed from old.md) old line 1 to new line 1"
        );
        let code = code(file, &Contents::default(), old(1), new(1)).unwrap();
        let text = payload(&heading, Some("fn x()"), Some(&code), "");
        assert_eq!(
            text,
            "new.md (renamed from old.md) old line 1 to new line 1, in `fn x()`:\n\n`````diff\n@@ -1,2 +1,2 @@\n-```\n+````\n x\n`````\n"
        );
    }

    #[test]
    fn a_kept_change_now_in_a_fold_whose_text_hasnt_loaded_reads_moved() {
        let saved = patch::parse(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n\
             @@ -3,3 +3,3 @@ fn one() {\n three\n-let retries = 3;\n+let retries = 5;\n five\n\
             @@ -9,2 +9,3 @@ fn two() {\n nine\n+inserted\n ten\n",
        )
        .unwrap();
        let lines = kept(&saved.files[0], &two_hunks_contents("six"), new(4), new(10));
        let mut review = Review::default();
        let target = Target::Line {
            file: "a.rs".into(),
            start: new(4),
            end: new(10),
        };
        let id = review.add(target, lines, "b".into(), jiff::Timestamp::UNIX_EPOCH);
        let comment = review.get(id).unwrap().clone();
        // New commits undo the change at line 4; the insertion stays.
        let pushed = patch::parse(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n\
             @@ -6,5 +6,6 @@\n six\n seven\n eight\n nine\n+inserted\n ten\n",
        )
        .unwrap();
        let mut now: Vec<String> = two_hunks_contents("six").new.unwrap();
        now[3] = "let retries = 3;".into();
        let loaded = Contents {
            old: None,
            new: Some(now),
        };
        assert_eq!(placed(&pushed.files[0], &loaded, &comment), Placed::Moved);
        assert_eq!(
            placed(&pushed.files[0], &Contents::default(), &comment),
            Placed::Moved,
            "line 4 was added; in a fold now, it's unchanged code"
        );
    }

    #[test]
    fn lines_whose_text_hasnt_loaded_dont_use_up_the_cap() {
        let diff = patch::parse(
            "diff --git a/f b/f\n--- a/f\n+++ b/f\n\
             @@ -4,3 +4,3 @@\n line 4\n-line 5\n+LINE 5\n line 6\n\
             @@ -499,3 +499,3 @@\n line 499\n-line 500\n+LINE 500\n line 501\n",
        )
        .unwrap();
        let quoted = code(&diff.files[0], &Contents::default(), new(4), new(501)).unwrap();
        assert!(quoted.contains("+LINE 500"), "{quoted}");
        assert!(!quoted.contains("cut here"), "{quoted}");
    }
}

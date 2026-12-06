//! What an ask sends, a comment carries to an agent and a copy puts on the
//! clipboard: where the lines are, the real hunk around them, then the
//! question. One text for all three, so the agent always sees the diff as
//! the reviewer did.

use super::blobs::Contents;
use super::comments::{Comment, CommentId, LineNo, Quoted, Review, Side, State, Target};
use super::layout::Placed;
use super::patch::{FileDiff, Hunk, Kind, Status};
use crate::agent::deliver::Outcome;
use crate::view::app::Effect;
use std::path::Path;

/// Lines of the hunk kept on each side of the asked ones, as leaf does.
pub const AROUND: usize = 8;

/// The most lines outside every hunk an ask or a comment quotes, or a
/// comment keeps.
pub const MAX_PLAIN_LINES: u32 = 200;

/// The hunk of `file` that holds line `no` of `side`; `None` for a line
/// outside every hunk, such as one of an opened fold.
pub fn hunk_of(file: &FileDiff, side: Side, no: u32) -> Option<usize> {
    file.hunks()
        .iter()
        .position(|hunk| index_in(hunk, side, no).is_some())
}

pub(super) fn index_in(hunk: &Hunk, side: Side, no: u32) -> Option<usize> {
    hunk.lines.iter().position(|line| {
        let at = match side {
            Side::Old => line.old_no,
            Side::New => line.new_no,
        };
        at == Some(no)
    })
}

/// The lines from `start` to `end` of `file` a comment on them is on, as
/// the diff shows them: each line numbered on `start`'s or `end`'s side,
/// with its number there. `None` when they aren't in one hunk.
pub fn quoted(file: &FileDiff, start: LineNo, end: LineNo) -> Option<Vec<Quoted>> {
    let k = hunk_of(file, start.side, start.no)?;
    if hunk_of(file, end.side, end.no) != Some(k) {
        return None;
    }
    let hunk = &file.hunks()[k];
    let (first, last) = (
        index_in(hunk, start.side, start.no)?,
        index_in(hunk, end.side, end.no)?,
    );
    let mut sides = vec![start.side];
    if end.side != start.side {
        sides.push(end.side);
    }
    let lines = &hunk.lines[first.min(last)..=first.max(last)];
    Some(
        lines
            .iter()
            .flat_map(|line| {
                sides.iter().filter_map(move |&side| {
                    let no = match side {
                        Side::Old => line.old_no,
                        Side::New => line.new_no,
                    }?;
                    Some(Quoted {
                        side,
                        no,
                        text: line.text.clone(),
                        kind: line.kind,
                    })
                })
            })
            .collect(),
    )
}

/// The lines from `start` to `end` of one side outside every hunk, from
/// `contents`, the file's full text: what a comment on lines of an opened
/// fold keeps. `None` across sides, over [`MAX_PLAIN_LINES`], or when that
/// side isn't loaded or is shorter.
pub fn outside(contents: &Contents, start: LineNo, end: LineNo) -> Option<Vec<Quoted>> {
    if start.side != end.side || end.no < start.no || end.no - start.no >= MAX_PLAIN_LINES {
        return None;
    }
    let text = match start.side {
        Side::Old => contents.old.as_ref(),
        Side::New => contents.new.as_ref(),
    }?;
    (start.no..=end.no)
        .map(|no| {
            Some(Quoted {
                side: start.side,
                no,
                text: text.get(no.checked_sub(1)? as usize)?.clone(),
                kind: Kind::Context,
            })
        })
        .collect()
}

/// The lines a new comment from `start` to `end` keeps: from their hunk,
/// or for lines outside every hunk, from `contents`.
pub fn kept(
    file: &FileDiff,
    contents: &Contents,
    start: LineNo,
    end: LineNo,
) -> Option<Vec<Quoted>> {
    quoted(file, start, end).or_else(|| outside(contents, start, end))
}

/// Where `comment` stands against `file` now, `contents` its full text:
/// on the code it was written on, on other code (its lines are in one
/// hunk, reading otherwise), or gone (they're outside every hunk and
/// read otherwise, or aren't there). A comment that kept no lines, or
/// whose lines outside the hunks aren't loaded, can't tell, so it's on.
pub fn placed(file: &FileDiff, contents: &Contents, comment: &Comment) -> Placed {
    let (Target::Line { start, end, .. }, Some(lines)) = (&comment.target, &comment.lines) else {
        return Placed::On;
    };
    if let Some(now) = quoted(file, *start, *end) {
        return if now == *lines {
            Placed::On
        } else {
            Placed::Moved
        };
    }
    let loaded = match start.side {
        Side::Old => contents.old.is_some(),
        Side::New => contents.new.is_some(),
    };
    match outside(contents, *start, *end) {
        Some(now) if now == *lines => Placed::On,
        None if !loaded => Placed::On,
        _ => Placed::Gone,
    }
}

/// The hunk header and up to [`AROUND`] lines either side of `start..=end`,
/// without leaving the hunk, as patch text. `None` when the lines aren't in
/// one hunk.
pub fn neighborhood(file: &FileDiff, start: LineNo, end: LineNo) -> Option<String> {
    let k = hunk_of(file, end.side, end.no)?;
    let hunk = &file.hunks()[k];
    let last = index_in(hunk, end.side, end.no)?;
    let first = index_in(hunk, start.side, start.no)?;
    let (first, last) = (first.min(last), first.max(last));
    let from = first.saturating_sub(AROUND);
    let to = (last + AROUND).min(hunk.lines.len() - 1);
    let mut out = header(hunk);
    for line in &hunk.lines[from..=to] {
        let mark = match line.kind {
            Kind::Context => ' ',
            Kind::Removed => '-',
            Kind::Added => '+',
        };
        out.push('\n');
        out.push(mark);
        out.push_str(&line.text);
        if line.no_eol {
            out.push_str("\n\\ No newline at end of file");
        }
    }
    Some(out)
}

/// `@@ -7,5 +7,9 @@ fn add() {`, with git's count left off a one-line side.
fn header(hunk: &Hunk) -> String {
    let side = |start: u32, len: u32| {
        if len == 1 {
            start.to_string()
        } else {
            format!("{start},{len}")
        }
    };
    let mut out = format!(
        "@@ -{} +{} @@",
        side(hunk.old_start, hunk.old_len),
        side(hunk.new_start, hunk.new_len)
    );
    if !hunk.context.is_empty() {
        out.push(' ');
        out.push_str(&hunk.context);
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
        let code = neighborhood(file, new(11), new(12)).unwrap();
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
        let code = neighborhood(file, old(15), new(15)).unwrap();
        let lines: Vec<&str> = code.lines().collect();
        assert_eq!(lines[0], "@@ -1,30 +1,30 @@");
        assert_eq!(lines[1], " line 7");
        assert_eq!(lines.last(), Some(&" line 23"));
        assert_eq!(lines.len(), 1 + 8 + 2 + 8);

        let code = neighborhood(file, old(50), new(51)).unwrap();
        assert_eq!(code, "@@ -50,2 +50,2 @@ fn later() {\n-x\n+y\n z");
        assert_eq!(hunk_of(file, Side::New, 40), None);
        assert_eq!(neighborhood(file, new(40), new(40)), None);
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

    #[test]
    fn a_one_line_side_and_a_missing_newline_read_as_git_writes_them() {
        let text = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n";
        let diff = patch::parse(text).unwrap();
        let code = neighborhood(&diff.files[0], old(1), new(1)).unwrap();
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
        let code = neighborhood(file, old(1), new(1)).unwrap();
        let text = payload(&heading, Some("fn x()"), Some(&code), "");
        assert_eq!(
            text,
            "new.md (renamed from old.md) old line 1 to new line 1, in `fn x()`:\n\n`````diff\n@@ -1,2 +1,2 @@\n-```\n+````\n x\n`````\n"
        );
    }
}

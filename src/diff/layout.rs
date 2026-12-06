//! The diff as rows to draw: file headers, folded unchanged runs, code in
//! split (side by side) or inline layout, notes, and comments under the
//! lines they're on. Pure: the same diff and settings give the same rows.
//!
//! Rows are cheap and built eagerly. The expensive part, changed-word
//! marks, is worked out the first time a pair is drawn and kept.

use super::blobs::Contents;
use super::comments::{CommentId, Review, Side, Target};
use super::patch::{Body, Diff, FileDiff, Hunk, Kind, Status};
use super::words::{self, Marks};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Split,
    Inline,
}

/// What the reader folded and expanded, by path, so it survives reloads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Folds {
    /// A file's fold set by `h` or `l`; without one, viewed files fold.
    pub files: HashMap<String, bool>,
    /// Unchanged runs opened, as (path, the hunk they come before); the run
    /// after the last hunk is numbered by the hunk count.
    pub gaps: HashSet<(String, usize)>,
}

impl Folds {
    pub fn is_folded(&self, path: &str, viewed: bool) -> bool {
        self.files.get(path).copied().unwrap_or(viewed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// The blank line between files.
    Spacer,
    Header {
        file: usize,
        folded: bool,
        viewed: bool,
    },
    /// Why a file shows no code: binary, too large, a pure rename, …
    Note {
        file: usize,
        text: String,
    },
    /// An unchanged run, folded.
    Fold {
        file: usize,
        gap: usize,
        /// The run's first line on each side.
        old: u32,
        new: u32,
        lines: u32,
        /// Git's function context for the code below the run.
        label: String,
        /// The full contents are loaded, so the run can open.
        expandable: bool,
    },
    Code(Code),
    Comment {
        id: CommentId,
        placed: Placed,
    },
}

/// Where a comment row stands against the code it's on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    /// Under its lines, or a note.
    On,
    /// Its lines aren't in the diff now.
    Gone,
    /// Its lines show other code now than it was written on.
    Moved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub file: usize,
    pub old: Option<Cell>,
    pub new: Option<Cell>,
    /// Index of the removed and added pair this row shows part of.
    pub pair: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub no: u32,
    pub kind: Kind,
    pub text: String,
    /// The file ends here without a newline.
    pub no_eol: bool,
}

#[derive(Debug)]
struct Pair {
    old_row: usize,
    new_row: usize,
    marks: OnceCell<Option<Marks>>,
}

#[derive(Debug, Default)]
pub struct Layout {
    pub rows: Vec<Row>,
    /// The header row of each file.
    pub headers: Vec<usize>,
    /// Digits in the widest line number.
    pub num_width: usize,
    /// The comment whose dot a line's gutter shows, by file, side and
    /// line: each line comment marks its first and last line, and the one
    /// listed last wins a line two share.
    pub dots: HashMap<(usize, Side, u32), CommentId>,
    pairs: Vec<Pair>,
}

impl Row {
    pub fn file(&self) -> Option<usize> {
        match self {
            Row::Header { file, .. } | Row::Note { file, .. } | Row::Fold { file, .. } => {
                Some(*file)
            }
            Row::Code(code) => Some(code.file),
            Row::Spacer | Row::Comment { .. } => None,
        }
    }

    /// Rows the cursor stops on.
    pub fn is_stop(&self) -> bool {
        !matches!(self, Row::Spacer | Row::Comment { .. })
    }
}

impl Code {
    /// The line a comment on this row anchors to: the new side, else the old.
    pub fn anchor(&self) -> Option<(Side, u32)> {
        match (&self.new, &self.old) {
            (Some(new), _) if new.kind != Kind::Context || self.old.is_none() => {
                Some((Side::New, new.no))
            }
            (_, Some(old)) if old.kind == Kind::Removed => Some((Side::Old, old.no)),
            (Some(new), _) => Some((Side::New, new.no)),
            (None, None) => None,
            (None, Some(old)) => Some((Side::Old, old.no)),
        }
    }
}

impl Layout {
    pub fn build(
        diff: &Diff,
        contents: &[Contents],
        review: &Review,
        folds: &Folds,
        mode: Mode,
    ) -> Layout {
        let mut out = Builder {
            layout: Layout {
                num_width: num_width(diff),
                ..Layout::default()
            },
            mode,
            pending: HashMap::new(),
        };
        for comment in &review.comments {
            if comment.target == Target::Change {
                out.push(Row::Comment {
                    id: comment.id,
                    placed: Placed::On,
                });
            }
        }
        let none = Contents::default();
        for (index, file) in diff.files.iter().enumerate() {
            out.file(
                index,
                file,
                contents.get(index).unwrap_or(&none),
                review,
                folds,
            );
        }
        out.layout
    }

    /// The changed words of `pair`, worked out on first use.
    pub fn marks(&self, pair: u32) -> Option<&Marks> {
        let pair = self.pairs.get(pair as usize)?;
        pair.marks
            .get_or_init(|| {
                let old = self.cell(pair.old_row, Side::Old)?;
                let new = self.cell(pair.new_row, Side::New)?;
                words::emphasis(&old.text, &new.text)
            })
            .as_ref()
    }

    fn cell(&self, row: usize, side: Side) -> Option<&Cell> {
        match self.rows.get(row)? {
            Row::Code(code) => match side {
                Side::Old => code.old.as_ref(),
                Side::New => code.new.as_ref(),
            },
            _ => None,
        }
    }

    /// The file a row belongs to, looking back past comment rows.
    pub fn file_at(&self, row: usize) -> Option<usize> {
        let end = (row + 1).min(self.rows.len());
        self.rows[..end].iter().rev().find_map(Row::file)
    }
}

fn num_width(diff: &Diff) -> usize {
    let widest = diff
        .files
        .iter()
        .flat_map(|f| f.hunks())
        .map(|h| (h.old_start + h.old_len).max(h.new_start + h.new_len))
        .max()
        .unwrap_or(1);
    widest.to_string().len().max(2)
}

struct Builder {
    layout: Layout,
    mode: Mode,
    /// The current file's line comments not yet shown, by the line they end on.
    pending: HashMap<(Side, u32), Vec<CommentId>>,
}

/// Where a hunk starts and ends on one side: its first line, and the line
/// after it. A side with no lines (`-5,0`) sits after line 5.
fn span(start: u32, len: u32) -> (u32, u32) {
    let first = if len == 0 { start + 1 } else { start };
    (first, first + len)
}

impl Builder {
    fn push(&mut self, row: Row) -> usize {
        self.layout.rows.push(row);
        self.layout.rows.len() - 1
    }

    fn file(
        &mut self,
        index: usize,
        file: &FileDiff,
        contents: &Contents,
        review: &Review,
        folds: &Folds,
    ) {
        if index > 0 || !self.layout.rows.is_empty() {
            self.push(Row::Spacer);
        }
        let path = file.path();
        let viewed = review.is_viewed(path, file.fingerprint);
        let folded = folds.is_folded(path, viewed);
        let header = self.push(Row::Header {
            file: index,
            folded,
            viewed,
        });
        self.layout.headers.push(header);
        self.pending.clear();
        let mut moved = Vec::new();
        for comment in review.comments.iter().filter(|c| c.file() == Some(path)) {
            match comment.target {
                Target::File { .. } => {
                    self.push(Row::Comment {
                        id: comment.id,
                        placed: Placed::On,
                    });
                }
                Target::Line { start, end, .. } if super::ask::moved(file, comment) => {
                    let placed = match super::ask::quoted(file, start, end) {
                        None => Placed::Gone,
                        Some(_) => Placed::Moved,
                    };
                    moved.push((comment.id, placed));
                }
                Target::Line { start, end, .. } => {
                    for line in [start, end] {
                        self.layout
                            .dots
                            .insert((index, line.side, line.no), comment.id);
                    }
                    self.pending
                        .entry((end.side, end.no))
                        .or_default()
                        .push(comment.id);
                }
                Target::Change => {}
            }
        }
        if folded {
            return;
        }
        if let Some((from, to)) = &file.mode_change {
            self.note(index, format!("mode {from} → {to}"));
        }
        match &file.body {
            Body::Binary => self.note(index, "binary file, not shown".to_owned()),
            Body::TooLarge { bytes } => {
                self.note(index, format!("{}, too large to show", size(*bytes)));
            }
            Body::Text(hunks) if hunks.is_empty() => {
                let text = match file.status {
                    Status::Renamed { .. } => Some("renamed without changes"),
                    Status::Copied { .. } => Some("copied without changes"),
                    Status::Added => Some("empty file"),
                    Status::Deleted => Some("empty file, deleted"),
                    Status::Modified if file.mode_change.is_none() => Some("no changes"),
                    Status::Modified => None,
                };
                if let Some(text) = text {
                    self.note(index, text.to_owned());
                }
            }
            Body::Text(hunks) => self.hunks(index, file, hunks, contents, folds),
        }
        let gone = self.pending.drain().flat_map(|(_, ids)| ids);
        let mut away: Vec<(CommentId, Placed)> =
            gone.map(|id| (id, Placed::Gone)).chain(moved).collect();
        away.sort_unstable_by_key(|(id, _)| (review.get(*id).map(|c| c.created), *id));
        for (id, placed) in away {
            self.push(Row::Comment { id, placed });
        }
    }

    /// Pushes a code row, then the comments that end on its lines.
    fn code(&mut self, code: Code) -> usize {
        let keys = [
            code.old.as_ref().map(|c| (Side::Old, c.no)),
            code.new.as_ref().map(|c| (Side::New, c.no)),
        ];
        let row = self.push(Row::Code(code));
        for key in keys.into_iter().flatten() {
            if let Some(ids) = self.pending.remove(&key) {
                for id in ids {
                    self.push(Row::Comment {
                        id,
                        placed: Placed::On,
                    });
                }
            }
        }
        row
    }

    fn note(&mut self, file: usize, text: String) {
        self.push(Row::Note { file, text });
    }

    fn hunks(
        &mut self,
        index: usize,
        file: &FileDiff,
        hunks: &[Hunk],
        contents: &Contents,
        folds: &Folds,
    ) {
        let path = file.path();
        let source = contents.new.as_ref().or(contents.old.as_ref());
        let mut old_after = 1;
        let mut new_after = 1;
        for (k, hunk) in hunks.iter().enumerate() {
            let (old_first, old_next) = span(hunk.old_start, hunk.old_len);
            let (_, new_next) = span(hunk.new_start, hunk.new_len);
            if file.status != Status::Added && file.status != Status::Deleted {
                let lines = old_first.saturating_sub(old_after);
                self.gap(
                    index,
                    path,
                    k,
                    (old_after, new_after, lines),
                    &hunk.context,
                    source,
                    folds,
                );
            }
            self.hunk(index, hunk);
            old_after = old_next;
            new_after = new_next;
        }
        let keeps_lines = matches!(
            file.status,
            Status::Modified | Status::Renamed { .. } | Status::Copied { .. }
        );
        if keeps_lines && let Some(total) = total_lines(contents) {
            let lines = (total + 1).saturating_sub(new_after);
            self.gap(
                index,
                path,
                hunks.len(),
                (old_after, new_after, lines),
                "",
                source,
                folds,
            );
        }
    }

    /// An unchanged run of `lines` lines starting at old line `old` and new
    /// line `new`: folded, or its lines when opened.
    #[expect(clippy::too_many_arguments, reason = "one call site per kind of run")]
    fn gap(
        &mut self,
        file: usize,
        path: &str,
        gap: usize,
        (old, new, lines): (u32, u32, u32),
        label: &str,
        source: Option<&Vec<String>>,
        folds: &Folds,
    ) {
        if lines == 0 {
            return;
        }
        let first = new.saturating_sub(1) as usize;
        let run = source.and_then(|s| s.get(first..first + lines as usize));
        let expandable = run.is_some();
        if let Some(run) = run.filter(|_| folds.gaps.contains(&(path.to_owned(), gap))) {
            for (i, text) in (0..).zip(run) {
                let text = text.clone();
                self.code(Code {
                    file,
                    old: Some(Cell {
                        no: old + i,
                        kind: Kind::Context,
                        text: text.clone(),
                        no_eol: false,
                    }),
                    new: Some(Cell {
                        no: new + i,
                        kind: Kind::Context,
                        text,
                        no_eol: false,
                    }),
                    pair: None,
                });
            }
            return;
        }
        self.push(Row::Fold {
            file,
            gap,
            old,
            new,
            lines,
            label: label.to_owned(),
            expandable,
        });
    }

    fn hunk(&mut self, file: usize, hunk: &Hunk) {
        let lines = &hunk.lines;
        let mut i = 0;
        while i < lines.len() {
            if lines[i].kind == Kind::Context {
                let line = &lines[i];
                let text = line.text.clone();
                self.code(Code {
                    file,
                    old: Some(Cell {
                        no: line.old_no.unwrap_or(0),
                        kind: Kind::Context,
                        text: text.clone(),
                        no_eol: line.no_eol,
                    }),
                    new: Some(Cell {
                        no: line.new_no.unwrap_or(0),
                        kind: Kind::Context,
                        text,
                        no_eol: line.no_eol,
                    }),
                    pair: None,
                });
                i += 1;
                continue;
            }
            let removed_start = i;
            while i < lines.len() && lines[i].kind == Kind::Removed {
                i += 1;
            }
            let added_start = i;
            while i < lines.len() && lines[i].kind == Kind::Added {
                i += 1;
            }
            let removed = &lines[removed_start..added_start];
            let added = &lines[added_start..i];
            let cell = |line: &super::patch::Line, kind| Cell {
                no: if kind == Kind::Removed {
                    line.old_no.unwrap_or(0)
                } else {
                    line.new_no.unwrap_or(0)
                },
                kind,
                text: line.text.clone(),
                no_eol: line.no_eol,
            };
            let old_texts: Vec<&str> = removed.iter().map(|l| l.text.as_str()).collect();
            let new_texts: Vec<&str> = added.iter().map(|l| l.text.as_str()).collect();
            let rows = words::pair(&old_texts, &new_texts);
            match self.mode {
                Mode::Split => {
                    for (o, n) in rows {
                        let pair = (o.is_some() && n.is_some()).then(|| self.next_pair());
                        let row = self.code(Code {
                            file,
                            old: o.map(|o| cell(&removed[o], Kind::Removed)),
                            new: n.map(|n| cell(&added[n], Kind::Added)),
                            pair,
                        });
                        if pair.is_some() {
                            self.add_pair(row, row);
                        }
                    }
                }
                Mode::Inline => {
                    let mut old_rows = vec![None; removed.len()];
                    for (o, line) in removed.iter().enumerate() {
                        old_rows[o] = Some(self.code(Code {
                            file,
                            old: Some(cell(line, Kind::Removed)),
                            new: None,
                            pair: None,
                        }));
                    }
                    let mut new_rows = vec![None; added.len()];
                    for (n, line) in added.iter().enumerate() {
                        new_rows[n] = Some(self.code(Code {
                            file,
                            old: None,
                            new: Some(cell(line, Kind::Added)),
                            pair: None,
                        }));
                    }
                    for (o, n) in rows {
                        if let (Some(o), Some(n)) = (o, n)
                            && let (Some(old_row), Some(new_row)) = (old_rows[o], new_rows[n])
                        {
                            let pair = self.next_pair();
                            self.add_pair(old_row, new_row);
                            for row in [old_row, new_row] {
                                if let Row::Code(code) = &mut self.layout.rows[row] {
                                    code.pair = Some(pair);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn next_pair(&self) -> u32 {
        u32::try_from(self.layout.pairs.len()).unwrap_or(u32::MAX)
    }

    fn add_pair(&mut self, old_row: usize, new_row: usize) {
        self.layout.pairs.push(Pair {
            old_row,
            new_row,
            marks: OnceCell::new(),
        });
    }
}

fn total_lines(contents: &Contents) -> Option<u32> {
    contents
        .new
        .as_ref()
        .map(|lines| u32::try_from(lines.len()).unwrap_or(u32::MAX))
}

/// `3 bytes`, `12.5 KB`, `3.2 MB`.
pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::comments::LineNo;
    use crate::diff::patch;

    const PATCH: &str = "diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -3,3 +3,3 @@ fn one() {
 three
-let retries = 3;
+let retries = 5;
 five
@@ -9,2 +9,3 @@ fn two() {
 nine
+inserted
 ten
";

    fn contents() -> Vec<Contents> {
        let lines = |n: u32| -> Vec<String> {
            (1..=n)
                .map(|i| match i {
                    4 => "let retries = 5;".to_owned(),
                    10 => "inserted".to_owned(),
                    _ => format!("line {i}"),
                })
                .collect()
        };
        vec![Contents {
            old: Some(lines(12)),
            new: Some(lines(13)),
        }]
    }

    /// One short line per row, to compare whole layouts at a glance.
    fn sketch(layout: &Layout, review: &Review) -> Vec<String> {
        let cell = |c: &Option<Cell>| match c {
            None => "·".to_owned(),
            Some(c) => {
                let mark = match c.kind {
                    Kind::Context => ' ',
                    Kind::Removed => '-',
                    Kind::Added => '+',
                };
                format!("{mark}{} {}", c.no, c.text)
            }
        };
        layout
            .rows
            .iter()
            .map(|row| match row {
                Row::Spacer => String::new(),
                Row::Header {
                    file,
                    folded,
                    viewed,
                } => {
                    format!(
                        "H{file}{}{}",
                        if *folded { " folded" } else { "" },
                        if *viewed { " viewed" } else { "" }
                    )
                }
                Row::Note { text, .. } => format!("N {text}"),
                Row::Fold {
                    lines,
                    label,
                    expandable,
                    ..
                } => {
                    format!(
                        "F {lines} {label}{}",
                        if *expandable { "" } else { " (fixed)" }
                    )
                }
                Row::Code(code) => match (&code.old, &code.new) {
                    (Some(o), Some(n)) if o.kind == Kind::Context => {
                        format!(" {}|{} {}", o.no, n.no, n.text)
                    }
                    _ => format!("{} | {}", cell(&code.old), cell(&code.new)),
                },
                Row::Comment { id, placed } => format!(
                    "C {}{}",
                    review.get(*id).unwrap().body,
                    match placed {
                        Placed::On => "",
                        Placed::Gone => " (gone)",
                        Placed::Moved => " (moved)",
                    }
                ),
            })
            .collect()
    }

    fn build(
        contents: &[Contents],
        review: &Review,
        folds: &Folds,
        mode: Mode,
    ) -> (Layout, Vec<String>) {
        let diff = patch::parse(PATCH).unwrap();
        let layout = Layout::build(&diff, contents, review, folds, mode);
        let sketch = sketch(&layout, review);
        (layout, sketch)
    }

    #[test]
    fn split_rows_fold_the_unchanged_runs_between_hunks() {
        let (layout, rows) = build(
            &contents(),
            &Review::default(),
            &Folds::default(),
            Mode::Split,
        );
        assert_eq!(
            rows,
            [
                "H0",
                "F 2 fn one() {",
                " 3|3 three",
                "-4 let retries = 3; | +4 let retries = 5;",
                " 5|5 five",
                "F 3 fn two() {",
                " 9|9 nine",
                "· | +10 inserted",
                " 10|11 ten",
                "F 2 ",
            ]
        );
        let Row::Code(code) = &layout.rows[3] else {
            panic!()
        };
        let marks = layout.marks(code.pair.unwrap()).unwrap();
        let digit = |m: &Vec<std::ops::Range<usize>>| {
            m.iter().map(|r| (r.start, r.end)).collect::<Vec<_>>()
        };
        assert_eq!(
            (digit(&marks.old), digit(&marks.new)),
            (vec![(14, 15)], vec![(14, 15)])
        );
    }

    #[test]
    fn inline_rows_put_removed_lines_above_added_ones() {
        let (layout, rows) = build(
            &contents(),
            &Review::default(),
            &Folds::default(),
            Mode::Inline,
        );
        assert_eq!(rows[3], "-4 let retries = 3; | ·");
        assert_eq!(rows[4], "· | +4 let retries = 5;");
        let Row::Code(added) = &layout.rows[4] else {
            panic!()
        };
        assert!(layout.marks(added.pair.unwrap()).is_some());
    }

    #[test]
    fn an_opened_run_shows_its_lines_from_the_full_contents() {
        let mut folds = Folds::default();
        folds.gaps.insert(("a.rs".into(), 1));
        folds.gaps.insert(("a.rs".into(), 2));
        let (_, rows) = build(&contents(), &Review::default(), &folds, Mode::Split);
        assert_eq!(&rows[5..8], [" 6|6 line 6", " 7|7 line 7", " 8|8 line 8"]);
        assert_eq!(&rows[11..], [" 11|12 line 12", " 12|13 line 13"]);

        let (_, without) = build(&[], &Review::default(), &folds, Mode::Split);
        assert_eq!(without[5], "F 3 fn two() { (fixed)");
        assert_eq!(
            without.last().unwrap(),
            " 10|11 ten",
            "no trailing run without contents"
        );
    }

    #[test]
    fn folded_and_viewed_files_show_only_their_header() {
        let diff = patch::parse(PATCH).unwrap();
        let mut review = Review::default();
        review.toggle_viewed("a.rs", diff.files[0].fingerprint);
        let (_, rows) = build(&contents(), &review, &Folds::default(), Mode::Split);
        assert_eq!(rows, ["H0 folded viewed"]);

        let mut folds = Folds::default();
        folds.files.insert("a.rs".into(), false);
        let (_, rows) = build(&contents(), &review, &folds, Mode::Split);
        assert_eq!(rows[0], "H0 viewed");
        assert!(rows.len() > 1);
    }

    #[test]
    fn comments_sit_under_their_last_line() {
        let mut review = Review::default();
        let at: jiff::Timestamp = "2026-12-06T10:00:00Z".parse().unwrap();
        let line = |side, no| {
            let end = LineNo { side, no };
            Target::Line {
                file: "a.rs".into(),
                start: end,
                end,
            }
        };
        review.add(line(Side::New, 4), None, "on the edit".into(), at);
        review.add(line(Side::Old, 4), None, "on the old line".into(), at);
        review.add(line(Side::New, 99), None, "gone".into(), at);
        review.add(
            Target::File {
                file: "a.rs".into(),
            },
            None,
            "file note".into(),
            at,
        );
        review.add(Target::Change, None, "whole".into(), at);
        let (_, rows) = build(&contents(), &review, &Folds::default(), Mode::Split);
        assert_eq!(&rows[..3], ["C whole", "", "H0"]);
        assert_eq!(rows[3], "C file note");
        assert_eq!(rows[6], "-4 let retries = 3; | +4 let retries = 5;");
        assert_eq!(&rows[7..9], ["C on the old line", "C on the edit"]);
        assert_eq!(rows.last().unwrap(), "C gone (gone)");
    }

    #[test]
    fn files_without_code_say_why() {
        let text = "diff --git a/b.bin b/b.bin
index 1..2 100644
Binary files a/b.bin and b/b.bin differ
diff --git a/old b/new
similarity index 100%
rename from old
rename to new
diff --git a/run.sh b/run.sh
old mode 100644
new mode 100755
diff --git a/e b/e
new file mode 100644
index 0000000..e69de29
";
        let diff = patch::parse(text).unwrap();
        let review = Review::default();
        let layout = Layout::build(&diff, &[], &review, &Folds::default(), Mode::Split);
        let notes: Vec<String> = sketch(&layout, &review)
            .into_iter()
            .filter(|r| r.starts_with('N'))
            .collect();
        assert_eq!(
            notes,
            [
                "N binary file, not shown",
                "N renamed without changes",
                "N mode 100644 → 100755",
                "N empty file"
            ]
        );
        assert_eq!(layout.headers, [0, 3, 6, 9]);
    }

    #[test]
    #[ignore = "timing: cargo test --release layout_timing -- --ignored --nocapture"]
    fn layout_timing() {
        let mut text = String::new();
        for f in 0..200 {
            text.push_str(&format!("diff --git a/f{f}.rs b/f{f}.rs\n--- a/f{f}.rs\n+++ b/f{f}.rs\n@@ -1,50 +1,50 @@ fn f{f}() {{\n"));
            for i in 0..50 {
                text.push_str(&format!("-    let value_{i} = compute(old_{i}, {i});\n"));
                text.push_str(&format!(
                    "+    let value_{i} = compute(new_{i}, {i} + 1);\n"
                ));
            }
        }
        let start = std::time::Instant::now();
        let diff = patch::parse(&text).unwrap();
        let parsed = start.elapsed();
        let layout = Layout::build(
            &diff,
            &[],
            &Review::default(),
            &Folds::default(),
            Mode::Split,
        );
        let built = start.elapsed();
        for pair in 0..60 {
            layout.marks(pair);
        }
        let marked = start.elapsed();
        eprintln!(
            "{} diff lines, {} rows: parse {:?}, layout {:?}, one screen of marks {:?}",
            text.lines().count(),
            layout.rows.len(),
            parsed,
            built - parsed,
            marked - built
        );
    }
}

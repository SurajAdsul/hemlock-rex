//! The review `S` sends: the draft comments and notes on a diff and the
//! verdict they go to the agent with, as one numbered message. Ported from
//! leaf's `review.rs`, whose tests for diffs are ported here too.

use super::comments::{LineNo, Side};
use std::fmt::Write as _;

/// What the reviewer decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    ApproveWithNotes,
    RequestChanges,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Approve => "approved",
            Verdict::ApproveWithNotes => "approved with notes",
            Verdict::RequestChanges => "changes requested",
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            Verdict::Approve => "Approved. Go ahead.",
            Verdict::ApproveWithNotes => "Approved with notes. Go ahead and apply these.",
            Verdict::RequestChanges => "Changes requested. Revise, then submit again.",
        }
    }

    fn closing(self) -> Option<&'static str> {
        match self {
            Verdict::Approve => None,
            Verdict::ApproveWithNotes => Some("Apply every numbered item as you go."),
            Verdict::RequestChanges => {
                Some("Address every numbered item, then ask for a review again.")
            }
        }
    }
}

/// Where a note points: a whole file, or lines in it with the code
/// around them (`None` when the lines left the diff).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    File,
    Lines {
        start: LineNo,
        end: LineNo,
        code: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub file: String,
    pub place: Place,
    pub body: String,
}

/// One review, ready to send. `notes` are in diff order: the caller sorts
/// them by file, then line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub subject: String,
    pub global: Option<String>,
    pub notes: Vec<Note>,
}

impl Review {
    pub fn has_notes(&self) -> bool {
        !self.notes.is_empty() || self.global.as_deref().is_some_and(|g| !g.trim().is_empty())
    }

    /// The verdict that goes out: an approval with notes says so, so notes
    /// are never sent under a bare "go ahead".
    pub fn verdict(&self, asked: Verdict) -> Verdict {
        match asked {
            Verdict::Approve if self.has_notes() => Verdict::ApproveWithNotes,
            Verdict::ApproveWithNotes if !self.has_notes() => Verdict::Approve,
            other => other,
        }
    }

    /// The message the agent gets.
    pub fn render(&self, asked: Verdict) -> String {
        let verdict = self.verdict(asked);
        let mut out = String::new();
        let _ = writeln!(out, "# Review of {}: {}\n", self.subject, verdict.label());
        let _ = writeln!(out, "{}", verdict.sentence());
        if let Some(global) = self.global.as_deref().map(str::trim)
            && !global.is_empty()
        {
            let _ = writeln!(out, "\nGlobal: {global}");
        }
        self.render_notes(&mut out);
        if !self.notes.is_empty()
            && let Some(closing) = verdict.closing()
        {
            let _ = writeln!(out, "\n{closing}");
        }
        out
    }

    /// Grouped by file, files in the order they first appear; each file's
    /// whole-file notes first, then its line notes.
    fn render_notes(&self, out: &mut String) {
        let mut files: Vec<&str> = Vec::new();
        for note in &self.notes {
            if !files.contains(&note.file.as_str()) {
                files.push(&note.file);
            }
        }
        let mut number = 0;
        for file in files {
            let _ = writeln!(out, "\n## {file}");
            let (whole, lines): (Vec<&Note>, Vec<&Note>) = self
                .notes
                .iter()
                .filter(|note| note.file == file)
                .partition(|note| note.place == Place::File);
            for note in whole.into_iter().chain(lines) {
                number += 1;
                let body = note.body.trim();
                match &note.place {
                    Place::File => {
                        let _ = writeln!(out, "\n### {number}. Whole file\n\n{body}");
                    }
                    Place::Lines { start, end, code } => {
                        let range = range(*start, *end);
                        match code.as_deref().map(str::trim_end).filter(|c| !c.is_empty()) {
                            Some(code) => {
                                let fence = fence(code);
                                let _ = writeln!(
                                    out,
                                    "\n### {number}. {range}\n\n{fence}diff\n{code}\n{fence}\n\n{body}"
                                );
                            }
                            // The lines left the diff, so there's nothing to
                            // quote; the note still goes.
                            None => {
                                let _ = writeln!(out, "\n### {number}. {range}\n\n{body}");
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `Line 4 (new side)`, `Lines 3-5 (old side)`, or across the sides,
/// `Old line 8 to new line 6`.
fn range(start: LineNo, end: LineNo) -> String {
    let side = |side| match side {
        Side::New => "new",
        Side::Old => "old",
    };
    if start.side != end.side {
        return format!(
            "Old line {} to {} line {}",
            start.no,
            side(end.side),
            end.no
        );
    }
    let lines = if start.no == end.no {
        format!("Line {}", start.no)
    } else {
        format!("Lines {}-{}", start.no, end.no)
    };
    format!("{lines} ({} side)", side(end.side))
}

/// Four backticks, as leaf's review uses, or more than any run in `code`.
fn fence(code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    "`".repeat((longest + 1).max(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(no: u32) -> LineNo {
        LineNo {
            side: Side::New,
            no,
        }
    }

    fn lines(file: &str, line: u32, body: &str) -> Note {
        Note {
            file: file.into(),
            place: Place::Lines {
                start: new(line),
                end: new(line),
                code: Some(format!("+line {line}")),
            },
            body: body.into(),
        }
    }

    fn review(notes: Vec<Note>, global: Option<&str>) -> Review {
        Review {
            subject: "feat/x against main".into(),
            global: global.map(str::to_owned),
            notes,
        }
    }

    #[test]
    fn a_bare_approval_is_one_line_with_nothing_to_address() {
        assert_eq!(
            review(Vec::new(), None).render(Verdict::Approve),
            "# Review of feat/x against main: approved\n\nApproved. Go ahead.\n"
        );
    }

    #[test]
    fn approving_with_notes_says_so_and_approving_without_them_does_not() {
        let with = review(Vec::new(), Some("Ship it, but log the migration."));
        assert_eq!(with.verdict(Verdict::Approve), Verdict::ApproveWithNotes);
        let without = review(Vec::new(), Some("   "));
        assert_eq!(without.verdict(Verdict::ApproveWithNotes), Verdict::Approve);
        assert_eq!(
            without.verdict(Verdict::RequestChanges),
            Verdict::RequestChanges
        );
    }

    /// leaf's `code_notes_are_grouped_by_file_with_file_notes_first`.
    #[test]
    fn code_notes_are_grouped_by_file_with_file_notes_first() {
        let notes = vec![
            lines("src/a.rs", 4, "Name this."),
            lines("src/b.rs", 9, "Leaks."),
            Note {
                file: "src/a.rs".into(),
                place: Place::File,
                body: "Split this file.".into(),
            },
        ];
        assert_eq!(
            review(notes, None).render(Verdict::RequestChanges),
            "# Review of feat/x against main: changes requested

Changes requested. Revise, then submit again.

## src/a.rs

### 1. Whole file

Split this file.

### 2. Line 4 (new side)

````diff
+line 4
````

Name this.

## src/b.rs

### 3. Line 9 (new side)

````diff
+line 9
````

Leaks.

Address every numbered item, then ask for a review again.
"
        );
    }

    /// leaf's `a_note_whose_lines_left_the_diff_goes_without_a_quote`.
    #[test]
    fn a_note_whose_lines_left_the_diff_goes_without_a_quote() {
        let notes = vec![Note {
            file: "src/a.rs".into(),
            place: Place::Lines {
                start: LineNo {
                    side: Side::Old,
                    no: 3,
                },
                end: LineNo {
                    side: Side::Old,
                    no: 5,
                },
                code: None,
            },
            body: "Why remove this?".into(),
        }];
        assert_eq!(
            review(notes, None).render(Verdict::RequestChanges),
            "# Review of feat/x against main: changes requested

Changes requested. Revise, then submit again.

## src/a.rs

### 1. Lines 3-5 (old side)

Why remove this?

Address every numbered item, then ask for a review again.
"
        );
    }

    #[test]
    fn the_global_note_leads_and_a_range_across_the_sides_names_both() {
        let notes = vec![Note {
            file: "a.md".into(),
            place: Place::Lines {
                start: LineNo {
                    side: Side::Old,
                    no: 8,
                },
                end: new(6),
                code: Some("-````\n+x".into()),
            },
            body: "why?".into(),
        }];
        let text = review(notes, Some(" Looks close. ")).render(Verdict::Approve);
        assert!(
            text.starts_with("# Review of feat/x against main: approved with notes\n\nApproved with notes. Go ahead and apply these.\n\nGlobal: Looks close.\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "### 1. Old line 8 to new line 6\n\n`````diff\n-````\n+x\n`````\n\nwhy?\n"
            ),
            "{text}"
        );
        assert!(text.ends_with("\nApply every numbered item as you go.\n"));
    }
}

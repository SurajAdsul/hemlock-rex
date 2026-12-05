//! Which removed and added lines pair up, and which words changed between
//! a pair.
//!
//! Pairing follows leaf's similarity realignment (from `@pierre/diffs`):
//! in a block with more lines on one side, the shorter side shifts along
//! the longer one to where its lines match best, so pressing Enter above an
//! edited line doesn't pair the blank line with the edit. Emphasis follows
//! git's diff-highlight rule, as lumen does: changed words are marked only
//! when at least a fifth of the line stayed the same.

use similar::{Algorithm, ChangeTag};
use std::ops::Range;

/// Lines longer than this, in bytes, aren't compared word by word; the
/// span between their shared start and end is marked instead.
const MAX_WORD_DIFF: usize = 1000;
/// A block needing more line comparisons than this pairs by position.
const MAX_ALIGNMENT_COMPARISONS: usize = 4096;
/// How much better per pair a shifted pairing must score to replace the
/// positional one, so near ties keep git's order.
const MIN_IMPROVEMENT_PER_PAIR: f64 = 0.5;
/// Below this share of unchanged text, a pair is too different for word
/// marks to help.
const MIN_UNCHANGED: f64 = 0.2;

/// Rows for a block of removed lines followed by added ones: each row holds
/// a removed line, an added line, or a pair, in display order.
pub fn pair(old: &[&str], new: &[&str]) -> Vec<(Option<usize>, Option<usize>)> {
    let shift = alignment(old, new);
    let pairs = old.len().min(new.len());
    let longer = old.len().max(new.len());
    // Built as (shorter side, longer side), then flipped when old is longer.
    let rows = (0..shift)
        .map(|i| (None, Some(i)))
        .chain((0..pairs).map(|i| (Some(i), Some(i + shift))))
        .chain((shift + pairs..longer).map(|i| (None, Some(i))));
    if new.len() > old.len() {
        rows.collect()
    } else {
        rows.map(|(short, long)| (long, short)).collect()
    }
}

/// How far the shorter side shifts along the longer one; 0 keeps git's
/// positional pairing.
fn alignment(old: &[&str], new: &[&str]) -> usize {
    let pairs = old.len().min(new.len());
    let surplus = old.len().abs_diff(new.len());
    if pairs == 0 || surplus == 0 || pairs.saturating_mul(surplus + 1) > MAX_ALIGNMENT_COMPARISONS {
        return 0;
    }
    let strip = |lines: &[&str]| -> Vec<Vec<char>> {
        lines
            .iter()
            .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect())
            .collect()
    };
    let (old, new) = (strip(old), strip(new));
    let new_longer = new.len() > old.len();
    let score = |shift: usize| -> f64 {
        (0..pairs)
            .map(|i| {
                let (o, n) = if new_longer {
                    (i, i + shift)
                } else {
                    (i + shift, i)
                };
                similarity(&old[o], &new[n])
            })
            .sum()
    };
    let mut best = score(0) + pairs as f64 * MIN_IMPROVEMENT_PER_PAIR;
    let mut shift = 0;
    for candidate in 1..=surplus {
        let s = score(candidate);
        if s > best {
            best = s;
            shift = candidate;
        }
    }
    shift
}

/// The shared start and end of two lines over the longer length: 1 for
/// equal lines, two blank ones included, and 0 for a blank line against
/// one with content.
fn similarity(a: &[char], b: &[char]) -> f64 {
    if a == b {
        return 1.0;
    }
    let shorter = a.len().min(b.len());
    if shorter == 0 {
        return 0.0;
    }
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(shorter - prefix)
        .take_while(|(x, y)| x == y)
        .count();
    (prefix + suffix) as f64 / a.len().max(b.len()) as f64
}

/// The changed words of a removed line and of the added line paired with
/// it, as byte ranges into each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    pub old: Vec<Range<usize>>,
    pub new: Vec<Range<usize>>,
}

/// `None` when the lines share too little for marks to help.
pub fn emphasis(old: &str, new: &str) -> Option<Marks> {
    if old == new {
        return Some(Marks::default());
    }
    let (mut old_marks, mut new_marks, unchanged) =
        if old.len() > MAX_WORD_DIFF || new.len() > MAX_WORD_DIFF {
            shared_ends(old, new)
        } else {
            words(old, new)
        };
    let total = old.trim().chars().count().max(new.trim().chars().count());
    if total == 0 || (unchanged as f64) < MIN_UNCHANGED * total as f64 {
        return None;
    }
    join_close(&mut old_marks, old);
    join_close(&mut new_marks, new);
    Some(Marks {
        old: old_marks,
        new: new_marks,
    })
}

/// Marks from a unicode word diff, and how many non-space characters stayed.
fn words(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>, usize) {
    let (mut old_at, mut new_at) = (0, 0);
    let (mut old_marks, mut new_marks) = (Vec::new(), Vec::new());
    let mut unchanged = 0;
    for (tag, text) in similar::utils::diff_unicode_words(Algorithm::Myers, old, new) {
        let len = text.len();
        match tag {
            ChangeTag::Equal => {
                unchanged += text.chars().filter(|c| !c.is_whitespace()).count();
                old_at += len;
                new_at += len;
            }
            ChangeTag::Delete => {
                push(&mut old_marks, old_at..old_at + len);
                old_at += len;
            }
            ChangeTag::Insert => {
                push(&mut new_marks, new_at..new_at + len);
                new_at += len;
            }
        }
    }
    (old_marks, new_marks, unchanged)
}

/// One mark per side between the bytes both lines start and end with.
fn shared_ends(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>, usize) {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let mark = |len: usize| (prefix < len - suffix).then_some(prefix..len - suffix);
    let unchanged = old[..prefix].chars().filter(|c| !c.is_whitespace()).count()
        + old[old.len() - suffix..]
            .chars()
            .filter(|c| !c.is_whitespace())
            .count();
    (
        mark(old.len()).into_iter().collect(),
        mark(new.len()).into_iter().collect(),
        unchanged,
    )
}

fn push(marks: &mut Vec<Range<usize>>, range: Range<usize>) {
    match marks.last_mut() {
        Some(last) if last.end == range.start => last.end = range.end,
        _ => marks.push(range),
    }
}

/// Joins marks one character apart, so `old value` against `new thing` is
/// one change rather than two with a gap. A gap that ends the line stays.
fn join_close(marks: &mut Vec<Range<usize>>, line: &str) {
    let mut joined: Vec<Range<usize>> = Vec::with_capacity(marks.len());
    for range in marks.drain(..) {
        if let Some(last) = joined.last_mut() {
            let gap = &line[last.end..range.start];
            if gap.chars().count() == 1 {
                last.end = range.end;
                continue;
            }
        }
        joined.push(range);
    }
    *marks = joined;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(text: &str, marks: &[Range<usize>]) -> String {
        let mut out = String::new();
        for (at, c) in text.char_indices() {
            if marks.iter().any(|r| r.start == at) {
                out.push('[');
            }
            out.push(c);
            if marks.iter().any(|r| r.end == at + c.len_utf8()) {
                out.push(']');
            }
        }
        out
    }

    fn both(old: &str, new: &str) -> Option<(String, String)> {
        emphasis(old, new).map(|m| (marked(old, &m.old), marked(new, &m.new)))
    }

    #[test]
    fn marks_changed_words() {
        let cases = [
            (
                "let retries = 3;",
                "let retries = 5;",
                "let retries = [3];",
                "let retries = [5];",
            ),
            (
                "foo(a, b, c)",
                "foo(x, b, y)",
                "foo([a], b, [c])",
                "foo([x], b, [y])",
            ),
            (
                "old value here",
                "new thing here",
                "[old value] here",
                "[new thing] here",
            ),
            ("call(a)", "call(a, b)", "call(a)", "call(a[, b])"),
            (
                "let café = 1;",
                "let thé = 1;",
                "let [café] = 1;",
                "let [thé] = 1;",
            ),
            (
                "    sum += item;",
                "    sum += item * 2;",
                "    sum += item;",
                "    sum += item[ * 2];",
            ),
            ("same", "same", "same", "same"),
        ];
        for (old, new, want_old, want_new) in cases {
            assert_eq!(
                both(old, new),
                Some((want_old.to_owned(), want_new.to_owned())),
                "{old:?} against {new:?}"
            );
        }
    }

    #[test]
    fn lines_sharing_under_a_fifth_get_no_marks() {
        let cases = [
            ("let retries = 3;", "println!(\"done\");"),
            ("alpha beta gamma delta", "one two three four"),
            ("x", "y"),
        ];
        for (old, new) in cases {
            assert_eq!(emphasis(old, new), None, "{old:?} against {new:?}");
        }
        assert!(
            emphasis(
                "fn total(items: &[u32]) -> u32 {",
                "fn total(items: &[u64]) -> u64 {"
            )
            .is_some()
        );
    }

    #[test]
    fn long_lines_mark_between_shared_ends() {
        let old = format!("{} old {}", "a".repeat(MAX_WORD_DIFF), "z");
        let new = format!("{} new {}", "a".repeat(MAX_WORD_DIFF), "z");
        let marks = emphasis(&old, &new).unwrap();
        let at = MAX_WORD_DIFF + 1;
        let want = Range {
            start: at,
            end: at + 3,
        };
        assert_eq!(marks.old, std::slice::from_ref(&want));
        assert_eq!(marks.new, std::slice::from_ref(&want));
    }

    #[test]
    fn pairs_by_position_when_sides_match_in_length() {
        assert_eq!(
            pair(&["a", "b"], &["c", "d"]),
            [(Some(0), Some(0)), (Some(1), Some(1))]
        );
        assert_eq!(pair(&["a"], &[]), [(Some(0), None)]);
        assert_eq!(pair(&[], &["a", "b"]), [(None, Some(0)), (None, Some(1))]);
    }

    #[test]
    fn a_line_inserted_above_an_edit_shifts_the_pairing() {
        let old = ["    let total = sum(items);"];
        let new = ["", "    let total = sum(items) + tax;"];
        assert_eq!(pair(&old, &new), [(None, Some(0)), (Some(0), Some(1))]);

        let old = ["    debug();", "    let total = sum(items);"];
        let new = ["    let total = sum(items) + tax;"];
        assert_eq!(pair(&old, &new), [(Some(0), None), (Some(1), Some(0))]);

        let old = ["    let total = sum(items);", "    log(total);"];
        assert_eq!(pair(&old, &new), [(Some(0), Some(0)), (Some(1), None)]);
    }

    #[test]
    fn near_ties_keep_gits_order() {
        let old = ["import { a } from 'a';"];
        let new = ["import { b } from 'b';", "import { c } from 'c';"];
        assert_eq!(pair(&old, &new), [(Some(0), Some(0)), (None, Some(1))]);
        assert_eq!(
            pair(&["", "x();"], &["", "y();", "x();"]),
            [(Some(0), Some(0)), (Some(1), Some(1)), (None, Some(2))]
        );
    }
}

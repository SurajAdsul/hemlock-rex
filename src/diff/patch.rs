//! A unified diff, as `git diff` prints it, parsed into files and hunks.
//!
//! Git's own patch is the source of truth (see the architecture doc): line
//! numbers here match what `git diff` and GitHub show. Plain `diff -u`
//! output and `git format-patch` mail parse too; combined (merge) diffs are
//! refused.

use anyhow::{Result, bail};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    /// `None` for an added file.
    pub old_path: Option<String>,
    /// `None` for a deleted file.
    pub new_path: Option<String>,
    pub status: Status,
    /// Both set only when the mode changed.
    pub mode_change: Option<(String, String)>,
    /// The mode git reports for the file's new side (or old, when deleted),
    /// such as `120000` for a link.
    pub mode: Option<String>,
    /// Blob ids from the `index` line, as given (full with `--full-index`).
    pub old_id: Option<String>,
    pub new_id: Option<String>,
    pub body: Body,
    /// Changes whenever the file's part of the patch does, so a viewed mark
    /// lapses when the file changes again.
    pub fingerprint: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Modified,
    Added,
    Deleted,
    Renamed { similarity: u8 },
    Copied { similarity: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// No hunks for a pure rename, a mode change or an empty file.
    Text(Vec<Hunk>),
    Binary,
    /// An untracked file over the size cap, named but not read.
    TooLarge {
        bytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_len: u32,
    pub new_start: u32,
    pub new_len: u32,
    /// Git's function context from the `@@` line, such as `fn main() {`.
    pub context: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub kind: Kind,
    pub text: String,
    pub old_no: Option<u32>,
    pub new_no: Option<u32>,
    /// Followed by `\ No newline at end of file`.
    pub no_eol: bool,
}

/// What a diff line is; a comment keeps it with each line it's on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Context,
    Removed,
    Added,
}

impl FileDiff {
    /// The path to show and to anchor comments on: the new one, or the old
    /// one for a deleted file.
    pub fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    pub fn hunks(&self) -> &[Hunk] {
        match &self.body {
            Body::Text(hunks) => hunks,
            Body::Binary | Body::TooLarge { .. } => &[],
        }
    }

    /// Lines added and removed.
    pub fn counts(&self) -> (u32, u32) {
        let mut added = 0;
        let mut removed = 0;
        for line in self.hunks().iter().flat_map(|h| &h.lines) {
            match line.kind {
                Kind::Added => added += 1,
                Kind::Removed => removed += 1,
                Kind::Context => {}
            }
        }
        (added, removed)
    }
}

impl Diff {
    pub fn counts(&self) -> (u32, u32) {
        self.files.iter().fold((0, 0), |(a, r), file| {
            let (fa, fr) = file.counts();
            (a + fa, r + fr)
        })
    }
}

/// FNV-1a: stable across runs and Rust versions, unlike `DefaultHasher`.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Parses a unified diff. Text before the first file (a commit message, mail
/// headers) is skipped.
pub fn parse(text: &str) -> Result<Diff> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut parser = Parser {
        lines: &lines,
        at: 0,
        files: Vec::new(),
    };
    parser.run()?;
    Ok(Diff {
        files: parser.files,
    })
}

struct Parser<'a> {
    lines: &'a [&'a str],
    at: usize,
    files: Vec<FileDiff>,
}

/// A file being read: its header so far.
#[derive(Default)]
struct Header {
    git: bool,
    old_path: Option<String>,
    new_path: Option<String>,
    added: bool,
    deleted: bool,
    renamed: bool,
    copied: bool,
    similarity: u8,
    old_mode: Option<String>,
    new_mode: Option<String>,
    mode: Option<String>,
    old_id: Option<String>,
    new_id: Option<String>,
    binary: bool,
}

fn content(line: &str) -> &str {
    line.strip_suffix('\n').unwrap_or(line)
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.lines.get(self.at).map(|line| content(line))
    }

    fn run(&mut self) -> Result<()> {
        while let Some(line) = self.peek() {
            if line.starts_with("diff --cc ") || line.starts_with("diff --combined ") {
                bail!(
                    "this is a combined diff of a merge, which hl diff can't show; \
                     diff against one parent instead, such as `hl diff --range <merge>^1..<merge>`"
                );
            }
            if let Some(rest) = line.strip_prefix("diff --git ") {
                let start = self.at;
                self.at += 1;
                let (old, new) = git_header_paths(rest);
                let header = Header {
                    git: true,
                    old_path: old,
                    new_path: new,
                    ..Header::default()
                };
                self.file(header, start)?;
            } else if line.starts_with("--- ")
                && self
                    .lines
                    .get(self.at + 1)
                    .is_some_and(|next| next.starts_with("+++ "))
            {
                let start = self.at;
                self.file(Header::default(), start)?;
            } else {
                self.at += 1;
            }
        }
        Ok(())
    }

    /// Reads one file's header and hunks, starting after `diff --git` (or
    /// at `---` for a plain unified diff).
    fn file(&mut self, mut h: Header, start: usize) -> Result<()> {
        while let Some(line) = self.peek() {
            if line.starts_with("diff --git ") || line.starts_with("diff --cc ") {
                break;
            }
            if line.starts_with("@@ ") {
                break;
            }
            if line.starts_with("@@@") {
                bail!(
                    "line {}: a combined diff's hunk; hl diff can't show those",
                    self.at + 1
                );
            }
            if let Some(path) = line.strip_prefix("--- ") {
                h.old_path = side_path(path, h.git, 'a');
                if h.old_path.is_none() {
                    h.added = true;
                }
            } else if let Some(path) = line.strip_prefix("+++ ") {
                h.new_path = side_path(path, h.git, 'b');
                if h.new_path.is_none() {
                    h.deleted = true;
                }
                if !h.git {
                    self.at += 1;
                    break;
                }
            } else if !h.git {
                break;
            } else if let Some(mode) = line.strip_prefix("new file mode ") {
                h.added = true;
                h.mode = Some(mode.to_owned());
            } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
                h.deleted = true;
                h.mode = Some(mode.to_owned());
            } else if let Some(mode) = line.strip_prefix("old mode ") {
                h.old_mode = Some(mode.to_owned());
            } else if let Some(mode) = line.strip_prefix("new mode ") {
                h.new_mode = Some(mode.to_owned());
                h.mode = Some(mode.to_owned());
            } else if let Some(n) = line.strip_prefix("similarity index ") {
                h.similarity = n.trim_end_matches('%').parse().unwrap_or(0);
            } else if let Some(path) = line.strip_prefix("rename from ") {
                h.renamed = true;
                h.old_path = Some(unquote(path));
            } else if let Some(path) = line.strip_prefix("rename to ") {
                h.renamed = true;
                h.new_path = Some(unquote(path));
            } else if let Some(path) = line.strip_prefix("copy from ") {
                h.copied = true;
                h.old_path = Some(unquote(path));
            } else if let Some(path) = line.strip_prefix("copy to ") {
                h.copied = true;
                h.new_path = Some(unquote(path));
            } else if let Some(rest) = line.strip_prefix("index ") {
                let (ids, mode) = rest.split_once(' ').unwrap_or((rest, ""));
                if let Some((old, new)) = ids.split_once("..") {
                    h.old_id = Some(old.to_owned()).filter(|id| !is_null_id(id));
                    h.new_id = Some(new.to_owned()).filter(|id| !is_null_id(id));
                }
                if !mode.is_empty() {
                    h.mode = Some(mode.to_owned());
                }
            } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
                h.binary = true;
            }
            self.at += 1;
        }
        let mut hunks = Vec::new();
        while self.peek().is_some_and(|line| line.starts_with("@@ ")) {
            hunks.push(self.hunk()?);
        }
        if h.binary {
            // A `GIT binary patch` body runs until the next file.
            while self
                .peek()
                .is_some_and(|line| !line.starts_with("diff --git "))
            {
                self.at += 1;
            }
        }
        let section = self.lines[start..self.at].concat();
        self.files.push(finish(h, hunks, fnv1a(section.as_bytes())));
        Ok(())
    }

    fn hunk(&mut self) -> Result<Hunk> {
        let header_at = self.at + 1;
        let header = self.peek().unwrap_or_default();
        let Some((old_start, old_len, new_start, new_len, context)) = hunk_header(header) else {
            bail!("line {header_at}: can't read the hunk header {header:?}");
        };
        self.at += 1;
        let mut lines: Vec<Line> = Vec::new();
        let (mut old_left, mut new_left) = (old_len, new_len);
        let (mut old_no, mut new_no) = (old_start, new_start);
        while old_left > 0 || new_left > 0 {
            let Some(raw) = self.lines.get(self.at) else {
                bail!("line {header_at}: the patch ends inside this hunk");
            };
            let line = content(raw);
            self.at += 1;
            let (kind, text) = match line.as_bytes().first() {
                // `diff.suppressBlankEmpty` prints an empty context line bare.
                None => (Kind::Context, ""),
                Some(b' ') => (Kind::Context, &line[1..]),
                Some(b'-') => (Kind::Removed, &line[1..]),
                Some(b'+') => (Kind::Added, &line[1..]),
                Some(b'\\') => {
                    if let Some(last) = lines.last_mut() {
                        last.no_eol = true;
                    }
                    continue;
                }
                Some(_) => bail!(
                    "line {}: expected a context, removed or added line in the hunk at line {header_at}, got {line:?}",
                    self.at
                ),
            };
            let (old, new) = match kind {
                Kind::Context => (Some(old_no), Some(new_no)),
                Kind::Removed => (Some(old_no), None),
                Kind::Added => (None, Some(new_no)),
            };
            if old.is_some() {
                if old_left == 0 {
                    bail!(
                        "line {}: more old lines than the hunk at line {header_at} says",
                        self.at
                    );
                }
                old_left -= 1;
                old_no += 1;
            }
            if new.is_some() {
                if new_left == 0 {
                    bail!(
                        "line {}: more new lines than the hunk at line {header_at} says",
                        self.at
                    );
                }
                new_left -= 1;
                new_no += 1;
            }
            lines.push(Line {
                kind,
                text: text.to_owned(),
                old_no: old,
                new_no: new,
                no_eol: false,
            });
        }
        if self.peek().is_some_and(|line| line.starts_with('\\')) {
            self.at += 1;
            if let Some(last) = lines.last_mut() {
                last.no_eol = true;
            }
        }
        Ok(Hunk {
            old_start,
            old_len,
            new_start,
            new_len,
            context,
            lines,
        })
    }
}

fn finish(h: Header, hunks: Vec<Hunk>, fingerprint: u64) -> FileDiff {
    let status = if h.added {
        Status::Added
    } else if h.deleted {
        Status::Deleted
    } else if h.renamed {
        Status::Renamed {
            similarity: h.similarity,
        }
    } else if h.copied {
        Status::Copied {
            similarity: h.similarity,
        }
    } else {
        Status::Modified
    };
    let (old_path, new_path) = match status {
        Status::Added => (None, h.new_path.or(h.old_path)),
        Status::Deleted => (h.old_path.or(h.new_path), None),
        _ => {
            let new = h.new_path.or_else(|| h.old_path.clone());
            (h.old_path.or_else(|| new.clone()), new)
        }
    };
    FileDiff {
        old_path,
        new_path,
        status,
        mode_change: h.old_mode.zip(h.new_mode),
        mode: h.mode,
        old_id: h.old_id,
        new_id: h.new_id,
        body: if h.binary {
            Body::Binary
        } else {
            Body::Text(hunks)
        },
        fingerprint,
    }
}

fn is_null_id(id: &str) -> bool {
    id.bytes().all(|b| b == b'0')
}

/// `@@ -3,7 +3,8 @@ fn main() {` into its numbers and context. A count left
/// out means 1.
fn hunk_header(line: &str) -> Option<(u32, u32, u32, u32, String)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, context) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((start, len)) => Some((start.parse().ok()?, len.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = range(old)?;
    let (new_start, new_len) = range(new)?;
    Some((
        old_start,
        old_len,
        new_start,
        new_len,
        context.strip_prefix(' ').unwrap_or(context).to_owned(),
    ))
}

/// A `---` or `+++` path: `None` for `/dev/null`. Git puts a tab after a
/// name with a space in it; `diff -u` puts a tab and a timestamp.
fn side_path(raw: &str, git: bool, prefix: char) -> Option<String> {
    let path = if raw.starts_with('"') {
        unquote(raw)
    } else {
        raw.split('\t').next().unwrap_or(raw).to_owned()
    };
    if path == "/dev/null" {
        return None;
    }
    let stripped = path.strip_prefix(prefix).and_then(|p| p.strip_prefix('/'));
    match stripped {
        Some(p) if git || !p.is_empty() => Some(p.to_owned()),
        _ => Some(path),
    }
}

/// The paths in `diff --git a/x b/y`, used when no `---`/`+++` or rename
/// lines follow (a binary file, a mode change, an empty file). Unquoted
/// names with spaces are split where both halves name the same file.
fn git_header_paths(rest: &str) -> (Option<String>, Option<String>) {
    let strip = |p: String, prefix: &str| p.strip_prefix(prefix).map(str::to_owned).unwrap_or(p);
    if rest.starts_with('"') {
        let (first, tail) = split_quoted(rest);
        let second = tail.trim_start();
        let second = if second.starts_with('"') {
            unquote(second)
        } else {
            second.to_owned()
        };
        return (Some(strip(first, "a/")), Some(strip(second, "b/")));
    }
    if let Some(at) = rest.find(" \"b/") {
        return (
            Some(strip(rest[..at].to_owned(), "a/")),
            Some(strip(unquote(&rest[at + 1..]), "b/")),
        );
    }
    // `a/<p> b/<p>`: the same name twice.
    if rest.len() >= 5 && (rest.len() - 5).is_multiple_of(2) {
        let half = (rest.len() - 5) / 2;
        if rest.is_char_boundary(2 + half)
            && rest.starts_with("a/")
            && rest[2 + half..].starts_with(" b/")
            && rest[2..2 + half] == rest[5 + half..]
        {
            let path = rest[2..2 + half].to_owned();
            return (Some(path.clone()), Some(path));
        }
    }
    match rest.split_once(" b/") {
        Some((old, new)) => (Some(strip(old.to_owned(), "a/")), Some(new.to_owned())),
        None => (None, None),
    }
}

/// The C-quoted string at the start of `s` and what follows it.
fn split_quoted(s: &str) -> (String, &str) {
    let bytes = s.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return (unquote(&s[..=i]), &s[i + 1..]),
            _ => i += 1,
        }
    }
    (unquote(s), "")
}

/// Git's C-style quoting (`"caf\303\251.txt"`) undone; an unquoted name is
/// returned as is.
pub fn unquote(s: &str) -> String {
    let Some(inner) = s.strip_prefix('"') else {
        return s.to_owned();
    };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = Vec::with_capacity(inner.len());
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 == bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let escaped = bytes[i + 1];
        i += 2;
        let byte = match escaped {
            b'a' => 0x07,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 0x0b,
            b'0'..=b'7' => {
                let mut value = u32::from(escaped - b'0');
                for _ in 0..2 {
                    match bytes.get(i) {
                        Some(d @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(d - b'0');
                            i += 1;
                        }
                        _ => break,
                    }
                }
                value as u8
            }
            other => other,
        };
        out.push(byte);
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Diff {
        let path = format!("{}/src/diff/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn file<'a>(diff: &'a Diff, path: &str) -> &'a FileDiff {
        diff.files
            .iter()
            .find(|f| f.path() == path)
            .unwrap_or_else(|| panic!("no {path} in {:?}", paths(diff)))
    }

    fn paths(diff: &Diff) -> Vec<&str> {
        diff.files.iter().map(FileDiff::path).collect()
    }

    #[test]
    fn reads_every_file_of_a_real_git_diff() {
        let diff = fixture("mixed.diff");
        assert_eq!(
            paths(&diff),
            [
                "added.txt",
                "blob.bin",
                "counted.txt",
                "doomed.txt",
                "empty.txt",
                "lib.rs",
                "run.sh",
                "tail.txt",
                "thé.txt",
                "with space.txt",
            ]
        );
        assert_eq!(diff.counts(), (7, 6));
    }

    #[test]
    fn hunks_carry_line_numbers_and_function_context() {
        let diff = fixture("mixed.diff");
        let lib = file(&diff, "lib.rs");
        assert_eq!(lib.status, Status::Modified);
        let hunks = lib.hunks();
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].context, "use std::fmt;");
        assert_eq!(hunks[1].context, "fn unchanged_four() {}");
        assert_eq!(
            (
                hunks[1].old_start,
                hunks[1].old_len,
                hunks[1].new_start,
                hunks[1].new_len
            ),
            (15, 6, 15, 6)
        );
        let changed: Vec<(Kind, Option<u32>, Option<u32>, &str)> = hunks[1]
            .lines
            .iter()
            .filter(|l| l.kind != Kind::Context)
            .map(|l| (l.kind, l.old_no, l.new_no, l.text.as_str()))
            .collect();
        assert_eq!(
            changed,
            [
                (Kind::Removed, Some(18), None, "    let retries = 3;"),
                (Kind::Added, None, Some(18), "    let retries = 5;"),
            ]
        );
        let blank = &hunks[1].lines[1];
        assert_eq!(
            (blank.kind, blank.text.as_str(), blank.new_no),
            (Kind::Context, "", Some(16))
        );
    }

    #[test]
    fn renames_copies_and_their_similarity() {
        let diff = fixture("mixed.diff");
        let counted = file(&diff, "counted.txt");
        assert_eq!(counted.status, Status::Renamed { similarity: 92 });
        assert_eq!(counted.old_path.as_deref(), Some("numbers.txt"));
        assert_eq!(counted.counts(), (1, 1));

        let the = file(&diff, "thé.txt");
        assert_eq!(the.status, Status::Renamed { similarity: 100 });
        assert_eq!(the.old_path.as_deref(), Some("café.txt"));
        assert!(the.hunks().is_empty());

        let copy = fixture("copy.diff");
        let copied = file(&copy, "lib_copy.rs");
        assert_eq!(copied.status, Status::Copied { similarity: 100 });
        assert_eq!(copied.old_path.as_deref(), Some("lib.rs"));
    }

    #[test]
    fn new_deleted_empty_binary_and_mode_changes() {
        let diff = fixture("mixed.diff");
        let added = file(&diff, "added.txt");
        assert_eq!(
            (added.status, added.old_path.as_deref()),
            (Status::Added, None)
        );
        assert_eq!(added.mode.as_deref(), Some("100644"));
        assert_eq!(added.counts(), (2, 0));

        let doomed = file(&diff, "doomed.txt");
        assert_eq!(
            (doomed.status, doomed.new_path.as_deref()),
            (Status::Deleted, None)
        );
        assert_eq!(doomed.new_id, None);
        assert_eq!(doomed.counts(), (0, 1));

        let empty = file(&diff, "empty.txt");
        assert_eq!(empty.status, Status::Added);
        assert_eq!(empty.body, Body::Text(vec![]));

        let blob = file(&diff, "blob.bin");
        assert_eq!((blob.status, &blob.body), (Status::Modified, &Body::Binary));
        assert_eq!(
            blob.new_id.as_deref(),
            Some("103c9417553d5fd411ad26b244fc56f4e7606584")
        );

        let run = file(&diff, "run.sh");
        assert_eq!(
            run.mode_change,
            Some(("100644".to_owned(), "100755".to_owned()))
        );
        assert!(run.hunks().is_empty());
    }

    #[test]
    fn no_newline_at_end_of_file_marks_its_line() {
        let diff = fixture("mixed.diff");
        let lines = &file(&diff, "tail.txt").hunks()[0].lines;
        assert!(lines.iter().all(|l| l.no_eol), "{lines:?}");

        let eol = fixture("eol.diff");
        let lines = &eol.files[0].hunks()[0].lines;
        let marks: Vec<(Kind, bool)> = lines.iter().map(|l| (l.kind, l.no_eol)).collect();
        assert_eq!(marks, [(Kind::Removed, true), (Kind::Added, false)]);
    }

    #[test]
    fn paths_with_spaces_and_quotes() {
        let diff = fixture("mixed.diff");
        let spaced = file(&diff, "with space.txt");
        assert_eq!(spaced.old_path.as_deref(), Some("with space.txt"));
        assert_eq!(unquote(r#""tab\there \"q\" \\""#), "tab\there \"q\" \\");
        assert_eq!(
            git_header_paths("a/a b.txt b/a b.txt"),
            (Some("a b.txt".into()), Some("a b.txt".into()))
        );
        assert_eq!(
            git_header_paths(r#""a/x\"y" "b/z""#),
            (Some("x\"y".into()), Some("z".into()))
        );
    }

    #[test]
    fn combined_diffs_are_refused_with_a_way_out() {
        let path = format!(
            "{}/src/diff/fixtures/combined.diff",
            env!("CARGO_MANIFEST_DIR")
        );
        let err = parse(&std::fs::read_to_string(path).unwrap()).unwrap_err();
        assert!(err.to_string().contains("combined diff"), "{err}");
        assert!(err.to_string().contains("^1"), "{err}");
    }

    #[test]
    fn plain_unified_diffs_and_mail_parse_too() {
        let plain = "--- old/a.c\t2024-01-01 00:00:00\n+++ new/a.c\t2024-01-02 00:00:00\n@@ -1,2 +1,2 @@\n-x\n+y\n z\n";
        let diff = parse(plain).unwrap();
        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path(), "new/a.c");
        assert_eq!(diff.files[0].counts(), (1, 1));

        let mail = "From abc Mon Sep 17 00:00:00 2001\nSubject: [PATCH] x\n\n---\n a | 2 +-\n\ndiff --git a/a b/a\nindex 1..2 100644\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n-- \n2.50.1\n\n";
        let diff = parse(mail).unwrap();
        assert_eq!(paths(&diff), ["a"]);
        assert_eq!(diff.files[0].hunks()[0].lines.len(), 2);
    }

    #[test]
    fn a_short_hunk_is_an_error_not_a_guess() {
        let err = parse("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,3 +1,3 @@\n x\n").unwrap_err();
        assert!(err.to_string().contains("ends inside"), "{err}");
    }

    #[test]
    fn the_fingerprint_follows_the_file_content() {
        let one = parse("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n").unwrap();
        let two = parse("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+z\n").unwrap();
        assert_ne!(one.files[0].fingerprint, two.files[0].fingerprint);
        assert_eq!(
            one,
            parse("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n").unwrap()
        );
    }
}

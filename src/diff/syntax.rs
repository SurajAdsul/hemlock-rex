//! Syntax colours and code structure from tree-sitter. Each side of a
//! changed file is parsed whole, the first time one of its rows is drawn,
//! so multi-line strings and comments colour right while opening a big
//! diff costs nothing extra. Tokens take the terminal's 16-colour palette,
//! so they follow the Rex theme; identifiers keep the default colour.
//!
//! The parse tree also gives the structure: the functions, types and
//! modules each line sits in, for fold labels, sticky scope lines, the
//! outline and the context sent with an ask.

use super::Loaded;
use super::comments::Side;
use super::patch::Diff;
use ratatui::style::Color;
use std::cell::{Cell, OnceCell};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};
use tree_sitter_language::LanguageFn;

/// A side larger than this shows plain, so no single draw stalls.
const MAX_PARSE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Token {
    Keyword,
    String,
    /// Escapes, regexes and other special strings.
    Escape,
    Comment,
    Type,
    Function,
    /// Numbers, booleans and named constants.
    Constant,
    Attribute,
}

impl Token {
    pub fn colour(self) -> Color {
        match self {
            Token::Keyword => Color::Magenta,
            Token::String => Color::Green,
            Token::Escape | Token::Constant | Token::Attribute => Color::Cyan,
            Token::Comment => Color::DarkGray,
            Token::Type => Color::Yellow,
            Token::Function => Color::Blue,
        }
    }
}

/// The capture names highlighting recognises, and their token. A capture
/// takes the longest name here that it starts with, so `keyword.return`
/// is a keyword. Names with no token reset to the default colour inside
/// an outer capture, such as a variable interpolated into a string.
const NAMES: &[(&str, Option<Token>)] = &[
    ("attribute", Some(Token::Attribute)),
    ("boolean", Some(Token::Constant)),
    ("character", Some(Token::String)),
    ("comment", Some(Token::Comment)),
    ("conditional", Some(Token::Keyword)),
    ("constant", Some(Token::Constant)),
    ("constructor", Some(Token::Type)),
    ("embedded", None),
    ("escape", Some(Token::Escape)),
    ("exception", Some(Token::Keyword)),
    ("float", Some(Token::Constant)),
    ("function", Some(Token::Function)),
    ("include", Some(Token::Keyword)),
    ("keyword", Some(Token::Keyword)),
    ("label", Some(Token::Constant)),
    ("module", None),
    ("namespace", None),
    ("number", Some(Token::Constant)),
    ("operator", None),
    ("parameter", None),
    ("property", None),
    ("punctuation", None),
    ("repeat", Some(Token::Keyword)),
    ("storageclass", Some(Token::Keyword)),
    ("string", Some(Token::String)),
    ("string.escape", Some(Token::Escape)),
    ("string.regex", Some(Token::Escape)),
    ("string.regexp", Some(Token::Escape)),
    ("string.special", Some(Token::Escape)),
    ("tag", Some(Token::Function)),
    ("tag.attribute", Some(Token::Attribute)),
    ("text.literal", Some(Token::String)),
    ("text.reference", Some(Token::Constant)),
    ("text.title", Some(Token::Function)),
    ("text.uri", Some(Token::Escape)),
    ("type", Some(Token::Type)),
    ("variable", None),
    ("variable.builtin", Some(Token::Keyword)),
];

/// The structure queries name a definition `@definition.<kind>` and its
/// name `@name`, as tree-sitter's tags queries do; these fill gaps in the
/// grammars' own tags.
const RUST_SCOPES: &str = "(impl_item type: (_) @name) @definition.impl";
const BASH_SCOPES: &str = "(function_definition name: (word) @name) @definition.function";

/// A language compiled in.
struct Spec {
    /// The name injections ask for, such as `javascript` in HTML.
    name: &'static str,
    /// File extensions, and whole file names.
    files: &'static [&'static str],
    language: LanguageFn,
    /// Joined in order; an earlier pattern wins over a later one.
    highlights: &'static [&'static str],
    injections: &'static str,
    locals: &'static [&'static str],
    structure: &'static [&'static str],
}

const SPECS: &[Spec] = &[
    Spec {
        name: "rust",
        files: &["rs"],
        language: tree_sitter_rust::LANGUAGE,
        highlights: &[tree_sitter_rust::HIGHLIGHTS_QUERY],
        injections: tree_sitter_rust::INJECTIONS_QUERY,
        locals: &[],
        structure: &[tree_sitter_rust::TAGS_QUERY, RUST_SCOPES],
    },
    Spec {
        name: "typescript",
        files: &["ts", "mts", "cts"],
        language: tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        highlights: &[
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
            tree_sitter_javascript::HIGHLIGHT_QUERY,
        ],
        injections: tree_sitter_javascript::INJECTIONS_QUERY,
        locals: &[
            tree_sitter_typescript::LOCALS_QUERY,
            tree_sitter_javascript::LOCALS_QUERY,
        ],
        structure: &[
            tree_sitter_typescript::TAGS_QUERY,
            tree_sitter_javascript::TAGS_QUERY,
        ],
    },
    Spec {
        name: "tsx",
        files: &["tsx"],
        language: tree_sitter_typescript::LANGUAGE_TSX,
        highlights: &[
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
            tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
            tree_sitter_javascript::HIGHLIGHT_QUERY,
        ],
        injections: tree_sitter_javascript::INJECTIONS_QUERY,
        locals: &[tree_sitter_javascript::LOCALS_QUERY],
        structure: &[
            tree_sitter_typescript::TAGS_QUERY,
            tree_sitter_javascript::TAGS_QUERY,
        ],
    },
    Spec {
        name: "javascript",
        files: &["js", "mjs", "cjs", "jsx"],
        language: tree_sitter_javascript::LANGUAGE,
        highlights: &[
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
        ],
        injections: tree_sitter_javascript::INJECTIONS_QUERY,
        locals: &[tree_sitter_javascript::LOCALS_QUERY],
        structure: &[tree_sitter_javascript::TAGS_QUERY],
    },
    Spec {
        name: "json",
        files: &["json", "jsonc"],
        language: tree_sitter_json::LANGUAGE,
        highlights: &[tree_sitter_json::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "python",
        files: &["py", "pyi"],
        language: tree_sitter_python::LANGUAGE,
        highlights: &[tree_sitter_python::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[tree_sitter_python::TAGS_QUERY],
    },
    Spec {
        name: "go",
        files: &["go"],
        language: tree_sitter_go::LANGUAGE,
        highlights: &[tree_sitter_go::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[tree_sitter_go::TAGS_QUERY],
    },
    Spec {
        name: "css",
        files: &["css"],
        language: tree_sitter_css::LANGUAGE,
        highlights: &[tree_sitter_css::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "html",
        files: &["html", "htm"],
        language: tree_sitter_html::LANGUAGE,
        highlights: &[tree_sitter_html::HIGHLIGHTS_QUERY],
        injections: tree_sitter_html::INJECTIONS_QUERY,
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "toml",
        files: &["toml", "Cargo.lock"],
        language: tree_sitter_toml_ng::LANGUAGE,
        highlights: &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "bash",
        files: &["sh", "bash", "zsh", ".bashrc", ".zshrc", ".profile"],
        language: tree_sitter_bash::LANGUAGE,
        highlights: &[tree_sitter_bash::HIGHLIGHT_QUERY],
        injections: "",
        locals: &[],
        structure: &[BASH_SCOPES],
    },
    Spec {
        name: "markdown",
        files: &["md", "markdown"],
        language: tree_sitter_md::LANGUAGE,
        highlights: &[tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
        injections: tree_sitter_md::INJECTION_QUERY_BLOCK,
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "markdown_inline",
        files: &[],
        language: tree_sitter_md::INLINE_LANGUAGE,
        highlights: &[tree_sitter_md::HIGHLIGHT_QUERY_INLINE],
        injections: tree_sitter_md::INJECTION_QUERY_INLINE,
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "java",
        files: &["java"],
        language: tree_sitter_java::LANGUAGE,
        highlights: &[tree_sitter_java::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[tree_sitter_java::TAGS_QUERY],
    },
    Spec {
        name: "c",
        files: &["c", "h"],
        language: tree_sitter_c::LANGUAGE,
        highlights: &[tree_sitter_c::HIGHLIGHT_QUERY],
        injections: "",
        locals: &[],
        structure: &[tree_sitter_c::TAGS_QUERY],
    },
    Spec {
        name: "yaml",
        files: &["yml", "yaml"],
        language: tree_sitter_yaml::LANGUAGE,
        highlights: &[tree_sitter_yaml::HIGHLIGHTS_QUERY],
        injections: "",
        locals: &[],
        structure: &[],
    },
    Spec {
        name: "php",
        files: &["php"],
        language: tree_sitter_php::LANGUAGE_PHP,
        highlights: &[tree_sitter_php::HIGHLIGHTS_QUERY],
        injections: tree_sitter_php::INJECTIONS_QUERY,
        locals: &[],
        structure: &[tree_sitter_php::TAGS_QUERY],
    },
];

/// A language's queries, compiled on first use.
struct Compiled {
    language: Language,
    highlight: HighlightConfiguration,
    structure: Option<Query>,
}

fn slot(index: usize) -> Option<&'static OnceLock<Option<Compiled>>> {
    static ALL: OnceLock<Vec<OnceLock<Option<Compiled>>>> = OnceLock::new();
    let all = ALL.get_or_init(|| SPECS.iter().map(|_| OnceLock::new()).collect());
    all.get(index)
}

fn compiled(index: usize) -> Option<&'static Compiled> {
    settle(slot(index)?, || compile(&SPECS[index]))
}

/// What `slot` holds, made by `make` the first time. A `make` that panics
/// settles it to nothing, so its language shows plain, instead of leaving
/// it empty for every later caller to wait on or panic in again.
fn settle<T>(slot: &OnceLock<Option<T>>, make: impl FnOnce() -> Option<T>) -> Option<&T> {
    slot.get_or_init(|| crate::panics::catch(make).ok().flatten())
        .as_ref()
}

fn compile(spec: &Spec) -> Option<Compiled> {
    let language: Language = spec.language.into();
    let mut highlight = HighlightConfiguration::new(
        language.clone(),
        spec.name,
        &spec.highlights.concat(),
        spec.injections,
        &spec.locals.concat(),
    )
    .ok()?;
    let names: Vec<&str> = NAMES.iter().map(|(name, _)| *name).collect();
    highlight.configure(&names);
    let structure = (!spec.structure.is_empty())
        .then(|| Query::new(&language, &spec.structure.join("\n")).ok())
        .flatten();
    Some(Compiled {
        language,
        highlight,
        structure,
    })
}

/// Compiles the queries of the languages `diff`'s files are in, on a
/// thread of its own, so they're ready, or nearly, by the first draw.
pub fn warm(diff: &Diff) {
    let mut wanted: Vec<usize> = diff
        .files
        .iter()
        .filter_map(|f| language_of(f.path()))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    if !wanted.is_empty() {
        // A compile that panics settles its language to plain text.
        crate::panics::spawn(
            move || {
                for index in wanted {
                    compiled(index);
                }
            },
            |_| {},
        );
    }
}

/// The language a file is in, by its name or extension.
fn language_of(path: &str) -> Option<usize> {
    let path = Path::new(path);
    let name = path.file_name()?.to_str()?;
    let ext = path.extension().and_then(|e| e.to_str());
    SPECS
        .iter()
        .position(|spec| spec.files.iter().any(|f| *f == name || Some(*f) == ext))
}

/// The language a name or extension stands for, such as `rust` or `rs`.
fn named(name: &str) -> Option<usize> {
    let name = name.to_ascii_lowercase();
    SPECS
        .iter()
        .position(|s| s.name == name || s.files.contains(&name.as_str()))
}

fn by_name(name: &str) -> Option<&'static HighlightConfiguration> {
    Some(&compiled(named(name)?)?.highlight)
}

/// A snippet's colours, as [`snippet`] finds them.
pub enum Snippet<T = Vec<Vec<Span>>> {
    /// The coloured runs of each line.
    Coloured(T),
    /// A language not compiled in, or too much code.
    Plain,
    /// Coloured, but without a language embedded in it, such as HTML's
    /// `<script>`, whose queries are compiling on a thread; ask again soon.
    Partial(T),
    /// The language's queries are compiling on a thread; ask again soon.
    Compiling,
}

/// The colours of a snippet in `language`, a name or extension such as a
/// Markdown fence gives (`rust`, `ts`, `sh`). A language's queries take
/// up to ~50 ms to compile the first time, so that happens on a thread
/// rather than in a draw.
pub fn snippet(language: &str, lines: &[String]) -> Snippet {
    let Some(index) = named(language) else {
        return Snippet::Plain;
    };
    let Poll::Ready(compiled) = poll(index) else {
        return Snippet::Compiling;
    };
    let Some(compiled) = compiled else {
        return Snippet::Plain;
    };
    let source = lines.join("\n");
    if source.len() > MAX_PARSE_BYTES {
        return Snippet::Plain;
    }
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0;
    for line in lines {
        starts.push(at);
        at += line.len() + 1;
    }
    let waiting = Cell::new(false);
    let colours = highlight(compiled, &source, &starts, |name| {
        match poll(named(name)?) {
            Poll::Ready(compiled) => Some(&compiled?.highlight),
            Poll::Pending => {
                waiting.set(true);
                None
            }
        }
    });
    match waiting.get() {
        true => Snippet::Partial(colours),
        false => Snippet::Coloured(colours),
    }
}

/// Language `index`'s queries if they're compiled, or `Pending` while
/// they compile on a thread, which the first call starts.
fn poll(index: usize) -> Poll<Option<&'static Compiled>> {
    const _: () = assert!(SPECS.len() <= 64, "STARTED has a bit per language");
    static STARTED: AtomicU64 = AtomicU64::new(0);
    let Some(slot) = slot(index) else {
        return Poll::Ready(None);
    };
    if let Some(compiled) = slot.get() {
        return Poll::Ready(compiled.as_ref());
    }
    if STARTED.fetch_or(1 << index, Ordering::Relaxed) & (1 << index) == 0 {
        crate::panics::spawn(
            move || {
                compiled(index);
            },
            |_| {},
        );
    }
    Poll::Pending
}

/// A coloured run of a line, in bytes from the line's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub token: Token,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    Function,
    Type,
    Module,
}

/// A function, type or module, by the lines it spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub kind: ScopeKind,
    pub name: String,
    /// First and last line, from 1.
    pub start: u32,
    pub end: u32,
    /// Its first line, trimmed, without an opening brace or colon.
    pub header: String,
    /// How many scopes it sits in.
    pub depth: usize,
}

/// One side of a file, parsed.
#[derive(Debug, Default)]
pub struct Parsed {
    lines: Vec<Vec<Span>>,
    scopes: Vec<Scope>,
    /// The language has a structure query, so no scope means top level.
    structured: bool,
}

impl Parsed {
    /// The coloured runs of line `no` (from 1).
    pub fn tokens(&self, no: u32) -> &[Span] {
        no.checked_sub(1)
            .and_then(|i| self.lines.get(i as usize))
            .map_or(&[], Vec::as_slice)
    }

    /// Every scope, in file order, outer before inner.
    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub fn structured(&self) -> bool {
        self.structured
    }

    /// The innermost scope holding line `no`.
    pub fn enclosing(&self, no: u32) -> Option<&Scope> {
        self.scopes
            .iter()
            .filter(|s| s.start <= no && no <= s.end)
            .max_by_key(|s| s.depth)
    }

    /// The scopes holding line `no` that start above it, outermost first:
    /// the headers to pin while `no` is the top line.
    pub fn sticky(&self, no: u32) -> Vec<&Scope> {
        self.scopes
            .iter()
            .filter(|s| s.start < no && no <= s.end)
            .collect()
    }
}

/// Colours and structure for `lines` in language `index`, or `None` when
/// the language's queries don't compile.
fn parse(index: usize, lines: &[String]) -> Option<Parsed> {
    let compiled = compiled(index)?;
    let source = lines.join("\n");
    if source.len() > MAX_PARSE_BYTES {
        return None;
    }
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0;
    for line in lines {
        starts.push(at);
        at += line.len() + 1;
    }
    Some(Parsed {
        lines: highlight(compiled, &source, &starts, by_name),
        scopes: scopes(compiled, &source, lines),
        structured: compiled.structure.is_some(),
    })
}

/// The coloured runs of each line of `source`, which start at `starts`;
/// `inject` gives the queries of a language embedded in it, by name.
fn highlight(
    compiled: &Compiled,
    source: &str,
    starts: &[usize],
    mut inject: impl FnMut(&str) -> Option<&'static HighlightConfiguration>,
) -> Vec<Vec<Span>> {
    let mut lines: Vec<Vec<Span>> = vec![Vec::new(); starts.len()];
    let mut highlighter = Highlighter::new();
    let Ok(events) = highlighter.highlight(&compiled.highlight, source.as_bytes(), None, |name| {
        inject(name)
    }) else {
        return lines;
    };
    let mut stack: Vec<Option<Token>> = Vec::new();
    let mut line = 0;
    for event in events {
        match event {
            Ok(HighlightEvent::HighlightStart(h)) => {
                stack.push(NAMES.get(h.0).and_then(|(_, token)| *token));
            }
            Ok(HighlightEvent::HighlightEnd) => {
                stack.pop();
            }
            Ok(HighlightEvent::Source { start, end }) => {
                let Some(Some(token)) = stack.last().copied() else {
                    continue;
                };
                let mut from = start;
                while from < end {
                    while line + 1 < starts.len() && starts[line + 1] <= from {
                        line += 1;
                    }
                    let line_end = starts.get(line + 1).map_or(source.len(), |s| s - 1);
                    let to = end.min(line_end);
                    if to > from {
                        lines[line].push(Span {
                            start: from - starts[line],
                            end: to - starts[line],
                            token,
                        });
                    }
                    from = to.max(from) + 1;
                }
            }
            Err(_) => break,
        }
    }
    lines
}

fn scopes(compiled: &Compiled, source: &str, lines: &[String]) -> Vec<Scope> {
    let Some(query) = &compiled.structure else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&compiled.language).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let names = query.capture_names();
    let mut found: Vec<(usize, usize, Scope)> = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), source.as_bytes());
    while let Some(m) = matches.next() {
        let mut definition = None;
        let mut name = None;
        for capture in m.captures {
            let capture_name = names[capture.index as usize];
            if capture_name == "name" {
                name = capture.node.utf8_text(source.as_bytes()).ok();
            } else if let Some(kind) = capture_name.strip_prefix("definition.") {
                definition = scope_kind(kind).map(|k| (k, capture.node));
            }
        }
        let Some((kind, node)) = definition else {
            continue;
        };
        if found
            .iter()
            .any(|(start, end, _)| (*start, *end) == (node.start_byte(), node.end_byte()))
        {
            continue;
        }
        let start = node.start_position().row;
        let end = node.end_position().row;
        found.push((
            node.start_byte(),
            node.end_byte(),
            Scope {
                kind,
                name: name.unwrap_or_default().to_owned(),
                start: u32::try_from(start + 1).unwrap_or(u32::MAX),
                end: u32::try_from(end + 1).unwrap_or(u32::MAX),
                header: header(lines.get(start).map_or("", String::as_str)),
                depth: 0,
            },
        ));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut open: Vec<usize> = Vec::new();
    let mut out = Vec::with_capacity(found.len());
    for (start, end, mut scope) in found {
        while open.last().is_some_and(|&outer_end| outer_end <= start) {
            open.pop();
        }
        scope.depth = open.len();
        open.push(end);
        out.push(scope);
    }
    out
}

fn scope_kind(kind: &str) -> Option<ScopeKind> {
    match kind {
        "function" | "method" | "macro" => Some(ScopeKind::Function),
        "class" | "interface" | "type" | "impl" | "struct" | "enum" | "object" => {
            Some(ScopeKind::Type)
        }
        "module" | "namespace" => Some(ScopeKind::Module),
        _ => None,
    }
}

fn header(line: &str) -> String {
    let trimmed = line.trim();
    let trimmed = trimmed
        .strip_suffix('{')
        .or_else(|| trimmed.strip_suffix(':'))
        .unwrap_or(trimmed);
    trimmed.trim_end().to_owned()
}

/// Every file's colours and structure, parsed as they're first asked for.
#[derive(Default)]
pub struct Syntax {
    loaded: Option<Arc<Loaded>>,
    files: Vec<FileSyntax>,
}

struct FileSyntax {
    language: Option<usize>,
    old: OnceCell<Option<Parsed>>,
    new: OnceCell<Option<Parsed>>,
}

impl Syntax {
    pub fn new(loaded: &Arc<Loaded>) -> Syntax {
        let files = loaded
            .patch
            .diff
            .files
            .iter()
            .map(|file| FileSyntax {
                language: language_of(file.path()),
                old: OnceCell::new(),
                new: OnceCell::new(),
            })
            .collect();
        Syntax {
            loaded: Some(loaded.clone()),
            files,
        }
    }

    /// A side of a file, parsed; `None` for a language not compiled in, or
    /// a side whose contents weren't loaded.
    pub fn get(&self, file: usize, side: Side) -> Option<&Parsed> {
        let entry = self.files.get(file)?;
        let language = entry.language?;
        let cell = match side {
            Side::Old => &entry.old,
            Side::New => &entry.new,
        };
        cell.get_or_init(|| {
            let contents = self.loaded.as_ref()?.contents.as_ref()?.get(file)?;
            let lines = match side {
                Side::Old => contents.old.as_ref(),
                Side::New => contents.new.as_ref(),
            }?;
            parse(language, lines)
        })
        .as_ref()
    }

    /// Line `no` (from 1) of a side, as loaded.
    pub fn line(&self, file: usize, side: Side, no: u32) -> Option<&str> {
        let contents = self.loaded.as_ref()?.contents.as_ref()?.get(file)?;
        let lines = match side {
            Side::Old => contents.old.as_ref(),
            Side::New => contents.new.as_ref(),
        }?;
        lines.get(no.checked_sub(1)? as usize).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_compile_that_panics_settles_to_plain_on_its_thread() {
        let slot: &'static OnceLock<Option<u8>> = Box::leak(Box::default());
        let compiling = std::thread::spawn(|| settle(slot, || panic!("bad query")));
        assert_eq!(compiling.join().ok(), Some(None), "no panic escapes");
        assert_eq!(slot.get(), Some(&None), "settled: plain, not compiling");
        assert_eq!(settle(slot, || Some(1)), None, "and not tried again");
    }

    fn parsed(path: &str, text: &str) -> Parsed {
        parse(language_of(path).expect("a known language"), &lines(text)).expect("parses")
    }

    /// The text and token of each coloured run on line `no`.
    fn runs<'a>(parsed: &Parsed, text: &'a str, no: u32) -> Vec<(&'a str, Token)> {
        let line = text.lines().nth(no as usize - 1).unwrap();
        parsed
            .tokens(no)
            .iter()
            .map(|s| (&line[s.start..s.end], s.token))
            .collect()
    }

    const RUST: &str = r#"use std::fmt;

/// Adds them up.
fn total(items: &[u32]) -> u32 {
    let s = "a
multi-line string";
    items.iter().sum()
}

struct Tints {
    removed: u8,
}

impl Tints {
    fn new() -> Tints {
        Tints { removed: 0 }
    }
}
"#;

    #[test]
    fn rust_tokens_take_their_palette_colours_and_identifiers_stay_plain() {
        let p = parsed("src/a.rs", RUST);
        let line4 = runs(&p, RUST, 4);
        assert!(line4.contains(&("fn", Token::Keyword)), "{line4:?}");
        assert!(line4.contains(&("total", Token::Function)), "{line4:?}");
        assert!(line4.contains(&("u32", Token::Type)), "{line4:?}");
        assert!(!line4.iter().any(|(text, _)| *text == "items"), "{line4:?}");
        assert_eq!(runs(&p, RUST, 3), [("/// Adds them up.", Token::Comment)]);
        assert_eq!(Token::Keyword.colour(), Color::Magenta);
    }

    #[test]
    fn a_string_spanning_lines_colours_every_line_it_covers() {
        let p = parsed("a.rs", RUST);
        assert!(runs(&p, RUST, 5).contains(&("\"a", Token::String)));
        assert_eq!(runs(&p, RUST, 6), [("multi-line string\"", Token::String)]);
    }

    #[test]
    fn scopes_nest_and_name_the_enclosing_function() {
        let p = parsed("a.rs", RUST);
        let shown: Vec<(&str, ScopeKind, u32, u32, usize)> = p
            .scopes()
            .iter()
            .map(|s| (s.header.as_str(), s.kind, s.start, s.end, s.depth))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "fn total(items: &[u32]) -> u32",
                    ScopeKind::Function,
                    4,
                    8,
                    0
                ),
                ("struct Tints", ScopeKind::Type, 10, 12, 0),
                ("impl Tints", ScopeKind::Type, 14, 18, 0),
                ("fn new() -> Tints", ScopeKind::Function, 15, 17, 1),
            ]
        );
        assert_eq!(p.enclosing(7).map(|s| s.name.as_str()), Some("total"));
        assert_eq!(p.enclosing(16).map(|s| s.name.as_str()), Some("new"));
        assert_eq!(p.enclosing(2), None);
        let pinned: Vec<&str> = p.sticky(16).iter().map(|s| s.name.as_str()).collect();
        assert_eq!(pinned, ["Tints", "new"]);
        assert!(p.sticky(15).iter().all(|s| s.name != "new"));
    }

    /// Run in a process of its own, as compiled languages are kept for the
    /// life of the process and other tests compile every one.
    #[test]
    fn a_snippet_never_compiles_an_injected_language_in_the_call() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diff::syntax::tests::fresh_process_injected_language",
            ])
            .env("HEMLOCK_FRESH_PROCESS_TEST", "1")
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
    }

    #[test]
    fn fresh_process_injected_language() {
        if std::env::var_os("HEMLOCK_FRESH_PROCESS_TEST").is_none() {
            return;
        }
        let line = "<p>hi</p><script>let a = 1;</script>";
        let lines = [line.to_owned()];
        let script = line.find("let").unwrap()..line.find("</script>").unwrap();
        let next = || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                match snippet("html", &lines) {
                    Snippet::Compiling if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    other => return other,
                }
            }
        };
        let Snippet::Partial(first) = next() else {
            panic!("HTML colours without JavaScript's while it compiles");
        };
        let in_script = |s: &Span| s.start < script.end && script.start < s.end;
        assert!(!first[0].is_empty(), "the tags are coloured: {first:?}");
        assert!(!first[0].iter().any(in_script), "{first:?}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let coloured = loop {
            match snippet("html", &lines) {
                Snippet::Coloured(lines) => break lines,
                _ if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => panic!("JavaScript never compiled"),
            }
        };
        assert!(
            coloured[0].iter().any(|s| s.start == script.start),
            "`let` takes JavaScript's colour: {coloured:?}"
        );
    }

    #[test]
    fn every_language_compiles_its_queries() {
        for (index, spec) in SPECS.iter().enumerate() {
            let built = compile(spec).unwrap_or_else(|| panic!("{} highlights", spec.name));
            if !spec.structure.is_empty() {
                assert!(
                    built.structure.is_some(),
                    "{} structure: {:?}",
                    spec.name,
                    Query::new(&built.language, &spec.structure.join("\n")).err()
                );
            }
            assert!(compiled(index).is_some());
        }
    }

    #[test]
    fn files_pick_their_language_by_extension_or_name() {
        let name = |path: &str| language_of(path).map(|i| SPECS[i].name);
        assert_eq!(name("src/main.rs"), Some("rust"));
        assert_eq!(name("web/App.tsx"), Some("tsx"));
        assert_eq!(name("scripts/.zshrc"), Some("bash"));
        assert_eq!(name("Cargo.lock"), Some("toml"));
        assert_eq!(name("notes.txt"), None);
        assert_eq!(name("Makefile"), None);
    }

    #[test]
    fn other_languages_colour_and_find_their_functions() {
        let ts =
            "// note\nexport function greet(name: string): string {\n  return `hi ${name}`;\n}\n";
        let p = parsed("a.ts", ts);
        assert_eq!(runs(&p, ts, 1), [("// note", Token::Comment)]);
        assert_eq!(p.enclosing(3).map(|s| s.name.as_str()), Some("greet"));

        let py = "class Box:\n    def open(self):\n        return 'x'\n";
        let p = parsed("a.py", py);
        assert_eq!(p.enclosing(3).map(|s| s.name.as_str()), Some("open"));
        assert_eq!(p.sticky(3).len(), 2);

        let md = "# Title\n\nSome `code` here.\n";
        let p = parsed("README.md", md);
        assert!(!p.tokens(1).is_empty(), "a heading is coloured");
        assert!(!p.structured());
    }
}

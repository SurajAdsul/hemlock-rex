//! The prompt library on disk: one Markdown file per prompt, with YAML
//! frontmatter, and a usage file kept apart so prompt files stay clean.

use super::model::{Prompt, PromptId};
use super::template::Template;
use crate::agent::clis::App;
use crate::paths::{Dirs, write_atomic};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct Library {
    pub prompts: Vec<Prompt>,
    pub usage: Usage,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Usage(pub BTreeMap<String, Use>);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Use {
    pub count: u32,
    /// Unix seconds.
    pub last_used: i64,
}

impl Usage {
    pub fn of(&self, id: &PromptId) -> Option<Use> {
        self.0.get(id.as_str()).copied()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Frontmatter {
    title: Option<String>,
    tags: Vec<String>,
    apps: Vec<String>,
    submit: bool,
    pinned: Option<u8>,
}

impl Library {
    /// Loads every prompt, seeding examples the first time. A file that
    /// doesn't parse is skipped and reported, never fatal.
    pub fn load(dirs: &Dirs) -> Result<(Library, Vec<String>)> {
        if !dirs.prompts.exists() {
            seed(dirs)?;
        }
        let mut warnings = Vec::new();
        let mut prompts = Vec::new();
        for (path, loaded) in read_all(&dirs.prompts)? {
            match loaded {
                Ok(prompt) => prompts.push(prompt),
                Err(e) => warnings.push(format!("skipped {}: {e:#}", path.display())),
            }
        }
        prompts.sort_by(|a, b| a.id.cmp(&b.id));

        let usage = match fs::read(&dirs.usage_file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                warnings.push(format!("ignored {}: {e}", dirs.usage_file.display()));
                Usage::default()
            }),
            Err(_) => Usage::default(),
        };
        Ok((Library { prompts, usage }, warnings))
    }

    pub fn get(&self, id: &PromptId) -> Option<&Prompt> {
        self.prompts.iter().find(|p| &p.id == id)
    }
}

/// Every `.md` file in `dir`, sorted by path, with what parsing it gave.
/// Only reads; `Library::load` is what seeds an empty library.
pub fn read_all(dir: &Path) -> Result<Vec<(PathBuf, Result<Prompt>)>> {
    let entries = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let loaded = stem
            .parse::<PromptId>()
            .map_err(anyhow::Error::msg)
            .and_then(|id| parse_prompt(id, &fs::read_to_string(&path)?));
        files.push((path, loaded));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

pub fn path_of(dirs: &Dirs, id: &PromptId) -> PathBuf {
    dirs.prompts.join(format!("{id}.md"))
}

pub fn parse_prompt(id: PromptId, text: &str) -> Result<Prompt> {
    let text = text.replace("\r\n", "\n");
    let (front, body) = split_frontmatter(&text);
    let front: Frontmatter = match front {
        Some(yaml) if !yaml.trim().is_empty() => {
            serde_norway::from_str(yaml).context("reading the frontmatter")?
        }
        _ => Frontmatter::default(),
    };
    if let Some(slot) = front.pinned
        && !(1..=9).contains(&slot)
    {
        bail!("pinned must be 1 to 9, not {slot}");
    }
    Ok(Prompt {
        title: front
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| id.to_string()),
        id,
        tags: front.tags,
        apps: front.apps.iter().map(|a| App::named(a)).collect(),
        submit: front.submit,
        pinned: front.pinned,
        body: Template::parse(body.trim_start_matches('\n').trim_end()),
    })
}

/// `---\n<yaml>\n---\n<body>`; a file without the opening line is all body.
fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, text)
}

/// Sets top-level frontmatter keys to YAML values as written, or removes a
/// key whose value is `None`. Every other line, comments included, and the
/// body stay byte for byte; a file without frontmatter gets one. A key's
/// indented continuation lines go with it.
pub fn edit_frontmatter(text: &str, edits: &[(&str, Option<&str>)]) -> String {
    let text = text.replace("\r\n", "\n");
    let (front, body) = split_frontmatter(&text);
    let yaml = edits
        .iter()
        .fold(front.unwrap_or("").to_owned(), |yaml, (key, value)| {
            set_key(&yaml, key, *value)
        });
    match front {
        Some(old) => {
            let closing = &text[4 + old.len()..text.len() - body.len()];
            format!("---\n{yaml}{closing}{body}")
        }
        None if yaml.is_empty() => text,
        None => format!("---\n{yaml}---\n{body}"),
    }
}

fn set_key(yaml: &str, key: &str, value: Option<&str>) -> String {
    let mut out = String::with_capacity(yaml.len());
    let mut new_line = value.map(|v| format!("{key}: {v}\n"));
    let mut in_old_value = false;
    for line in yaml.split_inclusive('\n') {
        if in_old_value && line.starts_with([' ', '\t']) {
            continue;
        }
        in_old_value = line
            .strip_prefix(key)
            .is_some_and(|rest| rest.starts_with(':'));
        if in_old_value {
            out.extend(new_line.take());
        } else {
            out.push_str(line);
        }
    }
    if let Some(line) = new_line {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

/// Writes prompt `from`'s file, with `edits` made to its frontmatter, as
/// prompt `to`. Writes only if the result parses and `took` holds for it.
fn rewrite_frontmatter(
    dirs: &Dirs,
    from: &PromptId,
    to: &PromptId,
    edits: &[(&str, Option<&str>)],
    took: impl FnOnce(&Prompt) -> bool,
) -> Result<()> {
    let source = path_of(dirs, from);
    let text =
        fs::read_to_string(&source).with_context(|| format!("reading {}", source.display()))?;
    let edited = edit_frontmatter(&text, edits);
    let parsed = parse_prompt(to.clone(), &edited)
        .with_context(|| format!("editing the frontmatter of {}", source.display()))?;
    if !took(&parsed) {
        bail!("couldn't edit the frontmatter of {}", source.display());
    }
    write_atomic(&path_of(dirs, to), edited.as_bytes())
}

/// Pins a prompt to a slot, 1 to 9, or unpins it with `None`.
pub fn set_pinned(dirs: &Dirs, id: &PromptId, slot: Option<u8>) -> Result<()> {
    let value = slot.map(|s| s.to_string());
    rewrite_frontmatter(dirs, id, id, &[("pinned", value.as_deref())], |p| {
        p.pinned == slot
    })
}

/// Copies a prompt to the first free id of `<id>-copy`, `<id>-copy-2`, and
/// so on, titled "<title> (copy)" and unpinned. Returns the new id.
pub fn duplicate(dirs: &Dirs, id: &PromptId) -> Result<PromptId> {
    let source = path_of(dirs, id);
    let text =
        fs::read_to_string(&source).with_context(|| format!("reading {}", source.display()))?;
    let title = format!("{} (copy)", parse_prompt(id.clone(), &text)?.title);
    let copy: PromptId = (1..)
        .map(|n| match n {
            1 => format!("{id}-copy"),
            n => format!("{id}-copy-{n}"),
        })
        .filter_map(|name| name.parse().ok())
        .find(|copy| !path_of(dirs, copy).exists())
        .context("no free name")?;
    // A JSON string is a valid YAML double-quoted scalar.
    let quoted = serde_json::to_string(&title)?;
    rewrite_frontmatter(
        dirs,
        id,
        &copy,
        &[("title", Some(&quoted)), ("pinned", None)],
        |p| p.title == title && p.pinned.is_none(),
    )?;
    Ok(copy)
}

/// Counts a paste, for frecency ranking.
pub fn record_use(dirs: &Dirs, id: &PromptId, now: i64) -> Result<()> {
    let mut usage: Usage = fs::read(&dirs.usage_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let entry = usage.0.entry(id.to_string()).or_insert(Use {
        count: 0,
        last_used: now,
    });
    entry.count += 1;
    entry.last_used = now;
    write_atomic(
        &dirs.usage_file,
        serde_json::to_string_pretty(&usage)?.as_bytes(),
    )
}

const NEW_PROMPT: &str = "---
title: New prompt
tags: []
apps: []        # claude, codex, shell: ranks this prompt first in those panes
submit: false   # true presses Enter after pasting
# pinned: 3     # 1 to 9: press that digit in the picker to paste
# In the body, {{cwd}}, {{branch}}, {{clipboard}} and {{date}} are filled in
# for you; any other {{name}} is asked for when you paste.
---
Write the prompt here.
";

/// Creates a prompt file from a template and returns its path. Without an
/// id, picks the first free `new-prompt`, `new-prompt-2`, and so on.
pub fn create(dirs: &Dirs, id: Option<PromptId>) -> Result<PathBuf> {
    fs::create_dir_all(&dirs.prompts)?;
    let path = match id {
        Some(id) => {
            let path = path_of(dirs, &id);
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            path
        }
        None => (1..)
            .map(|n| match n {
                1 => dirs.prompts.join("new-prompt.md"),
                n => dirs.prompts.join(format!("new-prompt-{n}.md")),
            })
            .find(|p| !p.exists())
            .context("no free name")?,
    };
    write_atomic(&path, NEW_PROMPT.as_bytes())?;
    Ok(path)
}

pub fn remove(dirs: &Dirs, id: &PromptId) -> Result<()> {
    let path = path_of(dirs, id);
    fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))
}

const SEEDS: &[(&str, &str)] = &[
    (
        "review-branch",
        "---
title: Review this branch
tags: [review, git]
apps: [claude, codex]
pinned: 1
---
Review the changes on branch {{branch}} in {{cwd}} against its base branch.
Point out bugs, missing tests, and anything a reviewer would flag. Don't edit any files yet.
",
    ),
    (
        "explain-error",
        "---
title: Explain an error
tags: [debug]
apps: [claude, codex]
pinned: 2
---
I hit this error while {{doing_what}}:

{{clipboard}}

Explain what causes it and suggest the smallest fix.
",
    ),
    (
        "recent-commits",
        "---
title: Recent commits
tags: [git]
apps: [shell]
submit: true
---
git log --oneline --decorate -n 15
",
    ),
];

fn seed(dirs: &Dirs) -> Result<()> {
    fs::create_dir_all(&dirs.prompts)
        .with_context(|| format!("creating {}", dirs.prompts.display()))?;
    for (id, text) in SEEDS {
        write_atomic(&dirs.prompts.join(format!("{id}.md")), text.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::template::{Builtin, user_vars};

    fn id(s: &str) -> PromptId {
        s.parse().unwrap()
    }

    #[test]
    fn reads_frontmatter_and_body() {
        let p = parse_prompt(
            id("fix"),
            "---\ntitle: Fix it\ntags: [a, b]\napps:\n  - claude\n  - zsh\nsubmit: true\npinned: 3\n---\n\nFix {{thing}} in {{cwd}}.\n\n",
        )
        .unwrap();
        assert_eq!(p.title, "Fix it");
        assert_eq!(p.tags, ["a", "b"]);
        assert_eq!(p.apps, [App::named("claude"), App::Shell]);
        assert!(p.submit);
        assert_eq!(p.pinned, Some(3));
        assert_eq!(user_vars(&p.body), ["thing"]);
        assert_eq!(p.body.builtins().collect::<Vec<_>>(), [Builtin::Cwd]);
    }

    #[test]
    fn a_file_without_frontmatter_is_all_body_titled_by_its_id() {
        let p = parse_prompt(id("plain"), "just text\n").unwrap();
        assert_eq!(p.title, "plain");
        assert!(!p.submit && p.pinned.is_none());
    }

    #[test]
    fn bad_pins_and_bad_yaml_are_errors() {
        assert!(parse_prompt(id("x"), "---\npinned: 12\n---\nbody").is_err());
        assert!(parse_prompt(id("x"), "---\ntags: [unclosed\n---\nbody").is_err());
    }

    const COMMENTED: &str = "---
title: Fix it
tags: [a]   # kept
# pinned: 3  a comment, not a key
submit: true
---
Body with pinned: 4 and
---
in it.
";

    #[test]
    fn pinning_then_unpinning_restores_the_file_byte_for_byte() {
        let pinned = edit_frontmatter(COMMENTED, &[("pinned", Some("2"))]);
        assert!(pinned.contains("tags: [a]   # kept\n# pinned: 3  a comment, not a key\n"));
        assert!(pinned.ends_with("---\nBody with pinned: 4 and\n---\nin it.\n"));
        let p = parse_prompt(id("x"), &pinned).unwrap();
        assert_eq!(
            (p.pinned, p.title.as_str(), p.submit),
            (Some(2), "Fix it", true)
        );

        let moved = edit_frontmatter(&pinned, &[("pinned", Some("7"))]);
        assert_eq!(moved.matches("pinned: 7").count(), 1);
        assert!(!moved.contains("pinned: 2"));

        assert_eq!(edit_frontmatter(&moved, &[("pinned", None)]), COMMENTED);
    }

    #[test]
    fn editing_replaces_a_multi_line_value_and_adds_frontmatter_where_there_is_none() {
        let text = "---\ntitle: >\n  Folded\n  title\ntags: [a]\n---\nbody\n";
        let edited = edit_frontmatter(text, &[("title", Some("\"New\""))]);
        assert_eq!(edited, "---\ntitle: \"New\"\ntags: [a]\n---\nbody\n");

        let plain = "just a body\n";
        let pinned = edit_frontmatter(plain, &[("pinned", Some("1"))]);
        assert_eq!(pinned, "---\npinned: 1\n---\njust a body\n");
        assert_eq!(parse_prompt(id("x"), &pinned).unwrap().pinned, Some(1));
        assert_eq!(edit_frontmatter(plain, &[("pinned", None)]), plain);
    }

    #[test]
    fn set_pinned_rewrites_the_file_and_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());
        fs::create_dir_all(&dirs.prompts).unwrap();
        let path = path_of(&dirs, &id("fix"));
        fs::write(&path, COMMENTED).unwrap();

        set_pinned(&dirs, &id("fix"), Some(4)).unwrap();
        let (lib, _) = Library::load(&dirs).unwrap();
        assert_eq!(lib.get(&id("fix")).unwrap().pinned, Some(4));
        set_pinned(&dirs, &id("fix"), None).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), COMMENTED);
    }

    #[test]
    fn duplicates_get_free_copy_names_unpinned_with_the_body_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());
        fs::create_dir_all(&dirs.prompts).unwrap();
        let text = "---\ntitle: 'Fix: it'\npinned: 3\ntags: [a]  # kept\n---\nFix {{thing}}.\n";
        fs::write(path_of(&dirs, &id("fix")), text).unwrap();

        assert_eq!(duplicate(&dirs, &id("fix")).unwrap(), id("fix-copy"));
        assert_eq!(duplicate(&dirs, &id("fix")).unwrap(), id("fix-copy-2"));
        let copy = fs::read_to_string(path_of(&dirs, &id("fix-copy"))).unwrap();
        assert_eq!(
            copy,
            "---\ntitle: \"Fix: it (copy)\"\ntags: [a]  # kept\n---\nFix {{thing}}.\n"
        );
        let (lib, warnings) = Library::load(&dirs).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            lib.get(&id("fix")).unwrap().pinned,
            Some(3),
            "the original keeps its pin"
        );
        let p = lib.get(&id("fix-copy-2")).unwrap();
        assert_eq!((p.title.as_str(), p.pinned), ("Fix: it (copy)", None));
    }

    #[test]
    fn a_frontmatter_edit_that_would_break_the_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());
        fs::create_dir_all(&dirs.prompts).unwrap();
        let path = path_of(&dirs, &id("odd"));
        // A quoted key isn't recognised, so a second `pinned` would be added.
        let text = "---\n\"pinned\": 2\n---\nbody\n";
        fs::write(&path, text).unwrap();
        assert!(set_pinned(&dirs, &id("odd"), Some(3)).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "left as it was");
    }

    #[test]
    fn first_load_seeds_examples_and_later_loads_keep_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());

        let (lib, warnings) = Library::load(&dirs).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(lib.prompts.len(), 3);
        let uses_location = lib.prompts.iter().any(|p| {
            p.body.builtins().any(|b| b == Builtin::Cwd)
                && p.body.builtins().any(|b| b == Builtin::Branch)
        });
        assert!(uses_location, "a seed uses the cwd and branch builtins");
        assert!(
            lib.prompts.iter().any(|p| !user_vars(&p.body).is_empty()),
            "a seed has a user variable"
        );

        remove(&dirs, &id("recent-commits")).unwrap();
        fs::write(dirs.prompts.join("broken.md"), "---\npinned: 0\n---\nx").unwrap();
        let (lib, warnings) = Library::load(&dirs).unwrap();
        assert_eq!(lib.prompts.len(), 2, "removed prompts aren't re-seeded");
        assert_eq!(
            warnings.len(),
            1,
            "the broken file is reported: {warnings:?}"
        );
    }

    #[test]
    fn usage_counts_and_timestamps_each_paste() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());
        record_use(&dirs, &id("a"), 100).unwrap();
        record_use(&dirs, &id("a"), 200).unwrap();
        let (lib, _) = Library::load(&dirs).unwrap();
        let used = lib.usage.of(&id("a")).unwrap();
        assert_eq!((used.count, used.last_used), (2, 200));
    }

    #[test]
    fn new_prompts_get_free_names_and_parse() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::under(tmp.path());
        let first = create(&dirs, None).unwrap();
        let second = create(&dirs, None).unwrap();
        assert_eq!(first.file_name().unwrap(), "new-prompt.md");
        assert_eq!(second.file_name().unwrap(), "new-prompt-2.md");
        assert!(create(&dirs, Some(id("new-prompt"))).is_err());
        let p = parse_prompt(id("new-prompt"), &fs::read_to_string(first).unwrap()).unwrap();
        assert_eq!(p.title, "New prompt");
    }
}

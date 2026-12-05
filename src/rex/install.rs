//! Puts HemLock's Lua plugin into Rex, and takes it out again.
//!
//! Both directions converge: running either twice leaves the same files as
//! running it once, whatever an interrupted earlier run left behind.

use crate::features::FEATURES;
use crate::paths::write_atomic;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};

pub const BEGIN: &str = "-- >>> hemlock >>>";
pub const END: &str = "-- <<< hemlock <<<";

const LOADER: &str = include_str!("../../lua/init.lua");

/// `<dir of init.lua>/plugins/hemlock`.
pub fn plugin_dir(init_lua: &Path) -> PathBuf {
    init_lua
        .parent()
        .unwrap_or(Path::new("."))
        .join("plugins/hemlock")
}

/// The files `install` writes into the plugin dir: name and contents.
pub fn plugin_files() -> Vec<(String, &'static str)> {
    let mut files = vec![("init.lua".to_owned(), LOADER)];
    files.extend(FEATURES.iter().map(|f| (format!("{}.lua", f.id), f.lua)));
    files
}

/// Writes the plugin files and splices the managed block into `init_lua`.
pub fn install(init_lua: &Path, bin: &Path) -> Result<PathBuf> {
    let dir = plugin_dir(init_lua);
    let files = plugin_files();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for (name, contents) in &files {
        write_atomic(&dir.join(name), contents.as_bytes())?;
    }
    // Anything else in our own directory is from an older version, or a
    // temp file an interrupted run left.
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !files.iter().any(|(keep, _)| name == keep.as_str()) {
            fs::remove_file(entry.path())
                .with_context(|| format!("removing {}", entry.path().display()))?;
        }
    }

    let config = read_or_empty(init_lua)?;
    let block = managed_block(&dir, bin);
    let spliced =
        splice(&config, &block).with_context(|| format!("updating {}", init_lua.display()))?;
    if spliced != config {
        write_atomic(init_lua, spliced.as_bytes())?;
    }
    Ok(dir)
}

pub fn uninstall(init_lua: &Path) -> Result<()> {
    let config = read_or_empty(init_lua)?;
    let stripped = strip(&config).with_context(|| format!("updating {}", init_lua.display()))?;
    if stripped != config {
        write_atomic(init_lua, stripped.as_bytes())?;
    }
    let dir = plugin_dir(init_lua);
    match fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", dir.display()))
        }
        _ => Ok(()),
    }
}

/// A missing file reads as empty, the way Rex treats a missing init.lua.
pub fn read_or_empty(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn managed_block(plugin_dir: &Path, bin: &Path) -> String {
    let dir = plugin_dir.to_string_lossy();
    format!(
        "{BEGIN}\n\
         -- Managed by `hemlock rex install`; `hemlock rex uninstall` removes it.\n\
         dofile({}).setup({{ bin = {}, dir = {} }})\n\
         {END}\n",
        lua_string(&format!("{dir}/init.lua")),
        lua_string(&bin.to_string_lossy()),
        lua_string(&dir),
    )
}

/// A Lua string literal for `s`.
fn lua_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            // Three digits, so a digit after it isn't read as part of it.
            c if c.is_control() => out.push_str(&format!("\\{:03}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What the managed block hands to the plugin's `setup`.
#[derive(Debug, PartialEq)]
pub struct ManagedBlock {
    pub bin: PathBuf,
    pub dir: PathBuf,
}

/// The managed block in `config`, if there is one. Errors when a marker is
/// missing or repeated, or the `setup` line isn't one `install` writes.
pub fn read_block(config: &str) -> Result<Option<ManagedBlock>> {
    let lines: Vec<&str> = config.split_inclusive('\n').collect();
    let Some((begin, end)) = find_block(&lines)? else {
        return Ok(None);
    };
    let call = lines[begin + 1..end]
        .iter()
        .map(|l| l.trim())
        .find(|l| l.starts_with("dofile("))
        .context("its managed block has no `dofile(…).setup(…)` line")?;
    parse_setup(call).map(Some).with_context(|| {
        format!("its managed block's setup line isn't one `hemlock rex install` writes: {call}")
    })
}

/// `dofile("<dir>/init.lua").setup({ bin = "<bin>", dir = "<dir>" })`.
fn parse_setup(line: &str) -> Option<ManagedBlock> {
    let rest = line.strip_prefix("dofile(")?;
    let (_, rest) = parse_lua_string(rest)?;
    let rest = rest.strip_prefix(").setup({ bin = ")?;
    let (bin, rest) = parse_lua_string(rest)?;
    let rest = rest.strip_prefix(", dir = ")?;
    let (dir, rest) = parse_lua_string(rest)?;
    (rest == " })").then(|| ManagedBlock {
        bin: bin.into(),
        dir: dir.into(),
    })
}

/// Reads a string literal `lua_string` wrote, returning it and what follows.
fn parse_lua_string(s: &str) -> Option<(String, &str)> {
    let mut chars = s.strip_prefix('"')?.char_indices();
    let body = &s[1..];
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &body[i + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                d if d.is_ascii_digit() => {
                    let mut code = d.to_digit(10)?;
                    for _ in 0..2 {
                        match chars.clone().next() {
                            Some((_, d)) if d.is_ascii_digit() => {
                                code = code * 10 + d.to_digit(10)?;
                                chars.next();
                            }
                            _ => break,
                        }
                    }
                    out.push(char::from_u32(code)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

/// Where the managed block sits, as a range of line indices, if it's there.
fn find_block(lines: &[&str]) -> Result<Option<(usize, usize)>> {
    let marks = |marker: &str| -> Vec<usize> {
        lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.trim() == marker)
            .map(|(i, _)| i)
            .collect()
    };
    match (marks(BEGIN).as_slice(), marks(END).as_slice()) {
        ([], []) => Ok(None),
        ([begin], [end]) if begin < end => Ok(Some((*begin, *end))),
        _ => {
            bail!("its `{BEGIN}` block is broken (a marker is missing or repeated); fix it by hand")
        }
    }
}

/// Replaces the managed block, or appends one after a blank line.
pub fn splice(config: &str, block: &str) -> Result<String> {
    let lines: Vec<&str> = config.split_inclusive('\n').collect();
    match find_block(&lines)? {
        Some((begin, end)) => Ok([
            lines[..begin].concat(),
            block.to_owned(),
            lines[end + 1..].concat(),
        ]
        .concat()),
        None if config.is_empty() => Ok(block.to_owned()),
        None => {
            let newline = if config.ends_with('\n') { "" } else { "\n" };
            Ok(format!("{config}{newline}\n{block}"))
        }
    }
}

/// Removes the managed block, and the blank line `splice` put before it.
pub fn strip(config: &str) -> Result<String> {
    let lines: Vec<&str> = config.split_inclusive('\n').collect();
    let Some((mut begin, end)) = find_block(&lines)? else {
        return Ok(config.to_owned());
    };
    let at_end = end + 1 == lines.len();
    if at_end && begin > 0 && lines[begin - 1].trim().is_empty() {
        begin -= 1;
    }
    Ok([lines[..begin].concat(), lines[end + 1..].concat()].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "rex.bind(\"cmd+0\", \"client.font.reset\")\n";

    fn block(bin: &str) -> String {
        managed_block(Path::new("/c/plugins/hemlock"), Path::new(bin))
    }

    #[test]
    fn splice_appends_once_and_replaces_after() {
        let once = splice(USER, &block("/bin/a")).unwrap();
        assert!(once.starts_with(USER));
        assert!(once.contains("bin = \"/bin/a\""));

        let twice = splice(&once, &block("/bin/b")).unwrap();
        assert_eq!(twice.matches(BEGIN).count(), 1);
        assert!(twice.contains("bin = \"/bin/b\"") && !twice.contains("/bin/a"));
    }

    #[test]
    fn strip_restores_the_original_file() {
        for original in [USER, "", "-- no trailing newline"] {
            let installed = splice(original, &block("/bin/a")).unwrap();
            let restored = strip(&installed).unwrap();
            let expected = if original.is_empty() || original.ends_with('\n') {
                original.to_owned()
            } else {
                format!("{original}\n")
            };
            assert_eq!(restored, expected, "round trip of {original:?}");
        }
    }

    #[test]
    fn a_block_in_the_middle_keeps_its_neighbours() {
        let config = format!("a\n{}b\n", block("/bin/a"));
        assert_eq!(
            splice(&config, &block("/bin/b")).unwrap(),
            format!("a\n{}b\n", block("/bin/b"))
        );
        assert_eq!(strip(&config).unwrap(), "a\nb\n");
    }

    #[test]
    fn a_broken_block_is_refused_not_guessed_at() {
        let broken = format!("{BEGIN}\nstuff\n");
        assert!(splice(&broken, &block("/bin/a")).is_err());
        assert!(strip(&broken).is_err());
    }

    #[test]
    fn paths_are_quoted_for_lua() {
        let b = managed_block(
            Path::new("/Users/a \"b\"/plugins/hemlock"),
            Path::new("/x\\y"),
        );
        assert!(b.contains(r#"dofile("/Users/a \"b\"/plugins/hemlock/init.lua")"#));
        assert!(b.contains(r#"bin = "/x\\y""#));
    }

    #[test]
    fn read_block_returns_what_install_wrote() {
        for (dir, bin) in [
            ("/c/plugins/hemlock", "/bin/hemlock"),
            ("/Users/a \"b\"/rex/plugins/hemlock", "/x\\y/tab\t9"),
        ] {
            let config = splice(USER, &managed_block(Path::new(dir), Path::new(bin))).unwrap();
            assert_eq!(
                read_block(&config).unwrap(),
                Some(ManagedBlock {
                    bin: bin.into(),
                    dir: dir.into(),
                })
            );
        }
        assert_eq!(read_block(USER).unwrap(), None);
    }

    #[test]
    fn read_block_refuses_broken_or_hand_edited_blocks() {
        assert!(read_block(&format!("{BEGIN}\n")).is_err());
        let twice = format!("{}{}", block("/bin/a"), block("/bin/a"));
        assert!(read_block(&twice).is_err());
        let edited = format!("{BEGIN}\ndofile(\"/x\").setup({{}})\n{END}\n");
        assert!(read_block(&edited).is_err());
    }

    #[test]
    fn install_twice_then_uninstall_leaves_the_config_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let init = tmp.path().join("rex/init.lua");
        fs::create_dir_all(init.parent().unwrap()).unwrap();
        fs::write(&init, USER).unwrap();
        let dir = plugin_dir(&init);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stale.lua"), "old").unwrap();

        install(&init, Path::new("/bin/hemlock")).unwrap();
        install(&init, Path::new("/bin/hemlock")).unwrap();

        let config = fs::read_to_string(&init).unwrap();
        assert_eq!(config.matches(BEGIN).count(), 1);
        let mut files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        assert_eq!(
            files,
            [
                "agents.lua",
                "diff.lua",
                "init.lua",
                "prompts.lua",
                "pulls.lua"
            ]
        );

        uninstall(&init).unwrap();
        uninstall(&init).unwrap();
        assert_eq!(fs::read_to_string(&init).unwrap(), USER);
        assert!(!dir.exists());
    }
}

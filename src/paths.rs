//! Where HemLock's files live, and how they are written.
//!
//! Every environment lookup for a location happens here, once.

use anyhow::{Context, Result};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// HemLock's own files. `HEMLOCK_HOME` puts all of them under one directory,
/// which tests use; otherwise they follow the XDG layout.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub config_file: PathBuf,
    pub prompts: PathBuf,
    pub usage_file: PathBuf,
    /// Safe to delete: the last PR listings.
    pub cache: PathBuf,
    /// Runtime state, such as a running viewer's control socket.
    pub state: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Result<Dirs> {
        if let Some(root) = non_empty(std::env::var_os("HEMLOCK_HOME")) {
            return Ok(Dirs::under(Path::new(&root)));
        }
        let home = home()?;
        let config = config_home()?.join("hemlock");
        let state = non_empty(std::env::var_os("XDG_STATE_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
            .join("hemlock");
        let cache = non_empty(std::env::var_os("XDG_CACHE_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"))
            .join("hemlock");
        Ok(Dirs {
            config_file: config.join("config.toml"),
            prompts: config.join("prompts"),
            usage_file: state.join("usage.json"),
            cache,
            state,
        })
    }

    pub fn under(root: &Path) -> Dirs {
        Dirs {
            config_file: root.join("config.toml"),
            prompts: root.join("prompts"),
            usage_file: root.join("state/usage.json"),
            cache: root.join("cache"),
            state: root.join("state"),
        }
    }
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> Result<PathBuf> {
    match non_empty(std::env::var_os("XDG_CONFIG_HOME")) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(home()?.join(".config")),
    }
}

/// `$CARGO_HOME`, else `~/.cargo`: where `cargo install` and HemLock's
/// shell installer put the binary, under `bin/`.
pub fn cargo_home() -> Result<PathBuf> {
    match non_empty(std::env::var_os("CARGO_HOME")) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(home()?.join(".cargo")),
    }
}

/// Rex's init.lua, found the way Rex finds it: `REX_CONFIG`, else
/// `$XDG_CONFIG_HOME/rex/init.lua`, else `~/.config/rex/init.lua`.
pub fn rex_init_lua() -> Result<PathBuf> {
    Ok(resolve_rex_init_lua(
        std::env::var_os("REX_CONFIG"),
        std::env::var_os("XDG_CONFIG_HOME"),
        &home()?,
    ))
}

fn resolve_rex_init_lua(
    rex_config: Option<OsString>,
    xdg: Option<OsString>,
    home: &Path,
) -> PathBuf {
    if let Some(path) = non_empty(rex_config) {
        return PathBuf::from(path);
    }
    non_empty(xdg)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("rex/init.lua")
}

/// The path the user runs this binary by, kept as they spelled it: a
/// Homebrew symlink stays a symlink, so an upgrade doesn't strand it.
pub fn invoked_binary() -> Result<PathBuf> {
    let argv0 = std::env::args_os().next().unwrap_or_default();
    let named = Path::new(&argv0);
    if named.components().count() > 1 {
        let cwd = std::env::current_dir().context("reading the current directory")?;
        return Ok(absolute_lexically(&cwd, named));
    }
    if let Some(found) = find_on_path(&argv0) {
        return Ok(found);
    }
    std::env::current_exe().context("finding this binary's path")
}

/// The name the user ran this binary by, such as `hl` through the short
/// name's link: argv0's file stem, else `hemlock`.
pub fn invoked_name() -> String {
    std::env::args_os()
        .next()
        .as_deref()
        .map(Path::new)
        .and_then(Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "hemlock".to_owned())
}

fn absolute_lexically(cwd: &Path, path: &Path) -> PathBuf {
    let joined = cwd.join(path);
    joined
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect()
}

/// The first executable called `name` on `PATH`, not canonicalized.
pub fn find_on_path(name: &OsStr) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// Whether two paths, links followed, name the same file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Writes through a temp file in the same directory and renames it into
/// place, so a reader sees the old file or the new one, never half of it.
/// A symlink at `path` is followed, so a dotfiles link stays a link.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let dir = path
        .parent()
        .context("a file path has a parent directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path.file_name().context("a file path has a name")?;
    let mut tmp_name = OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = dir.join(tmp_name);
    fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
}

fn home() -> Result<PathBuf> {
    std::env::home_dir().context("HOME isn't set")
}

fn non_empty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_config_wins_then_xdg_then_home() {
        let home = Path::new("/home/me");
        assert_eq!(
            resolve_rex_init_lua(Some("/x/init.lua".into()), Some("/xdg".into()), home),
            PathBuf::from("/x/init.lua")
        );
        assert_eq!(
            resolve_rex_init_lua(None, Some("/xdg".into()), home),
            PathBuf::from("/xdg/rex/init.lua")
        );
        assert_eq!(
            resolve_rex_init_lua(Some("".into()), None, home),
            PathBuf::from("/home/me/.config/rex/init.lua")
        );
    }

    #[test]
    fn relative_invocations_become_absolute_without_resolving_links() {
        assert_eq!(
            absolute_lexically(Path::new("/work"), Path::new("./target/debug/hemlock")),
            PathBuf::from("/work/target/debug/hemlock")
        );
    }

    #[test]
    fn atomic_writes_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.lua");
        let link = dir.path().join("link.lua");
        fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write_atomic(&link, b"new").unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
    }
}

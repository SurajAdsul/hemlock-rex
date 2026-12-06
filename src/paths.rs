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
    /// Runtime state, such as where each agent send went last.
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

/// Where running viewers listen for `hemlock rex place` and `tell`:
/// `/tmp/hemlock-<uid>`, links resolved (`/private/tmp` on macOS). No
/// variable moves it, so a process Rex starts with launchd's environment
/// finds the socket of a viewer started from the user's shell. It's short
/// too: macOS caps a socket path at 104 bytes.
pub fn control_dir() -> Result<PathBuf> {
    let tmp = fs::canonicalize("/tmp").context("resolving /tmp")?;
    // SAFETY: geteuid has no preconditions and can't fail.
    let uid = unsafe { libc::geteuid() };
    let dir = tmp.join(format!("hemlock-{uid}"));
    private_dir(&dir, uid)?;
    Ok(dir)
}

/// Makes `dir` (mode 0700) if it's missing, then refuses it unless it's a
/// directory, not a link, that `uid` owns and no one else can open.
/// Anyone can make a folder in /tmp first.
fn private_dir(dir: &Path, uid: u32) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(e).with_context(|| format!("creating {}", dir.display()));
        }
        _ => {}
    }
    let meta = fs::symlink_metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    let dir = dir.to_path_buf();
    let unusable = if meta.uid() != uid {
        Unusable::OtherOwner {
            dir,
            owner: meta.uid(),
            uid,
        }
    } else if !meta.is_dir() {
        Unusable::NotADirectory(dir)
    } else if meta.mode() & 0o777 != 0o700 {
        Unusable::Open {
            dir,
            mode: meta.mode() & 0o777,
        }
    } else {
        return Ok(());
    };
    Err(unusable.into())
}

/// Why the control-socket folder can't be used.
#[derive(Debug)]
pub enum Unusable {
    OtherOwner { dir: PathBuf, owner: u32, uid: u32 },
    NotADirectory(PathBuf),
    Open { dir: PathBuf, mode: u32 },
}

impl Unusable {
    /// The command that makes the folder usable again.
    pub fn fix(&self) -> String {
        match self {
            // /tmp's sticky bit lets only the owner or root remove it.
            Unusable::OtherOwner { dir, .. } => format!(
                "`sudo rm -rf {}`, or restart, which empties /tmp",
                dir.display()
            ),
            Unusable::NotADirectory(dir) => format!("rm {}", dir.display()),
            Unusable::Open { dir, .. } => format!("chmod 700 {}", dir.display()),
        }
    }
}

impl std::fmt::Display for Unusable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unusable::OtherOwner { dir, owner, uid } => write!(
                f,
                "{} belongs to uid {owner}, not you (uid {uid})",
                dir.display()
            ),
            Unusable::NotADirectory(dir) => write!(f, "{} isn't a directory", dir.display()),
            Unusable::Open { dir, mode } => write!(
                f,
                "{} has mode {mode:o}; it must be 700, so only you can reach its sockets",
                dir.display()
            ),
        }
    }
}

impl std::error::Error for Unusable {}

/// Where the request record goes (`forge::record`): the file
/// `HEMLOCK_GH_RECORD` names, when [`record_path`] allows it outside
/// HemLock's and other tools' homes (`~/.cache`, `~/.local`, `~/.config`
/// and the `XDG_CACHE_HOME`, `XDG_STATE_HOME` and `XDG_CONFIG_HOME` they
/// may be moved to), so a measuring run never writes among real state.
/// `None` turns the record off.
pub fn gh_record() -> Option<PathBuf> {
    let path = PathBuf::from(non_empty(std::env::var_os("HEMLOCK_GH_RECORD"))?);
    let home = home().ok()?;
    let mut refused: Vec<PathBuf> = [".cache", ".local", ".config"]
        .iter()
        .map(|dir| home.join(dir))
        .collect();
    refused.extend(
        ["XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]
            .iter()
            .filter_map(|var| non_empty(std::env::var_os(var)).map(PathBuf::from)),
    );
    record_path(&path, &refused)
}

/// `path` with its folder's links and `..` resolved, unless it's relative,
/// names no file, is itself a link, or lands inside any of `refused`
/// (their links resolved too): a `..` or a link can't carry the record
/// into a folder the plain path stays out of.
fn record_path(path: &Path, refused: &[PathBuf]) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let name = path.file_name()?;
    let at = fs::canonicalize(path.parent()?).ok()?.join(name);
    if fs::symlink_metadata(&at).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return None;
    }
    let inside = refused
        .iter()
        .any(|dir| at.starts_with(fs::canonicalize(dir).unwrap_or_else(|_| dir.clone())));
    (!inside).then_some(at)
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
    // Unique per write, so two threads writing one file don't share it.
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tmp_name.push(format!(".tmp-{}-{n}", std::process::id()));
    let tmp = dir.join(tmp_name);
    fs::write(&tmp, contents).with_context(|| format!("writing {}", tmp.display()))?;
    rename_or_remove(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
}

/// Renames `tmp` to `dest`, removing `tmp` if that fails, so a failed
/// replace leaves no temp file behind.
pub fn rename_or_remove(tmp: &Path, dest: &Path) -> std::io::Result<()> {
    fs::rename(tmp, dest).inspect_err(|_| {
        let _ = fs::remove_file(tmp);
    })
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
    fn the_record_stays_out_of_real_state_however_its_path_is_spelled() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let (state, out) = (root.join("state"), root.join("out"));
        fs::create_dir_all(state.join("sub")).unwrap();
        fs::create_dir_all(&out).unwrap();
        let refused = [state.clone()];
        let ok = out.join("r.jsonl");
        assert_eq!(record_path(&ok, &refused), Some(ok.clone()));
        assert_eq!(
            record_path(Path::new("r.jsonl"), &refused),
            None,
            "relative"
        );
        assert_eq!(record_path(&state.join("r.jsonl"), &refused), None);
        let dotted = out.join("../state/sub/r.jsonl");
        assert_eq!(record_path(&dotted, &refused), None, "through ..");
        std::os::unix::fs::symlink(&state, root.join("link")).unwrap();
        let linked = root.join("link/r.jsonl");
        assert_eq!(record_path(&linked, &refused), None, "through a link");
        std::os::unix::fs::symlink(state.join("x"), out.join("file-link")).unwrap();
        assert_eq!(
            record_path(&out.join("file-link"), &refused),
            None,
            "the file a link"
        );
        assert_eq!(record_path(&out.join(".."), &refused), None, "no file name");
    }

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
    fn the_control_dir_must_be_a_private_directory_of_this_user() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let uid = fs::metadata(tmp.path()).unwrap().uid();
        let dir = tmp.path().join("hemlock-x");
        private_dir(&dir, uid).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        private_dir(&dir, uid).unwrap();

        let fix = |dir: &Path, uid: u32| {
            private_dir(dir, uid)
                .unwrap_err()
                .downcast_ref::<Unusable>()
                .unwrap()
                .fix()
        };
        let shown = dir.display();
        assert_eq!(
            fix(&dir, uid + 1),
            format!("`sudo rm -rf {shown}`, or restart, which empties /tmp"),
            "another user's, which /tmp's sticky bit keeps from you"
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            fix(&dir, uid),
            format!("chmod 700 {shown}"),
            "others can open it"
        );

        let link = tmp.path().join("link");
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(fix(&link, uid), format!("rm {}", link.display()), "a link");
    }

    #[test]
    fn a_failed_rename_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join(".hl.tmp-1");
        std::os::unix::fs::symlink("hemlock", &tmp).unwrap();
        let busy = dir.path().join("hl");
        fs::create_dir(&busy).unwrap();
        fs::write(busy.join("keep"), "").unwrap();
        assert!(rename_or_remove(&tmp, &busy).is_err());
        assert!(fs::symlink_metadata(&tmp).is_err(), "the temp link is gone");
        assert!(busy.join("keep").exists());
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

    #[test]
    fn threads_writing_one_file_at_once_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("shared");
        let texts: Vec<String> = (0..16)
            .map(|n| format!("writer {n} ").repeat(4096))
            .collect();
        let results: Vec<Result<()>> = std::thread::scope(|s| {
            let writers: Vec<_> = texts
                .iter()
                .map(|text| {
                    s.spawn(|| (0..20).try_for_each(|_| write_atomic(&file, text.as_bytes())))
                })
                .collect();
            writers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        for result in results {
            result.unwrap();
        }
        let left = fs::read_to_string(&file).unwrap();
        assert!(texts.contains(&left), "one writer's whole text");
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp files left"
        );
    }
}

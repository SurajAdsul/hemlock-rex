//! The short name `hl`: a relative link `hl -> hemlock` beside the
//! `hemlock` that `PATH` finds. Every installer ships only `hemlock`, and
//! Homebrew already has an unrelated `hl`, so HemLock makes the link
//! itself and never replaces an `hl` that isn't its own.

use crate::paths::{find_on_path, invoked_binary, rename_or_remove, same_file};
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};

const LINK: &str = "hl";
const TARGET: &str = "hemlock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Linked,
    Missing,
    /// HemLock's link, pointing at a `hemlock` that's gone.
    Dangling,
    /// A working link to another `hemlock`, such as a dev build: someone
    /// made it on purpose, so it's left alone.
    OtherHemlock(PathBuf),
    /// Another program's `hl`, links followed where they lead somewhere.
    TakenByOther(PathBuf),
}

pub fn check(bin_dir: &Path) -> Status {
    let link = bin_dir.join(LINK);
    let Ok(meta) = fs::symlink_metadata(&link) else {
        return Status::Missing;
    };
    if meta.is_symlink() {
        if same_file(&link, &bin_dir.join(TARGET)) {
            return Status::Linked;
        }
        let ours = fs::read_link(&link).is_ok_and(|to| to.file_name() == Some(TARGET.as_ref()));
        if ours {
            return match fs::canonicalize(&link) {
                Ok(other) => Status::OtherHemlock(other),
                Err(_) => Status::Dangling,
            };
        }
    }
    Status::TakenByOther(fs::canonicalize(&link).unwrap_or(link))
}

/// Makes `hl` lead to `hemlock` unless another program, or another
/// `hemlock`, owns the name. Returns the status afterwards: `Linked`,
/// `OtherHemlock` or `TakenByOther`.
pub fn ensure(bin_dir: &Path) -> Result<Status> {
    match check(bin_dir) {
        Status::Missing | Status::Dangling => {}
        status => return Ok(status),
    }
    if !bin_dir.join(TARGET).exists() {
        bail!("there's no {TARGET} in {} to link hl to", bin_dir.display());
    }
    // A fresh link renamed over the old one, so `hl` is never missing.
    let tmp = bin_dir.join(format!(".{LINK}.tmp-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    std::os::unix::fs::symlink(TARGET, &tmp)
        .with_context(|| format!("creating a link in {}", bin_dir.display()))?;
    rename_or_remove(&tmp, &bin_dir.join(LINK))
        .with_context(|| format!("putting hl in {}", bin_dir.display()))?;
    Ok(check(bin_dir))
}

/// Removes `hl` if it's HemLock's link. Returns whether it removed one.
pub fn remove(bin_dir: &Path) -> Result<bool> {
    match check(bin_dir) {
        Status::Linked | Status::Dangling => {
            let link = bin_dir.join(LINK);
            fs::remove_file(&link).with_context(|| format!("removing {}", link.display()))?;
            Ok(true)
        }
        Status::Missing | Status::OtherHemlock(_) | Status::TakenByOther(_) => Ok(false),
    }
}

/// Where `hl` belongs: the directory of the `hemlock` on `PATH`, not
/// canonicalized (for Homebrew that's `<prefix>/bin`, never the Cellar).
/// `None` when that `hemlock` isn't the binary running, such as a build
/// in `target/`, so a dev build never touches an installed copy.
pub fn bin_dir() -> Result<Option<PathBuf>> {
    let me = invoked_binary()?;
    Ok(find_on_path(TARGET.as_ref())
        .filter(|found| *found == me || same_file(found, &me))
        .and_then(|found| found.parent().map(Path::to_owned)))
}

/// One line for the user about `status`, or `None` when there's nothing
/// to say.
pub fn describe(bin_dir: &Path, status: &Status) -> Option<String> {
    let dir = bin_dir.display();
    match status {
        Status::Linked => Some(format!("hl runs HemLock (link in {dir}).")),
        Status::TakenByOther(other) => Some(format!(
            "{dir}/hl is another program ({}), so HemLock left it alone. \
             For a short name, add `alias hl=hemlock` to your shell's rc file.",
            other.display()
        )),
        Status::OtherHemlock(other) => Some(format!(
            "{dir}/hl runs another hemlock ({}), so HemLock left it alone. \
             Remove the link for hl to run this one.",
            other.display()
        )),
        Status::Missing | Status::Dangling => None,
    }
}

/// Ensures the link beside the `hemlock` on `PATH`, for `rex install` and
/// `upgrade`. Says what it did; a problem only warns.
pub fn link_on_path() {
    let outcome = bin_dir().and_then(|dir| {
        let Some(dir) = dir else {
            return Ok(None);
        };
        let before = check(&dir);
        let after = ensure(&dir)?;
        Ok(if before == Status::Linked {
            None
        } else {
            describe(&dir, &after)
        })
    });
    match outcome {
        Ok(Some(line)) => println!("{line}"),
        Ok(None) => {}
        Err(e) => eprintln!("warning: couldn't link hl to hemlock: {e:#}"),
    }
}

/// Removes HemLock's link beside the `hemlock` on `PATH`, for
/// `rex uninstall`.
pub fn unlink_on_path() {
    let outcome = bin_dir().and_then(|dir| match dir {
        Some(dir) => remove(&dir).map(|removed| removed.then_some(dir)),
        None => Ok(None),
    });
    match outcome {
        Ok(Some(dir)) => println!("Removed the hl link from {}.", dir.display()),
        Ok(None) => {}
        Err(e) => eprintln!("warning: couldn't remove the hl link: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn bin_with_hemlock() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("hemlock"), "#!/bin/sh\n").unwrap();
        dir
    }

    #[test]
    fn ensure_makes_a_relative_link_once() {
        let bin = bin_with_hemlock();
        assert_eq!(check(bin.path()), Status::Missing);
        assert_eq!(ensure(bin.path()).unwrap(), Status::Linked);
        assert_eq!(
            fs::read_link(bin.path().join("hl")).unwrap(),
            PathBuf::from("hemlock")
        );
        assert_eq!(ensure(bin.path()).unwrap(), Status::Linked);
        assert_eq!(check(bin.path()), Status::Linked);
    }

    #[test]
    fn a_homebrew_link_survives_an_upgrade() {
        let prefix = tempfile::tempdir().unwrap();
        let bin = prefix.path().join("bin");
        let cellar = |v: &str| {
            prefix
                .path()
                .join(format!("Cellar/hemlock/{v}/bin/hemlock"))
        };
        for v in ["0.1", "0.2"] {
            fs::create_dir_all(cellar(v).parent().unwrap()).unwrap();
            fs::write(cellar(v), v).unwrap();
        }
        fs::create_dir_all(&bin).unwrap();
        symlink(cellar("0.1"), bin.join("hemlock")).unwrap();

        ensure(&bin).unwrap();
        assert_eq!(
            fs::read_link(bin.join("hl")).unwrap(),
            PathBuf::from("hemlock")
        );

        fs::remove_file(bin.join("hemlock")).unwrap();
        symlink(cellar("0.2"), bin.join("hemlock")).unwrap();
        assert_eq!(check(&bin), Status::Linked);
        assert_eq!(fs::read_to_string(bin.join("hl")).unwrap(), "0.2");
    }

    #[test]
    fn another_programs_hl_is_left_alone() {
        let bin = bin_with_hemlock();
        let other = bin.path().join("hl");
        fs::write(&other, "log viewer").unwrap();
        let taken = Status::TakenByOther(fs::canonicalize(&other).unwrap());
        assert_eq!(ensure(bin.path()).unwrap(), taken);
        assert!(!remove(bin.path()).unwrap());
        assert_eq!(fs::read_to_string(&other).unwrap(), "log viewer");
        let line = describe(bin.path(), &taken).unwrap();
        assert!(line.contains("alias hl=hemlock"), "{line}");
    }

    #[test]
    fn a_link_to_another_program_is_someone_elses() {
        let bin = bin_with_hemlock();
        let elsewhere = tempfile::tempdir().unwrap();
        let viewer = elsewhere.path().join("hl-viewer");
        fs::write(&viewer, "").unwrap();
        symlink(&viewer, bin.path().join("hl")).unwrap();
        assert!(matches!(check(bin.path()), Status::TakenByOther(_)));
        assert!(!remove(bin.path()).unwrap());
    }

    #[test]
    fn a_dangling_link_is_repointed_and_removable() {
        let bin = bin_with_hemlock();
        symlink("/gone/hemlock", bin.path().join("hl")).unwrap();
        assert_eq!(check(bin.path()), Status::Dangling);
        assert_eq!(ensure(bin.path()).unwrap(), Status::Linked);

        fs::remove_file(bin.path().join("hemlock")).unwrap();
        assert_eq!(check(bin.path()), Status::Dangling);
        assert!(remove(bin.path()).unwrap());
        assert_eq!(check(bin.path()), Status::Missing);
    }

    #[test]
    fn a_working_link_to_another_hemlock_is_left_alone() {
        let bin = bin_with_hemlock();
        let dev = tempfile::tempdir().unwrap();
        let build = dev.path().join("hemlock");
        fs::write(&build, "dev build").unwrap();
        symlink(&build, bin.path().join("hl")).unwrap();
        let other = Status::OtherHemlock(fs::canonicalize(&build).unwrap());
        assert_eq!(check(bin.path()), other);
        assert_eq!(ensure(bin.path()).unwrap(), other);
        assert!(!remove(bin.path()).unwrap());
        assert_eq!(fs::read_link(bin.path().join("hl")).unwrap(), build);
        let line = describe(bin.path(), &other).unwrap();
        assert!(line.contains("another hemlock"), "{line}");
    }

    #[test]
    fn remove_takes_only_hemlocks_link() {
        let bin = bin_with_hemlock();
        assert!(!remove(bin.path()).unwrap());
        ensure(bin.path()).unwrap();
        assert!(remove(bin.path()).unwrap());
        assert_eq!(check(bin.path()), Status::Missing);
        assert!(bin.path().join("hemlock").exists());
    }

    #[test]
    fn ensure_needs_a_hemlock_to_point_at() {
        let empty = tempfile::tempdir().unwrap();
        assert!(ensure(empty.path()).is_err());
        assert_eq!(check(empty.path()), Status::Missing);
    }
}

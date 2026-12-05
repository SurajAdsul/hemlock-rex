//! How the running binary was installed, read from what each install
//! method leaves on disk.
//!
//! - Homebrew keeps the binary in `<prefix>/Cellar/hemlock/<version>/bin`
//!   and links it from `<prefix>/bin`.
//! - `cargo install` puts it in `$CARGO_HOME/bin` and records the package
//!   in `$CARGO_HOME/.crates2.json`.
//! - The shell installer (cargo-dist's) also puts it in `$CARGO_HOME/bin`,
//!   or `$HEMLOCK_REX_INSTALL_DIR/bin`, and writes
//!   `$XDG_CONFIG_HOME/hemlock-rex/hemlock-rex-receipt.json` naming that
//!   prefix, unless the user turned the receipt off.

use super::plan::{CRATE, Method};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// `binaries` are this binary's paths: as invoked and as the OS reports
/// it. Each is also tried with links resolved.
pub fn detect(binaries: &[PathBuf], cargo_home: &Path, config_home: &Path) -> Result<Method> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in binaries {
        paths.push(path.clone());
        paths.extend(fs::canonicalize(path).ok());
    }
    let in_dir = |dir: &Path| {
        paths
            .iter()
            .any(|p| p.parent().is_some_and(|parent| same_dir(parent, dir)))
    };

    if paths.iter().any(|p| in_cellar(p)) {
        return Ok(Method::Homebrew);
    }
    let cargo_bin = cargo_home.join("bin");
    if in_dir(&cargo_bin) && cargo_installed(cargo_home)? {
        return Ok(Method::Cargo);
    }
    if let Some(prefix) = receipt_prefix(config_home)?
        && in_dir(&prefix.join("bin"))
    {
        return Ok(Method::Shell { prefix });
    }
    if in_dir(&cargo_bin) {
        return Ok(Method::Shell {
            prefix: cargo_home.to_owned(),
        });
    }
    Ok(Method::Unknown)
}

/// `…/Cellar/hemlock/…`.
fn in_cellar(path: &Path) -> bool {
    let names: Vec<_> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    names
        .windows(2)
        .any(|w| w[0] == "Cellar" && w[1] == "hemlock")
}

/// Whether `.crates2.json` lists this crate with the `hemlock` binary.
fn cargo_installed(cargo_home: &Path) -> Result<bool> {
    #[derive(Deserialize)]
    struct Crates2 {
        installs: BTreeMap<String, Install>,
    }
    #[derive(Deserialize)]
    struct Install {
        #[serde(default)]
        bins: BTreeSet<String>,
    }
    let path = cargo_home.join(".crates2.json");
    let Some(text) = read_if_present(&path)? else {
        return Ok(false);
    };
    let records: Crates2 =
        serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    // Keys look like `hemlock-rex 0.1.1 (registry+https://…)`.
    Ok(records.installs.iter().any(|(id, install)| {
        id.split(' ').next() == Some(CRATE) && install.bins.contains("hemlock")
    }))
}

/// The prefix the shell installer's receipt names, if there is a receipt.
fn receipt_prefix(config_home: &Path) -> Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Receipt {
        install_prefix: PathBuf,
    }
    let path = config_home.join(format!("{CRATE}/{CRATE}-receipt.json"));
    let Some(text) = read_if_present(&path)? else {
        return Ok(None);
    };
    let receipt: Receipt =
        serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))?;
    Ok(Some(receipt.install_prefix))
}

fn read_if_present(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Layout {
        tmp: tempfile::TempDir,
    }

    impl Layout {
        fn new() -> Layout {
            Layout {
                tmp: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.tmp.path().join(rel)
        }

        /// Writes `contents` at `rel`, creating its directories.
        fn file(&self, rel: &str, contents: &str) -> PathBuf {
            let path = self.path(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }

        fn detect(&self, bin: &Path) -> Method {
            detect(
                &[bin.to_owned()],
                &self.path("home/.cargo"),
                &self.path("home/.config"),
            )
            .unwrap()
        }
    }

    const CRATES2: &str = r#"{"installs":{
        "ripgrep 14.1.0 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["rg"]},
        "hemlock-rex 0.1.1 (registry+https://github.com/rust-lang/crates.io-index)":{"version_req":null,"bins":["hemlock"],"features":[]}
    }}"#;

    #[test]
    fn a_homebrew_link_resolves_into_the_cellar() {
        let l = Layout::new();
        let real = l.file("brew/Cellar/hemlock/0.1.1/bin/hemlock", "");
        let link = l.path("brew/bin/hemlock");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&real, &link).unwrap();

        assert_eq!(l.detect(&link), Method::Homebrew);
    }

    #[test]
    fn a_binary_cargo_recorded_is_a_cargo_install() {
        let l = Layout::new();
        let bin = l.file("home/.cargo/bin/hemlock", "");
        l.file("home/.cargo/.crates2.json", CRATES2);

        assert_eq!(l.detect(&bin), Method::Cargo);
    }

    #[test]
    fn a_binary_in_cargo_bin_that_cargo_didnt_record_came_from_the_shell_installer() {
        let l = Layout::new();
        let bin = l.file("home/.cargo/bin/hemlock", "");
        assert_eq!(
            l.detect(&bin),
            Method::Shell {
                prefix: l.path("home/.cargo")
            }
        );

        l.file(
            "home/.cargo/.crates2.json",
            r#"{"installs":{"ripgrep 14.1.0 (registry+x)":{"bins":["rg"]}}}"#,
        );
        assert_eq!(
            l.detect(&bin),
            Method::Shell {
                prefix: l.path("home/.cargo")
            }
        );
    }

    #[test]
    fn the_receipt_finds_a_shell_install_outside_cargo_home() {
        let l = Layout::new();
        let bin = l.file("opt/hemlock/bin/hemlock", "");
        let prefix = l.path("opt/hemlock");
        l.file(
            "home/.config/hemlock-rex/hemlock-rex-receipt.json",
            &format!(
                r#"{{"install_prefix":{:?},"install_layout":"cargo-home","binaries":["hemlock"],"version":"0.1.1"}}"#,
                prefix.to_str().unwrap()
            ),
        );

        assert_eq!(l.detect(&bin), Method::Shell { prefix });
    }

    #[test]
    fn a_build_tree_binary_is_unknown_even_when_cargo_installed_another_copy() {
        let l = Layout::new();
        l.file("home/.cargo/bin/hemlock", "");
        l.file("home/.cargo/.crates2.json", CRATES2);
        let bin = l.file("repo/target/debug/hemlock", "");

        assert_eq!(l.detect(&bin), Method::Unknown);
    }

    #[test]
    fn a_corrupt_cargo_record_is_an_error_not_a_guess() {
        let l = Layout::new();
        let bin = l.file("home/.cargo/bin/hemlock", "");
        l.file("home/.cargo/.crates2.json", "{not json");

        let err = detect(&[bin], &l.path("home/.cargo"), &l.path("home/.config")).unwrap_err();
        assert!(format!("{err:#}").contains(".crates2.json"), "{err:#}");
    }
}

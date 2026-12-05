//! The agent CLIs HemLock knows: how to spot one in a pane and how to
//! start one already asked. Prompt ranking reads the same table, through
//! [`App`].

use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub struct Cli {
    /// The command, as `hl agents --set` takes it.
    pub name: &'static str,
    /// Other names its process goes by.
    pub aliases: &'static [&'static str],
    /// What it calls itself in Rex's `program_status`.
    pub apps: &'static [&'static str],
    /// The arguments before the prompt that start it with the prompt as
    /// its first message, ending in `--` where the CLI takes it, so a
    /// prompt that starts with `-` isn't read as a flag; `None` for a CLI
    /// HemLock only detects.
    pub start: Option<&'static [&'static str]>,
}

const fn cli(
    name: &'static str,
    aliases: &'static [&'static str],
    apps: &'static [&'static str],
    start: Option<&'static [&'static str]>,
) -> Cli {
    Cli {
        name,
        aliases,
        apps,
        start,
    }
}

pub static CLIS: &[Cli] = &[
    cli("claude", &[], &["claude-code", "claude"], Some(&["--"])),
    cli("codex", &[], &["codex"], Some(&["--"])),
    cli("opencode", &[], &["opencode"], Some(&["--prompt"])),
    cli("gemini", &[], &["gemini", "gemini-cli"], Some(&["-i"])),
    cli(
        "agy",
        &["antigravity"],
        &["agy", "antigravity"],
        Some(&["--prompt-interactive"]),
    ),
    cli(
        "cursor-agent",
        &[],
        &["cursor-agent", "cursor"],
        Some(&["--"]),
    ),
    cli("grok", &[], &["grok"], Some(&[])),
    cli("pi", &[], &["pi"], Some(&["--"])),
    cli("copilot", &[], &["copilot"], Some(&["-i"])),
    cli(
        "qwen",
        &["qwen-code"],
        &["qwen", "qwen-code"],
        Some(&["-i"]),
    ),
    cli("amp", &[], &["amp"], None),
    cli("aider", &[], &["aider"], None),
    cli("goose", &[], &["goose"], None),
    cli("crush", &[], &["crush"], None),
    cli("droid", &[], &["droid"], None),
    cli("kilo", &["kilocode"], &["kilo", "kilocode"], None),
    cli("cline", &[], &["cline"], None),
    cli("auggie", &[], &["auggie"], None),
];

/// By its command name or an alias.
pub fn named(name: &str) -> Option<&'static Cli> {
    CLIS.iter()
        .find(|c| c.name == name || c.aliases.contains(&name))
}

/// By the app name a program reported to Rex.
pub fn by_app(app: &str) -> Option<&'static Cli> {
    CLIS.iter().find(|c| c.apps.contains(&app))
}

const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "nu", "elvish", "xonsh",
];

pub fn is_shell(name: &str) -> bool {
    SHELLS.contains(&name)
}

/// Agent CLIs often install outside the `PATH` a Rex action runs with.
const EXTRA_BIN_DIRS: &[&str] = &[
    ".local/bin",
    ".npm-global/bin",
    ".cargo/bin",
    ".opencode/bin",
    ".grok/bin",
    ".bun/bin",
];
const EXTRA_SYSTEM_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

/// Where to look for an agent CLI: `PATH`, then the usual install folders.
pub fn search_path() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::home_dir() {
        dirs.extend(EXTRA_BIN_DIRS.iter().map(|d| home.join(d)));
    }
    dirs.extend(EXTRA_SYSTEM_DIRS.iter().map(PathBuf::from));
    let mut seen = Vec::new();
    dirs.retain(|d| {
        let new = !seen.contains(d);
        seen.push(d.clone());
        new
    });
    dirs
}

impl Cli {
    /// Its executable, if it's installed.
    pub fn find(&self, dirs: &[PathBuf]) -> Option<PathBuf> {
        dirs.iter()
            .map(|dir| dir.join(self.name))
            .find(|p| crate::paths::is_executable(p))
    }

    /// The argv that starts it with `prompt` as its first message.
    pub fn start_argv(&self, exe: &Path, prompt: &str) -> Option<Vec<String>> {
        let before = self.start?;
        let mut argv = vec![exe.to_string_lossy().into_owned()];
        argv.extend(before.iter().map(|a| (*a).to_owned()));
        // Without `--` before it, a leading space keeps a prompt that
        // starts with `-` from reading as a flag.
        argv.push(if before.last() != Some(&"--") && prompt.starts_with('-') {
            format!(" {prompt}")
        } else {
            prompt.to_owned()
        });
        Some(argv)
    }
}

/// The program in a pane, as prompt ranking and agent detection see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum App {
    Agent(&'static Cli),
    Shell,
    Other(String),
}

impl App {
    /// From a name in frontmatter, or a process's label.
    pub fn named(name: &str) -> App {
        let stem = App::stem(name);
        match named(&stem) {
            Some(cli) => App::Agent(cli),
            None if is_shell(&stem) => App::Shell,
            None => App::Other(stem),
        }
    }

    /// `claude` from `/opt/bin/claude`, `-zsh` or `Python3.13`'s `python3`:
    /// the file name, lowercase, before its first dot.
    pub fn stem(name: &str) -> String {
        let name = name.trim().trim_start_matches('-').to_ascii_lowercase();
        let name = name.rsplit('/').next().unwrap_or(&name);
        name.split('.').next().unwrap_or(name).to_owned()
    }

    /// From what Rex reports about a process: the script an interpreter
    /// runs, else argv0, else the executable's name. (Claude Code's
    /// executable is named after its version, so `name` comes last.) A
    /// shell's executable is a shell whatever its argv0 says.
    pub fn from_process(script: Option<&str>, argv0: Option<&str>, name: Option<&str>) -> App {
        if name.is_some_and(|n| is_shell(&App::stem(n))) {
            return App::Shell;
        }
        [script, argv0, name]
            .into_iter()
            .flatten()
            .find(|s| !s.trim().is_empty())
            .map_or(App::Shell, App::named)
    }

    pub fn label(&self) -> &str {
        match self {
            App::Agent(cli) => cli.name,
            App::Shell => "shell",
            App::Other(name) => name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str) -> App {
        App::Agent(named(name).unwrap())
    }

    #[test]
    fn recognises_apps_the_way_rex_reports_them() {
        // Claude Code: argv0 "claude", executable named after its version.
        assert_eq!(
            App::from_process(None, Some("claude"), Some("2.1.337")),
            agent("claude")
        );
        assert_eq!(
            App::from_process(None, Some("-zsh"), Some("zsh")),
            App::Shell
        );
        assert_eq!(
            App::from_process(
                Some("/opt/lib/codex/bin/codex.js"),
                Some("node"),
                Some("node")
            ),
            agent("codex")
        );
        assert_eq!(
            App::from_process(None, Some("vim"), None),
            App::Other("vim".into())
        );
        assert_eq!(
            App::from_process(None, Some("claude"), Some("bash")),
            App::Shell,
            "exec -a claude bash"
        );
        assert_eq!(App::named("Claude"), agent("claude"));
        assert_eq!(App::named("kilocode"), agent("kilo"));
    }

    #[test]
    fn rex_app_names_map_to_their_cli() {
        assert_eq!(by_app("claude-code").map(|c| c.name), Some("claude"));
        assert_eq!(by_app("codex").map(|c| c.name), Some("codex"));
        assert_eq!(by_app("make"), None);
    }

    #[test]
    fn names_aliases_and_apps_are_unique_across_the_table() {
        let mut names: Vec<&str> = CLIS
            .iter()
            .flat_map(|c| std::iter::once(c.name).chain(c.aliases.iter().copied()))
            .collect();
        let mut apps: Vec<&str> = CLIS.iter().flat_map(|c| c.apps.iter().copied()).collect();
        for list in [&mut names, &mut apps] {
            let len = list.len();
            list.sort_unstable();
            list.dedup();
            assert_eq!(list.len(), len);
        }
    }

    #[test]
    fn starts_each_cli_with_the_prompt_where_it_takes_one() {
        let argv = |name: &str| named(name).unwrap().start_argv(Path::new(name), "fix it");
        assert_eq!(argv("claude").unwrap(), ["claude", "--", "fix it"]);
        assert_eq!(
            argv("opencode").unwrap(),
            ["opencode", "--prompt", "fix it"]
        );
        assert_eq!(argv("pi").unwrap(), ["pi", "--", "fix it"]);
        assert_eq!(
            argv("agy").unwrap(),
            ["agy", "--prompt-interactive", "fix it"]
        );
        assert_eq!(argv("aider"), None);
    }

    #[test]
    fn a_prompt_starting_with_a_dash_is_never_read_as_a_flag() {
        for cli in CLIS {
            let Some(argv) = cli.start_argv(Path::new(cli.name), "--help me") else {
                continue;
            };
            let (prompt, before) = argv.split_last().unwrap();
            assert!(
                before.last().map(String::as_str) == Some("--") || !prompt.starts_with('-'),
                "{argv:?}"
            );
            assert_eq!(prompt.trim_start(), "--help me");
        }
    }

    #[test]
    fn finds_an_installed_cli_in_the_dirs_given() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("codex");
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dirs = [PathBuf::from("/nonexistent"), dir.path().to_owned()];
        assert_eq!(named("codex").unwrap().find(&dirs), Some(exe));
        assert_eq!(named("claude").unwrap().find(&dirs), None);
    }
}

use super::template::Template;
use std::fmt;
use std::str::FromStr;

/// A prompt's file stem: lowercase letters, digits, `-` and `_`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromptId(String);

impl PromptId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for PromptId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
        if valid {
            Ok(PromptId(s.to_owned()))
        } else {
            Err(format!(
                "{s:?} isn't a prompt id: use lowercase letters, digits, - and _"
            ))
        }
    }
}

impl fmt::Display for PromptId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone)]
pub struct Prompt {
    pub id: PromptId,
    pub title: String,
    pub tags: Vec<String>,
    /// A ranking hint, never a filter.
    pub apps: Vec<App>,
    /// Press Enter after pasting.
    pub submit: bool,
    /// A quick slot, 1 to 9.
    pub pinned: Option<u8>,
    pub body: Template,
}

/// The program in a pane, as far as ranking cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum App {
    Claude,
    Codex,
    Shell,
    Other(String),
}

const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "tcsh", "csh", "nu", "elvish", "xonsh",
];

impl App {
    /// From a name in frontmatter, or a process's label.
    pub fn named(name: &str) -> App {
        let name = name.trim().trim_start_matches('-').to_ascii_lowercase();
        let name = name.rsplit('/').next().unwrap_or(&name);
        let stem = name.split('.').next().unwrap_or(name);
        match stem {
            "claude" => App::Claude,
            "codex" => App::Codex,
            s if SHELLS.contains(&s) => App::Shell,
            s => App::Other(s.to_owned()),
        }
    }

    /// From what Rex reports about a pane's foreground process: the script
    /// an interpreter runs, else argv0, else the executable's name. (Claude
    /// Code's executable is named after its version, so `name` comes last.)
    pub fn from_process(script: Option<&str>, argv0: Option<&str>, name: Option<&str>) -> App {
        [script, argv0, name]
            .into_iter()
            .flatten()
            .find(|s| !s.trim().is_empty())
            .map_or(App::Shell, App::named)
    }

    /// Two letters for a list row: `cc`, `cx`, `sh`, or the start of the
    /// program's name.
    pub fn badge(&self) -> String {
        match self {
            App::Claude => "cc".to_owned(),
            App::Codex => "cx".to_owned(),
            App::Shell => "sh".to_owned(),
            App::Other(name) => name.chars().take(2).collect(),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            App::Claude => "claude",
            App::Codex => "codex",
            App::Shell => "shell",
            App::Other(name) => name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_ids_are_safe_file_stems() {
        assert!("fix-test_2".parse::<PromptId>().is_ok());
        for bad in ["", "../x", "a/b", "Caps", "has space", "x.md"] {
            assert!(
                bad.parse::<PromptId>().is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn recognises_apps_the_way_rex_reports_them() {
        // Claude Code: argv0 "claude", executable named after its version.
        assert_eq!(
            App::from_process(None, Some("claude"), Some("2.1.337")),
            App::Claude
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
            App::Codex
        );
        assert_eq!(
            App::from_process(None, Some("vim"), None),
            App::Other("vim".into())
        );
        assert_eq!(App::named("Claude"), App::Claude);
    }

    #[test]
    fn badges_are_two_letters() {
        let badges: Vec<String> = ["claude", "codex", "zsh", "vim", "x"]
            .iter()
            .map(|n| App::named(n).badge())
            .collect();
        assert_eq!(badges, ["cc", "cx", "sh", "vi", "x"]);
    }
}

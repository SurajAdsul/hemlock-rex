use super::template::Template;
use crate::agent::clis::App;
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
}

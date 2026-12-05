//! Every HemLock feature, in one table. Adding a feature means a module, a
//! row here and a clap variant in `main.rs`.

use crate::rex::doctor::Check;

pub struct Feature {
    /// Also the Lua module name and the Rex action prefix.
    pub id: &'static str,
    pub title: &'static str,
    pub lua: &'static str,
    pub actions: &'static [ActionSpec],
    /// Extra `hemlock rex doctor` checks, run while the feature is enabled.
    pub checks: &'static [Check],
    /// Its row in the menu bare `hl` opens; `None` keeps it out.
    pub menu: Option<MenuEntry>,
}

pub struct MenuEntry {
    pub title: &'static str,
    pub subtitle: &'static str,
    /// What the menu runs this binary with.
    pub args: &'static [&'static str],
}

pub struct ActionSpec {
    /// `open` in feature `prompts` becomes the Rex action `hemlock_prompts_open`.
    pub name: &'static str,
    pub default_key: Option<&'static str>,
}

pub const FEATURES: &[Feature] = &[
    crate::pulls::FEATURE,
    crate::prompts::FEATURE,
    crate::agent::FEATURE,
    crate::diff::FEATURE,
];

impl Feature {
    pub fn action_name(&self, action: &ActionSpec) -> String {
        format!("hemlock_{}_{}", self.id, action.name)
    }
}

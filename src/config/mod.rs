//! `~/.config/hemlock/config.toml`, parsed once, and the plan Lua asks for.
//!
//! ```toml
//! [features.prompts]
//! enabled = true
//! keys = { open = "cmd+shift+p", paste = "" }   # "" unbinds
//!
//! [pulls]
//! default_view = "repo"   # or "queue"
//! order = "needs-you"     # or "updated"
//! open = "smart"          # or "popup", "tab", "split"
//! hide = []               # send-to-agent actions to leave out of the menu
//!
//! [agents]
//! cli = "claude"          # only this CLI's panes receive sends; unset: any
//!
//! [diff]
//! open = "smart"          # where ⇧⌘D opens hl diff, as [pulls] open
//! layout = "split"        # or "inline"
//! ```

pub mod cmd;

use crate::features::{FEATURES, Feature};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub features: BTreeMap<String, FeatureConfig>,
    #[serde(default)]
    pub pulls: PullsConfig,
    #[serde(default)]
    pub agents: AgentsConfig,
    #[serde(default)]
    pub diff: DiffConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    /// The agent CLI that receives sends; overrides `hl agents --set`.
    pub cli: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiffConfig {
    #[serde(default)]
    pub open: Placement,
    #[serde(default)]
    pub layout: DiffLayout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiffLayout {
    /// Old and new side by side.
    #[default]
    Split,
    /// One column, removed lines above added ones.
    Inline,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullsConfig {
    #[serde(default)]
    pub default_view: View,
    #[serde(default)]
    pub order: Order,
    #[serde(default)]
    pub open: Placement,
    /// Send-to-agent actions left out of the menu, by id.
    #[serde(default)]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read by pulls::send, which phase 5 puts on PR rows"
        )
    )]
    pub hide: Vec<String>,
}

/// Which PRs `hl pr` lists first. Outside a repo it's always the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum View {
    #[default]
    Repo,
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Order {
    /// Grouped by what needs you (decision 3).
    #[default]
    NeedsYou,
    /// One list, recently updated first.
    Updated,
}

/// Where a palette action opens a viewer (decision 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Placement {
    /// Take over an idle or HemLock pane, else split right.
    #[default]
    Smart,
    Popup,
    Tab,
    Split,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureConfig {
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Action name to key; `None` unbinds the action's default key.
    #[serde(default, deserialize_with = "keys")]
    pub keys: BTreeMap<String, Option<String>>,
}

fn enabled_by_default() -> bool {
    true
}

fn keys<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Option<String>>, D::Error> {
    let raw = BTreeMap::<String, String>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .map(|(action, key)| (action, Some(key).filter(|k| !k.is_empty())))
        .collect())
}

impl Config {
    /// Where a feature's palette action opens its viewer.
    pub fn placement(&self, feature: &str) -> Placement {
        match feature {
            "pulls" => self.pulls.open,
            "diff" => self.diff.open,
            _ => Placement::default(),
        }
    }

    /// A missing file means every default.
    pub fn load(path: &Path) -> Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => Config::parse(&text).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Config> {
        Ok(toml::from_str(text)?)
    }
}

/// The plan for the user's config file: what `hemlock rex plan` prints.
pub fn load_plan(config_file: &Path) -> Result<Plan> {
    plan(FEATURES, &Config::load(config_file)?)
}

/// What the Lua loader registers: the enabled features and each action's key.
#[derive(Debug, Serialize)]
pub struct Plan {
    pub features: Vec<PlannedFeature>,
}

#[derive(Debug, Serialize)]
pub struct PlannedFeature {
    pub id: &'static str,
    pub title: &'static str,
    pub actions: Vec<PlannedAction>,
}

#[derive(Debug, Serialize)]
pub struct PlannedAction {
    pub name: &'static str,
    /// The Rex action name, such as `hemlock_prompts_open`.
    pub action: String,
    pub key: Option<String>,
}

/// Merges the user's overrides into the defaults. A key set for an action a
/// feature doesn't have is an error, so a typo doesn't silently do nothing;
/// a feature this binary doesn't know is skipped.
pub fn plan(features: &[Feature], config: &Config) -> Result<Plan> {
    let mut planned = Vec::new();
    for feature in features {
        let user = config.features.get(feature.id);
        if user.is_some_and(|u| !u.enabled) {
            continue;
        }
        if let Some(user) = user {
            for name in user.keys.keys() {
                if !feature.actions.iter().any(|a| a.name == name) {
                    let known: Vec<_> = feature.actions.iter().map(|a| a.name).collect();
                    bail!(
                        "config.toml sets a key for {}.{name}, but {} has only: {}",
                        feature.id,
                        feature.id,
                        known.join(", ")
                    );
                }
            }
        }
        let actions = feature
            .actions
            .iter()
            .map(|action| PlannedAction {
                name: action.name,
                action: feature.action_name(action),
                key: match user.and_then(|u| u.keys.get(action.name)) {
                    Some(over) => over.clone(),
                    None => action.default_key.map(str::to_owned),
                },
            })
            .collect();
        planned.push(PlannedFeature {
            id: feature.id,
            title: feature.title,
            actions,
        });
    }
    Ok(Plan { features: planned })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::{ActionSpec, Feature};

    const DEMO: Feature = Feature {
        id: "demo",
        title: "Demo",
        lua: "",
        checks: &[],
        menu: None,
        actions: &[
            ActionSpec {
                name: "open",
                default_key: Some("cmd+'"),
            },
            ActionSpec {
                name: "paste",
                default_key: None,
            },
        ],
    };

    fn keys_of(plan: &Plan) -> Vec<(String, Option<String>)> {
        plan.features[0]
            .actions
            .iter()
            .map(|a| (a.action.clone(), a.key.clone()))
            .collect()
    }

    #[test]
    fn no_config_gives_default_keys() {
        let plan = plan(&[DEMO], &Config::default()).unwrap();
        assert_eq!(
            keys_of(&plan),
            vec![
                ("hemlock_demo_open".into(), Some("cmd+'".into())),
                ("hemlock_demo_paste".into(), None),
            ]
        );
    }

    #[test]
    fn config_rebinds_unbinds_and_disables() {
        let config =
            Config::parse("[features.demo]\nkeys = { open = \"\", paste = \"cmd+shift+v\" }\n")
                .unwrap();
        let plan = plan(&[DEMO], &config).unwrap();
        assert_eq!(
            keys_of(&plan),
            vec![
                ("hemlock_demo_open".into(), None),
                ("hemlock_demo_paste".into(), Some("cmd+shift+v".into())),
            ]
        );

        let off = Config::parse("[features.demo]\nenabled = false\n").unwrap();
        assert!(super::plan(&[DEMO], &off).unwrap().features.is_empty());
    }

    #[test]
    fn a_key_for_an_unknown_action_is_an_error() {
        let config = Config::parse("[features.demo]\nkeys = { opne = \"cmd+o\" }\n").unwrap();
        assert!(plan(&[DEMO], &config).is_err());
    }

    #[test]
    fn the_pulls_section_has_defaults_and_rejects_unknown_values() {
        let defaults = Config::default().pulls;
        assert_eq!(
            (defaults.default_view, defaults.order, defaults.open),
            (View::Repo, Order::NeedsYou, Placement::Smart)
        );
        let set = Config::parse(
            "[pulls]\ndefault_view = \"queue\"\norder = \"updated\"\nopen = \"split\"\nhide = [\"fix-failing-check\"]\n",
        )
        .unwrap()
        .pulls;
        assert_eq!(
            (set.default_view, set.order, set.open),
            (View::Queue, Order::Updated, Placement::Split)
        );
        assert!(Config::parse("[pulls]\nopen = \"window\"\n").is_err());
        assert!(Config::parse("[pulls]\nsort = \"updated\"\n").is_err());
    }

    #[test]
    fn each_feature_has_its_own_placement() {
        let config = Config::parse(
            "[pulls]\nopen = \"tab\"\n[diff]\nopen = \"popup\"\nlayout = \"inline\"\n",
        )
        .unwrap();
        assert_eq!(config.placement("pulls"), Placement::Tab);
        assert_eq!(config.placement("diff"), Placement::Popup);
        assert_eq!(config.diff.layout, DiffLayout::Inline);
        let defaults = Config::default();
        assert_eq!(
            (defaults.placement("diff"), defaults.diff.layout),
            (Placement::Smart, DiffLayout::Split)
        );
        assert!(Config::parse("[diff]\nlayout = \"unified\"\n").is_err());
    }

    #[test]
    fn unknown_settings_are_rejected_at_parse() {
        assert!(Config::parse("[features.demo]\nenable = false\n").is_err());
    }
}

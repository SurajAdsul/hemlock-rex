//! `hemlock config`: where HemLock's files are, whether `config.toml`
//! parses, and which keys Rex binds to HemLock's actions.

use super::{Plan, load_plan};
use crate::features::{FEATURES, Feature};
use crate::paths::{Dirs, rex_init_lua};
use crate::rex::client::{Binding, Rex};
use crate::rex::doctor::{KeyState, Outcome, key_state, plan_outcome};
use crate::rex::install::plugin_dir;
use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Print JSON.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Where HemLock's files are, and whether each exists (the default).
    Path,
    /// Parse config.toml and report the first error. Exits 1 on an error.
    Check,
    /// Every HemLock action, its key, and whether Rex binds the key to it.
    Keys,
}

pub fn run(args: ConfigArgs) -> Result<ExitCode> {
    let dirs = Dirs::from_env()?;
    match args.cmd.unwrap_or(Cmd::Path) {
        Cmd::Path => path(&dirs, args.json),
        Cmd::Check => check(&dirs, args.json),
        Cmd::Keys => keys(&dirs, args.json),
    }
}

#[derive(Serialize)]
struct Location {
    name: &'static str,
    path: PathBuf,
    exists: bool,
}

fn path(dirs: &Dirs, json: bool) -> Result<ExitCode> {
    let init = rex_init_lua()?;
    let locations = [
        ("config.toml", dirs.config_file.clone()),
        ("prompts", dirs.prompts.clone()),
        ("usage", dirs.usage_file.clone()),
        ("rex init.lua", init.clone()),
        ("rex plugin", plugin_dir(&init)),
    ]
    .map(|(name, path)| Location {
        name,
        exists: path.exists(),
        path,
    });
    if json {
        println!("{}", serde_json::to_string_pretty(&locations)?);
    } else {
        for l in &locations {
            let state = if l.exists { "exists" } else { "missing" };
            println!("{:<13} {:<8} {}", l.name, state, l.path.display());
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Serialize)]
struct CheckReport<'a> {
    path: &'a Path,
    exists: bool,
    ok: bool,
    found: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

fn check(dirs: &Dirs, json: bool) -> Result<ExitCode> {
    let path = &dirs.config_file;
    let outcome = match plan_outcome(&load_plan(path), path) {
        Outcome::Pass(found) => match crate::pulls::hide_outcome(dirs) {
            warn @ Outcome::Warn { .. } => warn,
            _ => Outcome::Pass(found),
        },
        other => other,
    };
    let (ok, found, fix) = match outcome {
        Outcome::Pass(found) => (true, found, None),
        Outcome::Warn { found, fix } | Outcome::Fail { found, fix } => (false, found, Some(fix)),
        Outcome::Skip(found) => (false, found, None),
    };
    let report = CheckReport {
        path,
        exists: path.exists(),
        ok,
        found,
        fix,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if !report.ok {
        println!("{}: {}", path.display(), report.found);
        if let Some(fix) = &report.fix {
            println!("fix: {fix}");
        }
    } else if report.exists {
        println!("OK: {} ({})", path.display(), report.found);
    } else {
        println!(
            "OK: there is no {}, so HemLock uses its defaults ({})",
            path.display(),
            report.found
        );
    }
    Ok(if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Whether Rex runs an action, as its keymap says.
#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum InRex {
    /// Rex couldn't be asked.
    Unknown,
    /// The configured key runs the action.
    Bound,
    /// Nothing runs the action.
    Unbound,
    /// Another binding holds the configured key.
    Taken {
        by: Option<String>,
        source: Option<String>,
    },
    /// The action has no configured key, but a binding in Rex runs it.
    BoundTo {
        keys: String,
        source: Option<String>,
    },
}

#[derive(Debug, Serialize)]
struct KeyRow {
    feature: &'static str,
    action: String,
    enabled: bool,
    key: Option<String>,
    rex: InRex,
}

/// One row per action of every feature, enabled or not. `bindings` is
/// `None` when Rex couldn't be asked.
fn key_rows(features: &[Feature], plan: &Plan, bindings: Option<&[Binding]>) -> Vec<KeyRow> {
    let mut rows = Vec::new();
    for feature in features {
        let planned = plan.features.iter().find(|f| f.id == feature.id);
        for spec in feature.actions {
            let action = feature.action_name(spec);
            let key = planned
                .and_then(|p| p.actions.iter().find(|a| a.name == spec.name))
                .and_then(|a| a.key.clone());
            let rex = match (bindings, &key) {
                (None, _) => InRex::Unknown,
                (Some(bindings), Some(key)) => match key_state(key, &action, bindings) {
                    KeyState::Ours => InRex::Bound,
                    KeyState::Unbound => InRex::Unbound,
                    KeyState::Taken(b) => InRex::Taken {
                        by: b.action.clone(),
                        source: b.source.clone(),
                    },
                },
                (Some(bindings), None) => bindings
                    .iter()
                    .find(|b| b.mode.is_none() && b.action.as_deref() == Some(action.as_str()))
                    .map_or(InRex::Unbound, |b| InRex::BoundTo {
                        keys: b.keys.join(">"),
                        source: b.source.clone(),
                    }),
            };
            rows.push(KeyRow {
                feature: feature.id,
                action,
                enabled: planned.is_some(),
                key,
                rex,
            });
        }
    }
    rows
}

#[derive(Serialize)]
struct KeysReport {
    /// The config the Rex server loaded, when it answered.
    rex_config: Option<PathBuf>,
    /// Why Rex couldn't be asked.
    rex_error: Option<String>,
    actions: Vec<KeyRow>,
}

fn keys(dirs: &Dirs, json: bool) -> Result<ExitCode> {
    let plan = match load_plan(&dirs.config_file) {
        Ok(plan) => plan,
        Err(_) => return check(dirs, json),
    };
    let keymap = Rex::locate().and_then(|rex| rex.keymap());
    let report = match &keymap {
        Ok(keymap) => KeysReport {
            rex_config: Some(keymap.config.path.clone()),
            rex_error: None,
            actions: key_rows(FEATURES, &plan, Some(&keymap.bindings)),
        },
        Err(e) => KeysReport {
            rex_config: None,
            rex_error: Some(format!("{e:#}")),
            actions: key_rows(FEATURES, &plan, None),
        },
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(e) = &report.rex_error {
        println!("Rex didn't answer, so this lists the configured keys only: {e}");
    } else if let Some(config) = &report.rex_config {
        let init = rex_init_lua()?;
        if *config != init {
            println!(
                "Rex is running {}, not {}; the Rex column is from the running config.",
                config.display(),
                init.display()
            );
        }
    }
    print!("{}", render_rows(&report.actions));
    Ok(ExitCode::SUCCESS)
}

fn render_rows(rows: &[KeyRow]) -> String {
    let mut out = String::new();
    for row in rows {
        let key = match (&row.key, row.enabled) {
            (_, false) => "feature off".to_owned(),
            (Some(key), true) => key.clone(),
            (None, true) => "no key".to_owned(),
        };
        let rex = match &row.rex {
            InRex::Unknown => "Rex: ?".to_owned(),
            InRex::Bound => "Rex: bound".to_owned(),
            InRex::Unbound if row.key.is_some() => {
                "Rex: not bound (run `rex config reload`)".to_owned()
            }
            InRex::Unbound => "Rex: not bound".to_owned(),
            InRex::Taken { by, source } => format!(
                "Rex: the key runs {} ({})",
                by.as_deref().unwrap_or("another binding"),
                source.as_deref().unwrap_or("init.lua")
            ),
            InRex::BoundTo { keys, source } => format!(
                "Rex: bound to {keys} ({})",
                source.as_deref().unwrap_or("init.lua")
            ),
        };
        out.push_str(&format!("{:<26} {:<14} {rex}\n", row.action, key));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, plan};
    use crate::features::ActionSpec;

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

    fn bindings(value: serde_json::Value) -> Vec<Binding> {
        serde_json::from_value(value).unwrap()
    }

    fn states(rows: &[KeyRow]) -> Vec<(&str, &InRex)> {
        rows.iter().map(|r| (r.action.as_str(), &r.rex)).collect()
    }

    #[test]
    fn rows_say_whether_rex_runs_each_action() {
        let plan = plan(&[DEMO], &Config::default()).unwrap();
        let held = bindings(serde_json::json!([
            { "keys": ["CMD+'"], "action": "hemlock_demo_open" },
            { "keys": ["ctrl+a", "p"], "action": "hemlock_demo_paste", "source": "init.lua:9" },
        ]));
        let rows = key_rows(&[DEMO], &plan, Some(&held));
        assert_eq!(
            states(&rows),
            [
                ("hemlock_demo_open", &InRex::Bound),
                (
                    "hemlock_demo_paste",
                    &InRex::BoundTo {
                        keys: "ctrl+a>p".into(),
                        source: Some("init.lua:9".into())
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_taken_or_missing_key_is_reported_and_mode_bindings_dont_count() {
        let plan = plan(&[DEMO], &Config::default()).unwrap();
        let taken = bindings(serde_json::json!([
            { "keys": ["cmd+'"], "action": "pane.zoom", "source": "init.lua:3" },
        ]));
        assert_eq!(
            key_rows(&[DEMO], &plan, Some(&taken))[0].rex,
            InRex::Taken {
                by: Some("pane.zoom".into()),
                source: Some("init.lua:3".into())
            }
        );
        let in_mode = bindings(serde_json::json!([
            { "keys": ["cmd+'"], "action": "hemlock_demo_open", "mode": "copy" },
        ]));
        assert_eq!(
            states(&key_rows(&[DEMO], &plan, Some(&in_mode))),
            [
                ("hemlock_demo_open", &InRex::Unbound),
                ("hemlock_demo_paste", &InRex::Unbound),
            ]
        );
    }

    #[test]
    fn without_rex_the_configured_keys_are_still_listed() {
        let config = Config::parse("[features.demo]\nkeys = { open = \"cmd+o\" }\n").unwrap();
        let rows = key_rows(&[DEMO], &plan(&[DEMO], &config).unwrap(), None);
        assert_eq!(rows[0].key.as_deref(), Some("cmd+o"));
        assert!(rows.iter().all(|r| r.rex == InRex::Unknown));
        let text = render_rows(&rows);
        assert!(text.contains("cmd+o") && text.contains("no key"), "{text}");
    }

    #[test]
    fn a_disabled_feature_is_listed_as_off() {
        let config = Config::parse("[features.demo]\nenabled = false\n").unwrap();
        let rows = key_rows(&[DEMO], &plan(&[DEMO], &config).unwrap(), Some(&[]));
        assert!(rows.iter().all(|r| !r.enabled && r.key.is_none()));
        assert!(render_rows(&rows).contains("feature off"));
    }
}

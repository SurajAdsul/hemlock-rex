//! The core checks: is HemLock in init.lua, does Rex have what it planned.
//! Each is a pure function of [`Facts`].

use super::{Check, Facts, Installed, Outcome, Server, shell_quote};
use crate::config::Plan;
use crate::paths::Unusable;
use crate::rex::client::Binding;
use crate::rex::install::{BEGIN, END};
use crate::shortname::Status;
use std::path::Path;

pub const CORE: &[Check] = &[
    Check {
        name: "init-block",
        run: init_block,
    },
    Check {
        name: "bin",
        run: bin,
    },
    Check {
        name: "plugin-files",
        run: plugin_files,
    },
    Check {
        name: "rex-server",
        run: rex_server,
    },
    Check {
        name: "plan",
        run: plan,
    },
    Check {
        name: "actions",
        run: actions,
    },
    Check {
        name: "keys",
        run: keys,
    },
    Check {
        name: "short-name",
        run: short_name,
    },
    Check {
        name: "control-sockets",
        run: control_sockets,
    },
];

fn control_sockets(f: &Facts) -> Outcome {
    match &f.control_dir {
        Ok(dir) => Outcome::Pass(format!("viewers listen in {}", dir.display())),
        Err(e) => Outcome::Fail {
            found: format!("{e:#}, so ⇧⌘G and ⇧⌘D can't reach a running viewer"),
            fix: e.downcast_ref::<Unusable>().map_or_else(
                || "make sure you can create folders in /tmp".into(),
                Unusable::fix,
            ),
        },
    }
}

fn short_name(f: &Facts) -> Outcome {
    let (dir, status) = match &f.short_name {
        Ok(Some(found)) => found,
        Ok(None) => {
            return Outcome::Skip(
                "the hemlock on PATH isn't this binary, so there's no place for hl".into(),
            );
        }
        Err(e) => return Outcome::Skip(format!("couldn't find this binary: {e:#}")),
    };
    let link = dir.join("hl");
    let link = link.display();
    match status {
        Status::Linked => Outcome::Pass(format!("{link} runs HemLock")),
        Status::Missing => Outcome::Warn {
            found: format!("there's no {link}, so `hl` doesn't run HemLock"),
            fix: install_cmd(f),
        },
        Status::Dangling => Outcome::Warn {
            found: format!("{link} points at a hemlock that's gone or moved"),
            fix: install_cmd(f),
        },
        Status::TakenByOther(other) => Outcome::Warn {
            found: format!(
                "{link} is another program ({}), so HemLock leaves it alone",
                other.display()
            ),
            fix: "add `alias hl=hemlock` to your shell's rc file".into(),
        },
        Status::OtherHemlock(other) => Outcome::Warn {
            found: format!(
                "{link} runs another hemlock ({}), so HemLock leaves it alone",
                other.display()
            ),
            fix: format!("rm {link} && {}", install_cmd(f)),
        },
    }
}

fn install_cmd(f: &Facts) -> String {
    format!("{} rex install", f.hemlock)
}

fn installed(f: &Facts) -> Result<&Installed, Outcome> {
    match &f.install {
        Ok(Some(installed)) => Ok(installed),
        _ => Err(Outcome::Skip(
            "needs the managed block (see init-block)".into(),
        )),
    }
}

fn init_block(f: &Facts) -> Outcome {
    let init = f.init_lua.display();
    match &f.install {
        Ok(Some(_)) => Outcome::Pass(format!("{init} has the managed block")),
        Ok(None) => Outcome::Fail {
            found: format!("{init} has no `{BEGIN}` block, so Rex never loads HemLock"),
            fix: install_cmd(f),
        },
        Err(e) => Outcome::Fail {
            found: format!("{init}: {e:#}"),
            fix: format!(
                "delete the `{BEGIN}` … `{END}` lines from {init}, then run `{}`",
                install_cmd(f)
            ),
        },
    }
}

fn bin(f: &Facts) -> Outcome {
    let installed = match installed(f) {
        Ok(i) => i,
        Err(skip) => return skip,
    };
    let bin = installed.block.bin.display();
    if !installed.bin_executable {
        Outcome::Fail {
            found: format!("the block runs {bin}, which isn't an executable file"),
            fix: install_cmd(f),
        }
    } else if !installed.bin_is_self {
        Outcome::Warn {
            found: format!(
                "the block runs {bin}, not this binary ({})",
                f.self_bin.display()
            ),
            fix: install_cmd(f),
        }
    } else {
        Outcome::Pass(format!("the block runs {bin}, this binary"))
    }
}

fn plugin_files(f: &Facts) -> Outcome {
    let installed = match installed(f) {
        Ok(i) => i,
        Err(skip) => return skip,
    };
    let stale: Vec<String> = installed
        .plugin
        .iter()
        .filter_map(|file| match &file.installed {
            None => Some(format!("{} is missing", file.name)),
            Some(bytes) if bytes != file.embedded.as_bytes() => {
                Some(format!("{} differs from this binary's copy", file.name))
            }
            Some(_) => None,
        })
        .collect();
    let dir = installed.block.dir.display();
    if stale.is_empty() {
        Outcome::Pass(format!(
            "{dir} matches this binary ({} files)",
            installed.plugin.len()
        ))
    } else {
        Outcome::Fail {
            found: format!(
                "in {dir}, {} (was hemlock upgraded without reinstalling?)",
                stale.join(", ")
            ),
            fix: install_cmd(f),
        }
    }
}

fn rex_server(f: &Facts) -> Outcome {
    let rex = match &f.rex {
        Ok(rex) => rex,
        Err(e) => {
            return Outcome::Fail {
                found: format!("{e:#}"),
                fix: "install Rex from https://www.superlogical.com/rex".into(),
            };
        }
    };
    match &rex.server {
        Err(e) => Outcome::Fail {
            found: format!("the Rex server didn't answer: {e:#}"),
            fix: "rex server start".into(),
        },
        Ok(server) if server.keymap.config.path != f.init_lua => Outcome::Warn {
            found: format!(
                "the server is running {}, not {}, so it can't show what this config registers",
                server.keymap.config.path.display(),
                f.init_lua.display()
            ),
            fix: format!(
                "REX_CONFIG={} {} rex doctor",
                shell_quote(&server.keymap.config.path.to_string_lossy()),
                f.hemlock
            ),
        },
        Ok(_) => Outcome::Pass(format!(
            "the server answered and is running {}",
            f.init_lua.display()
        )),
    }
}

fn plan(f: &Facts) -> Outcome {
    plan_outcome(&f.plan, &f.dirs.config_file)
}

/// What the plan check says about `config.toml`; `hemlock config check`
/// says the same.
pub fn plan_outcome(plan: &anyhow::Result<Plan>, config_file: &Path) -> Outcome {
    match plan {
        Ok(plan) if plan.features.is_empty() => {
            Outcome::Pass("config.toml turns every feature off".into())
        }
        Ok(plan) => Outcome::Pass(
            plan.features
                .iter()
                .map(|feature| {
                    let keys: Vec<String> = feature
                        .actions
                        .iter()
                        .map(|a| format!("{} {}", a.name, a.key.as_deref().unwrap_or("(no key)")))
                        .collect();
                    format!("{}: {}", feature.id, keys.join(", "))
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
        Err(e) => Outcome::Fail {
            found: format!("{e:#}"),
            fix: format!(
                "${{EDITOR:-vi}} {}",
                shell_quote(&config_file.to_string_lossy())
            ),
        },
    }
}

/// The server and plan, when Rex should already have loaded HemLock from
/// the config doctor is looking at.
fn live(f: &Facts) -> Result<(&Server, &Plan), Outcome> {
    installed(f)?;
    let plan = f
        .plan
        .as_ref()
        .map_err(|_| Outcome::Skip("needs a plan (see plan)".into()))?;
    let server = match &f.rex {
        Ok(rex) => rex.server.as_ref().ok(),
        Err(_) => None,
    }
    .ok_or_else(|| Outcome::Skip("needs the Rex server (see rex-server)".into()))?;
    if server.keymap.config.path != f.init_lua {
        return Err(Outcome::Skip(
            "the server is running another config (see rex-server)".into(),
        ));
    }
    Ok((server, plan))
}

fn actions(f: &Facts) -> Outcome {
    let (server, plan) = match live(f) {
        Ok(found) => found,
        Err(skip) => return skip,
    };
    let planned: Vec<&str> = plan
        .features
        .iter()
        .flat_map(|feature| &feature.actions)
        .map(|a| a.action.as_str())
        .collect();
    let missing: Vec<&str> = planned
        .iter()
        .copied()
        .filter(|name| !server.actions.iter().any(|a| a == name))
        .collect();
    if missing.is_empty() {
        Outcome::Pass(format!("Rex registered {}", planned.join(", ")))
    } else {
        Outcome::Fail {
            found: format!("Rex hasn't registered {}", missing.join(", ")),
            fix: "rex config reload".into(),
        }
    }
}

/// What holds a planned key in the server's keymap.
pub enum KeyState<'a> {
    Ours,
    Unbound,
    Taken(&'a Binding),
}

/// The first binding for `key` outside any mode is the one in force.
pub fn key_state<'a>(key: &str, action: &str, bindings: &'a [Binding]) -> KeyState<'a> {
    let wanted = steps(key.split('>'));
    let holder = bindings
        .iter()
        .filter(|b| b.mode.is_none())
        .find(|b| steps(b.keys.iter().map(String::as_str)) == wanted);
    match holder {
        None => KeyState::Unbound,
        Some(b) if b.action.as_deref() == Some(action) => KeyState::Ours,
        Some(b) => KeyState::Taken(b),
    }
}

/// Key steps compared case-insensitively, with modifiers in any order.
fn steps<'a>(keys: impl Iterator<Item = &'a str>) -> Vec<String> {
    keys.map(|step| {
        let step = step.trim().to_lowercase();
        let (mods, key) = match step.strip_suffix("++") {
            Some(mods) => (mods, "+"),
            None => step.rsplit_once('+').unwrap_or(("", &step)),
        };
        let mut parts: Vec<&str> = mods.split('+').filter(|m| !m.is_empty()).collect();
        parts.sort_unstable();
        parts.push(key);
        parts.join("+")
    })
    .collect()
}

fn keys(f: &Facts) -> Outcome {
    let (server, plan) = match live(f) {
        Ok(found) => found,
        Err(skip) => return skip,
    };
    let mut bound = Vec::new();
    let mut problems = Vec::new();
    let mut fixes = Vec::new();
    for feature in &plan.features {
        for action in &feature.actions {
            let Some(key) = &action.key else { continue };
            match key_state(key, &action.action, &server.keymap.bindings) {
                KeyState::Ours => bound.push(format!("{key} runs {}", action.action)),
                KeyState::Unbound => {
                    problems.push(format!("{key} isn't bound to {}", action.action));
                    fixes.push("rex config reload".to_owned());
                }
                KeyState::Taken(holder) => {
                    let what = holder.action.as_deref().unwrap_or("another binding");
                    let at = holder.source.as_deref().unwrap_or("init.lua");
                    problems.push(format!("{key} runs {what} ({at}), not {}", action.action));
                    fixes.push(format!(
                        "unbind {key} at {at}, or set another key under [features.{}] keys in {}; then run `rex config reload`",
                        feature.id,
                        f.dirs.config_file.display()
                    ));
                }
            }
        }
    }
    fixes.dedup();
    match (problems.is_empty(), bound.is_empty()) {
        (false, _) => Outcome::Fail {
            found: problems.join("; "),
            fix: fixes.join("; "),
        },
        (true, true) => Outcome::Pass("the plan binds no keys".into()),
        (true, false) => Outcome::Pass(bound.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Facts, Installed, PluginFile, Report, RexState, Server, Status, examine, render,
    };
    use crate::config::{Config, plan};
    use crate::features::FEATURES;
    use crate::paths::Dirs;
    use crate::rex::install::{ManagedBlock, plugin_files};
    use crate::shortname;
    use anyhow::anyhow;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    const INIT: &str = "/c/rex/init.lua";

    fn keymap(bindings: serde_json::Value) -> crate::rex::client::Keymap {
        serde_json::from_value(json!({
            "config": { "path": INIT, "exists": true, "generation": 3 },
            "bindings": bindings,
            "diagnostics": [],
        }))
        .unwrap()
    }

    /// A working install, as Rex 1.0.1 reports it.
    fn healthy(home: &Path) -> Facts {
        let plugin = plugin_files()
            .into_iter()
            .map(|(name, embedded)| PluginFile {
                installed: Some(embedded.as_bytes().to_vec()),
                name,
                embedded,
            })
            .collect();
        Facts {
            init_lua: INIT.into(),
            self_bin: "/bin/hemlock".into(),
            install: Ok(Some(Installed {
                block: ManagedBlock {
                    bin: "/bin/hemlock".into(),
                    dir: "/c/rex/plugins/hemlock".into(),
                },
                bin_executable: true,
                bin_is_self: true,
                plugin,
            })),
            rex: Ok(RexState {
                version: Some("1.0.1".into()),
                server: Ok(Server {
                    actions: [
                        "pane.zoom",
                        "hemlock_pulls_open",
                        "hemlock_diff_open",
                        "hemlock_diff_staged",
                        "hemlock_diff_branch",
                        "hemlock_prompts_open",
                        "hemlock_prompts_paste",
                        "hemlock_agents_choose",
                        "hemlock_agents_ask",
                    ]
                    .map(String::from)
                    .to_vec(),
                    keymap: keymap(json!([
                        { "keys": ["shift+cmd+g"], "action": "hemlock_pulls_open",
                          "source": "plugins/hemlock/pulls.lua:55" },
                        { "keys": ["shift+cmd+d"], "action": "hemlock_diff_open",
                          "source": "plugins/hemlock/diff.lua:72" },
                        { "keys": ["cmd+'"], "action": "hemlock_prompts_open",
                          "source": "plugins/hemlock/prompts.lua:90" },
                        { "keys": ["shift+cmd+a"], "action": "hemlock_agents_ask",
                          "source": "plugins/hemlock/agent.lua:95" },
                        { "keys": ["ctrl+a", "c"], "action": "client.tab.new", "source": "init.lua:25" },
                    ])),
                }),
            }),
            plan: plan(FEATURES, &Config::default()),
            dirs: Dirs::under(home),
            hemlock: "hemlock".into(),
            short_name: Ok(Some(("/bin".into(), shortname::Status::Linked))),
            control_dir: Ok("/private/tmp/hemlock-501".into()),
            gh: Some(Ok(())),
        }
    }

    fn status(report: &Report, name: &str) -> Status {
        report
            .checks
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no check {name}"))
            .status
    }

    fn check<'a>(report: &'a Report, name: &str) -> &'a super::super::CheckResult {
        report.checks.iter().find(|c| c.name == name).unwrap()
    }

    fn installed(f: &mut Facts) -> &mut Installed {
        f.install.as_mut().unwrap().as_mut().unwrap()
    }

    fn server(f: &mut Facts) -> &mut Server {
        f.rex.as_mut().unwrap().server.as_mut().unwrap()
    }

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn a_working_install_passes_every_check() {
        let home = home();
        let report = examine(&healthy(home.path()));
        let failing: Vec<_> = report
            .checks
            .iter()
            .filter(|c| c.status != Status::Pass)
            .map(|c| (c.name, &c.found))
            .collect();
        assert!(failing.is_empty(), "{failing:?}");
        assert!(report.ok);
        assert_eq!(report.rex.as_deref(), Some("1.0.1"));
        let names: Vec<_> = report.checks.iter().map(|c| c.name).collect();
        assert_eq!(
            names,
            [
                "init-block",
                "bin",
                "plugin-files",
                "rex-server",
                "plan",
                "actions",
                "keys",
                "short-name",
                "control-sockets",
                "gh",
                "pulls-hide",
                "prompts-library"
            ]
        );
    }

    #[test]
    fn a_missing_block_fails_once_and_skips_what_depends_on_it() {
        let home = home();
        let mut f = healthy(home.path());
        f.install = Ok(None);
        let report = examine(&f);
        assert_eq!(status(&report, "init-block"), Status::Fail);
        assert_eq!(
            check(&report, "init-block").fix.as_deref(),
            Some("hemlock rex install")
        );
        for name in ["bin", "plugin-files", "actions", "keys"] {
            assert_eq!(status(&report, name), Status::Skip, "{name}");
        }
        assert!(!report.ok);
    }

    #[test]
    fn a_broken_block_fails() {
        let home = home();
        let mut f = healthy(home.path());
        f.install = Err(anyhow!("its block is broken"));
        assert_eq!(status(&examine(&f), "init-block"), Status::Fail);
    }

    #[test]
    fn a_missing_bin_fails_and_another_copy_warns() {
        let home = home();
        let mut f = healthy(home.path());
        installed(&mut f).bin_executable = false;
        installed(&mut f).bin_is_self = false;
        assert_eq!(status(&examine(&f), "bin"), Status::Fail);

        installed(&mut f).bin_executable = true;
        let report = examine(&f);
        assert_eq!(status(&report, "bin"), Status::Warn);
        assert!(report.ok, "a warning doesn't fail doctor");
    }

    #[test]
    fn a_stale_or_missing_plugin_file_fails_naming_it() {
        let home = home();
        let mut f = healthy(home.path());
        let prompts = installed(&mut f)
            .plugin
            .iter_mut()
            .find(|p| p.name == "prompts.lua")
            .unwrap();
        prompts.installed = Some(b"-- an older prompts.lua".to_vec());
        let report = examine(&f);
        let result = check(&report, "plugin-files");
        assert_eq!(result.status, Status::Fail);
        assert!(
            result.found.contains("prompts.lua differs"),
            "{}",
            result.found
        );
        assert_eq!(result.fix.as_deref(), Some("hemlock rex install"));

        installed(&mut f).plugin[0].installed = None;
        let found = &check(&examine(&f), "plugin-files").found.clone();
        assert!(found.contains("init.lua is missing"), "{found}");
    }

    #[test]
    fn a_silent_server_fails_and_skips_the_live_checks() {
        let home = home();
        let mut f = healthy(home.path());
        f.rex.as_mut().unwrap().server = Err(anyhow!("connection refused"));
        let report = examine(&f);
        assert_eq!(status(&report, "rex-server"), Status::Fail);
        assert_eq!(
            check(&report, "rex-server").fix.as_deref(),
            Some("rex server start")
        );
        assert_eq!(status(&report, "actions"), Status::Skip);
        assert_eq!(status(&report, "keys"), Status::Skip);

        f.rex = Err(anyhow!("couldn't find the rex CLI"));
        let report = examine(&f);
        assert_eq!(status(&report, "rex-server"), Status::Fail);
        assert_eq!(report.rex, None);
    }

    #[test]
    fn a_server_running_another_config_warns_instead_of_guessing() {
        let home = home();
        let mut f = healthy(home.path());
        server(&mut f).keymap.config.path = PathBuf::from("/other/init.lua");
        let report = examine(&f);
        assert_eq!(status(&report, "rex-server"), Status::Warn);
        assert_eq!(
            check(&report, "rex-server").fix.as_deref(),
            Some("REX_CONFIG=/other/init.lua hemlock rex doctor")
        );
        assert_eq!(status(&report, "actions"), Status::Skip);
        assert_eq!(status(&report, "keys"), Status::Skip);
    }

    #[test]
    fn a_bad_config_fails_the_plan_and_runs_every_feature_check() {
        let home = home();
        let mut f = healthy(home.path());
        f.plan = Err(anyhow!("config.toml sets a key for prompts.nope"));
        let report = examine(&f);
        assert_eq!(status(&report, "plan"), Status::Fail);
        let fix = check(&report, "plan").fix.clone().unwrap();
        assert!(fix.ends_with("config.toml"), "{fix}");
        assert_eq!(status(&report, "actions"), Status::Skip);
        assert_eq!(status(&report, "prompts-library"), Status::Pass);
    }

    #[test]
    fn a_disabled_feature_has_no_checks() {
        let home = home();
        let mut f = healthy(home.path());
        f.plan = plan(
            FEATURES,
            &Config::parse("[features.prompts]\nenabled = false\n").unwrap(),
        );
        let report = examine(&f);
        assert!(report.checks.iter().all(|c| c.name != "prompts-library"));
        assert_eq!(status(&report, "actions"), Status::Pass);
    }

    #[test]
    fn an_unregistered_action_fails_naming_it() {
        let home = home();
        let mut f = healthy(home.path());
        server(&mut f)
            .actions
            .retain(|a| a != "hemlock_prompts_paste");
        let report = examine(&f);
        let result = check(&report, "actions");
        assert_eq!(result.status, Status::Fail);
        assert_eq!(result.found, "Rex hasn't registered hemlock_prompts_paste");
        assert_eq!(result.fix.as_deref(), Some("rex config reload"));
    }

    #[test]
    fn a_key_held_by_another_action_names_the_holder() {
        let home = home();
        let mut f = healthy(home.path());
        server(&mut f).keymap = keymap(json!([
            { "keys": ["cmd+'"], "action": "other_open", "source": "init.lua:70" },
            { "keys": ["cmd+'"], "action": "hemlock_prompts_open", "source": "plugins/hemlock/prompts.lua:90" },
        ]));
        let report = examine(&f);
        let result = check(&report, "keys");
        assert_eq!(result.status, Status::Fail);
        assert!(
            result.found.contains("other_open (init.lua:70)"),
            "{}",
            result.found
        );
    }

    #[test]
    fn an_unbound_key_fails_and_mode_bindings_dont_count() {
        let home = home();
        let mut f = healthy(home.path());
        server(&mut f).keymap = keymap(json!([
            { "keys": ["cmd+'"], "action": "hemlock_prompts_open", "mode": "resize" },
        ]));
        let report = examine(&f);
        assert_eq!(status(&report, "keys"), Status::Fail);
        assert_eq!(
            check(&report, "keys").fix.as_deref(),
            Some("rex config reload")
        );
    }

    #[test]
    fn keys_match_whatever_the_case_or_modifier_order() {
        let home = home();
        let mut f = healthy(home.path());
        f.plan = plan(
            FEATURES,
            &Config::parse(
                "[features.prompts]\nkeys = { open = \"Shift+Cmd+P\", paste = \"ctrl+a>v\" }\n",
            )
            .unwrap(),
        );
        server(&mut f).keymap = keymap(json!([
            { "keys": ["CMD+Shift+G"], "action": "hemlock_pulls_open" },
            { "keys": ["Cmd+SHIFT+d"], "action": "hemlock_diff_open" },
            { "keys": ["cmd+shift+p"], "action": "hemlock_prompts_open" },
            { "keys": ["ctrl+a", "v"], "action": "hemlock_prompts_paste" },
            { "keys": ["Shift+CMD+a"], "action": "hemlock_agents_ask" },
        ]));
        let report = examine(&f);
        assert_eq!(
            status(&report, "keys"),
            Status::Pass,
            "{}",
            check(&report, "keys").found
        );
    }

    #[test]
    fn a_broken_prompt_file_warns_with_its_parse_error() {
        let home = home();
        let f = healthy(home.path());
        std::fs::create_dir_all(&f.dirs.prompts).unwrap();
        std::fs::write(f.dirs.prompts.join("good.md"), "hello\n").unwrap();
        std::fs::write(f.dirs.prompts.join("bad.md"), "---\npinned: 12\n---\nx").unwrap();
        let report = examine(&f);
        let result = check(&report, "prompts-library");
        assert_eq!(result.status, Status::Warn);
        assert!(result.found.contains("bad.md"), "{}", result.found);
        assert!(
            result.found.contains("pinned must be 1 to 9"),
            "{}",
            result.found
        );
        assert!(!result.found.contains("good.md"), "{}", result.found);
        assert!(report.ok);
    }

    #[test]
    fn doctor_never_seeds_a_missing_library() {
        let home = home();
        let f = healthy(home.path());
        assert_eq!(status(&examine(&f), "prompts-library"), Status::Pass);
        assert!(!f.dirs.prompts.exists());
    }

    #[test]
    fn another_programs_hl_warns_and_suggests_an_alias() {
        let home = home();
        let mut f = healthy(home.path());
        f.short_name = Ok(Some((
            "/opt/homebrew/bin".into(),
            shortname::Status::TakenByOther("/opt/homebrew/Cellar/hl/0.31/bin/hl".into()),
        )));
        let report = examine(&f);
        let short = check(&report, "short-name");
        assert_eq!(short.status, Status::Warn);
        assert!(short.found.contains("/opt/homebrew/Cellar/hl/0.31/bin/hl"));
        assert!(short.fix.as_deref().unwrap().contains("alias hl=hemlock"));
        assert!(report.ok);
    }

    #[test]
    fn a_missing_or_dangling_hl_warns_with_reinstall() {
        let home = home();
        for status in [shortname::Status::Missing, shortname::Status::Dangling] {
            let mut f = healthy(home.path());
            f.short_name = Ok(Some(("/bin".into(), status)));
            let report = examine(&f);
            let short = check(&report, "short-name");
            assert_eq!(short.status, Status::Warn);
            assert_eq!(short.fix.as_deref(), Some("hemlock rex install"));
        }
    }

    #[test]
    fn an_unusable_socket_dir_fails() {
        let home = home();
        let mut f = healthy(home.path());
        assert_eq!(status(&examine(&f), "control-sockets"), Status::Pass);
        f.control_dir = Err(crate::paths::Unusable::OtherOwner {
            dir: "/private/tmp/hemlock-501".into(),
            owner: 502,
            uid: 501,
        }
        .into());
        let report = examine(&f);
        let sockets = check(&report, "control-sockets");
        assert_eq!(sockets.status, Status::Fail);
        assert!(sockets.found.contains("belongs to uid 502"));
        assert_eq!(
            sockets.fix.as_deref(),
            Some("`sudo rm -rf /private/tmp/hemlock-501`, or restart, which empties /tmp"),
            "the sticky bit on /tmp keeps another user's folder from you"
        );
        assert!(!report.ok);
    }

    #[test]
    fn hl_leading_to_another_hemlock_warns() {
        let home = home();
        let mut f = healthy(home.path());
        f.short_name = Ok(Some((
            "/bin".into(),
            shortname::Status::OtherHemlock("/w/hemlock/target/debug/hemlock".into()),
        )));
        let report = examine(&f);
        let short = check(&report, "short-name");
        assert_eq!(short.status, Status::Warn);
        assert!(short.found.contains("/w/hemlock/target/debug/hemlock"));
        assert!(report.ok);
    }

    #[test]
    fn a_dev_build_skips_the_short_name() {
        let home = home();
        let mut f = healthy(home.path());
        f.short_name = Ok(None);
        assert_eq!(status(&examine(&f), "short-name"), Status::Skip);
    }

    #[test]
    fn the_text_report_puts_a_fix_under_each_problem() {
        let home = home();
        let mut f = healthy(home.path());
        f.install = Ok(None);
        let text = render(&examine(&f));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            format!("hemlock {}, rex 1.0.1", env!("CARGO_PKG_VERSION"))
        );
        let fail = lines
            .iter()
            .position(|l| l.starts_with("FAIL  init-block"))
            .unwrap();
        assert!(
            lines[fail + 1].trim() == "fix: hemlock rex install",
            "{text}"
        );
    }
}

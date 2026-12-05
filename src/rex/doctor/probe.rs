//! Gathers [`Facts`]: the one place doctor reads files and runs `rex`.

use super::{Facts, Installed, PluginFile, RexState, Server, shell_quote};
use crate::config::load_plan;
use crate::forge::github::GitHub;
use crate::paths::{Dirs, find_on_path, invoked_binary, is_executable, rex_init_lua, same_file};
use crate::rex::client::Rex;
use crate::rex::install::{ManagedBlock, plugin_files, read_block, read_or_empty};
use crate::shortname;
use anyhow::Result;
use std::fs;
use std::path::Path;

impl Facts {
    pub fn gather() -> Result<Facts> {
        let init_lua = rex_init_lua()?;
        let self_bin = invoked_binary()?;
        let dirs = Dirs::from_env()?;
        let install = read_or_empty(&init_lua)
            .and_then(|text| read_block(&text))
            .map(|block| block.map(|block| inspect(block, &self_bin)));
        let rex = Rex::locate().map(|rex| RexState {
            version: rex.version().ok(),
            server: rex.actions().and_then(|actions| {
                Ok(Server {
                    actions,
                    keymap: rex.keymap()?,
                })
            }),
        });
        let plan = load_plan(&dirs.config_file);
        let hemlock = match find_on_path("hemlock".as_ref()) {
            Some(found) if same_file(&found, &self_bin) => "hemlock".to_owned(),
            _ => shell_quote(&self_bin.to_string_lossy()),
        };
        let short_name = shortname::bin_dir().map(|dir| {
            dir.map(|dir| {
                let status = shortname::check(&dir);
                (dir, status)
            })
        });
        let pulls_on = plan.as_ref().map_or(true, |p| {
            p.features.iter().any(|f| f.id == crate::pulls::FEATURE.id)
        });
        let gh = pulls_on.then(|| GitHub::new().auth_status());
        Ok(Facts {
            gh,
            short_name,
            init_lua,
            self_bin,
            install,
            rex,
            plan,
            dirs,
            hemlock,
        })
    }
}

fn inspect(block: ManagedBlock, self_bin: &Path) -> Installed {
    let plugin = plugin_files()
        .into_iter()
        .map(|(name, embedded)| PluginFile {
            installed: fs::read(block.dir.join(&name)).ok(),
            name,
            embedded,
        })
        .collect();
    Installed {
        bin_executable: is_executable(&block.bin),
        bin_is_self: same_file(&block.bin, self_bin),
        plugin,
        block,
    }
}

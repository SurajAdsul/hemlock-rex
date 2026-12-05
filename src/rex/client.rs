//! Typed calls to the Rex server, made by running `rex api call`.
//!
//! Rex's socket protocol is undocumented; the CLI is the stable surface.
//! One call takes about 10 ms, so a paste's four calls stay well under a
//! frame or two.

use super::ids::{BlockId, SessionId};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub mod panes;

const MAC_REX: &str = "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex";

pub struct Rex {
    bin: PathBuf,
}

/// What `rex keymap --json` reports: the config the server loaded, and
/// each key's bindings with the one in force first.
#[derive(Debug, Deserialize)]
pub struct Keymap {
    pub config: LoadedConfig,
    pub bindings: Vec<Binding>,
}

#[derive(Debug, Deserialize)]
pub struct LoadedConfig {
    pub path: PathBuf,
}

#[derive(Debug, Deserialize)]
pub struct Binding {
    /// One entry per step: `ctrl+a>c` is `["ctrl+a", "c"]`.
    pub keys: Vec<String>,
    #[serde(default)]
    pub action: Option<String>,
    /// Set when the binding applies only inside a mode.
    #[serde(default)]
    pub mode: Option<String>,
    /// Where it was bound, such as `init.lua:12`.
    #[serde(default)]
    pub source: Option<String>,
}

/// A Rex call run on a scoped thread, with a panic read as an error.
pub fn join<T>(handle: std::thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("a Rex call panicked")))
}

impl Rex {
    /// `rex` on `PATH`, else in `REX_BIN_DIR` (set inside Rex panes), else
    /// where Rex for Mac keeps it. Lua's `rex.exec` runs with launchd's
    /// short `PATH`, which is why the last fallback exists.
    pub fn locate() -> Result<Rex> {
        let candidates = [
            crate::paths::find_on_path("rex".as_ref()),
            std::env::var_os("REX_BIN_DIR").map(|dir| PathBuf::from(dir).join("rex")),
            std::env::home_dir().map(|home| home.join(MAC_REX)),
        ];
        candidates
            .into_iter()
            .flatten()
            .find(|p| crate::paths::is_executable(p))
            .map(|bin| Rex { bin })
            .context("couldn't find the rex CLI on PATH, in REX_BIN_DIR, or in Rex's app folder")
    }

    /// Calls one server method. Arguments go through stdin, so prompt text
    /// never shows up in a process listing.
    pub fn call<T: DeserializeOwned>(&self, method: &str, args: &Value) -> Result<T> {
        let mut child = Command::new(&self.bin)
            .args(["api", "call", method, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("running {}", self.bin.display()))?;
        child
            .stdin
            .take()
            .context("rex's stdin is piped")?
            .write_all(args.to_string().as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            bail!("rex api call {method} failed: {}", err.trim());
        }
        serde_json::from_slice(&out.stdout)
            .with_context(|| format!("reading the reply to {method}"))
    }

    pub(super) fn block_method<T: DeserializeOwned>(
        &self,
        session: &SessionId,
        block: &BlockId,
        method: &str,
        args: Value,
    ) -> Result<T> {
        self.call(
            "block.method",
            &json!({
                "session_id": session.as_str(),
                "block_id": block.as_str(),
                "method": method,
                "args": args,
            }),
        )
    }

    /// The directory the shell last reported: a `file://` URL or a path.
    pub fn pwd(&self, session: &SessionId, block: &BlockId) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Reply {
            pwd: Option<String>,
        }
        let reply: Reply = self.block_method(session, block, "pwd", json!({}))?;
        Ok(reply.pwd)
    }

    /// Whether the pane's program reads keys one at a time (the terminal
    /// isn't in canonical mode), as a shell's line editor does.
    pub fn reads_keys(&self, session: &SessionId, block: &BlockId) -> Result<bool> {
        #[derive(Deserialize)]
        struct Reply {
            canonical: bool,
        }
        let reply: Reply = self.block_method(session, block, "input_mode", json!({}))?;
        Ok(!reply.canonical)
    }

    pub fn bracketed_paste(&self, session: &SessionId, block: &BlockId) -> Result<bool> {
        #[derive(Deserialize)]
        struct Mode {
            name: String,
            set: bool,
        }
        #[derive(Deserialize)]
        struct Reply {
            modes: Option<Vec<Mode>>,
        }
        let reply: Reply = self.block_method(session, block, "modes", json!({}))?;
        Ok(reply
            .modes
            .unwrap_or_default()
            .iter()
            .any(|m| m.name == "bracketed_paste" && m.set))
    }

    /// Types `data` into the terminal as if the user had typed it.
    pub fn write(&self, session: &SessionId, block: &BlockId, data: &str) -> Result<()> {
        let _: Value = self.block_method(session, block, "write", json!({ "data": data }))?;
        Ok(())
    }

    pub fn focus_block(&self, session: &SessionId, block: &BlockId) -> Result<()> {
        let _: Value = self.call(
            "session.focus_block",
            &json!({ "session_id": session.as_str(), "block_id": block.as_str() }),
        )?;
        Ok(())
    }

    pub fn new_layer(&self, session: &SessionId, spec: Value) -> Result<()> {
        let mut args = spec;
        args["session_id"] = json!(session.as_str());
        let _: Value = self.call("session.new_layer", &args)?;
        Ok(())
    }

    /// The version `rex version` prints, such as `1.0.1`.
    pub fn version(&self) -> Result<String> {
        let out = self.output(&["version"])?;
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.lines().next().unwrap_or_default().trim();
        Ok(first.strip_prefix("rex ").unwrap_or(first).to_owned())
    }

    /// The names of the actions the server offers. Doesn't start a server.
    pub fn actions(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Action {
            name: String,
        }
        #[derive(Deserialize)]
        struct Reply {
            actions: Vec<Action>,
        }
        let reply: Reply = self.json(&["actions", "--json", "--autostart=false"])?;
        Ok(reply.actions.into_iter().map(|a| a.name).collect())
    }

    /// The server's keymap. Doesn't start a server.
    pub fn keymap(&self) -> Result<Keymap> {
        self.json(&["keymap", "--json", "--autostart=false"])
    }

    fn output(&self, args: &[&str]) -> Result<std::process::Output> {
        Command::new(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {} {}", self.bin.display(), args.join(" ")))
    }

    /// Runs a command that prints JSON. `rex keymap` exits 1 when the
    /// keymap has an error but still prints it, so stdout is read first.
    fn json<T: DeserializeOwned>(&self, args: &[&str]) -> Result<T> {
        let out = self.output(args)?;
        match serde_json::from_slice(&out.stdout) {
            Ok(value) => Ok(value),
            Err(_) if !out.status.success() => {
                let err = String::from_utf8_lossy(&out.stderr);
                bail!("rex {} failed: {}", args[0], err.trim())
            }
            Err(e) => Err(e).with_context(|| format!("reading the output of rex {}", args[0])),
        }
    }

    pub fn config_reload(&self) -> Result<()> {
        let status = Command::new(&self.bin)
            .args(["config", "reload"])
            .status()
            .with_context(|| format!("running {} config reload", self.bin.display()))?;
        if !status.success() {
            bail!("rex config reload exited with {status}");
        }
        Ok(())
    }
}

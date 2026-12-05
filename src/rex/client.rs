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
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAC_REX: &str =
    "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex";

pub struct Rex {
    bin: PathBuf,
}

/// What a terminal's foreground process reports about itself.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Foreground {
    pub name: Option<String>,
    pub argv0: Option<String>,
    pub script: Option<String>,
    pub cwd: Option<String>,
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

    pub fn bin(&self) -> &Path {
        &self.bin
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

    fn block_method<T: DeserializeOwned>(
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

    pub fn foreground(&self, session: &SessionId, block: &BlockId) -> Result<Option<Foreground>> {
        #[derive(Deserialize)]
        struct Reply {
            foreground: Option<Foreground>,
        }
        let reply: Reply = self.block_method(session, block, "process", json!({}))?;
        Ok(reply.foreground)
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

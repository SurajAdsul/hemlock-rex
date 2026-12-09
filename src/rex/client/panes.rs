//! Finding panes and what runs in them: sessions, blocks, processes and
//! the status programs report. Each reply is parsed here into types.

use super::Rex;
use crate::rex::ids::{BlockId, SessionId, WindowId};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::path::PathBuf;

/// One process in a pane, as the terminal's `process` method reports it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Process {
    pub pid: Option<u32>,
    /// The executable's file name, such as `zsh`.
    pub name: String,
    /// As the process shows it now, such as `-zsh` for a login shell.
    pub argv0: Option<String>,
    /// For an interpreter, the script it runs, as the user named it.
    pub script: Option<String>,
    pub cwd: Option<PathBuf>,
    /// Symlinks resolved.
    pub path: Option<PathBuf>,
    /// The path it was started through, before symlinks were resolved.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "parsed from Rex's reply; nothing reads it yet")
    )]
    pub invoked_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Processes {
    /// The shell at its prompt, or the command it runs.
    pub foreground: Option<Process>,
    /// The process the terminal started; `login` for a macOS login shell.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "parsed from Rex's reply; nothing reads it yet")
    )]
    pub child: Option<Process>,
    /// From the foreground's parent out to `child`, nearest first. Empty
    /// when the foreground is the child.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub ancestors: Vec<Process>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionInfo {
    #[serde(rename = "session_id")]
    pub id: SessionId,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockInfo {
    pub id: BlockId,
    pub label: String,
    /// The window (tab) it's in; `None` for a detached block.
    pub window: Option<WindowId>,
    /// Such as `com.superlogical.terminal`.
    pub creator: Option<String>,
    /// The client that claimed it: for a pane on screen, the Rex app
    /// showing it.
    pub owner: Option<String>,
}

#[derive(Deserialize)]
struct RawBlock {
    block_id: Option<BlockId>,
    #[serde(default)]
    label: String,
    window_id: Option<WindowId>,
    creator_name: Option<String>,
    owner: Option<String>,
}

/// What `client.perform` answers while the app refuses outside asks.
pub const REMOTE_CONTROL_OFF: &str = "Rex didn't switch tabs: turn on Remote Control in Rex's Settings, under General, so HemLock can";

/// What a program in a pane last said it was doing (OSC 7501).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatus {
    /// As the program named itself, such as `claude-code`.
    pub app: Option<String>,
    pub state: ProgramState,
    pub updated_at: jiff::Timestamp,
    pub msg: Option<String>,
    /// The terminal's foreground process when the report arrived: the
    /// leader of the reporter's job, which is a wrapper shell when a script
    /// started the agent. Rex keeps a status after its program exits.
    pub owner: Option<Owner>,
}

/// A process as a status record names it. Compare the name as well as the
/// pid: the system reuses pids, and `exec` keeps one under a new name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub pid: u32,
    pub name: String,
}

/// The states Rex keeps for a program (OSC 7501).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    /// Waiting on you, whatever for, or a state HemLock can't read:
    /// never paste into it.
    Blocked(Wait),
    Error,
}

/// What a blocked program waits for, from the record's `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    Permission,
    Question,
    Auth,
    Unknown,
}

impl ProgramState {
    fn parse(state: &str, kind: Option<&str>) -> ProgramState {
        match state {
            "idle" => ProgramState::Idle,
            "working" => ProgramState::Working,
            "done" => ProgramState::Done,
            "error" => ProgramState::Error,
            "blocked" => ProgramState::Blocked(match kind {
                Some("permission") => Wait::Permission,
                Some("question") => Wait::Question,
                Some("auth") => Wait::Auth,
                _ => Wait::Unknown,
            }),
            // A state from a newer Rex or program may mean it waits on
            // you, so it's never pasted into.
            _ => ProgramState::Blocked(Wait::Unknown),
        }
    }
}

#[derive(Deserialize)]
struct StatusRecord {
    /// Absent on the root record, the one for the pane as a whole.
    id: Option<String>,
    state: String,
    kind: Option<String>,
    app: Option<String>,
    effective_app: Option<String>,
    msg: Option<String>,
    updated_at: String,
    owner: Option<RawOwner>,
}

#[derive(Deserialize)]
struct RawOwner {
    pid: Option<u32>,
    name: Option<String>,
}

impl TryFrom<StatusRecord> for ProgramStatus {
    type Error = anyhow::Error;

    fn try_from(r: StatusRecord) -> Result<ProgramStatus> {
        Ok(ProgramStatus {
            state: ProgramState::parse(&r.state, r.kind.as_deref()),
            app: r.app.or(r.effective_app),
            updated_at: r
                .updated_at
                .parse()
                .with_context(|| format!("reading the status time {:?}", r.updated_at))?,
            msg: r.msg,
            owner: r.owner.and_then(|o| {
                Some(Owner {
                    pid: o.pid?,
                    name: o.name?,
                })
            }),
        })
    }
}

/// Where a new pane goes, beside its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    Right,
    #[expect(dead_code, reason = "nothing opens a pane below yet")]
    Below,
}

/// Which window a session shows, and the focused block in each window.
#[derive(Debug, Clone, Deserialize)]
pub struct SessionView {
    #[serde(rename = "active_window_id")]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "parsed from Rex's reply; nothing reads it yet")
    )]
    pub active_window: Option<WindowId>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub windows: Vec<WindowFocus>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WindowFocus {
    #[serde(rename = "window_id")]
    pub window: WindowId,
    #[serde(rename = "focused_block_id")]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "parsed from Rex's reply; nothing reads it yet")
    )]
    pub focused: Option<BlockId>,
}

/// Rex sends `null` for an empty list.
fn null_as_empty<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

impl Rex {
    pub fn process(&self, session: &SessionId, block: &BlockId) -> Result<Processes> {
        self.block_method(session, block, "process", json!({}))
    }

    /// The pane-wide status, from the record a program reported without an
    /// id; `None` when no program has reported one.
    pub fn program_status(
        &self,
        session: &SessionId,
        block: &BlockId,
    ) -> Result<Option<ProgramStatus>> {
        program_status_from(self.block_method(session, block, "program_status", json!({}))?)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionInfo>> {
        #[derive(Deserialize)]
        struct Reply {
            #[serde(default, deserialize_with = "null_as_empty")]
            sessions: Vec<SessionInfo>,
        }
        let reply: Reply = self.call("session.list", &json!({}))?;
        Ok(reply.sessions)
    }

    /// Every block in the session, detached ones included.
    pub fn list_blocks(&self, session: &SessionId) -> Result<Vec<BlockInfo>> {
        blocks_from(self.call(
            "session.list_blocks",
            &json!({ "session_id": session.as_str() }),
        )?)
    }

    /// Puts `block` on the screen: focuses it, then asks the Rex app to
    /// show its tab. The server's focus alone moves no app's view, and the
    /// app takes the ask only with Remote Control on. `near`, the pane
    /// asking, picks the app showing it when several are connected.
    pub fn show_block(
        &self,
        session: &SessionId,
        block: &BlockId,
        near: Option<&BlockId>,
    ) -> Result<()> {
        self.focus_block(session, block)?;
        let blocks = self.list_blocks(session)?;
        let window = blocks
            .iter()
            .find(|b| &b.id == block)
            .and_then(|b| b.window.clone())
            .context("the pane is in no tab")?;
        let app = app_for(
            self.call("client.list", &json!({}))?,
            session,
            &blocks,
            near,
        )?
        .context("no Rex app shows this session")?;
        let ask = json!({
            "client_id": app,
            "action": "session.select",
            "args": { "session_id": session.as_str(), "window_id": window.as_str() },
        });
        match self.call::<Value>("client.perform", &ask) {
            Ok(_) => Ok(()),
            Err(err) if format!("{err:#}").contains("Remote Control") => bail!(REMOTE_CONTROL_OFF),
            Err(err) => Err(err),
        }
    }

    /// The session holding `block`, such as the pane in `REX_BLOCK`.
    pub fn session_of(&self, block: &BlockId) -> Result<SessionId> {
        for session in self.list_sessions()? {
            if self
                .list_blocks(&session.id)?
                .iter()
                .any(|b| &b.id == block)
            {
                return Ok(session.id);
            }
        }
        bail!("no Rex session has the pane {block}")
    }

    /// Opens the pane `layout` describes beside `anchor` and returns its
    /// block. `focus` moves focus to it.
    pub fn new_split(
        &self,
        session: &SessionId,
        anchor: &BlockId,
        split: Split,
        layout: Value,
        focus: bool,
    ) -> Result<BlockId> {
        let direction = match split {
            Split::Right => "horizontal",
            Split::Below => "vertical",
        };
        new_block_from(self.call(
            "session.new_split",
            &json!({
                "session_id": session.as_str(),
                "anchor_id": anchor.as_str(),
                "direction": direction,
                "side": "after",
                "layout": layout,
                "focus": focus,
            }),
        )?)
    }

    /// Opens a tab holding `layout`, focused, and returns its first block.
    pub fn new_window(&self, session: &SessionId, label: &str, layout: Value) -> Result<BlockId> {
        new_block_from(self.call(
            "session.new_window",
            &json!({
                "session_id": session.as_str(),
                "window_label": label,
                "layout": layout,
                "focus": true,
            }),
        )?)
    }

    pub fn inspect_session(&self, session: &SessionId) -> Result<SessionView> {
        self.call("session.view", &json!({ "session_id": session.as_str() }))
    }
}

fn program_status_from(reply: Value) -> Result<Option<ProgramStatus>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default, deserialize_with = "null_as_empty")]
        records: Vec<StatusRecord>,
    }
    let reply: Reply = serde_json::from_value(reply).context("reading program_status")?;
    reply
        .records
        .into_iter()
        .find(|r| r.id.is_none())
        .map(ProgramStatus::try_from)
        .transpose()
}

fn blocks_from(reply: Value) -> Result<Vec<BlockInfo>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default, deserialize_with = "null_as_empty")]
        blocks: Vec<RawBlock>,
    }
    let reply: Reply = serde_json::from_value(reply).context("reading session.list_blocks")?;
    Ok(reply
        .blocks
        .into_iter()
        .filter_map(|b| {
            Some(BlockInfo {
                id: b.block_id?,
                label: b.label,
                window: b.window_id,
                creator: b.creator_name,
                owner: b.owner,
            })
        })
        .collect())
}

/// From `client.list`'s reply, the Rex app to ask to show `session`: the
/// one that owns `near`, else the first app attached to the session.
fn app_for(
    reply: Value,
    session: &SessionId,
    blocks: &[BlockInfo],
    near: Option<&BlockId>,
) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default, deserialize_with = "null_as_empty")]
        clients: Vec<Client>,
    }
    #[derive(Deserialize)]
    struct Client {
        client_id: String,
        info: Option<Info>,
        #[serde(default, deserialize_with = "null_as_empty")]
        session_ids: Vec<SessionId>,
    }
    #[derive(Deserialize)]
    struct Info {
        kind: Option<String>,
    }
    let reply: Reply = serde_json::from_value(reply).context("reading client.list")?;
    let apps: Vec<String> = reply
        .clients
        .into_iter()
        .filter(|c| c.info.as_ref().and_then(|i| i.kind.as_deref()) == Some("app"))
        .filter(|c| c.session_ids.contains(session))
        .map(|c| c.client_id)
        .collect();
    let owner = near
        .and_then(|near| blocks.iter().find(|b| &b.id == near))
        .and_then(|b| b.owner.as_ref())
        .filter(|owner| apps.contains(owner));
    Ok(owner.cloned().or_else(|| apps.into_iter().next()))
}

fn new_block_from(reply: Value) -> Result<BlockId> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default, deserialize_with = "null_as_empty")]
        block_ids: Vec<Option<BlockId>>,
    }
    let reply: Reply = serde_json::from_value(reply).context("reading the new pane's block")?;
    reply
        .block_ids
        .into_iter()
        .flatten()
        .next()
        .context("Rex made no block")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!(
            "{}/src/rex/fixtures/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    }

    fn id<T: std::str::FromStr>(s: &str) -> T
    where
        T::Err: std::fmt::Debug,
    {
        s.parse().unwrap()
    }

    #[test]
    fn reads_the_pane_status_from_claude_codes_root_record() {
        let status = program_status_from(fixture("program_status.claude"))
            .unwrap()
            .unwrap();
        assert_eq!(status.app.as_deref(), Some("claude-code"));
        assert_eq!(status.state, ProgramState::Working);
        assert_eq!(
            status.updated_at,
            "2026-12-05T17:40:30.499755Z".parse().unwrap()
        );
        assert_eq!(status.msg, None);
        assert_eq!(
            status.owner,
            Some(Owner {
                pid: 38122,
                name: "2.1.337".into()
            })
        );
    }

    #[test]
    fn a_blocked_record_carries_what_it_waits_for() {
        let status = program_status_from(fixture("program_status.blocked"))
            .unwrap()
            .unwrap();
        assert_eq!(status.state, ProgramState::Blocked(Wait::Question));
        assert_eq!(status.app.as_deref(), Some("probe"));
    }

    #[test]
    fn no_reports_means_no_status() {
        assert_eq!(program_status_from(json!({ "records": [] })).unwrap(), None);
    }

    #[test]
    fn every_state_rex_keeps_has_a_variant_and_unknown_ones_count_as_blocked() {
        let cases = [
            ("idle", None, ProgramState::Idle),
            ("working", None, ProgramState::Working),
            ("done", None, ProgramState::Done),
            ("error", None, ProgramState::Error),
            (
                "blocked",
                Some("permission"),
                ProgramState::Blocked(Wait::Permission),
            ),
            (
                "blocked",
                Some("question"),
                ProgramState::Blocked(Wait::Question),
            ),
            ("blocked", Some("auth"), ProgramState::Blocked(Wait::Auth)),
            ("blocked", None, ProgramState::Blocked(Wait::Unknown)),
            ("paused", None, ProgramState::Blocked(Wait::Unknown)),
        ];
        for (state, kind, want) in cases {
            assert_eq!(ProgramState::parse(state, kind), want, "{state} {kind:?}");
        }
    }

    #[test]
    fn a_status_with_an_unreadable_time_is_an_error() {
        let reply = json!({ "records": [{ "state": "idle", "updated_at": "yesterday" }] });
        assert!(program_status_from(reply).is_err());
    }

    #[test]
    fn reads_foreground_child_and_ancestors() {
        let p: Processes = serde_json::from_value(fixture("process")).unwrap();
        let fg = p.foreground.unwrap();
        assert_eq!((fg.pid, fg.name.as_str()), (Some(58613), "Python"));
        assert_eq!(fg.script.as_deref(), Some("/Users/me/work/sleeper.py"));
        assert_eq!(fg.cwd, Some(PathBuf::from("/Users/me/work")));
        assert!(fg.invoked_path.is_some() && fg.path.is_some());
        let names: Vec<_> = p.ancestors.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["zsh", "login"]);
        assert_eq!(p.ancestors[0].argv0.as_deref(), Some("-zsh"));
        let child = p.child.unwrap();
        assert_eq!((child.name.as_str(), child.cwd), ("login", None));
    }

    #[test]
    fn missing_ancestors_read_as_none() {
        let p: Processes =
            serde_json::from_value(json!({ "last_exit": null, "ancestors": null })).unwrap();
        assert!(p.ancestors.is_empty() && p.foreground.is_none());
    }

    #[test]
    fn reads_sessions() {
        #[derive(Deserialize)]
        struct Reply {
            sessions: Vec<SessionInfo>,
        }
        let reply: Reply = serde_json::from_value(fixture("session.list")).unwrap();
        assert_eq!(reply.sessions[0].label, "hemlock-probe");
        assert_eq!(
            reply.sessions[0].id,
            id::<SessionId>("session:01a2474b-67cc-7203-88b7-08173fe41216")
        );
    }

    #[test]
    fn reads_blocks_with_their_window_and_creator() {
        let blocks = blocks_from(fixture("session.list_blocks")).unwrap();
        assert_eq!(
            blocks[0],
            BlockInfo {
                id: id("block:01a2474b-67cc-7298-bb41-8afb3aeefc9f"),
                label: "sh1".into(),
                window: Some(id("window:01a2474b-67da-7762-9d16-efa1f563eb82")),
                creator: Some("com.superlogical.terminal".into()),
                owner: None,
            }
        );
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn the_app_to_show_a_tab_is_the_one_owning_the_asking_pane() {
        let session: SessionId = id("session:01a241ee-64d8-702a-ab39-33218958e813");
        let clients = json!({"clients": [
            {"client_id": "client:cli", "info": {"kind": "cli"}, "session_ids": [session.as_str()]},
            {"client_id": "client:ipad", "info": {"kind": "app"}, "session_ids": [session.as_str()]},
            {"client_id": "client:mac", "info": {"kind": "app"}, "session_ids": [session.as_str()]},
            {"client_id": "client:elsewhere", "info": {"kind": "app"}, "session_ids": []},
        ]});
        let block = |id_: &str, owner: Option<&str>| BlockInfo {
            id: id(id_),
            label: "shell".into(),
            window: None,
            creator: None,
            owner: owner.map(str::to_owned),
        };
        let blocks = [
            block("block:viewer", Some("client:mac")),
            block("block:cli-made", Some("client:cli")),
        ];
        let pick = |near: Option<&str>| {
            app_for(
                clients.clone(),
                &session,
                &blocks,
                near.map(id::<BlockId>).as_ref(),
            )
            .unwrap()
        };
        assert_eq!(pick(Some("block:viewer")).as_deref(), Some("client:mac"));
        assert_eq!(
            pick(Some("block:cli-made")).as_deref(),
            Some("client:ipad"),
            "a CLI owner isn't an app"
        );
        assert_eq!(pick(None).as_deref(), Some("client:ipad"));
        let none = app_for(json!({"clients": []}), &session, &blocks, None).unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn a_detached_block_has_no_window() {
        let reply = json!({ "blocks": [
            { "block_id": "block:1", "label": "x", "placement": "detached" },
            { "block_id": null, "label": "gone", "placement": "detached" },
        ]});
        let blocks = blocks_from(reply).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].window, None);
    }

    #[test]
    fn a_split_returns_its_new_block() {
        assert_eq!(
            new_block_from(fixture("session.new_split")).unwrap(),
            id::<BlockId>("block:01a2474c-b9e1-7cfc-a2ac-7a87e39e91ad")
        );
        assert!(new_block_from(json!({ "block_ids": null })).is_err());
    }

    #[test]
    fn reads_the_active_window_and_each_windows_focus() {
        let view: SessionView = serde_json::from_value(fixture("session.view")).unwrap();
        assert_eq!(
            view.active_window,
            Some(id("window:01a2474b-67e4-71e0-b757-6a880f9d8314"))
        );
        let focus: Vec<_> = view
            .windows
            .iter()
            .map(|w| (w.window.as_str(), w.focused.as_ref().map(|b| b.as_str())))
            .collect();
        assert_eq!(
            focus,
            [
                (
                    "window:01a2474b-67da-7762-9d16-efa1f563eb82",
                    Some("block:01a2474b-67cc-7298-bb41-8afb3aeefc9f")
                ),
                (
                    "window:01a2474b-67e4-71e0-b757-6a880f9d8314",
                    Some("block:01a2474b-67da-77a8-9d65-7850c09ee031")
                ),
            ]
        );
    }
}

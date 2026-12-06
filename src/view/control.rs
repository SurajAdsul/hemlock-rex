//! The control socket: how `hemlock rex place` and `hemlock rex tell`
//! reach a viewer already running in a pane. One newline-delimited JSON
//! request per line, such as `{"open": ["pr"]}` or `"ask"`, each answered
//! with `{"ok": true}` or `{"error": "…"}`.

use crate::rex::ids::BlockId;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Wire", into = "Wire")]
pub enum Request {
    /// Show what this binary would show for these arguments, such as
    /// `["pr"]`.
    Open(Vec<String>),
    /// Ask an agent about the line or selection shown (⇧⌘A): this
    /// question at once, or with none, open the box to type one.
    Ask(Option<String>),
}

/// `Request` on the socket: `{"open": [...]}`, `"ask"`, or with a
/// question, `{"ask": "why?"}`. A viewer from before questions sent bare
/// `"ask"`, which still reads the same.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Wire {
    Bare(Bare),
    Tagged(Tagged),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Bare {
    Ask,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Tagged {
    Open(Vec<String>),
    Ask(String),
}

impl From<Wire> for Request {
    fn from(wire: Wire) -> Request {
        match wire {
            Wire::Bare(Bare::Ask) => Request::Ask(None),
            Wire::Tagged(Tagged::Open(args)) => Request::Open(args),
            Wire::Tagged(Tagged::Ask(question)) => {
                Request::Ask(Some(question).filter(|q| !q.trim().is_empty()))
            }
        }
    }
}

impl From<Request> for Wire {
    fn from(request: Request) -> Wire {
        match request {
            Request::Open(args) => Wire::Tagged(Tagged::Open(args)),
            Request::Ask(None) => Wire::Bare(Bare::Ask),
            Request::Ask(Some(question)) => Wire::Tagged(Tagged::Ask(question)),
        }
    }
}

/// How a viewer answers a request it can't parse. Viewers from before a
/// request's form answer the same, so a client can tell them apart.
const UNREADABLE: &str = "unreadable request";

/// The viewer couldn't read the request: it may run an older HemLock,
/// from before the request's form.
#[derive(Debug)]
pub struct Unreadable(String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the viewer said: {}", self.0)
    }
}

impl std::error::Error for Unreadable {}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Reply {
    Ok { ok: bool },
    Error { error: String },
}

/// A request and where its answer goes.
pub struct Incoming {
    pub request: Request,
    pub reply: mpsc::Sender<Result<(), String>>,
}

/// `<dir>/<block>.sock`, `dir` being [`crate::paths::control_dir`].
pub fn socket_path(dir: &Path, block: &BlockId) -> PathBuf {
    dir.join(format!("{block}.sock"))
}

/// Sockets younger than this are kept by [`sweep`]: their viewer may have
/// bound the name and not be listening yet.
const SWEEP_AFTER: Duration = Duration::from_secs(5);

/// Removes the sockets in `dir` that refuse connections and are older
/// than `age`. A viewer killed with its pane (SIGHUP) can't remove its own.
fn sweep(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|elapsed| elapsed >= age));
        let dead = || {
            UnixStream::connect(&path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
        };
        if path.extension() == Some("sock".as_ref()) && old && dead() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// A listening socket. Dropping it removes the file, unless another
/// viewer has replaced it since.
pub struct Server {
    path: PathBuf,
    inode: u64,
}

impl Drop for Server {
    fn drop(&mut self) {
        if std::fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Listens at `path` and hands each request to `deliver`. A socket left
/// behind by a viewer that crashed is replaced; one a live viewer answers
/// on is left alone. Other dead viewers' sockets beside it are removed.
pub fn serve(path: PathBuf, deliver: impl Fn(Incoming) + Send + Sync + 'static) -> Result<Server> {
    let dir = path.parent().context("a socket path has a directory")?;
    sweep(dir, SWEEP_AFTER);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(&path).is_ok() {
                bail!("another viewer is listening on {}", path.display());
            }
            std::fs::remove_file(&path)
                .with_context(|| format!("removing the stale {}", path.display()))?;
            UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?
        }
        Err(e) => return Err(e).with_context(|| format!("listening on {}", path.display())),
    };
    let inode = std::fs::metadata(&path)?.ino();
    let deliver = std::sync::Arc::new(deliver);
    // A panic here leaves the socket refusing connections, which each
    // client reports.
    let refusing = |_| {};
    crate::panics::spawn(
        move || {
            for stream in listener.incoming().flatten() {
                let deliver = deliver.clone();
                let Ok(mut writer) = stream.try_clone() else {
                    continue;
                };
                crate::panics::spawn(
                    move || answer(stream, &*deliver),
                    move |bug| {
                        reply(&mut writer, Err(bug));
                    },
                );
            }
        },
        refusing,
    );
    Ok(Server { path, inode })
}

fn answer(stream: UnixStream, deliver: &dyn Fn(Incoming)) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let outcome = match serde_json::from_str::<Request>(&line) {
            Ok(request) => {
                let (reply, answered) = mpsc::channel();
                deliver(Incoming { request, reply });
                answered
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or_else(|_| Err("the viewer didn't answer".to_owned()))
            }
            Err(e) => Err(format!("{UNREADABLE}: {e}")),
        };
        if !reply(&mut writer, outcome) {
            return;
        }
    }
}

/// Writes a request's answer; false once the client can't be written to.
fn reply(writer: &mut UnixStream, outcome: Result<(), String>) -> bool {
    let reply = match outcome {
        Ok(()) => Reply::Ok { ok: true },
        Err(error) => Reply::Error { error },
    };
    serde_json::to_string(&reply).is_ok_and(|text| writeln!(writer, "{text}").is_ok())
}

/// Sends one request to the viewer at `path` and waits for its answer.
/// A viewer that can't read it fails with [`Unreadable`].
pub fn send(path: &Path, request: &Request) -> Result<()> {
    let mut stream =
        UnixStream::connect(path).with_context(|| format!("connecting to {}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{}", serde_json::to_string(request)?)?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    match serde_json::from_str(&line).context("reading the viewer's answer")? {
        Reply::Ok { .. } => Ok(()),
        Reply::Error { error } if error.starts_with(UNREADABLE) => Err(Unreadable(error).into()),
        Reply::Error { error } => bail!("the viewer said: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS caps a socket path at 104 bytes, and the default temp dir
    /// is long, so sockets in tests live under /tmp.
    fn short_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("hl")
            .tempdir_in("/tmp")
            .unwrap()
    }

    fn block() -> BlockId {
        "block:01a2474b-67cc-7298-bb41-8afb3aeefc9f"
            .parse()
            .unwrap()
    }

    #[test]
    fn delivers_requests_and_answers_each() {
        let dir = short_dir();
        let path = socket_path(dir.path(), &block());
        let (tx, rx) = mpsc::channel();
        let server = serve(path.clone(), move |incoming: Incoming| {
            let ok = incoming.request == Request::Open(vec!["pr".into()]);
            let _ = incoming
                .reply
                .send(if ok { Ok(()) } else { Err("no".into()) });
            let _ = tx.send(incoming.request);
        })
        .unwrap();

        send(&path, &Request::Open(vec!["pr".into()])).unwrap();
        assert_eq!(rx.recv().unwrap(), Request::Open(vec!["pr".into()]));
        let err = send(&path, &Request::Open(vec!["diff".into()])).unwrap_err();
        assert_eq!(err.to_string(), "the viewer said: no");

        let mut raw = UnixStream::connect(&path).unwrap();
        writeln!(raw, "{{\"open\": [\"pr\", \"42\"]}}\nnot json").unwrap();
        let mut lines = BufReader::new(raw).lines();
        assert_eq!(lines.next().unwrap().unwrap(), r#"{"error":"no"}"#);
        assert!(
            lines
                .next()
                .unwrap()
                .unwrap()
                .contains("unreadable request")
        );

        drop(server);
        assert!(!path.exists(), "the socket is removed on exit");
    }

    #[test]
    fn replaces_a_stale_socket_but_not_a_live_one() {
        let dir = short_dir();
        let path = socket_path(dir.path(), &block());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "a crashed viewer's socket");
        // A process other tests fork can hold the listener until it execs.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while UnixStream::connect(&path).is_ok() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        let live = serve(path.clone(), |i: Incoming| drop(i.reply.send(Ok(())))).unwrap();
        send(&path, &Request::Open(vec![])).unwrap();

        assert!(serve(path.clone(), |_| {}).is_err());
        send(&path, &Request::Open(vec![])).unwrap();
        drop(live);
    }

    #[test]
    fn sweeping_removes_only_dead_sockets() {
        let dir = short_dir();
        let dead = dir.path().join("block:dead.sock");
        drop(UnixListener::bind(&dead).unwrap());
        let live = socket_path(dir.path(), &block());
        let _server = serve(live.clone(), |i: Incoming| drop(i.reply.send(Ok(())))).unwrap();
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, "").unwrap();
        // A process other tests fork can hold the dead listener until it
        // execs.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while UnixStream::connect(&dead).is_ok() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        sweep(dir.path(), Duration::from_secs(3600));
        assert!(dead.exists(), "a new socket is kept");
        sweep(dir.path(), Duration::ZERO);
        assert!(!dead.exists(), "a dead socket is removed");
        assert!(live.exists() && other.exists());
        send(&live, &Request::Open(vec![])).unwrap();
    }

    #[test]
    fn the_request_format_is_one_json_object() {
        let line = serde_json::to_string(&Request::Open(vec!["pr".into(), "42".into()])).unwrap();
        assert_eq!(line, r#"{"open":["pr","42"]}"#);
        assert_eq!(
            serde_json::to_string(&Request::Ask(None)).unwrap(),
            r#""ask""#
        );
        let asked = Request::Ask(Some("why 5?".into()));
        assert_eq!(
            serde_json::to_string(&asked).unwrap(),
            r#"{"ask":"why 5?"}"#
        );
        for (line, request) in [
            (r#""ask""#, Request::Ask(None)),
            (r#"{"ask":"why 5?"}"#, asked),
            (r#"{"ask":"  "}"#, Request::Ask(None)),
            (r#"{"open":["diff"]}"#, Request::Open(vec!["diff".into()])),
        ] {
            assert_eq!(
                serde_json::from_str::<Request>(line).unwrap(),
                request,
                "{line}"
            );
        }
    }
}

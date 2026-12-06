//! Running `gh`: the one place HemLock spawns it. Tests swap in a runner
//! that replays recorded replies.

use crate::forge::ForgeError;
use crate::forge::record::{self, Counters, Record};
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

/// What a `gh` run printed and how it exited.
pub struct Reply {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub trait Runner: Send + Sync {
    /// `Err` when `gh` couldn't be started at all.
    fn run(&self, args: &[&str], stdin: &[u8]) -> std::io::Result<Reply>;
}

pub struct Gh {
    runner: Box<dyn Runner>,
    record: Option<Record>,
}

impl Gh {
    pub fn new() -> Gh {
        Gh {
            runner: Box::new(Spawn),
            record: crate::paths::gh_record().map(Record::new),
        }
    }

    #[cfg(test)]
    pub fn with(runner: Box<dyn Runner>) -> Gh {
        Gh {
            runner,
            record: None,
        }
    }

    #[cfg(test)]
    pub fn recording(runner: Box<dyn Runner>, path: std::path::PathBuf) -> Gh {
        Gh {
            runner,
            record: Some(Record::new(path)),
        }
    }

    /// Runs one GraphQL document and returns its `data`; any `errors` fail
    /// it. The document and variables go through stdin.
    pub fn graphql(&self, query: &str, variables: Value) -> Result<Value, ForgeError> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let reply = self.run(&["api", "graphql", "--input", "-"], body.as_bytes())?;
        data_of(reply)
    }

    /// Like [`Gh::graphql`], but a reply with both `data` and `errors`,
    /// where GitHub nulled what it couldn't resolve, returns the data and
    /// GitHub's words.
    pub fn graphql_partial(
        &self,
        query: &str,
        variables: Value,
    ) -> Result<(Value, Option<String>), ForgeError> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let reply = self.run(&["api", "graphql", "--input", "-"], body.as_bytes())?;
        let body: Option<Value> = serde_json::from_slice(&reply.stdout).ok();
        let said = body
            .as_ref()
            .filter(|b| b.get("errors").is_some())
            .and_then(github_said);
        let data = body.and_then(|mut b| b.get_mut("data").map(Value::take));
        match (data, said) {
            (Some(data), Some(said)) if !data.is_null() && reply.code != Some(4) => {
                Ok((data, Some(said)))
            }
            _ => data_of(reply).map(|data| (data, None)),
        }
    }

    /// One REST call, with `body` as JSON on stdin. An empty reply reads as
    /// `null`.
    pub fn rest(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ForgeError> {
        let reply = match body {
            Some(body) => self.run(
                &["api", "-X", method, path, "--input", "-"],
                body.to_string().as_bytes(),
            )?,
            None => self.run(&["api", "-X", method, path], b"")?,
        };
        ok(&reply)?;
        if reply.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&reply.stdout)
            .map_err(|e| ForgeError::Failed(format!("gh printed something other than JSON: {e}")))
    }

    /// One REST GET sent with `If-None-Match: etag` when there's a tag.
    /// gh prints the headers with `-i`, so the reply's `ETag` comes back
    /// with its body. gh takes GitHub's `304 Not Modified` as a failure:
    /// exit 1, `gh: HTTP 304` on stderr, the headers on stdout (probed
    /// 2026-12-06), which reads here as [`Tagged::Unchanged`].
    pub fn get_tagged(&self, path: &str, etag: Option<&str>) -> Result<Tagged, ForgeError> {
        let header = etag.map(|tag| format!("If-None-Match: {tag}"));
        let mut args = vec!["api", "-i", path];
        if let Some(header) = &header {
            args.extend(["-H", header]);
        }
        let reply = self.run(&args, b"")?;
        let (head, body) = split_head(&reply.stdout);
        if head
            .lines()
            .next()
            .is_some_and(|l| l.split(' ').nth(1) == Some("304"))
        {
            return Ok(Tagged::Unchanged);
        }
        let reply = Reply {
            stdout: body.to_vec(),
            ..reply
        };
        // A secondary limit says how long to wait in its headers.
        if reply.code != Some(0) && head_value(&head, "retry-after").is_some() {
            let why = body_said(&reply).unwrap_or_else(|| first_line(&reply.stderr));
            return Err(ForgeError::RateLimited(why));
        }
        ok(&reply)?;
        let etag = head_value(&head, "etag");
        let body = serde_json::from_slice(&reply.stdout).map_err(|e| {
            ForgeError::Failed(format!("gh printed something other than JSON: {e}"))
        })?;
        Ok(Tagged::Changed { body, etag })
    }

    /// Runs a `gh` subcommand and returns what it printed.
    pub fn text(&self, args: &[&str]) -> Result<String, ForgeError> {
        let reply = self.run(args, b"")?;
        ok(&reply)?;
        Ok(String::from_utf8_lossy(&reply.stdout).into_owned())
    }

    fn run(&self, args: &[&str], stdin: &[u8]) -> Result<Reply, ForgeError> {
        let Some(record) = &self.record else {
            return self.spawn(args, stdin);
        };
        // The counters come in the reply's headers, which `-i` prints
        // before the body; they're taken off again for the caller.
        let headed = args.first() == Some(&"api") && !args.contains(&"-i");
        let mut asked = args.to_vec();
        if headed {
            asked.insert(1, "-i");
        }
        let started = std::time::Instant::now();
        let mut reply = self.spawn(&asked, stdin)?;
        let (head, body) = if reply.stdout.starts_with(b"HTTP/") {
            split_head(&reply.stdout)
        } else {
            (String::new(), &reply.stdout[..])
        };
        let what = record::what(args, stdin);
        record.write(
            &what,
            &Counters::read(&head),
            reply.code,
            started.elapsed().as_millis(),
        );
        if headed {
            reply.stdout = body.to_vec();
        }
        Ok(reply)
    }

    fn spawn(&self, args: &[&str], stdin: &[u8]) -> Result<Reply, ForgeError> {
        self.runner.run(args, stdin).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => MISSING,
            _ => ForgeError::Failed(format!("couldn't run gh: {e}")),
        })
    }

    /// Whether `gh` is installed and has a logged-in account. Asks GitHub,
    /// so a revoked token counts as logged out.
    pub fn auth_status(&self) -> Result<(), ForgeError> {
        let reply = self
            .runner
            .run(&["auth", "status"], b"")
            .map_err(|_| MISSING)?;
        match reply.code {
            Some(0) => Ok(()),
            _ if is_network(&reply.stderr) => Err(ForgeError::Network(first_line(&reply.stderr))),
            _ => Err(NOT_LOGGED_IN),
        }
    }
}

/// A tagged GET's answer.
#[derive(Debug, PartialEq)]
pub enum Tagged {
    Changed { body: Value, etag: Option<String> },
    Unchanged,
}

/// `gh api -i`'s output: the status line and headers, then the body after
/// the first blank line.
fn split_head(out: &[u8]) -> (String, &[u8]) {
    let end = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (at, at + 4))
        .or_else(|| {
            out.windows(2)
                .position(|w| w == b"\n\n")
                .map(|at| (at, at + 2))
        });
    match end {
        Some((head, body)) => (
            String::from_utf8_lossy(&out[..head]).into_owned(),
            &out[body..],
        ),
        None if out.starts_with(b"HTTP/") => (String::from_utf8_lossy(out).into_owned(), &[]),
        None => (String::new(), out),
    }
}

const MISSING: ForgeError = ForgeError::Missing {
    cli: "gh",
    install: "brew install gh",
};

const NOT_LOGGED_IN: ForgeError = ForgeError::NotLoggedIn {
    cli: "gh",
    login: "gh auth login",
};

/// A header's value from `gh api -i`'s head, by its name in any case.
fn head_value(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// `gh` exits 4 when it has no account, 1 for other failures. GraphQL
/// errors arrive with exit 1 and the error body on stdout.
fn data_of(reply: Reply) -> Result<Value, ForgeError> {
    ok(&reply)?;
    let body: Option<Value> = serde_json::from_slice(&reply.stdout).ok();
    match body.and_then(|mut b| b.get_mut("data").map(Value::take)) {
        Some(data) if !data.is_null() => Ok(data),
        _ => Err(ForgeError::Failed("gh printed no data".to_owned())),
    }
}

/// The failure a reply reports, if any. GitHub's own words come first:
/// GraphQL `errors[].message`, REST `errors` (strings or objects) or
/// `message`, then gh's stderr.
fn ok(reply: &Reply) -> Result<(), ForgeError> {
    if reply.code == Some(4) {
        return Err(NOT_LOGGED_IN);
    }
    let body: Option<Value> = serde_json::from_slice(&reply.stdout).ok();
    let said = body.as_ref().and_then(github_said);
    let failed = reply.code != Some(0);
    if let Some(said) = said
        && (failed || body.as_ref().is_some_and(|b| b.get("errors").is_some()))
    {
        if is_rate_limit(&said) {
            return Err(ForgeError::RateLimited(said));
        }
        return Err(ForgeError::Failed(format!("GitHub said: {said}")));
    }
    if !failed {
        return Ok(());
    }
    if is_rate_limit(&reply.stderr) || reply.stderr.contains("HTTP 429") {
        return Err(ForgeError::RateLimited(first_line(&reply.stderr)));
    }
    if is_network(&reply.stderr) {
        return Err(ForgeError::Network(first_line(&reply.stderr)));
    }
    Err(ForgeError::Failed(format!(
        "gh failed: {}",
        first_line(&reply.stderr)
    )))
}

fn github_said(body: &Value) -> Option<String> {
    let errors: Vec<&str> = body
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().or_else(|| e.get("message")?.as_str()))
        .collect();
    if !errors.is_empty() {
        return Some(errors.join("; "));
    }
    body.get("message")?.as_str().map(str::to_owned)
}

/// GitHub's own words in a reply's body, if it has any.
fn body_said(reply: &Reply) -> Option<String> {
    github_said(&serde_json::from_slice(&reply.stdout).ok()?)
}

/// GitHub's words for its limits: "API rate limit exceeded for user …",
/// "You have exceeded a secondary rate limit", and the older "You have
/// triggered an abuse detection mechanism". A 403 for any other reason
/// (a permission) doesn't say it, and isn't one.
fn is_rate_limit(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("rate limit") || text.contains("abuse detection")
}

fn is_network(stderr: &str) -> bool {
    [
        "error connecting to",
        "dial tcp",
        "no such host",
        "i/o timeout",
        "connection refused",
        "network is unreachable",
        "TLS handshake timeout",
    ]
    .iter()
    .any(|needle| stderr.contains(needle))
}

fn first_line(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or("no output").trim();
    line.strip_prefix("gh: ").unwrap_or(line).to_owned()
}

struct Spawn;

impl Runner for Spawn {
    fn run(&self, args: &[&str], stdin: &[u8]) -> std::io::Result<Reply> {
        let mut child = Command::new("gh")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(stdin)?;
        }
        let out = child.wait_with_output()?;
        Ok(Reply {
            code: out.status.code(),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
pub mod fixture {
    use super::*;
    use std::sync::Mutex;

    /// Replays one reply and keeps the request bodies and arguments it was
    /// sent.
    pub struct Replay {
        pub code: Option<i32>,
        pub stdout: Vec<u8>,
        pub stderr: String,
        pub sent: Mutex<Vec<Value>>,
        pub args: Mutex<Vec<Vec<String>>>,
    }

    impl Replay {
        pub fn ok(stdout: impl Into<Vec<u8>>) -> Replay {
            Replay::exit(Some(0), stdout, "")
        }

        pub fn exit(code: Option<i32>, stdout: impl Into<Vec<u8>>, stderr: &str) -> Replay {
            Replay {
                code,
                stdout: stdout.into(),
                stderr: stderr.to_owned(),
                sent: Mutex::new(Vec::new()),
                args: Mutex::new(Vec::new()),
            }
        }

        /// A recorded reply in `src/forge/github/fixtures/`.
        pub fn file(name: &str) -> Replay {
            let path = format!(
                "{}/src/forge/github/fixtures/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            Replay::ok(std::fs::read(&path).unwrap())
        }
    }

    impl Runner for std::sync::Arc<Replay> {
        fn run(&self, args: &[&str], stdin: &[u8]) -> std::io::Result<Reply> {
            self.args
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            if let Ok(body) = serde_json::from_slice(stdin) {
                self.sent.lock().unwrap().push(body);
            }
            Ok(Reply {
                code: self.code,
                stdout: self.stdout.clone(),
                stderr: self.stderr.clone(),
            })
        }
    }

    /// A runner whose `gh` isn't installed.
    pub struct NoGh;

    impl Runner for NoGh {
        fn run(&self, _: &[&str], _: &[u8]) -> std::io::Result<Reply> {
            Err(std::io::ErrorKind::NotFound.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{NoGh, Replay};
    use super::*;
    use std::sync::Arc;

    fn gh(replay: Replay) -> Gh {
        Gh::with(Box::new(Arc::new(replay)))
    }

    #[test]
    fn returns_data_and_sends_the_query_on_stdin() {
        let replay = Arc::new(Replay::ok(r#"{"data":{"viewer":{"login":"me"}}}"#));
        let gh = Gh::with(Box::new(replay.clone()));
        let data = gh.graphql("{ viewer { login } }", json!({"a": 1})).unwrap();
        assert_eq!(data, json!({"viewer": {"login": "me"}}));
        let sent = replay.sent.lock().unwrap();
        assert_eq!(sent[0]["query"], "{ viewer { login } }");
        assert_eq!(sent[0]["variables"]["a"], 1);
    }

    #[test]
    fn sorts_failures_by_what_the_person_can_do() {
        assert_eq!(
            Gh::with(Box::new(NoGh)).graphql("q", json!({})),
            Err(MISSING)
        );
        assert_eq!(
            gh(Replay::exit(
                Some(4),
                "",
                "To get started with GitHub CLI, please run:  gh auth login"
            ))
            .graphql("q", json!({})),
            Err(NOT_LOGGED_IN)
        );
        assert_eq!(
            gh(Replay::exit(
                Some(1),
                "",
                "error connecting to api.github.com\ncheck your internet connection"
            ))
            .graphql("q", json!({})),
            Err(ForgeError::Network(
                "error connecting to api.github.com".into()
            ))
        );
        assert_eq!(
            gh(Replay::exit(
                Some(1),
                r#"{"data":{"repository":null},"errors":[{"message":"Could not resolve to a Repository with the name 'cli/nope'."}]}"#,
                "gh: Could not resolve to a Repository with the name 'cli/nope'."
            ))
            .graphql("q", json!({})),
            Err(ForgeError::Failed(
                "GitHub said: Could not resolve to a Repository with the name 'cli/nope'.".into()
            ))
        );
        assert_eq!(
            gh(Replay::exit(Some(1), "", "gh: HTTP 502: Bad Gateway")).graphql("q", json!({})),
            Err(ForgeError::Failed(
                "gh failed: HTTP 502: Bad Gateway".into()
            ))
        );
    }

    #[test]
    fn a_recording_gh_asks_for_the_head_and_hands_back_only_the_body() {
        let replay = Arc::new(Replay::ok(
            "HTTP/2.0 200 OK\nX-Ratelimit-Resource: graphql\r\nX-Ratelimit-Used: 7\r\n\r\n\
             {\"data\":{\"viewer\":{\"login\":\"me\"}}}",
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.jsonl");
        let gh = Gh::recording(Box::new(replay.clone()), path.clone());
        let data = gh
            .graphql("query Viewer { viewer { login } }", json!({}))
            .unwrap();
        assert_eq!(data, json!({"viewer": {"login": "me"}}));
        assert_eq!(replay.args.lock().unwrap()[0][..2], ["api", "-i"]);
        let line: Value =
            serde_json::from_str(std::fs::read_to_string(&path).unwrap().trim()).unwrap();
        assert_eq!(line["what"], "graphql Viewer");
        assert_eq!(line["budget"], "graphql");
        assert_eq!(line["used"], 7);
        assert_eq!(line["status"], 200);
    }

    #[test]
    fn auth_status_reads_the_exit_code() {
        assert_eq!(gh(Replay::ok("")).auth_status(), Ok(()));
        assert_eq!(
            gh(Replay::exit(
                Some(1),
                "",
                "You are not logged into any GitHub hosts."
            ))
            .auth_status(),
            Err(NOT_LOGGED_IN)
        );
        assert_eq!(Gh::with(Box::new(NoGh)).auth_status(), Err(MISSING));
    }
}

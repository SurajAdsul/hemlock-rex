//! Running `gh`: the one place HemLock spawns it. Tests swap in a runner
//! that replays recorded replies.

use crate::forge::ForgeError;
use crate::forge::record::{self, Counters, Record};
use crate::forge::spend::{self, Ledger, Low};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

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
    gate: Mutex<Gate>,
    /// Where each GraphQL request's price is counted, across HemLocks.
    ledger: Option<Ledger>,
    /// Each budget a reply showed under [`spend::LOW`], until one shows
    /// more.
    low: Mutex<HashMap<String, Low>>,
}

/// GitHub's rate limits as this process last heard them. The person's
/// token is shared with every other tool, and GitHub may ban an
/// integration that keeps asking while limited, so once a reply says
/// stop, no gh run it covers runs until the time it named.
#[derive(Default)]
struct Gate {
    /// No gh run a hold covers runs before its time; GitHub's words for
    /// why.
    held: HashMap<Hold, (Timestamp, String)>,
    /// Limited replies in a row, for the doubling of a wait GitHub didn't
    /// name.
    streak: u32,
}

/// What a limited reply stops.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Hold {
    /// Every run: a secondary limit, or one that names no budget.
    All,
    /// The runs one of GitHub's budgets pays for (`x-ratelimit-resource`:
    /// `core`, `graphql`), which a primary limit says is spent. GitHub
    /// keeps them apart, so the others still run.
    Budget(String),
}

/// The wait after a limited reply that names none, doubled for each
/// limited reply in a row, up to [`LONGEST_HOLD`], which is also the
/// longest `Retry-After` heeded: GitHub's secondary limits ask for
/// seconds or minutes.
const FIRST_HOLD: SignedDuration = SignedDuration::from_secs(60);
const LONGEST_HOLD: SignedDuration = SignedDuration::from_mins(15);
/// A primary limit's window. A reset further off than this from now is a
/// clock out of step with GitHub's.
const BUDGET_WINDOW: SignedDuration = SignedDuration::from_hours(1);

/// The budget a gh run pays from, as GitHub names it in
/// `x-ratelimit-resource`. gh's own subcommands (`gh pr ready`) ask
/// GraphQL.
fn budget(args: &[&str]) -> &'static str {
    match args.first() {
        Some(&"api") if args.contains(&"graphql") => "graphql",
        Some(&"api") => "core",
        _ => "graphql",
    }
}

impl Gh {
    pub fn new() -> Gh {
        let ledger = crate::paths::Dirs::from_env()
            .ok()
            .map(|dirs| Ledger::new(&dirs.cache));
        Gh::make(
            Box::new(Spawn),
            crate::paths::gh_record().map(Record::new),
            ledger,
        )
    }

    fn make(runner: Box<dyn Runner>, record: Option<Record>, ledger: Option<Ledger>) -> Gh {
        Gh {
            runner,
            record,
            gate: Mutex::default(),
            ledger,
            low: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub fn with(runner: Box<dyn Runner>) -> Gh {
        Gh::make(runner, None, None)
    }

    #[cfg(test)]
    pub fn recording(runner: Box<dyn Runner>, path: std::path::PathBuf) -> Gh {
        Gh::make(runner, Some(Record::new(path)), None)
    }

    #[cfg(test)]
    pub fn charging(runner: Box<dyn Runner>, cache: &std::path::Path) -> Gh {
        Gh::make(runner, None, Some(Ledger::new(cache)))
    }

    /// The budget the latest replies showed lowest, while it's under
    /// [`spend::LOW`].
    pub fn running_low(&self) -> Option<Low> {
        let low = self.low.lock().unwrap_or_else(PoisonError::into_inner);
        low.values().min_by_key(|low| low.remaining).cloned()
    }

    /// Runs one GraphQL document and returns its `data`; any `errors` fail
    /// it. The document and variables go through stdin.
    pub fn graphql(&self, query: &str, variables: Value) -> Result<Value, ForgeError> {
        let body = json!({ "query": query, "variables": variables }).to_string();
        let (_, reply) = self.run(&["api", "graphql", "--input", "-"], body.as_bytes())?;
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
        let (_, reply) = self.run(&["api", "graphql", "--input", "-"], body.as_bytes())?;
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
        let (_, reply) = match body {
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
    /// The reply's `ETag` comes back in its head with its body. gh takes
    /// GitHub's `304 Not Modified` as a failure: exit 1, `gh: HTTP 304` on
    /// stderr, the headers on stdout (probed 2026-12-06), which reads here
    /// as [`Tagged::Unchanged`].
    pub fn get_tagged(&self, path: &str, etag: Option<&str>) -> Result<Tagged, ForgeError> {
        let header = etag.map(|tag| format!("If-None-Match: {tag}"));
        let mut args = vec!["api", path];
        if let Some(header) = &header {
            args.extend(["-H", header]);
        }
        let (head, reply) = self.run(&args, b"")?;
        if Counters::read(&head).status == Some(304) {
            return Ok(Tagged::Unchanged);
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
        let (_, reply) = self.run(args, b"")?;
        ok(&reply)?;
        Ok(String::from_utf8_lossy(&reply.stdout).into_owned())
    }

    /// Runs gh unless the gate holds, and returns the reply's head and the
    /// reply with only its body. `gh api` is always asked for the head
    /// (`-i`), where GitHub's counters and `Retry-After` come. A rate
    /// limit's reply closes the gate and comes back as
    /// [`ForgeError::RateLimited`].
    fn run(&self, args: &[&str], stdin: &[u8]) -> Result<(String, Reply), ForgeError> {
        let started = crate::clock::now();
        let budget = budget(args);
        self.held(started, Some(budget))?;
        let mut asked = args.to_vec();
        let with_head = args.first() == Some(&"api");
        if with_head && !args.contains(&"-i") {
            asked.insert(1, "-i");
        }
        let timer = std::time::Instant::now();
        let mut reply = self.spawn(&asked, stdin)?;
        // gh prints the head first whenever GitHub answered; with no
        // answer (a network failure) there is none.
        let (head, body) = if with_head && reply.stdout.starts_with(b"HTTP/") {
            split_head(&reply.stdout)
        } else {
            (String::new(), &reply.stdout[..])
        };
        reply.stdout = body.to_vec();
        let counters = Counters::read(&head);
        if let Some(record) = &self.record {
            record.write(
                &record::what(args, stdin),
                &counters,
                reply.code,
                timer.elapsed().as_millis(),
            );
        }
        self.heard(&counters);
        match limit(&head, &reply, crate::clock::now()) {
            Some(limit) => Err(self.hold(started, limit)),
            None => {
                self.answered(started, budget);
                // GitHub answered a GraphQL request it didn't refuse, so
                // it priced it: an api run's head says GitHub answered,
                // and a gh subcommand's success does.
                let priced = budget == "graphql"
                    && if with_head {
                        !head.is_empty()
                    } else {
                        reply.code == Some(0)
                    };
                if priced && let Some(ledger) = &self.ledger {
                    // gh's subcommands (`gh pr ready`) look the PR up, then
                    // change it: two requests.
                    let points = if with_head {
                        crate::forge::github::points(&record::graphql_operation(stdin))
                    } else {
                        2
                    };
                    ledger.charge(points, crate::clock::now());
                }
                Ok((head, reply))
            }
        }
    }

    /// Keeps the books on a reply's counters: a budget under
    /// [`spend::LOW`] is kept to warn of, and one that shows more again
    /// (its window turned) is let go.
    fn heard(&self, counters: &Counters) {
        let (Some(budget), Some(remaining)) = (&counters.budget, counters.remaining) else {
            return;
        };
        if !matches!(budget.as_str(), "core" | "graphql") {
            return;
        }
        let mut low = self.low.lock().unwrap_or_else(PoisonError::into_inner);
        if remaining < spend::LOW {
            let reset = counters
                .reset
                .and_then(|at| Timestamp::from_second(at).ok());
            low.insert(
                budget.clone(),
                Low {
                    budget: budget.clone(),
                    remaining,
                    reset,
                },
            );
        } else {
            low.remove(budget);
        }
    }

    fn gate(&self) -> std::sync::MutexGuard<'_, Gate> {
        // Each change leaves the gate whole, so a panic elsewhere while
        // holding it doesn't spoil it.
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err` while a hold covers a run on `budget` at `now`, saying until
    /// when: one for every run, or one for `budget`. A run on no budget
    /// is held only by the first.
    fn held(&self, now: Timestamp, budget: Option<&str>) -> Result<(), ForgeError> {
        let gate = self.gate();
        let holds = [Some(Hold::All), budget.map(|b| Hold::Budget(b.to_owned()))];
        let until = holds
            .iter()
            .flatten()
            .filter_map(|hold| gate.held.get(hold))
            .filter(|(until, _)| *until > now)
            .max_by_key(|(until, _)| *until);
        match until {
            Some((until, why)) => Err(limited(why, *until)),
            None => Ok(()),
        }
    }

    /// Holds what a limited reply to a run that started at `started`
    /// stops: until the time it named, else a minute doubled for each
    /// limited reply in a row. A run that started inside an earlier hold
    /// of the same kind was on its way before it, so it doesn't count
    /// toward the doubling, and no hold is made shorter.
    fn hold(&self, started: Timestamp, limit: Limit) -> ForgeError {
        let now = crate::clock::now();
        let mut gate = self.gate();
        let was = gate.held.get(&limit.hold).map(|(until, _)| *until);
        if was.is_none_or(|until| started >= until) {
            gate.streak += 1;
        }
        let doubled = FIRST_HOLD * 2_i32.saturating_pow(gate.streak.max(1) - 1);
        let until = limit
            .until
            .unwrap_or_else(|| now + doubled.min(LONGEST_HOLD));
        let until = was.map_or(until, |held| until.max(held));
        gate.held.insert(limit.hold, (until, limit.why.clone()));
        limited(&limit.why, until)
    }

    /// A reply the rate limit didn't refuse. One to a run started after
    /// every hold on it ended says the limit is over, so the next unnamed
    /// wait is a minute again.
    fn answered(&self, started: Timestamp, budget: &str) {
        let mut gate = self.gate();
        let over = [Hold::All, Hold::Budget(budget.to_owned())]
            .iter()
            .filter_map(|hold| gate.held.get(hold))
            .all(|(until, _)| started >= *until);
        if over {
            gate.streak = 0;
        }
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
        self.held(crate::clock::now(), None)?;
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

/// What a rate limit's reply says: GitHub's words, what it stops, and
/// until when, if its head names a time.
struct Limit {
    why: String,
    hold: Hold,
    until: Option<Timestamp>,
}

/// The rate limit `reply` reports at `now`, if any: GitHub's words for one
/// (in a REST 403 or 429, or a GraphQL `RATE_LIMITED` error, which comes
/// with 200), or a failure with `Retry-After`, HTTP 429, or a 403 with
/// nothing left. A success with nothing left isn't one: GitHub keeps two
/// GraphQL counters per token with their own resets, so the next call may
/// still pass.
///
/// A primary limit, nothing left on the budget the head names, holds that
/// budget until its reset, an hour at most. Anything else (`Retry-After`,
/// 429, GitHub's words for a secondary limit, a budget unnamed) holds
/// every run, for `Retry-After` up to [`LONGEST_HOLD`] or an unnamed wait.
fn limit(head: &str, reply: &Reply, now: Timestamp) -> Option<Limit> {
    let counters = Counters::read(head);
    let retry_after = head_value(head, "retry-after")
        .and_then(|v| v.parse().ok())
        .map(SignedDuration::from_secs);
    let refused = reply.code != Some(0)
        && (retry_after.is_some()
            || counters.status == Some(429)
            || (counters.status == Some(403) && counters.remaining == Some(0)));
    let why = match ok(reply) {
        Err(ForgeError::RateLimited(why)) => why,
        _ if refused => body_said(reply).unwrap_or_else(|| first_line(&reply.stderr)),
        _ => return None,
    };
    // GitHub answers a spent primary budget with 403 or 429, so the status
    // alone doesn't say secondary: nothing left on a named budget does
    // say primary, unless GitHub's words or `Retry-After` say otherwise.
    let secondary = retry_after.is_some() || is_secondary(&why);
    let (hold, until) = match (retry_after, counters.budget) {
        (Some(wait), _) => (Hold::All, Some(now + wait.min(LONGEST_HOLD))),
        // Only the budgets a run can pay from ([`budget`]) are held alone:
        // a hold under any other name would never be looked up.
        (None, Some(budget))
            if !secondary
                && counters.remaining == Some(0)
                && matches!(budget.as_str(), "core" | "graphql") =>
        {
            let reset = counters
                .reset
                .and_then(|at| Timestamp::from_second(at).ok())
                .filter(|reset| *reset > now)
                .map(|reset| reset.min(now + BUDGET_WINDOW));
            (Hold::Budget(budget), reset)
        }
        _ => (Hold::All, None),
    };
    Some(Limit { why, hold, until })
}

/// The rate limit's error, saying when gh runs again, in local time.
fn limited(why: &str, until: Timestamp) -> ForgeError {
    let at = until.to_zoned_datetime(jiff::tz::TimeZone::system());
    ForgeError::RateLimited(format!("{why}; waiting until {}", at.strftime("%H:%M")))
}

/// `gh api -i`'s output: the status line, which gh ends with `\n`, each
/// header, which it ends with `\r\n`, then an empty line, and the body
/// after it, which may hold empty lines and `HTTP/` of its own. Read line
/// by line from the top, so the first empty line after the status line
/// ends the head even with no headers between them; output with no empty
/// line is all head.
fn split_head(out: &[u8]) -> (String, &[u8]) {
    let mut at = 0;
    let mut lines = 0;
    while let Some(len) = out[at..].iter().position(|&b| b == b'\n') {
        let line = &out[at..at + len];
        let next = at + len + 1;
        if lines > 0 && (line.is_empty() || line == b"\r") {
            return (
                String::from_utf8_lossy(&out[..at]).into_owned(),
                &out[next..],
            );
        }
        lines += 1;
        at = next;
    }
    (String::from_utf8_lossy(out).into_owned(), &[])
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
        if is_rate_limit(&said) || body.as_ref().is_some_and(limited_type) {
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

/// Whether a GraphQL error is GitHub's rate limit by its type, whatever
/// its words.
fn limited_type(body: &Value) -> bool {
    body.get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|e| e.get("type").and_then(Value::as_str) == Some("RATE_LIMITED"))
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

/// GitHub's words for a secondary limit, which stops the token's every
/// call, whatever budget it pays from.
fn is_secondary(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("secondary rate limit") || text.contains("abuse detection")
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

    /// gh prints the head as `resp.Proto resp.Status` and `\n`, each
    /// header and `\r\n`, then `\r\n` (cli/cli `pkg/cmd/api`), so a reply
    /// with no headers starts `HTTP/2.0 200 OK\n\r\n`.
    #[test]
    fn only_the_head_is_taken_off_whatever_the_body_holds() {
        let text = |out: String, args: &[&str]| gh(Replay::ok(out)).text(args).unwrap();
        let diff = "diff --git a/x.http b/x.http\r\n--- a/x.http\r\n+++ b/x.http\r\n\
                    @@ -1 +1,3 @@\r\n+HTTP/1.1 200 OK\r\n+\r\n\r\n+body\r\n";
        let pulls = ["api", "repos/o/r/pulls/7", "-H", "Accept: x.diff"];
        let head =
            "HTTP/2.0 200 OK\nContent-Type: text/plain\r\nX-Ratelimit-Resource: core\r\n\r\n";
        assert_eq!(text(format!("{head}{diff}"), &pulls), diff);
        assert_eq!(
            text(format!("HTTP/2.0 200 OK\n\r\n{diff}"), &pulls),
            diff,
            "no headers"
        );
        let log = "HTTP/1.1 502 Bad Gateway, as a step printed it\r\n\r\n\
                   2026-12-06T00:00:01.0000000Z done\r\n";
        let logs = [
            "api",
            "--allow-escape-sequences",
            "repos/o/r/actions/jobs/1/logs",
        ];
        assert_eq!(text(format!("HTTP/2.0 200 OK\n\r\n{log}"), &logs), log);
        assert_eq!(text(format!("{head}{log}"), &logs), log);
        assert_eq!(
            text("HTTP/2.0 200 OK\n".to_owned(), &logs),
            "",
            "a head alone"
        );
        let said = "HTTP/ is in this PR's title\n\nand its body";
        assert_eq!(
            text(said.to_owned(), &["pr", "view", "7"]),
            said,
            "no head was asked for"
        );
    }

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + secs).unwrap()
    }

    /// The words a held call says, with `until` in local time.
    fn until(at: Timestamp) -> String {
        let local = at.to_zoned_datetime(jiff::tz::TimeZone::system());
        format!("waiting until {}", local.strftime("%H:%M"))
    }

    /// How many times gh was run.
    fn runs(replay: &Replay) -> usize {
        replay.args.lock().unwrap().len()
    }

    /// A REST refusal that names no wait: HTTP 429 with no hint.
    fn too_many() -> Replay {
        Replay::exit(
            Some(1),
            "HTTP/2.0 429 Too Many Requests\r\n\r\n",
            "gh: HTTP 429\n",
        )
    }

    #[test]
    fn a_retry_after_holds_every_call_until_it_passes() {
        crate::clock::set(at(0));
        let replay = Arc::new(Replay::exit(
            Some(1),
            "HTTP/2.0 403 Forbidden\r\nRetry-After: 120\r\n\r\n\
             {\"message\":\"You have exceeded a secondary rate limit.\"}",
            "gh: You have exceeded a secondary rate limit. (HTTP 403)\n",
        ));
        let gh = Gh::with(Box::new(replay.clone()));
        let refused = gh.rest("GET", "repos/o/r/pulls/7", None);
        assert!(
            matches!(&refused, Err(ForgeError::RateLimited(why))
                if why.contains("secondary rate limit") && why.contains(&until(at(120)))),
            "{refused:?}"
        );
        crate::clock::set(at(119));
        let held = gh.graphql("q", json!({}));
        assert!(
            matches!(&held, Err(ForgeError::RateLimited(why)) if why.contains(&until(at(120)))),
            "{held:?}"
        );
        assert_eq!(gh.text(&["pr", "ready", "7"]), held.map(|_| String::new()));
        assert_eq!(runs(&replay), 1, "a held call runs no gh");
        crate::clock::set(at(120));
        let _ = gh.rest("GET", "repos/o/r/pulls/7", None);
        assert_eq!(runs(&replay), 2, "gh runs once the wait is over");
    }

    #[test]
    fn graphqls_rate_limit_holds_until_its_reset() {
        crate::clock::set(at(0));
        let reset = at(1800).as_second();
        let replay = Arc::new(Replay::exit(
            Some(1),
            format!(
                "HTTP/2.0 200 OK\r\nX-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: {reset}\r\n\
                 X-Ratelimit-Resource: graphql\r\n\r\n\
                 {{\"errors\":[{{\"type\":\"RATE_LIMITED\",\"message\":\"API rate limit already exceeded for user ID 1.\"}}]}}"
            ),
            "gh: API rate limit already exceeded for user ID 1.\n",
        ));
        let gh = Gh::with(Box::new(replay.clone()));
        assert!(matches!(
            gh.graphql("q", json!({})),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(1800)))
        ));
        crate::clock::set(at(1799));
        assert!(gh.graphql("q", json!({})).is_err());
        assert_eq!(runs(&replay), 1, "held until the reset");
        crate::clock::set(at(1800));
        let _ = gh.graphql("q", json!({}));
        assert_eq!(runs(&replay), 2);
    }

    #[test]
    fn an_unnamed_wait_is_a_minute_doubled_on_a_repeat() {
        crate::clock::set(at(0));
        let replay = Arc::new(too_many());
        let gh = Gh::with(Box::new(replay.clone()));
        assert!(matches!(
            gh.rest("GET", "x", None),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(60)))
        ));
        crate::clock::set(at(59));
        let _ = gh.rest("GET", "x", None);
        assert_eq!(runs(&replay), 1);
        crate::clock::set(at(60));
        assert!(matches!(
            gh.rest("GET", "x", None),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(180)))
        ));
        assert_eq!(runs(&replay), 2);
        crate::clock::set(at(179));
        let _ = gh.rest("GET", "x", None);
        assert_eq!(runs(&replay), 2, "held 120 s the second time");
    }

    /// Answers each run with the next of its replies.
    struct Turns {
        replies: Mutex<std::collections::VecDeque<Replay>>,
    }

    impl Runner for Arc<Turns> {
        fn run(&self, _: &[&str], _: &[u8]) -> std::io::Result<Reply> {
            let next = self.replies.lock().unwrap().pop_front().expect("a reply");
            Ok(Reply {
                code: next.code,
                stdout: next.stdout,
                stderr: next.stderr,
            })
        }
    }

    /// A primary limit's refusal: nothing left on `budget`, which resets
    /// at `reset`.
    fn spent(budget: &str, reset: Timestamp) -> Replay {
        let head = format!(
            "X-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: {}\r\nX-Ratelimit-Resource: {budget}\r\n\r\n",
            reset.as_second()
        );
        let said = "API rate limit exceeded for user ID 1.";
        match budget {
            "graphql" => Replay::exit(
                Some(1),
                format!(
                    "HTTP/2.0 200 OK\n{head}{{\"errors\":[{{\"type\":\"RATE_LIMITED\",\"message\":\"{said}\"}}]}}"
                ),
                &format!("gh: {said}\n"),
            ),
            _ => Replay::exit(
                Some(1),
                format!("HTTP/2.0 403 Forbidden\n{head}{{\"message\":\"{said}\"}}"),
                &format!("gh: {said} (HTTP 403)\n"),
            ),
        }
    }

    /// A spent primary budget as GitHub may also send it: HTTP 429 with
    /// nothing left and a reset, no `Retry-After`.
    fn spent_429(budget: &str, reset: Timestamp) -> Replay {
        let said = "API rate limit exceeded for user ID 1.";
        Replay::exit(
            Some(1),
            format!(
                "HTTP/2.0 429 Too Many Requests\nX-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: {}\r\nX-Ratelimit-Resource: {budget}\r\n\r\n{{\"message\":\"{said}\"}}",
                reset.as_second()
            ),
            &format!("gh: {said} (HTTP 429)\n"),
        )
    }

    /// A 429 that names a spent budget waits for that budget's reset, and
    /// holds only it; a budget no run pays from, or a 429 naming none,
    /// holds every run.
    #[test]
    fn a_429_for_a_spent_budget_waits_for_its_reset() {
        crate::clock::set(at(0));
        let replies = turns([spent_429("core", at(1800)), graphql_ok()]);
        let gh = Gh::with(Box::new(replies.clone()));
        assert!(gh.rest("GET", "repos/o/r/pulls/7", None).is_err());
        crate::clock::set(at(1000));
        assert!(matches!(
            gh.rest("GET", "repos/o/r/pulls/7", None),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(1800)))
        ));
        assert_eq!(gh.graphql("q", json!({})), Ok(json!({"a": 1})));
        assert!(replies.replies.lock().unwrap().is_empty());

        crate::clock::set(at(0));
        let replies = turns([spent_429("search", at(1800))]);
        let gh = Gh::with(Box::new(replies.clone()));
        assert!(gh.rest("GET", "repos/o/r/pulls/7", None).is_err());
        crate::clock::set(at(30));
        assert!(matches!(
            gh.graphql("q", json!({})),
            Err(ForgeError::RateLimited(_))
        ));
        assert!(replies.replies.lock().unwrap().is_empty());
    }

    fn turns(replies: impl IntoIterator<Item = Replay>) -> Arc<Turns> {
        Arc::new(Turns {
            replies: Mutex::new(replies.into_iter().collect()),
        })
    }

    fn graphql_ok() -> Replay {
        Replay::ok("HTTP/2.0 200 OK\nX-Ratelimit-Resource: graphql\r\n\r\n{\"data\":{\"a\":1}}")
    }

    fn rest_ok() -> Replay {
        Replay::ok("HTTP/2.0 200 OK\nX-Ratelimit-Resource: core\r\n\r\n{}")
    }

    /// GitHub's REST and GraphQL limits are apart, so spending one leaves
    /// the other, writes included, to run.
    #[test]
    fn a_spent_budget_holds_only_the_calls_it_pays_for() {
        crate::clock::set(at(0));
        let replies = turns([spent("core", at(1800)), graphql_ok(), graphql_ok()]);
        let gh = Gh::with(Box::new(replies.clone()));
        assert!(matches!(
            gh.rest("GET", "repos/o/r/pulls/7", None),
            Err(ForgeError::RateLimited(_))
        ));
        crate::clock::set(at(60));
        assert!(gh.rest("PUT", "repos/o/r/pulls/7/merge", None).is_err());
        assert_eq!(gh.graphql("q", json!({})), Ok(json!({"a": 1})));
        assert_eq!(
            gh.graphql("mutation Reply { x }", json!({})),
            Ok(json!({"a": 1}))
        );
        assert!(replies.replies.lock().unwrap().is_empty());

        let replies = turns([spent("graphql", at(1800)), rest_ok(), rest_ok()]);
        let gh = Gh::with(Box::new(replies.clone()));
        assert!(gh.graphql("q", json!({})).is_err());
        assert!(matches!(
            gh.graphql("q", json!({})),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(1800)))
        ));
        assert_eq!(
            gh.rest("GET", "repos/o/r/actions/jobs/1", None),
            Ok(json!({}))
        );
        assert_eq!(
            gh.rest("POST", "repos/o/r/issues/7/comments", None),
            Ok(json!({}))
        );
        assert!(replies.replies.lock().unwrap().is_empty());
    }

    /// Each GraphQL request GitHub answered and didn't refuse counts its
    /// document's price toward the hour's spend, shared through the cache
    /// folder; REST requests and refusals count nothing.
    #[test]
    fn graphql_requests_count_their_price_toward_the_hours_spend() {
        crate::clock::set(at(0));
        let dir = tempfile::tempdir().unwrap();
        let replies = turns([
            graphql_ok(),
            graphql_ok(),
            rest_ok(),
            Replay::ok(""),
            spent("graphql", at(1800)),
        ]);
        let gh = Gh::charging(Box::new(replies.clone()), dir.path());
        gh.graphql("query RepoPrs($owner: String!) { x }", json!({}))
            .unwrap();
        gh.graphql("query Detail($owner: String!) { x }", json!({}))
            .unwrap();
        gh.rest("GET", "repos/o/r/pulls/7", None).unwrap();
        gh.text(&["pr", "ready", "7", "-R", "o/r"]).unwrap();
        assert!(gh.graphql("query Checks { x }", json!({})).is_err());
        assert!(replies.replies.lock().unwrap().is_empty());
        let spent = crate::forge::spend::Ledger::new(dir.path()).spent(at(0));
        assert_eq!(spent, 3 + 1 + 2, "RepoPrs, Detail and gh pr ready");
    }

    /// A reply under 200 left on either budget is kept to warn of, from
    /// the head already asked for; a reply with more lets it go.
    #[test]
    fn a_budget_running_low_is_kept_until_a_reply_shows_more() {
        let left = |budget: &str, remaining: u32| {
            Replay::ok(format!(
                "HTTP/2.0 200 OK\nX-Ratelimit-Remaining: {remaining}\r\nX-Ratelimit-Reset: {}\r\n\
                 X-Ratelimit-Resource: {budget}\r\n\r\n{{\"data\":{{\"a\":1}}}}",
                at(1800).as_second()
            ))
        };
        let replies = turns([
            left("graphql", 4000),
            left("core", 150),
            left("graphql", 120),
            left("core", 4999),
        ]);
        let gh = Gh::with(Box::new(replies));
        gh.graphql("q", json!({})).unwrap();
        assert_eq!(gh.running_low(), None);
        gh.rest("GET", "x", None).unwrap();
        let core = Low {
            budget: "core".into(),
            remaining: 150,
            reset: Some(at(1800)),
        };
        assert_eq!(gh.running_low(), Some(core));
        gh.graphql("q", json!({})).unwrap();
        assert_eq!(
            gh.running_low().map(|l| l.remaining),
            Some(120),
            "the lowest"
        );
        gh.rest("GET", "x", None).unwrap();
        assert_eq!(gh.running_low().map(|l| l.budget), Some("graphql".into()));
    }

    /// A clock behind GitHub's, or a long `Retry-After`, can't hold
    /// HemLock longer than GitHub's own window: an hour for a spent
    /// budget, 15 min for a secondary limit.
    #[test]
    fn no_hold_outlasts_githubs_window() {
        crate::clock::set(at(0));
        let gh = gh(spent("graphql", at(3 * 3600)));
        assert!(matches!(
            gh.graphql("q", json!({})),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(3600)))
        ));
        let gh = gh_with_retry_after(7200);
        assert!(matches!(
            gh.rest("GET", "x", None),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(900)))
        ));
    }

    fn gh_with_retry_after(secs: u64) -> Gh {
        gh(Replay::exit(
            Some(1),
            format!(
                "HTTP/2.0 403 Forbidden\nRetry-After: {secs}\r\n\r\n\
                 {{\"message\":\"You have exceeded a secondary rate limit.\"}}"
            ),
            "gh: You have exceeded a secondary rate limit. (HTTP 403)\n",
        ))
    }

    #[test]
    fn an_answer_after_the_hold_starts_the_doubling_over() {
        crate::clock::set(at(0));
        let ok = || Replay::ok("HTTP/2.0 200 OK\r\n\r\n{}");
        let turns = Arc::new(Turns {
            replies: Mutex::new([too_many(), too_many(), ok(), too_many()].into()),
        });
        let gh = Gh::with(Box::new(turns.clone()));
        let _ = gh.rest("GET", "x", None);
        crate::clock::set(at(60));
        let _ = gh.rest("GET", "x", None);
        crate::clock::set(at(180));
        assert_eq!(gh.rest("GET", "x", None), Ok(json!({})));
        assert!(matches!(
            gh.rest("GET", "x", None),
            Err(ForgeError::RateLimited(why)) if why.contains(&until(at(240)))
        ));
        assert!(turns.replies.lock().unwrap().is_empty());
    }

    /// GitHub keeps two GraphQL counters per token, each with its own
    /// reset, so one at 0 doesn't mean the next call fails.
    #[test]
    fn a_success_with_nothing_left_holds_nothing() {
        crate::clock::set(at(0));
        let replay = Arc::new(Replay::ok(format!(
            "HTTP/2.0 200 OK\r\nX-Ratelimit-Remaining: 0\r\nX-Ratelimit-Reset: {}\r\n\r\n\
             {{\"data\":{{\"viewer\":{{\"login\":\"me\"}}}}}}",
            at(1800).as_second()
        )));
        let gh = Gh::with(Box::new(replay.clone()));
        assert!(gh.graphql("q", json!({})).is_ok());
        assert!(gh.graphql("q", json!({})).is_ok());
        assert_eq!(runs(&replay), 2);
    }

    #[test]
    fn a_held_call_writes_no_record_line() {
        crate::clock::set(at(0));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.jsonl");
        let gh = Gh::recording(Box::new(Arc::new(too_many())), path.clone());
        let _ = gh.rest("GET", "x", None);
        let _ = gh.rest("GET", "x", None);
        let lines = std::fs::read_to_string(&path).unwrap();
        assert_eq!(lines.lines().count(), 1, "{lines}");
        let line: Value = serde_json::from_str(lines.trim()).unwrap();
        assert_eq!(line["status"], 429);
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

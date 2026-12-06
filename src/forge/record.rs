//! The request record: with `HEMLOCK_GH_RECORD` naming a file, each `gh`
//! run appends one JSON line saying when it ran, why, what it asked,
//! which of GitHub's budgets it drew on, what GitHub's counters said
//! after it and how it ended. Off unless the variable is set, so nothing
//! is written in normal use; a measuring script reads the file.

use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

thread_local! {
    static TRIGGER: Cell<&'static str> = const { Cell::new("screen") };
}

/// Names why the `gh` runs on this thread happen, for the record: a
/// screen's own fetch (the default), a read-ahead, a patch prefetch.
pub fn set_trigger(trigger: &'static str) {
    TRIGGER.with(|t| t.set(trigger));
}

pub fn trigger() -> &'static str {
    TRIGGER.with(Cell::get)
}

/// What one reply's head says about GitHub's counters.
#[derive(Debug, Default, PartialEq)]
pub struct Counters {
    pub status: Option<u16>,
    pub budget: Option<String>,
    pub used: Option<i64>,
    pub remaining: Option<i64>,
    pub reset: Option<i64>,
}

impl Counters {
    /// Reads `gh api -i`'s head: the status line, then the
    /// `x-ratelimit-*` headers.
    pub fn read(head: &str) -> Counters {
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
        };
        let number = |name: &str| header(name).and_then(|v| v.parse().ok());
        Counters {
            status: head
                .lines()
                .next()
                .and_then(|l| l.split(' ').nth(1))
                .and_then(|s| s.parse().ok()),
            budget: header("x-ratelimit-resource"),
            used: number("x-ratelimit-used"),
            remaining: number("x-ratelimit-remaining"),
            reset: number("x-ratelimit-reset"),
        }
    }
}

pub struct Record {
    path: PathBuf,
    /// Each budget's `used` and reset at this process's last reply, to
    /// say what the next one cost.
    last: Mutex<HashMap<String, (i64, i64)>>,
}

impl Record {
    pub fn new(path: PathBuf) -> Record {
        Record {
            path,
            last: Mutex::new(HashMap::new()),
        }
    }

    /// Appends one line. `cost` is how far `used` moved since this
    /// process's last reply on the same budget in the same window: the
    /// request's cost, plus whatever else spent on the token meanwhile.
    pub fn write(&self, what: &str, counters: &Counters, code: Option<i32>, ms: u128) {
        let cost = match (&counters.budget, counters.used, counters.reset) {
            (Some(budget), Some(used), Some(reset)) => {
                let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
                let before = last.insert(budget.clone(), (used, reset));
                before
                    .filter(|&(_, at)| at == reset)
                    .map(|(was, _)| used - was)
            }
            _ => None,
        };
        let line = json!({
            "t": jiff::Timestamp::now().to_string(),
            "pid": std::process::id(),
            "trigger": trigger(),
            "what": what,
            "budget": counters.budget,
            "cost": cost,
            "used": counters.used,
            "remaining": counters.remaining,
            "reset": counters.reset,
            "status": counters.status,
            "exit": code,
            "ms": ms as u64,
        });
        let mut text = line.to_string();
        text.push('\n');
        // One write of the whole line to a file opened for appending, so
        // two HemLocks recording to one file don't split each other's
        // lines. Made readable by the person alone: it names their repos
        // and PRs.
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
        {
            let _ = file.write_all(text.as_bytes());
        }
    }
}

/// What a `gh` run asked, short: `graphql Checks` by the document's
/// operation name, or the REST method and path.
pub fn what(args: &[&str], stdin: &[u8]) -> String {
    if args.get(1) == Some(&"graphql") || args.contains(&"graphql") {
        return format!("graphql {}", graphql_operation(stdin));
    }
    if args.first() != Some(&"api") {
        return args.join(" ");
    }
    let method = args
        .windows(2)
        .find(|w| w[0] == "-X")
        .map_or("GET", |w| w[1]);
    let path = args
        .iter()
        .skip(1)
        .zip(args.iter())
        .find(|(arg, before)| !arg.starts_with('-') && !["-X", "-H", "--input"].contains(before))
        .map_or("?", |(arg, _)| arg);
    let accept = args
        .windows(2)
        .find(|w| w[0] == "-H" && w[1].starts_with("Accept:"))
        .map(|w| format!(" ({})", w[1].rsplit('.').next().unwrap_or("")))
        .unwrap_or_default();
    let tagged = if args.iter().any(|a| a.starts_with("If-None-Match")) {
        " (if-none-match)"
    } else {
        ""
    };
    format!("{method} {path}{accept}{tagged}")
}

/// The operation name of the GraphQL document in a request body, `?` if
/// it has none.
pub fn graphql_operation(stdin: &[u8]) -> String {
    serde_json::from_slice::<Value>(stdin)
        .ok()
        .and_then(|body| body["query"].as_str().map(operation))
        .unwrap_or_else(|| "?".to_owned())
}

/// A document's operation name: `Checks` in `query Checks($owner: …`.
fn operation(query: &str) -> String {
    let rest = query
        .trim_start()
        .strip_prefix("query")
        .or_else(|| query.trim_start().strip_prefix("mutation"))
        .unwrap_or("");
    let name: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        "?".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_counters_from_the_head() {
        let head = "HTTP/2.0 304 Not Modified\nX-Ratelimit-Limit: 5000\r\n\
                    X-Ratelimit-Remaining: 4990\r\nX-Ratelimit-Reset: 1796561086\r\n\
                    X-Ratelimit-Resource: core\r\nX-Ratelimit-Used: 10";
        assert_eq!(
            Counters::read(head),
            Counters {
                status: Some(304),
                budget: Some("core".into()),
                used: Some(10),
                remaining: Some(4990),
                reset: Some(1796561086),
            }
        );
    }

    #[test]
    fn names_what_was_asked() {
        let body = br#"{"query":"\nquery Checks($owner: String!) { x }","variables":{}}"#;
        assert_eq!(
            what(&["api", "graphql", "--input", "-"], body),
            "graphql Checks"
        );
        assert_eq!(
            what(
                &[
                    "api",
                    "-i",
                    "repos/o/r/actions/jobs/1",
                    "-H",
                    "If-None-Match: \"x\""
                ],
                b""
            ),
            "GET repos/o/r/actions/jobs/1 (if-none-match)"
        );
        assert_eq!(
            what(
                &[
                    "api",
                    "repos/o/r/pulls/7",
                    "-H",
                    "Accept: application/vnd.github.diff"
                ],
                b""
            ),
            "GET repos/o/r/pulls/7 (diff)"
        );
        assert_eq!(
            what(
                &[
                    "api",
                    "-X",
                    "POST",
                    "repos/o/r/issues/7/comments",
                    "--input",
                    "-"
                ],
                b"{}"
            ),
            "POST repos/o/r/issues/7/comments"
        );
        assert_eq!(what(&["pr", "ready", "7"], b""), "pr ready 7");
    }

    #[test]
    fn costs_are_what_used_moved_in_one_window() {
        let dir = tempfile::tempdir().unwrap();
        let record = Record::new(dir.path().join("r.jsonl"));
        let at = |used, reset| Counters {
            status: Some(200),
            budget: Some("graphql".into()),
            used: Some(used),
            remaining: Some(5000 - used),
            reset: Some(reset),
        };
        record.write("graphql A", &at(10, 1), Some(0), 5);
        record.write("graphql B", &at(11, 1), Some(0), 5);
        record.write("graphql C", &at(3, 2), Some(0), 5);
        let lines: Vec<Value> = std::fs::read_to_string(&record.path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let costs: Vec<&Value> = lines.iter().map(|l| &l["cost"]).collect();
        assert_eq!(costs, [&Value::Null, &json!(1), &Value::Null]);
        assert_eq!(lines[1]["what"], "graphql B");
        assert_eq!(lines[1]["trigger"], "screen");
    }

    #[test]
    fn the_record_is_the_persons_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let record = Record::new(dir.path().join("r.jsonl"));
        record.write("graphql A", &Counters::default(), Some(0), 5);
        let mode = std::fs::metadata(&record.path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

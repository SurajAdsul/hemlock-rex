//! A PR's diff for the viewer: the patch, the head commit, full file
//! contents by blob id, and posting review comments.

use super::gh::Gh;
use super::item_vars;
use crate::forge::{Anchor, DiffSide, ForgeError, ItemRef, PrPatch, RepoId};
use serde_json::{Value, json};

/// Blobs per GraphQL call. Two whole files from cli/cli cost 1 point in
/// 0.5 s (measured 2026-12-05); the calls for a large PR run at once.
const BLOBS_PER_CALL: usize = 50;

const HEAD: &str = "
query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) { pullRequest(number: $number) { headRefOid headRefName } }
}";

/// `gh pr diff` and the head commit, asked at once. A push landing between
/// the two answers would pair a patch with the next head; GitHub then
/// refuses a comment on a line that moved, and a reload pairs them again.
pub fn patch(gh: &Gh, pr: &ItemRef) -> Result<PrPatch, ForgeError> {
    let (repo, number) = (pr.repo.to_string(), pr.number.to_string());
    let (diff, head) = std::thread::scope(|s| {
        let diff = s.spawn(|| gh.text(&["pr", "diff", &number, "-R", &repo, "--color", "never"]));
        let head = gh.graphql(HEAD, item_vars(pr));
        (diff.join().expect("gh pr diff doesn't panic"), head)
    });
    let head = head?;
    let field = |name: &str| {
        head["repository"]["pullRequest"][name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ForgeError::Failed(format!("GitHub has no pull request {pr}")))
    };
    Ok(PrPatch {
        head: field("headRefOid")?,
        branch: field("headRefName")?,
        diff: diff?,
    })
}

pub fn blobs(
    gh: &Gh,
    repo: &RepoId,
    ids: &[&str],
    max_bytes: u64,
) -> Result<Vec<Option<String>>, ForgeError> {
    let chunks: Vec<Result<Vec<Option<String>>, ForgeError>> = std::thread::scope(|s| {
        let calls: Vec<_> = ids
            .chunks(BLOBS_PER_CALL)
            .map(|chunk| s.spawn(move || blob_call(gh, repo, chunk, max_bytes)))
            .collect();
        calls
            .into_iter()
            .map(|call| call.join().expect("a blob call doesn't panic"))
            .collect()
    });
    let mut texts = Vec::with_capacity(ids.len());
    for chunk in chunks {
        texts.extend(chunk?);
    }
    Ok(texts)
}

/// One aliased `object(expression:)` per id, the ids passed as variables.
fn blob_call(
    gh: &Gh,
    repo: &RepoId,
    ids: &[&str],
    max_bytes: u64,
) -> Result<Vec<Option<String>>, ForgeError> {
    let mut params = String::from("$owner: String!, $name: String!");
    let mut fields = String::new();
    let mut vars = json!({ "owner": repo.owner(), "name": repo.name() });
    for (n, id) in ids.iter().enumerate() {
        params.push_str(&format!(", $e{n}: String!"));
        fields.push_str(&format!(
            "    b{n}: object(expression: $e{n}) {{ ... on Blob {{ byteSize isBinary isTruncated text }} }}\n"
        ));
        vars[format!("e{n}")] = json!(id);
    }
    let query = format!(
        "query({params}) {{\n  repository(owner: $owner, name: $name) {{\n{fields}  }}\n}}"
    );
    let data = gh.graphql(&query, vars)?;
    let repository = &data["repository"];
    Ok((0..ids.len())
        .map(|n| blob_text(&repository[format!("b{n}")], max_bytes))
        .collect())
}

fn blob_text(blob: &Value, max_bytes: u64) -> Option<String> {
    let whole = blob["isBinary"] == json!(false) && blob["isTruncated"] == json!(false);
    let small = blob["byteSize"]
        .as_u64()
        .is_some_and(|size| size <= max_bytes);
    if whole && small {
        blob["text"].as_str().map(str::to_owned)
    } else {
        None
    }
}

pub fn post_comment(gh: &Gh, pr: &ItemRef, at: &Anchor, body: &str) -> Result<String, ForgeError> {
    let (repo, n) = (&pr.repo, pr.number);
    let (path, request) = match at {
        Anchor::Line {
            commit,
            path,
            start_side,
            start,
            side,
            end,
        } => {
            let github = |side: &DiffSide| match side {
                DiffSide::Old => "LEFT",
                DiffSide::New => "RIGHT",
            };
            let mut request = json!({
                "body": body, "commit_id": commit, "path": path, "line": end, "side": github(side),
            });
            if (start_side, start) != (side, end) {
                request["start_line"] = json!(start);
                request["start_side"] = json!(github(start_side));
            }
            (format!("repos/{repo}/pulls/{n}/comments"), request)
        }
        Anchor::File { commit, path } => (
            format!("repos/{repo}/pulls/{n}/comments"),
            json!({ "body": body, "commit_id": commit, "path": path, "subject_type": "file" }),
        ),
        Anchor::Pr => (
            format!("repos/{repo}/issues/{n}/comments"),
            json!({ "body": body }),
        ),
    };
    let reply = gh.rest("POST", &path, Some(&request))?;
    reply["html_url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ForgeError::Failed("GitHub's reply has no link to the comment".into()))
}

#[cfg(test)]
mod tests {
    use super::super::GitHub;
    use super::super::gh::{Gh, Reply, Runner};
    use super::*;
    use crate::forge::Forge;
    use std::sync::Mutex;

    /// Answers `gh pr diff` with a patch and GraphQL with `graphql`'s
    /// reply to the request body; REST calls get `rest`. Keeps every call.
    struct Fake {
        graphql: fn(&Value) -> Value,
        rest: Value,
        calls: Mutex<Vec<(Vec<String>, Value)>>,
    }

    impl Runner for std::sync::Arc<Fake> {
        fn run(&self, args: &[&str], stdin: &[u8]) -> std::io::Result<Reply> {
            let body: Value = serde_json::from_slice(stdin).unwrap_or(Value::Null);
            self.calls
                .lock()
                .unwrap()
                .push((args.iter().map(|a| a.to_string()).collect(), body.clone()));
            let stdout = match args {
                ["pr", "diff", ..] => "diff --git a/x b/x\n".to_owned(),
                ["api", "graphql", ..] => json!({ "data": (self.graphql)(&body) }).to_string(),
                _ => self.rest.to_string(),
            };
            Ok(Reply {
                code: Some(0),
                stdout: stdout.into_bytes(),
                stderr: String::new(),
            })
        }
    }

    fn github(graphql: fn(&Value) -> Value, rest: Value) -> (GitHub, std::sync::Arc<Fake>) {
        let fake = std::sync::Arc::new(Fake {
            graphql,
            rest,
            calls: Mutex::new(Vec::new()),
        });
        (GitHub::with(Gh::with(Box::new(fake.clone()))), fake)
    }

    fn pr() -> ItemRef {
        ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        }
    }

    #[test]
    fn the_patch_comes_with_its_head_commit_and_branch() {
        let (github, fake) = github(
            |_| json!({"repository": {"pullRequest": {"headRefOid": "abc123", "headRefName": "fix"}}}),
            Value::Null,
        );
        let patch = github.patch(&pr()).unwrap();
        assert_eq!(patch.diff, "diff --git a/x b/x\n");
        assert_eq!(
            (patch.head.as_str(), patch.branch.as_str()),
            ("abc123", "fix")
        );
        let calls = fake.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(args, _)| args == &["pr", "diff", "7", "-R", "o/r", "--color", "never"])
        );
    }

    #[test]
    fn blobs_come_in_batches_with_caps_and_gaps() {
        fn reply(body: &Value) -> Value {
            let vars = body["variables"].as_object().unwrap();
            let mut repo = serde_json::Map::new();
            for (name, id) in vars.iter().filter(|(k, _)| k.starts_with('e')) {
                let n = &name[1..];
                let blob = match id.as_str().unwrap() {
                    "missing" => Value::Null,
                    "bin" => {
                        json!({"byteSize": 3, "isBinary": true, "isTruncated": false, "text": null})
                    }
                    "big" => {
                        json!({"byteSize": 99, "isBinary": false, "isTruncated": false, "text": "x"})
                    }
                    id => {
                        json!({"byteSize": 5, "isBinary": false, "isTruncated": false, "text": format!("t {id}")})
                    }
                };
                repo.insert(format!("b{n}"), blob);
            }
            json!({ "repository": repo })
        }
        let (github, fake) = github(reply, Value::Null);
        let mut ids: Vec<String> = (0..120).map(|n| format!("id{n}")).collect();
        ids[3] = "missing".into();
        ids[60] = "bin".into();
        ids[119] = "big".into();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let texts = github.blobs(&"o/r".parse().unwrap(), &refs, 10).unwrap();
        assert_eq!(texts.len(), 120);
        assert_eq!(texts[0].as_deref(), Some("t id0"));
        assert_eq!(texts[118].as_deref(), Some("t id118"));
        assert_eq!((&texts[3], &texts[60], &texts[119]), (&None, &None, &None));
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 3, "50 blobs a call");
        let query = calls[0].1["query"].as_str().unwrap();
        assert!(query.contains("b0: object(expression: $e0)"), "{query}");
        assert_eq!(calls[0].1["variables"]["owner"], "o");
    }

    #[test]
    fn each_anchor_posts_where_github_wants_it() {
        let url = json!({"html_url": "https://github.com/o/r/pull/7#discussion_r1"});
        let line = |start, end, side| Anchor::Line {
            commit: "abc".into(),
            path: "src/app.rs".into(),
            start_side: side,
            start,
            side,
            end,
        };
        let cases = [
            (
                line(10, 10, DiffSide::New),
                "repos/o/r/pulls/7/comments",
                json!({"body": "b", "commit_id": "abc", "path": "src/app.rs", "line": 10, "side": "RIGHT"}),
            ),
            (
                line(3, 5, DiffSide::Old),
                "repos/o/r/pulls/7/comments",
                json!({"body": "b", "commit_id": "abc", "path": "src/app.rs", "line": 5, "side": "LEFT",
                       "start_line": 3, "start_side": "LEFT"}),
            ),
            (
                Anchor::Line {
                    commit: "abc".into(),
                    path: "src/app.rs".into(),
                    start_side: DiffSide::Old,
                    start: 7,
                    side: DiffSide::New,
                    end: 4,
                },
                "repos/o/r/pulls/7/comments",
                json!({"body": "b", "commit_id": "abc", "path": "src/app.rs", "line": 4, "side": "RIGHT",
                       "start_line": 7, "start_side": "LEFT"}),
            ),
            (
                Anchor::File {
                    commit: "abc".into(),
                    path: "src/app.rs".into(),
                },
                "repos/o/r/pulls/7/comments",
                json!({"body": "b", "commit_id": "abc", "path": "src/app.rs", "subject_type": "file"}),
            ),
            (
                Anchor::Pr,
                "repos/o/r/issues/7/comments",
                json!({"body": "b"}),
            ),
        ];
        for (anchor, path, sent) in cases {
            let (github, fake) = github(|_| Value::Null, url.clone());
            assert_eq!(
                github.post_comment(&pr(), &anchor, "b").unwrap(),
                "https://github.com/o/r/pull/7#discussion_r1"
            );
            let calls = fake.calls.lock().unwrap();
            assert_eq!(
                calls[0].0,
                ["api", "-X", "POST", path, "--input", "-"],
                "{anchor:?}"
            );
            assert_eq!(calls[0].1, sent, "{anchor:?}");
        }
    }
}

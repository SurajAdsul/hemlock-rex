//! A PR's diff for the viewer: the patch, the head commit, full file
//! contents by blob id, and posting review comments.

use super::gh::Gh;
use super::item_vars;
use crate::forge::{Anchor, Blob, DiffSide, ForgeError, HeadRef, ItemRef, OpenPr, PrHead, RepoId};
use serde_json::{Value, json};

/// Blobs per GraphQL call. Two whole files from cli/cli cost 1 point in
/// 0.5 s (measured 2026-12-05); the calls for a large PR run at once.
const BLOBS_PER_CALL: usize = 50;

pub(super) const HEAD: &str = "
query Head($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) { pullRequest(number: $number) { headRefOid headRefName baseRefName } }
}";

/// The PR's diff, in one REST call: `gh pr diff` makes two, a GraphQL
/// lookup and then this. The head is read apart from it (`head`), so the
/// caller can read it before and after.
pub fn diff(gh: &Gh, pr: &ItemRef) -> Result<String, ForgeError> {
    let path = format!("repos/{}/pulls/{}", pr.repo, pr.number);
    gh.text(&["api", &path, "-H", "Accept: application/vnd.github.diff"])
}

pub fn head(gh: &Gh, pr: &ItemRef) -> Result<PrHead, ForgeError> {
    let data = gh.graphql(HEAD, item_vars(pr))?;
    let field = |name: &str| {
        data["repository"]["pullRequest"][name]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ForgeError::Failed(format!("GitHub has no pull request {pr}")))
    };
    Ok(PrHead {
        oid: field("headRefOid")?,
        branch: field("headRefName")?,
        base: field("baseRefName")?,
    })
}

/// The open PR in `repo` from the branch `head` names, in one REST call,
/// which costs no GraphQL points.
pub fn branch_pr(gh: &Gh, repo: &RepoId, head: &HeadRef) -> Result<Option<OpenPr>, ForgeError> {
    let path = format!("repos/{repo}/pulls");
    let branch = &head.branch;
    let head = format!("head={head}");
    let text = gh.text(&[
        "api",
        "-X",
        "GET",
        &path,
        "-f",
        &head,
        "-f",
        "state=open",
        "-F",
        "per_page=1",
    ])?;
    let reply: Value = serde_json::from_str(&text)
        .map_err(|e| ForgeError::Failed(format!("gh printed something other than JSON: {e}")))?;
    let Some(pr) = reply.as_array().and_then(|prs| prs.first()) else {
        return Ok(None);
    };
    let field = |value: &Value, what: &str| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ForgeError::Failed(format!("GitHub's PR for {branch} has no {what}")))
    };
    let number = pr["number"]
        .as_u64()
        .ok_or_else(|| ForgeError::Failed(format!("GitHub's PR for {branch} has no number")))?;
    Ok(Some(OpenPr {
        item: ItemRef {
            repo: repo.clone(),
            number,
        },
        head: PrHead {
            oid: field(&pr["head"]["sha"], "head")?,
            branch: field(&pr["head"]["ref"], "head")?,
            base: field(&pr["base"]["ref"], "base")?,
        },
        title: field(&pr["title"], "title")?,
    }))
}

pub fn blobs(
    gh: &Gh,
    repo: &RepoId,
    ids: &[&str],
    max_bytes: u64,
) -> Result<Vec<Option<Blob>>, ForgeError> {
    let trigger = crate::forge::record::trigger();
    let chunks: Vec<Result<Vec<Option<Blob>>, ForgeError>> = std::thread::scope(|s| {
        let calls: Vec<_> = ids
            .chunks(BLOBS_PER_CALL)
            .map(|chunk| {
                s.spawn(move || {
                    crate::forge::record::set_trigger(trigger);
                    blob_call(gh, repo, chunk, max_bytes)
                })
            })
            .collect();
        calls
            .into_iter()
            .map(|call| call.join().expect("a blob call doesn't panic"))
            .collect()
    });
    let mut found = Vec::with_capacity(ids.len());
    for chunk in chunks {
        found.extend(chunk?);
    }
    Ok(found)
}

/// One aliased `object(expression:)` per id, the ids passed as variables.
fn blob_call(
    gh: &Gh,
    repo: &RepoId,
    ids: &[&str],
    max_bytes: u64,
) -> Result<Vec<Option<Blob>>, ForgeError> {
    let mut params = String::from("$owner: String!, $name: String!");
    let mut fields = String::new();
    let mut vars = json!({ "owner": repo.owner(), "name": repo.name() });
    for (n, id) in ids.iter().enumerate() {
        params.push_str(&format!(", $e{n}: String!"));
        fields.push_str(&format!(
            "    b{n}: object(expression: $e{n}) {{ ... on Blob {{ oid byteSize isBinary isTruncated text }} }}\n"
        ));
        vars[format!("e{n}")] = json!(id);
    }
    let query = format!(
        "query Blobs({params}) {{\n  repository(owner: $owner, name: $name) {{\n{fields}  }}\n}}"
    );
    let data = gh.graphql(&query, vars)?;
    let repository = &data["repository"];
    Ok((0..ids.len())
        .map(|n| blob(&repository[format!("b{n}")], max_bytes))
        .collect())
}

/// The blob GitHub answered with. Its text is `None` only when GitHub
/// says it can't be shown (binary, truncated, or over `max_bytes`), which
/// the caller may keep; an answer that says neither is no blob at all.
fn blob(blob: &Value, max_bytes: u64) -> Option<Blob> {
    let oid = blob["oid"].as_str()?.to_owned();
    let unshowable = blob["isBinary"] == json!(true)
        || blob["isTruncated"] == json!(true)
        || blob["byteSize"]
            .as_u64()
            .is_some_and(|size| size > max_bytes);
    let text = match blob["text"].as_str() {
        _ if unshowable => None,
        Some(text) if blob["isBinary"] == json!(false) && blob["isTruncated"] == json!(false) => {
            Some(text.to_owned())
        }
        _ => return None,
    };
    Some(Blob { oid, text })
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
                ["api", "-i", _, "-H", "Accept: application/vnd.github.diff"] => {
                    "diff --git a/x b/x\n".to_owned()
                }
                ["api", "-i", "graphql", ..] => {
                    json!({ "data": (self.graphql)(&body) }).to_string()
                }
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
    fn the_diff_is_one_rest_call_and_the_head_another() {
        let (github, fake) = github(
            |_| json!({"repository": {"pullRequest": {"headRefOid": "abc123", "headRefName": "fix", "baseRefName": "main"}}}),
            Value::Null,
        );
        assert_eq!(github.diff(&pr()).unwrap(), "diff --git a/x b/x\n");
        assert_eq!(
            github.head(&pr()).unwrap(),
            PrHead {
                oid: "abc123".into(),
                branch: "fix".into(),
                base: "main".into(),
            }
        );
        let calls = fake.calls.lock().unwrap();
        assert_eq!(
            calls[0].0,
            [
                "api",
                "-i",
                "repos/o/r/pulls/7",
                "-H",
                "Accept: application/vnd.github.diff"
            ]
        );
        assert_eq!(calls[1].0, ["api", "-i", "graphql", "--input", "-"]);
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn a_branchs_open_pr_is_one_rest_call_filtered_by_its_head() {
        let reply = json!([{
            "number": 7,
            "title": "Tidy app.rs",
            "head": {"sha": "abc123", "ref": "feat/x", "repo": {"owner": {"login": "me"}}},
            "base": {"ref": "main"},
        }]);
        let (one, fake) = github(|_| Value::Null, reply);
        let repo: RepoId = "o/r".parse().unwrap();
        let head = |branch: &str| HeadRef {
            owner: "me".into(),
            branch: branch.into(),
        };
        assert_eq!(
            one.branch_pr(&repo, &head("feat/x")).unwrap(),
            Some(OpenPr {
                item: pr(),
                head: PrHead {
                    oid: "abc123".into(),
                    branch: "feat/x".into(),
                    base: "main".into(),
                },
                title: "Tidy app.rs".into(),
            })
        );
        let calls = fake.calls.lock().unwrap();
        assert_eq!(
            calls[0].0,
            [
                "api",
                "-i",
                "-X",
                "GET",
                "repos/o/r/pulls",
                "-f",
                "head=me:feat/x",
                "-f",
                "state=open",
                "-F",
                "per_page=1"
            ]
        );
        assert_eq!(calls.len(), 1);
        drop(calls);

        let (none, _) = github(|_| Value::Null, json!([]));
        assert_eq!(none.branch_pr(&repo, &head("lonely")).unwrap(), None);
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
                    "unsaid" => {
                        json!({"oid": "unsaid-full", "byteSize": 3, "isBinary": null, "isTruncated": false, "text": null})
                    }
                    "textless" => {
                        json!({"oid": "textless-full", "byteSize": 3, "isBinary": false, "isTruncated": false, "text": null})
                    }
                    "bin" => {
                        json!({"oid": "bin-full", "byteSize": 3, "isBinary": true, "isTruncated": false, "text": null})
                    }
                    "big" => {
                        json!({"oid": "big-full", "byteSize": 99, "isBinary": false, "isTruncated": false, "text": "x"})
                    }
                    id => {
                        json!({"oid": format!("{id}-full"), "byteSize": 5, "isBinary": false, "isTruncated": false, "text": format!("t {id}")})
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
        ids[5] = "unsaid".into();
        ids[6] = "textless".into();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let found = github.blobs(&"o/r".parse().unwrap(), &refs, 10).unwrap();
        assert_eq!(found.len(), 120);
        let blob = |oid: &str, text: Option<&str>| {
            Some(Blob {
                oid: oid.into(),
                text: text.map(str::to_owned),
            })
        };
        assert_eq!(found[0], blob("id0-full", Some("t id0")));
        assert_eq!(found[118], blob("id118-full", Some("t id118")));
        assert_eq!(found[3], None, "no such object");
        assert_eq!(found[60], blob("bin-full", None), "binary");
        assert_eq!(found[119], blob("big-full", None), "over the cap");
        assert_eq!(found[5], None, "not said to be binary: not a blob to keep");
        assert_eq!(found[6], None, "a text blob with no text");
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
                ["api", "-i", "-X", "POST", path, "--input", "-"],
                "{anchor:?}"
            );
            assert_eq!(calls[0].1, sent, "{anchor:?}");
        }
    }
}

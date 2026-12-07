//! Review comments and viewed marks, kept per diff across runs in
//! `<state>/comments/<key-hash>.json`. The key is the repo's common dir
//! plus the source, so `hl diff --staged` and `hl diff` keep separate notes,
//! and every worktree of a repo shares them.

use super::patch::{Kind, fnv1a};
use crate::paths::write_atomic;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Old,
    New,
}

/// A line of a file, numbered on one side of the diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineNo {
    pub side: Side,
    pub no: u32,
}

/// What a comment is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TargetJson", into = "TargetJson")]
pub enum Target {
    /// Lines `start..=end` of a file, as GitHub counts them; lines from a
    /// removed one to an added one start on the old side and end on the
    /// new.
    Line {
        file: String,
        start: LineNo,
        end: LineNo,
    },
    /// A note on a whole file.
    File { file: String },
    /// A note on the whole change.
    Change,
}

/// `Target` as saved and as `hl comments --json` prints it: `end` on
/// `side`, and `start` on `start_side` when that differs.
#[derive(Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "lowercase")]
enum TargetJson {
    Line {
        file: String,
        side: Side,
        start: u32,
        end: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_side: Option<Side>,
    },
    File {
        file: String,
    },
    Change,
}

impl From<TargetJson> for Target {
    fn from(json: TargetJson) -> Target {
        match json {
            TargetJson::Line {
                file,
                side,
                start,
                end,
                start_side,
            } => Target::Line {
                file,
                start: LineNo {
                    side: start_side.unwrap_or(side),
                    no: start,
                },
                end: LineNo { side, no: end },
            },
            TargetJson::File { file } => Target::File { file },
            TargetJson::Change => Target::Change,
        }
    }
}

impl From<Target> for TargetJson {
    fn from(target: Target) -> TargetJson {
        match target {
            Target::Line { file, start, end } => TargetJson::Line {
                file,
                side: end.side,
                start: start.no,
                end: end.no,
                start_side: (start.side != end.side).then_some(start.side),
            },
            Target::File { file } => TargetJson::File { file },
            Target::Change => TargetJson::Change,
        }
    }
}

/// `app.rs:12-14`, `app.rs:12 (old)` or, from a removed line to an added
/// one, `app.rs:12 (old)-15`.
pub fn place(file: &str, start: LineNo, end: LineNo) -> String {
    let old = |line: LineNo| if line.side == Side::Old { " (old)" } else { "" };
    if start == end {
        format!("{file}:{}{}", start.no, old(end))
    } else if start.side == end.side {
        format!("{file}:{}-{}{}", start.no, end.no, old(end))
    } else {
        format!("{file}:{}{}-{}{}", start.no, old(start), end.no, old(end))
    }
}

/// A comment's id: 128 random bits, so viewers of one diff, in any
/// process, never give two comments the same id without asking each other.
/// Saved as 32 hex digits. Ids saved as numbers, from before ids were
/// random, load as themselves, so those reviews still merge and post.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommentId(u128);

impl CommentId {
    fn random() -> CommentId {
        let mut bytes = [0; 16];
        match getrandom::fill(&mut bytes) {
            Ok(()) => CommentId(u128::from_le_bytes(bytes)),
            // No random source (an odd sandbox): the time, this process
            // and a count still keep viewers' ids apart.
            Err(_) => {
                static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as u64);
                let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                CommentId(
                    u128::from(nanos)
                        | u128::from(std::process::id()) << 64
                        | u128::from(count) << 96,
                )
            }
        }
    }
}

impl std::fmt::Display for CommentId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl Serialize for CommentId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CommentId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<CommentId, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Hex(String),
            Millis(u64),
        }
        match Saved::deserialize(deserializer)? {
            Saved::Millis(ms) => Ok(CommentId(ms.into())),
            Saved::Hex(hex) if hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                u128::from_str_radix(&hex, 16)
                    .map(CommentId)
                    .map_err(serde::de::Error::custom)
            }
            Saved::Hex(hex) => Err(serde::de::Error::custom(format!(
                "comment id {hex:?} isn't 32 hex digits"
            ))),
        }
    }
}

/// What happened to a comment after it was written. An ask is a comment
/// sent to an agent, so asks and comments share one list and one dot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StateJson", into = "StateJson")]
pub enum State {
    /// Saved here only.
    Draft,
    /// Sent to an agent.
    Agent,
    /// Posted to the forge, at this URL.
    Posted(String),
}

impl State {
    /// How far the comment has gone: a draft, then sent to an agent, then
    /// posted. A comment never goes back.
    fn rank(&self) -> u8 {
        match self {
            State::Draft => 0,
            State::Agent => 1,
            State::Posted(_) => 2,
        }
    }

    /// What the comments list says.
    pub fn label(&self) -> &'static str {
        match self {
            State::Draft => "draft",
            State::Agent => "sent to agent",
            State::Posted(_) => "posted",
        }
    }
}

/// `State` as saved: `"state"`, and the URL in `"posted"` once posted.
/// Files from before asks were saved have no `"state"`: a URL makes them
/// posted, its lack a draft.
#[derive(Serialize, Deserialize)]
struct StateJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<StateName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    posted: Option<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StateName {
    Draft,
    Agent,
    Posted,
}

impl From<StateJson> for State {
    fn from(json: StateJson) -> State {
        match (json.state, json.posted) {
            (_, Some(url)) => State::Posted(url),
            (Some(StateName::Agent), None) => State::Agent,
            _ => State::Draft,
        }
    }
}

impl From<State> for StateJson {
    fn from(state: State) -> StateJson {
        let (name, posted) = match state {
            State::Draft => (StateName::Draft, None),
            State::Agent => (StateName::Agent, None),
            State::Posted(url) => (StateName::Posted, Some(url)),
        };
        StateJson {
            state: Some(name),
            posted,
        }
    }
}

/// A line a comment is on, numbered on one side, as the diff showed it:
/// unchanged, removed or added.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Quoted {
    pub side: Side,
    pub no: u32,
    pub text: String,
    /// For showing the line only: one diff may show a line as unchanged
    /// that another shows as added (a local diff of a branch whose PR has
    /// it), and it's the same code.
    #[serde(default, skip_serializing_if = "is_context")]
    pub kind: Kind,
}

/// Two lines are the same code when their side, number and text are.
impl PartialEq for Quoted {
    fn eq(&self, other: &Quoted) -> bool {
        (self.side, self.no, &self.text) == (other.side, other.no, &other.text)
    }
}

impl Eq for Quoted {}

fn is_context(kind: &Kind) -> bool {
    *kind == Kind::Context
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: CommentId,
    #[serde(flatten)]
    pub target: Target,
    pub body: String,
    pub created: jiff::Timestamp,
    #[serde(flatten)]
    pub state: State,
    /// A line comment's lines as the diff showed them when it was written,
    /// so a comment whose code has since moved or changed is told apart
    /// from one still on it. `None` for notes, for lines outside every
    /// hunk, and for comments saved before lines were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<Quoted>>,
}

/// One diff's comments and viewed marks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub key: String,
    #[serde(default)]
    pub comments: Vec<Comment>,
    /// Path to the fingerprint of the file when it was marked viewed; a
    /// file that changed since isn't viewed any more.
    #[serde(default)]
    pub viewed: BTreeMap<String, u64>,
    /// The comments and marks as last read or saved. Another viewer of the
    /// same diff may save too, so a save keeps what changed on disk since,
    /// except where this viewer changed it: a comment it had then and
    /// lacks now was deleted here.
    #[serde(skip)]
    synced: Synced,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Synced {
    comments: BTreeMap<CommentId, Comment>,
    viewed: BTreeMap<String, u64>,
}

impl Synced {
    fn of(review: &Review) -> Synced {
        Synced {
            comments: by_id(review.comments.clone()),
            viewed: review.viewed.clone(),
        }
    }
}

fn by_id(comments: Vec<Comment>) -> BTreeMap<CommentId, Comment> {
    comments.into_iter().map(|c| (c.id, c)).collect()
}

/// Each key's value as `mine` has it where it changed since `base`, else
/// as `theirs` has it; a missing value is a deletion.
fn merge<K: Ord + Clone, V: PartialEq>(
    base: &BTreeMap<K, V>,
    mut mine: BTreeMap<K, V>,
    mut theirs: BTreeMap<K, V>,
) -> BTreeMap<K, V> {
    let keys: BTreeSet<K> = mine.keys().chain(theirs.keys()).cloned().collect();
    keys.into_iter()
        .filter_map(|key| {
            let value = if mine.get(&key) != base.get(&key) {
                mine.remove(&key)
            } else {
                theirs.remove(&key)
            };
            Some((key, value?))
        })
        .collect()
}

impl Comment {
    /// The comment's URL once posted to the forge.
    pub fn posted(&self) -> Option<&str> {
        match &self.state {
            State::Posted(url) => Some(url),
            _ => None,
        }
    }

    pub fn file(&self) -> Option<&str> {
        match &self.target {
            Target::Line { file, .. } | Target::File { file } => Some(file),
            Target::Change => None,
        }
    }

    /// `app.rs:12-14`, `app.rs` or `whole change`.
    pub fn place(&self) -> String {
        self.target.place()
    }
}

impl Target {
    /// `app.rs:12-14`, `app.rs` or `whole change`.
    pub fn place(&self) -> String {
        match self {
            Target::Line { file, start, end } => place(file, *start, *end),
            Target::File { file } => file.clone(),
            Target::Change => "whole change".to_owned(),
        }
    }
}

/// `<state>/comments`.
pub fn dir(state: &Path) -> PathBuf {
    state.join("comments")
}

fn path(state: &Path, key: &str) -> PathBuf {
    dir(state).join(format!("{:016x}.json", fnv1a(key.as_bytes())))
}

impl Review {
    /// The review saved for `key`, or an empty one.
    pub fn load(state: &Path, key: &str) -> Result<Review> {
        let file = path(state, key);
        let mut review: Review = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Review {
                key: key.to_owned(),
                ..Review::default()
            },
            Err(e) => return Err(e).with_context(|| format!("reading {}", file.display())),
        };
        review.synced = Synced::of(&review);
        Ok(review)
    }

    /// Saves this review merged with what's saved now, and takes in what
    /// another viewer saved since. Until the write lands, what was just
    /// read counts as synced, so a failed save keeps every change of this
    /// viewer's for the next one. A comment kept from either side keeps the
    /// furthest state either gave it, so an edit here doesn't undo a send
    /// recorded meanwhile.
    pub fn save(&mut self, state: &Path) -> Result<()> {
        let saved = Review::load(state, &self.key)?;
        let base = std::mem::replace(&mut self.synced, saved.synced);
        let comments = std::mem::take(&mut self.comments);
        // Comments made at one instant keep the order they were listed in.
        let mut listed = HashMap::new();
        let mut furthest: HashMap<CommentId, State> = HashMap::new();
        for (at, c) in comments.iter().chain(&saved.comments).enumerate() {
            listed.entry(c.id).or_insert(at);
            let kept = furthest.entry(c.id).or_insert_with(|| c.state.clone());
            if c.state.rank() > kept.rank() {
                *kept = c.state.clone();
            }
        }
        self.comments = merge(&base.comments, by_id(comments), by_id(saved.comments))
            .into_values()
            .map(|mut c| {
                if let Some(state) = furthest.remove(&c.id) {
                    c.state = state;
                }
                c
            })
            .collect();
        self.comments
            .sort_by_key(|c| (c.created, listed.get(&c.id).copied().unwrap_or(usize::MAX)));
        self.viewed = merge(&base.viewed, std::mem::take(&mut self.viewed), saved.viewed);
        let file = path(state, &self.key);
        if self.comments.is_empty() && self.viewed.is_empty() {
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("removing {}", file.display()));
                }
                _ => {}
            }
        } else {
            let mut json = serde_json::to_vec_pretty(self)?;
            json.push(b'\n');
            write_atomic(&file, &json)?;
        }
        self.synced = Synced::of(self);
        Ok(())
    }

    /// Adds a comment on `lines`, as the diff shows them now, and returns
    /// its id.
    pub fn add(
        &mut self,
        target: Target,
        lines: Option<Vec<Quoted>>,
        body: String,
        now: jiff::Timestamp,
    ) -> CommentId {
        let id = CommentId::random();
        self.comments.push(Comment {
            id,
            target,
            body,
            created: now,
            state: State::Draft,
            lines,
        });
        id
    }

    pub fn get(&self, id: CommentId) -> Option<&Comment> {
        self.comments.iter().find(|c| c.id == id)
    }

    pub fn edit(&mut self, id: CommentId, body: String) {
        if let Some(comment) = self.comments.iter_mut().find(|c| c.id == id) {
            comment.body = body;
        }
    }

    /// Sets comment `id`'s state. A posted comment stays posted: sending
    /// it to an agent later doesn't take it off the forge.
    pub fn set_state(&mut self, id: CommentId, state: State) {
        if let Some(comment) = self.comments.iter_mut().find(|c| c.id == id)
            && (matches!(state, State::Posted(_)) || !matches!(comment.state, State::Posted(_)))
        {
            comment.state = state;
        }
    }

    pub fn delete(&mut self, id: CommentId) {
        self.comments.retain(|c| c.id != id);
    }

    pub fn is_viewed(&self, path: &str, fingerprint: u64) -> bool {
        self.viewed.get(path) == Some(&fingerprint)
    }

    /// Marks a file viewed, or not viewed when it already is.
    pub fn toggle_viewed(&mut self, path: &str, fingerprint: u64) -> bool {
        if self.is_viewed(path, fingerprint) {
            self.viewed.remove(path);
            false
        } else {
            self.viewed.insert(path.to_owned(), fingerprint);
            true
        }
    }
}

/// Every saved review, for `hl comments`.
pub fn all(state: &Path) -> Result<Vec<Review>> {
    let dir = dir(state);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut reviews = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let bytes = std::fs::read(&path)?;
            let review: Review = serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", path.display()))?;
            if !review.comments.is_empty() {
                reviews.push(review);
            }
        }
    }
    reviews.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(reviews)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> jiff::Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn comments_persist_per_key_and_list_for_tools() {
        let state = tempfile::tempdir().unwrap();
        let mut review = Review::load(state.path(), "/r/.git uncommitted").unwrap();
        assert!(review.comments.is_empty());
        let line = Target::Line {
            file: "app.rs".into(),
            start: LineNo {
                side: Side::New,
                no: 12,
            },
            end: LineNo {
                side: Side::New,
                no: 14,
            },
        };
        let id = review.add(line, None, "why 5?".into(), at("2026-12-06T10:00:00Z"));
        let change = review.add(
            Target::Change,
            None,
            "looks good".into(),
            at("2026-12-06T10:01:00Z"),
        );
        review.save(state.path()).unwrap();

        let other = Review::load(state.path(), "/r/.git staged").unwrap();
        assert!(other.comments.is_empty());
        let mut back = Review::load(state.path(), "/r/.git uncommitted").unwrap();
        assert_eq!(back, review);
        assert_eq!(back.get(id).unwrap().place(), "app.rs:12-14");

        back.edit(id, "why five?".into());
        back.delete(change);
        back.save(state.path()).unwrap();
        let listed = all(state.path()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].comments.len(), 1);
        assert_eq!(listed[0].comments[0].body, "why five?");

        let json = serde_json::to_value(&listed[0].comments[0]).unwrap();
        assert_eq!(json["on"], "line");
        assert_eq!(json["file"], "app.rs");
        assert_eq!(json["side"], "new");
        assert_eq!(
            (json["start"].as_u64(), json["end"].as_u64()),
            (Some(12), Some(14))
        );
        // A string, which a reader parsing numbers as doubles can't round.
        let listed_id = json["id"].as_str().unwrap();
        assert!(
            listed_id.len() == 32 && listed_id.bytes().all(|b| b.is_ascii_hexdigit()),
            "{listed_id}"
        );
    }

    #[test]
    fn lines_from_a_removed_one_to_an_added_one_save_with_the_start_side() {
        let target = Target::Line {
            file: "app.rs".into(),
            start: LineNo {
                side: Side::Old,
                no: 8,
            },
            end: LineNo {
                side: Side::New,
                no: 6,
            },
        };
        let json = serde_json::to_value(&target).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"on": "line", "file": "app.rs", "side": "new",
                               "start": 8, "end": 6, "start_side": "old"})
        );
        assert_eq!(serde_json::from_value::<Target>(json).unwrap(), target);
    }

    #[test]
    fn two_viewers_of_one_diff_keep_each_others_changes() {
        let state = tempfile::tempdir().unwrap();
        let mut a = Review::load(state.path(), "k").unwrap();
        let mut b = Review::load(state.path(), "k").unwrap();
        let mine = a.add(
            Target::Change,
            None,
            "from a".into(),
            at("2026-12-06T10:00:00Z"),
        );
        a.toggle_viewed("a.rs", 1);
        a.save(state.path()).unwrap();
        let theirs = b.add(
            Target::Change,
            None,
            "from b".into(),
            at("2026-12-06T10:00:01Z"),
        );
        b.save(state.path()).unwrap();
        assert_ne!(mine, theirs);

        let bodies = |review: &Review| -> Vec<String> {
            review.comments.iter().map(|c| c.body.clone()).collect()
        };
        let saved = Review::load(state.path(), "k").unwrap();
        assert_eq!(bodies(&saved), ["from a", "from b"]);
        assert!(saved.is_viewed("a.rs", 1));

        // A deletes its comment; B, which saw it, edits its own after.
        a.delete(mine);
        a.save(state.path()).unwrap();
        b.edit(theirs, "from b, edited".into());
        b.save(state.path()).unwrap();
        let saved = Review::load(state.path(), "k").unwrap();
        assert_eq!(bodies(&saved), ["from b, edited"]);
        assert_eq!(bodies(&b), ["from b, edited"]);
    }

    #[test]
    fn an_edit_saved_after_a_send_was_recorded_keeps_the_comment_sent() {
        let state = tempfile::tempdir().unwrap();
        let mut screen = Review::load(state.path(), "k").unwrap();
        let sent = screen.add(
            Target::Change,
            None,
            "v1".into(),
            at("2026-12-06T10:00:00Z"),
        );
        let posted = screen.add(
            Target::Change,
            None,
            "p1".into(),
            at("2026-12-06T10:00:01Z"),
        );
        screen.save(state.path()).unwrap();

        // A send finishing records it on disk, as `ask::record` and a post do.
        let mut record = Review::load(state.path(), "k").unwrap();
        record.set_state(sent, State::Agent);
        record.set_state(posted, State::Posted("https://example.test/c/1".into()));
        record.save(state.path()).unwrap();

        // The screen, still holding drafts, saves edits to both.
        screen.edit(sent, "v2".into());
        screen.edit(posted, "p2".into());
        screen.save(state.path()).unwrap();
        for review in [&screen, &Review::load(state.path(), "k").unwrap()] {
            let (s, p) = (review.get(sent).unwrap(), review.get(posted).unwrap());
            assert_eq!((s.body.as_str(), &s.state), ("v2", &State::Agent));
            assert_eq!(p.body, "p2");
            assert_eq!(p.posted(), Some("https://example.test/c/1"));
        }
    }

    #[test]
    fn two_viewers_commenting_at_the_same_instant_keep_both_comments() {
        let state = tempfile::tempdir().unwrap();
        let mut a = Review::load(state.path(), "k").unwrap();
        let mut b = Review::load(state.path(), "k").unwrap();
        let now = at("2026-12-06T10:00:00Z");
        a.add(Target::Change, None, "from a".into(), now);
        a.save(state.path()).unwrap();
        b.add(Target::Change, None, "from b".into(), now);
        b.save(state.path()).unwrap();

        let mut bodies: Vec<String> = Review::load(state.path(), "k")
            .unwrap()
            .comments
            .into_iter()
            .map(|c| c.body)
            .collect();
        bodies.sort();
        assert_eq!(bodies, ["from a", "from b"]);
    }

    #[test]
    fn comments_made_at_one_instant_keep_their_order_through_saves() {
        let state = tempfile::tempdir().unwrap();
        let now = at("2026-12-06T10:00:00Z");
        for _ in 0..20 {
            let mut r = Review::load(state.path(), "k").unwrap();
            for c in r.comments.clone() {
                r.delete(c.id);
            }
            r.save(state.path()).unwrap();
            for body in ["first", "second", "third"] {
                r.add(Target::Change, None, body.into(), now);
            }
            r.save(state.path()).unwrap();
            let bodies: Vec<String> = Review::load(state.path(), "k")
                .unwrap()
                .comments
                .into_iter()
                .map(|c| c.body)
                .collect();
            assert_eq!(bodies, ["first", "second", "third"]);
        }
    }

    #[test]
    fn a_review_saved_with_millisecond_ids_still_merges_by_them() {
        let state = tempfile::tempdir().unwrap();
        let file = path(state.path(), "k");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let old = serde_json::json!({"key": "k", "comments": [
            {"id": 1796549474387u64, "on": "change", "body": "first",
             "created": "2026-12-01T10:00:00Z"},
            {"id": 1796549474388u64, "on": "change", "body": "second",
             "created": "2026-12-01T10:00:01Z"},
        ]});
        std::fs::write(&file, old.to_string()).unwrap();

        let mut a = Review::load(state.path(), "k").unwrap();
        let mut b = Review::load(state.path(), "k").unwrap();
        a.delete(a.comments[0].id);
        a.save(state.path()).unwrap();
        b.edit(b.comments[1].id, "second, edited".into());
        b.save(state.path()).unwrap();

        let saved = Review::load(state.path(), "k").unwrap();
        let bodies: Vec<&str> = saved.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, ["second, edited"]);
        assert_eq!(saved.comments[0].id, b.comments[0].id);
    }

    #[test]
    fn a_comment_saves_its_state_and_files_from_before_states_still_load() {
        let state = tempfile::tempdir().unwrap();
        let file = path(state.path(), "k");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let old = serde_json::json!({"key": "k", "comments": [
            {"id": "0000000000000000000000000000000a", "on": "change", "body": "kept here",
             "created": "2026-12-01T10:00:00Z"},
            {"id": "0000000000000000000000000000000b", "on": "change", "body": "on GitHub",
             "created": "2026-12-01T10:00:01Z", "posted": "https://github.com/o/r/pull/7#r1"},
        ]});
        std::fs::write(&file, old.to_string()).unwrap();

        let mut review = Review::load(state.path(), "k").unwrap();
        let states: Vec<&State> = review.comments.iter().map(|c| &c.state).collect();
        assert_eq!(
            states,
            [
                &State::Draft,
                &State::Posted("https://github.com/o/r/pull/7#r1".into())
            ]
        );
        let (draft, posted) = (review.comments[0].id, review.comments[1].id);
        review.set_state(draft, State::Agent);
        review.set_state(posted, State::Agent);
        review.save(state.path()).unwrap();

        let back = Review::load(state.path(), "k").unwrap();
        assert_eq!(back.get(draft).unwrap().state, State::Agent);
        assert_eq!(
            back.get(posted).unwrap().posted(),
            Some("https://github.com/o/r/pull/7#r1")
        );
        let json = serde_json::to_value(back.get(draft).unwrap()).unwrap();
        assert_eq!(json["state"], "agent");
        assert!(json.get("posted").is_none());
        let json = serde_json::to_value(back.get(posted).unwrap()).unwrap();
        assert_eq!(json["state"], "posted");
    }

    #[test]
    fn a_viewed_mark_lapses_when_the_file_changes() {
        let mut review = Review::default();
        assert!(review.toggle_viewed("a.rs", 1));
        assert!(review.is_viewed("a.rs", 1));
        assert!(!review.is_viewed("a.rs", 2));
        assert!(!review.toggle_viewed("a.rs", 1));
        assert!(!review.is_viewed("a.rs", 1));
    }

    /// Makes the comments folder read-only, so a save there fails, as on
    /// a full disk, until the returned guard drops.
    fn unwritable(state: &Path) -> impl Drop {
        use std::os::unix::fs::PermissionsExt;
        struct Writable(PathBuf);
        impl Drop for Writable {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let dir = dir(state);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        Writable(dir)
    }

    #[test]
    fn a_comment_whose_save_failed_is_kept_by_the_next_save() {
        let state = tempfile::tempdir().unwrap();
        let mut review = Review::load(state.path(), "k").unwrap();
        let id = review.add(Target::Change, None, "x".into(), at("2026-12-06T10:00:00Z"));
        {
            let _guard = unwritable(state.path());
            assert!(review.save(state.path()).is_err());
        }
        review.save(state.path()).unwrap();
        assert!(Review::load(state.path(), "k").unwrap().get(id).is_some());
    }

    #[test]
    fn a_delete_whose_save_failed_stays_deleted_after_the_next_save() {
        let state = tempfile::tempdir().unwrap();
        let mut review = Review::load(state.path(), "k").unwrap();
        let id = review.add(Target::Change, None, "x".into(), at("2026-12-06T10:00:00Z"));
        review.save(state.path()).unwrap();
        review.delete(id);
        {
            let _guard = unwritable(state.path());
            assert!(review.save(state.path()).is_err());
        }
        review.save(state.path()).unwrap();
        assert!(Review::load(state.path(), "k").unwrap().get(id).is_none());
    }

    #[test]
    fn an_emptied_review_removes_its_file() {
        let state = tempfile::tempdir().unwrap();
        let mut review = Review::load(state.path(), "k").unwrap();
        let id = review.add(Target::Change, None, "x".into(), at("2026-12-06T10:00:00Z"));
        review.save(state.path()).unwrap();
        assert_eq!(std::fs::read_dir(dir(state.path())).unwrap().count(), 1);
        review.delete(id);
        review.save(state.path()).unwrap();
        assert_eq!(std::fs::read_dir(dir(state.path())).unwrap().count(), 0);
    }
}

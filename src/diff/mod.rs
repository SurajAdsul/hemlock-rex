//! The diff viewer: `hl diff` reads a change (the working tree, staged
//! changes, a branch, a range, a commit or a patch) in one scrolling diff,
//! and `hl comments` lists the review comments left on diffs.

pub mod blobs;
pub mod comments;
pub mod layout;
pub mod patch;
pub mod post;
pub mod render;
pub mod screen;
pub mod source;
pub mod syntax;
pub mod theme;
pub mod watch;
pub mod words;

use crate::config::{Config, DiffLayout};
use crate::features::{ActionSpec, Feature, MenuEntry};
use crate::forge::github::GitHub;
use crate::forge::{Anchor, Forge, ItemRef};
use crate::paths::Dirs;
use crate::view::app::{self, Effect, Env};
use anyhow::{Context, Result, bail};
use clap::Args;
use layout::Mode;
use source::{Patch, Source, Spec};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const FEATURE: Feature = Feature {
    id: "diff",
    title: "Diff",
    lua: include_str!("../../lua/diff.lua"),
    actions: &[
        ActionSpec {
            name: "open",
            default_key: Some("shift+cmd+d"),
        },
        ActionSpec {
            name: "staged",
            default_key: None,
        },
        ActionSpec {
            name: "branch",
            default_key: None,
        },
    ],
    checks: &[],
    menu: Some(MenuEntry {
        title: "Diff",
        subtitle: "review changes in this repo",
        args: &["diff"],
    }),
};

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct DiffArgs {
    /// Staged changes against HEAD.
    #[arg(long, conflicts_with_all = ["branch", "base", "range", "patch"])]
    staged: bool,
    /// The working tree, untracked files included, against the merge base
    /// with the base branch (origin/HEAD, else main, else master).
    #[arg(long, conflicts_with_all = ["range", "patch"])]
    branch: bool,
    /// Like --branch, against <REF>.
    #[arg(long, value_name = "REF", conflicts_with_all = ["range", "patch"])]
    base: Option<String>,
    /// Any revision or range git diff takes, such as main...HEAD.
    #[arg(long, value_name = "SPEC", conflicts_with = "patch")]
    range: Option<String>,
    /// A .diff or .patch file; - reads standard input.
    #[arg(long, value_name = "FILE")]
    patch: Option<PathBuf>,
    /// One column, removed lines above added ones (i switches).
    #[arg(long, conflicts_with = "split")]
    inline: bool,
    /// Old and new side by side (i switches).
    #[arg(long)]
    split: bool,
    /// Paths to limit the diff to, a revision to show against its parent,
    /// or a PR to review: owner/repo#number, #number or a PR link. Without
    /// any, everything uncommitted is shown.
    #[arg(value_name = "PATH | REVISION | PR")]
    targets: Vec<String>,
}

#[derive(Args)]
pub struct CommentsArgs {
    /// Print them as JSON, one object per comment with its diff key.
    #[arg(long)]
    json: bool,
}

/// A loaded diff: the patch and every file's full contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub patch: Patch,
    pub contents: Vec<blobs::Contents>,
}

/// Background work the Diff screen asks the viewer for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    Load {
        spec: Spec,
        cwd: PathBuf,
        /// Echoed in the answer, so a stale load is told apart.
        generation: u64,
    },
    /// Report file changes in the worktree holding `cwd`, until the
    /// screen's `Watcher` is dropped.
    Watch {
        cwd: PathBuf,
        owner: watch::WatcherRef,
    },
    /// Post comment `id` of the review `key` to the PR.
    Post {
        item: ItemRef,
        key: String,
        id: u64,
        anchor: Anchor,
        body: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Loaded {
        generation: u64,
        result: Result<Arc<Loaded>, String>,
    },
    Changed {
        cwd: PathBuf,
    },
    /// The watcher couldn't start; the diff reloads only with `r`.
    Unwatched {
        reason: String,
    },
    /// The posted comment's URL.
    Posted {
        key: String,
        id: u64,
        result: Result<String, String>,
    },
}

pub fn load(spec: &Spec, cwd: &Path, forge: &dyn Forge) -> Result<Loaded> {
    let patch = match &spec.source {
        Source::Pr(item) => source::load_pr(item, forge)?,
        _ => source::load(spec, cwd)?,
    };
    syntax::warm(&patch.diff);
    let contents = blobs::load(&patch, forge);
    Ok(Loaded { patch, contents })
}

/// Runs `job` on a thread and hands its answers to `send`, which says
/// whether the viewer still listens.
pub fn start(job: Job, forge: Arc<dyn Forge>, send: impl Fn(Done) -> bool + Send + Sync + 'static) {
    match job {
        Job::Load {
            spec,
            cwd,
            generation,
        } => {
            std::thread::spawn(move || {
                let result = load(&spec, &cwd, forge.as_ref())
                    .map(Arc::new)
                    .map_err(|err| format!("{err:#}"));
                send(Done::Loaded { generation, result });
            });
        }
        Job::Post {
            item,
            key,
            id,
            anchor,
            body,
        } => {
            std::thread::spawn(move || {
                let result = forge
                    .post_comment(&item, &anchor, &body)
                    .map_err(|err| err.to_string());
                send(Done::Posted { key, id, result });
            });
        }
        Job::Watch { cwd, owner } => {
            let send = Arc::new(send);
            let notify = send.clone();
            let changed = cwd.clone();
            let watched = watch::watch(&cwd, &owner, move || {
                notify(Done::Changed {
                    cwd: changed.clone(),
                })
            });
            if let Err(err) = watched {
                send(Done::Unwatched {
                    reason: format!("{err:#}"),
                });
            }
        }
    }
}

/// What `args` compare, read against the repo at `cwd`.
fn spec(args: &DiffArgs, cwd: &Path) -> Result<Spec> {
    let mut paths = Vec::new();
    let mut revision = None;
    let mut pr = None;
    for target in &args.targets {
        if cwd.join(target).exists() {
            paths.push(target.clone());
        } else if (target.contains("github.com/") || target.contains('#'))
            && let Ok(named) = target.parse::<crate::pulls::Target>()
        {
            pr = Some(named.item(crate::pulls::repo_here().as_ref())?);
        } else if source::is_revision(cwd, target) {
            if revision.is_some() {
                bail!("name one revision; for a range use --range {target}..");
            }
            revision = Some(target.clone());
        } else {
            bail!("{target:?} isn't a path here or a revision in this repository");
        }
    }
    let chosen = [
        args.staged,
        args.branch || args.base.is_some(),
        args.range.is_some(),
        args.patch.is_some(),
    ]
    .iter()
    .filter(|on| **on)
    .count();
    if chosen > 0 && (revision.is_some() || pr.is_some()) {
        bail!("a revision can't be combined with --staged, --branch, --base, --range or --patch");
    }
    let source = if let Some(item) = pr {
        Source::Pr(item)
    } else if let Some(rev) = revision {
        Source::Revision(rev)
    } else if args.staged {
        Source::Staged
    } else if args.branch || args.base.is_some() {
        Source::Branch {
            base: args.base.clone(),
        }
    } else if let Some(range) = &args.range {
        Source::Range(range.clone())
    } else if let Some(patch) = &args.patch {
        Source::Patch(patch.clone())
    } else {
        Source::Uncommitted
    };
    Ok(Spec { source, paths })
}

fn mode(args: &DiffArgs, config: &Config) -> Mode {
    if args.inline {
        Mode::Inline
    } else if args.split {
        Mode::Split
    } else {
        configured_mode(config)
    }
}

fn configured_mode(config: &Config) -> Mode {
    match config.diff.layout {
        DiffLayout::Split => Mode::Split,
        DiffLayout::Inline => Mode::Inline,
    }
}

/// The effects that push a PR's diff over the current screen, at `file`
/// or the top; q goes back. The PR Code tab opens it.
pub fn open_pr(item: ItemRef, file: Option<String>, dirs: &Dirs) -> Result<Vec<Effect>> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let config = Config::load(&dirs.config_file)?;
    let spec = Spec {
        source: Source::Pr(item),
        paths: Vec::new(),
    };
    let (screen, mut effects) = screen::DiffScreen::new(
        spec,
        cwd,
        dirs.state.clone(),
        configured_mode(&config),
        theme::current(),
    );
    effects.insert(0, Effect::Push(Box::new(screen.pushed(file))));
    Ok(effects)
}

/// The effects that show `args` in a viewer. A running viewer's control
/// socket uses this too.
pub fn open(args: DiffArgs) -> Result<Vec<Effect>> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let dirs = Dirs::from_env()?;
    let config = Config::load(&dirs.config_file)?;
    let spec = spec(&args, &cwd)?;
    let (screen, mut effects) = screen::DiffScreen::new(
        spec,
        cwd,
        dirs.state,
        mode(&args, &config),
        theme::current(),
    );
    effects.insert(0, Effect::Replace(Box::new(screen)));
    Ok(effects)
}

/// `hl diff`.
pub fn run(args: DiffArgs, open_in_viewer: fn(&[String]) -> Result<Vec<Effect>>) -> Result<()> {
    theme::detect();
    let mut effects = open(args)?;
    let Effect::Replace(screen) = effects.remove(0) else {
        unreachable!("the diff opens with a Replace");
    };
    let env = Env {
        forge: Arc::new(GitHub::new()),
        dirs: Dirs::from_env()?,
        open: open_in_viewer,
        block: std::env::var("REX_BLOCK").ok().and_then(|b| b.parse().ok()),
    };
    app::run(screen, effects, env)
}

/// `hl comments [--json]`: every saved comment with its diff key.
pub fn run_comments(args: CommentsArgs) -> Result<()> {
    let reviews = comments::all(&Dirs::from_env()?.state)?;
    if args.json {
        let mut all = Vec::new();
        for review in &reviews {
            for comment in &review.comments {
                let mut value = serde_json::to_value(comment)?;
                value["key"] = serde_json::Value::String(review.key.clone());
                all.push(value);
            }
        }
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    if reviews.is_empty() {
        println!("No comments yet. In hl diff, c comments on a line.");
    }
    print!("{}", listing(&reviews));
    Ok(())
}

/// `hl comments`' text: each review's key, then its comments under it.
/// Control characters in keys, paths and bodies are escaped, so a saved
/// comment can't drive the terminal it's printed to.
fn listing(reviews: &[comments::Review]) -> String {
    let mut out = String::new();
    for review in reviews {
        out.push_str(&format!("{}\n", printable(&review.key)));
        for comment in &review.comments {
            let place = printable(&comment.place());
            let mut lines = comment.body.lines();
            let first = printable(lines.next().unwrap_or_default());
            out.push_str(&format!("  {place}  {first}\n"));
            for more in lines {
                let width = place.chars().count();
                out.push_str(&format!("  {:width$}  {}\n", "", printable(more)));
            }
        }
    }
    out
}

/// `text` with control characters other than tab escaped, as `\u{1b}`.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\t' {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::source::tests::TempRepo;
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: DiffArgs,
    }

    fn spec_of(repo: &TempRepo, argv: &[&str]) -> Result<Spec> {
        let cli = Cli::try_parse_from(std::iter::once("hl").chain(argv.iter().copied()))?;
        spec(&cli.args, &repo.path())
    }

    #[test]
    fn a_pr_loads_its_patch_and_both_sides_by_blob_id() {
        let patch = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n\
            --- a/app.rs\n+++ b/app.rs\n@@ -2 +2 @@\n-b\n+B\n\
            diff --git a/new.rs b/new.rs\nnew file mode 100644\nindex 0000000..3333333\n\
            --- /dev/null\n+++ b/new.rs\n@@ -0,0 +1 @@\n+fresh\n";
        let forge = crate::forge::fake::Fake {
            patch: Some(crate::forge::PrPatch {
                diff: patch.into(),
                head: "abc123".into(),
                branch: "feature".into(),
            }),
            blobs: [
                ("1111111", "a\nb\nc\n"),
                ("2222222", "a\nB\nc\n"),
                ("3333333", "fresh\n"),
            ]
            .map(|(id, text)| (id.to_owned(), text.to_owned()))
            .into(),
            ..Default::default()
        };
        let item: crate::forge::ItemRef = crate::forge::ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let spec = Spec {
            source: Source::Pr(item.clone()),
            paths: Vec::new(),
        };
        let loaded = load(&spec, Path::new("/nonexistent"), &forge).unwrap();
        assert_eq!(loaded.patch.label, "PR o/r#7");
        assert_eq!(loaded.patch.key, "pr o/r#7 abc123");
        assert_eq!(
            loaded.patch.pr,
            Some(source::PrRev {
                item,
                head: "abc123".into(),
                branch: "feature".into(),
            })
        );
        let lines = |text: &[&str]| Some(text.iter().map(|l| (*l).to_owned()).collect());
        assert_eq!(loaded.contents[0].old, lines(&["a", "b", "c"]));
        assert_eq!(loaded.contents[0].new, lines(&["a", "B", "c"]));
        assert_eq!(loaded.contents[1].old, None);
        assert_eq!(loaded.contents[1].new, lines(&["fresh"]));
    }

    #[test]
    fn a_pushed_pr_diff_opens_at_its_file_and_goes_back() {
        let home = tempfile::tempdir().unwrap();
        let item = crate::forge::ItemRef {
            repo: "o/r".parse().unwrap(),
            number: 7,
        };
        let forge = crate::forge::fake::Fake {
            patch: Some(crate::forge::PrPatch {
                diff: (1..=40)
                    .map(|n| {
                        format!("diff --git a/f{n}.rs b/f{n}.rs\n--- a/f{n}.rs\n+++ b/f{n}.rs\n@@ -1 +1 @@\n-old {n}\n+new {n}\n")
                    })
                    .collect(),
                head: "abc".into(),
                branch: "feature".into(),
            }),
            ..Default::default()
        };
        let mut effects = open_pr(
            item.clone(),
            Some("f30.rs".into()),
            &Dirs::under(home.path()),
        )
        .unwrap();
        let Effect::Push(mut screen) = effects.remove(0) else {
            panic!("a push")
        };
        let spec = Spec {
            source: Source::Pr(item),
            paths: Vec::new(),
        };
        let loaded = load(&spec, home.path(), &forge).unwrap();
        screen.done(&crate::view::app::Done::Diff(Done::Loaded {
            generation: 1,
            result: Ok(Arc::new(loaded)),
        }));
        let status = screen.status(jiff::Timestamp::now()).to_string();
        assert!(status.contains("PR o/r#7 · f30.rs"), "{status}");
        let key = |code| ratatui::crossterm::event::KeyEvent::from(code);
        use ratatui::crossterm::event::KeyCode;
        assert!(matches!(
            screen.key(key(KeyCode::Char('q')))[..],
            [Effect::Pop]
        ));
        screen.key(key(KeyCode::Char('v')));
        assert!(
            screen.key(key(KeyCode::Esc)).is_empty(),
            "esc clears a selection first"
        );
        assert!(matches!(screen.key(key(KeyCode::Esc))[..], [Effect::Pop]));
    }

    #[test]
    fn a_live_diff_stops_watching_once_its_screen_is_gone() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        use std::time::Duration;
        let repo = TempRepo::new();
        repo.write("a.txt", "x\n");
        repo.commit("init");
        let spec = Spec {
            source: Source::Uncommitted,
            paths: Vec::new(),
        };
        let (screen, effects) = screen::DiffScreen::new(
            spec,
            repo.path(),
            repo.path().join("state"),
            Mode::Split,
            theme::Theme::default(),
        );
        let watch = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Fetch(app::Job::Diff(job @ Job::Watch { .. })) => Some(job),
                _ => None,
            })
            .expect("a live diff watches");
        // The watcher's thread holds `alive` until it ends.
        let (alive, ended) = channel::<()>();
        let forge = Arc::new(crate::forge::fake::Fake::default());
        start(watch, forge, move |_| {
            let _ = &alive;
            true
        });
        assert_eq!(
            ended.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout),
            "watching while the screen is open"
        );
        drop(screen);
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn the_comment_listing_escapes_control_characters() {
        let mut review = comments::Review::default();
        review.key = "/r/.git range a\x1b]0;title\x07..b".into();
        let at = "2026-12-06T10:00:00Z".parse().unwrap();
        let target = comments::Target::File {
            file: "evil\x1b[2J.rs".into(),
        };
        review.add(target, "first\x1b[31m\tred\nsecond\r".into(), at);
        assert_eq!(
            listing(&[review]),
            "/r/.git range a\\u{1b}]0;title\\u{7}..b\n\
             \x20 evil\\u{1b}[2J.rs  first\\u{1b}[31m\tred\n\
             \x20                   second\\r\n"
        );
    }

    #[test]
    fn arguments_pick_the_source_and_paths() {
        let repo = TempRepo::new();
        repo.write("src/a.rs", "x\n");
        repo.commit("init");
        let source = |argv: &[&str]| spec_of(&repo, argv).unwrap().source;
        assert_eq!(source(&[]), Source::Uncommitted);
        assert_eq!(source(&["--staged"]), Source::Staged);
        assert_eq!(source(&["--branch"]), Source::Branch { base: None });
        assert_eq!(
            source(&["--base", "main"]),
            Source::Branch {
                base: Some("main".into())
            }
        );
        assert_eq!(source(&["--range", "a..b"]), Source::Range("a..b".into()));
        assert_eq!(source(&["HEAD"]), Source::Revision("HEAD".into()));
        assert_eq!(
            source(&["--patch", "x.diff"]),
            Source::Patch("x.diff".into())
        );
        assert!(matches!(
            source(&["https://github.com/cli/cli/pull/7"]),
            Source::Pr(_)
        ));

        let spec = spec_of(&repo, &["--staged", "src"]).unwrap();
        assert_eq!(spec.paths, ["src"]);

        assert!(spec_of(&repo, &["--staged", "HEAD"]).is_err());
        assert!(spec_of(&repo, &["--staged", "--branch"]).is_err());
        let err = spec_of(&repo, &["nope"]).unwrap_err();
        assert!(err.to_string().contains("isn't a path"), "{err}");
    }
}

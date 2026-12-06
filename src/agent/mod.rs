//! Agent panes: which one receives a send or an ask (decision 9), and the
//! `hl agents`, `hl ask` and `hl send` commands.

pub mod choice;
pub mod clis;
pub mod continuity;
pub mod deliver;
pub mod gather;
pub mod rank;
pub mod sendbox;

use crate::features::{ActionSpec, Feature, MenuEntry};
use crate::forge::github::GitHub;
use crate::menu::{Row, pick};
use crate::paths::Dirs;
use crate::view::app::{self, Effect, Env};
use anyhow::{Context, Result, bail};
use clap::Args;
use deliver::{Outcome, Plan, Router};
use gather::Origin;
use rank::{Route, Why};
use sendbox::{Mode, SendBox};
use serde::Serialize;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

pub const FEATURE: Feature = Feature {
    id: "agents",
    title: "Agents",
    lua: include_str!("../../lua/agent.lua"),
    actions: &[
        ActionSpec {
            name: "choose",
            default_key: None,
        },
        ActionSpec {
            name: "ask",
            default_key: Some("shift+cmd+a"),
        },
    ],
    checks: &[],
    menu: Some(MenuEntry {
        title: "Agents",
        subtitle: "choose the agent CLI that receives sends and asks",
        args: &["agents"],
    }),
};

#[derive(Args)]
pub struct AgentsArgs {
    /// List the known agent CLIs, which are installed, and the choice.
    #[arg(long, conflicts_with_all = ["set", "unset", "candidates"])]
    list: bool,
    /// Show the agent panes a send from here would consider, best first,
    /// and where it would go. Sends nothing.
    #[arg(long, conflicts_with_all = ["set", "unset"])]
    candidates: bool,
    /// Print --list or --candidates as JSON.
    #[arg(long)]
    json: bool,
    /// Send only to this CLI's panes, and start it beside you when none
    /// is open.
    #[arg(long, value_name = "CLI", conflicts_with = "unset")]
    set: Option<String>,
    /// Send to any agent pane.
    #[arg(long)]
    unset: bool,
}

#[derive(Args)]
pub struct AskArgs {
    /// What the text on stdin is, such as `src/app.rs:10-24`.
    #[arg(long)]
    title: String,
    /// Ask this without opening the send box.
    #[arg(long)]
    question: Option<String>,
}

#[derive(Args)]
pub struct SendArgs {
    /// What the text is, such as `cargo test output`.
    #[arg(long)]
    title: Option<String>,
    /// Send without opening the send box.
    #[arg(long, short)]
    yes: bool,
    /// A file to send, or `-` for stdin (the default).
    file: Option<PathBuf>,
}

/// `hl agents`.
pub fn agents(args: AgentsArgs) -> Result<()> {
    let dirs = Dirs::from_env()?;
    let config_note = |dirs: &Dirs| -> Result<()> {
        if let Some((cli, choice::SetIn::Config)) = choice::chosen(dirs)? {
            eprintln!(
                "Note: [agents] cli = \"{}\" in {} wins over this.",
                cli.name,
                dirs.config_file.display()
            );
        }
        Ok(())
    };
    if args.list {
        return list(&dirs, args.json);
    }
    if args.candidates {
        return candidates(args.json);
    }
    if let Some(name) = args.set {
        let cli = choice::known(&name)?;
        choice::set(&dirs, cli)?;
        println!("{}", chose(Some(cli)));
        return config_note(&dirs);
    }
    if args.unset {
        choice::unset(&dirs)?;
        println!("{}", chose(None));
        return config_note(&dirs);
    }
    let current = choice::chosen(&dirs)?;
    let installed = choice::installed();
    let mark = |on: bool, title: &str| format!("{} {title}", if on { "✓" } else { " " });
    let mut rows = vec![Row {
        title: mark(current.is_none(), "Any agent pane"),
        subtitle: "whichever agent pane ranks best".to_owned(),
    }];
    rows.extend(installed.iter().map(|(cli, path)| Row {
        title: mark(current.is_some_and(|(c, _)| c == *cli), cli.name),
        subtitle: match cli.start {
            Some(_) => path.display().to_string(),
            None => format!("{} (HemLock can't start it)", path.display()),
        },
    }));
    let selected = current
        .and_then(|(c, _)| installed.iter().position(|(i, _)| *i == c))
        .map_or(0, |i| i + 1);
    let heading = match current {
        Some((cli, choice::SetIn::Config)) => format!(
            " Agents · config.toml sets {}, which wins over a choice here ",
            cli.name
        ),
        _ => " Which agent receives sends and asks? ".to_owned(),
    };
    match pick(&heading, &rows, selected)? {
        None => Ok(()),
        Some(0) => {
            choice::unset(&dirs)?;
            println!("{}", chose(None));
            Ok(())
        }
        Some(i) => {
            let cli = installed[i - 1].0;
            choice::set(&dirs, cli)?;
            println!("{}", chose(Some(cli)));
            Ok(())
        }
    }
}

fn chose(cli: Option<&clis::Cli>) -> String {
    match cli {
        None => "Sends and asks go to any agent pane.".to_owned(),
        Some(cli) if cli.start.is_some() => format!(
            "Sends and asks go to {0} panes; with none open, HemLock starts {0} beside you.",
            cli.name
        ),
        Some(cli) => format!("Sends and asks go to {} panes.", cli.name),
    }
}

#[derive(Serialize)]
struct Listed {
    name: &'static str,
    installed: Option<PathBuf>,
    can_start: bool,
    chosen: bool,
}

fn list(dirs: &Dirs, json: bool) -> Result<()> {
    let current = choice::chosen(dirs)?;
    let found = choice::installed();
    let listed: Vec<Listed> = clis::CLIS
        .iter()
        .map(|cli| Listed {
            name: cli.name,
            installed: found
                .iter()
                .find(|(c, _)| *c == cli)
                .map(|(_, p)| p.clone()),
            can_start: cli.start.is_some(),
            chosen: current.is_some_and(|(c, _)| c == cli),
        })
        .collect();
    if json {
        println!("{}", serde_json::to_string(&listed)?);
        return Ok(());
    }
    println!("{}", chose(current.map(|(c, _)| c)));
    for cli in &listed {
        let mark = if cli.chosen { "✓" } else { " " };
        let at = match &cli.installed {
            Some(path) => path.display().to_string(),
            None => "not installed".to_owned(),
        };
        let start = if cli.can_start { "" } else { " (detect only)" };
        println!("{mark} {:<13} {at}{start}", cli.name);
    }
    Ok(())
}

#[derive(Serialize)]
struct Considered {
    block: String,
    cli: &'static str,
    target: String,
    state: Option<String>,
    repo_match: String,
    place: String,
}

/// `hl agents --candidates`: the ranking, without sending.
fn candidates(json: bool) -> Result<()> {
    let (_, plan) = Router::prepare(Origin::here()?, Dirs::from_env()?)?;
    let (considered, route) = match &plan {
        Plan::NotInRex => (vec![], Why::NotInRex.to_string()),
        Plan::Pinned(target) => (vec![], format!("pinned: {}", target.describe())),
        Plan::Ranked(ranking) => (
            ranking
                .candidates
                .iter()
                .map(|c| Considered {
                    block: c.pane.block.to_string(),
                    cli: c.cli.name,
                    target: c.target().describe(),
                    state: c.state.as_ref().map(|s| format!("{s:?}")),
                    repo_match: format!("{:?}", c.repo_match),
                    place: format!("{:?}", c.place),
                })
                .collect(),
            route_line(&ranking.route),
        ),
    };
    if json {
        let out = serde_json::json!({ "candidates": considered, "route": route });
        println!("{out}");
        return Ok(());
    }
    for (i, c) in considered.iter().enumerate() {
        let state = c.state.as_deref().unwrap_or("no status");
        println!(
            "{}. {} — {state}, {}, {}",
            i + 1,
            c.target,
            c.repo_match,
            c.place
        );
    }
    println!("→ {route}");
    Ok(())
}

fn route_line(route: &Route) -> String {
    match route {
        Route::Send(c) => format!("send to {}", c.target().describe()),
        Route::Choose(tied) => format!("choose between {} tied panes", tied.len()),
        Route::Waiting(c) => c.waiting_line().unwrap_or_default(),
        Route::Start(Some(cli)) => format!("start {} beside you", cli.name),
        Route::Start(None) => "ask which agent CLI to start".to_owned(),
        Route::Clipboard(why) => format!("clipboard: {why}"),
    }
}

/// `hl ask`: the text on stdin, with a question, to an agent pane.
pub fn ask(args: AskArgs) -> Result<ExitCode> {
    let selection = read_input(None)?;
    let origin = Origin::here()?;
    let text = fenced(&args.title, &origin, &selection);
    let interactive = std::io::stdout().is_terminal();
    match args.question {
        Some(question) => {
            let message = format!("{}\n\n{text}", question.trim());
            deliver_once(origin, message, interactive, |router, plan| {
                SendBox::planned(
                    router,
                    plan,
                    text.clone(),
                    Some(args.title.clone()),
                    Mode::Ask,
                    Some(question.clone()),
                )
            })
        }
        None if interactive => {
            let dirs = Dirs::from_env()?;
            run_box(SendBox::new(
                origin,
                text,
                Some(args.title),
                Mode::Ask,
                dirs,
            ))?;
            Ok(ExitCode::SUCCESS)
        }
        None => bail!("without a terminal, give the question with --question"),
    }
}

/// `hl send`: a file or stdin, fenced with where it came from.
pub fn send(args: SendArgs) -> Result<ExitCode> {
    let input = read_input(args.file.as_deref())?;
    let origin = Origin::here()?;
    let title = args.title.clone().unwrap_or_else(|| match &args.file {
        Some(path) if path.as_os_str() != "-" => path.display().to_string(),
        _ => "Output".to_owned(),
    });
    let text = fenced(&title, &origin, &input);
    let interactive = std::io::stdout().is_terminal();
    if interactive && !args.yes {
        let dirs = Dirs::from_env()?;
        run_box(SendBox::new(origin, text, args.title, Mode::Send, dirs))?;
        return Ok(ExitCode::SUCCESS);
    }
    let boxed = text.clone();
    deliver_once(origin, text, interactive, |router, plan| {
        SendBox::planned(
            router,
            plan,
            boxed.clone(),
            args.title.clone(),
            Mode::Send,
            None,
        )
    })
}

/// Delivers without the send box when the route is clear. A tie, or no
/// chosen CLI to start, opens the box on a terminal (built by `boxed`);
/// without one, a tie goes to the best of it.
fn deliver_once(
    origin: Origin,
    text: String,
    interactive: bool,
    boxed: impl Fn(Router, Plan) -> SendBox,
) -> Result<ExitCode> {
    let (router, plan) = Router::prepare(origin, Dirs::from_env()?)?;
    if interactive && plan.needs_pick() {
        run_box(boxed(router, plan))?;
        return Ok(ExitCode::SUCCESS);
    }
    let outcome = router.unasked(&plan, &text)?;
    println!("{}", outcome.line());
    Ok(match outcome {
        Outcome::Waiting(..) | Outcome::Gone(_) | Outcome::Unsent(..) | Outcome::Cancelled => {
            ExitCode::FAILURE
        }
        _ => ExitCode::SUCCESS,
    })
}

fn run_box(sendbox: SendBox) -> Result<()> {
    let env = Env {
        forge: Arc::new(GitHub::new()),
        dirs: Dirs::from_env()?,
        open: |_: &[String]| -> Result<Vec<Effect>> { bail!("the send box opens nothing else") },
        block: None,
    };
    app::run(Box::new(sendbox), vec![], env)
}

/// A file's text, or stdin's (`-` or no file). Stdin has to be a pipe.
fn read_input(file: Option<&std::path::Path>) -> Result<String> {
    match file {
        Some(path) if path.as_os_str() != "-" => {
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
        }
        _ => {
            let mut stdin = std::io::stdin();
            if stdin.is_terminal() {
                bail!("pipe the text in, such as: git diff | hl send");
            }
            let mut text = String::new();
            stdin.read_to_string(&mut text).context("reading stdin")?;
            Ok(text)
        }
    }
}

/// The text in a fence longer than any backtick run inside it, under a
/// header saying what it is and where it came from.
pub fn fenced(title: &str, origin: &Origin, body: &str) -> String {
    format!("{}:\n\n{}", heading(title, origin), fence(body))
}

/// `title (on branch x)`, or with the directory when there's no PR: where
/// the text came from, for the agent to find it.
pub fn heading(title: &str, origin: &Origin) -> String {
    let cwd = origin.cwd.display();
    let branch = origin.repo.as_ref().and_then(|r| r.branch.as_deref());
    let place = match (&origin.pr, branch) {
        (Some(pr), _) => format!("on branch {}", pr.head),
        (None, Some(branch)) => format!("in {cwd}, on branch {branch}"),
        (None, None) => format!("in {cwd}"),
    };
    format!("{title} ({place})")
}

/// `body` in a code fence longer than any run of backticks inside it.
pub fn fence(body: &str) -> String {
    fence_tagged("", body)
}

/// `text` as Markdown inline code: in a backtick run longer than any inside
/// it, and padded with a space either side when it starts or ends with a
/// backtick, so it reads back as written.
pub fn code_span(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let ticks = "`".repeat(longest + 1);
    let pad = if text.starts_with('`') || text.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{ticks}{pad}{text}{pad}{ticks}")
}

/// [`fence`] with an info string, such as `diff`.
pub fn fence_tagged(tag: &str, body: &str) -> String {
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}{tag}\n{}\n{fence}", body.trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::RepoLoc;

    fn origin(branch: Option<&str>) -> Origin {
        Origin {
            cwd: "/w/web".into(),
            repo: Some(RepoLoc {
                toplevel: "/w/web".into(),
                common_dir: "/w/web/.git".into(),
                branch: branch.map(str::to_owned),
                repo: None,
            }),
            pr: None,
            block: None,
        }
    }

    #[test]
    fn fences_the_text_under_a_header_with_its_directory_and_branch() {
        assert_eq!(
            fenced("cargo test", &origin(Some("fix")), "FAIL x\n"),
            "cargo test (in /w/web, on branch fix):\n\n```\nFAIL x\n```"
        );
        assert_eq!(
            fenced("notes", &origin(None), "a"),
            "notes (in /w/web):\n\n```\na\n```"
        );
    }

    #[test]
    fn a_pr_text_names_its_head_branch_not_the_directory() {
        let origin = Origin {
            pr: Some(gather::PrOrigin {
                item: crate::forge::ItemRef {
                    repo: "o/r".parse().unwrap(),
                    number: 7,
                },
                head: "fix".into(),
            }),
            ..origin(Some("main"))
        };
        assert_eq!(
            fenced("app.rs line 3", &origin, "x"),
            "app.rs line 3 (on branch fix):\n\n```\nx\n```"
        );
    }

    #[test]
    fn the_fence_outlasts_any_backticks_inside() {
        let text = fenced("md", &origin(None), "````rust\nfn x() {}\n````");
        assert!(text.contains("\n`````\n````rust"), "{text}");
        assert!(text.ends_with("````\n`````"), "{text}");
    }
}

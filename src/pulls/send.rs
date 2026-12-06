//! Send-to-agent prompts for a PR (decision 10). The wording ships in the
//! binary; a library prompt named `pr-<action>` overrides it, deleting
//! that prompt brings the built-in back, and `[pulls] hide` drops an
//! action from the menu. Library prompts tagged `pr` join the menu too.

use crate::config::PullsConfig;
use crate::forge::{CheckGroup, Forge, ForgeError, ItemRef, Outcome, RepoId, Thread};
use crate::prompts::model::PromptId;
use crate::prompts::store::Library;
use crate::prompts::template::{self, Bindings, Builtin, Template};
use crate::prompts::vars;

/// What a PR send fills in: `{{pr.repo}}`, `{{pr.number}}` and so on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrContext {
    pub repo: RepoId,
    pub number: u64,
    pub title: String,
    /// The head branch.
    pub branch: String,
    /// The unresolved review threads, each with its file and line.
    pub comments: String,
    /// The failing job's log from its failing step to just past the first
    /// error.
    pub failed_log: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    BuiltIn,
    /// A library prompt `pr-<id>` replaces the built-in wording.
    Customized(PromptId),
    /// A library prompt tagged `pr`.
    Library(PromptId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendAction {
    /// What `[pulls] hide` names: a built-in's id or a library prompt's.
    pub id: String,
    pub title: String,
    pub body: Template,
    pub source: Source,
}

struct BuiltIn {
    id: &'static str,
    title: &'static str,
    body: &'static str,
}

const CHECKOUT: &str = "The PR's branch is `{{pr.branch}}`. If this checkout isn't on it, check it out first, or use a worktree if you have other work in progress here.";

const BUILT_IN: &[BuiltIn] = &[
    BuiltIn {
        id: "address-review-comments",
        title: "Address review comments",
        body: "Please address the unresolved review comments on {{pr.repo}}#{{pr.number}} \
               (\"{{pr.title}}\").\n\n{{checkout}}\n\nFor each comment, make the change it \
               asks for, or say why you wouldn't. Then summarize what you changed.\n\n\
               Unresolved comments:\n\n{{pr.comments}}",
    },
    BuiltIn {
        id: "fix-failing-check",
        title: "Fix failing check",
        body: "A check is failing on {{pr.repo}}#{{pr.number}} (\"{{pr.title}}\").\n\n\
               {{checkout}}\n\nFind the cause in the log below, fix it, and run the check \
               locally if you can. Then summarize the cause and the fix.\n\n\
               The failing step of the job's log:\n\n{{pr.failed_log}}",
    },
];

/// What decides which built-in actions apply to a PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrFacts {
    pub item: ItemRef,
    pub title: String,
    /// The head branch.
    pub branch: String,
    pub failing: bool,
    pub unresolved: bool,
}

impl SendAction {
    /// "Fix failing check" needs a failure and "Address review comments"
    /// an unresolved thread; library prompts always apply.
    pub fn applies(&self, pr: &PrFacts) -> bool {
        match self.id.as_str() {
            "fix-failing-check" => pr.failing,
            "address-review-comments" => pr.unresolved,
            _ => true,
        }
    }

    /// Whether the text names the threads and the failing log, which each
    /// take a call to the forge.
    fn wants(&self) -> (bool, bool) {
        let vars = template::user_vars(&self.body);
        (
            vars.contains(&"pr.comments"),
            vars.contains(&"pr.failed_log"),
        )
    }
}

/// Fills in a PR's context for `action`, asking the forge only for what
/// its text uses.
pub fn context(
    forge: &dyn Forge,
    pr: &PrFacts,
    action: &SendAction,
) -> Result<PrContext, ForgeError> {
    let (wants_comments, wants_log) = action.wants();
    let comments = if wants_comments {
        comments(&forge.threads(&pr.item)?)
    } else {
        String::new()
    };
    let failed_log = if wants_log {
        failed_log(forge, &pr.item, &forge.checks(&pr.item)?)?
    } else {
        String::new()
    };
    Ok(PrContext {
        repo: pr.item.repo.clone(),
        number: pr.item.number,
        title: pr.title.clone(),
        branch: pr.branch.clone(),
        comments,
        failed_log,
    })
}

/// Each unresolved thread: where it is, the end of its hunk, and what was
/// said.
pub fn comments(threads: &[Thread]) -> String {
    let mut out = Vec::new();
    for thread in threads.iter().filter(|t| !t.resolved) {
        let mut text = format!("{}\n", thread.place());
        if !thread.hunk.is_empty() {
            text.push_str(&format!("```diff\n{}\n```\n", thread.hunk.join("\n")));
        }
        for comment in &thread.comments {
            let mut lines = comment.body.trim().lines();
            text.push_str(&format!(
                "- {}: {}\n",
                comment.author,
                lines.next().unwrap_or_default()
            ));
            for more in lines {
                text.push_str(&format!("  {more}\n"));
            }
        }
        out.push(text);
    }
    out.join("\n").trim_end().to_owned()
}

/// The most lines kept before and after the failing log's first `##[error]`.
const LOG_BEFORE: usize = 60;
const LOG_AFTER: usize = 20;
/// The excerpt's cap, so a send stays a readable paste.
const LOG_BYTES: usize = 12_000;

/// The first failed Actions job's log around its first error, headed with
/// the job's name.
fn failed_log(
    forge: &dyn Forge,
    item: &ItemRef,
    checks: &[CheckGroup],
) -> Result<String, ForgeError> {
    let failed = checks.iter().find_map(|group| {
        group.run?;
        let job = group.jobs.iter().find(|j| j.outcome == Outcome::Failed)?;
        Some((format!("{} / {}", group.name, job.name), job.id?))
    });
    let Some((name, id)) = failed else {
        return Ok("(no failed GitHub Actions job has a log to show)".to_owned());
    };
    let log = forge.job_log(item, id)?.text();
    Ok(format!("{name}:\n\n```\n{}\n```", around_first_error(&log)))
}

/// The failing step's lines up to a little past the first `##[error]`, or
/// the tail, at most [`LOG_BYTES`] long. GitHub opens each step with
/// `##[group]Run …` and ends the job with `Post job cleanup.`.
pub fn around_first_error(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let error = lines.iter().position(|l| l.starts_with("##[error]"));
    let (from, to) = match error {
        Some(at) => {
            let step = lines[..at]
                .iter()
                .rposition(|l| l.starts_with("##[group]Run "))
                .unwrap_or(0);
            let cleanup = lines[at..]
                .iter()
                .position(|l| l.starts_with("Post job cleanup."))
                .map_or(lines.len(), |n| at + n);
            (
                step.max(at.saturating_sub(LOG_BEFORE)),
                cleanup.min(at + LOG_AFTER + 1),
            )
        }
        None => (
            lines.len().saturating_sub(LOG_BEFORE + LOG_AFTER),
            lines.len(),
        ),
    };
    let mut kept: Vec<&str> = lines[from..to].to_vec();
    while kept.iter().map(|l| l.len() + 1).sum::<usize>() > LOG_BYTES && kept.len() > 1 {
        kept.remove(0);
    }
    kept.join("\n")
}

/// The send menu for a PR: the built-ins (or their library overrides),
/// then library prompts tagged `pr`, minus anything `[pulls] hide` names.
pub fn actions(lib: &Library, config: &PullsConfig) -> Vec<SendAction> {
    let override_id = |id: &str| format!("pr-{id}");
    let built_in = BUILT_IN.iter().map(|b| {
        let custom = override_id(b.id)
            .parse::<PromptId>()
            .ok()
            .and_then(|id| lib.get(&id));
        match custom {
            Some(prompt) => SendAction {
                id: b.id.to_owned(),
                // A prompt without a title is titled with its id.
                title: if prompt.title == prompt.id.as_str() {
                    b.title.to_owned()
                } else {
                    prompt.title.clone()
                },
                body: prompt.body.clone(),
                source: Source::Customized(prompt.id.clone()),
            },
            None => SendAction {
                id: b.id.to_owned(),
                title: b.title.to_owned(),
                body: Template::parse(&b.body.replace("{{checkout}}", CHECKOUT)),
                source: Source::BuiltIn,
            },
        }
    });
    let tagged = lib
        .prompts
        .iter()
        .filter(|p| p.tags.iter().any(|t| t == "pr"))
        .filter(|p| !BUILT_IN.iter().any(|b| override_id(b.id) == p.id.as_str()))
        .map(|p| SendAction {
            id: p.id.to_string(),
            title: p.title.clone(),
            body: p.body.clone(),
            source: Source::Library(p.id.clone()),
        });
    built_in
        .chain(tagged)
        .filter(|a| !config.hide.contains(&a.id))
        .collect()
}

/// The ids `[pulls] hide` names that no send action has, so they hide
/// nothing.
pub fn unknown_hidden(lib: &Library, config: &PullsConfig) -> Vec<String> {
    let known = actions(lib, &PullsConfig::default());
    config
        .hide
        .iter()
        .filter(|id| !known.iter().any(|a| &a.id == *id))
        .cloned()
        .collect()
}

/// The action's text for this PR. `{{branch}}` is the PR's branch; the
/// other builtins resolve as they do for a paste.
pub fn render(action: &SendAction, pr: &PrContext) -> String {
    let cwd = std::env::current_dir().ok();
    let mut builtins = vars::resolve(
        action.body.builtins().filter(|b| *b != Builtin::Branch),
        cwd.as_deref(),
    );
    builtins.insert(Builtin::Branch, pr.branch.clone());
    let user = [
        ("pr.repo", pr.repo.to_string()),
        ("pr.number", pr.number.to_string()),
        ("pr.title", pr.title.clone()),
        ("pr.branch", pr.branch.clone()),
        ("pr.comments", pr.comments.clone()),
        ("pr.failed_log", pr.failed_log.clone()),
    ]
    .map(|(name, value)| (name.to_owned(), value));
    template::render(
        &action.body,
        &Bindings {
            builtins: &builtins,
            user: &user,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::store::{Usage, parse_prompt};

    fn library(files: &[(&str, &str)]) -> Library {
        Library {
            prompts: files
                .iter()
                .map(|(id, text)| parse_prompt(id.parse().unwrap(), text).unwrap())
                .collect(),
            usage: Usage::default(),
        }
    }

    fn pr() -> PrContext {
        PrContext {
            repo: "cli/cli".parse().unwrap(),
            number: 42,
            title: "Fix the pager".into(),
            branch: "fix-pager".into(),
            comments: "src/pager.go:12 — handle EOF".into(),
            failed_log: "FAIL TestPager".into(),
        }
    }

    fn ids(actions: &[SendAction]) -> Vec<&str> {
        actions.iter().map(|a| a.id.as_str()).collect()
    }

    fn facts(failing: bool, unresolved: bool) -> PrFacts {
        PrFacts {
            item: ItemRef {
                repo: "o/r".parse().unwrap(),
                number: 3,
            },
            title: "Add multiply".into(),
            branch: "add-multiply".into(),
            failing,
            unresolved,
        }
    }

    fn thread(line: u32, resolved: bool, said: &[(&str, &str)]) -> Thread {
        Thread {
            id: format!("t{line}"),
            path: "src/app.rs".into(),
            line: Some(line),
            resolved,
            outdated: false,
            hunk: vec![" pub fn shout() {".into(), "+    text.trim()".into()],
            comments: said
                .iter()
                .map(|(author, body)| crate::forge::ThreadComment {
                    author: (*author).into(),
                    body: (*body).into(),
                    at: "2026-12-06T00:00:00Z".parse().unwrap(),
                    url: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn the_built_ins_show_only_when_they_apply() {
        let lib = library(&[("pr-review", "---\ntags: [pr]\n---\nReview it.")]);
        let shown = |failing, unresolved| -> Vec<String> {
            actions(&lib, &PullsConfig::default())
                .into_iter()
                .filter(|a| a.applies(&facts(failing, unresolved)))
                .map(|a| a.id)
                .collect()
        };
        assert_eq!(shown(false, false), ["pr-review"]);
        assert_eq!(shown(true, false), ["fix-failing-check", "pr-review"]);
        assert_eq!(shown(false, true), ["address-review-comments", "pr-review"]);
    }

    #[test]
    fn comments_list_each_unresolved_thread_with_its_hunk_and_replies() {
        let threads = [
            thread(
                10,
                false,
                &[("ann", "trim strips newlines?"), ("bob", "yes\non purpose")],
            ),
            thread(12, true, &[("ann", "resolved one")]),
            thread(14, false, &[("ann", "whisper needs a test")]),
        ];
        assert_eq!(
            comments(&threads),
            "src/app.rs:10\n```diff\n pub fn shout() {\n+    text.trim()\n```\n\
             - ann: trim strips newlines?\n- bob: yes\n  on purpose\n\n\
             src/app.rs:14\n```diff\n pub fn shout() {\n+    text.trim()\n```\n\
             - ann: whisper needs a test"
        );
    }

    #[test]
    fn the_failed_log_is_cut_around_its_first_error() {
        let mut log: Vec<String> = (0..200).map(|n| format!("line {n}")).collect();
        log[150] = "##[error]Process completed with exit code 1.".into();
        log[160] = "##[error]second".into();
        let cut = around_first_error(&log.join("\n"));
        let lines: Vec<&str> = cut.lines().collect();
        assert_eq!(lines.first(), Some(&"line 90"));
        assert_eq!(lines[60], "##[error]Process completed with exit code 1.");
        assert_eq!(lines.last(), Some(&"line 170"));

        log[20] = "##[group]Run cargo build".into();
        log[140] = "##[group]Run cargo test".into();
        log[158] = "Post job cleanup.".into();
        let step = around_first_error(&log.join("\n"));
        let lines: Vec<&str> = step.lines().collect();
        assert_eq!(lines.first(), Some(&"##[group]Run cargo test"));
        assert_eq!(lines.last(), Some(&"line 157"));

        let no_error = around_first_error(&log[..100].join("\n"));
        assert_eq!(no_error.lines().last(), Some("line 99"));
        let long: String = (0..100)
            .map(|n| format!("{n} {}\n", "x".repeat(500)))
            .collect();
        assert!(around_first_error(&long).len() <= LOG_BYTES);
    }

    #[test]
    fn context_asks_the_forge_only_for_what_the_text_uses() {
        use crate::forge::{CheckJob, fake::Fake};
        let job = |id, outcome| CheckJob {
            id: Some(id),
            name: format!("job {id}"),
            outcome,
            started: None,
            finished: None,
            url: None,
            steps: Vec::new(),
        };
        let forge = Fake {
            threads: vec![thread(10, false, &[("ann", "why?")])],
            checks: vec![
                CheckGroup {
                    name: "Other app".into(),
                    run: None,
                    number: None,
                    attempt: None,
                    commit: "c0ffee".into(),
                    jobs: vec![job(1, Outcome::Failed)],
                },
                CheckGroup {
                    name: "ci".into(),
                    run: Some(9),
                    number: None,
                    attempt: None,
                    commit: "c0ffee".into(),
                    jobs: vec![job(2, Outcome::Passed), job(3, Outcome::Failed)],
                },
            ],
            logs: [(
                3,
                "running tests\nerror: test_parse_rows failed\n##[error]exit 1\n".to_owned(),
            )]
            .into(),
            ..Fake::default()
        };
        let all = actions(&library(&[]), &PullsConfig::default());
        let pr = facts(true, true);
        let review = context(&forge, &pr, &all[0]).unwrap();
        assert!(review.comments.starts_with("src/app.rs:10"), "{review:?}");
        assert_eq!(review.failed_log, "");
        let fix = context(&forge, &pr, &all[1]).unwrap();
        assert_eq!(fix.comments, "");
        assert_eq!(
            fix.failed_log,
            "ci / job 3:\n\n```\nrunning tests\nerror: test_parse_rows failed\n##[error]exit 1\n```"
        );
        assert_eq!((fix.branch.as_str(), fix.number), ("add-multiply", 3));
        assert!(render(&all[1], &fix).contains("test_parse_rows failed"));
    }

    #[test]
    fn the_built_ins_work_with_an_empty_library() {
        let actions = actions(&library(&[]), &PullsConfig::default());
        assert_eq!(
            ids(&actions),
            ["address-review-comments", "fix-failing-check"]
        );
        assert!(actions.iter().all(|a| a.source == Source::BuiltIn));

        let text = render(&actions[0], &pr());
        assert!(text.contains("cli/cli#42 (\"Fix the pager\")"), "{text}");
        assert!(text.contains("`fix-pager`"), "{text}");
        assert!(text.ends_with("src/pager.go:12 — handle EOF"), "{text}");
        assert!(!text.contains("{{"), "{text}");

        let text = render(&actions[1], &pr());
        assert!(text.ends_with("FAIL TestPager"), "{text}");
        assert!(!text.contains("{{"), "{text}");
    }

    #[test]
    fn a_library_prompt_named_pr_action_overrides_the_built_in() {
        let lib = library(&[(
            "pr-fix-failing-check",
            "---\ntitle: Fix CI\n---\nFix {{pr.repo}}#{{pr.number}} on {{branch}}:\n{{pr.failed_log}}",
        )]);
        let actions = actions(&lib, &PullsConfig::default());
        assert_eq!(
            ids(&actions),
            ["address-review-comments", "fix-failing-check"]
        );
        let fix = &actions[1];
        assert_eq!(fix.title, "Fix CI");
        assert_eq!(
            fix.source,
            Source::Customized("pr-fix-failing-check".parse().unwrap())
        );
        assert_eq!(
            render(fix, &pr()),
            "Fix cli/cli#42 on fix-pager:\nFAIL TestPager"
        );

        let untitled = library(&[("pr-fix-failing-check", "Fix it.")]);
        let fix = &super::actions(&untitled, &PullsConfig::default())[1];
        assert_eq!(fix.title, "Fix failing check");
    }

    #[test]
    fn deleting_the_override_brings_the_built_in_back() {
        let custom = library(&[("pr-address-review-comments", "Mine.")]);
        assert_eq!(
            render(&actions(&custom, &PullsConfig::default())[0], &pr()),
            "Mine."
        );
        let deleted = library(&[]);
        let action = &actions(&deleted, &PullsConfig::default())[0];
        assert_eq!(action.source, Source::BuiltIn);
        assert!(render(action, &pr()).starts_with("Please address"));
    }

    #[test]
    fn prompts_tagged_pr_join_the_menu_and_hide_drops_any_action() {
        let lib = library(&[
            (
                "pr-review",
                "---\ntitle: Review it\ntags: [pr]\n---\nReview {{pr.title}}.",
            ),
            ("notes", "---\ntags: [docs]\n---\nNotes."),
        ]);
        let all = actions(&lib, &PullsConfig::default());
        assert_eq!(
            ids(&all),
            ["address-review-comments", "fix-failing-check", "pr-review"]
        );
        assert_eq!(render(&all[2], &pr()), "Review Fix the pager.");

        let config = PullsConfig {
            hide: vec!["fix-failing-check".into(), "pr-review".into()],
            ..PullsConfig::default()
        };
        assert_eq!(ids(&actions(&lib, &config)), ["address-review-comments"]);
    }
}

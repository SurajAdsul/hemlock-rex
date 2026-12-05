//! Send-to-agent prompts for a PR (decision 10). The wording ships in the
//! binary; a library prompt named `pr-<action>` overrides it, deleting
//! that prompt brings the built-in back, and `[pulls] hide` drops an
//! action from the menu. Library prompts tagged `pr` join the menu too.

use crate::config::PullsConfig;
use crate::forge::RepoId;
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
    /// The tail of the failing job's log.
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

#[derive(Debug, Clone)]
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
               The end of the failing job's log:\n\n{{pr.failed_log}}",
    },
];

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

//! Ordering the library for the picker: what matches the search, then what
//! suits the program in the pane, then what you use often and lately.

use super::model::Prompt;
use super::store::{Library, Use};
use super::template::Segment;
use crate::agent::clis::App;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::cmp::Reverse;

const APP_BONUS: f64 = 40.0;
const FRECENCY_CAP: f64 = 30.0;
const HALF_LIFE_DAYS: f64 = 14.0;

/// Where the search found a prompt. A match in its title, id or tags
/// always ranks above one found only in its body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Found {
    Named,
    InBody,
}

/// The prompts to show for `query`, best first. With no query, pinned
/// prompts lead in slot order.
pub fn rank<'a>(lib: &'a Library, query: &str, app: &App, now: i64) -> Vec<&'a Prompt> {
    let query = query.trim();
    let named = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    // Fuzzy matching across a whole body finds almost any short query, so
    // the body has to contain each word as typed.
    let in_body = Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Substring,
    );
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf = Vec::new();

    let mut scored: Vec<(Found, f64, &Prompt)> = lib
        .prompts
        .iter()
        .filter_map(|prompt| {
            let (found, fuzzy) = if query.is_empty() {
                (Found::Named, 0)
            } else {
                let name = format!("{} {} {}", prompt.title, prompt.id, prompt.tags.join(" "));
                match named.score(Utf32Str::new(&name, &mut buf), &mut matcher) {
                    Some(score) => (Found::Named, score),
                    None => {
                        let body = body_text(prompt);
                        let score = in_body.score(Utf32Str::new(&body, &mut buf), &mut matcher)?;
                        (Found::InBody, score)
                    }
                }
            };
            let app_bonus = if prompt.apps.contains(app) {
                APP_BONUS
            } else {
                0.0
            };
            let used = lib
                .usage
                .of(&prompt.id)
                .map_or(0.0, |u| frecency_bonus(u, now));
            Some((found, f64::from(fuzzy) + app_bonus + used, prompt))
        })
        .collect();

    scored.sort_by(|(a_found, a_score, a), (b_found, b_score, b)| {
        let pin = |p: &Prompt| match (query.is_empty(), p.pinned) {
            (true, Some(slot)) => Some(Reverse(slot)),
            _ => None,
        };
        pin(b)
            .cmp(&pin(a))
            .then(a_found.cmp(b_found))
            .then(b_score.total_cmp(a_score))
            .then_with(|| a.title.cmp(&b.title))
    });
    scored.into_iter().map(|(_, _, p)| p).collect()
}

/// The body's own words, without its `{{variables}}`.
fn body_text(prompt: &Prompt) -> String {
    prompt
        .body
        .segments()
        .iter()
        .filter_map(|s| match s {
            Segment::Text(text) => Some(text.as_str()),
            Segment::Var(_) => None,
        })
        .collect()
}

/// Uses decay by half every two weeks; the bonus saturates, so habit can
/// lift a prompt but never outvote a clearly better search match.
fn frecency_bonus(used: Use, now: i64) -> f64 {
    let age_days = (now - used.last_used).max(0) as f64 / 86_400.0;
    let weight = f64::from(used.count) * 0.5_f64.powf(age_days / HALF_LIFE_DAYS);
    FRECENCY_CAP * weight / (weight + 3.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::store::{Usage, parse_prompt};

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_000 * DAY;

    fn prompt(id: &str, front: &str) -> Prompt {
        with_body(id, front, "body")
    }

    fn with_body(id: &str, front: &str, body: &str) -> Prompt {
        parse_prompt(id.parse().unwrap(), &format!("---\n{front}\n---\n{body}")).unwrap()
    }

    fn library(prompts: Vec<Prompt>, usage: &[(&str, u32, i64)]) -> Library {
        let usage = Usage(
            usage
                .iter()
                .map(|(id, count, last_used)| {
                    (
                        id.to_string(),
                        Use {
                            count: *count,
                            last_used: *last_used,
                        },
                    )
                })
                .collect(),
        );
        Library { prompts, usage }
    }

    fn ids(ranked: Vec<&Prompt>) -> Vec<&str> {
        ranked.into_iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn pinned_prompts_lead_in_slot_order_when_not_searching() {
        let lib = library(
            vec![
                prompt("a", "title: A"),
                prompt("b", "pinned: 2"),
                prompt("c", "pinned: 1"),
            ],
            &[("a", 50, NOW)],
        );
        assert_eq!(ids(rank(&lib, "", &App::Shell, NOW)), ["c", "b", "a"]);
    }

    #[test]
    fn prompts_for_the_panes_program_rank_first() {
        let lib = library(
            vec![
                prompt("for-shell", "title: Deploy\napps: [shell]"),
                prompt("for-claude", "title: Deploy\napps: [claude]"),
            ],
            &[],
        );
        assert_eq!(
            ids(rank(&lib, "", &App::named("claude"), NOW)),
            ["for-claude", "for-shell"]
        );
        assert_eq!(
            ids(rank(&lib, "deploy", &App::Shell, NOW)),
            ["for-shell", "for-claude"]
        );
    }

    #[test]
    fn often_and_lately_used_prompts_rank_higher() {
        let lib = library(
            vec![
                prompt("rare", "title: Same"),
                prompt("often", "title: Same"),
                prompt("stale", "title: Same"),
            ],
            &[
                ("rare", 1, NOW),
                ("often", 9, NOW),
                ("stale", 9, NOW - 120 * DAY),
            ],
        );
        assert_eq!(
            ids(rank(&lib, "", &App::Shell, NOW)),
            ["often", "rare", "stale"]
        );
    }

    #[test]
    fn search_drops_what_doesnt_match_and_finds_tags() {
        let lib = library(
            vec![
                prompt("review", "title: Review branch\ntags: [git]"),
                prompt("standup", "title: Standup"),
            ],
            &[],
        );
        assert_eq!(ids(rank(&lib, "rvw", &App::Shell, NOW)), ["review"]);
        assert_eq!(ids(rank(&lib, "git", &App::Shell, NOW)), ["review"]);
        assert!(rank(&lib, "zzz", &App::Shell, NOW).is_empty());
    }

    #[test]
    fn search_finds_words_in_the_body_but_ranks_names_first() {
        let lib = library(
            vec![
                with_body(
                    "notes",
                    "title: Release notes\napps: [shell]",
                    "Write notes for the deploy to {{env}}.",
                ),
                prompt("ship", "title: Deploy"),
                with_body("other", "title: Other", "Nothing relevant."),
            ],
            &[("notes", 50, NOW)],
        );
        assert_eq!(
            ids(rank(&lib, "deploy", &App::Shell, NOW)),
            ["ship", "notes"],
            "a title match outranks a body match, even one that suits the pane and is used more"
        );
        assert_eq!(ids(rank(&lib, "the deploy", &App::Shell, NOW)), ["notes"]);
    }

    #[test]
    fn body_search_needs_each_word_as_typed() {
        let lib = library(
            vec![with_body("a", "title: A", "Review the branch and report.")],
            &[],
        );
        assert!(
            rank(&lib, "rvw", &App::Shell, NOW).is_empty(),
            "no fuzzy matching in bodies"
        );
        assert!(
            rank(&lib, "env", &App::Shell, NOW).is_empty(),
            "variable names aren't body text"
        );
        assert_eq!(ids(rank(&lib, "REPORT branch", &App::Shell, NOW)), ["a"]);
    }
}

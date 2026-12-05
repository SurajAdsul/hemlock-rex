//! Prompt bodies with `{{variables}}`.
//!
//! `{{cwd}}`, `{{branch}}`, `{{clipboard}}` and `{{date}}` are filled in by
//! HemLock; any other `{{name}}` (dots allowed, as in `{{pr.title}}`) is
//! asked for in the picker's form, or filled by the feature sending it.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(Vec<Segment>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Var(Var),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Var {
    Builtin(Builtin),
    User(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Builtin {
    Cwd,
    Branch,
    Clipboard,
    Date,
}

impl Builtin {
    fn named(name: &str) -> Option<Builtin> {
        match name {
            "cwd" => Some(Builtin::Cwd),
            "branch" => Some(Builtin::Branch),
            "clipboard" => Some(Builtin::Clipboard),
            "date" => Some(Builtin::Date),
            _ => None,
        }
    }
}

/// The values the builtins resolved to for this paste.
pub type Builtins = BTreeMap<Builtin, String>;

/// Everything `render` fills in. A variable with no value renders empty.
pub struct Bindings<'a> {
    pub builtins: &'a Builtins,
    pub user: &'a [(String, String)],
}

impl Template {
    /// Never fails: anything that isn't a well-formed `{{name}}` stays text.
    pub fn parse(source: &str) -> Template {
        let mut segments = Vec::new();
        let mut text = String::new();
        let mut rest = source;
        while let Some(open) = rest.find("{{") {
            let after = &rest[open + 2..];
            let var = after.find("}}").and_then(|close| {
                let name = after[..close].trim();
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
                valid.then_some((name, close))
            });
            match var {
                Some((name, close)) => {
                    text.push_str(&rest[..open]);
                    if !text.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut text)));
                    }
                    let var = match Builtin::named(name) {
                        Some(b) => Var::Builtin(b),
                        None => Var::User(name.to_owned()),
                    };
                    segments.push(Segment::Var(var));
                    rest = &after[close + 2..];
                }
                None => {
                    text.push_str(&rest[..open + 2]);
                    rest = after;
                }
            }
        }
        text.push_str(rest);
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Template(segments)
    }

    pub fn segments(&self) -> &[Segment] {
        &self.0
    }

    pub fn builtins(&self) -> impl Iterator<Item = Builtin> + '_ {
        self.0.iter().filter_map(|s| match s {
            Segment::Var(Var::Builtin(b)) => Some(*b),
            _ => None,
        })
    }
}

/// The fields the fill form asks for, in order of first use, each once.
pub fn user_vars(t: &Template) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for segment in &t.0 {
        if let Segment::Var(Var::User(name)) = segment
            && !names.contains(&name.as_str())
        {
            names.push(name);
        }
    }
    names
}

pub fn render(t: &Template, b: &Bindings) -> String {
    let mut out = String::new();
    for segment in &t.0 {
        match segment {
            Segment::Text(text) => out.push_str(text),
            Segment::Var(Var::Builtin(builtin)) => {
                out.push_str(b.builtins.get(builtin).map_or("", String::as_str))
            }
            Segment::Var(Var::User(name)) => out.push_str(
                b.user
                    .iter()
                    .find(|(n, _)| n == name)
                    .map_or("", |(_, v)| v.as_str()),
            ),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_with(source: &str, builtins: &[(Builtin, &str)], user: &[(&str, &str)]) -> String {
        let builtins: Builtins = builtins.iter().map(|(b, v)| (*b, v.to_string())).collect();
        let user: Vec<(String, String)> = user
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        render(
            &Template::parse(source),
            &Bindings {
                builtins: &builtins,
                user: &user,
            },
        )
    }

    #[test]
    fn fills_builtins_and_user_vars() {
        assert_eq!(
            render_with(
                "Review {{branch}} in {{ cwd }} on {{date}}: {{focus}}",
                &[
                    (Builtin::Branch, "main"),
                    (Builtin::Cwd, "/src"),
                    (Builtin::Date, "2026-12-05")
                ],
                &[("focus", "the parser")],
            ),
            "Review main in /src on 2026-12-05: the parser"
        );
    }

    #[test]
    fn user_vars_are_listed_once_in_order_of_first_use() {
        let t = Template::parse("{{b}} {{cwd}} {{a}} {{b}} {{clipboard}} {{a}}");
        assert_eq!(user_vars(&t), ["b", "a"]);
    }

    #[test]
    fn the_same_variable_gets_the_same_value_everywhere() {
        assert_eq!(render_with("{{x}}-{{x}}", &[], &[("x", "1")]), "1-1");
    }

    #[test]
    fn malformed_braces_stay_as_text() {
        let source = "a {{ not closed, {{}} and {{two words}} and {single}";
        assert_eq!(render_with(source, &[], &[]), source);
        assert!(user_vars(&Template::parse(source)).is_empty());
    }

    #[test]
    fn dotted_names_are_variables() {
        let t = Template::parse("{{pr.repo}}#{{ pr.number }}");
        assert_eq!(user_vars(&t), ["pr.repo", "pr.number"]);
        assert_eq!(
            render_with(
                "{{pr.repo}}#{{pr.number}}",
                &[],
                &[("pr.repo", "cli/cli"), ("pr.number", "7")]
            ),
            "cli/cli#7"
        );
    }

    #[test]
    fn a_variable_with_no_value_renders_empty() {
        assert_eq!(render_with("[{{clipboard}}][{{name}}]", &[], &[]), "[][]");
    }

    #[test]
    fn reports_which_builtins_it_needs() {
        let t = Template::parse("{{date}} {{x}} {{cwd}}");
        assert_eq!(
            t.builtins().collect::<Vec<_>>(),
            [Builtin::Date, Builtin::Cwd]
        );
    }
}

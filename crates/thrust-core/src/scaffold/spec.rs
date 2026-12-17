//! Checks of a plan's `interfaces.spec` entries before they are scaffolded. Pure.

use std::collections::BTreeMap;

use super::sig::{is_ident, is_keyword};
use crate::plan::{PlanFile, SpecKind};

/// One thing wrong with the plan's `interfaces.spec`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecProblem {
    /// Where in the plan, e.g. `tasks[a].interfaces.spec[0].name`.
    pub path: String,
    pub message: String,
    /// The task keys involved.
    pub tasks: Vec<String>,
}

type Groups = BTreeMap<(&'static str, String), Vec<(String, Option<String>)>>;

fn rust_kind(k: SpecKind) -> bool {
    matches!(k, SpecKind::Fn | SpecKind::Type | SpecKind::Trait)
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = s.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        if c.is_ascii_uppercase() {
            let prev_lower =
                i > 0 && (cs[i - 1].is_ascii_lowercase() || cs[i - 1].is_ascii_digit());
            let acronym_end = i > 0
                && cs[i - 1].is_ascii_uppercase()
                && cs.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if (prev_lower || acronym_end) && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn at_problem(at: &str) -> Option<&'static str> {
    let a = at.replace('\\', "/");
    let bytes = a.as_bytes();
    if a.starts_with('/') || (bytes.len() >= 2 && bytes[1] == b':') {
        return Some("`at` must be inside the repo, not an absolute path");
    }
    if a.split('/').any(|p| p == "..") {
        return Some("`at` must be inside the repo, not climb out with `..`");
    }
    None
}

/// Every problem of the plan's `interfaces.spec` entries: bad names, snake_case collisions,
/// fns and routes without exactly one implementer, and `at` paths outside the repo or not `.rs`.
pub fn check_spec(plan: &PlanFile) -> Vec<SpecProblem> {
    let mut out = Vec::new();
    // (kind tag, name) -> [(task, implementer)]
    let mut groups: Groups = BTreeMap::new();
    // snake form -> [(original name, task)]
    let mut snakes: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    for task in &plan.tasks {
        for (i, s) in task.interface_spec().iter().enumerate() {
            let at_path = |f: &str| format!("tasks[{}].interfaces.spec[{i}].{f}", task.key);
            let mut problem = |f: &str, message: String| {
                out.push(SpecProblem {
                    path: at_path(f),
                    message,
                    tasks: vec![task.key.clone()],
                });
            };
            if rust_kind(s.kind) {
                if !is_ident(&s.name) {
                    problem("name", format!("`{}` is not an identifier", s.name));
                } else if is_keyword(&s.name) {
                    problem("name", format!("`{}` is a keyword", s.name));
                } else {
                    snakes
                        .entry(snake(&s.name))
                        .or_default()
                        .push((s.name.clone(), task.key.clone()));
                }
                if let Some(at) = &s.at {
                    if let Some(why) = at_problem(at) {
                        problem("at", format!("{why}: `{at}`"));
                    } else if !at.ends_with(".rs") {
                        problem("at", format!("`at` must end in .rs: `{at}`"));
                    }
                }
            }
            let tag = match s.kind {
                SpecKind::Fn => "fn",
                SpecKind::HttpRoute => "route",
                _ => continue,
            };
            if s.implementer.is_none() {
                problem(
                    "implementer",
                    format!("{tag} `{}` has no implementer", s.name),
                );
            }
            groups
                .entry((tag, s.name.clone()))
                .or_default()
                .push((task.key.clone(), s.implementer.clone()));
        }
    }

    for ((tag, name), entries) in groups {
        let mut who: Vec<String> = entries.iter().filter_map(|e| e.1.clone()).collect();
        who.sort();
        who.dedup();
        if who.len() > 1 {
            out.push(SpecProblem {
                path: format!("interfaces.spec.{name}.implementer"),
                message: format!(
                    "{tag} `{name}` has more than one implementer: {}",
                    who.join(", ")
                ),
                tasks: who,
            });
        }
    }

    for (_, entries) in snakes {
        let mut names: Vec<&str> = entries.iter().map(|e| e.0.as_str()).collect();
        names.sort();
        names.dedup();
        if names.len() > 1 {
            let mut tasks: Vec<String> = entries.iter().map(|e| e.1.clone()).collect();
            tasks.sort();
            tasks.dedup();
            out.push(SpecProblem {
                path: format!("interfaces.spec.{}.name", names[0]),
                message: format!("names collide in snake_case: {}", names.join(", ")),
                tasks,
            });
        }
    }
    out
}

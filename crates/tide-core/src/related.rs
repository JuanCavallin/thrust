//! Related-work matcher: scores board tasks and their commit evidence against a
//! text/paths/symbols query (spec §2, related-work). Ported from
//! `board-core/src/relatedWork.ts`; scores match it within 1e-9 on `related-cases.json`.
//! Pure and deterministic. Callers render hits as untrusted data.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::scope::{Scope, overlaps};
use crate::state::TaskStatus;

/// A board task as the matcher sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedTask {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub title: String,
    pub acceptance: String,
    pub write_scope: Vec<String>,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<String>,
}

/// A commit attributed to a task, with the paths it touched and the symbols it defined.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedCommit {
    pub task_id: String,
    pub sha: String,
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RelatedQuery {
    pub text: Option<String>,
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
    pub exclude_task_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strength {
    Weak,
    Strong,
}

/// Per-signal scores in `[0, 1]`; `None` when the query had no such input.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Signals {
    pub text: Option<f64>,
    pub paths: Option<f64>,
    pub symbols: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedHit {
    pub task_id: String,
    pub status: TaskStatus,
    /// Weighted score rounded to 2 decimals, as TS does.
    pub score: f64,
    pub strength: Strength,
    /// Why the task matched.
    pub signals: Signals,
    /// The task's commit shas in the order given (newest first), at most 3.
    pub shas: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub weak: f64,
    pub strong: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Weights {
    pub text: f64,
    pub paths: f64,
    pub symbols: f64,
}

pub const THRESHOLDS: Thresholds = Thresholds {
    weak: 0.3,
    strong: 0.7,
};
pub const WEIGHTS: Weights = Weights {
    text: 0.5,
    paths: 0.35,
    symbols: 0.15,
};
pub const MAX_RELATED: usize = 5;

const MAX_SHAS: usize = 3;

/// Copied from `relatedWork.ts` (itself the api's command stopwords plus filler verbs).
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "in", "is", "it", "of",
    "on", "or", "that", "the", "this", "to", "was", "with", "add", "fix", "make", "use", "should",
    "can", "also", "please",
];

/// Drop `suffix` (adding `replacement`) only when at least 3 characters would remain.
fn strip(word: &str, suffix: &str, replacement: &str) -> Option<String> {
    let rest = word.strip_suffix(suffix)?;
    (rest.len() >= 3).then(|| format!("{rest}{replacement}"))
}

/// `word` is `[a-z0-9]+`, so byte lengths are character lengths.
fn stem(word: &str) -> String {
    if let Some(w) = strip(word, "ies", "y") {
        return w;
    }
    if let Some(w) = strip(word, "ing", "").or_else(|| strip(word, "ed", "")) {
        return w;
    }
    let es_stem = ["ses", "xes", "zes", "ches", "shes"]
        .iter()
        .any(|s| word.ends_with(s));
    if es_stem && let Some(w) = strip(word, "es", "") {
        return w;
    }
    if !word.ends_with("ss")
        && let Some(w) = strip(word, "s", "")
    {
        return w;
    }
    word.to_owned()
}

/// Insert the spaces of TS's `/([a-z0-9])([A-Z])/g` then `/([A-Z]+)([A-Z][a-z])/g`.
fn split_camel(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut first = Vec::with_capacity(c.len() + 8);
    let mut i = 0;
    while i < c.len() {
        first.push(c[i]);
        if (c[i].is_ascii_lowercase() || c[i].is_ascii_digit())
            && c.get(i + 1).is_some_and(char::is_ascii_uppercase)
        {
            first.push(' ');
            first.push(c[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }
    // An uppercase run followed by a lowercase letter: the regex can only split before the
    // run's last capital, and a run that fails at its start fails at every later position.
    let c = first;
    let mut out = String::with_capacity(c.len() + 8);
    let mut i = 0;
    while i < c.len() {
        let run = c[i..]
            .iter()
            .take_while(|ch| ch.is_ascii_uppercase())
            .count();
        if run >= 2 && c.get(i + run).is_some_and(char::is_ascii_lowercase) {
            out.extend(&c[i..i + run - 1]);
            out.push(' ');
            out.extend(&c[i + run - 1..=i + run]);
            i += run + 1;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// Split camelCase, lowercase, drop stopwords, stem, keep tokens of 3+ characters.
pub fn related_tokens(text: &str) -> BTreeSet<String> {
    let spaced = split_camel(text).to_lowercase();
    spaced
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|raw| !raw.is_empty() && !STOPWORDS.contains(raw))
        .map(stem)
        .filter(|w| w.len() >= 3)
        .collect()
}

fn document_tokens(task: &RelatedTask) -> BTreeSet<String> {
    let mut parts = vec![task.title.as_str(), task.acceptance.as_str()];
    parts.extend(task.criteria.iter().map(String::as_str));
    related_tokens(&parts.join(" "))
}

/// JS `Math.round(n * 100) / 100` (ties toward +infinity).
fn round2(n: f64) -> f64 {
    let x = n * 100.0;
    let f = x.floor();
    (if x - f >= 0.5 { f + 1.0 } else { f }) / 100.0
}

/// `globsOverlap`: a glob that does not parse as a repo-relative glob overlaps nothing.
fn globs_overlap(a: &str, b: &str) -> bool {
    match (Scope::parse(&[a], false), Scope::parse(&[b], false)) {
        (Ok(a), Ok(b)) => overlaps(&a, &b),
        _ => false,
    }
}

/// [`find_related_with`] with the default limit and thresholds.
pub fn find_related(
    q: &RelatedQuery,
    tasks: &[RelatedTask],
    commits: &[RelatedCommit],
) -> Vec<RelatedHit> {
    find_related_with(q, tasks, commits, MAX_RELATED, THRESHOLDS)
}

/// Score every non-cancelled, non-excluded task; keep hits at or above `thresholds.weak`,
/// sorted by score descending then task id, at most `limit`.
pub fn find_related_with(
    q: &RelatedQuery,
    tasks: &[RelatedTask],
    commits: &[RelatedCommit],
    limit: usize,
    thresholds: Thresholds,
) -> Vec<RelatedHit> {
    let query_tokens = q.text.as_deref().map(related_tokens).unwrap_or_default();
    if query_tokens.is_empty() && q.paths.is_empty() && q.symbols.is_empty() {
        return Vec::new();
    }
    let excluded: HashSet<&str> = q.exclude_task_ids.iter().map(String::as_str).collect();
    let mut commits_by_task: HashMap<&str, Vec<&RelatedCommit>> = HashMap::new();
    for c in commits {
        commits_by_task.entry(&c.task_id).or_default().push(c);
    }

    let mut hits = Vec::new();
    for task in tasks {
        if task.status == TaskStatus::Cancelled || excluded.contains(task.id.as_str()) {
            continue;
        }
        let task_commits = commits_by_task
            .get(task.id.as_str())
            .map_or(&[][..], Vec::as_slice);
        let doc = document_tokens(task);

        let text = (!query_tokens.is_empty()).then(|| {
            let shared = query_tokens.iter().filter(|t| doc.contains(*t)).count();
            if shared < 2 {
                0.0
            } else {
                shared as f64 / query_tokens.len().min(doc.len()) as f64
            }
        });

        let paths = (!q.paths.is_empty()).then(|| {
            let owned: Vec<&str> = task
                .write_scope
                .iter()
                .chain(task_commits.iter().flat_map(|c| &c.paths))
                .map(String::as_str)
                .collect();
            let overlapping = q
                .paths
                .iter()
                .filter(|p| owned.iter().any(|o| globs_overlap(p, o)))
                .count();
            overlapping as f64 / q.paths.len() as f64
        });

        let mut exact_symbol = false;
        let symbols = (!q.symbols.is_empty()).then(|| {
            let known: HashSet<&str> = task_commits
                .iter()
                .flat_map(|c| &c.symbols)
                .map(String::as_str)
                .collect();
            let found = q
                .symbols
                .iter()
                .filter(|s| {
                    if known.contains(s.as_str()) {
                        exact_symbol = true;
                        return true;
                    }
                    let toks = related_tokens(s);
                    !toks.is_empty() && toks.iter().all(|t| doc.contains(t))
                })
                .count();
            found as f64 / q.symbols.len() as f64
        });

        // Missing path/symbol overlap is absence of evidence, so only positive values count;
        // text counts whenever the query has any, zero included.
        let mut weighted = 0.0;
        let mut weights = 0.0;
        if let Some(t) = text {
            weighted += WEIGHTS.text * t;
            weights += WEIGHTS.text;
        }
        if let Some(p) = paths.filter(|&p| p > 0.0) {
            weighted += WEIGHTS.paths * p;
            weights += WEIGHTS.paths;
        }
        if let Some(s) = symbols.filter(|&s| s > 0.0) {
            weighted += WEIGHTS.symbols * s;
            weights += WEIGHTS.symbols;
        }
        if weights == 0.0 {
            continue;
        }

        let score = round2(weighted / weights);
        if score < thresholds.weak {
            continue;
        }
        // Paths and doc-text symbols alone are circumstantial: only text or an exact commit
        // symbol may make a hit strong (the score itself is unchanged).
        let strong = score >= thresholds.strong && (text.unwrap_or(0.0) > 0.0 || exact_symbol);
        hits.push(RelatedHit {
            task_id: task.id.clone(),
            status: task.status,
            score,
            strength: if strong {
                Strength::Strong
            } else {
                Strength::Weak
            },
            signals: Signals {
                text,
                paths,
                symbols,
            },
            shas: task_commits
                .iter()
                .take(MAX_SHAS)
                .map(|c| c.sha.clone())
                .collect(),
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    hits.truncate(limit);
    hits
}

#[cfg(test)]
mod tests {
    //! `relatedWork.test.ts`, case for case.
    use super::*;

    fn t(id: &str, title: &str) -> RelatedTask {
        RelatedTask {
            id: id.into(),
            key: None,
            title: title.into(),
            acceptance: String::new(),
            write_scope: Vec::new(),
            status: TaskStatus::Ready,
            criteria: Vec::new(),
        }
    }

    fn scoped(mut task: RelatedTask, scope: &[&str]) -> RelatedTask {
        task.write_scope = strings(scope);
        task
    }

    fn text(s: &str) -> RelatedQuery {
        RelatedQuery {
            text: Some(s.into()),
            ..Default::default()
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn ids(hits: &[RelatedHit]) -> Vec<&str> {
        hits.iter().map(|h| h.task_id.as_str()).collect()
    }

    #[test]
    fn non_overlapping_path_does_not_weaken_text() {
        let q = RelatedQuery {
            paths: strings(&["src/queue/**"]),
            ..text("retry failed webhook deliveries with backoff")
        };
        let tasks = [scoped(
            t("T1", "Webhook delivery retries with exponential backoff"),
            &["src/webhooks/**"],
        )];
        let hits = find_related(&q, &tasks, &[]);
        assert_eq!(ids(&hits), ["T1"]);
        assert_eq!(hits[0].strength, Strength::Strong);
        assert_eq!(hits[0].score, 0.8);
        assert_eq!(hits[0].signals.paths, Some(0.0));
    }

    #[test]
    fn reworded_duplicate_is_strong() {
        let hits = find_related(
            &text("retry failed webhook deliveries with backoff"),
            &[t("T1", "Webhook delivery retries with exponential backoff")],
            &[],
        );
        assert_eq!(ids(&hits), ["T1"]);
        assert_eq!(hits[0].strength, Strength::Strong);
    }

    #[test]
    fn long_prompt_does_not_make_unrelated_strong() {
        let prompt = "hey can you also look at the login flow, the tests are flaky and the \
                      dashboard chart colors are off and maybe the docs need an update for \
                      the release";
        let hits = find_related(
            &text(prompt),
            &[
                t("T1", "Webhook delivery retries with exponential backoff"),
                t("T2", "Fix flaky login tests"),
            ],
            &[],
        );
        assert!(hits.iter().all(|h| h.task_id != "T1"));
        assert!(
            hits.iter()
                .all(|h| h.task_id == "T2" || h.strength == Strength::Weak)
        );
    }

    #[test]
    fn paths_alone_are_at_most_weak() {
        let q = RelatedQuery {
            paths: strings(&["src/auth/limit.ts"]),
            ..text("add rate limiting")
        };
        let tasks = [scoped(t("T1", "Fix logout redirect"), &["src/auth/**"])];
        let hits = find_related(&q, &tasks, &[]);
        assert_eq!(ids(&hits), ["T1"]);
        assert_eq!((hits[0].strength, hits[0].score), (Strength::Weak, 0.41));

        let q = RelatedQuery {
            paths: strings(&["src/webhooks/**"]),
            ..Default::default()
        };
        let tasks = [scoped(t("T1", "Anything"), &["src/webhooks/**"])];
        let hits = find_related(&q, &tasks, &[]);
        assert_eq!((hits[0].strength, hits[0].score), (Strength::Weak, 1.0));
    }

    #[test]
    fn symbols_in_document_text() {
        let q = RelatedQuery {
            symbols: strings(&["retryWithBackoff"]),
            ..Default::default()
        };
        let hits = find_related(&q, &[t("T1", "Add retryWithBackoff helper")], &[]);
        assert_eq!((hits[0].strength, hits[0].score), (Strength::Weak, 1.0));

        let q = RelatedQuery {
            symbols: strings(&["retriesWithBackoff"]),
            ..Default::default()
        };
        let tasks = [
            t("T1", "Add retryWithBackoff helper"),
            t("T2", "Backoff only"),
        ];
        assert_eq!(ids(&find_related(&q, &tasks, &[])), ["T1"]);
    }

    #[test]
    fn commits_make_finished_work_visible() {
        let q = RelatedQuery {
            symbols: strings(&["retryWithBackoff"]),
            ..Default::default()
        };
        let mut done = t("T7", "HTTP client");
        done.status = TaskStatus::Done;
        let commits = [RelatedCommit {
            task_id: "T7".into(),
            sha: "abc1234".into(),
            paths: strings(&["src/lib/retry.ts"]),
            symbols: strings(&["retryWithBackoff"]),
        }];
        let hits = find_related(&q, &[done], &commits);
        assert_eq!(ids(&hits), ["T7"]);
        assert_eq!(hits[0].status, TaskStatus::Done);
        assert_eq!(hits[0].strength, Strength::Strong);
        assert_eq!(hits[0].shas, ["abc1234"]);
    }

    #[test]
    fn drops_cancelled_and_excluded_and_caps() {
        let mut many: Vec<RelatedTask> = (0..8)
            .map(|i| t(&format!("T{i}"), "webhook retries backoff"))
            .collect();
        many[0].status = TaskStatus::Cancelled;
        let q = RelatedQuery {
            exclude_task_ids: strings(&["T1"]),
            ..text("webhook retries backoff")
        };
        assert_eq!(
            ids(&find_related(&q, &many, &[])),
            ["T2", "T3", "T4", "T5", "T6"]
        );
    }

    #[test]
    fn empty_query_returns_nothing() {
        let tasks = [t("T1", "anything")];
        assert!(find_related(&RelatedQuery::default(), &tasks, &[]).is_empty());
        // Text with no usable tokens is no query either.
        assert!(find_related(&text("the and of"), &tasks, &[]).is_empty());
    }

    #[test]
    fn round2_matches_math_round() {
        assert_eq!(round2(0.555), 0.56); // 55.50000000000001 in f64
        assert_eq!(round2(0.125), 0.13);
        assert_eq!(round2(2.0 / 3.0), 0.67);
        assert_eq!(round2(0.0), 0.0);
    }

    #[test]
    fn unparsable_globs_overlap_nothing() {
        assert!(!globs_overlap("/etc/passwd", "**"));
        assert!(globs_overlap("src/a.ts", "src/**"));
    }
}

//! Recall's pure half: the card a past task becomes in a plan brief, and reciprocal rank
//! fusion, which merges several rankings of the same ids (FTS5 bm25, scope overlap, a
//! fingerprint) without calibrating their scores against each other.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// The usual RRF constant: a lower rank's weight falls off as `1 / (k + rank)`.
pub const RRF_K: f64 = 60.0;

/// One past task as the planner sees it: record only, never its notes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallCard {
    pub task_id: String,
    pub board_id: String,
    /// The task's kind (feature, fix, test, ...); `""` when unknown.
    pub kind: String,
    pub title: String,
    pub scope: Vec<String>,
    /// The plan's estimate mode, in minutes.
    pub estimate_mode: Option<f64>,
    /// Minutes from start to landing or failure.
    pub actual_minutes: Option<f64>,
    /// `landed` or `failed`.
    pub outcome: String,
    /// Fix tasks chained after this one.
    pub fix_chain: u32,
    /// Signatures of known failures the task hit.
    pub known_failures: Vec<String>,
    pub score: f64,
}

/// Reciprocal rank fusion: each id scores `sum(1 / (k + rank))` over the rankings it appears
/// in (rank from 1). Sorted by score, highest first; ties by first appearance, so the result
/// is deterministic. A repeated id within one ranking counts at its best rank only.
pub fn rrf(rankings: &[Vec<String>], k: f64) -> Vec<(String, f64)> {
    let tiered: Vec<Vec<Vec<String>>> = rankings
        .iter()
        .map(|r| r.iter().map(|id| vec![id.clone()]).collect())
        .collect();
    rrf_tied(&tiered, k)
}

/// [`rrf`] over rankings of tie groups: every id of a group shares its rank (dense: the next
/// group is one rank lower), so an arbitrary order among equals never moves the fused score.
pub fn rrf_tied(rankings: &[Vec<Vec<String>>], k: f64) -> Vec<(String, f64)> {
    let mut score: HashMap<&str, f64> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for ranking in rankings {
        let mut seen: Vec<&str> = Vec::new();
        for (i, group) in ranking.iter().enumerate() {
            for id in group {
                if seen.contains(&id.as_str()) {
                    continue;
                }
                seen.push(id);
                let e = score.entry(id).or_insert_with(|| {
                    order.push(id);
                    0.0
                });
                *e += 1.0 / (k + (i + 1) as f64);
            }
        }
    }
    let mut out: Vec<(usize, String, f64)> = order
        .iter()
        .enumerate()
        .map(|(i, id)| (i, (*id).to_owned(), score[id]))
        .collect();
    out.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    out.into_iter().map(|(_, id, s)| (id, s)).collect()
}

/// The kind of a task from its key and title (or of a request from its text): `fix` for a fix
/// task or a title that starts with fixing, then `test`, `docs` and `refactor` by the first
/// word, else `feature`.
pub fn kind_of(key: &str, title: &str) -> &'static str {
    if key.contains("-fix-") {
        return "fix";
    }
    let first = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|w| !w.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match first.as_str() {
        "fix" | "fixes" | "fixed" | "repair" | "bug" | "bugfix" | "hotfix" => "fix",
        "test" | "tests" | "testing" | "cover" => "test",
        "doc" | "docs" | "document" | "documentation" | "readme" => "docs",
        "refactor" | "rename" | "move" | "extract" | "split" | "inline" | "cleanup" => "refactor",
        _ => "feature",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn rrf_rewards_agreement_and_is_deterministic() {
        let r = rrf(&[v(&["a", "b", "c"]), v(&["b", "a"]), v(&["b"])], RRF_K);
        assert_eq!(r[0].0, "b");
        assert_eq!(r[1].0, "a");
        assert_eq!(r[2].0, "c");
        let k = RRF_K;
        assert!((r[0].1 - (1.0 / (k + 2.0) + 2.0 / (k + 1.0))).abs() < 1e-12);
        // Equal scores keep first-appearance order.
        let t = rrf(&[v(&["x"]), v(&["y"])], k);
        assert_eq!(t[0].0, "x");
        assert!(rrf(&[], k).is_empty());
    }

    #[test]
    fn kinds_come_from_the_key_and_first_word() {
        assert_eq!(kind_of("a-fix-1", "Anything"), "fix");
        assert_eq!(kind_of("k", "Fix the lexer"), "fix");
        assert_eq!(kind_of("k", "tests: lexer"), "test");
        assert_eq!(kind_of("k", "Docs for deploy"), "docs");
        assert_eq!(kind_of("k", "Rename the lexer"), "refactor");
        assert_eq!(kind_of("k", "Add a lexer cache"), "feature");
        assert_eq!(kind_of("", ""), "feature");
    }

    #[test]
    fn tied_ids_share_a_rank() {
        let g = |ids: &[&str]| v(ids);
        let r = rrf_tied(&[vec![g(&["a", "b"]), g(&["c"])], vec![g(&["b"])]], 1.0);
        assert_eq!(r[0], ("b".to_owned(), 1.0));
        assert_eq!(r[1], ("a".to_owned(), 0.5));
        assert!((r[2].1 - 1.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn rrf_counts_a_repeated_id_once_per_ranking() {
        let r = rrf(&[v(&["a", "a", "b"])], 1.0);
        assert!((r[0].1 - 0.5).abs() < 1e-12);
        assert!((r[1].1 - 1.0 / 4.0).abs() < 1e-12);
    }
}

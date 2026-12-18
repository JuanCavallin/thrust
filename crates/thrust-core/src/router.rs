//! Routing of a task to a model tier and a judge. Pure.
//!
//! The tier router reads the repo's past tasks by [`Shape`] (scope size, file kinds, criterion
//! count and crate count, bucketed) and suggests the cheapest tier and effort that landed first
//! try (one gate attempt, no fix task) at least [`FIRST_TRY_RATE`] of the time over at least
//! [`MIN_SIMILAR`] similar tasks of that tier and effort. Below that it suggests nothing and the
//! plan's tier stands: the router is inactive until the repo has the data.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::archmap::{self, Lang};

/// Similar past tasks a tier and effort needs before the router trusts its first-try rate.
pub const MIN_SIMILAR: usize = 5;
/// The first-try landing rate a tier and effort must reach to be suggested.
pub const FIRST_TRY_RATE: f64 = 0.8;
/// Tiers cheapest first, as the plan schema spells them.
pub const TIERS: [&str; 4] = ["local", "cheap", "standard", "frontier"];
/// Efforts cheapest first, as the plan schema spells them.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What makes two tasks similar: bucketed scope size and criterion count, the languages of the
/// scope, and how many crates (or top-level directories) it spans.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Shape {
    /// Scope entries: 0 = 1, 1 = 2-3, 2 = 4-6, 3 = 7 or more.
    pub scope: u8,
    /// Criteria: 0 = 0-1, 1 = 2-3, 2 = 4-6, 3 = 7 or more.
    pub criteria: u8,
    pub kinds: BTreeSet<Lang>,
    /// Distinct crates (`crates/<name>/`) or top-level directories, capped at 3.
    pub crates: u8,
}

fn bucket(n: usize) -> u8 {
    match n {
        0..=1 => 0,
        2..=3 => 1,
        4..=6 => 2,
        _ => 3,
    }
}

/// The crate (`crates/<name>`) or top-level directory of a scope path; `.` for a root file.
fn unit_of(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let p = p.strip_prefix("./").unwrap_or(&p);
    let mut parts = p.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some("crates" | "packages"), Some(name), Some(_)) => format!("crates/{name}"),
        (Some(dir), Some(_), _) => dir.to_owned(),
        _ => ".".to_owned(),
    }
}

impl Shape {
    pub fn of(scope: &[String], criteria: usize) -> Shape {
        let units: BTreeSet<String> = scope.iter().map(|p| unit_of(p)).collect();
        Shape {
            scope: bucket(scope.len().max(1)),
            criteria: bucket(criteria),
            kinds: scope.iter().map(|p| archmap::lang_of(p)).collect(),
            crates: u8::try_from(units.len().min(3)).unwrap_or(3),
        }
    }

    /// A short stable key (`s1c2k[Rust]u1`) for grouping and JSON.
    pub fn key(&self) -> String {
        let kinds: Vec<String> = self.kinds.iter().map(|k| format!("{k:?}")).collect();
        format!(
            "s{}c{}k[{}]u{}",
            self.scope,
            self.criteria,
            kinds.join(","),
            self.crates
        )
    }
}

/// One finished past task the router learns from.
#[derive(Clone, Debug, PartialEq)]
pub struct PastTask {
    pub shape: Shape,
    pub tier: Option<String>,
    pub effort: Option<String>,
    /// Landed on its first gate attempt with no fix task.
    pub first_try: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierSuggestion {
    pub tier: String,
    pub effort: Option<String>,
    /// First-try landings / samples of this tier and effort among the similar tasks.
    pub first_try_rate: f64,
    pub samples: usize,
    /// Similar past tasks of any tier.
    pub similar: usize,
}

/// (tier, effort, samples, first-try landings) of one tier and effort.
type Group = (String, Option<String>, usize, usize);

fn rank(list: &[&str], v: Option<&str>, none: usize) -> Option<usize> {
    match v {
        None => Some(none),
        Some(s) => list.iter().position(|x| *x == s),
    }
}

/// The cheapest tier and effort that landed first try at least [`FIRST_TRY_RATE`] of the time
/// over [`MIN_SIMILAR`] or more tasks of `shape`; `None` below the threshold. A task without an
/// effort ranks as `medium`; unknown tiers and tasks without a tier are not candidates.
pub fn suggest(shape: &Shape, history: &[PastTask]) -> Option<TierSuggestion> {
    let similar: Vec<&PastTask> = history.iter().filter(|p| &p.shape == shape).collect();
    if similar.len() < MIN_SIMILAR {
        return None;
    }
    let mut groups: BTreeMap<(usize, usize), Group> = BTreeMap::new();
    for p in &similar {
        let Some(tier) = p.tier.as_deref() else {
            continue;
        };
        let (Some(t), Some(e)) = (
            rank(&TIERS, Some(tier), 0),
            rank(&EFFORTS, p.effort.as_deref(), 1),
        ) else {
            continue;
        };
        let g = groups
            .entry((t, e))
            .or_insert_with(|| (tier.to_owned(), p.effort.clone(), 0, 0));
        g.2 += 1;
        if p.first_try {
            g.3 += 1;
        }
    }
    groups.into_values().find_map(|(tier, effort, n, ok)| {
        let rate = ok as f64 / n as f64;
        (n >= MIN_SIMILAR && rate >= FIRST_TRY_RATE).then_some(TierSuggestion {
            tier,
            effort,
            first_try_rate: rate,
            samples: n,
            similar: similar.len(),
        })
    })
}

/// A planned task's tier as the plan has it and what the router suggests.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierAdvice {
    pub key: String,
    pub plan_tier: Option<String>,
    pub plan_effort: Option<String>,
    pub suggestion: TierSuggestion,
}

impl TierAdvice {
    /// The suggestion differs from the plan's tier or effort.
    pub fn changes_plan(&self) -> bool {
        self.plan_tier.as_deref() != Some(self.suggestion.tier.as_str())
            || (self.suggestion.effort.is_some() && self.plan_effort != self.suggestion.effort)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn past(tier: &str, effort: Option<&str>, first_try: bool) -> PastTask {
        PastTask {
            shape: Shape::of(&["crates/a/src/x.rs".into()], 2),
            tier: Some(tier.into()),
            effort: effort.map(Into::into),
            first_try,
        }
    }

    #[test]
    fn shape_buckets_and_units() {
        let s = Shape::of(
            &[
                "crates/a/src/x.rs".into(),
                "crates/b/tests/y.rs".into(),
                "docs/z.md".into(),
                "README.md".into(),
            ],
            5,
        );
        assert_eq!((s.scope, s.criteria, s.crates), (2, 2, 3));
        assert!(s.kinds.contains(&Lang::Rust));
        assert_eq!(Shape::of(&[], 0).scope, 0);
        assert_eq!(unit_of(".\\src\\a.rs"), "src");
        assert_eq!(unit_of("a.rs"), ".");
    }

    #[test]
    fn suggests_the_cheapest_tier_that_lands_first_try() {
        let mut h: Vec<PastTask> = (0..5).map(|_| past("frontier", None, true)).collect();
        // cheap: 4 of 5 first try (0.8) qualifies and is cheaper.
        h.extend((0..4).map(|_| past("cheap", Some("high"), true)));
        h.push(past("cheap", Some("high"), false));
        // local: 4 samples only, all first try: too few.
        h.extend((0..4).map(|_| past("local", None, true)));
        let s = suggest(&h[0].shape, &h).unwrap();
        assert_eq!(
            (s.tier.as_str(), s.effort.as_deref()),
            ("cheap", Some("high"))
        );
        assert_eq!((s.samples, s.similar), (5, 14));
        assert!((s.first_try_rate - 0.8).abs() < 1e-9);
    }

    #[test]
    fn inactive_below_thresholds() {
        let h: Vec<PastTask> = (0..4).map(|_| past("cheap", None, true)).collect();
        assert_eq!(suggest(&h[0].shape, &h), None);
        let mut h: Vec<PastTask> = (0..3).map(|_| past("cheap", None, true)).collect();
        h.extend((0..2).map(|_| past("cheap", None, false)));
        assert_eq!(suggest(&h[0].shape, &h), None, "3/5 is under 80%");
        let other = Shape::of(&["web/a.ts".into()], 2);
        let h: Vec<PastTask> = (0..9).map(|_| past("cheap", None, true)).collect();
        assert_eq!(suggest(&other, &h), None, "no similar tasks");
    }
}

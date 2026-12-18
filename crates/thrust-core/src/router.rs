//! Routing of a task to a model tier and a judge. Pure.
//!
//! The tier router reads the repo's past tasks by [`Shape`] (scope size, file kinds, criterion
//! count and crate count, bucketed) and suggests the cheapest tier and effort that landed first
//! try (one gate attempt, no fix task) at least [`FIRST_TRY_RATE`] of the time over at least
//! [`MIN_SIMILAR`] similar tasks of that tier and effort. Below that it suggests nothing and the
//! plan's tier stands: the router is inactive until the repo has the data. A tier is a name the
//! settings map to a model, so where one tier has run on several recorded models the rates are
//! kept apart per model ([`suggest`]).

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
    /// The model its last session ran on, when one was recorded (`activity.model:`).
    pub model: Option<String>,
    /// Landed on its first gate attempt with no fix task.
    pub first_try: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierSuggestion {
    pub tier: String,
    pub effort: Option<String>,
    /// The model the samples ran on, when they recorded one. A tier name is a setting that can
    /// change models; this is the model the first-try rate was measured on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// First-try landings / samples of this tier and effort among the similar tasks.
    pub first_try_rate: f64,
    pub samples: usize,
    /// Similar past tasks of any tier.
    pub similar: usize,
}

/// One tier, effort and model's samples and first-try landings.
struct Group {
    tier: String,
    effort: Option<String>,
    model: Option<String>,
    samples: usize,
    first_try: usize,
}

impl Group {
    fn rate(&self) -> f64 {
        self.first_try as f64 / self.samples as f64
    }

    fn qualifies(&self) -> bool {
        self.samples >= MIN_SIMILAR && self.rate() >= FIRST_TRY_RATE
    }
}

fn rank(list: &[&str], v: Option<&str>, none: usize) -> Option<usize> {
    match v {
        None => Some(none),
        Some(s) => list.iter().position(|x| *x == s),
    }
}

/// The cheapest tier and effort that landed first try at least [`FIRST_TRY_RATE`] of the time
/// over [`MIN_SIMILAR`] or more tasks of `shape`; `None` below the threshold. A task without an
/// effort ranks as `medium`; unknown tiers and tasks without a tier are not candidates.
///
/// A tier name does not fix a model: `.thrust/settings.json` `tiers` can be pointed at another
/// one. Where one tier and effort has run on more than one recorded model, each model is judged
/// on its own tasks (the best qualifying rate wins, then the most samples, then the name) and
/// tasks with no recorded model, which could belong to any of them, count for none. With one
/// model or none recorded the tasks pool, as they always did.
pub fn suggest(shape: &Shape, history: &[PastTask]) -> Option<TierSuggestion> {
    let similar: Vec<&PastTask> = history.iter().filter(|p| &p.shape == shape).collect();
    if similar.len() < MIN_SIMILAR {
        return None;
    }
    let mut buckets: BTreeMap<(usize, usize), Vec<&PastTask>> = BTreeMap::new();
    for p in &similar {
        let (Some(t), Some(e)) = (
            p.tier.as_deref().and_then(|t| rank(&TIERS, Some(t), 0)),
            rank(&EFFORTS, p.effort.as_deref(), 1),
        ) else {
            continue;
        };
        buckets.entry((t, e)).or_default().push(p);
    }
    buckets.into_values().find_map(|bucket| {
        let models: BTreeSet<&str> = bucket.iter().filter_map(|p| p.model.as_deref()).collect();
        let split = models.len() > 1;
        let mut groups: BTreeMap<Option<&str>, Group> = BTreeMap::new();
        for p in &bucket {
            let model = p.model.as_deref();
            if split && model.is_none() {
                continue;
            }
            // Pooled (at most one model named): the group's model is that one, if any task
            // named it.
            let key = if split {
                model
            } else {
                models.first().copied()
            };
            let g = groups.entry(key).or_insert_with(|| Group {
                tier: p.tier.clone().unwrap_or_default(),
                effort: p.effort.clone(),
                model: key.map(str::to_owned),
                samples: 0,
                first_try: 0,
            });
            g.samples += 1;
            if p.first_try {
                g.first_try += 1;
            }
        }
        groups
            .into_values()
            .filter(Group::qualifies)
            .max_by(|a, b| {
                a.rate()
                    .total_cmp(&b.rate())
                    .then(a.samples.cmp(&b.samples))
                    .then(b.model.cmp(&a.model))
            })
            .map(|g| TierSuggestion {
                first_try_rate: g.rate(),
                tier: g.tier,
                effort: g.effort,
                model: g.model,
                samples: g.samples,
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
            model: None,
            first_try,
        }
    }

    fn on(model: Option<&str>, mut p: PastTask) -> PastTask {
        p.model = model.map(Into::into);
        p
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
    fn one_model_or_none_pools_as_before() {
        // 4 of 5 first try, some on a recorded model and some from before models were recorded:
        // one model is no split, so the five pool and the suggestion names it.
        let mut h: Vec<PastTask> = (0..3)
            .map(|_| on(Some("m-a"), past("cheap", None, true)))
            .collect();
        h.extend((0..2).map(|i| past("cheap", None, i == 0)));
        let s = suggest(&h[0].shape, &h).unwrap();
        assert_eq!(s.model.as_deref(), Some("m-a"));
        assert_eq!((s.tier.as_str(), s.samples), ("cheap", 5));
        // None recorded: the suggestion has no model and does not serialize one.
        let plain: Vec<PastTask> = h.iter().cloned().map(|p| on(None, p)).collect();
        let s = suggest(&plain[0].shape, &plain).unwrap();
        assert_eq!(s.model, None);
        assert!(serde_json::to_value(&s).unwrap().get("model").is_none());
    }

    #[test]
    fn models_behind_one_tier_name_are_judged_apart() {
        // `cheap` was pointed at another model halfway: the old model failed first try, the
        // new one lands. Pooled, the six of ten would not qualify.
        let mut h: Vec<PastTask> = (0..5)
            .map(|_| on(Some("m-old"), past("cheap", None, false)))
            .collect();
        h.extend((0..5).map(|_| on(Some("m-new"), past("cheap", None, true))));
        let s = suggest(&h[0].shape, &h).unwrap();
        assert_eq!(
            (s.tier.as_str(), s.model.as_deref(), s.samples, s.similar),
            ("cheap", Some("m-new"), 5, 10)
        );
        assert!((s.first_try_rate - 1.0).abs() < 1e-9);

        // A task from before models were recorded belongs to neither: left out of both.
        h.push(past("cheap", None, false));
        let s = suggest(&h[0].shape, &h).unwrap();
        assert_eq!(
            (s.model.as_deref(), s.samples, s.similar),
            (Some("m-new"), 5, 11)
        );

        // Five tasks each qualify on their own; the unattributed eleventh joins neither.
        let thin: Vec<PastTask> = (0..10)
            .map(|i| {
                on(
                    Some(if i % 2 == 0 { "m-a" } else { "m-b" }),
                    past("cheap", None, true),
                )
            })
            .chain(std::iter::once(past("cheap", None, true)))
            .collect();
        assert_eq!(suggest(&thin[0].shape, &thin).map(|s| s.samples), Some(5));
        // Four each is under the sample floor on its own: nothing, though eight tasks ran.
        let thinner: Vec<PastTask> = (0..8)
            .map(|i| on(Some(["m-a", "m-b"][i % 2]), past("cheap", None, true)))
            .collect();
        assert_eq!(suggest(&thinner[0].shape, &thinner), None);

        // Between two models that both qualify, the better rate wins, then the name.
        let mut both: Vec<PastTask> = (0..5)
            .map(|i| on(Some("m-a"), past("cheap", None, i != 0)))
            .collect();
        both.extend((0..5).map(|_| on(Some("m-b"), past("cheap", None, true))));
        assert_eq!(
            suggest(&both[0].shape, &both).unwrap().model.as_deref(),
            Some("m-b")
        );
        let tie: Vec<PastTask> = (0..10)
            .map(|i| on(Some(["m-b", "m-a"][i % 2]), past("cheap", None, true)))
            .collect();
        assert_eq!(
            suggest(&tie[0].shape, &tie).unwrap().model.as_deref(),
            Some("m-a")
        );

        // A cheaper tier still wins over a dearer one whatever the model.
        let mut tiers = both.clone();
        tiers.extend((0..5).map(|_| on(Some("m-top"), past("frontier", None, true))));
        assert_eq!(suggest(&tiers[0].shape, &tiers).unwrap().tier, "cheap");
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

//! The tune loop's pure half: which knobs may be proposed, how a candidate value is scored
//! against the current one by staged adaptive replay, and when it is accepted.
//!
//! Only numeric knobs are proposal targets ([`KNOBS`]: lint severity, router tier and effort,
//! context budgets, PPR weights, promotion thresholds). The gate, hooks and skills never are:
//! [`screen`] rejects a candidate naming them, or a path under them, before anything is scored.
//!
//! Scoring is paired: every replayed task runs under the baseline and the candidate, and each
//! side gets a [`utility`] of score, cost and time. The tasks are split once, by a stable hash
//! of their ids and a seed ([`split`]), into a tuning part and a frozen held-out part. On the
//! tuning part the candidate is replayed in stages ([`STAGES`]): a few tasks first, more only
//! while its mean paired gain stays ahead. Only a candidate still ahead is replayed on the
//! held-out part, and it is accepted only when at least [`crate::tuning::MIN_PAIRS`] held-out
//! pairs give a 95 percent interval of the mean gain above zero ([`crate::tuning::paired_stats`]).
//! Nothing here applies a value: an accepted candidate becomes a task proposal for the person.

use serde::{Deserialize, Serialize};

use crate::outcome::hash_hex;
use crate::tuning::{MIN_PAIRS, PairedStats, paired_stats};

/// The knob families a proposal may target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Family {
    /// A plan lint's severity as an ordinal: 0 off, 1 warning, 2 error.
    LintSeverity,
    /// A router tier (0 local .. 3 frontier) or effort (0 low .. 4 max) as an ordinal.
    Router,
    /// A worker-context section's character budget.
    ContextBudget,
    /// A personalized-rank weight.
    PprWeight,
    /// A memory or failure-ledger promotion threshold.
    PromotionThreshold,
}

/// One tunable knob: its name (or name prefix ending in `.`), family, where it lives, and the
/// range a proposal must stay in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knob {
    pub name: &'static str,
    pub family: Family,
    pub target: &'static str,
    pub min: f64,
    pub max: f64,
    /// Whole numbers only.
    pub integer: bool,
}

/// The knobs a tune proposal may name. `lint.` takes a lint code after the dot.
pub const KNOBS: &[Knob] = &[
    Knob {
        name: "lint.",
        family: Family::LintSeverity,
        target: ".thrust/lint-policy.json",
        min: 0.0,
        max: 2.0,
        integer: true,
    },
    Knob {
        name: "router.tier",
        family: Family::Router,
        target: ".thrust/settings.json",
        min: 0.0,
        max: 3.0,
        integer: true,
    },
    Knob {
        name: "router.effort",
        family: Family::Router,
        target: ".thrust/settings.json",
        min: 0.0,
        max: 4.0,
        integer: true,
    },
    Knob {
        name: "context.budget",
        family: Family::ContextBudget,
        target: "crates/thrust/src/runner/spawn.rs",
        min: 8_000.0,
        max: 200_000.0,
        integer: true,
    },
    Knob {
        name: "context.ppr_cap",
        family: Family::ContextBudget,
        target: "crates/thrust/src/runner/spawn.rs",
        min: 0.0,
        max: 20_000.0,
        integer: true,
    },
    Knob {
        name: "context.observations_cap",
        family: Family::ContextBudget,
        target: "crates/thrust/src/runner/spawn.rs",
        min: 0.0,
        max: 20_000.0,
        integer: true,
    },
    Knob {
        name: "context.memory_chars",
        family: Family::ContextBudget,
        target: "crates/thrust/src/service/memory.rs",
        min: 0.0,
        max: 8_000.0,
        integer: true,
    },
    Knob {
        name: "ppr.damping",
        family: Family::PprWeight,
        target: "crates/thrust-core/src/archmap/rank.rs",
        min: 0.05,
        max: 0.95,
        integer: false,
    },
    Knob {
        name: "ppr.cochange_weight",
        family: Family::PprWeight,
        target: "crates/thrust-core/src/archmap/rank.rs",
        min: 0.0,
        max: 1.0,
        integer: false,
    },
    Knob {
        name: "memory.max_net_downvotes",
        family: Family::PromotionThreshold,
        target: "crates/thrust/src/service/memory.rs",
        min: 1.0,
        max: 20.0,
        integer: true,
    },
    Knob {
        name: "failures.min_seen_tasks",
        family: Family::PromotionThreshold,
        target: "crates/thrust-core/src/failures.rs",
        min: 2.0,
        max: 10.0,
        integer: true,
    },
    Knob {
        name: "failures.max_failed_reuse",
        family: Family::PromotionThreshold,
        target: "crates/thrust-core/src/failures.rs",
        min: 1.0,
        max: 10.0,
        integer: true,
    },
];

/// A proposed change of one knob.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub knob: String,
    /// Where the change would be made; the knob's own target when not given.
    #[serde(default)]
    pub target: Option<String>,
    pub from: f64,
    pub to: f64,
}

/// Why a candidate is not scored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "camelCase")]
pub enum Reject {
    /// It names the gate, a hook or a skill, or a path under them.
    Protected {
        what: String,
    },
    UnknownKnob {
        knob: String,
    },
    NotNumeric,
    OutOfRange,
    NoChange,
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reject::Protected { what } => {
                write!(
                    f,
                    "{what} is the gate, a hook or a skill: never a tune target"
                )
            }
            Reject::UnknownKnob { knob } => write!(f, "{knob} is not a tunable numeric knob"),
            Reject::NotNumeric => f.write_str("the values must be finite numbers"),
            Reject::OutOfRange => f.write_str("the value is outside the knob's range"),
            Reject::NoChange => f.write_str("the candidate equals the current value"),
        }
    }
}

/// Whether a knob name or path belongs to the gate, the hooks or the skills.
pub fn is_protected(s: &str) -> bool {
    let s = s.trim().replace('\\', "/").to_ascii_lowercase();
    let first = s.split(['.', '/']).next().unwrap_or_default();
    if matches!(
        first,
        "gate" | "gates" | "hook" | "hooks" | "skill" | "skills"
    ) {
        return true;
    }
    s.split('/').any(|part| {
        matches!(part, "gate" | "hooks" | "skills")
            || part == "skill.md"
            || part.starts_with("gate.")
            || part.starts_with("hooks.")
    })
}

/// The knob `name` names, if any (`lint.<code>` matches `lint.`).
pub fn knob(name: &str) -> Option<&'static Knob> {
    KNOBS.iter().find(|k| {
        if let Some(prefix) = k.name.strip_suffix('.') {
            name.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|code| !code.is_empty() && !code.contains(['/', '\\']))
        } else {
            k.name == name
        }
    })
}

/// Checks `c` before any scoring: never the gate, hooks or skills (by name or target), a known
/// numeric knob, finite values in range, and a real change. Returns the knob.
pub fn screen(c: &Candidate) -> Result<&'static Knob, Reject> {
    for what in std::iter::once(&c.knob).chain(c.target.iter()) {
        if is_protected(what) {
            return Err(Reject::Protected { what: what.clone() });
        }
    }
    let k = knob(&c.knob).ok_or_else(|| Reject::UnknownKnob {
        knob: c.knob.clone(),
    })?;
    if !c.from.is_finite() || !c.to.is_finite() {
        return Err(Reject::NotNumeric);
    }
    if c.to < k.min || c.to > k.max || (k.integer && c.to.fract() != 0.0) {
        return Err(Reject::OutOfRange);
    }
    if c.to == c.from {
        return Err(Reject::NoChange);
    }
    Ok(k)
}

/// One replayed task under one setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trial {
    /// Higher is better: the share of hidden tests passing, 1 for a clean landing.
    pub score: f64,
    pub cost_usd: f64,
    pub minutes: f64,
}

/// What a dollar and a minute cost in score.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Weights {
    pub per_usd: f64,
    pub per_minute: f64,
}

impl Default for Weights {
    /// A dollar costs 0.05 of a task's score, an hour 0.12.
    fn default() -> Weights {
        Weights {
            per_usd: 0.05,
            per_minute: 0.002,
        }
    }
}

/// The utility of a trial: its score less its cost and time.
pub fn utility(t: &Trial, w: &Weights) -> f64 {
    t.score - w.per_usd * t.cost_usd - w.per_minute * t.minutes
}

/// One task in every [`HELD_OUT_EVERY`] goes to the held-out part.
pub const HELD_OUT_EVERY: u64 = 3;

/// The frozen split: `(tune, held_out)`, each in input order. A task's side depends only on its
/// id and `seed`, so adding tasks never moves the old ones.
pub fn split(ids: &[String], seed: &str) -> (Vec<String>, Vec<String>) {
    let mut tune = Vec::new();
    let mut held = Vec::new();
    for id in ids {
        let h = u64::from_str_radix(&hash_hex(format!("{seed}\n{id}").as_bytes()), 16).unwrap_or(0);
        if h.is_multiple_of(HELD_OUT_EVERY) {
            held.push(id.clone());
        } else {
            tune.push(id.clone());
        }
    }
    (tune, held)
}

/// Tasks replayed after each stage on the tuning part: a few first, more only while ahead.
pub const STAGES: [usize; 3] = [3, 6, 12];

/// How the staged replay on the tuning part went.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Staged {
    /// Tasks replayed (both sides).
    pub used: usize,
    /// Stages run.
    pub stages: usize,
    /// Mean paired utility gain over the replayed tasks.
    pub mean_gain: f64,
    /// Still ahead after the last stage.
    pub ahead: bool,
}

/// Replays tasks of `tune` in [`STAGES`] with `eval` (a task's baseline and candidate trials,
/// `None` when it could not run), stopping as soon as the mean paired gain is not above zero.
pub fn staged(
    tune: &[String],
    w: &Weights,
    eval: &mut dyn FnMut(&str) -> Option<(Trial, Trial)>,
) -> Staged {
    let mut gains: Vec<f64> = Vec::new();
    let mut next = 0;
    let mut stages = 0;
    for &upto in &STAGES {
        if next >= tune.len() {
            break;
        }
        stages += 1;
        while next < tune.len() && next < upto {
            if let Some((b, c)) = eval(&tune[next]) {
                gains.push(utility(&c, w) - utility(&b, w));
            }
            next += 1;
        }
        let mean = mean(&gains);
        if gains.is_empty() || mean <= 0.0 {
            return Staged {
                used: gains.len(),
                stages,
                mean_gain: mean,
                ahead: false,
            };
        }
    }
    Staged {
        used: gains.len(),
        stages,
        mean_gain: mean(&gains),
        ahead: !gains.is_empty() && mean(&gains) > 0.0,
    }
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

/// The held-out decision.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldOut {
    pub stats: PairedStats,
    pub accepted: bool,
}

/// Replays every held-out task with `eval` and accepts when at least [`MIN_PAIRS`] pairs give a
/// 95 percent interval of the mean utility gain above zero.
pub fn held_out(
    held: &[String],
    w: &Weights,
    eval: &mut dyn FnMut(&str) -> Option<(Trial, Trial)>,
) -> HeldOut {
    let pairs: Vec<(f64, f64)> = held
        .iter()
        .filter_map(|id| eval(id))
        .map(|(b, c)| (utility(&b, w), utility(&c, w)))
        .collect();
    let stats = paired_stats(&pairs);
    let accepted = stats.n >= MIN_PAIRS && stats.interval.0 > 0.0;
    HeldOut { stats, accepted }
}

/// The whole loop for one screened candidate.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub candidate: Candidate,
    pub staged: Staged,
    /// `None` when the candidate fell behind on the tuning part.
    pub held_out: Option<HeldOut>,
    pub accepted: bool,
}

/// Screens `c`, splits `ids` by `seed`, runs the staged replay and, if still ahead, the
/// held-out replay.
pub fn run(
    c: &Candidate,
    ids: &[String],
    seed: &str,
    w: &Weights,
    eval: &mut dyn FnMut(&str) -> Option<(Trial, Trial)>,
) -> Result<Outcome, Reject> {
    screen(c)?;
    let (tune, held) = split(ids, seed);
    let staged = staged(&tune, w, eval);
    let held_out = staged.ahead.then(|| held_out(&held, w, eval));
    let accepted = held_out.as_ref().is_some_and(|h| h.accepted);
    Ok(Outcome {
        candidate: c.clone(),
        staged,
        held_out,
        accepted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(knob: &str, target: Option<&str>, to: f64) -> Candidate {
        Candidate {
            knob: knob.into(),
            target: target.map(str::to_owned),
            from: 0.6,
            to,
        }
    }

    #[test]
    fn the_gate_hooks_and_skills_are_never_targets() {
        for (k, t) in [
            ("gate.t2.strikes", None),
            ("hooks.timeout", None),
            ("skills.board", None),
            ("ppr.damping", Some("crates/thrust/src/gate/mod.rs")),
            ("ppr.damping", Some("crates/thrust/src/hooks/guard.rs")),
            (
                "ppr.damping",
                Some("plugins/thrust-board/skills/board/SKILL.md"),
            ),
        ] {
            assert!(
                matches!(screen(&cand(k, t, 0.5)), Err(Reject::Protected { .. })),
                "{k} {t:?}"
            );
        }
        assert!(screen(&cand("ppr.damping", None, 0.5)).is_ok());
        assert!(!is_protected("crates/thrust/src/service/memory.rs"));
    }

    #[test]
    fn only_known_numeric_knobs_in_range() {
        assert!(screen(&cand("lint.L010", None, 2.0)).is_ok());
        assert_eq!(
            screen(&cand("lint.", None, 2.0)),
            Err(Reject::UnknownKnob {
                knob: "lint.".into()
            })
        );
        assert_eq!(
            screen(&cand("lint.L010", None, 1.5)),
            Err(Reject::OutOfRange)
        );
        assert_eq!(
            screen(&cand("ppr.damping", None, 1.5)),
            Err(Reject::OutOfRange)
        );
        assert_eq!(
            screen(&cand("ppr.damping", None, 0.6)),
            Err(Reject::NoChange)
        );
        assert_eq!(
            screen(&cand("ppr.damping", None, f64::NAN)),
            Err(Reject::NotNumeric)
        );
    }

    #[test]
    fn the_split_is_stable_and_frozen() {
        let ids: Vec<String> = (0..30).map(|i| format!("t{i}")).collect();
        let (a, b) = split(&ids, "s");
        assert_eq!(a.len() + b.len(), 30);
        assert!(!b.is_empty() && !a.is_empty());
        let more: Vec<String> = (0..40).map(|i| format!("t{i}")).collect();
        let (_, b2) = split(&more, "s");
        assert!(
            b.iter().all(|x| b2.contains(x)),
            "old tasks keep their side"
        );
    }

    #[test]
    fn staged_replay_stops_when_behind() {
        let ids: Vec<String> = (0..12).map(|i| format!("t{i}")).collect();
        let w = Weights::default();
        let mut calls = 0;
        let s = staged(&ids, &w, &mut |_| {
            calls += 1;
            let b = Trial {
                score: 1.0,
                ..Default::default()
            };
            Some((b, Trial { score: 0.9, ..b }))
        });
        assert!(!s.ahead);
        assert_eq!((s.stages, s.used, calls), (1, 3, 3));
        let s = staged(&ids, &w, &mut |_| {
            let b = Trial::default();
            Some((b, Trial { score: 0.1, ..b }))
        });
        assert!(s.ahead);
        assert_eq!((s.stages, s.used), (3, 12));
    }
}

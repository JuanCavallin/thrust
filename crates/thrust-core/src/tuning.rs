//! The tuning registry (docs/tuning.md): named parameters whose values change only on paired
//! evidence over a frozen analysis manifest. Pure: the service reads and writes
//! `.thrust/tuning.json` and recomputes manifests from the store.
//!
//! A parameter has a default (its research value), a value, a source (`research` or
//! `measured`), the evidence its value was promoted on, and `active`. Consumers read
//! [`Param::effective`]: the value only while the parameter is active, which it is only when its
//! evidence has at least the parameter's sample threshold; otherwise the default. The one open
//! family is the per-model knee ([`KNEE_MODEL_PREFIX`]): a parameter per model id, registered
//! when stored.
//!
//! [`check_promotion`] refuses evidence with fewer than [`MIN_PAIRS`] pairs, a 95 percent
//! interval of the mean paired difference that does not exclude zero on the improving side, a
//! loss in landed tasks, or a manifest whose hash does not match. The interval is Student's t
//! over the paired differences; the exact sign-flip permutation p-value (floored at `2^-n`,
//! nanoeval's floor) is reported beside it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::outcome::hash_hex;

/// Pairs a promotion needs.
pub const MIN_PAIRS: usize = 6;
/// Pairs up to which the permutation p-value is exact (2^n sign flips).
const EXACT_MAX_PAIRS: usize = 20;

/// Where a parameter's value comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    #[default]
    Research,
    Measured,
}

/// One analysis input board, frozen at an event sequence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrozenRef {
    pub board_id: String,
    pub through_seq: i64,
}

/// The frozen analysis manifest: which boards up to which event, under which config, over
/// which outcomes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub boards: Vec<FrozenRef>,
    pub config_fingerprint: String,
    pub outcome_source_hash: String,
}

impl Manifest {
    /// A stable hash of the manifest (its fields in a fixed order).
    pub fn hash(&self) -> String {
        hash_hex(serde_json::to_string(self).unwrap_or_default().as_bytes())
    }
}

/// What a value was promoted on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    /// How it was measured (`paired`, `backtest`, ...).
    pub kind: String,
    /// Pairs.
    pub n: u32,
    /// 95 percent interval of the mean paired difference.
    pub interval: (f64, f64),
    pub manifest_hash: String,
}

/// One parameter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Param {
    pub name: String,
    pub default: Value,
    pub value: Value,
    pub source: Source,
    pub evidence: Option<Evidence>,
    pub active: bool,
    /// Pairs the evidence needs before the value is used.
    pub min_samples: u32,
    /// Listed only: no consumer takes it as input, so it cannot be promoted.
    pub read_only: bool,
    pub about: String,
}

impl Param {
    fn new(name: &str, default: Value, min_samples: u32, read_only: bool, about: &str) -> Param {
        Param {
            name: name.to_owned(),
            value: default.clone(),
            default,
            source: Source::Research,
            evidence: None,
            active: false,
            min_samples,
            read_only,
            about: about.to_owned(),
        }
    }

    /// The value consumers get: the value while active, else the default.
    pub fn effective(&self) -> &Value {
        if self.active {
            &self.value
        } else {
            &self.default
        }
    }
}

/// The registered parameters by name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub params: BTreeMap<String, Param>,
}

/// The name prefix of the per-model knee parameters, `restart.knee_tokens.<model>`. They are
/// not in [`registry_v1`]: one exists once it is promoted (or stored), and a session on that
/// model restarts at its value instead of at `restart.knee_tokens` (docs/continuation.md).
pub const KNEE_MODEL_PREFIX: &str = "restart.knee_tokens.";
/// The most chars of a model id.
pub const MODEL_ID_MAX: usize = 128;

/// Whether `s` is a model id: 1..=[`MODEL_ID_MAX`] chars of `[A-Za-z0-9._:/@\[\]-]`, starting
/// with a letter or digit. What a session records and what a per-model parameter name may hold.
pub fn model_id_ok(s: &str) -> bool {
    s.len() <= MODEL_ID_MAX
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-' | '/' | '@' | '[' | ']')
        })
}

/// The model a per-model knee parameter `name` is for.
pub fn knee_model(name: &str) -> Option<&str> {
    name.strip_prefix(KNEE_MODEL_PREFIX)
        .filter(|m| model_id_ok(m))
}

fn knee_model_param(model: &str) -> Param {
    Param::new(
        &format!("{KNEE_MODEL_PREFIX}{model}"),
        Value::Null,
        30,
        false,
        "context size at which a session on this model restarts in place; restart.knee_tokens \
         when unset (docs/continuation.md)",
    )
}

/// Whether `value` is one the parameter `name`'s consumer takes. Parameters without a rule here
/// accept anything (their consumer ignores what it cannot read). Used to refuse a promotion
/// that would be silently ignored, and by the consumers of the numeric parameters.
pub fn accepts(name: &str, value: &Value) -> bool {
    let num = value.as_f64().filter(|x| x.is_finite());
    match name {
        n if knee_model(n).is_some() => value.as_u64().is_some_and(|x| x > 0),
        "route.cp_share_single" => num.is_some_and(|x| x > 0.0 && x <= 1.0),
        "route.min_gain" => num.is_some_and(|x| (0.0..=1.0).contains(&x)),
        "route.coupling_single" => value
            .as_u64()
            .is_some_and(|x| (1..=u64::from(u32::MAX)).contains(&x)),
        "cost.spinup_tokens" => value.as_u64().is_some(),
        "cost.merge_gate_min" => num.is_some_and(|x| x >= 0.0),
        _ => true,
    }
}

/// The v1 parameters with their research defaults.
pub fn registry_v1() -> Registry {
    use serde_json::json;
    let params = [
        Param::new(
            "restart.knee_tokens",
            Value::Null,
            30,
            false,
            "context size at which a session restarts in place (docs/continuation.md)",
        ),
        Param::new(
            "preflight.session_cap_min",
            json!(400.0 / 3.0),
            10,
            false,
            "minutes a task estimate may take before preflight flags it",
        ),
        Param::new(
            "preflight.context_cap_tokens",
            Value::Null,
            10,
            false,
            "predicted peak context over which preflight flags a long session",
        ),
        Param::new(
            "route.cp_share_single",
            json!(0.7),
            10,
            false,
            "critical-path share over which route picks one session",
        ),
        Param::new(
            "route.min_gain",
            json!(0.15),
            10,
            false,
            "share a board must beat one session by",
        ),
        Param::new(
            "route.coupling_single",
            json!(60),
            10,
            false,
            "scope coupling at which route picks one session",
        ),
        Param::new(
            "cost.spinup_tokens",
            json!(20_000),
            10,
            false,
            "tokens one session spends on its spin-up",
        ),
        Param::new(
            "cost.merge_gate_min",
            json!(3.0),
            10,
            false,
            "minutes one merge holds the queue",
        ),
        Param::new(
            "lint.block",
            json!([]),
            10,
            true,
            "lint codes that block (reads .thrust/lint-policy.json, written by plan backtest)",
        ),
    ];
    Registry {
        params: params.into_iter().map(|p| (p.name.clone(), p)).collect(),
    }
}

impl Registry {
    /// The parameter `name`: a registered one, or the unset per-model knee of a valid model id
    /// (so it can be shown, promoted and reverted before it is stored).
    pub fn param(&self, name: &str) -> Option<Param> {
        self.params
            .get(name)
            .cloned()
            .or_else(|| knee_model(name).map(knee_model_param))
    }

    /// The v1 registry with `stored`'s values, sources, evidence and active flags laid over it,
    /// and the per-model knees `stored` has. Other unknown names in `stored` are dropped;
    /// defaults, thresholds and read-only flags always come from the code.
    pub fn overlay(stored: &Registry) -> Registry {
        let mut r = registry_v1();
        for name in stored.params.keys() {
            if let Some(model) = knee_model(name) {
                r.params.insert(name.clone(), knee_model_param(model));
            }
        }
        for (name, p) in &mut r.params {
            if let Some(s) = stored.params.get(name) {
                p.value = s.value.clone();
                p.source = s.source;
                p.evidence = s.evidence.clone();
                p.active = s.active && s.evidence.as_ref().is_some_and(|e| e.n >= p.min_samples);
            }
        }
        r
    }

    /// The per-model knees in force: each active `restart.knee_tokens.<model>` whose value is a
    /// positive token count. An inactive one (promoted on too few pairs) is not in force.
    pub fn knees_by_model(&self) -> BTreeMap<String, u64> {
        self.params
            .values()
            .filter_map(|p| {
                let model = knee_model(&p.name)?;
                let tokens = p.effective().as_u64().filter(|t| *t > 0)?;
                Some((model.to_owned(), tokens))
            })
            .collect()
    }

    /// A stable hash of the active parameters' values: part of the config fingerprint.
    pub fn fingerprint(&self) -> String {
        let active: BTreeMap<&str, &Value> = self
            .params
            .values()
            .filter(|p| p.active)
            .map(|p| (p.name.as_str(), &p.value))
            .collect();
        hash_hex(
            serde_json::to_string(&active)
                .unwrap_or_default()
                .as_bytes(),
        )
    }

    /// Whether any parameter is active.
    pub fn any_active(&self) -> bool {
        self.params.values().any(|p| p.active)
    }
}

/// A promotion request: the value and the paired measurements behind it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceFile {
    pub value: Value,
    #[serde(default = "paired")]
    pub kind: String,
    /// `(baseline, candidate)` per fixture, higher is better.
    pub pairs: Vec<(f64, f64)>,
    /// Landed tasks under the baseline and under the candidate.
    pub landed_baseline: u32,
    pub landed_candidate: u32,
    pub manifest: Manifest,
    pub manifest_hash: String,
}

fn paired() -> String {
    "paired".to_owned()
}

/// The paired statistics of a promotion.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedStats {
    pub n: usize,
    pub mean: f64,
    pub interval: (f64, f64),
    /// Two-sided exact sign-flip p-value, floored at `2^-n`; `None` past 20 pairs.
    pub p_value: Option<f64>,
}

/// Two-sided 97.5th percentile of Student's t for `df` degrees of freedom.
fn t975(df: usize) -> f64 {
    const T: [f64; 30] = [
        12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228, 2.201, 2.179, 2.160,
        2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086, 2.080, 2.074, 2.069, 2.064, 2.060, 2.056,
        2.052, 2.048, 2.045, 2.042,
    ];
    if df == 0 {
        f64::INFINITY
    } else {
        T.get(df - 1).copied().unwrap_or(1.96)
    }
}

/// P(-t < T < t) of Student's t for `df` degrees of freedom, by its finite series.
fn t_mass(t: f64, df: usize) -> f64 {
    let theta = (t / (df as f64).sqrt()).atan();
    let (sin, cos) = theta.sin_cos();
    let odd = df % 2 == 1;
    // Terms cos^k with k = 1, 3, ... (odd) or 0, 2, ... (even), up to df - 2.
    let (mut k, mut term) = if odd { (1, cos) } else { (0, 1.0) };
    let mut sum = 0.0;
    while k + 2 <= df {
        sum += term;
        term *= cos * cos * (k + 1) as f64 / (k + 2) as f64;
        k += 2;
    }
    if odd {
        (theta + sin * sum) * std::f64::consts::FRAC_2_PI
    } else {
        sin * sum
    }
}

/// The half-width factor of the interval the `nth` try needs: 1 - 0.05/nth, so trying more
/// candidates makes no false win likelier. The first is the plain 95 percent of [`t975`].
fn t_try(df: usize, nth: u32) -> f64 {
    if nth <= 1 || df == 0 {
        return t975(df);
    }
    let want = 1.0 - 0.05 / f64::from(nth);
    let (mut lo, mut hi) = (0.0, 1.0);
    while t_mass(hi, df) < want && hi < 1e12 {
        hi *= 2.0;
    }
    for _ in 0..100 {
        let mid = (lo + hi) / 2.0;
        if t_mass(mid, df) < want {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    // Never narrower than the first try's: its table is rounded, and 1.96 past 30.
    hi.max(t975(df))
}

/// Mean, t interval and exact sign-flip p-value of the paired differences.
pub fn paired_stats(pairs: &[(f64, f64)]) -> PairedStats {
    paired_stats_try(pairs, 1)
}

/// [`paired_stats`] with the interval of the `nth` candidate tried.
pub fn paired_stats_try(pairs: &[(f64, f64)], nth: u32) -> PairedStats {
    let d: Vec<f64> = pairs.iter().map(|(b, c)| c - b).collect();
    let n = d.len();
    if n == 0 {
        return PairedStats {
            n,
            mean: 0.0,
            interval: (0.0, 0.0),
            p_value: None,
        };
    }
    let mean = d.iter().sum::<f64>() / n as f64;
    let half = if n < 2 {
        f64::INFINITY
    } else {
        let var = d.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
        t_try(n - 1, nth) * (var / n as f64).sqrt()
    };
    let p_value = (n <= EXACT_MAX_PAIRS).then(|| {
        let total = 1u64 << n;
        let obs = mean.abs() - 1e-12;
        let extreme = (0..total)
            .filter(|mask| {
                let s: f64 = d
                    .iter()
                    .enumerate()
                    .map(|(i, x)| if mask & (1 << i) != 0 { -x } else { *x })
                    .sum();
                (s / n as f64).abs() >= obs
            })
            .count() as f64;
        (extreme / total as f64).max(1.0 / total as f64)
    });
    PairedStats {
        n,
        mean,
        interval: (mean - half, mean + half),
        p_value,
    }
}

/// Why a promotion is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    ReadOnly,
    TooFewPairs { n: usize },
    IntervalIncludesZero,
    LandedLoss { baseline: u32, candidate: u32 },
    ManifestMismatch,
    BadValue,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::ReadOnly => {
                f.write_str("read-only: nothing takes this parameter as input yet (docs/tuning.md)")
            }
            Refusal::TooFewPairs { n } => write!(f, "{n} pairs; at least {MIN_PAIRS} are needed"),
            Refusal::IntervalIncludesZero => {
                f.write_str("the 95% interval of the paired difference (wider for each candidate tried before) does not exclude zero")
            }
            Refusal::LandedLoss {
                baseline,
                candidate,
            } => write!(
                f,
                "landed tasks fell from {baseline} to {candidate} under the candidate"
            ),
            Refusal::ManifestMismatch => f.write_str(
                "the manifest hash does not match the boards, outcomes and config as they are now",
            ),
            Refusal::BadValue => f.write_str("the value is not one this parameter takes"),
        }
    }
}

/// Checks a promotion of `param` on `ev`; `current` is the manifest recomputed from the store
/// now for `ev.manifest.boards`. Returns the paired statistics when it may go ahead.
pub fn check_promotion(
    param: &Param,
    ev: &EvidenceFile,
    current: &Manifest,
) -> Result<PairedStats, Refusal> {
    check_promotion_try(param, ev, current, 1)
}

/// [`check_promotion`] of the `nth` candidate tried for the parameter.
pub fn check_promotion_try(
    param: &Param,
    ev: &EvidenceFile,
    current: &Manifest,
    nth: u32,
) -> Result<PairedStats, Refusal> {
    if param.read_only {
        return Err(Refusal::ReadOnly);
    }
    if !accepts(&param.name, &ev.value) {
        return Err(Refusal::BadValue);
    }
    if ev.pairs.len() < MIN_PAIRS {
        return Err(Refusal::TooFewPairs { n: ev.pairs.len() });
    }
    let s = paired_stats_try(&ev.pairs, nth);
    // NaN (no spread to judge) is refused too.
    if s.interval.0.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return Err(Refusal::IntervalIncludesZero);
    }
    if ev.landed_candidate < ev.landed_baseline {
        return Err(Refusal::LandedLoss {
            baseline: ev.landed_baseline,
            candidate: ev.landed_candidate,
        });
    }
    let h = ev.manifest.hash();
    if h != ev.manifest_hash || current.hash() != h {
        return Err(Refusal::ManifestMismatch);
    }
    Ok(s)
}

/// `param` promoted on `ev` with `stats`: measured, with its evidence, active once the pairs
/// reach its sample threshold.
pub fn promoted(param: &Param, ev: &EvidenceFile, stats: &PairedStats) -> Param {
    let n = u32::try_from(stats.n).unwrap_or(u32::MAX);
    Param {
        value: ev.value.clone(),
        source: Source::Measured,
        evidence: Some(Evidence {
            kind: ev.kind.clone(),
            n,
            interval: stats.interval,
            manifest_hash: ev.manifest_hash.clone(),
        }),
        active: n >= param.min_samples,
        ..param.clone()
    }
}

/// `param` back at its default.
pub fn reverted(param: &Param) -> Param {
    Param {
        value: param.default.clone(),
        source: Source::Research,
        evidence: None,
        active: false,
        ..param.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_tries_need_a_wider_interval() {
        // The series agrees with the table, so its other quantiles can be trusted.
        for df in 1..=30 {
            assert!((t_mass(t975(df), df) - 0.95).abs() < 2e-4, "df {df}");
        }
        assert_eq!(t_try(5, 1), t975(5));
        // t(0.9875, 5) and t(0.995, 5) from the standard tables.
        assert!((t_try(5, 2) - 3.163).abs() < 0.01);
        assert!((t_try(5, 5) - 4.032).abs() < 0.01);
        assert!((1..20).all(|n| t_try(40, n) <= t_try(40, n + 1)));
        let pairs: Vec<(f64, f64)> = [0.1, 0.2, 0.3, 0.1, 0.2, 0.5]
            .iter()
            .map(|d| (0.0, *d))
            .collect();
        assert_eq!(paired_stats_try(&pairs, 1), paired_stats(&pairs));
        assert!(paired_stats_try(&pairs, 1).interval.0 > 0.0);
        assert!(paired_stats_try(&pairs, 9).interval.0 < 0.0);
    }
}

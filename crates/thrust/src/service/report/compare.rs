//! Compares two boards.

use super::*;

/// The paired differences' median, its bootstrap 95% interval (percentile method, fixed seed)
/// and the verdict.
pub(super) fn paired(metric: &str, higher_better: bool, mut diffs: Vec<f64>) -> PairedMetric {
    let pairs = diffs.len();
    let mut m = PairedMetric {
        metric: metric.to_owned(),
        better: if higher_better { "higher" } else { "lower" }.to_owned(),
        pairs,
        median_diff: None,
        ci_low: None,
        ci_high: None,
        verdict: "too few pairs".to_owned(),
    };
    if pairs == 0 {
        return m;
    }
    m.median_diff = Some(r2(median(&mut diffs)));
    if pairs < MIN_PAIRS {
        return m;
    }
    let mut rng = Rng::new(BOOTSTRAP_SEED);
    let n = pairs as u64;
    let mut medians = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    let mut sample = vec![0.0; pairs];
    for _ in 0..BOOTSTRAP_RESAMPLES {
        for x in sample.iter_mut() {
            *x = diffs[usize::try_from(rng.next_u64() % n).unwrap_or(0)];
        }
        medians.push(median(&mut sample));
    }
    medians.sort_unstable_by(f64::total_cmp);
    let q = |p: f64| medians[((BOOTSTRAP_RESAMPLES - 1) as f64 * p).round() as usize];
    let (lo, hi) = (q(0.025), q(0.975));
    m.ci_low = Some(r2(lo));
    m.ci_high = Some(r2(hi));
    let up = lo > 0.0;
    let down = hi < 0.0;
    m.verdict = if (up && higher_better) || (down && !higher_better) {
        "improved"
    } else if up || down {
        "worse"
    } else {
        "no difference"
    }
    .to_owned();
    m
}

/// This board against `other`, task by task (same key, fix tasks left out).
pub(super) fn compare(this: &BoardReport, other: &BoardReport) -> Comparison {
    let mut first_try = Vec::new();
    let mut cost = Vec::new();
    let mut queue = Vec::new();
    let mut drift = Vec::new();
    let mut spill = Vec::new();
    let mut pairs = 0;
    let landed_first = |t: &TaskReport| {
        f64::from(u8::from(
            t.outcome == Some(thrust_core::outcome::Outcome::Landed) && t.attempts == Some(1),
        ))
    };
    for a in this.tasks.iter().filter(|t| !t.fix) {
        let Some(b) = other.tasks.iter().find(|t| !t.fix && t.key == a.key) else {
            continue;
        };
        pairs += 1;
        queue.push(a.lost.queue - b.lost.queue);
        if let (Some(x), Some(y)) = (a.drifted, b.drifted) {
            drift.push(f64::from(u8::from(x)) - f64::from(u8::from(y)));
        }
        if let (Some(x), Some(y)) = (&a.spillover, &b.spillover) {
            spill.push(x.total as f64 - y.total as f64);
        }
        if a.outcome.is_some() && b.outcome.is_some() {
            first_try.push(landed_first(a) - landed_first(b));
        }
        let landed = |t: &TaskReport| t.outcome == Some(thrust_core::outcome::Outcome::Landed);
        if landed(a)
            && landed(b)
            && let (Some(x), Some(y)) = (a.tokens.cost_usd, b.tokens.cost_usd)
        {
            cost.push(x - y);
        }
    }
    Comparison {
        other_board_id: other.board_id.clone(),
        pairs,
        seed: BOOTSTRAP_SEED,
        resamples: BOOTSTRAP_RESAMPLES,
        metrics: vec![
            paired("landedFirstTry", true, first_try),
            paired("costPerLanded", false, cost),
            paired("queueWaitMin", false, queue),
            paired("integrationDrift", false, drift),
            paired("scopeSpillover", false, spill),
        ],
    }
}

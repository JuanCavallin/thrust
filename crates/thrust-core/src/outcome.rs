//! What became of a task: one `task_outcomes` row (schema v10) per task, written when its merge
//! item lands or fails for good and read back by `board report`. Pure types and arithmetic; the
//! service writes and reads the rows.

use serde::{Deserialize, Serialize};

/// How a task ended in the merge queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Its gated commit reached the target.
    Landed,
    /// It will not land without a person: a rejected merge, or a red or conflict past the fix
    /// limit.
    Failed,
}

impl Outcome {
    pub const ALL: [Outcome; 2] = [Outcome::Landed, Outcome::Failed];

    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Landed => "landed",
            Outcome::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Outcome> {
        Outcome::ALL.into_iter().find(|o| o.as_str() == s)
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The version of the plan rules a task was planned under; bump it when the plan lints change.
pub const PLAN_RULES_VERSION: u32 = 1;

/// A stable 16-hex-digit FNV-1a hash of `bytes`.
pub fn hash_hex(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// What a task ran with: the config an outcome should be read against.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Fingerprint {
    pub thrust_version: String,
    /// Hash of the repo's worker skill files, when it has any.
    pub skill_hash: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub tier: Option<String>,
    pub plan_rules_version: u32,
    /// Hash of the worker profile: the tiers, gate and merge settings the worker ran under.
    pub profile_hash: Option<String>,
    /// The repo's worker scaffold (the setup skills) was in place.
    pub scaffold: bool,
    /// The board's plan scaffold (ADR 0002: the checked `chore(scaffold)` commit) landed on its
    /// target before the task ran: the on/off switch `docs/measurement.md` compares.
    pub plan_scaffold: bool,
    /// Worker-context sections switched off (`THRUST_CTX_OFF`) in the task's latest session,
    /// sorted; empty (and not written) when every section was on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ctx_off: Vec<String>,
    /// Opt-ins switched on (`THRUST_CTX_ON`) in the task's latest session, sorted; empty (and
    /// not written) when there were none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ctx_on: Vec<String>,
}

/// One `task_outcomes` row. A task has at most one: a later outcome (a failed merge a person
/// approved and that then landed) replaces the earlier one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeRecord {
    pub task_id: String,
    pub board_id: String,
    pub key: String,
    pub outcome: Outcome,
    /// Gate attempts of the merge item (1 when it landed on its first run).
    pub attempts: u32,
    /// The first task of the fix chain, for a fix task.
    pub fix_of: Option<String>,
    /// The commit the gate verified, when it got that far.
    pub gate_sha: Option<String>,
    /// Why it failed, or the landing's note.
    pub reason: Option<String>,
    /// Headless spend on the task, summed over its sessions.
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: Option<f64>,
    /// When the first headless session on the task started, if one did.
    pub started_at: Option<String>,
    /// When the outcome was recorded.
    pub at: String,
    /// Tool calls the sessions wasted: re-reads of unchanged files, identical failing reruns
    /// and calls after the last green test. Kept in the task's ledger, not the row.
    #[serde(default)]
    pub wasted_turns: u32,
}

/// Totals over a board's outcome records.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeTotals {
    pub landed: usize,
    pub failed: usize,
    /// Gate attempts over every record.
    pub attempts: u64,
    /// Records that took more than one gate attempt.
    pub retried: usize,
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// The sum of the known costs; `None` when no record has one.
    pub cost_usd: Option<f64>,
}

/// The totals of `records`.
pub fn totals(records: &[OutcomeRecord]) -> OutcomeTotals {
    let mut t = OutcomeTotals::default();
    for r in records {
        match r.outcome {
            Outcome::Landed => t.landed += 1,
            Outcome::Failed => t.failed += 1,
        }
        t.attempts += u64::from(r.attempts);
        if r.attempts > 1 {
            t.retried += 1;
        }
        t.tokens_in += r.tokens_in;
        t.tokens_out += r.tokens_out;
        if let Some(c) = r.cost_usd {
            *t.cost_usd.get_or_insert(0.0) += c;
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(key: &str, outcome: Outcome, attempts: u32, cost: Option<f64>) -> OutcomeRecord {
        OutcomeRecord {
            task_id: format!("t_{key}"),
            board_id: "b_1".into(),
            key: key.into(),
            outcome,
            attempts,
            fix_of: None,
            gate_sha: None,
            reason: None,
            tokens_in: 10,
            tokens_out: 5,
            cost_usd: cost,
            started_at: None,
            at: "2026-12-16T00:00:00Z".into(),
            wasted_turns: 0,
        }
    }

    #[test]
    fn outcome_round_trips_its_name() {
        for o in Outcome::ALL {
            assert_eq!(Outcome::parse(o.as_str()), Some(o));
            assert_eq!(serde_json::to_value(o).unwrap(), o.as_str());
        }
        assert_eq!(Outcome::parse("red"), None);
    }

    #[test]
    fn totals_count_outcomes_retries_and_known_costs() {
        assert_eq!(totals(&[]), OutcomeTotals::default());
        let t = totals(&[
            rec("a", Outcome::Landed, 1, Some(0.5)),
            rec("b", Outcome::Landed, 3, None),
            rec("c", Outcome::Failed, 2, Some(0.25)),
        ]);
        assert_eq!((t.landed, t.failed, t.attempts, t.retried), (2, 1, 6, 2));
        assert_eq!((t.tokens_in, t.tokens_out), (30, 15));
        assert_eq!(t.cost_usd, Some(0.75));
        assert_eq!(totals(&[rec("a", Outcome::Failed, 1, None)]).cost_usd, None);
    }

    #[test]
    fn record_serializes_in_camel_case() {
        let v = serde_json::to_value(rec("a", Outcome::Landed, 1, None)).unwrap();
        assert_eq!(v["taskId"], "t_a");
        assert_eq!(v["outcome"], "landed");
        assert_eq!(v["tokensIn"], 10);
        assert!(v["costUsd"].is_null());
    }
}

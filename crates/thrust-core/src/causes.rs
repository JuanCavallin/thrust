//! Causes: repeated evidence that something should be fixed. Pure rules for when evidence is
//! enough, in what order causes are worked, and when one may be filed again.

use serde::Serialize;

use crate::evlog::{Subject, names};

names!(
/// Where a cause's evidence comes from.
CauseKind {
    Failure => "failure",
    Infra => "infra",
    Landing => "landing",
    Prediction => "prediction",
    Tuned => "tuned",
    Study => "study",
    Goal => "goal",
    Todo => "todo",
    Board => "board",
    Mechanical => "mechanical",
});

impl CauseKind {
    /// Pieces of evidence that make a cause a candidate: different tasks for a failure,
    /// occurrences in [`INFRA_DAYS`] for infrastructure, landings that touch one file, tasks of
    /// imported boards. One mechanical failure of an imported board is enough.
    pub fn threshold(self) -> u32 {
        match self {
            CauseKind::Failure | CauseKind::Landing | CauseKind::Board => 2,
            CauseKind::Infra => 3,
            CauseKind::Prediction
            | CauseKind::Tuned
            | CauseKind::Study
            | CauseKind::Goal
            | CauseKind::Todo
            | CauseKind::Mechanical => 1,
        }
    }
}

/// The window infra failures are counted in, days.
pub const INFRA_DAYS: i64 = 7;
/// The window minutes lost are summed over, days.
pub const COST_DAYS: i64 = 14;

/// A cause with its evidence.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cause {
    pub key: String,
    pub kind: CauseKind,
    pub subject: Subject,
    /// Pieces of evidence, as [`CauseKind::threshold`] counts them.
    pub count: u32,
    /// Minutes lost in the last [`COST_DAYS`].
    pub minutes: f64,
    /// One line: what keeps happening. From tool output, so untrusted.
    pub summary: String,
    /// Rows it rests on, as `<table>:<id>`.
    pub evidence: Vec<String>,
    /// Files it points at.
    pub paths: Vec<String>,
}

/// The stable key of a cause: its kind and what identifies it, never counts or times.
pub fn cause_key(kind: CauseKind, identity: &str) -> String {
    format!(
        "c_{}",
        crate::outcome::hash_hex(format!("{}\n{identity}", kind.as_str()).as_bytes())
    )
}

/// The candidates among `causes`, most minutes lost first (then most evidence, then key, so
/// the order is total).
pub fn candidates(mut causes: Vec<Cause>) -> Vec<Cause> {
    causes.retain(|c| c.count >= c.kind.threshold());
    causes.sort_by(|a, b| {
        b.minutes
            .total_cmp(&a.minutes)
            .then(b.count.cmp(&a.count))
            .then(a.key.cmp(&b.key))
    });
    causes
}

/// Whether a cause may be filed: never filed before, or its evidence has at least doubled
/// since. Open, landed and dismissed causes are treated alike.
pub fn may_file(filed_count: Option<u32>, count: u32) -> bool {
    filed_count.is_none_or(|n| count >= n.max(1).saturating_mul(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cause(key: &str, kind: CauseKind, count: u32, minutes: f64) -> Cause {
        Cause {
            key: key.into(),
            kind,
            subject: Subject::Repo,
            count,
            minutes,
            summary: String::new(),
            evidence: Vec::new(),
            paths: Vec::new(),
        }
    }

    #[test]
    fn thresholds_and_order() {
        let got = candidates(vec![
            cause("few", CauseKind::Failure, 1, 99.0),
            cause("infra2", CauseKind::Infra, 2, 99.0),
            cause("b", CauseKind::Landing, 2, 5.0),
            cause("a", CauseKind::Prediction, 1, 5.0),
            cause("c", CauseKind::Infra, 3, 50.0),
        ]);
        let keys: Vec<&str> = got.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["c", "b", "a"]);
    }

    #[test]
    fn a_filed_cause_comes_back_only_when_its_evidence_doubled() {
        assert!(may_file(None, 1));
        assert!(!may_file(Some(2), 3));
        assert!(may_file(Some(2), 4));
        assert!(!may_file(Some(0), 1));
    }

    #[test]
    fn a_key_depends_on_kind_and_identity_only() {
        let a = cause_key(CauseKind::Failure, "x");
        assert_eq!(a, cause_key(CauseKind::Failure, "x"));
        assert_ne!(a, cause_key(CauseKind::Infra, "x"));
        assert_ne!(a, cause_key(CauseKind::Failure, "y"));
    }
}

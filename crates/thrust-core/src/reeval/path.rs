//! The accuracy-first decision when a session crosses the context knee or stops: resume it,
//! restart it in place with a handoff, or recommend an escalation to the planner.
//!
//! [`decide_path`] wraps [`choose_continuation`] (its reason codes are reused, not copied):
//! accuracy signals first (stuck, same red twice, context at the knee), then the transcript and
//! cache rules, and token cost only where accuracy ties. A task already restarted
//! [`ESCALATE_AFTER_RESTARTS`] times with at least half its criteria unmet is not restarted
//! again: the planner gets the unmet criteria (decision D1: a recommendation only; nothing on
//! the board changes).

use serde::Serialize;

use crate::continuation::{Continuation, StopFacts, choose_continuation};

/// Restarts after which a task with half its criteria unmet escalates instead.
pub const ESCALATE_AFTER_RESTARTS: u32 = 2;
/// The reason code of an escalation.
pub const ESCALATE_UNMET: &str = "escalate_unmet";

/// What [`decide_path`] reads beyond the stop facts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathFacts {
    pub stop: StopFacts,
    /// Restarts the task already had.
    pub restarts: u32,
    /// The task's criteria, and the ids of those not yet shown met.
    pub criteria: u32,
    pub unmet: Vec<String>,
}

/// Which way to go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Path {
    /// Keep the session's transcript (resume it, or fork it when it was cut mid-call).
    Resume { fork: bool },
    /// A fresh session in the same worktree with the last checkpoint's handoff.
    Restart,
    /// Tell the planner; the criteria listed are still unmet.
    Escalate { unmet: Vec<String> },
}

/// The path and its reason code (one of `continuation::reason` or [`ESCALATE_UNMET`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub path: Path,
    pub reason: &'static str,
}

/// Whether at least half of `criteria` are unmet (a task without criteria never is).
fn mostly_unmet(f: &PathFacts) -> bool {
    f.criteria > 0 && (f.unmet.len() as u64) * 2 >= u64::from(f.criteria)
}

/// Decides how to go on; see the module docs.
pub fn decide_path(f: &PathFacts) -> Decision {
    let (c, reason) = choose_continuation(&f.stop);
    let path = match c {
        Continuation::Resume => Path::Resume { fork: false },
        Continuation::Fork => Path::Resume { fork: true },
        Continuation::Fresh if f.restarts >= ESCALATE_AFTER_RESTARTS && mostly_unmet(f) => {
            return Decision {
                path: Path::Escalate {
                    unmet: f.unmet.clone(),
                },
                reason: ESCALATE_UNMET,
            };
        }
        Continuation::Fresh => Path::Restart,
    };
    Decision { path, reason }
}

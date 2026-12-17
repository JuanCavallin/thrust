//! Scope requests: where a worker's request to write a path outside its scope goes, from who
//! owns the path, what kind of change it is and what kind of file. Pure.
//!
//! Contract: the types are final; [`route`] is a stub until the scope-routing task fills it in.

use serde::{Deserialize, Serialize};

/// Who holds the path now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "taskId")]
pub enum Owner {
    /// No task's scope names it.
    Nobody,
    /// Only tasks that already landed.
    Landed,
    /// A task not started yet (its id).
    Pending(String),
    /// A task being worked now (its id).
    Running(String),
}

/// What the requested change does to the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// Formatting, an import, a rename the compiler forces.
    Mechanical,
    /// New items only; nothing existing changes.
    Additive,
    /// Existing behavior changes.
    Modifying,
    /// Existing callers break.
    Breaking,
}

/// What kind of file the path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileClass {
    /// A module list or registration (`mod x;`, an index file).
    Wiring,
    Test,
    /// A contract file other tasks build on.
    Contract,
    /// A shared manifest or lockfile.
    Hot,
    Normal,
}

/// How far a request goes, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    /// Granted on the spot: a mechanical change.
    L1Mechanical,
    /// Granted, recorded for the planner.
    L2Granted,
    /// Deferred to the owner, applied after it lands.
    L3Deferred,
    /// The planner decides.
    L4Planner,
    /// A decision for a person.
    L5Decision,
}

/// Where a request about a path held by `owner`, of `kind`, on a file of `class` goes.
pub fn route(owner: &Owner, kind: ChangeKind, class: FileClass) -> Result<Level, String> {
    let _ = (owner, kind, class);
    Err("scoperoute::route is not implemented yet".to_owned())
}

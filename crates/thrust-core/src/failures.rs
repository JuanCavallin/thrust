//! The failure ledger's pure half (schema v14): what a recorded failure is, what resolved it,
//! when a repeated failure counts as known and how a known one is shown to a worker.
//!
//! A known failure is evidence, not advice: it names the task that landed after hitting the
//! same signature, the commit, the paths it changed and the tests that flipped to passing.
//! The service records and reads the rows; this module decides and renders.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What kind of record a failure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The merge gate's tests or checks went red.
    GateRed,
    /// The gate failed for a reason outside the change (disk, network, toolchain).
    Infra,
    /// The scope or command gate refused a worker's call.
    Refusal,
}

impl FailureKind {
    /// The column value (`gate_red`, `infra`, `refusal`).
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::GateRed => "gate_red",
            FailureKind::Infra => "infra",
            FailureKind::Refusal => "refusal",
        }
    }

    /// The kind a column value names, if any.
    pub fn parse(s: &str) -> Option<FailureKind> {
        match s {
            "gate_red" => Some(FailureKind::GateRed),
            "infra" => Some(FailureKind::Infra),
            "refusal" => Some(FailureKind::Refusal),
            _ => None,
        }
    }
}

/// One failure a task hit: its normalized signature and the failing test ids, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureEvent {
    pub repo_root: String,
    pub kind: FailureKind,
    pub signature: String,
    pub task_id: String,
    pub tests: Vec<String>,
    /// A failing test also passed on a rerun of the same gate (test_results).
    pub flaky: bool,
}

/// A task that hit a signature and then landed: the evidence of what fixed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resolution {
    pub task_id: String,
    pub commit: String,
    pub paths: Vec<String>,
    pub tests_flipped: Vec<String>,
}

/// A signature seen across tasks, with the resolutions that still hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownFailure {
    pub signature: String,
    pub kind: FailureKind,
    pub seen_tasks: u32,
    pub resolutions: Vec<Resolution>,
    /// Tasks shown this failure that went red on the same signature again.
    pub failed_reuse: u32,
}

/// Tasks that must have hit a signature before it is known.
pub const MIN_SEEN_TASKS: u32 = 2;
/// Failed reuses after which a known failure is no longer shown.
pub const MAX_FAILED_REUSE: u32 = 2;

/// Whether a signature counts as known: seen in two or more tasks, resolved at least once and
/// shown without success fewer than two times. Flaky signatures and resolutions whose paths
/// changed since are filtered out before this is asked.
pub fn is_known(seen_tasks: u32, resolutions: usize, failed_reuse: u32) -> bool {
    seen_tasks >= MIN_SEEN_TASKS && resolutions >= 1 && failed_reuse < MAX_FAILED_REUSE
}

/// Whether a resolution still describes the code: every path it changed has the same blob at
/// HEAD as at the resolution (`at_head` lacks a path that was deleted since). A resolution that
/// recorded no blobs proves nothing and does not hold.
pub fn resolution_holds(
    at_resolution: &BTreeMap<String, String>,
    at_head: &BTreeMap<String, String>,
) -> bool {
    !at_resolution.is_empty()
        && at_resolution
            .iter()
            .all(|(path, blob)| at_head.get(path) == Some(blob))
}

/// A known failure as plain text for a worker's prompt, at most `max_chars` characters (cut on
/// a char boundary with a trailing `…`). The caller wraps it as untrusted content: the
/// signature and the paths come from tool output and task diffs.
pub fn render_known(k: &KnownFailure, max_chars: usize) -> String {
    let mut s = format!(
        "known failure ({}, seen in {} tasks): {}\n",
        k.kind.as_str(),
        k.seen_tasks,
        k.signature.trim()
    );
    for r in &k.resolutions {
        let short = r.commit.get(..12).unwrap_or(&r.commit);
        s.push_str(&format!(
            "  resolved by task {} at {short}: changed {}",
            r.task_id,
            list(&r.paths)
        ));
        if !r.tests_flipped.is_empty() {
            s.push_str(&format!("; tests now passing: {}", list(&r.tests_flipped)));
        }
        s.push('\n');
    }
    clip(&s, max_chars)
}

fn list(items: &[String]) -> String {
    const SHOWN: usize = 6;
    let mut out = items
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > SHOWN {
        out.push_str(&format!(" (+{} more)", items.len() - SHOWN));
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

/// `s` cut to at most `max` chars, ending in `…` when cut.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> KnownFailure {
        KnownFailure {
            signature: "test foo::bar failed".into(),
            kind: FailureKind::GateRed,
            seen_tasks: 2,
            resolutions: vec![Resolution {
                task_id: "t1".into(),
                commit: "0123456789abcdef".into(),
                paths: vec!["src/a.rs".into()],
                tests_flipped: vec!["foo::bar".into()],
            }],
            failed_reuse: 0,
        }
    }

    #[test]
    fn known_needs_two_tasks_a_resolution_and_few_failed_reuses() {
        assert!(is_known(2, 1, 0));
        assert!(is_known(3, 2, 1));
        assert!(!is_known(1, 1, 0));
        assert!(!is_known(2, 0, 0));
        assert!(!is_known(2, 1, 2));
    }

    #[test]
    fn render_names_the_evidence_and_respects_the_cap() {
        let s = render_known(&known(), 1000);
        assert!(s.contains("seen in 2 tasks"), "{s}");
        assert!(s.contains("0123456789ab"), "{s}");
        assert!(s.contains("src/a.rs") && s.contains("foo::bar"), "{s}");
        let short = render_known(&known(), 20);
        assert_eq!(short.chars().count(), 20);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn kinds_round_trip() {
        for k in [
            FailureKind::GateRed,
            FailureKind::Infra,
            FailureKind::Refusal,
        ] {
            assert_eq!(FailureKind::parse(k.as_str()), Some(k));
        }
        assert_eq!(FailureKind::parse("x"), None);
    }
}

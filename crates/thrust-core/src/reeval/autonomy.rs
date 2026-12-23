//! Bounded autonomy: which board edits the runner may make on its own. In `Manual` mode it
//! makes none. In `Bounded` mode it may order two sibling tasks whose scopes conflict, by adding
//! one dependency edge, within a per-generation and a per-board cap.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::state::TaskStatus;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Autonomy {
    #[default]
    Manual,
    Bounded,
    /// Within the limits of `thrust loop allow`, and only on boards the loop made. Never a
    /// value of `settings.json`.
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoLimits {
    pub max_per_generation: u32,
    pub max_per_board: u32,
}

/// One task as the autonomy policy sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoTask {
    pub id: String,
    pub status: TaskStatus,
    pub deps: Vec<String>,
    pub scope: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AutoEdit {
    /// `task` gains a dependency on `after`.
    AddEdge {
        task: String,
        after: String,
        why: String,
    },
}

/// Whether a task may gain a dependency: it has not started.
fn editable(s: TaskStatus) -> bool {
    matches!(
        s,
        TaskStatus::Pending | TaskStatus::Ready | TaskStatus::Queued
    )
}

/// Whether a task can still conflict with another.
fn live(s: TaskStatus) -> bool {
    !matches!(
        s,
        TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
    )
}

/// Whether `to` is reachable from `from` along dependency edges.
fn reaches(deps: &BTreeMap<&str, BTreeSet<&str>>, from: &str, to: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![from];
    while let Some(n) = stack.pop() {
        if n == to {
            return true;
        }
        if seen.insert(n)
            && let Some(ds) = deps.get(n)
        {
            stack.extend(ds.iter().copied());
        }
    }
    false
}

/// Pure: the edits Bounded mode makes for `conflicts` (pairs of sibling task ids whose scopes
/// overlap). Manual mode returns nothing. For each pair, in sorted order, that is still
/// unordered (neither reaches the other), one edge is added: the task that has not started
/// depends on the other; when both have not started, the larger id depends on the smaller. A
/// pair where neither task can gain a dependency (running, in review, settled), a pair with a
/// task missing or settled, and a self-pair get nothing. At most `max_per_generation` edits come
/// out, and no more than `max_per_board - applied`.
pub fn plan_auto(
    mode: Autonomy,
    limits: &AutoLimits,
    applied: u32,
    tasks: &[AutoTask],
    conflicts: &[(String, String)],
) -> Vec<AutoEdit> {
    if mode == Autonomy::Manual {
        return Vec::new();
    }
    let room = limits
        .max_per_generation
        .min(limits.max_per_board.saturating_sub(applied)) as usize;
    if room == 0 {
        return Vec::new();
    }
    let by_id: BTreeMap<&str, &AutoTask> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut deps: BTreeMap<&str, BTreeSet<&str>> = by_id
        .iter()
        .map(|(id, t)| (*id, t.deps.iter().map(String::as_str).collect()))
        .collect();
    let pairs: BTreeSet<(&str, &str)> = conflicts
        .iter()
        .filter(|(a, b)| a != b)
        .map(|(a, b)| {
            if a < b {
                (a.as_str(), b.as_str())
            } else {
                (b.as_str(), a.as_str())
            }
        })
        .collect();

    let mut out = Vec::new();
    for (a, b) in pairs {
        if out.len() >= room {
            break;
        }
        let (Some(ta), Some(tb)) = (by_id.get(a), by_id.get(b)) else {
            continue;
        };
        if !live(ta.status) || !live(tb.status) {
            continue;
        }
        if reaches(&deps, a, b) || reaches(&deps, b, a) {
            continue;
        }
        let (task, after) = if editable(tb.status) {
            (*tb, *ta)
        } else if editable(ta.status) {
            (*ta, *tb)
        } else {
            continue;
        };
        let shared: Vec<&str> = task
            .scope
            .iter()
            .filter(|s| after.scope.contains(s))
            .map(String::as_str)
            .collect();
        let why = if shared.is_empty() {
            format!("write scope overlaps with {}", after.id)
        } else {
            format!(
                "write scope overlaps with {} ({})",
                after.id,
                shared.join(", ")
            )
        };
        deps.entry(task.id.as_str())
            .or_default()
            .insert(after.id.as_str());
        out.push(AutoEdit::AddEdge {
            task: task.id.clone(),
            after: after.id.clone(),
            why,
        });
    }
    out
}

//! The re-evaluation loop's service half (spec 2026-12-15 planner, section 6): builds the
//! snapshot, runs `thrust_core::reeval::reeval` and, with apply semantics, records and applies
//! the actions. The merge runner (after a landing) and `task verify` call
//! [`Service::reeval_after`]; its errors become events and never fail them.
//!
//! The policy cannot see what it already did outside the snapshot, so the service drops repeats
//! before applying: an `Expand` already applied (its note is on the task until the holder
//! submits the sub-plan), a `Resplit` while the task has an open resplit proposal, and an
//! `Escalate` already sent for the same task and trigger kind. A dry run shows the same list.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::reeval::{Action, Snapshot, TaskSnap, Trigger, reeval};
use thrust_core::state::TaskStatus;
use thrust_core::treecaps::Envelope;
use thrust_store::{Conn, EventType, Tx, rusqlite};

pub mod regulate;

use super::merge::queue::{FIX_KINDS, fix_reason};
use super::{
    Board, BoardError, Code, MAX_OPEN_PER_BOARD, NOTE_CAP, Result, Service, Task, TaskPatch,
    list_tasks, must_board, must_task,
};

/// Who files resplit proposals and, without a caller session, writes the loop's events.
pub const REEVAL_SESSION: &str = "thrust-reeval";

/// The answers to an escalation of an unattended board: its planner chooses, nobody else is there.
const ESCALATED: [&str; 3] = ["continue it", "replace it", "drop it"];

/// The most fix links followed up one chain (a corrupt chain cannot loop).
const MAX_CHAIN: u32 = 64;

/// What `plan reeval` prints.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReevalReport {
    pub board_id: String,
    pub generation: u32,
    pub trigger: Option<Trigger>,
    pub actions: Vec<Action>,
    pub applied: bool,
}

/// What the loop already did on a board, read back from its events and proposals.
#[derive(Default)]
struct Done {
    expanded: BTreeSet<String>,
    /// `(task, trigger kind)`.
    escalated: BTreeSet<(String, String)>,
    open_resplits: BTreeSet<String>,
    open_proposals: usize,
}

fn trigger_kind(t: Option<&Trigger>) -> String {
    t.and_then(|t| serde_json::to_value(t).ok())
        .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "none".into())
}

fn target(a: &Action) -> &str {
    match a {
        Action::Expand { task }
        | Action::Resplit { task, .. }
        | Action::Degrade { task, .. }
        | Action::Escalate { task, .. } => task,
    }
}

/// The last `cap` UTF-16 units of `s` (the note cap counts like JS `length`).
fn keep_tail(s: &str, cap: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices().rev() {
        used += c.len_utf16();
        if used > cap {
            return &s[i + c.len_utf8()..];
        }
    }
    s
}

fn generation(c: &Conn, board_id: &str) -> Result<u32> {
    Ok(c.query_row(
        "SELECT reeval_generation FROM boards WHERE id = ?1",
        [board_id],
        |r| r.get(0),
    )?)
}

/// `task -> count` from a two-column query bound to the board id.
fn counts(c: &Conn, sql: &str, board_id: &str) -> Result<BTreeMap<String, u32>> {
    let mut st = c.prepare_cached(sql)?;
    let rows = st.query_map([board_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Each task's place in its fix chain: a fix task is one deeper than the task whose failed
/// merge item names it (`<kind> → <fix key>`), the first task of a chain is 0.
fn fix_depths(c: &Conn, board_id: &str, tasks: &[Task]) -> Result<BTreeMap<String, u32>> {
    let mut st = c.prepare_cached(
        "SELECT task_id, reason FROM merge_items
         WHERE board_id = ?1 AND state IN ('conflict', 'red') AND reason IS NOT NULL",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    // fix key -> the task it stands in for
    let mut parent: BTreeMap<String, String> = BTreeMap::new();
    for row in rows {
        let (task, reason) = row?;
        for kind in FIX_KINDS {
            if let Some(key) = reason.strip_prefix(&fix_reason(kind, "")) {
                parent.insert(key.to_owned(), task.clone());
            }
        }
    }
    let key_of: BTreeMap<&str, &str> = tasks
        .iter()
        .map(|t| (t.id.as_str(), t.key.as_str()))
        .collect();
    let mut out = BTreeMap::new();
    for t in tasks {
        let mut depth = 0;
        let mut key = t.key.as_str();
        while depth < MAX_CHAIN {
            let Some(up) = parent.get(key).and_then(|id| key_of.get(id.as_str())) else {
                break;
            };
            depth += 1;
            key = up;
        }
        out.insert(t.id.clone(), depth);
    }
    Ok(out)
}

fn snapshot_in(c: &Conn, board_id: &str) -> Result<Snapshot> {
    must_board(c, board_id)?;
    let generation = generation(c, board_id)?;
    let tasks = list_tasks(c, board_id)?;
    let failed_verifies = counts(
        c,
        "SELECT e.task_id, COUNT(*) FROM evidence e JOIN tasks t ON t.id = e.task_id
         WHERE t.board_id = ?1 AND e.kind = 'verify' AND e.ok = 0 GROUP BY e.task_id",
        board_id,
    )?;
    let red_merges = counts(
        c,
        "SELECT task_id, COUNT(*) FROM merge_items
         WHERE board_id = ?1 AND state = 'red' GROUP BY task_id",
        board_id,
    )?;
    let children = counts(
        c,
        "SELECT b.parent_task_id, COUNT(*) FROM boards b JOIN tasks t ON t.id = b.parent_task_id
         WHERE t.board_id = ?1 GROUP BY b.parent_task_id",
        board_id,
    )?;
    let depths = fix_depths(c, board_id, &tasks)?;
    let n = |m: &BTreeMap<String, u32>, id: &str| m.get(id).copied().unwrap_or(0);
    Ok(Snapshot {
        tasks: tasks
            .iter()
            .map(|t| TaskSnap {
                id: t.id.clone(),
                status: t.status,
                deps: t.depends_on.clone(),
                deferred: t.plan_or_fallback().deferred(),
                attempts: n(&failed_verifies, &t.id) + n(&red_merges, &t.id),
                fix_depth: n(&depths, &t.id),
                has_child_board: n(&children, &t.id) > 0,
            })
            .collect(),
        generation,
    })
}

fn done_in(c: &Conn, board_id: &str) -> Result<Done> {
    let mut d = Done::default();
    let mut st = c.prepare_cached(
        "SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq",
    )?;
    let rows = st.query_map(
        rusqlite::params![board_id, EventType::ReevalApplied.as_str()],
        |r| r.get::<_, String>(0),
    )?;
    for row in rows {
        let Ok(v) = serde_json::from_str::<Value>(&row?) else {
            continue;
        };
        let action = &v["action"];
        let Some(task) = action["task"].as_str() else {
            continue;
        };
        match action["kind"].as_str() {
            Some("expand") => {
                d.expanded.insert(task.to_owned());
            }
            Some("escalate") => {
                let kind = v["trigger"]["kind"].as_str().unwrap_or("none");
                d.escalated.insert((task.to_owned(), kind.to_owned()));
            }
            _ => {}
        }
    }
    let mut st = c.prepare_cached(
        "SELECT op, task_id, proposed_by FROM task_proposals
         WHERE board_id = ?1 AND status = 'proposed'",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (op, task, by) = row?;
        d.open_proposals += 1;
        if let Some(task) = task.filter(|_| op == "update" && by == REEVAL_SESSION) {
            d.open_resplits.insert(task);
        }
    }
    Ok(d)
}

/// The policy's actions minus what was already done; a resplit the board has no room for
/// escalates instead.
fn filtered(policy: Vec<Action>, done: &Done, trigger: Option<&Trigger>) -> Vec<Action> {
    let kind = trigger_kind(trigger);
    let mut open = done.open_proposals;
    let mut out = Vec::new();
    for a in policy {
        let a = match a {
            Action::Expand { task } if done.expanded.contains(&task) => continue,
            Action::Resplit { task, .. } if done.open_resplits.contains(&task) => continue,
            Action::Resplit { task, reason } if open >= MAX_OPEN_PER_BOARD => Action::Escalate {
                task,
                reason: format!(
                    "{reason}; the board already has {MAX_OPEN_PER_BOARD} open proposals"
                ),
            },
            Action::Resplit { task, reason } => {
                open += 1;
                Action::Resplit { task, reason }
            }
            a => a,
        };
        if let Action::Escalate { task, .. } = &a
            && done.escalated.contains(&(task.clone(), kind.clone()))
        {
            continue;
        }
        out.push(a);
    }
    out
}

/// Whether the loop runs on this board: open and kept here (a pushed board lives on its server).
fn live(b: &Board) -> bool {
    b.status.is_open() && b.managed_on().is_none()
}

impl Service<'_> {
    /// The policy's view of a board.
    pub fn reeval_snapshot(&self, board_id: &str) -> Result<Snapshot> {
        self.read(|c| snapshot_in(c, board_id))
    }

    /// `plan reeval`: the actions for `trigger`; with `apply` (the planner, `session`) each is
    /// recorded as an event and applied, and the board's generation goes up by one.
    ///
    /// No trigger re-scans the deferred tasks only. A board that is settled or managed on a
    /// server gets no actions. The generation goes up only when something was applied, so
    /// quiet landings do not use up the envelope.
    pub fn reeval_board(
        &self,
        board_id: &str,
        trigger: Option<&Trigger>,
        apply: bool,
        session: Option<&str>,
    ) -> Result<ReevalReport> {
        let run = |c: &Conn| -> Result<(u32, Vec<Action>)> {
            let board = must_board(c, board_id)?;
            let s = snapshot_in(c, board_id)?;
            if !live(&board) {
                return Ok((s.generation, Vec::new()));
            }
            // Landed, Blocked and ProposalAccepted carry no task action: with no trigger the
            // policy only re-scans deferred tasks.
            let scan = Trigger::Landed {
                task: String::new(),
            };
            let policy = reeval(&s, trigger.unwrap_or(&scan), &Envelope::default());
            Ok((
                s.generation,
                filtered(policy, &done_in(c, board_id)?, trigger),
            ))
        };
        if !apply {
            let (generation, actions) = self.read(run)?;
            return Ok(ReevalReport {
                board_id: board_id.to_owned(),
                generation,
                trigger: trigger.cloned(),
                actions,
                applied: false,
            });
        }
        let actor = session.filter(|s| !s.is_empty()).unwrap_or(REEVAL_SESSION);
        self.tx(|tx| {
            let (mut generation, actions) = run(tx)?;
            for a in &actions {
                self.apply_action(tx, board_id, a, actor)?;
                Self::event(
                    tx,
                    board_id,
                    EventType::ReevalApplied,
                    json!({ "generation": generation, "trigger": trigger, "action": a }),
                    Some(target(a)),
                    Some(actor),
                )?;
            }
            if !actions.is_empty() {
                generation += 1;
                tx.execute(
                    "UPDATE boards SET reeval_generation = ?1, updated_at = ?2 WHERE id = ?3",
                    rusqlite::params![generation, tx.now(), board_id],
                )?;
            }
            Ok(ReevalReport {
                board_id: board_id.to_owned(),
                generation,
                trigger: trigger.cloned(),
                actions,
                applied: true,
            })
        })
    }

    /// Re-evaluates after a merge or verify with apply semantics. Never fails: an error is
    /// recorded as a `reeval.error` event and no actions are returned.
    pub fn reeval_after(&self, board_id: &str, trigger: &Trigger) -> Vec<Action> {
        match self.reeval_board(board_id, Some(trigger), true, None) {
            Ok(r) => r.actions,
            Err(e) => {
                let data =
                    json!({ "trigger": trigger, "code": e.code.as_str(), "error": e.message });
                let task = match trigger {
                    Trigger::Landed { task }
                    | Trigger::Red { task }
                    | Trigger::Blocked { task }
                    | Trigger::Stalled { task, .. }
                    | Trigger::ProposalAccepted { task } => task.as_str(),
                };
                let logged = self.tx(|tx| {
                    Self::event(
                        tx,
                        board_id,
                        EventType::ReevalError,
                        data,
                        Some(task),
                        Some(REEVAL_SESSION),
                    )
                });
                if let Err(e2) = logged {
                    crate::hooks::log_error(
                        self.store().path(),
                        "reeval",
                        &format!("{e}; recording it failed: {e2}"),
                    );
                }
                Vec::new()
            }
        }
    }

    // ---- internals

    fn apply_action(&self, tx: &Tx, board_id: &str, a: &Action, actor: &str) -> Result<()> {
        let task = must_task(tx, target(a))?;
        if task.board_id != board_id {
            return Err(BoardError::new(
                Code::Invalid,
                format!("task {} is not on board {board_id}", task.id),
            ));
        }
        match a {
            Action::Expand { .. } => Self::expand_note(tx, &task, actor),
            Action::Resplit { reason, .. } => Self::resplit_proposal(tx, &task, reason),
            Action::Escalate { reason, .. } => {
                let board = must_board(tx, board_id)?;
                if super::unattended::load(tx, board_id)?.is_some() {
                    let question = format!(
                        "Re-evaluation gave up on task {}: {reason}. What happens to it?",
                        task.key
                    );
                    return Self::open_decision(tx, &task, actor, &question, &ESCALATED);
                }
                let to = board.created_by_session.as_deref();
                let body = format!(
                    "re-evaluation escalates task {} ({}): {reason}; a person has to decide",
                    task.key, task.id
                );
                let at = tx.now();
                let id = Self::insert_message(tx, board_id, actor, to, &body, &at)?;
                Self::event(
                    tx,
                    board_id,
                    EventType::Message,
                    json!({ "messageId": id, "to": to }),
                    None,
                    Some(actor),
                )?;
                Ok(())
            }
            Action::Degrade { reason, .. } => {
                let mut plan = task.plan_or_fallback();
                plan.extra.remove("expand");
                Self::patch(
                    tx,
                    &task.id,
                    TaskPatch {
                        plan: Some(plan),
                        ..Default::default()
                    },
                )?;
                Self::event(
                    tx,
                    board_id,
                    EventType::ExpansionDegraded,
                    json!({ "reason": reason, "by": "reeval" }),
                    Some(&task.id),
                    Some(actor),
                )?;
                Ok(())
            }
        }
    }

    /// Expand: "sub-plan first" on the task's note, which its next claimant reads; a running
    /// holder is told at once. The oldest note text goes past [`NOTE_CAP`].
    fn expand_note(tx: &Tx, t: &Task, actor: &str) -> Result<()> {
        let at = tx.now();
        let text = format!(
            "sub-plan first: run thrust plan subplan {} <plan> before other work on this task",
            t.id
        );
        let line = format!("[re-evaluation {at}] {text}");
        let note = match t.note.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => format!("{n}\n{line}"),
            None => line,
        };
        Self::patch(
            tx,
            &t.id,
            TaskPatch {
                note: Some(Some(keep_tail(&note, NOTE_CAP).to_owned())),
                ..Default::default()
            },
        )?;
        Self::event(
            tx,
            &t.board_id,
            EventType::TaskAmended,
            json!({ "text": text }),
            Some(&t.id),
            Some(actor),
        )?;
        if let Some(holder) = t
            .claimed_by
            .as_deref()
            .filter(|c| t.status == TaskStatus::Running && !c.is_empty())
        {
            Self::insert_message(
                tx,
                &t.board_id,
                actor,
                Some(holder),
                &format!("Task {}: {text}", t.key),
                &at,
            )?;
        }
        Ok(())
    }

    /// Resplit: an update proposal for the planner. Written directly, not through `propose`:
    /// that dry-runs the edit, and a red task is running or failed, which `edit` refuses.
    fn resplit_proposal(tx: &Tx, t: &Task, reason: &str) -> Result<()> {
        let id = format!("p_{}", uuid::Uuid::new_v4().simple());
        let why = format!(
            "resplit: {reason}; split this task into smaller ones (or replace it) before it runs again"
        );
        tx.execute(
            "INSERT INTO task_proposals (id, board_id, op, task_id, title, acceptance, \
             write_scope_json, depends_on_json, reason, proposed_by, proposed_from_task, \
             status, created_at) \
             VALUES (?1, ?2, 'update', ?3, ?4, NULL, NULL, '[]', ?5, ?6, NULL, 'proposed', ?7)",
            rusqlite::params![id, t.board_id, t.id, t.title, why, REEVAL_SESSION, tx.now()],
        )?;
        Self::event(
            tx,
            &t.board_id,
            EventType::ProposalCreated,
            json!({
                "proposalId": id, "op": "update", "status": "proposed",
                "duplicateOf": null, "possibleDuplicateOf": null,
            }),
            Some(&t.id),
            Some(REEVAL_SESSION),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resplit(t: &str) -> Action {
        Action::Resplit {
            task: t.into(),
            reason: "r".into(),
        }
    }

    fn escalate(t: &str) -> Action {
        Action::Escalate {
            task: t.into(),
            reason: "r".into(),
        }
    }

    #[test]
    fn filtered_drops_repeats_and_escalates_without_room() {
        let red = Trigger::Red { task: "a".into() };
        let mut d = Done::default();
        d.expanded.insert("e".into());
        d.open_resplits.insert("a".into());
        d.escalated.insert(("x".into(), "red".into()));
        let policy = vec![
            resplit("a"),
            escalate("x"),
            escalate("y"),
            Action::Expand { task: "e".into() },
            Action::Expand { task: "f".into() },
        ];
        assert_eq!(
            filtered(policy, &d, Some(&red)),
            [escalate("y"), Action::Expand { task: "f".into() }]
        );
        // Another trigger kind is a new escalation.
        let stalled = Trigger::Stalled {
            task: "x".into(),
            minutes: 100,
        };
        assert_eq!(
            filtered(vec![escalate("x")], &d, Some(&stalled)),
            [escalate("x")]
        );
        // A full board escalates the resplit.
        d.open_proposals = MAX_OPEN_PER_BOARD;
        let out = filtered(vec![resplit("b")], &d, Some(&red));
        assert!(
            matches!(&out[..], [Action::Escalate { task, reason }]
                if task == "b" && reason.contains("open proposals")),
            "{out:?}"
        );
    }

    #[test]
    fn keep_tail_counts_utf16() {
        assert_eq!(keep_tail("abcdef", 3), "def");
        assert_eq!(keep_tail("ab", 3), "ab");
        assert_eq!(keep_tail("a😀", 2), "😀");
    }
}

//! What an unattended board does about waiting merges without asking a model: a merge whose steps
//! failed is tried again, one that waited for a red target goes on once the target moved, and a
//! red target gets a task that repairs it.

use serde_json::{Value, json};
use thrust_core::plan::{PlannedTask, parse_planned_task};
use thrust_core::state::TaskStatus;
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::load;
use super::stuck::unfinished;
use crate::service::merge::gate::tail_chars;
use crate::service::merge::holds::HoldKind;
use crate::service::merge::queue::{
    self, HOLD_BASE_RED, HOLD_FIX_LIMIT, HOLD_MECHANICAL, ItemState, MergeItem,
};
use crate::service::merge::runner::fixes::gateable;
use crate::service::merge::{paused_at, set_paused, target_still_at};
use crate::service::scaffold::root_key;
use crate::service::task::{NOTE_CAP, unique_key};
use crate::service::{
    Board, Result, Service, StatusOpts, Task, TaskPatch, list_tasks, must_board, must_task,
};

/// The key of the task that repairs a red target; later ones add `-2`, `-3`, ...
const REPAIR_KEY: &str = "repair-main";
/// How often a merge whose steps failed is tried again.
const RETRIES: i64 = 2;
/// The plan field that keeps the target tip a repair task was made for.
pub(super) const REPAIRS: &str = "repairs";
/// How many repairs one tip of the target gets before the planner has to find another way.
const MAX_REPAIRS: usize = 3;

/// What a held merge waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// A model reads the change.
    Review,
    /// Its steps are run again.
    Retry,
    /// The target to be repaired.
    Wait,
    /// Nothing automatic is left: the planner replaces or drops the work.
    Planner,
}

/// A task's plan as it was stored. [`REPAIRS`] is no plan field that anyone may write, so the
/// parser of plans refuses it.
pub(in crate::service) fn stored_plan(mut v: Value) -> Option<PlannedTask> {
    let tip = v.as_object_mut()?.remove(REPAIRS);
    let mut plan = parse_planned_task(&v).ok()?;
    plan.extra.extend(tip.map(|t| (REPAIRS.to_owned(), t)));
    Some(plan)
}

/// The target tip that `task` was made to repair, itself or as a fix of such a task.
pub(in crate::service) fn repairs(tasks: &[Task], task: &Task) -> Option<String> {
    let of = |t: &Task| {
        let at = t.plan.as_ref()?.extra.get(REPAIRS)?.as_str()?;
        Some(at.to_owned())
    };
    of(task).or_else(|| of(tasks.iter().find(|t| t.key == root_key(&task.key))?))
}

/// The plan of `task` as one that repairs the target at `tip`.
pub(super) fn as_repair(task: &Task, tip: &str) -> PlannedTask {
    let mut plan = task.plan_or_fallback();
    plan.extra.insert(REPAIRS.to_owned(), json!(tip));
    plan
}

/// Whether another repair of the target at `tip` may be made: none is under way, and fewer than
/// [`MAX_REPAIRS`] were made for this very tip.
fn may_repair(tasks: &[Task], tip: &str) -> bool {
    let over = |t: &Task| {
        matches!(
            t.status,
            TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
        )
    };
    let of = |t: &&Task| repairs(tasks, t).is_some();
    let tried = tasks
        .iter()
        .filter(|t| root_key(&t.key) == t.key && repairs(tasks, t).as_deref() == Some(tip));
    tasks.iter().filter(of).all(over) && tried.count() < MAX_REPAIRS
}

/// The red tip of the target that no repair could help, if merges of `board` wait for one.
pub(super) fn beyond_repair(c: &Conn, board: &str) -> Result<Option<String>> {
    let Some(tip) = paused_at(c, board)? else {
        return Ok(None);
    };
    let tasks = list_tasks(c, board)?;
    let live = |t: &Task| unfinished(t) && repairs(&tasks, t).is_some();
    let given_up = !may_repair(&tasks, &tip) && !tasks.iter().any(live);
    Ok(given_up.then_some(tip))
}

/// The board's merges that wait for something, oldest first, with what each needs.
pub fn needs(c: &Conn, board: &str) -> Result<Vec<(MergeItem, Need)>> {
    let mut out = Vec::new();
    for t in list_tasks(c, board)? {
        if t.status != TaskStatus::Review {
            continue;
        }
        let Some(it) = queue::latest_for_task(c, &t.id)? else {
            continue;
        };
        if matches!(it.state, ItemState::Held | ItemState::Stale) {
            let need = need_of(c, &it)?;
            out.push((it, need));
        }
    }
    out.sort_by(|a, b| a.0.updated_at.cmp(&b.0.updated_at));
    Ok(out)
}

fn need_of(c: &Conn, it: &MergeItem) -> Result<Need> {
    let kind = it.hold_kind.as_deref().unwrap_or(HOLD_MECHANICAL);
    Ok(match kind {
        HOLD_MECHANICAL => {
            let tried: i64 = c.query_row(
                "SELECT count(*) FROM hold_reviews WHERE task_id = ?1 AND kind = ?2 AND identity = ?3",
                rusqlite::params![it.task_id, HOLD_MECHANICAL, it.id],
                |r| r.get(0),
            )?;
            if tried < RETRIES {
                Need::Retry
            } else {
                Need::Planner
            }
        }
        HOLD_BASE_RED if beyond_repair(c, &it.board_id)?.is_some() => Need::Planner,
        HOLD_BASE_RED => Need::Wait,
        HOLD_FIX_LIMIT => Need::Planner,
        k if HoldKind::parse(k).is_none_or(|k| k == HoldKind::LoopPolicy) => Need::Planner,
        _ => {
            // The newest review of this hold gave up on it.
            let given_up: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM hold_reviews WHERE id =
                   (SELECT max(id) FROM hold_reviews WHERE task_id = ?1 AND kind = ?2)
                   AND verdict = 'planner' AND at >= ?3)",
                rusqlite::params![it.task_id, kind, it.updated_at],
                |r| r.get(0),
            )?;
            if given_up {
                Need::Planner
            } else {
                Need::Review
            }
        }
    })
}

impl Service<'_> {
    /// Records that `task` of an unattended board could not be started. The third time it is
    /// blocked, so the planner hears of it instead of the task waiting for the rest of the run.
    /// False on any other board, where the run leaves the task alone.
    pub fn start_failed(&self, task: &str, error: &str) -> Result<bool> {
        self.tx(|tx| {
            let t = must_task(tx, task)?;
            if load(tx, &t.board_id)?.is_none() {
                return Ok(false);
            }
            let data = json!({ "error": tail_chars(error, NOTE_CAP) });
            Self::event(
                tx,
                &t.board_id,
                EventType::TaskStartFailed,
                data,
                Some(&t.id),
                None,
            )?;
            // Counted since it was last blocked, so an answer gives it new tries.
            let failed: i64 = tx.query_row(
                "SELECT count(*) FROM events WHERE task_id = ?1 AND type = ?2 AND seq >
                   COALESCE((SELECT max(seq) FROM events WHERE task_id = ?1 AND type = ?3), 0)",
                rusqlite::params![
                    t.id,
                    EventType::TaskStartFailed.as_str(),
                    EventType::TaskUnblocked.as_str()
                ],
                |r| r.get(0),
            )?;
            if failed > RETRIES {
                self.block(&t.id, &format!("it could not be started: {error}"))?;
            }
            Ok(true)
        })
    }

    /// Whether `task` repairs the red target of an unattended board: its merge does not wait for
    /// the target to be repaired.
    pub(crate) fn repairs_target(&self, task: &Task) -> Result<bool> {
        self.read(|c| {
            Ok(load(c, &task.board_id)?.is_some()
                && repairs(&list_tasks(c, &task.board_id)?, task).is_some())
        })
    }

    /// The board's oldest queued merge of a task that repairs the target.
    pub(crate) fn queued_repair(&self, board: &str) -> Result<Option<MergeItem>> {
        self.read(|c| {
            if load(c, board)?.is_none() {
                return Ok(None);
            }
            let tasks = list_tasks(c, board)?;
            for it in gateable(c, Some(board))? {
                if repairs(&tasks, &must_task(c, &it.task_id)?).is_some() {
                    return Ok(Some(it));
                }
            }
            Ok(None)
        })
    }

    /// Adds a task that repairs the target, whose tip `t0` fails the verify with `tail`. An
    /// unattended board only, and only while [`may_repair`] says so.
    pub(crate) fn repair_target(
        &self,
        tx: &Tx,
        board: &Board,
        t0: &str,
        tail: &str,
    ) -> Result<Option<String>> {
        if load(tx, &board.id)?.is_none() {
            return Ok(None);
        }
        let tasks = list_tasks(tx, &board.id)?;
        if !may_repair(&tasks, t0) {
            return Ok(None);
        }
        let taken: Vec<String> = tasks.into_iter().map(|t| t.key).collect();
        let key = unique_key(REPAIR_KEY, &taken);
        let target = board.target_ref.as_deref().unwrap_or("the target");
        let target = target.strip_prefix("refs/heads/").unwrap_or(target);
        let id = crate::service::board::new_task_id();
        let planned = PlannedTask {
            key: key.clone(),
            title: format!("Repair {target}: its own check fails"),
            acceptance: format!(
                "WHEN the board's check runs on {target} with this change, it SHALL pass, with no \
                 test removed, ignored or weakened."
            ),
            // What broke the target can be anywhere.
            write_scope: vec!["**".into()],
            depends_on_keys: Vec::new(),
            workflow_id: "default".into(),
            criteria: None,
            extra: [(REPAIRS.to_owned(), json!(t0))].into_iter().collect(),
        };
        let ids = [(key.clone(), id.clone())].into_iter().collect();
        self.insert_planned(tx, &board.id, &planned, &ids, &tx.now())?;
        let head = format!(
            "The board's check fails on {target} itself at {}, so every other merge waits for this \
             repair. End of the failing output:\n",
            t0.get(..12).unwrap_or(t0)
        );
        let room = NOTE_CAP.saturating_sub(head.chars().count());
        let note = format!("{head}{}", tail_chars(tail, room));
        Service::set_status(
            tx,
            &must_task(tx, &id)?,
            TaskStatus::Ready,
            StatusOpts {
                patch: TaskPatch {
                    note: Some(Some(note)),
                    ..Default::default()
                },
                ..Default::default()
            },
        )?;
        Service::event(
            tx,
            &board.id,
            EventType::BoardEdited,
            json!({ "added": [key], "removed": [], "updated": [] }),
            None,
            Some(crate::service::merge::gate::RUNNER_SESSION),
        )?;
        Ok(Some(key))
    }

    /// Cancels the failed repairs that nothing waits for, since a new one takes their place: a
    /// failed task is otherwise shown to the planner, which must answer it.
    fn end_failed_repairs(&self, tx: &Tx, board: &str) -> Result<()> {
        let tasks = list_tasks(tx, board)?;
        let gone: Vec<Task> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Failed && repairs(&tasks, t).is_some())
            .cloned()
            .collect();
        let of_gone = |id: &String| gone.iter().any(|g| g.id == *id);
        let waited_for = tasks
            .iter()
            .any(|x| unfinished(x) && !of_gone(&x.id) && x.depends_on.iter().any(of_gone));
        if waited_for {
            return Ok(());
        }
        self.give_up(tx, &gone)
    }

    /// Puts the unattended board's merges that need no judgement back in the queue: those whose
    /// steps failed ([`RETRIES`] times each) and, once the target moved, those that waited for its
    /// repair. Then looks again at the findings that nobody has. Returns what it did, a line each.
    pub fn upkeep(&self, board: &str) -> Result<Vec<String>> {
        let (b, on, paused) = self.read(|c| {
            Ok((
                must_board(c, board)?,
                load(c, board)?.is_some(),
                paused_at(c, board)?,
            ))
        })?;
        if !on || !b.status.is_open() {
            return Ok(Vec::new());
        }
        let red = match &paused {
            Some(sha) => target_still_at(&b, sha)?,
            None => false,
        };
        let mut out = self.tx(|tx| {
            // A repair that ended without moving the target: the next gate makes another one.
            let retry = match &paused {
                Some(tip) if red => may_repair(&list_tasks(tx, board)?, tip),
                _ => false,
            };
            if retry {
                self.end_failed_repairs(tx, board)?;
            }
            let red = red && !retry;
            if paused.is_some() && !red && paused_at(tx, board)? == paused {
                set_paused(tx, board, None)?;
            }
            let mut out = Vec::new();
            for (it, need) in needs(tx, board)? {
                let why = it.reason.as_deref().unwrap_or("no reason was recorded");
                let key = must_task(tx, &it.task_id)?.key;
                match need {
                    Need::Retry => {
                        tx.execute(
                            "INSERT INTO hold_reviews
                               (board_id, task_id, kind, identity, verdict, reason, cost_usd, at)
                             VALUES (?1, ?2, ?3, ?4, 'merge', ?5, NULL, ?6)",
                            rusqlite::params![
                                board,
                                it.task_id,
                                HOLD_MECHANICAL,
                                it.id,
                                why,
                                tx.now()
                            ],
                        )?;
                        let again = format!("automatic retry after: {why}");
                        queue::requeue(tx, &it.id, Some(&again), true)?;
                        out.push(format!("the merge of {key} is tried again"));
                    }
                    Need::Wait if !red => {
                        queue::requeue(tx, &it.id, None, false)?;
                        out.push(format!("the merge of {key} goes on"));
                    }
                    Need::Wait | Need::Review | Need::Planner => {}
                }
            }
            Ok(out)
        })?;
        out.extend(self.findings_upkeep(&b)?);
        Ok(out)
    }
}

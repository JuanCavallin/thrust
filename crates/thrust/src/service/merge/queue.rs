//! The `merge_items` rows: enqueue (from `task done` on a worktree-mode board), FIFO order and
//! state changes. One item per review of a task; its claim token pins it to that review.

use rusqlite::OptionalExtension;
use serde::Serialize;
use thrust_core::state::TaskStatus;
use thrust_store::{Conn, Tx, rusqlite};

use crate::service::{BoardError, Code, Result, Service, Task, WorktreeInfo, err};

/// `merge_items.state` (spec §3 v4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Queued,
    Running,
    AwaitingApproval,
    Landed,
    Conflict,
    Red,
    Held,
    Stale,
}

impl ItemState {
    pub const ALL: [ItemState; 8] = [
        ItemState::Queued,
        ItemState::Running,
        ItemState::AwaitingApproval,
        ItemState::Landed,
        ItemState::Conflict,
        ItemState::Red,
        ItemState::Held,
        ItemState::Stale,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ItemState::Queued => "queued",
            ItemState::Running => "running",
            ItemState::AwaitingApproval => "awaiting_approval",
            ItemState::Landed => "landed",
            ItemState::Conflict => "conflict",
            ItemState::Red => "red",
            ItemState::Held => "held",
            ItemState::Stale => "stale",
        }
    }

    pub fn parse(s: &str) -> Option<ItemState> {
        ItemState::ALL.into_iter().find(|x| x.as_str() == s)
    }

    /// Nothing more happens to the item on its own.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            ItemState::Landed | ItemState::Conflict | ItemState::Red | ItemState::Stale
        )
    }
}

impl std::fmt::Display for ItemState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A `merge_items` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeItem {
    pub id: String,
    pub board_id: String,
    pub task_id: String,
    pub claim_token: i64,
    pub branch: String,
    pub head_sha: String,
    pub gate_sha: Option<String>,
    pub state: ItemState,
    pub attempt: i64,
    /// The first task of a fix chain (the task whose merge failed first), for a fix task's item.
    pub fix_of: Option<String>,
    pub reason: Option<String>,
    /// What a held item is held for: a [`super::holds::HoldKind`], or one of the `HOLD_*`
    /// constants here. `None` in every other state, and for items held before it was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_kind: Option<String>,
    pub runner_pid: Option<i64>,
    pub started_at: Option<String>,
    pub updated_at: String,
}

const COLS: &str = "id, board_id, task_id, claim_token, branch, head_sha, gate_sha, state, \
     attempt, fix_of, reason, runner_pid, started_at, updated_at, hold_kind";

/// Held because a step around the change failed, not for what the change contains.
pub(crate) const HOLD_MECHANICAL: &str = "mechanical";
/// Held because its fix chain is used up.
pub(crate) const HOLD_FIX_LIMIT: &str = "fix_limit";
/// Held because the target itself fails the verify.
pub(crate) const HOLD_BASE_RED: &str = "base_red";
/// Every reason a failed merge gets a fix task for.
pub(crate) const FIX_KINDS: [&str; 3] = ["merge_conflict", "gate_red", REVIEW_FIX];
/// The review of an unattended run's held change asked for more work.
pub(crate) const REVIEW_FIX: &str = "review_fix";

fn item_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<MergeItem> {
    let state: String = r.get(7)?;
    Ok(MergeItem {
        id: r.get(0)?,
        board_id: r.get(1)?,
        task_id: r.get(2)?,
        claim_token: r.get(3)?,
        branch: r.get(4)?,
        head_sha: r.get(5)?,
        gate_sha: r.get(6)?,
        state: ItemState::parse(&state).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                7,
                rusqlite::types::Type::Text,
                format!("bad merge item state: {state}").into(),
            )
        })?,
        attempt: r.get(8)?,
        fix_of: r.get(9)?,
        reason: r.get(10)?,
        runner_pid: r.get(11)?,
        started_at: r.get(12)?,
        updated_at: r.get(13)?,
        hold_kind: r.get(14)?,
    })
}

/// The reason a failed merge leaves on its item and task: `merge_conflict → <fix key>`.
pub(crate) fn fix_reason(kind: &str, fix_key: &str) -> String {
    format!("{kind} → {fix_key}")
}

/// The task of `tasks` that took over the failed merge of `t` ([`fix_reason`]).
pub(crate) fn fix_for<'t>(tasks: &'t [Task], t: &Task) -> Option<&'t Task> {
    if t.status != TaskStatus::Failed {
        return None;
    }
    let (kind, key) = t.reason.as_deref()?.split_once(" → ")?;
    let key = key.split_once(' ').map_or(key, |(k, _)| k);
    let found = FIX_KINDS
        .contains(&kind)
        .then(|| tasks.iter().find(|x| x.key == key));
    found.flatten()
}

/// The failed item a fix task stands in for: the newest `conflict` or `red` item whose reason
/// names the task's key. `None` for a task that is not a fix.
pub(crate) fn fix_parent(c: &Conn, t: &Task) -> Result<Option<MergeItem>> {
    let [conflict, red, review] = FIX_KINDS.map(|k| fix_reason(k, &t.key));
    Ok(c.query_row(
        &format!(
            "SELECT {COLS} FROM merge_items
             WHERE board_id = ?1 AND state IN ('conflict', 'red') AND reason IN (?2, ?3, ?4)
             ORDER BY rowid DESC LIMIT 1"
        ),
        rusqlite::params![t.board_id, conflict, red, review],
        item_from,
    )
    .optional()?)
}

/// Inserts the item for a task that just went to review on a worktree-mode board. Runs inside
/// `mark_review`'s transaction, so the review and its item exist together or not at all.
pub(crate) fn enqueue(
    tx: &Tx,
    t: &Task,
    wt: Option<&WorktreeInfo>,
    target: &str,
) -> Result<MergeItem> {
    let Some(wt) = wt else {
        return err(
            Code::Conflict,
            "a worktree-mode task is done inside its worktree (thrust task start prints it)",
        );
    };
    // The drain commits, rebases and resets the recorded worktree: never the person's own.
    if wt.main {
        return err(
            Code::Conflict,
            format!(
                "task done ran in the repository's main checkout (or git could not list the worktrees); run `thrust task start {}` and work in the printed worktree",
                t.id
            ),
        );
    }
    let (Some(branch), Some(head)) = (wt.branch.as_deref(), wt.head.as_deref()) else {
        return err(
            Code::Conflict,
            "task done needs a branch checked out in the worktree (HEAD is detached)",
        );
    };
    if branch == "HEAD" {
        return err(
            Code::Conflict,
            "task done needs a branch checked out in the worktree (HEAD is detached)",
        );
    }
    let short_target = target.strip_prefix("refs/heads/").unwrap_or(target);
    if branch == short_target {
        return err(
            Code::Conflict,
            format!(
                "task done ran on the target branch {short_target}; run it in the task's worktree"
            ),
        );
    }
    let token = t
        .claim_token
        .ok_or_else(|| BoardError::new(Code::Conflict, "task has no claim token"))?;
    // A fix task's item links to the start of its chain: the failed item whose reason names it.
    let fix_of = fix_parent(tx, t)?.map(|i| i.fix_of.unwrap_or(i.task_id));
    // A new review replaces whatever of this task still waits: only the newest work may land.
    tx.execute(
        "UPDATE merge_items SET state = 'stale', runner_pid = NULL, hold_kind = NULL, updated_at = ?2,
           reason = 'superseded by a newer review of the task'
         WHERE task_id = ?1 AND state IN ('queued', 'awaiting_approval', 'held')",
        rusqlite::params![t.id, tx.now()],
    )?;
    let id = format!("m_{}", uuid::Uuid::new_v4());
    tx.execute(
        "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch, head_sha, state,
           attempt, fix_of, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', 1, ?7, ?8)",
        rusqlite::params![id, t.board_id, t.id, token, branch, head, fix_of, tx.now()],
    )?;
    must(tx, &id)
}

pub(crate) fn get(c: &Conn, id: &str) -> Result<Option<MergeItem>> {
    Ok(c.query_row(
        &format!("SELECT {COLS} FROM merge_items WHERE id = ?1"),
        [id],
        item_from,
    )
    .optional()?)
}

pub(crate) fn must(c: &Conn, id: &str) -> Result<MergeItem> {
    get(c, id)?.ok_or_else(|| BoardError::new(Code::NotFound, format!("no merge item {id}")))
}

/// Items of one board (or all), in enqueue order.
pub(crate) fn list_in(
    c: &Conn,
    board: Option<&str>,
    state: Option<ItemState>,
) -> Result<Vec<MergeItem>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT {COLS} FROM merge_items WHERE (?1 IS NULL OR board_id = ?1)
           AND (?2 IS NULL OR state = ?2) ORDER BY rowid"
    ))?;
    let rows = st.query_map(
        rusqlite::params![board, state.map(ItemState::as_str)],
        item_from,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every item of one board (or all boards), oldest first.
pub fn list(svc: &Service<'_>, board: Option<&str>) -> Result<Vec<MergeItem>> {
    svc.read(|c| list_in(c, board, None))
}

/// The oldest queued item (of one board, when given) whose board is not in `skip`.
pub fn next(svc: &Service<'_>, board: Option<&str>) -> Result<Option<MergeItem>> {
    next_skipping(svc, board, &[])
}

pub(crate) fn next_skipping(
    svc: &Service<'_>,
    board: Option<&str>,
    skip: &[String],
) -> Result<Option<MergeItem>> {
    Ok(svc
        .read(|c| super::runner::fixes::gateable(c, board))?
        .into_iter()
        .find(|i| !skip.contains(&i.board_id)))
}

/// Sets an item's state and reason (`None` clears it). An item is held through [`hold_in`].
pub fn set_state(
    svc: &Service<'_>,
    id: &str,
    state: ItemState,
    reason: Option<&str>,
) -> Result<MergeItem> {
    svc.tx(|tx| set_state_in(tx, id, state, reason))
}

pub(crate) fn set_state_in(
    tx: &Tx,
    id: &str,
    state: ItemState,
    reason: Option<&str>,
) -> Result<MergeItem> {
    let n = tx.execute(
        "UPDATE merge_items SET state = ?1, reason = ?2, hold_kind = NULL, updated_at = ?3,
           runner_pid = CASE WHEN ?1 = 'running' THEN runner_pid END
         WHERE id = ?4",
        rusqlite::params![state.as_str(), reason, tx.now(), id],
    )?;
    if n == 0 {
        return err(Code::NotFound, format!("no merge item {id}"));
    }
    must(tx, id)
}

/// Holds an item for `why`; `kind` is what it is held for ([`MergeItem::hold_kind`]).
pub(crate) fn hold_in(tx: &Tx, id: &str, kind: &str, why: &str) -> Result<MergeItem> {
    set_state_in(tx, id, ItemState::Held, Some(why))?;
    tx.execute(
        "UPDATE merge_items SET hold_kind = ?1 WHERE id = ?2",
        rusqlite::params![kind, id],
    )?;
    must(tx, id)
}

/// The newest item of a task.
pub(crate) fn latest_for_task(c: &Conn, task_id: &str) -> Result<Option<MergeItem>> {
    Ok(c.query_row(
        &format!("SELECT {COLS} FROM merge_items WHERE task_id = ?1 ORDER BY rowid DESC LIMIT 1"),
        [task_id],
        item_from,
    )
    .optional()?)
}

/// Writes one column of an item (`head_sha`, `gate_sha` or `base_sha`).
pub(crate) fn set_sha(tx: &Tx, id: &str, col: &str, sha: &str) -> Result<()> {
    debug_assert!(matches!(col, "head_sha" | "gate_sha" | "base_sha"));
    tx.execute(
        &format!("UPDATE merge_items SET {col} = ?1, updated_at = ?2 WHERE id = ?3"),
        rusqlite::params![sha, tx.now(), id],
    )?;
    Ok(())
}

/// queued -> running for this runner; false when the item is no longer queued.
pub(crate) fn mark_running(tx: &Tx, id: &str, pid: u32) -> Result<bool> {
    let now = tx.now();
    let n = tx.execute(
        "UPDATE merge_items SET state = 'running', runner_pid = ?1, started_at = ?2,
           updated_at = ?2 WHERE id = ?3 AND state = 'queued'",
        rusqlite::params![pid as i64, now, id],
    )?;
    Ok(n == 1)
}

/// Back to queued (no runner), with `reason`; `bump` counts another attempt.
pub(crate) fn requeue(tx: &Tx, id: &str, reason: Option<&str>, bump: bool) -> Result<MergeItem> {
    tx.execute(
        "UPDATE merge_items SET state = 'queued', runner_pid = NULL, hold_kind = NULL, reason = ?1,
           attempt = attempt + ?2, updated_at = ?3 WHERE id = ?4",
        rusqlite::params![reason, bump as i64, tx.now(), id],
    )?;
    must(tx, id)
}

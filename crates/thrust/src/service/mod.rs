//! The board service: every board, task and message rule of the lite board, ported from
//! board-lite's `service.ts`, `roles.ts` and the store's row access. Each mutation is one
//! `Store::write` that writes the state rows and their events together; nested calls join it.
//!
//! Time comes from the store's clock (`Tx::now`), so leases and event stamps agree; see
//! [`crate::clock`].

pub mod activity;
pub mod archmap;
pub mod backtest;
mod board;
pub mod calibrate;
pub mod causes;
pub mod check;
pub mod decision;
pub mod explore;
pub mod failures;
pub mod fold;
pub mod goalwatch;
pub mod grant;
pub mod integration;
pub mod judge;
pub mod landings;
pub mod learned;
pub mod log;
pub mod loopbuild;
pub mod looprun;
pub mod loopwork;
pub(crate) mod memory;
pub mod merge;
mod messages;
pub mod nest;
pub mod observations;
pub mod outcome;
pub mod preflight;
mod proposals;
pub mod publish;
pub mod recall;
pub mod reeval;
pub mod replay;
pub mod report;
mod roles;
pub mod scaffold;
pub mod scope;
pub mod sessionlog;
pub mod settings;
pub mod setup;
pub mod stats;
pub mod structure;
pub mod studies;
mod task;
pub mod timings;
pub mod tune;
pub(crate) mod unblock;
pub mod verifier;
mod verify;
pub mod wait;

use std::fmt;

use jiff::{SignedDuration, Timestamp};
use rusqlite::OptionalExtension;
use rusqlite::types::Value as SqlValue;
use serde::Serialize;
use serde_json::Value;
use thrust_core::edit::{EditError, TaskView};
use thrust_core::plan::{EXTRA_FIELDS, PlannedTask, Problem, parse_planned_task};
use thrust_core::scope::{Scope, overlaps};
use thrust_core::state::{BoardStatus, TaskStatus, can_transition, needs_reason};
use thrust_store::{Conn, EventType, Store, StoreError, Tx, rusqlite};

use crate::clock;

pub use activity::{Activity, Delta, record_activity};
pub use board::{BoardMode, BoardView, Counts, Replan};
pub use memory::{
    MAX_BODY_BYTES, MAX_INJECT, MAX_INJECT_CHARS, MAX_PER_BOARD, MAX_PER_SESSION, MAX_PER_TASK,
    MAX_TITLE_CHARS, MemoryItem, MemoryKind, MemoryStatus, NewMemory, PromoteReport,
    ProposeOutcome, approve_at_head, for_task as memory_for_task, memory_block, promote_at,
    restore_at_head,
};
pub use merge::{ItemState, MergeItem, StartedWorktree};
pub use messages::{Message, Session};
pub use proposals::{
    MAX_OPEN_PER_BOARD, MAX_OPEN_PER_SESSION, NewProposal, Proposal, ProposalOp, ProposalStatus,
};
pub use report::BoardReport;
pub use roles::{
    BoardAction, ModeBoard, ModeState, Role, RouteMode, SessionRole, WorkerAccess, allowed_modes,
    authorize, mode_state,
};
pub use task::{Evidence, NOTE_CAP, NewTask, WorktreeInfo, guard_message, unique_key};
pub use unblock::SystemProbe;
pub use verify::{DEFAULT_VERIFY_TIMEOUT, VERIFY_OUTPUT_CAP, VERIFY_OUTPUT_TAIL, VerifyOutcome};
pub use wait::WaitState;

/// The default claim lease.
pub const DEFAULT_LEASE: SignedDuration = SignedDuration::from_mins(30);

// ---- errors -----------------------------------------------------------------------------------

/// The TS `BoardError` codes, plus the state machine's own error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    NotFound,
    Conflict,
    Invalid,
    Unavailable,
    Forbidden,
    /// TS `IllegalTransitionError`: not a `BoardError`, so the CLI prints its message bare.
    IllegalTransition,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::NotFound => "NOT_FOUND",
            Code::Conflict => "CONFLICT",
            Code::Invalid => "INVALID",
            Code::Unavailable => "UNAVAILABLE",
            Code::Forbidden => "FORBIDDEN",
            Code::IllegalTransition => "ILLEGAL_TRANSITION",
        }
    }
}

/// Displays as `CODE: message` (the CLI's stderr line), except an illegal transition, which TS
/// prints as its bare message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardError {
    pub code: Code,
    pub message: String,
    /// Every plan-check problem when an invalid plan was refused (TS `PlanInvalidError`).
    pub problems: Vec<Problem>,
}

impl BoardError {
    pub fn new(code: Code, message: impl Into<String>) -> BoardError {
        BoardError {
            code,
            message: message.into(),
            problems: Vec::new(),
        }
    }
}

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Code::IllegalTransition => f.write_str(&self.message),
            c => write!(f, "{}: {}", c.as_str(), self.message),
        }
    }
}

impl std::error::Error for BoardError {}

impl From<StoreError> for BoardError {
    fn from(e: StoreError) -> Self {
        BoardError::new(Code::Unavailable, e.to_string())
    }
}

impl From<rusqlite::Error> for BoardError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::from(e).into()
    }
}

impl From<EditError> for BoardError {
    fn from(e: EditError) -> Self {
        let code = match e.code() {
            "CONFLICT" => Code::Conflict,
            "NOT_FOUND" => Code::NotFound,
            _ => Code::Invalid,
        };
        let message = e.to_string();
        let problems = match e {
            EditError::PlanInvalid { problems, .. } => problems,
            _ => Vec::new(),
        };
        BoardError {
            code,
            message,
            problems,
        }
    }
}

pub type Result<T, E = BoardError> = std::result::Result<T, E>;

pub(crate) fn err<T>(code: Code, message: impl Into<String>) -> Result<T> {
    Err(BoardError::new(code, message))
}

// ---- rows -------------------------------------------------------------------------------------

/// A `boards` row. JSON field order and names follow the Node `BoardRow`; the v4 columns are
/// left out of the JSON while they hold their defaults, so a shared board prints as Node's does.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    pub id: String,
    pub repo_root: String,
    pub title: String,
    pub status: BoardStatus,
    pub verify: Option<Value>,
    pub remote: Option<Value>,
    pub created_by_session: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "BoardMode::is_shared")]
    pub mode: BoardMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    #[serde(skip_serializing_if = "is_auto")]
    pub merge_approval: String,
}

fn is_auto(s: &str) -> bool {
    s == "auto"
}

impl Board {
    /// The verify argv, when the board has a non-empty one of strings.
    pub fn verify_argv(&self) -> Option<Vec<String>> {
        let argv: Vec<String> = self
            .verify
            .as_ref()?
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<_>>()?;
        (!argv.is_empty()).then_some(argv)
    }

    /// The verify argv as thrust runs it: [`Board::verify_argv`] with `--no-fail-fast` added to a
    /// `cargo test`, so one red test binary does not hide the ones after it.
    pub fn verify_run_argv(&self) -> Option<Vec<String>> {
        self.verify_argv().map(verify::with_no_fail_fast)
    }

    /// The server URL of a pushed and started board (TS `remoteOf(..)?.started`).
    pub fn managed_on(&self) -> Option<&str> {
        let r = self.remote.as_ref()?;
        let url = r.get("url")?.as_str()?;
        r.get("boardId")?.as_str()?;
        (r.get("started") == Some(&Value::Bool(true))).then_some(url)
    }
}

/// A `tasks` row, in the Node `TaskRow` field order. `claim_token` is Rust-only and never
/// printed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    #[serde(skip_serializing_if = "is_claude")]
    pub created_by: Executor,
    #[serde(skip_serializing_if = "is_claude")]
    pub executor: Executor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_with: Option<Executor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_status: Option<&'static str>,
    pub id: String,
    pub board_id: String,
    pub key: String,
    pub title: String,
    pub acceptance: String,
    pub write_scope: Vec<String>,
    /// Task ids (not keys).
    pub depends_on: Vec<String>,
    pub status: TaskStatus,
    pub reason: Option<String>,
    pub claimed_by: Option<String>,
    pub agent_label: Option<String>,
    pub lease_expires_at: Option<String>,
    pub note: Option<String>,
    /// The planned input, kept so a board can be re-planned or pushed faithfully.
    pub plan: Option<PlannedTask>,
    pub review_worktree: Option<String>,
    pub review_branch: Option<String>,
    pub review_head: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip)]
    pub claim_token: Option<i64>,
}

impl Task {
    /// The stored plan, or one rebuilt from the row (rows written elsewhere may lack it).
    pub fn plan_or_fallback(&self) -> PlannedTask {
        self.plan.clone().unwrap_or_else(|| PlannedTask {
            key: self.key.clone(),
            title: self.title.clone(),
            acceptance: self.acceptance.clone(),
            write_scope: self.write_scope.clone(),
            depends_on_keys: Vec::new(),
            workflow_id: "default".into(),
            criteria: None,
            extra: Default::default(),
        })
    }

    /// The task as the edit logic sees it. `extra` carries only the plan's extra fields, never
    /// a key that shadows a real one.
    pub fn view(&self) -> TaskView {
        let plan = self.plan_or_fallback();
        TaskView {
            id: self.id.clone(),
            key: Some(self.key.clone()),
            status: self.status,
            title: self.title.clone(),
            acceptance: self.acceptance.clone(),
            write_scope: self.write_scope.clone(),
            depends_on: self.depends_on.clone(),
            criteria: plan.criteria,
            workflow_id: plan.workflow_id,
            extra: plan
                .extra
                .into_iter()
                .filter(|(k, _)| EXTRA_FIELDS.contains(&k.as_str()))
                .collect(),
        }
    }
}

const BOARD_COLS: &str = "id, repo_root, title, status, verify_json, remote_json, \
     created_by_session, created_at, updated_at, mode, target_ref, merge_approval";
const TASK_COLS: &str = "id, board_id, key, title, acceptance, write_scope_json, depends_on_json, \
     status, reason, claimed_by, agent_label, lease_expires_at, note, plan_json, review_worktree, \
     review_branch, review_head, created_at, updated_at, claim_token, created_by, executor";

fn bad_row(what: &str, v: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("bad {what}: {v}").into(),
    )
}

fn json_col(v: Option<String>) -> Option<Value> {
    v.and_then(|s| serde_json::from_str(&s).ok())
}

fn strings_col(v: Option<String>) -> Vec<String> {
    v.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn board_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Board> {
    let status: String = r.get(3)?;
    let mode: String = r.get(9)?;
    Ok(Board {
        id: r.get(0)?,
        repo_root: r.get(1)?,
        title: r.get(2)?,
        status: BoardStatus::parse(&status).ok_or_else(|| bad_row("board status", &status))?,
        verify: json_col(r.get(4)?),
        remote: json_col(r.get(5)?),
        created_by_session: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        mode: BoardMode::parse(&mode).ok_or_else(|| bad_row("board mode", &mode))?,
        target_ref: r.get(10)?,
        merge_approval: r.get(11)?,
    })
}

use thrust_core::executor::Executor;
pub mod routing;
fn is_claude(p: &Executor) -> bool {
    *p == Executor::Claude
}
fn executor_col(r: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Executor> {
    let name: String = r.get(index)?;
    Executor::parse(&name).ok_or_else(|| bad_row("executor", &name))
}

fn task_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    let status: String = r.get(7)?;
    let plan: Option<String> = r.get(13)?;
    Ok(Task {
        id: r.get(0)?,
        board_id: r.get(1)?,
        key: r.get(2)?,
        title: r.get(3)?,
        acceptance: r.get(4)?,
        write_scope: strings_col(r.get(5)?),
        depends_on: strings_col(r.get(6)?),
        status: TaskStatus::parse(&status).ok_or_else(|| bad_row("task status", &status))?,
        reason: r.get(8)?,
        claimed_by: r.get(9)?,
        agent_label: r.get(10)?,
        lease_expires_at: r.get(11)?,
        note: r.get(12)?,
        plan: plan
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| parse_planned_task(&v).ok()),
        review_worktree: r.get(14)?,
        review_branch: r.get(15)?,
        review_head: r.get(16)?,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
        claim_token: r.get(19)?,
        running_with: None,
        display_status: None,
        created_by: executor_col(r, 20)?,
        executor: executor_col(r, 21)?,
    })
}

pub(crate) fn get_board(c: &Conn, id: &str) -> Result<Option<Board>> {
    Ok(c.query_row(
        &format!("SELECT {BOARD_COLS} FROM boards WHERE id = ?1"),
        [id],
        board_from,
    )
    .optional()?)
}

pub(crate) fn must_board(c: &Conn, id: &str) -> Result<Board> {
    get_board(c, id)?.ok_or_else(|| BoardError::new(Code::NotFound, format!("no board {id}")))
}

pub(crate) fn get_task(c: &Conn, id: &str) -> Result<Option<Task>> {
    Ok(c.query_row(
        &format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1"),
        [id],
        task_from,
    )
    .optional()?)
}

pub(crate) fn must_task(c: &Conn, id: &str) -> Result<Task> {
    get_task(c, id)?.ok_or_else(|| BoardError::new(Code::NotFound, format!("no task {id}")))
}

/// A board's tasks in `created_at, rowid` order (the claim order).
pub(crate) fn list_tasks(c: &Conn, board_id: &str) -> Result<Vec<Task>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT {TASK_COLS} FROM tasks WHERE board_id = ?1 ORDER BY created_at, rowid"
    ))?;
    let rows = st.query_map([board_id], task_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Boards, oldest first; of one repo when `repo` is given; only open ones when `open_only`.
pub(crate) fn list_boards(c: &Conn, repo: Option<&str>, open_only: bool) -> Result<Vec<Board>> {
    let open = if open_only {
        " AND status IN ('draft','running','paused')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT {BOARD_COLS} FROM boards WHERE (?1 IS NULL OR repo_root = ?1){open} \
         ORDER BY created_at, id"
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map([repo], board_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Running tasks `session` holds on open boards (of `repo`, when given).
pub(crate) fn held_by(c: &Conn, session: &str, repo: Option<&str>) -> Result<Vec<Task>> {
    let cols: Vec<String> = TASK_COLS.split(", ").map(|c| format!("t.{c}")).collect();
    let sql = format!(
        "SELECT {} FROM tasks t JOIN boards b ON b.id = t.board_id \
         WHERE t.status = 'running' AND t.claimed_by = ?1 \
           AND b.status IN ('draft','running','paused') AND (?2 IS NULL OR b.repo_root = ?2) \
         ORDER BY b.created_at, b.id, t.created_at, t.rowid",
        cols.join(", ")
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(rusqlite::params![session, repo], task_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn to_json(v: &impl Serialize) -> String {
    serde_json::to_string(v).expect("board rows serialize")
}

/// Only these columns may be patched; `None` leaves a column alone, `Some(None)` sets NULL.
#[derive(Debug, Default, Clone)]
pub(crate) struct TaskPatch {
    pub title: Option<String>,
    pub acceptance: Option<String>,
    pub write_scope: Option<Vec<String>>,
    pub depends_on: Option<Vec<String>>,
    pub status: Option<TaskStatus>,
    pub reason: Option<Option<String>>,
    pub claimed_by: Option<Option<String>>,
    pub agent_label: Option<Option<String>>,
    pub lease_expires_at: Option<Option<String>>,
    pub note: Option<Option<String>>,
    pub plan: Option<PlannedTask>,
    pub executor: Option<Executor>,
    pub review_worktree: Option<Option<String>>,
    pub review_branch: Option<Option<String>>,
    pub review_head: Option<Option<String>>,
    pub claim_token: Option<Option<i64>>,
    /// The `--until` condition; [`Service::set_status`] clears it unless the patch sets it.
    pub unblock_when: Option<Option<String>>,
}

impl TaskPatch {
    /// `other`'s set fields win.
    fn merged(mut self, other: TaskPatch) -> TaskPatch {
        macro_rules! take {
            ($($f:ident),*) => { $( if other.$f.is_some() { self.$f = other.$f; } )* };
        }
        take!(
            title,
            acceptance,
            write_scope,
            depends_on,
            status,
            reason,
            claimed_by,
            agent_label,
            lease_expires_at,
            note,
            plan,
            review_worktree,
            review_branch,
            review_head,
            claim_token,
            unblock_when
        );
        self
    }

    fn clear_claim() -> TaskPatch {
        TaskPatch {
            claimed_by: Some(None),
            agent_label: Some(None),
            lease_expires_at: Some(None),
            claim_token: Some(None),
            ..Default::default()
        }
    }
}

fn text(v: Option<String>) -> SqlValue {
    v.map_or(SqlValue::Null, SqlValue::Text)
}

/// Options for [`Service::set_status`].
#[derive(Debug, Default)]
pub(crate) struct StatusOpts<'a> {
    pub reason: Option<&'a str>,
    pub session: Option<&'a str>,
    pub clear_claim: bool,
    pub patch: TaskPatch,
}

// ---- the service ------------------------------------------------------------------------------

/// The board service over one store. `fold_case` is the repo's `core.ignorecase`: scopes are
/// compared casefolded on a case-insensitive filesystem (spec §9.1).
pub struct Service<'s> {
    provider: Executor,
    executor: Option<Executor>,
    store: &'s Store,
    fold_case: bool,
    lease: SignedDuration,
}

impl<'s> Service<'s> {
    pub fn new(store: &'s Store, fold_case: bool) -> Service<'s> {
        Service {
            store,
            fold_case,
            lease: DEFAULT_LEASE,
            provider: std::env::var("THRUST_PROVIDER")
                .ok()
                .and_then(|v| Executor::parse(&v))
                .unwrap_or_default(),
            executor: None,
        }
    }

    /// Overrides the 30 min lease (tests).
    pub fn with_lease(mut self, lease: SignedDuration) -> Service<'s> {
        self.lease = lease;
        self
    }

    pub fn store(&self) -> &'s Store {
        self.store
    }

    pub fn get_task(&self, id: &str) -> Result<Option<Task>> {
        self.read(|c| get_task(c, id))
    }

    pub fn get_board(&self, id: &str) -> Result<Option<Board>> {
        self.read(|c| get_board(c, id))
    }

    /// One `BEGIN IMMEDIATE` transaction (or the open one). A `BoardError` rolls it back and
    /// comes out unchanged.
    pub(crate) fn tx<T>(&self, f: impl FnOnce(&Tx) -> Result<T>) -> Result<T> {
        let mut failed: Option<BoardError> = None;
        let out = self.store.write(|tx| match f(tx) {
            Ok(v) => Ok(v),
            Err(e) => {
                failed = Some(e);
                Err(StoreError::Invalid("rolled back".into()))
            }
        });
        out.map_err(|e| failed.take().unwrap_or_else(|| e.into()))
    }

    /// One read snapshot (or the open transaction).
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Conn) -> Result<T>) -> Result<T> {
        let mut failed: Option<BoardError> = None;
        let out = self.store.read(|c| match f(c) {
            Ok(v) => Ok(v),
            Err(e) => {
                failed = Some(e);
                Err(StoreError::Invalid("read failed".into()))
            }
        });
        out.map_err(|e| failed.take().unwrap_or_else(|| e.into()))
    }

    pub(crate) fn now(tx: &Tx) -> Result<Timestamp> {
        let s = tx.now();
        clock::parse_iso(&s)
            .ok_or_else(|| BoardError::new(Code::Unavailable, format!("bad clock value: {s}")))
    }

    /// The lease end for a claim or renewal made now.
    pub(crate) fn lease_from(&self, now: Timestamp) -> Result<String> {
        now.checked_add(self.lease)
            .map(clock::iso)
            .map_err(|e| BoardError::new(Code::Invalid, format!("lease out of range: {e}")))
    }

    pub(crate) fn event(
        tx: &Tx,
        board_id: &str,
        ev: EventType,
        data: Value,
        task_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<i64> {
        // TS drops a falsy session or task id from the event.
        let task_id = task_id.filter(|s| !s.is_empty());
        let session_id = session_id.filter(|s| !s.is_empty());
        Ok(tx.append_event(board_id, ev, task_id, session_id, data)?)
    }

    /// Writes `patch` plus `updated_at` and returns the row as stored.
    pub(crate) fn patch(tx: &Tx, id: &str, patch: TaskPatch) -> Result<Task> {
        let mut sets: Vec<(&str, SqlValue)> = Vec::new();
        let p = patch;
        if let Some(v) = p.title {
            sets.push(("title", SqlValue::Text(v)));
        }
        if let Some(v) = p.acceptance {
            sets.push(("acceptance", SqlValue::Text(v)));
        }
        if let Some(v) = p.write_scope {
            sets.push(("write_scope_json", SqlValue::Text(to_json(&v))));
        }
        if let Some(v) = p.depends_on {
            sets.push(("depends_on_json", SqlValue::Text(to_json(&v))));
        }
        if let Some(v) = p.status {
            sets.push(("status", SqlValue::Text(v.as_str().into())));
        }
        for (col, v) in [
            ("reason", p.reason),
            ("claimed_by", p.claimed_by),
            ("agent_label", p.agent_label),
            ("lease_expires_at", p.lease_expires_at),
            ("note", p.note),
            ("review_worktree", p.review_worktree),
            ("review_branch", p.review_branch),
            ("review_head", p.review_head),
            ("unblock_when", p.unblock_when),
        ] {
            if let Some(v) = v {
                sets.push((col, text(v)));
            }
        }
        if let Some(v) = p.plan {
            sets.push(("plan_json", SqlValue::Text(to_json(&v))));
        }
        if let Some(v) = p.executor {
            sets.push(("executor", SqlValue::Text(v.name().into())));
        }
        if let Some(v) = p.claim_token {
            sets.push(("claim_token", v.map_or(SqlValue::Null, SqlValue::Integer)));
        }
        sets.push(("updated_at", SqlValue::Text(tx.now())));
        let sql = format!(
            "UPDATE tasks SET {} WHERE id = ?",
            sets.iter()
                .map(|(c, _)| format!("{c} = ?"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut args: Vec<SqlValue> = sets.into_iter().map(|(_, v)| v).collect();
        args.push(SqlValue::Text(id.to_owned()));
        tx.execute(&sql, rusqlite::params_from_iter(args))?;
        must_task(tx, id)
    }

    /// Every task status change goes through here so the transition table is enforced.
    pub(crate) fn set_status(tx: &Tx, t: &Task, to: TaskStatus, o: StatusOpts<'_>) -> Result<Task> {
        if !can_transition(t.status, to) {
            return err(
                Code::IllegalTransition,
                format!("Task {} cannot go from {} to {to}", t.id, t.status),
            );
        }
        let reason = o.reason.filter(|r| !r.is_empty());
        if needs_reason(to) && reason.is_none() {
            return err(Code::Invalid, format!("{to} needs a reason"));
        }
        // Any status change ends a `--until` block; only `block_until` sets one (in `o.patch`).
        let mut patch = TaskPatch {
            status: Some(to),
            reason: Some(reason.map(str::to_owned)),
            unblock_when: Some(None),
            ..Default::default()
        };
        if o.clear_claim {
            patch = patch.merged(TaskPatch::clear_claim());
        }
        let next = Self::patch(tx, &t.id, patch.merged(o.patch))?;
        let mut data = serde_json::json!({ "from": t.status, "to": to });
        if let Some(r) = reason {
            data["reason"] = Value::String(r.to_owned());
        }
        Self::event(
            tx,
            &t.board_id,
            EventType::TaskStatus,
            data,
            Some(&t.id),
            o.session,
        )?;
        Ok(next)
    }

    /// Whether two stored scopes overlap. A scope that does not parse counts as overlapping:
    /// overlap checks may give false positives, never false negatives (spec §10.7).
    pub(crate) fn scopes_overlap(&self, a: &[String], b: &[String]) -> bool {
        match (
            Scope::parse(a, self.fold_case),
            Scope::parse(b, self.fold_case),
        ) {
            (Ok(a), Ok(b)) => overlaps(&a, &b),
            _ => true,
        }
    }
}

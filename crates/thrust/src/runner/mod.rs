//! The headless runner, `thrust run` (spec §10.4).
//!
//! `thrust run --board <id> [--workers N|auto|auto:N|unlimited] [--reserve 2G] [--turn-cap N]
//! [--timeout 30m] [--mode default|overnight|thrifty|turbo]` holds `runner-<boardId>.lock` next to the DB,
//! recovers the sessions an earlier runner left open, then loops: reap finished sessions,
//! claim the ready tasks [`admit::decide`] allows (`task start` semantics: a worktree per
//! task), spawn one `claude` session each, and drain the board's merge queue. It ends when
//! nothing is running, nothing is claimable and no merge is in flight.
//!
//! Admission (runner resilience spec §3): each tick decides from live free memory (sampled at
//! most once a second), the CPUs, the ready tasks and the sessions running. It is machine-wide:
//! every runner shares one DB, so a tick also counts the open sessions of the other live runs
//! (any board; a run whose pid is dead counts for nothing) and charges memory for sessions
//! younger than [`admit::WARMUP`]. Ticks are serialized by [`AdmitLock`] (`admit.lock` next to
//! the DB): a runner that finds it taken skips its tick. A `Wait` reason is logged once per
//! change. A `StepDown` (memory critically low) stops this run's newest session like a
//! signalled stop of that one session: kill, checkpoint-reset, task back to ready without counting
//! an attempt; claiming then waits [`STEP_DOWN_WAIT`], longer after each repeat ([`admit::StepDownWait`]). Each ended session's tree memory feeds
//! the [`SessionMem`] estimate kept in `meta`. Blocked tasks whose `--until` condition holds are
//! released at start and every [`UNBLOCK_EVERY`].
//!
//! The board must be in worktree mode: a session's work reaches the target only through the
//! merge queue, which the worker's own `task done` (review) enqueues. A session that fails is
//! blocked with its code; a plan limit checkpoint-resets the worktree, requeues the task without
//! counting an attempt and pauses that provider until reset (at most 8 days).
//!
//! A board a person pauses (`board pause`): the sessions running finish, but no new session and no
//! merge gate starts ([`crate::service::merge::held_by_pause`]), and the run ends once idle. The
//! runner's own plan-limit pause (above) only waits for the reset and still merges. A run also
//! ends once idle when a red base holds its queued merges and the target has not moved.
//!
//! Checkpoints ([`recover::checkpoint`]): whenever the runner ends a session itself (kill, plan
//! limit, interruption, startup recovery) the worktree's leftovers become a WIP commit on
//! `refs/thrust/checkpoints/<key>/<attempt>` and the worktree is reset to its parent. A session
//! that ends without landing its task (a block, a continuation) is checkpointed too, without a
//! reset. The next session starts from the latest checkpoint ([`recover::resume`] puts its work back
//! in the clean worktree) and its prompt carries it as `## Previous attempt`.
//!
//! A session that ends well while its task is still its own (held, or released by its own
//! `SessionEnd` hook) never ran `task done`. When neither HEAD nor the worktree status changed
//! since it started, the task is blocked as [`NO_PROGRESS`] (the reason quotes the session's
//! last text, untrusted-wrapped) and the planner is messaged, rather than starting another
//! session that would do the same. A session that made progress gets
//! [`MAX_NOT_DONE_RESPAWNS`] more session before the same block ([`NOT_DONE`]).
//!
//! Limits ([`limits`]): a session's `--max-turns` comes from its task's estimate (D8) with one
//! spare turn per Stop block the stop check may make. A session that runs out of turns while
//! making progress (new commits, a better test tally) gets one more session ([`TURNS_EXTENDED`]);
//! the next one blocks the task as `MAX_TURNS`. A session that times out while making progress
//! gets the same one continuation ([`CONTINUED`]), shared with the turn extension. Each tick checks every live session: over
//! [`limits::MAX_SESSION_TOKENS`] cost-weighted tokens or [`limits::MAX_SESSION_TOOL_CALLS`]
//! tool calls ends it (`TOKEN_CAP`, `TOOL_CAP`); at 85% of its time, turns or tokens, or 95% of
//! the plan window (read from every `rate_limit_event`), its worker gets one inbox message to
//! stop starting work and write a handoff. At 95% of the plan window no new work for that provider is
//! admitted until the window resets. A session that died before the model said anything is
//! relaunched up to [`MAX_LAUNCH_RELAUNCHES`] times without counting an attempt
//! ([`LAUNCH_FAILED`]).
//!
//! Ready tasks start setup first, then by longest remaining chain ([`admit::order_ready`]).
//! While sessions are live the run keeps an idle machine awake (`KeepAwake`).
//!
//! An execution mode ([`mode`], docs/operations.md), from `--mode` or `run.mode` in
//! `.thrust/settings.json`, is a preset over the worker count and the continuation decisions
//! that fills only what the person did not set. Without one the run is unchanged.
//!
//! SIGINT, SIGTERM and SIGHUP (Ctrl-C, Ctrl-Break and console close on Windows) stop the run:
//! every session's tree is killed, its worktree checkpoint-reset, its task released without counting
//! anything, and the run closed. Sessions never outlive the runner unsupervised.

pub mod adaptive;
pub mod admit;
pub mod cap;
pub mod cargo_env;
pub mod claude;
pub mod codex;
pub mod events;
pub mod providers;
use thrust_core::executor::{Executor, OnLimit, route};
pub mod limits;
pub mod mode;
mod pattern;
pub mod recover;
pub mod spawn;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fs4::fs_std::FileExt;
use jiff::{SignedDuration, Timestamp};
use thrust_core::execmode::ExecMode;
use thrust_core::sim::estimate::{self, Priors};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{EventType, OpenMode, Store};

use crate::clock::{self, Clock, iso};
use crate::proc::{DiskGuard, MemInfo, build_volume};
use crate::service::merge::checkup;
use crate::service::{BoardMode, Service, Task};
use admit::{Decision, Inputs, SessionMem, Workers, human_size};
use limits::{GENERIC_RATE_LIMIT_BACKOFF, PlanLimit, PlanWindow, SessionCaps};
use spawn::{End, Session, SessionConfig};

/// Plan-limit requeues a task may have; the next one blocks it as `plan_limit_misread`.
pub const MAX_PLAN_LIMIT_REQUEUES: i64 = 5;
/// Relaunches a task gets for sessions that died before any model output; the next such death
/// blocks it.
pub const MAX_LAUNCH_RELAUNCHES: i64 = 2;
/// Outcome of a session that died before any model output and was relaunched.
pub const LAUNCH_FAILED: &str = "LAUNCH_FAILED";
/// Outcome of a session that ran out of turns while making progress: its task gets one more.
pub const TURNS_EXTENDED: &str = "TURNS_EXTENDED";
/// Outcome of a session that timed out while making progress: its task gets one more session
/// (one continuation in all, shared with [`TURNS_EXTENDED`]).
pub const CONTINUED: &str = "CONTINUED";
/// Characters of the previous attempt's handoff a session prompt carries: room for the
/// handoff's 8k characters of hunks and the sections around them.
const HANDOFF_CHARS: usize = 12_000;
/// The sender of the runner's own inbox messages (wind-down).
pub const RUN_SENDER: &str = "thrust-run";
/// Sessions a task gets after one that made progress but never ran `task done`; the next such
/// session blocks it.
pub const MAX_NOT_DONE_RESPAWNS: i64 = 1;
/// Outcome (and block reason prefix) of a session that ended without `task done` and changed
/// nothing in its worktree.
pub const NO_PROGRESS: &str = "NO_PROGRESS";
/// Outcome (and block reason prefix) of a session that changed its worktree but ended without
/// `task done`.
pub const NOT_DONE: &str = "NOT_DONE";
/// Outcome of a session the regulation tick wound down at the context knee
/// (`service::reeval::regulate`): its task goes back to ready for a fresh session with the
/// handoff, without counting as [`NOT_DONE`].
pub const RESTARTED: &str = "RESTARTED";
/// The longest a plan limit pauses a board.
pub const MAX_PAUSE: SignedDuration = SignedDuration::from_hours(8 * 24);
/// How often a running session's task lease is renewed.
const RENEW_EVERY: Duration = Duration::from_secs(30);
/// How often a merge drain is retried while items wait and none is running here.
const MERGE_RETRY: Duration = Duration::from_secs(2);
/// How often the run asks whether a checkup of the target is due.
const CHECKUP_EVERY: Duration = Duration::from_secs(5);
/// How long a stopping runner waits for a killed session to exit.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long an ending runner waits for its merge drain.
const MERGE_JOIN_WAIT: Duration = Duration::from_secs(10);
/// How long claiming waits after a first low-memory step-down; repeats wait longer
/// ([`admit::StepDownWait`]).
pub const STEP_DOWN_WAIT: Duration = Duration::from_secs(60);
/// How often blocked tasks' `--until` conditions are re-checked.
pub const UNBLOCK_EVERY: Duration = Duration::from_secs(60);
/// The shortest gap between two system memory readings.
const MEM_EVERY: Duration = Duration::from_secs(1);
/// The largest active-time budget a task's estimate can give its session.
pub const MAX_TASK_BUDGET: Duration = Duration::from_secs(12 * 60 * 60);
/// `--reserve` when the flag is absent.
pub const RESERVE_ENV: &str = "THRUST_RUN_RESERVE";
/// Overrides the CPU count in debug (test) builds, as `THRUST_TEST_MEM` does memory.
pub const TEST_CPUS_ENV: &str = "THRUST_TEST_CPUS";

/// Set by the signal (console control) handler [`cli`] installs.
static SIGNALLED: AtomicBool = AtomicBool::new(false);
/// Set once a signalled run has cleaned up (Windows: a console close waits for it).
static CLEANED_UP: AtomicBool = AtomicBool::new(false);

/// Reads the machine's memory; `None` when unknown.
pub type MemProbe = Arc<dyn Fn() -> Option<MemInfo> + Send + Sync>;

/// What the runner reads about the machine. Tests replace it to script memory pressure.
#[derive(Clone)]
pub struct Machine {
    pub memory: MemProbe,
    pub cpus: usize,
}

impl Machine {
    /// [`crate::proc::system_memory`] and the available parallelism (`THRUST_TEST_CPUS`
    /// overrides it in debug builds).
    pub fn live() -> Machine {
        Machine {
            memory: Arc::new(crate::proc::system_memory),
            cpus: live_cpus(),
        }
    }
}

impl std::fmt::Debug for Machine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Machine")
            .field("cpus", &self.cpus)
            .finish_non_exhaustive()
    }
}

fn live_cpus() -> usize {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var(TEST_CPUS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
    {
        return n;
    }
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Board id or unique prefix.
    pub board: String,
    pub workers: Workers,
    /// Memory kept free for the rest of the machine (the admission floor).
    pub reserve: u64,
    /// `--session-mem`: the memory one session is charged, fixed for the run; `None` learns it
    /// from ended sessions ([`SessionMem`]).
    pub session_mem: Option<u64>,
    pub session: SessionConfig,
    /// A checkout of the board's repo (task worktrees are made from it).
    pub cwd: PathBuf,
    /// Set to stop the run: sessions are killed and their tasks released.
    pub stop: Arc<AtomicBool>,
    pub machine: Machine,
    /// How long claiming waits after a first step-down ([`STEP_DOWN_WAIT`]).
    pub step_down_wait: Duration,
    /// How often `--until` conditions are re-checked ([`UNBLOCK_EVERY`]).
    pub unblock_every: Duration,
    /// The hard caps of every session (3M cost-weighted tokens, 300 tool calls).
    pub caps: SessionCaps,
    /// The continuation decisions (`THRUST_CONTINUATION=1`, [`recover::continuation_enabled`]),
    /// or what an execution mode ([`mode`]) sets when the variable is not.
    pub continuation: bool,
    /// Free disk on the build volume: under its threshold no session and no merge gate starts
    /// (`THRUST_MIN_FREE_DISK_GB`, default 10 GiB).
    pub disk: DiskGuard,
    /// Whether a CLI is installed and logged in to a subscription ([`providers::connected`]);
    /// asked before offering a usage handoff to it.
    pub connected: fn(Executor, &std::path::Path) -> bool,
    /// The person's standing answer to a usage handoff (`--on-usage-limit`, else the repo's
    /// `usage.onLimit`, else `ask`).
    pub on_limit: OnLimit,
    pub adaptive_route: adaptive::Mode,
    /// Soft target for reported run tokens plus estimated remaining work.
    pub route_token_budget: Option<u64>,
}

impl RunOptions {
    /// Two fixed workers, the default reserve, the live machine and the spec's intervals.
    pub fn new(board: String, session: SessionConfig, cwd: PathBuf) -> RunOptions {
        RunOptions {
            board,
            workers: Workers::Fixed(2),
            reserve: admit::DEFAULT_RESERVE,
            session_mem: None,
            session,
            cwd,
            stop: Arc::new(AtomicBool::new(false)),
            machine: Machine::live(),
            step_down_wait: STEP_DOWN_WAIT,
            unblock_every: UNBLOCK_EVERY,
            caps: SessionCaps::default(),
            continuation: recover::continuation_enabled(),
            disk: DiskGuard::live(),
            connected: providers::connected,
            on_limit: OnLimit::Ask,
            adaptive_route: adaptive::Mode::Off,
            route_token_budget: None,
        }
    }
}

/// What a run did.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    pub run_id: String,
    pub board_id: String,
    /// The configured session-count ceiling. JSON uses null for an unlimited run.
    pub workers_max: Option<usize>,
    pub sessions: Vec<SessionReport>,
    /// Sessions stopped because memory ran critically low.
    pub step_downs: Vec<StepDownReport>,
    /// Why the run stopped claiming early (an API-key session).
    pub aborted: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_decisions: Vec<adaptive::Decision>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepDownReport {
    pub session_id: String,
    pub task_id: String,
    pub task_key: String,
    /// Free memory when the session was stopped, in bytes.
    pub available: Option<u64>,
    pub reason: String,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionReport {
    pub executor: Executor,
    pub session_id: String,
    pub task_id: String,
    pub task_key: String,
    /// `done`, `NO_PROGRESS`, `NOT_DONE`, `PLAN_LIMIT`, `API_KEY_BILLING`, `TIMEOUT`,
    /// `MAX_TURNS`, `TURNS_EXTENDED`, `TOKEN_CAP`, `TOOL_CAP`, `CLI_ERROR`, `LAUNCH_FAILED`,
    /// `SPAWN_ERROR`, `stopped` (the run stopped) or `stepped_down` (low memory).
    pub outcome: String,
    pub detail: String,
    /// The plan's per-task options the session started without (`[]` when none).
    pub warnings: Vec<WarningReport>,
}

/// A skipped per-task option, as the board's `run-warning` event records it. Built by thrust:
/// names the option and never echoes a plan value beyond a fixed effort level.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WarningReport {
    /// `effort`, `agent` or `skills`.
    pub option: String,
    /// `task option <option> skipped: <why>`, the line the run log prints.
    pub warning: String,
}

impl From<&claude::OptionWarning> for WarningReport {
    fn from(w: &claude::OptionWarning) -> WarningReport {
        WarningReport {
            option: w.option.to_owned(),
            warning: w.to_string(),
        }
    }
}

fn warning_reports(s: &Session) -> Vec<WarningReport> {
    s.warnings.iter().map(WarningReport::from).collect()
}

/// Why a run could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// Another `thrust run` holds the board.
    Locked(String),
    /// The board or the cwd cannot be run (not worktree mode, not running, another repo).
    Invalid(String),
    Failed(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Locked(m) | RunError::Invalid(m) | RunError::Failed(m) => f.write_str(m),
        }
    }
}

fn failed(e: impl std::fmt::Display) -> RunError {
    RunError::Failed(e.to_string())
}

/// When a board paused for `limit` may run again: the stated reset (never in the past), else
/// the default backoff, and never more than [`MAX_PAUSE`] away.
pub fn pause_until(limit: &PlanLimit, now: Timestamp) -> Timestamp {
    let cap = now + MAX_PAUSE;
    let at = limit
        .reset_at
        .unwrap_or_else(|| now + GENERIC_RATE_LIMIT_BACKOFF);
    at.clamp(now, cap)
}

// ---- lock

/// `runner-<boardId>.lock` next to the DB; the OS releases it when the process dies.
pub struct RunnerLock {
    file: File,
    holder: PathBuf,
}

pub fn lock_path(db: &Path, board_id: &str) -> PathBuf {
    db.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("runner-{board_id}.lock"))
}

impl RunnerLock {
    /// Takes the lock without waiting; [`RunError::Locked`] when another runner has it.
    pub fn acquire(db: &Path, board_id: &str) -> Result<RunnerLock, RunError> {
        let path = lock_path(db, board_id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(failed)?;
        let holder = path.with_extension("lock.json");
        if !file.try_lock_exclusive().map_err(failed)? {
            let who = std::fs::read_to_string(&holder).unwrap_or_default();
            return Err(RunError::Locked(format!(
                "thrust run is already running for board {board_id} {}",
                who.trim()
            )));
        }
        let _ = std::fs::write(
            &holder,
            serde_json::json!({"pid": std::process::id(), "startedAt": iso(Clock::now())})
                .to_string(),
        );
        Ok(RunnerLock { file, holder })
    }
}

impl Drop for RunnerLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.holder);
        let _ = FileExt::unlock(&self.file);
    }
}

/// `admit.lock` next to the DB: one admission tick at a time on the machine, whatever the board.
pub fn admit_lock_path(db: &Path) -> PathBuf {
    db.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("admit.lock")
}

/// Held for one admission tick, from reading the machine's load until the tick's sessions are
/// recorded, so two runners never admit on the same reading. The OS releases it when the
/// process dies.
pub struct AdmitLock {
    file: File,
}

impl AdmitLock {
    /// Takes the lock without waiting; `None` when another runner is admitting.
    pub fn try_acquire(db: &Path) -> Result<Option<AdmitLock>, RunError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(admit_lock_path(db))
            .map_err(failed)?;
        if !file.try_lock_exclusive().map_err(failed)? {
            return Ok(None);
        }
        Ok(Some(AdmitLock { file }))
    }
}

impl Drop for AdmitLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

// ---- the loop

/// Where a task stands once its session has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Claim {
    /// Still running under the session.
    Held,
    /// Put back to ready by the session itself (its `SessionEnd` hook).
    Released,
    /// Moved on: review (`task done`), or blocked or cancelled by someone else.
    Gone,
}

/// Untrusted session text for a block reason: inside `<untrusted-board-content>`, `<` escaped,
/// one line, at most 500 characters.
fn quote_untrusted(text: &str) -> String {
    format!(
        "<untrusted-board-content>{}</untrusted-board-content>",
        crate::cli::output::clean(text, crate::cli::output::Cap::DEFAULT.item)
    )
}

/// The `meta` key of a board the runner paused until a plan limit resets (not a person's pause).
pub(crate) fn pause_key(board_id: &str) -> String {
    format!("runner.pausedUntil:{board_id}")
}

fn read_pause(store: &Store, board_id: &str) -> Result<Option<Timestamp>, RunError> {
    store
        .read(|c| {
            Ok(c.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [pause_key(board_id)],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .map(|v| v.and_then(|s| clock::parse_iso(&s)))
        .map_err(failed)
}

fn write_pause(store: &Store, board_id: &str, until: Option<Timestamp>) -> Result<(), RunError> {
    store
        .write(|tx| {
            match until {
                Some(t) => tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![pause_key(board_id), iso(t)],
                )?,
                None => tx.execute("DELETE FROM meta WHERE key = ?1", [pause_key(board_id)])?,
            };
            Ok(())
        })
        .map_err(failed)
}

/// The task's high estimate in minutes: its plan's `estimate`, blended toward the repo's
/// history as `plan lint` and `plan route` do once the priors have enough samples. `None` for a
/// task without an estimate (a fact-only default would give every task a guessed budget).
pub fn calibrated_high(task: &Task, priors: &Priors) -> Option<f64> {
    let plan = task.plan.as_ref()?;
    let est = plan.estimate()?;
    let w = priors.blend_weight();
    let est = if w > 0.0 {
        let prior = estimate::estimate(&crate::service::calibrate::task_facts(plan), priors);
        estimate::blend(&est, &prior, w)
    } else {
        est
    };
    Some(est.high).filter(|h| h.is_finite() && *h > 0.0)
}

/// A task's session budget (active time): the larger of `timeout` and its calibrated high
/// estimate, the estimate's part at most [`MAX_TASK_BUDGET`].
pub fn task_budget(timeout: Duration, task: &Task, priors: &Priors) -> Duration {
    calibrated_high(task, priors).map_or(timeout, |min| {
        let est = Duration::from_secs_f64((min * 60.0).min(MAX_TASK_BUDGET.as_secs_f64()));
        timeout.max(est)
    })
}

/// The workers the board's last `plan.forecast` event recommends; `None` without one.
fn planned_workers(store: &Store, board_id: &str) -> Option<u64> {
    let data: String = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2
                 ORDER BY seq DESC LIMIT 1",
                [board_id, EventType::PlanForecast.as_str()],
                |r| r.get(0),
            )
            .optional()?)
        })
        .ok()
        .flatten()?;
    serde_json::from_str::<serde_json::Value>(&data).ok()?["workers"].as_u64()
}

/// The [`SessionMem`] estimate stored in `meta` (seeded when absent or unreadable).
pub(crate) fn read_session_mem(store: &Store) -> SessionMem {
    let stored = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT value FROM meta WHERE key = ?1",
                [admit::SESSION_MEM_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .ok()
        .flatten();
    SessionMem::from_meta(stored.as_deref())
}

pub(crate) fn write_session_mem(store: &Store, mem: SessionMem) -> Result<(), RunError> {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![admit::SESSION_MEM_KEY, mem.to_meta()],
            )?;
            Ok(())
        })
        .map_err(failed)
}

/// Whether the board has merge items still to drain. The queued items of a board a person
/// paused do not count: no new merge gate starts while it is paused ([`merge::held_by_pause`]),
/// so the run must not wait for them. Neither does an item that waits for a fix: the fix is what
/// the run works on, or it ends without it. A gate already running does.
///
/// [`merge::held_by_pause`]: crate::service::merge::held_by_pause
fn merges_in_flight(store: &Store, board_id: &str) -> Result<bool, RunError> {
    use crate::service::merge::{ItemState, queue, runner::fixes};
    store
        .read(|c| {
            let any = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM merge_items m JOIN boards b ON b.id = m.board_id
                   WHERE m.board_id = ?1
                     AND (m.state = 'running'
                          OR (m.state = 'queued'
                              AND (b.status <> 'paused'
                                   OR EXISTS (SELECT 1 FROM meta WHERE key = ?2)))))",
                params![board_id, pause_key(board_id)],
                |r| r.get::<_, bool>(0),
            )?;
            if !any {
                return Ok(Ok(false));
            }
            Ok(queue::list_in(c, Some(board_id), Some(ItemState::Running))
                .and_then(|r| Ok(!r.is_empty() || !fixes::gateable(c, Some(board_id))?.is_empty())))
        })
        .map_err(failed)?
        .map_err(failed)
}

/// Drains the board's merge queue on a thread with its own store, when the merge lock is free
/// (a `thrust merge run` elsewhere is just as good).
///
/// `stop` ends the drain before its next item and kills a running gate's tree. A cancelled gate
/// never returns: its result would be recorded as an environment failure, while the item left
/// `running` is recovered properly by the next drain. The runner is exiting anyway.
fn spawn_merge(
    db: PathBuf,
    board_id: String,
    fold_case: bool,
    stop: Arc<AtomicBool>,
    disk: DiskGuard,
) -> JoinHandle<Option<String>> {
    std::thread::spawn(move || {
        use crate::service::merge::lock::{Acquire, MergeLock};
        let Ok(Acquire::Got(lock)) = MergeLock::acquire(&db) else {
            return None;
        };
        let mut store = match Store::open(&db, OpenMode::ReadWrite) {
            Ok(s) => s,
            Err(e) => return Some(e.to_string()),
        };
        clock::install(&mut store);
        let svc = Service::new(&store, fold_case);
        let mut o = crate::service::merge::runner::DrainOptions::new(true);
        o.board = Some(board_id);
        o.prefetch = true;
        o.disk = disk;
        o.stop = Some(stop.clone());
        let plain_stop = stop.clone();
        o.verify = Box::new(move |argv, cwd| {
            let r = crate::service::merge::runner::real_verify_until(
                argv,
                cwd,
                crate::service::DEFAULT_VERIFY_TIMEOUT,
                &plain_stop,
            );
            park_if_stopped(&plain_stop);
            r
        });
        // The infra retry (CARGO_TARGET_DIR moved off the shared dir) ends the same way.
        o.verify_env = Box::new(move |argv, cwd, env, _cancel| {
            let r = crate::service::merge::runner::real_verify_env(
                argv,
                cwd,
                env,
                crate::service::DEFAULT_VERIFY_TIMEOUT,
                &stop,
            );
            park_if_stopped(&stop);
            r
        });
        crate::service::merge::runner::drain_with(&svc, &lock, o)
            .err()
            .map(|e| e.to_string())
    })
}

/// Makes a due checkup on a thread with its own store; joins to lines for the log. It takes no
/// merge lock: it only reads the target.
fn spawn_checkup(
    db: PathBuf,
    board: crate::service::Board,
    main: PathBuf,
    due: checkup::Due,
    fold_case: bool,
    stop: Arc<AtomicBool>,
) -> JoinHandle<Vec<String>> {
    std::thread::spawn(move || {
        let mut store = match Store::open(&db, OpenMode::ReadWrite) {
            Ok(s) => s,
            Err(e) => return vec![format!("checkup: {e}")],
        };
        clock::install(&mut store);
        let svc = Service::new(&store, fold_case);
        let judge = crate::service::judge::Judge::cli(checkup::REVIEW_TIMEOUT);
        checkup::run(&svc, &board, &main, &due, judge.as_ref(), &stop)
            .unwrap_or_else(|e| vec![format!("checkup: {e}")])
    })
}

/// A gate cancelled by `stop` never returns (see [`spawn_merge`]).
fn park_if_stopped(stop: &AtomicBool) {
    if stop.load(Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
}

/// What other runs put on the machine, as admission counts it ([`Inputs::others`],
/// [`Inputs::warming`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Load {
    pub others: usize,
    pub warming: usize,
}

/// The open sessions of the machine's live runs, `own_run` apart.
pub(crate) fn machine_load(store: &Store, own_run: &str) -> Result<Load, RunError> {
    let rows: Vec<(String, i64, String)> = store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT r.id, r.pid, s.started_at
                   FROM run_sessions s JOIN runs r ON r.id = s.run_id
                  WHERE s.ended_at IS NULL AND s.pid IS NOT NULL AND r.ended_at IS NULL",
            )?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .map_err(failed)?;
    let warm_after = Clock::now() - SignedDuration::try_from(admit::WARMUP).unwrap_or_default();
    let mut alive: HashMap<String, bool> = HashMap::new();
    let mut load = Load::default();
    for (run_id, pid, started_at) in rows {
        let ours = run_id == own_run;
        let live = *alive
            .entry(run_id)
            .or_insert_with(|| ours || crate::proc::other_pid_alive(pid));
        if !live {
            continue;
        }
        if !ours {
            load.others += 1;
        }
        // An unreadable start time is charged: better to under-admit than to overcommit.
        if clock::parse_iso(&started_at).is_none_or(|t| t > warm_after) {
            load.warming += 1;
        }
    }
    Ok(load)
}

struct Runner<'s> {
    svc: Service<'s>,
    store: &'s Store,
    board_id: String,
    run_id: String,
    opts: RunOptions,
    fold_case: bool,
    active: Vec<Session>,
    merge: Option<JoinHandle<Option<String>>>,
    /// Why the last merge thread failed: the same failure is logged once.
    merge_error: Option<String>,
    /// `merge.foldReady`, off after a fold failed.
    fold_ready: bool,
    checkup: Option<JoinHandle<Vec<String>>>,
    checkup_asked: Option<Instant>,
    report: RunReport,
    /// Tasks that failed to start in this run; not retried until the next run.
    skip: HashSet<String>,
    stop_claiming: bool,
    /// Tasks (id, key) their own worker blocked in this run and that may get one more session
    /// once the target has moved ([`Runner::retry_blocked`]).
    blocked: Vec<(String, String)>,
    /// Expected memory of one session, persisted in `meta`.
    session_mem: SessionMem,
    /// The last memory reading and when it was taken.
    mem: Option<MemInfo>,
    mem_at: Option<Instant>,
    /// The `Wait` reason last logged, so a reason is logged once per change.
    last_wait: Option<String>,
    /// Whether the last tick that wanted to start a session or a merge gate found the disk
    /// low, so the change is logged once ([`Runner::disk_low`]).
    disk_held: bool,
    /// The worker cap the last admission used: `--workers`, or the board's live cap
    /// ([`cap`]), logged once per change.
    workers: Workers,
    /// The per-session memory charge the last admission used ([`Runner::session_charge`]).
    charge: u64,
    /// The last machine-load (or admit lock) failure logged, so it is logged once per change.
    last_load_error: Option<String>,
    /// Holds claims after a step-down.
    step_down_wait: admit::StepDownWait,
    /// The repo's estimate priors, read once per run, for [`task_budget`].
    priors: Priors,
    route_tuning: crate::service::calibrate::tuning::RouteTuning,
    adaptive: adaptive::State,
    route_merge_batch: usize,
    /// The latest plan-window reading of any session, and until when it holds (its stated
    /// reset, or [`GENERIC_RATE_LIMIT_BACKOFF`] after it was read when it states none).
    windows: std::collections::HashMap<Executor, (PlanWindow, Timestamp)>,
    prompt: Option<(i64, std::sync::mpsc::Receiver<bool>)>,
    /// Whether the person's pause of the board was logged (once per pause).
    pause_logged: bool,
    awake: KeepAwake,
}

/// Keeps an idle machine from sleeping while sessions are live: `SetThreadExecutionState` on the
/// runner's thread on Windows, a helper process on macOS (`caffeinate`) and Linux
/// (`systemd-inhibit`). Best effort: without the helper the machine sleeps as usual. Dropping it
/// lets the machine sleep again.
#[derive(Debug, Default)]
struct KeepAwake {
    on: bool,
    /// The helper that holds the machine awake while it runs.
    #[cfg(unix)]
    helper: Option<std::process::Child>,
}

/// The helper command. Both end by themselves when the runner dies without stopping them:
/// `caffeinate` watches its pid, `cat` reads the end of the pipe the runner held.
#[cfg(unix)]
fn awake_helper() -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd;
    if cfg!(target_os = "macos") {
        cmd = std::process::Command::new("/usr/bin/caffeinate");
        cmd.args(["-i", "-w", &std::process::id().to_string()]);
    } else {
        cmd = std::process::Command::new("systemd-inhibit");
        // Idle only, as on the other systems; blocking a sleep the person asks for would also
        // need a password on some machines.
        cmd.args([
            "--what=idle",
            "--who=thrust",
            "--why=Board sessions are running",
            "cat",
        ]);
    }
    // Its own group: a Ctrl+C is the runner's to handle.
    cmd.process_group(0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

impl KeepAwake {
    fn set(&mut self, on: bool) {
        if on == self.on {
            return;
        }
        self.on = on;
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            let flags = if on {
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            // SAFETY: takes flags only; the state belongs to this thread, which runs the loop.
            unsafe { SetThreadExecutionState(flags) };
        }
        #[cfg(unix)]
        if on {
            self.helper = awake_helper().spawn().ok();
        } else if let Some(mut c) = self.helper.take() {
            // End of input first: it ends `cat`, the inhibitor's child, which a kill of the
            // inhibitor alone would leave running.
            drop(c.stdin.take());
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Runs the board until it has nothing left to do here. `log` gets one line per event.
pub fn run(
    store: &Store,
    fold_case: bool,
    opts: RunOptions,
    log: &mut dyn FnMut(&str),
) -> Result<RunReport, RunError> {
    let svc = Service::new(store, fold_case);
    let board = svc
        .resolve_board("", Some(&opts.board))
        .map_err(|e| RunError::Invalid(e.to_string()))?;
    if board.mode != BoardMode::Worktree {
        return Err(RunError::Invalid(format!(
            "thrust run needs a worktree-mode board; {} is {}",
            board.id,
            board.mode.as_str()
        )));
    }
    let in_repo = thrust_git::repo_key(&opts.cwd)
        .ok()
        .flatten()
        .is_some_and(|r| {
            r.key == board.repo_root || (fold_case && r.key.eq_ignore_ascii_case(&board.repo_root))
        });
    if !in_repo {
        return Err(RunError::Invalid(format!(
            "thrust run must start inside the board's repository ({}); {} is not in it",
            board.repo_root,
            opts.cwd.display()
        )));
    }
    let _lock = RunnerLock::acquire(&opts.session.db, &board.id)?;
    for r in recover::on_start_with(&svc, &board.id, opts.continuation).map_err(RunError::Failed)? {
        log(&format!(
            "recovered session {}: {:?}",
            r.session_id, r.action
        ));
        if let Some(w) = &r.warning {
            log(&format!("recovered session {}: {w}", r.session_id));
        }
    }
    if let Err(e) = spawn::sweep_settings(&opts.session.db, &board.id) {
        log(&format!("could not sweep old session settings: {e}"));
    }
    let run_id = uuid::Uuid::new_v4().to_string();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers, adaptive_route)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    run_id,
                    board.id,
                    std::process::id(),
                    iso(Clock::now()),
                    // The legacy integer column reserves 0 for an uncapped run.
                    opts.workers
                        .max()
                        .map_or(0, |n| i64::try_from(n).unwrap_or(i64::MAX)),
                    opts.adaptive_route.as_str(),
                ],
            )?;
            Ok(())
        })
        .map_err(failed)?;
    let session_mem = match opts.session_mem {
        Some(n) => SessionMem::from_meta(Some(&n.to_string())),
        None => read_session_mem(store),
    };
    // Without history the budgets just use the plan's own estimates.
    let priors = svc.calibrate_priors(&board.repo_root).unwrap_or_else(|e| {
        log(&format!("could not read estimate history: {e}"));
        Priors::default()
    });
    log(&format!(
        "workers {}, reserve {}, {} cpus, ~{} per session",
        opts.workers,
        human_size(opts.reserve),
        opts.machine.cpus,
        human_size(session_mem.bytes())
    ));
    if let (Some(planned), Some(max)) = (planned_workers(store, &board.id), opts.workers.max())
        && planned > max as u64
    {
        log(&format!(
            "the plan recommends {planned} workers and this run allows {max}: ready tasks may \
             wait (raise it with --workers auto:{planned})"
        ));
    }
    let start_workers = opts.workers;
    let start_charge = session_mem.bytes();
    let (route_tuning, route_merge_batch) = if opts.adaptive_route == adaptive::Mode::Off {
        (Default::default(), 1)
    } else {
        let root = Path::new(&board.repo_root);
        (
            crate::service::calibrate::tuning::RouteTuning::from_registry(root),
            crate::service::merge::runner::configured_batch(root),
        )
    };
    let mut r = Runner {
        svc,
        store,
        board_id: board.id.clone(),
        run_id: run_id.clone(),
        fold_case,
        active: Vec::new(),
        merge: None,
        checkup: None,
        checkup_asked: None,
        report: RunReport {
            run_id: run_id.clone(),
            board_id: board.id.clone(),
            workers_max: opts.workers.max(),
            ..Default::default()
        },
        opts,
        skip: HashSet::new(),
        stop_claiming: false,
        blocked: Vec::new(),
        session_mem,
        mem: None,
        mem_at: None,
        merge_error: None,
        fold_ready: Service::folds_ready(&board),
        last_wait: None,
        disk_held: false,
        workers: start_workers,
        charge: start_charge,
        last_load_error: None,
        step_down_wait: admit::StepDownWait::default(),
        priors,
        route_tuning,
        route_merge_batch,
        adaptive: adaptive::State::default(),
        windows: Default::default(),
        prompt: None,
        pause_logged: false,
        awake: KeepAwake::default(),
    };
    let result = r.drive(log);
    // The merge thread watches this flag: set it on every exit (an Err from drive included)
    // so a running gate is killed rather than waited on.
    r.opts.stop.store(true, Ordering::SeqCst);
    // Whatever happened, no session outlives the runner.
    for s in std::mem::take(&mut r.active) {
        r.stop_session(s, log);
    }
    if let Some(h) = r.merge.take() {
        // A drain between git steps finishes them; one in a gate parks after its kill. Either
        // way the runner does not wait past MERGE_JOIN_WAIT: an item left `running` is what
        // the next drain recovers.
        let deadline = Instant::now() + MERGE_JOIN_WAIT;
        while !h.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if h.is_finished() {
            let _ = h.join();
        } else {
            log("merge drain still busy; leaving it to the next drain");
        }
    }
    let _ = store.write(|tx| {
        tx.execute(
            "UPDATE runs SET ended_at = ?2 WHERE id = ?1",
            params![run_id, iso(Clock::now())],
        )?;
        Ok(())
    });
    CLEANED_UP.store(true, Ordering::SeqCst);
    result.map(|()| r.report)
}

impl Runner<'_> {
    fn stopping(&self) -> bool {
        self.opts.stop.load(Ordering::SeqCst) || SIGNALLED.load(Ordering::SeqCst)
    }

    fn drive(&mut self, log: &mut dyn FnMut(&str)) -> Result<(), RunError> {
        let mut last_renew = Instant::now();
        let mut last_merge: Option<Instant> = None;
        let mut last_unblock: Option<Instant> = None;
        loop {
            if self.stopping() {
                // The merge thread watches this flag, not the signal.
                self.opts.stop.store(true, Ordering::SeqCst);
                log("stopping: sessions are killed and their tasks released");
                self.report.aborted = Some("stopped".into());
                return Ok(());
            }
            let mut i = 0;
            while i < self.active.len() {
                let end = self.active[i].poll();
                // Before `finish`, so an ended session's final tokens and cost land too.
                self.record_activity(i);
                self.read_window(i, log)?;
                match end {
                    Some(end) => {
                        let s = self.active.remove(i);
                        self.finish(s, end, log)?;
                    }
                    None => {
                        self.check_limits(i, log);
                        i += 1;
                    }
                }
            }
            self.awake.set(!self.active.is_empty());
            if last_renew.elapsed() >= RENEW_EVERY {
                for s in &self.active {
                    let _ = self.svc.renew(&s.id);
                }
                last_renew = Instant::now();
            }
            if last_unblock.is_none_or(|t| t.elapsed() >= self.opts.unblock_every) {
                self.release_satisfied(log);
                self.retry_blocked(log);
                self.regulate(log);
                last_unblock = Some(Instant::now());
            }

            let paused_until = read_pause(self.store, &self.board_id)?;
            if let Some(until) = paused_until
                && Clock::now() >= until
            {
                write_pause(self.store, &self.board_id, None)?;
                if self.board()?.status == BoardStatus::Paused {
                    self.svc.resume(&self.board_id).map_err(failed)?;
                    log("plan limit reset: board resumed");
                }
                continue;
            }

            self.poll_prompt(log);
            self.fold_ready(log);
            self.admit(log)?;
            self.awake.set(!self.active.is_empty());

            let merge_idle = self.merge.as_ref().is_none_or(JoinHandle::is_finished);
            let in_flight = merges_in_flight(self.store, &self.board_id)?;
            if in_flight
                && merge_idle
                && last_merge.is_none_or(|t| t.elapsed() >= MERGE_RETRY)
                && !self.disk_low("merge gate", log)
            {
                if let Some(h) = self.merge.take() {
                    let e = h.join().unwrap_or_else(|_| Some("it panicked".to_owned()));
                    if let Some(e) = e.as_ref().filter(|_| e != self.merge_error) {
                        log(&format!("the merge queue failed and is tried again: {e}"));
                    }
                    self.merge_error = e;
                }
                self.merge = Some(spawn_merge(
                    self.opts.session.db.clone(),
                    self.board_id.clone(),
                    self.fold_case,
                    self.opts.stop.clone(),
                    self.opts.disk.clone(),
                ));
                last_merge = Some(Instant::now());
            }

            self.checkup(false, log);
            if self.active.is_empty() && merge_idle {
                // What just landed may be what a blocked worker missed.
                self.retry_blocked(log);
                let status = self.board()?.status;
                let waiting_reset = status == BoardStatus::Paused && paused_until.is_some();
                let claimable = status == BoardStatus::Running
                    && !self.stop_claiming
                    && !self.ready_tasks(false)?.is_empty();
                if !waiting_reset && !claimable {
                    if !in_flight {
                        // The last checkup can find work for a board that is still open.
                        if !self.checkup(true, log) {
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(200));
                        continue;
                    }
                    if let Some(sha) = self.red_base()? {
                        log(&format!(
                            "merges paused: the target is red at {}; the queued merges wait \
                             until it moves (or `thrust merge approve`)",
                            sha.get(..12).unwrap_or(&sha)
                        ));
                        return Ok(());
                    }
                }
            }
            std::thread::sleep(if self.active.is_empty() {
                Duration::from_millis(200)
            } else {
                Duration::from_millis(50)
            });
        }
    }

    /// Writes what active session `i` did since the last tick to `run_sessions`/`run_steps`.
    /// Best effort: the board UI's view must never stop the run.
    fn record_activity(&mut self, i: usize) {
        let s = &mut self.active[i];
        let Some(delta) = s.activity.drain() else {
            return;
        };
        if let Err(e) = crate::service::record_activity(&self.svc, &s.id, &delta) {
            crate::hooks::log_error(self.svc.store().path(), "activity", &e.to_string());
        }
    }

    /// The target tip whose red base holds every queued merge of the board, when no gate is
    /// running and the target has not moved since: nothing an idle run does can change that, so
    /// it must not wait for those merges.
    fn red_base(&self) -> Result<Option<String>, RunError> {
        use crate::service::merge::{paused_at, target_still_at};
        let (paused, running) = self
            .svc
            .read(|c| {
                let running: bool = c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM merge_items
                       WHERE board_id = ?1 AND state = 'running')",
                    params![self.board_id],
                    |r| r.get(0),
                )?;
                Ok((paused_at(c, &self.board_id)?, running))
            })
            .map_err(failed)?;
        let Some(sha) = paused else {
            return Ok(None);
        };
        let still = !running && target_still_at(&self.board()?, &sha).map_err(failed)?;
        Ok(still.then_some(sha))
    }

    fn board(&self) -> Result<crate::service::Board, RunError> {
        self.svc
            .get_board(&self.board_id)
            .map_err(failed)?
            .ok_or_else(|| RunError::Failed(format!("board {} is gone", self.board_id)))
    }

    /// The ready tasks that have not failed to start in this run, setup tasks first, then the
    /// longest remaining chain first ([`admit::order_ready`]). A task whose session is still
    /// active is not one of them: its `SessionEnd` hook releases it before the process exits,
    /// and the runner decides what happens next only once it has reaped it.
    fn ready_tasks(&self, available_only: bool) -> Result<Vec<String>, RunError> {
        let pauses = self.svc.pauses(&self.board_id).map_err(failed)?;
        let view = self.svc.show(&self.board_id).map_err(failed)?;
        let chain: Vec<admit::ChainTask> = view
            .tasks
            .into_iter()
            .map(|t| admit::ChainTask {
                ready: t.status == TaskStatus::Ready
                    && (!available_only || route(t.executor, &pauses).is_some())
                    && !self.skip.contains(&t.id)
                    && !self.active.iter().any(|s| s.task_id == t.id),
                open: !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled),
                minutes: t.plan.as_ref().and_then(|p| p.estimate()).map(|e| e.mode),
                id: t.id,
                key: t.key,
                depends_on: t.depends_on,
            })
            .collect();
        Ok(admit::order_ready(&chain))
    }

    fn pause_executor(
        &mut self,
        provider: Executor,
        until: Timestamp,
        reason: &str,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), RunError> {
        let pauses = self.svc.pauses(&self.board_id).map_err(failed)?;
        let available = reason != "auth"
            && pauses.is_empty()
            && (self.active.iter().any(|s| s.executor == provider.other())
                || (self.opts.connected)(provider.other(), &self.opts.cwd));
        let settled = self
            .svc
            .pause_provider(
                &self.board_id,
                provider,
                &iso(until),
                reason,
                available.then_some(self.opts.on_limit),
            )
            .map_err(failed)?;
        let (other, at) = (provider.other().name(), iso(until));
        match settled {
            Some((_, "accepted")) => log(&format!(
                "{} paused ({reason}); its tasks continue with {other} until {at} (usage.onLimit switch)",
                provider.name()
            )),
            Some((_, "declined")) => log(&format!(
                "{} paused ({reason}); its tasks wait for {at} (usage.onLimit wait)",
                provider.name()
            )),
            _ => {}
        }
        if std::env::var_os("THRUST_HEADLESS_EVAL").is_some_and(|v| !v.is_empty())
            && !matches!(settled, Some((_, "accepted")))
        {
            return Err(RunError::Failed(format!(
                "{} paused ({reason}): usage limit reached",
                provider.name()
            )));
        }
        if let Some((id, "pending")) = settled {
            let msg = format!(
                "{} paused ({}). Continue with {} until {}? [y/N]  thrust handoff answer {id} accept|decline --board {}",
                provider.name(),
                reason,
                other,
                at,
                self.board_id
            );
            log(&msg);
            use std::io::IsTerminal;
            if self.prompt.is_none()
                && std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal()
            {
                let (tx, rx) = std::sync::mpsc::channel();
                self.prompt = Some((id, rx));
                std::thread::spawn(move || {
                    let mut answer = String::new();
                    if std::io::stdin().read_line(&mut answer).is_ok_and(|n| n > 0) {
                        let _ = tx.send(matches!(
                            answer.trim().to_ascii_lowercase().as_str(),
                            "y" | "yes"
                        ));
                    }
                });
            }
        }
        Ok(())
    }

    fn poll_prompt(&mut self, log: &mut dyn FnMut(&str)) {
        if let Some((id, rx)) = &self.prompt {
            match rx.try_recv() {
                Ok(answer) => {
                    if let Err(e) = self.svc.answer_handoff(&self.board_id, *id, answer) {
                        log(&e.to_string())
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(_) => {}
            }
            self.prompt = None;
        }
    }

    fn read_window(&mut self, i: usize, log: &mut dyn FnMut(&str)) -> Result<(), RunError> {
        let provider = self.active[i].executor;
        let now = Clock::now();
        if let Some(w) = self.active[i].take_plan_window() {
            let until = w
                .resets_at
                .unwrap_or(now + GENERIC_RATE_LIMIT_BACKOFF)
                .min(now + MAX_PAUSE);
            if w.utilization >= limits::WINDOW_CLOSED_AT && until > now {
                if !self.windows.get(&provider).is_some_and(|(old, end)| {
                    old.utilization >= limits::WINDOW_CLOSED_AT && *end > now
                }) {
                    log(&format!(
                        "{} plan window {}% used: no new sessions until {}",
                        provider.name(),
                        (w.utilization * 100.).round() as u64,
                        iso(until)
                    ));
                }
                self.pause_executor(provider, until, "low_usage", log)?;
            }
            self.windows.insert(provider, (w, until));
        }
        Ok(())
    }

    /// The live check of session `i`: takes its plan-window reading, stops it over a hard cap,
    /// and asks its worker once to wind down near its limits or the plan window's.
    fn check_limits(&mut self, i: usize, log: &mut dyn FnMut(&str)) {
        let now = Clock::now();
        let window = self
            .windows
            .get(&self.active[i].executor)
            .filter(|(_, end)| *end > now)
            .map(|(w, _)| w.utilization);
        let caps = self.opts.caps;
        let s = &mut self.active[i];
        let used = s.spend();
        if let Some((code, detail)) = limits::over_cap(&used, &caps) {
            if s.stop_for(code, &detail) {
                log(&format!("{}: stopped: {detail}", s.task_key));
            }
            return;
        }
        if s.wound_down {
            return;
        }
        let Some(reason) = limits::wind_down(&used, &caps, window) else {
            return;
        };
        s.wound_down = true;
        let (sid, key) = (s.id.clone(), s.task_key.clone());
        let body = limits::wind_down_message(&reason);
        match self.svc.send(&self.board_id, RUN_SENDER, Some(&sid), &body) {
            Ok(_) => log(&format!("{key}: asked to wind down: {reason}")),
            Err(e) => log(&format!("{key}: could not ask to wind down: {e}")),
        }
    }

    /// Free memory, read at most once per [`MEM_EVERY`].
    fn memory(&mut self) -> Option<MemInfo> {
        if self.mem_at.is_none_or(|t| t.elapsed() >= MEM_EVERY) {
            self.mem = (self.opts.machine.memory)();
            self.mem_at = Some(Instant::now());
        }
        self.mem
    }

    /// Moves blocked tasks whose `--until` condition holds back to ready. A failure is logged,
    /// never fatal: the tasks just stay blocked until the next check.
    fn release_satisfied(&self, log: &mut dyn FnMut(&str)) {
        match self.svc.release_satisfied(&self.board_id) {
            Ok(ids) if !ids.is_empty() => log(&format!(
                "unblocked {} task(s) whose --until condition holds: {}",
                ids.len(),
                ids.join(", ")
            )),
            Ok(_) => {}
            Err(e) => log(&format!("could not re-check blocked tasks: {e}")),
        }
    }

    /// Starts a due checkup of the target ([`checkup`]) and logs a finished one. `ending`: nothing
    /// is left to run or merge. True while one runs. Trouble here is logged, never fatal.
    fn checkup(&mut self, ending: bool, log: &mut dyn FnMut(&str)) -> bool {
        if let Some(h) = self.checkup.take_if(|h| h.is_finished()) {
            for line in h
                .join()
                .unwrap_or_else(|_| vec!["checkup: panicked".into()])
            {
                log(&line);
            }
            // Its follow-up tasks come first; the next look asks again.
            self.checkup_asked = None;
            return true;
        }
        if self.checkup.is_some() {
            return true;
        }
        let asked = self.checkup_asked;
        if self.stop_claiming || (!ending && asked.is_some_and(|t| t.elapsed() < CHECKUP_EVERY)) {
            return false;
        }
        self.checkup_asked = Some(Instant::now());
        let found = checkup::place(&self.svc, &self.board_id).and_then(|place| {
            let Some((board, main)) = place else {
                return Ok(None);
            };
            let due = checkup::due(&self.svc, &board, &main, ending)?;
            Ok(due.map(|d| (board, main, d)))
        });
        match found {
            Ok(Some((board, main, due))) if !self.disk_low("checkup", log) => {
                self.checkup = Some(spawn_checkup(
                    self.opts.session.db.clone(),
                    board,
                    main,
                    due,
                    self.fold_case,
                    self.opts.stop.clone(),
                ));
                true
            }
            Ok(_) => false,
            Err(e) => {
                log(&format!("checkup: {e}"));
                false
            }
        }
    }

    /// Gives the tasks this run's workers blocked themselves one more session on top of the
    /// target, once it has moved past their branch ([`Service::retry_on_target`]). A failure is
    /// logged, never fatal: the task stays blocked.
    fn retry_blocked(&mut self, log: &mut dyn FnMut(&str)) {
        use crate::service::unblock::Retry;
        if self.stop_claiming {
            return;
        }
        let svc = &self.svc;
        self.blocked
            .retain(|(id, key)| match svc.retry_on_target(id) {
                Ok(Retry::NotYet) => true,
                Ok(Retry::Released) => {
                    log(&format!(
                        "{key}: its worker blocked it on an older target; one more session \
                         continues it on the current one"
                    ));
                    false
                }
                Ok(Retry::Never(why)) => {
                    log(&format!("{key}: stays blocked: {why}"));
                    false
                }
                Err(e) => {
                    log(&format!("{key}: could not retry the blocked task: {e}"));
                    false
                }
            });
    }

    /// Folds ready tasks that would edit the same files. A failure ends it for this run.
    fn fold_ready(&mut self, log: &mut dyn FnMut(&str)) {
        while self.fold_ready && !self.stop_claiming {
            match self.svc.fold_ready(&self.board_id) {
                Ok(None) => return,
                Ok(Some(f)) => log(&format!(
                    "{} is folded into {}: both would edit the same files",
                    f.folded, f.into
                )),
                Err(e) => {
                    log(&format!("could not fold ready tasks; not tried again: {e}"));
                    self.fold_ready = false;
                }
            }
        }
    }

    /// The regulation tick (docs/autonomy.md): stall triggers and, on a Bounded board, its
    /// automatic edits. A failure is logged and never stops the run.
    fn regulate(&self, log: &mut dyn FnMut(&str)) {
        match self
            .svc
            .regulate_tick_with(&self.board_id, Clock::now(), self.opts.continuation)
        {
            Ok(r) => {
                for r in &r.restarts {
                    log(&format!(
                        "continuation: task {} session {} ({}): {:?} ({})",
                        r.task, r.session, r.source, r.decision.path, r.decision.reason
                    ));
                }
                for t in &r.stalled {
                    if let thrust_core::reeval::Trigger::Stalled { task, minutes } = t {
                        log(&format!(
                            "task {task} made no progress for {minutes} minutes: re-evaluated"
                        ));
                    }
                }
                for e in &r.edits {
                    let thrust_core::reeval::autonomy::AutoEdit::AddEdge { task, after, why } = e;
                    log(&format!(
                        "autonomy: task {task} now waits for {after} ({why})"
                    ));
                }
            }
            Err(e) => log(&format!("could not run the regulation tick: {e}")),
        }
    }

    /// One admission decision: start what [`admit::decide`] allows, log a new wait reason, or
    /// step down. A step-down is checked even while claiming is off (paused, cooling down).
    fn admit(&mut self, log: &mut dyn FnMut(&str)) -> Result<(), RunError> {
        let status = self.board()?.status;
        // A person's pause (a plan-limit pause is the runner's own, handled by `drive`): the
        // sessions running finish, nothing new starts, no merge gate starts either.
        let person_paused =
            status == BoardStatus::Paused && read_pause(self.store, &self.board_id)?.is_none();
        if person_paused != self.pause_logged {
            self.pause_logged = person_paused;
            log(if person_paused {
                "board paused: running sessions finish; no new session or merge gate starts"
            } else {
                "board resumed"
            });
        }
        let claiming = !self.stop_claiming
            && !self.step_down_wait.holds(Instant::now(), self.active.len())
            && status == BoardStatus::Running;
        if !claiming && self.active.len() < 2 {
            return Ok(());
        }
        // One tick at a time on the machine: another runner admitting now would read the same
        // load. Its tick is short, so this one is skipped, not waited for. The guard is held
        // until the sessions this tick starts are recorded. A lock that cannot be taken at all
        // (an I/O error, not a busy lock) must not stall the board: the tick goes on without it.
        let admitting = match AdmitLock::try_acquire(&self.opts.session.db) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => return Ok(()),
            Err(e) => {
                self.log_load_error(&format!("could not take the admit lock: {e}"), log);
                None
            }
        };
        let load = match self.machine_load() {
            Ok(load) => {
                // A lock error stays the last one logged, so it is not logged every tick.
                if admitting.is_some() {
                    self.last_load_error = None;
                }
                load
            }
            Err(e) => {
                // A DB hiccup must not stall the board: admit as if the machine were ours.
                self.log_load_error(&format!("could not read other boards' sessions: {e}"), log);
                Load::default()
            }
        };
        let ready = if claiming {
            self.ready_tasks(true)?
        } else {
            Vec::new()
        };
        let inputs = Inputs {
            mem: self.memory(),
            reserve: self.opts.reserve,
            per_session: self.session_charge(log),
            cpus: self.opts.machine.cpus,
            ready: ready.len(),
            active: self.active.len(),
            others: load.others,
            warming: load.warming,
        };
        let workers = self.workers(log);
        match admit::decide(workers, &inputs) {
            Decision::StepDown(reason) => self.step_down(&reason, inputs.mem, log),
            Decision::Wait(reason) if claiming => {
                if self.last_wait.as_ref() != Some(&reason) {
                    log(&reason);
                    self.last_wait = Some(reason);
                }
            }
            Decision::Claim(k)
                if claiming && k > 0 && !ready.is_empty() && self.disk_low("session", log) => {}
            Decision::Claim(k) if claiming && k > 0 && !ready.is_empty() => {
                let k = self.adaptive_claims(&ready, k.min(ready.len()), log);
                let batch_sharers = self
                    .active
                    .len()
                    .saturating_add(k.min(ready.len()))
                    .saturating_add(inputs.others)
                    .saturating_sub(1);
                for task_id in ready.iter().take(k) {
                    if self.active.is_empty() && inputs.below_floor() {
                        let free = inputs.mem.map_or(0, |m| m.available);
                        log(&format!(
                            "starting a session below the memory floor: {} free, reserve {}",
                            human_size(free),
                            human_size(self.opts.reserve)
                        ));
                    }
                    self.start(task_id, batch_sharers, log)?;
                }
                // A later wait is news again.
                self.last_wait = None;
            }
            Decision::Wait(_) | Decision::Claim(_) => {}
        }
        Ok(())
    }

    /// Whether free disk holds back starting a `what` (a session or the merge gate): `true`
    /// under the threshold. The change is logged once, not each tick. An unknown reading
    /// never holds.
    fn disk_low(&mut self, what: &str, log: &mut dyn FnMut(&str)) -> bool {
        let low = self.opts.disk.low(&build_volume(&self.opts.cwd));
        let held = low.is_some();
        if held != self.disk_held {
            self.disk_held = held;
            match low {
                Some(l) => log(&format!("no {what} starts: {l}")),
                None => log("disk space is back above the threshold"),
            }
        }
        held
    }

    /// The memory one session is charged this tick: the board's live `--session-mem` when a
    /// person set one, else the run's (fixed or learned). Logged once per change.
    fn session_charge(&mut self, log: &mut dyn FnMut(&str)) -> u64 {
        let board = self.board_id.clone();
        let set = match self.svc.read(|c| Ok(cap::get_session_mem(c, &board)?)) {
            Ok(v) => v,
            Err(e) => {
                self.log_load_error(
                    &format!("could not read the board's session memory: {e}"),
                    log,
                );
                None
            }
        };
        let charge = set.unwrap_or_else(|| self.session_mem.bytes());
        if charge != self.charge {
            log(&format!(
                "charging {} per session{}",
                human_size(charge),
                if set.is_some() {
                    " (board setting)"
                } else {
                    ""
                }
            ));
            self.charge = charge;
        }
        charge
    }

    /// The worker cap for this tick: the board's live cap when a person set one
    /// (`thrust ui set --workers`), else the run's `--workers`. A read error keeps the last cap.
    fn workers(&mut self, log: &mut dyn FnMut(&str)) -> Workers {
        let board = self.board_id.clone();
        let w = match self.svc.read(|c| Ok(cap::get(c, &board)?)) {
            Ok(set) => set.unwrap_or(self.opts.workers),
            Err(e) => {
                self.log_load_error(&format!("could not read the board's worker cap: {e}"), log);
                return self.workers;
            }
        };
        if w != self.workers {
            log(&format!("workers {} -> {w} (board cap)", self.workers));
            self.workers = w;
        }
        w
    }

    fn log_load_error(&mut self, msg: &str, log: &mut dyn FnMut(&str)) {
        if self.last_load_error.as_deref() != Some(msg) {
            log(msg);
            self.last_load_error = Some(msg.to_owned());
        }
    }

    /// The sessions on the machine that admission must count besides this run's own: one read
    /// of the open sessions of open runs, then a liveness check per run (a crashed runner
    /// leaves its run open with a dead pid; its sessions count for nothing).
    fn machine_load(&self) -> Result<Load, RunError> {
        machine_load(self.store, &self.run_id)
    }

    /// Stops the newest session because memory is critically low: its task goes back to ready
    /// without counting an attempt, and claiming waits ([`admit::StepDownWait`]).
    fn step_down(&mut self, reason: &str, mem: Option<MemInfo>, log: &mut dyn FnMut(&str)) {
        let Some(s) = self.active.pop() else {
            return;
        };
        let (sid, task_id, key) = (s.id.clone(), s.task_id.clone(), s.task_key.clone());
        let available = mem.map(|m| m.available);
        self.observe_memory(&s, log);
        self.end_session(s, "stepped_down", "low memory", log);
        let now = Instant::now();
        let wait = self.step_down_wait.record(now, self.opts.step_down_wait);
        log(&format!(
            "low memory: stopped {key} ({} free); no new session for {} s",
            available.map_or_else(|| "unknown".to_owned(), human_size),
            wait.as_secs()
        ));
        self.report.step_downs.push(StepDownReport {
            session_id: sid,
            task_id,
            task_key: key,
            available,
            reason: reason.to_owned(),
        });
        // The reading predates the stop: decide nothing more on it.
        self.mem = None;
        self.mem_at = Some(Instant::now());
    }

    /// Folds an ending session's tree memory into [`SessionMem`] and persists it.
    fn observe_memory(&mut self, s: &Session, log: &mut dyn FnMut(&str)) {
        // A fixed `--session-mem` is the person's call: nothing is learned over it.
        if self.opts.session_mem.is_some() {
            return;
        }
        let Some(peak) = s.memory_bytes() else {
            return;
        };
        self.session_mem.observe(Some(peak));
        if let Err(e) = write_session_mem(self.store, self.session_mem) {
            log(&format!("could not save the session memory estimate: {e}"));
        }
    }

    fn start(
        &mut self,
        task_id: &str,
        batch_sharers: usize,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), RunError> {
        let Some(t) = self.svc.get_task(task_id).map_err(failed)? else {
            return Ok(());
        };
        let Some(executor) = route(
            t.executor,
            &self.svc.pauses(&self.board_id).map_err(failed)?,
        ) else {
            return Ok(());
        };
        let sid = uuid::Uuid::new_v4().to_string();
        let (task, wt) =
            match self
                .svc
                .start_task(task_id, &sid, Some("thrust-run"), &self.opts.cwd)
            {
                Ok(x) => x,
                Err(e) => {
                    log(&format!("cannot start task {task_id}: {e}"));
                    // One that is not ready any more was taken since the list was read, by a
                    // join of the merge queue or another session, and can become ready again.
                    let now = self.svc.get_task(task_id).map_err(failed)?;
                    if now.is_some_and(|t| t.status == TaskStatus::Ready) {
                        self.skip.insert(task_id.to_owned());
                    }
                    return Ok(());
                }
            };
        if route(
            task.executor,
            &self.svc.pauses(&self.board_id).map_err(failed)?,
        ) != Some(executor)
        {
            self.svc.release(&task.id, &sid).map_err(failed)?;
            return Ok(());
        }
        // Repo memory is a worker-context section of the spawn (`spawn::worker_sections`), so
        // `THRUST_CTX_OFF=memory` can switch it off and the manifest measures it.
        let verify = self.board().ok().and_then(|b| b.verify_argv());
        // The last checkpoint's work goes back into the clean worktree first, so the session
        // carries on from it. A read failure only leaves the section out.
        let previous = match recover::resume(&self.svc, &task, &wt.path) {
            Ok(Some(r)) => {
                if let Some(w) = &r.warning {
                    log(&format!("{}: {w}", task.key));
                } else if r.restored {
                    log(&format!(
                        "{}: restored checkpoint {} ({})",
                        task.key, r.checkpoint.ref_name, r.checkpoint.sha
                    ));
                }
                spawn::previous_attempt(&r.checkpoint, HANDOFF_CHARS, r.restored)
            }
            Ok(None) => String::new(),
            Err(e) => {
                log(&format!(
                    "{}: could not read its last checkpoint: {e}",
                    task.key
                ));
                String::new()
            }
        };
        let files = spawn::files_line(&thrust_git::Git::new(&wt.path));
        let clean_handoff = self
            .store
            .read(|c| {
                Ok(c.query_row(
            "SELECT handoff_json FROM run_sessions WHERE task_id=?1 ORDER BY rowid DESC LIMIT 1",
            [&task.id],|r|r.get::<_,Option<String>>(0)).optional()?.flatten())
            })
            .map_err(failed)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .and_then(|h| thrust_core::handoff::render(&h, HANDOFF_CHARS).ok())
            .map(|h| format!("## Previous attempt\n{h}"))
            .unwrap_or_default();
        let retried = self
            .svc
            .retried_block(&task.id)
            .map_err(failed)?
            .map(|why| {
                format!(
                    "An earlier session blocked this task: {}\nOther work has landed since and \
                     this branch now sits on top of it: check whether that still holds.",
                    quote_untrusted(&why)
                )
            })
            .unwrap_or_default();
        let context = [
            spawn::verify_line(verify.as_deref()),
            files,
            retried,
            previous,
            clean_handoff,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        let budget = task_budget(self.opts.session.timeout, &task, &self.priors);
        let turn_cap = limits::turn_cap(
            calibrated_high(&task, &self.priors),
            self.opts.session.turn_cap,
            u32::try_from(crate::hooks::stopcheck::MAX_CHECK_BLOCKS).unwrap_or(0),
        );
        let mut cfg = SessionConfig {
            timeout: budget,
            turn_cap,
            ..self.opts.session.clone()
        };
        // Share build jobs by the worker cap, or by the admitted batch and live sessions
        // for an uncapped run, so the first session leaves CPU time for the rest.
        if !cargo_env::is_set(&cfg.env, "CARGO_BUILD_JOBS") {
            let sharers = self.active.len().max(
                self.workers
                    .max()
                    .map_or(batch_sharers, |n| n.saturating_sub(1)),
            );
            let jobs = cargo_env::build_jobs(self.opts.machine.cpus, sharers);
            cfg.env
                .push(("CARGO_BUILD_JOBS".into(), jobs.to_string().into()));
        }
        // Incremental artifacts double a build's disk use (a full disk failed whole runs); a
        // session's warm dependencies are what stay warm. A value the run sets stays.
        if !cargo_env::is_set(&cfg.env, "CARGO_INCREMENTAL") {
            cfg.env.push(("CARGO_INCREMENTAL".into(), "0".into()));
        }
        let session = match spawn::worker_session(&cfg, &task, &wt.path, &sid, &context, executor) {
            Ok(s) => s,
            Err(e) => {
                // Not the task's fault: give it back and stop trying it in this run.
                let _ = self.svc.release(&task.id, &sid);
                self.skip.insert(task.id.clone());
                log(&format!(
                    "{}: cannot start {}: {e}",
                    task.key,
                    executor.name()
                ));
                self.report.sessions.push(SessionReport {
                    executor,
                    session_id: sid,
                    task_id: task.id,
                    task_key: task.key,
                    outcome: "SPAWN_ERROR".into(),
                    detail: e.to_string(),
                    warnings: Vec::new(),
                });
                return Ok(());
            }
        };
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                                               prompt_prefix_hash, executor)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        sid,
                        self.run_id,
                        task.id,
                        session.pid,
                        wt.path.display().to_string(),
                        iso(Clock::now()),
                        session.prefix_hash,
                        executor.name()
                    ],
                )?;
                Ok(())
            })
            .map_err(failed)?;
        log(&format!(
            "{}: session {sid} started in {} (budget {}s active, {}s wall){} with {}",
            task.key,
            wt.path.display(),
            session.budget.budget().as_secs(),
            session.budget.wall_cap().as_secs(),
            turn_cap.map_or_else(String::new, |n| format!(", turn cap {n}")),
            executor.name()
        ));
        if let Some(m) = &session.manifest {
            spawn::record_manifest(self.svc.store().path(), &task, &sid, m);
        }
        for w in &session.warnings {
            log(&format!("{}: {w}", task.key));
        }
        self.active.push(session);
        Ok(())
    }

    fn held(&self, s: &Session) -> Result<bool, RunError> {
        Ok(self
            .svc
            .get_task(&s.task_id)
            .map_err(failed)?
            .is_some_and(|t| {
                t.status == TaskStatus::Running && t.claimed_by.as_deref() == Some(s.id.as_str())
            }))
    }

    /// Ends `s` because the runner is stopping.
    fn stop_session(&mut self, s: Session, log: &mut dyn FnMut(&str)) {
        let key = s.task_key.clone();
        self.end_session(s, "stopped", "the runner stopped", log);
        log(&format!("{key}: stopped"));
    }

    /// Ends `s` on the runner's initiative: kill, checkpoint-reset (`reason` in the WIP
    /// commit), release (no interruption, no requeue counted), close the row with `outcome`.
    /// Best effort; the next start recovers whatever this misses.
    fn end_session(
        &mut self,
        mut s: Session,
        outcome: &str,
        reason: &str,
        log: &mut dyn FnMut(&str),
    ) {
        s.kill(KILL_WAIT);
        if self.held(&s).unwrap_or(false) {
            self.checkpoint(&s, reason, true, log);
            if let Err(e) = self.svc.release(&s.task_id, &s.id) {
                log(&format!("{}: could not release: {e}", s.task_key));
            }
        }
        let _ = self.store.write(|tx| {
            tx.execute(
                "UPDATE run_sessions SET ended_at = ?2, outcome = ?3 WHERE id = ?1",
                params![s.id, iso(Clock::now()), outcome],
            )?;
            Ok(())
        });
        self.report.sessions.push(SessionReport {
            executor: s.executor,
            session_id: s.id.clone(),
            task_id: s.task_id.clone(),
            task_key: s.task_key.clone(),
            outcome: outcome.into(),
            detail: String::new(),
            warnings: warning_reports(&s),
        });
    }

    /// Checkpoints `s`'s worktree ([`recover::checkpoint`]); a failure is logged.
    fn checkpoint(&self, s: &Session, reason: &str, reset: bool, log: &mut dyn FnMut(&str)) {
        let task = match self.svc.get_task(&s.task_id) {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(e) => {
                log(&format!("{}: could not checkpoint: {e}", s.task_key));
                return;
            }
        };
        let tally = s
            .last_tally()
            .map(|t| format!("tests: {} passed, {} failed", t.passed, t.failed));
        let why = match tally {
            Some(t) => format!("{reason}; {t}"),
            None => reason.to_owned(),
        };
        match recover::checkpoint(
            &self.svc,
            &task,
            &s.worktree,
            &s.id,
            &why,
            s.last_text(),
            reset,
        ) {
            Ok(Some(c)) => log(&format!(
                "{}: checkpoint {} ({})",
                s.task_key, c.ref_name, c.sha
            )),
            Ok(None) if matches!(reason, "usage handoff" | "plan limit") => {
                // Clean worktrees have no checkpoint commit. Keep the same bounded
                // handoff format without fabricating a Git ref.
                let handoff = thrust_core::handoff::Handoff {
                    status: "paused_usage".into(),
                    stopped_because: why,
                    notes: s.last_text().map(str::to_owned),
                    ..Default::default()
                };
                if let Err(e) = self.store.write(|tx| {
                    tx.execute(
                        "UPDATE run_sessions SET handoff_json=?2 WHERE id=?1",
                        params![
                            s.id,
                            serde_json::to_string(&handoff).expect("handoff serializes")
                        ],
                    )?;
                    Ok(())
                }) {
                    log(&format!("{}: cannot save handoff: {e}", s.task_key));
                }
            }
            Ok(None) => {}
            Err(e) => log(&format!("{}: {e}", s.task_key)),
        }
    }

    /// Where `s`'s task stands now that the session has ended.
    fn claim(&self, s: &Session) -> Result<Claim, RunError> {
        if self.held(s)? {
            return Ok(Claim::Held);
        }
        if recover::released_by(self.store, &s.task_id, &s.id).map_err(RunError::Failed)? {
            return Ok(Claim::Released);
        }
        Ok(Claim::Gone)
    }

    /// A session ended well but its task is still its own: it never ran `task done`. One that
    /// changed nothing blocks the task; one that made progress gets [`MAX_NOT_DONE_RESPAWNS`]
    /// more sessions before the same block. Returns the outcome and its detail.
    fn not_done(
        &mut self,
        s: &Session,
        claim: Claim,
        log: &mut dyn FnMut(&str),
    ) -> Result<(String, String), RunError> {
        let said = quote_untrusted(s.last_text().unwrap_or("(no text)"));
        if !s.made_progress() {
            let reason = format!(
                "{NO_PROGRESS}: session {} ended without task done and changed nothing in {} \
                 (HEAD and status as it started); its last text: {said}",
                s.id,
                s.worktree.display()
            );
            self.block_and_tell(s, &reason, log)?;
            return Ok((NO_PROGRESS.to_owned(), reason));
        }
        let earlier =
            recover::outcomes(self.store, &s.task_id, NOT_DONE).map_err(RunError::Failed)?;
        if earlier >= MAX_NOT_DONE_RESPAWNS {
            let reason = format!(
                "{NOT_DONE}: {} sessions changed {} but ended without task done; the last one's \
                 last text: {said}",
                earlier + 1,
                s.worktree.display()
            );
            self.block_and_tell(s, &reason, log)?;
            return Ok((NOT_DONE.to_owned(), reason));
        }
        if claim == Claim::Held {
            self.svc.release(&s.task_id, &s.id).map_err(failed)?;
        }
        Ok((
            NOT_DONE.to_owned(),
            "changed the worktree but ended without task done; one more session continues it"
                .to_owned(),
        ))
    }

    /// Blocks `s`'s task with `reason` and tells the board's planner (everyone when the board
    /// has no recorded creator). The message is best effort; the block is not.
    fn block_and_tell(
        &self,
        s: &Session,
        reason: &str,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), RunError> {
        self.svc.block(&s.task_id, reason).map_err(failed)?;
        let planner = self.board()?.created_by_session;
        let body = format!("task {} ({}) blocked: {reason}", s.task_key, s.task_id);
        if let Err(e) = self
            .svc
            .send(&self.board_id, &s.id, planner.as_deref(), &body)
        {
            log(&format!(
                "{}: could not message the planner: {e}",
                s.task_key
            ));
        }
        Ok(())
    }

    fn finish(&mut self, s: Session, end: End, log: &mut dyn FnMut(&str)) -> Result<(), RunError> {
        self.observe_memory(&s, log);
        // A headless session's SessionEnd hook releases what it still holds, so a task that
        // session put back to ready is as much its own as one it still holds.
        let claim = self.claim(&s)?;
        let failed_with = |c: &str| matches!(&end, End::Failed { code, .. } if code == c);
        let relaunch = claim != Claim::Gone
            && failed_with(claude::FailCode::CliError.as_str())
            && !s.model_output()
            && !s.billing_abort()
            && recover::outcomes(self.store, &s.task_id, LAUNCH_FAILED)
                .map_err(RunError::Failed)?
                < MAX_LAUNCH_RELAUNCHES;
        let timed_out = failed_with("TIMEOUT");
        let extend = claim != Claim::Gone
            && (failed_with(claude::FailCode::MaxTurns.as_str()) || timed_out)
            && s.turn_progress()
            && recover::outcomes(self.store, &s.task_id, TURNS_EXTENDED)
                .map_err(RunError::Failed)?
                + recover::outcomes(self.store, &s.task_id, CONTINUED).map_err(RunError::Failed)?
                == 0;
        let winding_down = self
            .svc
            .pauses(&self.board_id)
            .map_err(failed)?
            .iter()
            .any(|p| p.provider == s.executor);
        let (outcome, detail, requeues) = match &end {
            End::Done if winding_down && claim != Claim::Gone => {
                self.checkpoint(&s, "usage handoff", true, log);
                if claim == Claim::Held {
                    self.svc.release(&s.task_id, &s.id).map_err(failed)?;
                }
                ("USAGE_HANDOFF".to_owned(), "paused for usage".to_owned(), 0)
            }
            // Not the task's doing: back to ready without counting an attempt.
            End::Failed { detail, .. } if relaunch => {
                if claim == Claim::Held {
                    self.svc.release(&s.task_id, &s.id).map_err(failed)?;
                }
                log(&format!(
                    "{}: the session died before any model output; relaunching it",
                    s.task_key
                ));
                (LAUNCH_FAILED.to_owned(), detail.clone(), 0)
            }
            End::Failed { .. } if extend => {
                if claim == Claim::Held {
                    self.svc.release(&s.task_id, &s.id).map_err(failed)?;
                }
                let why = if s.tally_progress() {
                    "a better test tally"
                } else {
                    "new commits"
                };
                if timed_out {
                    (
                        CONTINUED.to_owned(),
                        format!(
                            "timed out while making progress ({why}); one more session \
                             continues it"
                        ),
                        0,
                    )
                } else {
                    (
                        TURNS_EXTENDED.to_owned(),
                        format!(
                            "ran out of turns while making progress ({why}); the turn cap is \
                             extended once with one more session"
                        ),
                        0,
                    )
                }
            }
            End::Done if claim == Claim::Gone => {
                if self.svc.blocked_by(&s.task_id, &s.id).map_err(failed)? {
                    self.blocked.push((s.task_id.clone(), s.task_key.clone()));
                }
                ("done".to_owned(), String::new(), 0)
            }
            End::Done
                if self.opts.continuation
                    && recover::knee_restarted(self.store, &s.id).map_err(RunError::Failed)? =>
            {
                if claim == Claim::Held {
                    self.svc.release(&s.task_id, &s.id).map_err(failed)?;
                }
                (
                    RESTARTED.to_owned(),
                    "wound down at the context knee; a fresh session continues from its handoff"
                        .to_owned(),
                    0,
                )
            }
            End::Done => {
                let (outcome, detail) = self.not_done(&s, claim, log)?;
                (outcome, detail, 0)
            }
            // The task may have been taken away mid-session (blocked, cancelled by a person):
            // then its worktree, its counter and the board are not this session's to touch.
            End::PlanLimit(l) if claim == Claim::Gone => {
                ("PLAN_LIMIT".to_owned(), l.message.clone(), 0)
            }
            End::PlanLimit(l) => {
                self.checkpoint(&s, "plan limit", true, log);
                let total = recover::plan_limit_requeues(self.store, &s.task_id)
                    .map_err(RunError::Failed)?
                    + 1;
                if total > MAX_PLAN_LIMIT_REQUEUES {
                    self.svc
                        .block(
                            &s.task_id,
                            &format!(
                                "plan_limit_misread: requeued for a plan limit {total} times ({})",
                                l.message
                            ),
                        )
                        .map_err(failed)?;
                } else {
                    if claim == Claim::Held {
                        self.svc.release(&s.task_id, &s.id).map_err(failed)?;
                    }
                    let until = pause_until(l, Clock::now());
                    let auth = [
                        "failed to authenticate",
                        "claude auth login",
                        "please run /login",
                        "codex login",
                    ]
                    .iter()
                    .any(|p| l.message.to_lowercase().contains(p));
                    let reason = if auth { "auth" } else { "usage_limit" };
                    self.pause_executor(s.executor, until, reason, log)?;
                    log(&format!(
                        "{}: {reason} paused until {}",
                        s.executor.name(),
                        iso(until)
                    ));
                }
                ("PLAN_LIMIT".to_owned(), l.message.clone(), 1)
            }
            End::Failed { code, detail } => {
                if claim != Claim::Gone {
                    self.svc
                        .block(&s.task_id, &format!("{code}: {detail}"))
                        .map_err(failed)?;
                }
                if s.billing_abort() {
                    // Every session of this run would bill the same way.
                    self.stop_claiming = true;
                    self.report.aborted = Some(detail.clone());
                }
                (code.clone(), detail.clone(), 0)
            }
        };
        // A session that leaves its task unlanded (blocked, or back to ready for another
        // session) keeps its leftovers in place but saved and viewable, with a handoff for the
        // next attempt. Plan limits were checkpointed (and reset) above.
        let saved = matches!(
            outcome.as_str(),
            "done" | "PLAN_LIMIT" | "USAGE_HANDOFF" | LAUNCH_FAILED
        );
        if claim != Claim::Gone && !saved {
            self.checkpoint(&s, &outcome, false, log);
        }
        let now = iso(Clock::now());
        self.store
            .write(|tx| {
                tx.execute(
                    "UPDATE run_sessions SET ended_at = ?2, outcome = ?3,
                            plan_limit_requeues = plan_limit_requeues + ?4 WHERE id = ?1",
                    params![s.id, now, outcome, requeues],
                )?;
                Ok(())
            })
            .map_err(failed)?;
        log(&format!("{}: {outcome} {detail}", s.task_key));
        self.report.sessions.push(SessionReport {
            executor: s.executor,
            session_id: s.id.clone(),
            task_id: s.task_id.clone(),
            task_key: s.task_key.clone(),
            outcome,
            detail,
            warnings: warning_reports(&s),
        });
        Ok(())
    }
}

// ---- CLI

// `eprintln!`/`println!` panic when the write fails: a terminal gone after SIGHUP (EIO) or a
// reader that went away (EPIPE). A panic would end the runner before it stops its sessions,
// so the CLI's output ignores write errors.
macro_rules! say_err {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($t)*);
    }};
}
macro_rules! say_out {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout().lock(), $($t)*);
    }};
}

/// `30m`, `90s`, `2h`, `500ms`, or bare seconds.
pub fn parse_timeout(s: &str) -> Option<Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    if n == 0 {
        return None;
    }
    match unit {
        "" | "s" => Some(Duration::from_secs(n)),
        "ms" => Some(Duration::from_millis(n)),
        "m" => Some(Duration::from_secs(n.checked_mul(60)?)),
        "h" => Some(Duration::from_secs(n.checked_mul(3600)?)),
        _ => None,
    }
}

/// Routes SIGINT, SIGTERM and SIGHUP (Windows: console control events) to a clean stop; a
/// second one exits at once. A signal already ignored stays ignored. Returns the handlers that
/// could not be installed.
fn install_stop_handlers() -> Vec<String> {
    #[allow(unused_mut)]
    let mut failed = Vec::new();
    #[cfg(unix)]
    {
        extern "C" fn on_signal(_: libc::c_int) {
            if SIGNALLED.swap(true, Ordering::SeqCst) {
                // A second signal: the person wants out now.
                // SAFETY: _exit is async-signal-safe.
                unsafe { libc::_exit(130) };
            }
        }
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only touches an atomic and _exit, both async-signal-safe.
            let prev = unsafe { libc::signal(sig, handler) };
            if prev == libc::SIG_IGN {
                // Ignored by whoever started us (nohup, `trap '' HUP`): keep it ignored.
                // SAFETY: as above.
                unsafe { libc::signal(sig, libc::SIG_IGN) };
            } else if prev == libc::SIG_ERR {
                failed.push(sig.to_string());
            }
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
        };
        unsafe extern "system" fn on_ctrl(kind: u32) -> windows_sys::core::BOOL {
            let again = SIGNALLED.swap(true, Ordering::SeqCst);
            let interrupt = kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT;
            if again && interrupt {
                // A second Ctrl-C: let the default handler end the process (the Job Objects
                // end the sessions).
                return 0;
            }
            if !interrupt {
                // Close, logoff, shutdown: the process ends when this returns, so give the run
                // a moment to release its tasks (the Job Objects kill the sessions regardless).
                let deadline = Instant::now() + Duration::from_secs(4);
                while !CLEANED_UP.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            1
        }
        // SAFETY: registers a 'static handler; it runs on its own thread and touches atomics.
        if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
            failed.push("console control".into());
        }
    }
    failed
}

const USAGE: &str = concat!(
    "usage: thrust run --board <id> [--workers N|auto|auto:N|unlimited] [--reserve <size>]",
    " [--session-mem <size>] [--turn-cap N] [--timeout 30m] [--mode default|overnight|thrifty|turbo]",
    " [--adaptive-route off|shadow|on] [--route-token-budget <tokens>]",
    " [--on-usage-limit ask|switch|wait] [--json]",
);

/// How long a session may run when neither `--timeout` nor `rails.timeout` says.
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The `thrust run` flags that beat a value in `.thrust/settings.json`; `None` was not given.
struct RunFlags {
    mode: Option<ExecMode>,
    workers: Option<Workers>,
    turn_cap: Option<u32>,
    timeout: Option<Duration>,
    adaptive_route: Option<adaptive::Mode>,
}

/// Fills `opts` from the flags, else the main worktree's `.thrust/settings.json`, else the
/// execution mode's preset ([`ExecMode::Default`] when none is named) and the built-in values.
/// Returns the log line naming what the mode decided. A setting the run would use but cannot
/// read refuses it; one a flag replaces is not looked at.
fn apply_settings(opts: &mut RunOptions, flags: &RunFlags) -> Result<String, String> {
    use crate::service::settings::{ADAPTIVE_ROUTE, RepoSettings};
    let s = RepoSettings::of_repo(&opts.cwd)?;
    let mode = match flags.mode {
        Some(m) => m,
        None => s.run_mode()?.unwrap_or(ExecMode::Default),
    };
    let workers = match flags.workers {
        Some(w) => Some((w, mode::Source::Flag)),
        None => s.workers()?.map(|w| (w, mode::Source::Settings)),
    };
    opts.session.turn_cap = match flags.turn_cap {
        Some(n) => Some(n),
        None => s.turn_cap()?,
    };
    opts.session.timeout = match flags.timeout {
        Some(d) => d,
        None => s.timeout()?.unwrap_or(DEFAULT_TIMEOUT),
    };
    opts.adaptive_route = match flags.adaptive_route {
        Some(m) => m,
        None => s.experiment(ADAPTIVE_ROUTE)?.unwrap_or(adaptive::Mode::Off),
    };
    s.check_other_experiments(|k| std::env::var(k).ok())?;
    let r = mode::resolve(
        mode,
        &mode::Explicit {
            workers,
            continuation: recover::continuation_env(),
        },
    );
    opts.workers = r.workers;
    opts.continuation = r.continuation;
    Ok(r.to_string())
}

/// `usage.onLimit` in the repo's `.thrust/settings.json`; `ask` when the file, the key or valid
/// JSON is missing.
pub fn standing_policy(root: &Path) -> OnLimit {
    crate::service::settings::read_text(root)
        .and_then(|t| serde_json::from_str::<thrust_core::setup::Settings>(&t).ok())
        .map_or(OnLimit::Ask, |s| s.usage.on_limit)
}

/// `thrust run ...`: exit 0 when the run ends, 1 when it is refused or aborted, 2 on usage.
pub fn cli(argv: &[String]) -> i32 {
    let mut board = None;
    let mut workers = None;
    let mut mode = None;
    let mut reserve = None;
    let mut session_mem = None;
    let mut turn_cap = None;
    let mut timeout = None;
    let mut json = false;
    let mut on_limit = None;
    let mut adaptive_route = None;
    let mut route_token_budget = None;
    let usage = |m: &str| {
        say_err!("thrust run: {m}\n{USAGE}");
        2
    };
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--board" => board = it.next().cloned(),
            "--workers" => match Workers::parse(it.next().map_or("", String::as_str)) {
                Ok(w) => workers = Some(w),
                Err(e) => return usage(&e),
            },
            "--mode" => match ExecMode::parse(it.next().map_or("", String::as_str)) {
                Ok(m) => mode = Some(m),
                Err(e) => return usage(&format!("--mode: {e}")),
            },
            "--reserve" => match admit::parse_size(it.next().map_or("", String::as_str)) {
                Ok(n) => reserve = Some(n),
                Err(e) => return usage(&e),
            },
            "--session-mem" => match admit::parse_size(it.next().map_or("", String::as_str)) {
                Ok(n) => session_mem = Some(n),
                Err(e) => return usage(&e),
            },
            "--turn-cap" => match it.next().and_then(|v| v.parse::<u32>().ok()) {
                Some(n) if n > 0 => turn_cap = Some(n),
                _ => return usage("--turn-cap needs a positive number"),
            },
            "--timeout" => match it.next().and_then(|v| parse_timeout(v)) {
                Some(d) => timeout = Some(d),
                None => return usage("--timeout needs a duration like 30m"),
            },
            "--on-usage-limit" => match it.next().and_then(|v| OnLimit::parse(v)) {
                Some(p) => on_limit = Some(p),
                None => return usage("--on-usage-limit must be ask, switch or wait"),
            },
            "--adaptive-route" => match it.next().and_then(|v| adaptive::Mode::parse(v)) {
                Some(mode) => adaptive_route = Some(mode),
                None => return usage("--adaptive-route needs off, shadow or on"),
            },
            "--route-token-budget" => match it.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(n) if n > 0 => route_token_budget = Some(n),
                _ => return usage("--route-token-budget needs a positive integer"),
            },
            "--json" => json = true,
            other => return usage(&format!("unknown argument {other}")),
        }
    }
    let reserve = match reserve {
        Some(n) => n,
        None => match std::env::var(RESERVE_ENV) {
            Ok(v) if !v.trim().is_empty() => match admit::parse_size(&v) {
                Ok(n) => n,
                Err(e) => return usage(&format!("{RESERVE_ENV}: {e}")),
            },
            _ => admit::DEFAULT_RESERVE,
        },
    };
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    };
    let db = crate::cli::db_path();
    if !db.exists() {
        say_err!("thrust run: no board database at {}", db.display());
        return 1;
    }
    let mut store = match Store::open(&db, OpenMode::ReadWrite) {
        Ok(s) => s,
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    };
    clock::install(&mut store);
    let repo = thrust_git::repo_key(&cwd).ok().flatten();
    let fold_case = repo
        .as_ref()
        .map_or(cfg!(any(windows, target_os = "macos")), |r| r.fold_case);
    let board = match board {
        Some(b) => b,
        None => {
            let Some(r) = &repo else {
                return usage("--board is required outside a repository");
            };
            match Service::new(&store, fold_case).resolve_board(&r.key, None) {
                Ok(b) => b.id,
                Err(e) => {
                    say_err!("thrust run: {e}");
                    return 1;
                }
            }
        }
    };
    let claude: OsString = std::env::var_os("THRUST_CLAUDE_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "claude".into());
    let thrust = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("thrust"));
    let mut opts = RunOptions::new(
        board,
        SessionConfig {
            claude,
            thrust,
            db,
            turn_cap: None,
            timeout: DEFAULT_TIMEOUT,
            env: Vec::new(),
        },
        cwd,
    );
    opts.reserve = reserve;
    opts.session_mem = session_mem;
    opts.route_token_budget = route_token_budget;
    let flags = RunFlags {
        mode,
        workers,
        turn_cap,
        timeout,
        adaptive_route,
    };
    match apply_settings(&mut opts, &flags) {
        Ok(line) => say_err!("thrust run: {line}"),
        Err(e) => {
            say_err!("thrust run: {e}");
            return 1;
        }
    }
    if route_token_budget.is_some() && opts.adaptive_route == adaptive::Mode::Off {
        return usage("--route-token-budget requires --adaptive-route shadow or on");
    }
    // A standing answer is the person's: a worker session may neither give nor inherit one.
    let worker = ["THRUST_HEADLESS", "THRUST_SESSION"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    opts.on_limit = match on_limit {
        Some(_) if worker => {
            return usage("only a user can set --on-usage-limit");
        }
        Some(p) => p,
        None if worker => OnLimit::Ask,
        None => repo
            .as_ref()
            .map_or(OnLimit::Ask, |r| standing_policy(&r.toplevel)),
    };
    let mut log = |line: &str| say_err!("thrust run: {line}");
    for h in install_stop_handlers() {
        log(&format!(
            "could not install the {h} handler; that signal ends the run uncleanly"
        ));
    }
    match run(&store, fold_case, opts, &mut log) {
        Ok(rep) => {
            if json {
                say_out!("{}", serde_json::to_string(&rep).unwrap_or_default());
            } else {
                say_out!(
                    "run {}: {} session(s), {}{}{}",
                    rep.run_id,
                    rep.sessions.len(),
                    rep.workers_max.map_or_else(
                        || "unlimited workers".to_owned(),
                        |n| format!("up to {n} at once")
                    ),
                    match rep.step_downs.len() {
                        0 => String::new(),
                        n => format!(", {n} low-memory step-down(s)"),
                    },
                    rep.aborted
                        .as_deref()
                        .map(|a| format!("; aborted: {a}"))
                        .unwrap_or_default()
                );
            }
            i32::from(rep.aborted.is_some())
        }
        // Refused (another runner, a board it cannot run, the wrong repository) is 1, like an
        // abort; 2 is only for usage errors, reported above.
        Err(e) => {
            say_err!("thrust run: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use limits::{LimitScope, LimitSource};

    #[cfg(unix)]
    #[test]
    fn the_awake_helper_lives_only_while_on() {
        let mut k = KeepAwake::default();
        k.set(true);
        // Best effort: a machine without the helper has nothing to check.
        let Some(pid) = k.helper.as_ref().map(|c| c.id()) else {
            return;
        };
        k.set(true);
        assert_eq!(k.helper.as_ref().map(|c| c.id()), Some(pid), "one helper");
        k.set(false);
        assert!(k.helper.is_none() && !crate::proc::pid_alive(pid));
        k.set(true);
        let pid = k.helper.as_ref().map(|c| c.id()).unwrap();
        drop(k);
        assert!(!crate::proc::pid_alive(pid));
    }

    #[test]
    fn rails_reach_the_session_and_flags_beat_them() {
        let dir = tempfile::tempdir().unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(ok.success());
        std::fs::create_dir_all(dir.path().join(".thrust")).unwrap();
        std::fs::write(
            dir.path().join(crate::service::setup::SETTINGS_FILE),
            r#"{"rails":{"turnCap":40,"timeout":"1h"}}"#,
        )
        .unwrap();
        let caps = |flags: RunFlags| {
            let session = SessionConfig {
                claude: "claude".into(),
                thrust: PathBuf::from("thrust"),
                db: PathBuf::from("board.sqlite"),
                turn_cap: None,
                timeout: DEFAULT_TIMEOUT,
                env: Vec::new(),
            };
            let mut opts = RunOptions::new("b".into(), session, dir.path().to_path_buf());
            apply_settings(&mut opts, &flags).unwrap();
            (opts.session.turn_cap, opts.session.timeout)
        };
        let none = || RunFlags {
            mode: None,
            workers: None,
            turn_cap: None,
            timeout: None,
            adaptive_route: None,
        };
        assert_eq!(caps(none()), (Some(40), Duration::from_secs(3600)));
        let flags = RunFlags {
            turn_cap: Some(7),
            timeout: Some(Duration::from_secs(60)),
            ..none()
        };
        assert_eq!(caps(flags), (Some(7), Duration::from_secs(60)));
    }

    #[test]
    fn the_standing_policy_comes_from_settings_else_ask() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(standing_policy(dir.path()), OnLimit::Ask, "no file");
        std::fs::create_dir_all(dir.path().join(".thrust")).unwrap();
        let file = dir.path().join(crate::service::setup::SETTINGS_FILE);
        for (text, want) in [
            (r#"{"usage":{"onLimit":"switch"}}"#, OnLimit::Switch),
            (r#"{"version":1,"usage":{"onLimit":"wait"}}"#, OnLimit::Wait),
            (r#"{"version":1}"#, OnLimit::Ask),
            (r#"{"usage":{"onLimit":"always"}}"#, OnLimit::Ask),
            ("not json", OnLimit::Ask),
            ("\u{feff}{\"usage\":{\"onLimit\":\"wait\"}}", OnLimit::Wait),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(standing_policy(dir.path()), want, "{text}");
        }
    }

    fn limit(reset_at: Option<Timestamp>) -> PlanLimit {
        PlanLimit {
            reset_at,
            scope: LimitScope::Provider,
            source: LimitSource::Claude,
            message: "x".into(),
        }
    }

    #[test]
    fn pause_is_capped_at_8_days_and_never_in_the_past() {
        let now: Timestamp = "2026-12-01T00:00:00Z".parse().unwrap();
        let far = now + SignedDuration::from_hours(24 * 30);
        assert_eq!(pause_until(&limit(Some(far)), now), now + MAX_PAUSE);
        let soon = now + SignedDuration::from_mins(90);
        assert_eq!(pause_until(&limit(Some(soon)), now), soon);
        let past = now - SignedDuration::from_hours(1);
        assert_eq!(pause_until(&limit(Some(past)), now), now);
        assert_eq!(
            pause_until(&limit(None), now),
            now + GENERIC_RATE_LIMIT_BACKOFF
        );
    }

    #[test]
    fn timeouts_parse() {
        assert_eq!(parse_timeout("30m"), Some(Duration::from_secs(1800)));
        assert_eq!(parse_timeout("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_timeout("90"), Some(Duration::from_secs(90)));
        assert_eq!(parse_timeout("1500ms"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_timeout("0"), None);
        assert_eq!(parse_timeout("5x"), None);
    }

    #[test]
    fn settings_route_every_hook_to_thrust() {
        let wt = Path::new("/home/u/repo/.thrust/worktrees/a");
        let v = spawn::settings_json(Path::new(r"C:\bin\thrust.exe"), wt);
        let cmd = v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(cmd, "\"C:/bin/thrust.exe\" hook PreToolUse");
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "");
        assert!(v["hooks"]["Stop"].is_array());
        assert_eq!(v["autoMemoryEnabled"], false);
        // Every ancestor's CLAUDE.md, never the worktree's own.
        let ex: Vec<&str> = v["claudeMdExcludes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        for want in [
            "/home/u/repo/.thrust/worktrees/CLAUDE.md",
            "/home/u/repo/CLAUDE.md",
            "/home/u/.claude/CLAUDE.md",
            "/home/u/CLAUDE.local.md",
        ] {
            assert!(ex.contains(&want), "{want}: {ex:?}");
        }
        assert!(
            !ex.iter()
                .any(|x| x.starts_with("/home/u/repo/.thrust/worktrees/a/"))
        );
    }
}

//! `thrust merge run`: drains the queue one item at a time, FIFO, under the merge lock, following
//! spec §5 steps 1-8 exactly. Limits: the compare-and-swap is retried 2 times (then `stale`), a
//! chain gets 2 fix generations (then `held`), and base results are cached per target SHA.
//! A red gate whose output shows build infrastructure (see [`super::classify`]; a timeout is
//! one), is retried up to [`INFRA_RETRIES`] times, each after a growing backoff, with the child's
//! CARGO_TARGET_DIR moved off the shared dir; failing that way every time holds the item as
//! `infra:`, never a fix task. A gate that could not start (missing program, signal) gets one
//! retry. Under [`DrainOptions::disk`]'s free-disk threshold the drain starts no item. A fix that
//! fails with the same signature as the failure it was made for ends its chain.
//! A fix for an owned red gets the failing test files in its scope. The runner beats the lock's
//! heartbeat around every verify, so a trigger can tell a stalled runner (see [`super::lock`]).
//! With `merge.batch` of 2 or more and automatic approval, queued items are verified together
//! ([`batch`]): rebased and checked against the holds one by one, merged in order onto an
//! integration branch, verified once, and landed together on green; a red is bisected to its
//! culprit, which goes through the gate alone.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use thrust_core::outcome::Outcome;
use thrust_core::plan::PlannedTask;
use thrust_core::reeval::Trigger;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, worktree};
use thrust_store::{Conn, EventType, Tx};

use super::advance::{AdvanceError, Advanced, advance};
use super::classify::{
    Infra, Verdict, classify, failing_test_files, format_diff_files, format_only, signature,
};
use super::gate::{GateCx, GateOutcome, RUNNER_SESSION, tail_chars};
use super::holds::{self, HOLD_OK};
use super::lock::{self, LockState, MergeLock};
use super::pool;
use super::prefetch;
use super::queue::{self, fix_reason};
use super::recover::{Recovered, recover_running};
use super::{
    APPROVED, ItemState, MergeItem, WORKTREES_DIR, branch_sha, commit_of, conflict, current_branch,
    ensure_excluded, git_err, is_thrust_branch, main_worktree, paused_at, recorded_base, run_ident,
    set_paused, target_still_at, unmerged_paths,
};
use crate::proc::{
    DiskGuard, EXIT_CANCELLED, EXIT_TIMEOUT, EnvPolicy, RunResult, RunSpec, build_volume,
    run_bounded_until,
};
use crate::runner::claude::tier_up;
use crate::service::scope::main_checkout;
use crate::service::verifier::{self, Verifier};
use crate::service::{
    Board, BoardMode, DEFAULT_VERIFY_TIMEOUT, Result, Service, StatusOpts, Task, TaskPatch,
    VERIFY_OUTPUT_CAP, list_tasks, must_board, must_task, outcome,
};

mod batch;
pub(crate) mod fixes;
pub mod merged;
mod priority;
pub(crate) use batch::configured as configured_batch;

/// CAS (and branch-moved) retries after the first try.
pub const CAS_RETRIES: u32 = 2;
/// Fix tasks a chain may get before a person has to look.
pub const FIX_GENERATIONS: u32 = 2;
/// The most `ui set --fix-limit` allows.
pub const MAX_FIX_LIMIT: u32 = 3;
/// A fix task's note, at most.
pub const FIX_NOTE_CAP: usize = 2000;
/// Retries of a gate that failed on build infrastructure, per item, before it is held.
pub const INFRA_RETRIES: u32 = 2;
/// The wait before the first infra retry; each later retry waits twice as long.
pub const INFRA_BACKOFF: Duration = Duration::from_secs(15);
/// The landed note of an item that was green only on an infra retry.
const INFRA_GREEN_NOTE: &str = "infra: green on the retry (in a clean target dir, or the same one after a timeout) after a build-infrastructure or environment failure";
/// The subject of thrust's conflict-staging commit; recovery recognizes it.
pub const STAGE_SUBJECT: &str = "thrust: stage merge conflict";
/// How often an idle drain looks at the queue while a shadow verifier is still running.
const VERIFIER_POLL: Duration = Duration::from_millis(250);

pub type VerifyFn<'a> = Box<dyn FnMut(&[String], &Path) -> RunResult + 'a>;
/// One verify with these variables set on top of the env, ended once the flag is set.
pub type EnvVerifyFn<'a> =
    Box<dyn FnMut(&[String], &Path, &[(OsString, OsString)], &AtomicBool) -> RunResult + 'a>;
/// The variable the infra retry moves off a shared target dir.
pub const TARGET_DIR_ENV: &str = "CARGO_TARGET_DIR";
/// Called after a green gate with the item and the gated SHA.
pub type AfterGate<'a> = Box<dyn FnMut(&MergeItem, &str) + 'a>;

pub struct DrainOptions<'a> {
    /// Only this board's items; all boards when `None`.
    pub board: Option<String>,
    /// Exit once the queue is empty (the hook trigger); otherwise keep polling while any
    /// worktree-mode board is open.
    pub once: bool,
    /// Runs one verify: the real bounded executor unless a test stands in.
    pub verify: VerifyFn<'a>,
    /// Runs one verify of the infra retry, with CARGO_TARGET_DIR set (and `stop` as its cancel
    /// flag): the real bounded executor unless a test stands in.
    pub verify_env: EnvVerifyFn<'a>,
    /// Called after each green gate with the item and the gated SHA (tests).
    pub after_gate: Option<AfterGate<'a>>,
    /// A step to fail on purpose (tests): `stage_commit`.
    pub fail_at: Option<String>,
    pub poll: Duration,
    /// Set by the caller to stop: the drain ends before its next item (`thrust run` stopping).
    pub stop: Option<Arc<AtomicBool>>,
    /// Verify the item queued behind the one merging ahead of time ([`super::prefetch`]). Off
    /// unless a caller turns it on: it runs the real verify, whatever `verify` stands in for.
    pub prefetch: bool,
    /// The wait before the first infra retry, doubled for each later one ([`INFRA_BACKOFF`]).
    pub infra_backoff: Duration,
    /// Free disk on the build volume: under its threshold no item starts and the drain ends,
    /// leaving the queue as it is (`THRUST_MIN_FREE_DISK_GB`).
    pub disk: DiskGuard,
    /// The most items one verify covers; `None` reads `merge.batch` of the repo's
    /// `.thrust/settings.json`. `Some(1)` gates every item alone.
    pub batch: Option<usize>,
    /// Gates the items of a board a person paused too (`merge run --force`). Only a person at
    /// the terminal sets it: the automatic drains (the hook trigger, `thrust run`) leave a paused
    /// board's items queued until `board resume`.
    pub force: bool,
    /// The shadow verifier ([`crate::service::verifier`]) to run for each gated item whatever the
    /// environment and settings say (tests); `None` reads `THRUST_VERIFIER` and the repo's
    /// `verifier.mode`, and runs nothing when they are not set.
    pub verifier: Option<Verifier>,
}

impl DrainOptions<'_> {
    pub fn new(once: bool) -> Self {
        DrainOptions {
            board: None,
            once,
            verify: Box::new(|argv, cwd| real_verify(argv, cwd, DEFAULT_VERIFY_TIMEOUT)),
            verify_env: Box::new(|argv, cwd, env, cancel| {
                real_verify_env(argv, cwd, env, DEFAULT_VERIFY_TIMEOUT, cancel)
            }),
            after_gate: None,
            fail_at: test_fault(),
            poll: Duration::from_secs(3),
            stop: None,
            prefetch: false,
            infra_backoff: INFRA_BACKOFF,
            disk: DiskGuard::live(),
            batch: None,
            force: false,
            verifier: None,
        }
    }
}

/// `THRUST_TEST_FAIL`, only in test builds.
fn test_fault() -> Option<String> {
    #[cfg(any(test, feature = "test-clock"))]
    if let Some(v) = std::env::var("THRUST_TEST_FAIL")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return Some(v);
    }
    None
}

/// The executor `task verify` uses: bounded, billing env stripped.
pub fn real_verify(argv: &[String], cwd: &Path, timeout: Duration) -> RunResult {
    real_verify_until(argv, cwd, timeout, &AtomicBool::new(false))
}

/// [`real_verify`] that kills the verify tree once `cancel` is set (exit `EXIT_CANCELLED`).
pub fn real_verify_until(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    cancel: &AtomicBool,
) -> RunResult {
    verify_with(
        argv,
        cwd,
        EnvPolicy::StripBilling.with_overrides(Vec::new(), runner_only_env()),
        timeout,
        cancel,
    )
}

/// What a detached runner has in its env for itself only: a verify that takes a merge lock of
/// its own (a test suite) must not look like a runner the trigger may kill.
fn runner_only_env() -> Vec<OsString> {
    vec![lock::DETACHED_ENV.into()]
}

/// [`real_verify_until`] with `env` set on top of the stripped env: the infra retry's executor.
/// Already cancelled, nothing runs.
pub fn real_verify_env(
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Duration,
    cancel: &AtomicBool,
) -> RunResult {
    if cancel.load(Ordering::SeqCst) {
        return RunResult {
            exit: EXIT_CANCELLED,
            output_tail: String::new(),
            timed_out: false,
        };
    }
    let policy = EnvPolicy::StripBilling.with_overrides(env.to_vec(), runner_only_env());
    verify_with(argv, cwd, policy, timeout, cancel)
}

/// One bounded verify run: no shell, its own process tree, `timeout`, `cancel`, and the last
/// `VERIFY_OUTPUT_CAP` bytes.
fn verify_with(
    argv: &[String],
    cwd: &Path,
    env: EnvPolicy,
    timeout: Duration,
    cancel: &AtomicBool,
) -> RunResult {
    let mut r = run_bounded_until(
        RunSpec {
            argv: argv.iter().map(OsString::from).collect(),
            cwd: cwd.to_path_buf(),
            env,
            stdin: None,
            timeout,
            output_cap: VERIFY_OUTPUT_CAP,
        },
        cancel,
    );
    if r.timed_out {
        r.output_tail
            .push_str(&format!("\ntimed out after {}ms", timeout.as_millis()));
    }
    r
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemReport {
    pub item_id: String,
    pub task_id: String,
    pub key: String,
    pub state: ItemState,
    pub reason: Option<String>,
    pub fix_task: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Paused {
    pub board_id: String,
    pub target_sha: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DrainReport {
    pub recovered: Vec<Recovered>,
    pub items: Vec<ItemReport>,
    /// Why the queue stopped early (the target's worktree is dirty or moved).
    pub stopped: Option<String>,
    /// Boards whose merges are paused on a red base.
    pub paused: Vec<Paused>,
    /// Boards a person paused: their queued items start no gate until `board resume`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub board_paused: Vec<String>,
}

/// Drains with the real executor.
pub fn drain(svc: &Service<'_>, lock: &MergeLock, once: bool) -> Result<DrainReport> {
    drain_with(svc, lock, DrainOptions::new(once))
}

/// Drains the queue. Holding `lock` proves no other runner is alive, so every `running` item is
/// a dead runner's and is recovered first.
pub fn drain_with(
    svc: &Service<'_>,
    lock: &MergeLock,
    mut o: DrainOptions<'_>,
) -> Result<DrainReport> {
    let mut rep = DrainReport::default();
    lock.beat();
    let running = svc.read(|c| queue::list_in(c, o.board.as_deref(), Some(ItemState::Running)))?;
    for it in &running {
        rep.recovered.push(recover_running(svc, it)?);
    }
    fixes::recover(svc, o.board.as_deref())?;
    // The repository the last landed item is in: git's housekeeping runs there at the end.
    let mut landed_in: Option<String> = None;
    let mut base_cache: HashMap<String, bool> = HashMap::new();
    let mut skip: Vec<String> = Vec::new();
    let mut pending: Option<prefetch::Pending> = None;
    // Batching ends for the rest of the drain when a batch could not land (the target moved, git
    // refused): every item then takes the gate alone, with its own retries.
    let mut batching = true;
    // Shadow verifier sessions in flight: collected between items, never waited for by a gate.
    let mut verifying: Vec<verifier::Pending> = Vec::new();
    'drain: loop {
        lock.beat();
        if o.stop.as_ref().is_some_and(|s| s.load(Ordering::SeqCst)) {
            rep.stopped = Some("stopped".into());
            break;
        }
        verifier::reap(svc, &mut verifying, false);
        let Some(it) = queue::next_skipping(svc, o.board.as_deref(), &skip)? else {
            // A verifier still running keeps this runner alive to record it, polling the queue
            // as before so an item queued meanwhile is not left waiting.
            if !verifying.is_empty() {
                std::thread::sleep(o.poll.min(VERIFIER_POLL));
                continue;
            }
            if o.once || !any_open_worktree_board(svc, o.board.as_deref())? {
                break;
            }
            std::thread::sleep(o.poll);
            skip.clear();
            continue;
        };
        let board = svc.read(|c| must_board(c, &it.board_id))?;
        if board.mode != BoardMode::Worktree || !board.status.is_open() {
            skip.push(board.id.clone());
            continue;
        }
        // A paused board starts no new gate: its items wait for `board resume` (or a person's
        // `merge run --force`).
        if !o.force && svc.read(|c| super::held_by_pause(c, &board))? {
            if !rep.board_paused.contains(&board.id) {
                rep.board_paused.push(board.id.clone());
            }
            skip.push(board.id.clone());
            continue;
        }
        let repo = Git::new(&board.repo_root);
        if let Some(p) = svc.read(|c| paused_at(c, &board.id))? {
            if target_still_at(&board, &p)? {
                rep.paused.push(Paused {
                    board_id: board.id.clone(),
                    target_sha: p,
                });
                skip.push(board.id.clone());
                continue;
            }
            // The target moved: someone may have fixed the base.
            svc.tx(|tx| set_paused(tx, &board.id, None))?;
        }
        // A full disk fails links and leaves hung compilers behind: no gate starts until space
        // is freed. Nothing is recorded for the item, which stays queued.
        if let Some(low) = o.disk.low(&build_volume(Path::new(&board.repo_root))) {
            rep.stopped = Some(format!("waiting: {low}"));
            break;
        }
        let mut group = if batching {
            batch::group(svc, &board, &repo, &it, o.batch)?
        } else {
            vec![it.clone()]
        };
        priority::reorder(svc, &board, &mut group);
        let gated = &group[0];
        // The prefetch made for this item lands in the cache before its gate; one made for
        // another item (the queue changed) is waited out and dropped.
        if let Some(p) = pending.take() {
            if p.item_id == gated.id {
                prefetch::finish(svc, &board.repo_root, p)?;
            } else {
                prefetch::abandon(p);
            }
        }
        // A batch is verified as one: nothing to prefetch behind it.
        // Neither does a related check: the item's command depends on what lands before it.
        if o.prefetch
            && group.len() == 1
            && svc.read(|c| super::related_check(c, &board.id))?.is_none()
        {
            pending = start_prefetch(svc, &board, &repo, gated)?;
        }
        let mut run = Run {
            svc,
            lock,
            o: &mut o,
            board: &board,
            repo,
            base_cache: &mut base_cache,
            fresh: Vec::new(),
            prepare_only: false,
            together: group.iter().map(|i| i.task_id.clone()).collect(),
            verifying: &mut verifying,
        };
        let done = if group.len() == 1 {
            batch::Batched::one(run.item(gated)?)
        } else {
            run.batch(&group)?
        };
        if done.off {
            batching = false;
        }
        for (report, step) in done.items {
            if report.state == ItemState::Landed {
                landed_in = Some(board.repo_root.clone());
            }
            rep.items.push(report);
            match step {
                Step::Next => {}
                Step::Stop(why) => {
                    rep.stopped = Some(why);
                    break 'drain;
                }
                Step::Paused(t0) => {
                    rep.paused.push(Paused {
                        board_id: board.id.clone(),
                        target_sha: t0,
                    });
                    skip.push(board.id.clone());
                }
            }
        }
        if let Some(why) = done.stop {
            rep.stopped = Some(why);
            break;
        }
    }
    // Its scratch worktree goes with it: never leave one behind.
    if let Some(p) = pending.take() {
        prefetch::abandon(p);
    }
    // Only a stopped drain gets here with verifiers running: a stop is not waited out.
    verifier::reap(svc, &mut verifying, false);
    if let Some(root) = landed_in {
        Git::new(root).maintain();
    }
    Ok(rep)
}

/// A prefetch for the item queued right behind `it` on its board, when there is one.
fn start_prefetch(
    svc: &Service<'_>,
    board: &Board,
    repo: &Git,
    it: &MergeItem,
) -> Result<Option<prefetch::Pending>> {
    let (Some(argv), Some(target)) = (board.verify_run_argv(), board.target_ref.as_deref()) else {
        return Ok(None);
    };
    let Some(next) = svc
        .read(|c| fixes::gateable(c, Some(&board.id)))?
        .into_iter()
        .find(|i| i.id != it.id)
    else {
        return Ok(None);
    };
    let Some(t0) = branch_sha(repo, target)? else {
        return Ok(None);
    };
    let side = |i: &MergeItem| -> Result<Option<prefetch::Side>> {
        let t = svc.read(|c| must_task(c, &i.task_id))?;
        Ok(t.review_worktree.map(|w| prefetch::Side {
            worktree: PathBuf::from(w),
            branch: i.branch.clone(),
        }))
    };
    let (Some(cur), Some(nxt)) = (side(it)?, side(&next)?) else {
        return Ok(None);
    };
    Ok(prefetch::start(
        repo,
        svc.store().path(),
        &argv,
        &t0,
        cur,
        nxt,
        &next.id,
    ))
}

fn any_open_worktree_board(svc: &Service<'_>, board: Option<&str>) -> Result<bool> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM boards WHERE mode = 'worktree'
               AND status IN ('draft','running','paused') AND (?1 IS NULL OR id = ?1))",
            [board],
            |r| r.get(0),
        )?)
    })
}

enum Step {
    Next,
    /// The queue stops: never touch a person's tree.
    Stop(String),
    /// Base red at this target SHA.
    Paused(String),
}

/// Where one item ends.
enum End {
    /// The landed note, and the target's tip before the landing.
    Landed(Vec<String>, String),
    Stale(String),
    Held(String),
    Fix {
        kind: &'static str,
        note: String,
        /// An owned red's failure tail, for the chain's guard and the fix's scope.
        tail: Option<String>,
        /// The conflicted paths, when a later conflict is compared with them.
        paths: Vec<String>,
        /// More files or globs the fix may edit, such as where the parts of a too large file go.
        files: Vec<String>,
    },
    /// The conflicting branch was merged into the open fix with this key.
    Joined(MergeItem, String),
    /// The open fix with this key probably settles the failure: gated again once it is over.
    Wait(String),
    Awaiting(Vec<String>),
    Requeued(String),
    Paused(String),
    /// The drain was stopped during the infra retry: nothing is recorded, the item stays
    /// running and the next drain recovers it.
    Abandoned,
    /// Only when preparing an item for a batch: it is rebased onto the target and past its holds,
    /// and has not been verified.
    Ready(Rebased),
}

/// An item rebased onto the target's tip `t0` that passed its holds, ready to be verified.
struct Rebased {
    /// The branch head after the rebase.
    head: String,
    t0: String,
    /// The task's worktree.
    wt: PathBuf,
    /// Warnings for the landed note.
    notes: Vec<String>,
}

/// What step 5 decided.
enum Gate {
    /// A verdict; an environment failure here already had its retry.
    Ran(GateOutcome),
    /// Infra on every try: the verdict of the last, and the retries spent.
    Infra(Infra, u32),
    /// The drain was stopped during the retry.
    Stopped,
}

struct Run<'r, 'a, 's> {
    svc: &'r Service<'s>,
    lock: &'r MergeLock,
    o: &'r mut DrainOptions<'a>,
    board: &'r Board,
    repo: Git,
    base_cache: &'r mut HashMap<String, bool>,
    /// Fresh target dirs the infra retry made for this item; removed when it ends.
    fresh: Vec<PathBuf>,
    /// Steps 2-4 only: [`Run::steps`] ends with [`End::Ready`] once the item has passed its holds.
    prepare_only: bool,
    /// The tasks the check now running covers: a batch's, or the one item's.
    together: Vec<String>,
    /// Shadow verifier runs in flight (see [`drain_with`]).
    verifying: &'r mut Vec<verifier::Pending>,
}

impl Run<'_, '_, '_> {
    fn item(&mut self, it: &MergeItem) -> Result<(ItemReport, Step)> {
        let pid = std::process::id();
        let mine = self.svc.tx(|tx| queue::mark_running(tx, &it.id, pid))?;
        let task = self.svc.read(|c| must_task(c, &it.task_id))?;
        if !mine {
            let now = self.svc.read(|c| queue::must(c, &it.id))?;
            return Ok((report(&now, &task, None), Step::Next));
        }
        self.gate_marked(it, &task)
    }

    /// Steps 2-8 for an item already marked running.
    fn gate_marked(&mut self, it: &MergeItem, task: &Task) -> Result<(ItemReport, Step)> {
        let end = match self.steps(it, task) {
            Ok(e) => e,
            // Never leave an item running on an unexpected error: a person looks.
            Err(e) => End::Held(format!("merge failed: {e}")),
        };
        self.drop_fresh();
        self.finish(it, task, end)
    }

    /// Removes the clean target dirs the infra retry made.
    fn drop_fresh(&mut self) {
        for d in self.fresh.drain(..) {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    fn stopped(&self) -> bool {
        self.o
            .stop
            .as_ref()
            .is_some_and(|s| s.load(Ordering::SeqCst))
    }

    /// Step 5 with the infra rule. A red gate whose deciding output (the task's second run, or
    /// the base check behind a base red) is infra, or a check the runner killed at its timeout,
    /// runs the whole gate again with CARGO_TARGET_DIR off the shared dir, after a backoff, up
    /// to [`INFRA_RETRIES`] times (`retries` counts them over the item's life); from the first
    /// retry on this item's gates stay clean, and infra after the last is final. Only a plain
    /// timeout, with no build lock held, goes on in the same target dir. A gate that
    /// could not start (missing program, signal) gets one retry. A cached base result is only
    /// ever a real one.
    fn verify(
        &mut self,
        it: &MergeItem,
        argv: &[String],
        wt: &Path,
        t0: &str,
        retries: &mut u32,
    ) -> Result<Gate> {
        let related = self.related_argv(wt, t0)?;
        let private = related.is_some();
        let argv = related.as_deref().unwrap_or(argv);
        // Set by a plain timeout: the next run goes on from the same build.
        let mut warm = false;
        loop {
            let is_clean = *retries > 0 && !warm;
            let main = if is_clean {
                Some(main_worktree(&self.repo)?)
            } else {
                None
            };
            let never = AtomicBool::new(false);
            let cancel = self.o.stop.clone();
            let lock = self.lock;
            let mut runs: Vec<(PathBuf, RunResult)> = Vec::new();
            let outcome = {
                let plain = &mut self.o.verify;
                let with_env = &mut self.o.verify_env;
                let fresh = &mut self.fresh;
                let mut rec = |a: &[String], cwd: &Path| -> RunResult {
                    lock.beat();
                    let r = match &main {
                        Some(main) => {
                            let env = retry_env(cwd, wt, main, &it.id, fresh);
                            with_env(a, cwd, &env, cancel.as_deref().unwrap_or(&never))
                        }
                        None => plain(a, cwd),
                    };
                    lock.beat();
                    runs.push((cwd.to_path_buf(), r.clone()));
                    r
                };
                if private {
                    // Keyed by commit alone: another item's related tests say nothing here.
                    self.base_cache.remove(t0);
                }
                let mut cx = GateCx {
                    svc: self.svc,
                    argv,
                    private,
                    worktree: wt,
                    repo: &self.repo,
                    t0,
                    verify: &mut rec,
                    base_cache: &mut *self.base_cache,
                };
                let r = super::gate::run(&mut cx, it);
                if private {
                    self.base_cache.remove(t0);
                }
                r?
            };
            if *retries > 0 && self.stopped() {
                return Ok(Gate::Stopped);
            }
            let infra = match &outcome {
                GateOutcome::OwnedRed { .. } => runs
                    .iter()
                    .rev()
                    .find(|(c, _)| c == wt)
                    .and_then(|(c, r)| infra_of(&r.output_tail, c)),
                GateOutcome::BaseRed => {
                    let v = runs
                        .iter()
                        .rev()
                        .find(|(c, _)| c != wt)
                        .and_then(|(c, r)| infra_of(&r.output_tail, c));
                    if v.is_some() {
                        // Not a verdict on the base: the next gate checks it again.
                        self.base_cache.remove(t0);
                    }
                    v
                }
                // Killed at its timeout. Unless cargo waited on a lock a hung build held, what
                // it built so far is good: the retry keeps it.
                GateOutcome::Env { exit } if *exit == EXIT_TIMEOUT => {
                    let out = runs
                        .iter()
                        .rev()
                        .find(|(_, r)| r.exit == EXIT_TIMEOUT)
                        .map_or("", |(_, r)| r.output_tail.as_str());
                    warm = !is_clean && !out.contains("waiting for file lock");
                    Some(timeout_infra(out))
                }
                _ => None,
            };
            let Some(infra) = infra else {
                if let GateOutcome::Env { exit } = outcome
                    && !is_clean
                {
                    // The check could not run: never the task's code. Once more, clean.
                    self.svc.tx(|tx| {
                        Service::write_evidence(
                            tx,
                            &it.task_id,
                            RUNNER_SESSION,
                            "merge",
                            false,
                            &json!({ "environment": exit, "cleanTargetDir": false }),
                        )?;
                        Ok(())
                    })?;
                    *retries = 1;
                    continue;
                }
                return Ok(Gate::Ran(outcome));
            };
            self.svc.tx(|tx| {
                Service::write_evidence(
                    tx,
                    &it.task_id,
                    RUNNER_SESSION,
                    "merge",
                    false,
                    &json!({
                        "item": it.id,
                        "infra": infra.kind.as_str(),
                        "line": infra.line,
                        "cleanTargetDir": is_clean,
                        "retries": *retries,
                    }),
                )?;
                Ok(())
            })?;
            if *retries >= INFRA_RETRIES {
                return Ok(Gate::Infra(infra, *retries));
            }
            if !self.backoff(*retries) {
                return Ok(Gate::Stopped);
            }
            *retries += 1;
        }
    }

    /// The related check for the change in `wt` since `t0`, when a person set one and other
    /// tasks of the board are still open. `None` means the board's verify: always for the
    /// board's last merge, so the whole suite runs before the board ends.
    fn related_argv(&self, wt: &Path, t0: &str) -> Result<Option<Vec<String>>> {
        let Some(related) = self.svc.read(|c| super::related_check(c, &self.board.id))? else {
            return Ok(None);
        };
        let open = self
            .svc
            .read(|c| crate::service::list_tasks(c, &self.board.id))?
            .into_iter()
            .any(|t| {
                !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled)
                    && !self.together.contains(&t.id)
            });
        if !open {
            return Ok(None);
        }
        let changed = super::gate::changed_files(&Git::new(wt), t0);
        Ok(thrust_core::commands::expand(&related, &changed))
    }

    /// Waits before infra retry number `used + 1`: [`DrainOptions::infra_backoff`] doubled for
    /// each retry already used, in short sleeps so the lock keeps beating and a stop ends it.
    /// `false` when the drain was stopped meanwhile.
    fn backoff(&self, used: u32) -> bool {
        let wait = self.o.infra_backoff.saturating_mul(1u32 << used.min(16));
        let end = Instant::now() + wait;
        let mut beat = Instant::now();
        loop {
            if self.stopped() {
                return false;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            if beat.elapsed() >= Duration::from_secs(5) {
                self.lock.beat();
                beat = Instant::now();
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// Step 2's claim check, re-read from the DB: run before the first rebase, before every
    /// re-run and immediately before the target moves (spec §10.2: stale work never lands).
    /// Starts the shadow verifier ([`crate::service::verifier`]) on this item's branch head, on a
    /// thread, unless it is off, one is running for this head or one was recorded for it. It reads
    /// the task and the diff; it changes nothing, and what goes wrong here is logged and ignored.
    fn shadow_verify(&mut self, it: &MergeItem, task: &Task, target: &str) {
        // The board's repo root names `<dir>/.git`; git is asked only when it does not.
        let main =
            || main_checkout(&self.board.repo_root).or_else(|| main_worktree(&self.repo).ok());
        let v = match &self.o.verifier {
            Some(v) => Some(v.clone()),
            None => Verifier::resolve(|| main().and_then(|m| verifier::read_settings(&m))),
        };
        let Some(v) = v else { return };
        let Some(cwd) = main() else { return };
        if self.verifying.iter().any(|p| p.is(&task.id, &it.head_sha)) {
            return;
        }
        match self.svc.verifier_seen(&task.id, &it.head_sha) {
            Ok(false) => {}
            Ok(true) => return,
            Err(e) => {
                crate::hooks::log_error(self.svc.store().path(), "verifier", &e.to_string());
                return;
            }
        }
        let req = verifier::Request {
            meta: verifier::Meta {
                board_id: self.board.id.clone(),
                task_id: task.id.clone(),
                item_id: it.id.clone(),
                head: it.head_sha.clone(),
            },
            target: target.to_owned(),
            repo: self.repo.clone(),
            cwd,
            brief: verifier::Brief::of(task),
        };
        self.verifying.push(verifier::start(&v, req));
    }

    fn claim_check(&self, it: &MergeItem) -> Result<Option<String>> {
        let t = self.svc.read(|c| must_task(c, &it.task_id))?;
        if t.status != TaskStatus::Review {
            return Ok(Some(format!("task is {}, not review", t.status)));
        }
        if t.claim_token != Some(it.claim_token) {
            return Ok(Some(
                "claim token changed: the task was re-claimed or retried".into(),
            ));
        }
        Ok(None)
    }

    /// Whether the branch tip still holds `sha` (equal, or more commits on top).
    fn holds(wg: &Git, branch: &str, sha: &str) -> Result<bool> {
        Ok(Self::tip_holds(wg, branch_sha(wg, branch)?.as_deref(), sha))
    }

    /// Whether `tip`, one read of the branch, holds `sha`.
    fn tip_holds(wg: &Git, tip: Option<&str>, sha: &str) -> bool {
        tip.is_some_and(|tip| tip == sha || worktree::is_ancestor(wg, sha, tip).unwrap_or(false))
    }

    /// A person's checkout of the target that is dirty: found before any rebase or verify, so
    /// a waiting item costs nothing per trigger. Step 7 checks again.
    fn target_blocked(&self, target: &str) -> Result<Option<String>> {
        let short = target.strip_prefix("refs/heads/").unwrap_or(target);
        match worktree::checked_out_at(&self.repo, short).map_err(git_err)? {
            Some(w) if worktree::is_dirty(&w).map_err(git_err)? => {
                Ok(Some(AdvanceError::TargetDirty(w).to_string()))
            }
            _ => Ok(None),
        }
    }

    /// Steps 2-7. The CAS loop re-runs from step 4.
    fn steps(&mut self, it: &MergeItem, task: &Task) -> Result<End> {
        let approved = is_approved(it);
        // A person approved this item past its hold: the hold is not raised again.
        let hold_ok = it.reason.as_deref().is_some_and(|r| r.starts_with(HOLD_OK));
        let waiting = |why: String| requeue_waiting(it, why);
        // 2. Validate.
        if let Some(why) = self.claim_check(it)? {
            return Ok(End::Stale(why));
        }
        let Some(wt) = task
            .review_worktree
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
        else {
            return Ok(End::Stale("the task's worktree is gone".into()));
        };
        if current_branch(&wt).as_deref() != Some(it.branch.as_str()) {
            return Ok(End::Stale(format!(
                "the worktree is no longer on {}",
                it.branch
            )));
        }
        let wg = Git::new(&wt);
        if !Self::holds(&wg, &it.branch, &it.head_sha)? {
            return Ok(End::Stale(
                "the branch was rewritten since task done".into(),
            ));
        }
        let Some(target) = self.board.target_ref.clone() else {
            return Ok(End::Held("the board has no target branch".into()));
        };
        let Some(argv) = self.board.verify_run_argv() else {
            return Ok(End::Held("the board has no verify command".into()));
        };
        if let Some(why) = self.target_blocked(&target)? {
            return Ok(waiting(why));
        }
        self.shadow_verify(it, task, &target);

        // 3. Commit leftovers, build output excluded first.
        self.leftovers(&wg, &wt, &task.key)?;

        // The target commit the task forked from, when `task start` recorded it.
        let recorded = self.svc.read(|c| recorded_base(c, &task.id))?;
        // The branch head the next rebase works on: what was validated, or what was gated.
        let mut expect = commit_of(&wg, "HEAD")?;
        let mut retries = 0;
        // Infra retries used so far; from the first on the gates run in a clean target dir.
        let mut infra_retries = 0u32;
        // Tool-resolved conflicts, formatter run and notes for the landing or the fixer.
        let mut tooled = 0;
        let mut formatted = false;
        let mut hint: Option<String> = None;
        let mut notes: Vec<String> = Vec::new();
        loop {
            let Some(t0) = branch_sha(&self.repo, &target)? else {
                return Ok(End::Held(format!("the target branch {target} is gone")));
            };
            if let Some(why) = self.claim_check(it)? {
                return Ok(End::Stale(why));
            }
            if !Self::holds(&wg, &it.branch, &expect)? {
                return Ok(End::Stale(
                    "the branch was rewritten during the merge".into(),
                ));
            }
            // 4. Rebase onto T0.
            let old_head = commit_of(&wg, "HEAD")?;
            // Where "changed on the target since" starts: the recorded fork point, else where the
            // branch forks from T0 now (before the rebase moves it).
            let base = recorded.clone().or_else(|| {
                wg.run(&["merge-base", &t0, &old_head])
                    .ok()
                    .map(|o| o.text().trim().to_owned())
                    .filter(|b| !b.is_empty())
            });
            if let Err(e) = run_ident(&wg, &["rebase", "-q", &t0]) {
                let mut paths = unmerged_paths(&wg);
                if wg.run(&["rebase", "--abort"]).is_err() {
                    let _ = wg.run(&["rebase", "--quit"]);
                    let _ = wg.run(&["reset", "-q", "--hard", &old_head]);
                }
                if paths.is_empty() {
                    return Ok(End::Held(format!("rebase failed: {e}")));
                }
                let cfg = fixes::settings(&self.repo);
                let beside = if cfg.fix_scope {
                    let base = base.as_deref();
                    fixes::landed_beside(self.svc, self.board, &self.repo, base, &t0, &paths)?
                } else {
                    fixes::Beside::default()
                };
                if cfg.group_conflicts
                    && let Some((i, key)) = fixes::join(
                        self.svc, self.board, it, task, &paths, &old_head, &t0, &beside,
                    )?
                {
                    return Ok(End::Joined(i, key));
                }
                if cfg.join_running
                    && let Some((i, key)) = fixes::running::hand_over(
                        self.svc, self.board, it, task, &paths, &old_head, &t0, &beside,
                    )?
                {
                    return Ok(End::Joined(i, key));
                }
                if cfg.wait_for_fix
                    && let Some(key) = fixes::wait_on_conflict(self.svc, it, task, &paths)?
                {
                    return Ok(End::Wait(key));
                }
                let msg = format!("{STAGE_SUBJECT} of {} for a fix", task.key);
                let done_msg = format!("thrust: resolve merge conflict of {}", task.key);
                let staged = match conflict::stage(
                    &wt,
                    &t0,
                    &old_head,
                    &msg,
                    &done_msg,
                    self.o.fail_at.as_deref(),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        return Ok(End::Held(format!("staging the conflict failed: {e}")));
                    }
                };
                if !staged.resolved.is_empty() {
                    notes.push(format!(
                        "conflicts resolved by tools: {}",
                        holds_list(&staged.resolved)
                    ));
                }
                if staged.remaining.is_empty() && tooled <= CAS_RETRIES {
                    // Tools settled every conflict: the branch is the target plus one commit.
                    tooled += 1;
                    expect = commit_of(&wg, "HEAD")?;
                    continue;
                }
                paths.retain(|p| !staged.resolved.contains(p));
                for p in staged.remaining {
                    if !paths.contains(&p) {
                        paths.push(p);
                    }
                }
                return Ok(End::Fix {
                    kind: "merge_conflict",
                    note: fixes::with_more(
                        conflict_note(&target, &t0, &it.branch, &wt, &paths),
                        &beside.note,
                    ),
                    tail: None,
                    paths: if cfg.group_conflicts || cfg.join_running || cfg.wait_for_fix {
                        paths
                    } else {
                        Vec::new()
                    },
                    files: beside.files,
                });
            }
            let head = commit_of(&wg, "HEAD")?;
            self.svc
                .tx(|tx| queue::set_sha(tx, &it.id, "head_sha", &head))?;

            // Holds: weakened tests, an oversized diff, a new lock source. A person approved
            // past a hold, or the item already passed it (approved after its green).
            let found = holds::check(
                &wg,
                &t0,
                task,
                base.as_deref(),
                self.svc.fold_case,
                approved || hold_ok,
            )?;
            let held = match found.hold {
                Some(why) => Some(why),
                None if approved || hold_ok => None,
                None => holds::loop_paths(self.svc, &wg, &t0, &task.board_id, &task.title)?,
            };
            if let Some(why) = held {
                return Ok(End::Held(format!(
                    "{why}; review the branch, then thrust merge approve {}",
                    task.id
                )));
            }
            for w in found.warn {
                if !notes.contains(&w) {
                    notes.push(w);
                }
            }

            // A batch takes the item from here: it is verified with the others.
            if self.prepare_only {
                return Ok(End::Ready(Rebased {
                    head,
                    t0,
                    wt,
                    notes,
                }));
            }

            // 5. Verify.
            let outcome = match self.verify(it, &argv, &wt, &t0, &mut infra_retries)? {
                Gate::Ran(o) => o,
                Gate::Infra(infra, used) => {
                    return Ok(End::Held(infra_hold(&infra, used, &task.id)));
                }
                Gate::Stopped => return Ok(End::Abandoned),
            };
            let (gate, flaky) = match outcome {
                GateOutcome::Green { sha, flaky } => (sha, flaky),
                GateOutcome::OwnedRed {
                    tail,
                    split,
                    structure,
                } => {
                    // Formatting first: the formatter runs on the changed files and its commit
                    // is gated again, so a format-only red never costs a fix task.
                    if !formatted && !format_diff_files(&tail).is_empty() {
                        formatted = true;
                        let done = self.format_fix(&wg, &wt, &t0, &task.key)?;
                        if done.is_empty() {
                            hint = Some(
                                "hint: the output shows formatting diffs, but the formatter changed nothing in this branch's files; run it yourself"
                                    .to_owned(),
                            );
                        } else {
                            if format_only(&tail) {
                                notes.push(format!("formatted by thrust: {}", holds_list(&done)));
                                expect = commit_of(&wg, "HEAD")?;
                                continue;
                            }
                            hint = Some(format!(
                                "hint: thrust already ran the formatter and committed {}; what remains is not formatting",
                                holds_list(&done)
                            ));
                        }
                    }
                    return Ok(End::Fix {
                        kind: "gate_red",
                        note: if structure {
                            crate::service::structure::red_note(&target, &t0, &it.branch, &tail)
                        } else {
                            red_note(&target, &t0, &it.branch, &tail, hint.as_deref())
                        },
                        tail: Some(tail),
                        paths: Vec::new(),
                        files: split,
                    });
                }
                GateOutcome::BaseRed => return Ok(End::Paused(t0)),
                GateOutcome::Env { exit } => {
                    return Ok(End::Held(env_hold(exit, &task.id)));
                }
            };
            self.svc.tx(|tx| {
                queue::set_sha(tx, &it.id, "base_sha", &t0)?;
                queue::set_sha(tx, &it.id, "gate_sha", &gate)
            })?;
            if let Some(f) = self.o.after_gate.as_mut() {
                f(it, &gate);
            }
            let quality = super::quality::warnings(&wg, &t0, &gate);

            // 6. Approve.
            if self.board.merge_approval == "manual" && !approved {
                return Ok(End::Awaiting(quality));
            }
            notes.extend(quality);

            // 7. Advance, pinned to the gated SHA, only if the claim and the branch still hold.
            if let Some(why) = self.claim_check(it)? {
                return Ok(End::Stale(why));
            }
            // One read of the branch: the tip the note names is the tip that was judged.
            let tip = branch_sha(&wg, &it.branch)?;
            if !Self::tip_holds(&wg, tip.as_deref(), &gate) {
                return Ok(End::Stale(
                    "the branch was rewritten after the gate: what was tested is not its work"
                        .into(),
                ));
            }
            let moved = match advance(&self.repo, &target, &t0, &gate) {
                Ok(adv) => {
                    let mut note =
                        landed_note(&adv, tip.as_deref().unwrap_or_default(), &gate, &it.branch);
                    if flaky {
                        note.push("flaky: verify was green only on the rerun".into());
                    }
                    note.append(&mut notes);
                    if infra_retries > 0 {
                        note.push(INFRA_GREEN_NOTE.into());
                    }
                    return Ok(End::Landed(note, t0));
                }
                Err(AdvanceError::Moved) => "the target moved",
                Err(e @ (AdvanceError::TargetDirty(_) | AdvanceError::TargetMovedInWorktree)) => {
                    return Ok(waiting(e.to_string()));
                }
                Err(AdvanceError::Git(e)) => {
                    return Ok(End::Held(format!("advancing {target} failed: {e}")));
                }
            };
            retries += 1;
            if retries > CAS_RETRIES {
                return Ok(End::Stale(format!("{moved} {} times", CAS_RETRIES + 1)));
            }
            // Re-run from step 4 on what was gated (plus anything the worker added on top).
            expect = gate;
        }
    }

    /// Runs the repo's formatter (`format` of `.thrust/commands.json`, else `cargo fmt` in a
    /// Cargo repo) in the worktree and commits what it changed in files the branch changed since
    /// `t0`; changes anywhere else are put back. Returns the committed paths (none when there is
    /// no formatter, it failed, or it changed nothing of the branch's).
    fn format_fix(&self, wg: &Git, wt: &Path, t0: &str, key: &str) -> Result<Vec<String>> {
        let argv = match thrust_core::commands::load(wt) {
            Ok(Some(c)) if c.format.is_some() => c.format,
            _ if wt.join("Cargo.toml").is_file() => {
                Some(vec!["cargo".to_owned(), "fmt".to_owned()])
            }
            _ => None,
        };
        let Some(argv) = argv else {
            return Ok(Vec::new());
        };
        let names = |args: &[&str]| -> Result<Vec<String>> {
            Ok(wg
                .run(args)
                .map_err(git_err)?
                .stdout
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect())
        };
        let changed = names(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            t0,
            "HEAD",
            "--",
        ])?;
        let never = AtomicBool::new(false);
        let cancel = self.o.stop.clone();
        let r = run_bounded_until(
            RunSpec {
                argv: argv.iter().map(OsString::from).collect(),
                cwd: wt.to_path_buf(),
                env: EnvPolicy::StripBilling.with_overrides(Vec::new(), runner_only_env()),
                stdin: None,
                timeout: DEFAULT_VERIFY_TIMEOUT,
                output_cap: VERIFY_OUTPUT_CAP,
            },
            cancel.as_deref().unwrap_or(&never),
        );
        if r.exit != 0 {
            return Ok(Vec::new());
        }
        let mut keep = Vec::new();
        for p in names(&["diff", "--name-only", "-z", "--no-renames", "--"])? {
            if changed.contains(&p) {
                keep.push(p);
            } else {
                // Not this branch's file: the formatter's reach is not the task's business.
                let _ = wg.run(&["checkout", "-q", "--", &p]);
            }
        }
        if keep.is_empty() {
            return Ok(Vec::new());
        }
        let mut add = vec!["add", "--"];
        add.extend(keep.iter().map(String::as_str));
        wg.run(&add).map_err(git_err)?;
        run_ident(
            wg,
            &[
                "commit",
                "-q",
                "--no-verify",
                "-m",
                &format!("thrust: format {key}"),
            ],
        )
        .map_err(git_err)?;
        Ok(keep)
    }

    /// Step 3: excludes `CACHEDIR.TAG` directories and `thrust.buildOutput` paths, then commits
    /// whatever the worker left uncommitted.
    fn leftovers(&self, wg: &Git, wt: &Path, key: &str) -> Result<()> {
        let mut pats: Vec<String> = cachedir_dirs(wt)
            .into_iter()
            .map(|d| format!("/{d}/"))
            .collect();
        if let Ok(o) = wg.run(&["config", "--get-all", "thrust.buildOutput"]) {
            for line in o.text().lines() {
                let p = line.trim().trim_matches('/').replace('\\', "/");
                if !p.is_empty() && !p.contains("..") {
                    pats.push(format!("/{p}/"));
                }
            }
        }
        ensure_excluded(wg, &pats)?;
        if worktree::is_dirty(wt).map_err(git_err)? {
            wg.run(&["add", "-A"]).map_err(git_err)?;
            run_ident(
                wg,
                &[
                    "commit",
                    "-q",
                    "--no-verify",
                    "-m",
                    &format!("thrust: leftover edits for {key}"),
                ],
            )
            .map_err(git_err)?;
        }
        Ok(())
    }

    /// Writes where the item ended, with its task and the planner's message, in one transaction.
    fn finish(&mut self, it: &MergeItem, task: &Task, end: End) -> Result<(ItemReport, Step)> {
        let planner = self.board.created_by_session.clone();
        let key = &task.key;
        let mut fix_task = None;
        let (step, after) = match end {
            End::Abandoned => {
                let now = self.svc.read(|c| queue::must(c, &it.id))?;
                return Ok((report(&now, task, None), Step::Stop("stopped".into())));
            }
            // Only a batch asks for this end, and it never finishes the item through here.
            End::Ready(_) => (
                Step::Next,
                self.hold(
                    it,
                    key,
                    "merge failed: the item was prepared but never gated",
                    None,
                    None,
                )?,
            ),
            End::Landed(mut note, t0) => {
                // The worktree goes first, so its outcome is part of the landed record.
                note.extend(self.cleanup(it, task));
                let note = (!note.is_empty()).then(|| note.join("; "));
                let after = record_landed(self.svc, it, note)?;
                promote_landed(self.svc, &Git::new(&self.board.repo_root), &after);
                // Outside the landing's transaction, and never changing it: an error is a
                // `reeval.error` event.
                self.svc.reeval_after(
                    &self.board.id,
                    &Trigger::Landed {
                        task: it.task_id.clone(),
                    },
                );
                // Queued tasks this landing already satisfied (`merge.closeSatisfied`).
                if let Some(new) = after.gate_sha.as_deref() {
                    // A notice that cannot be written is dropped: the landing stands.
                    let _ = super::notices::after_landing(self.svc, self.board, key, &t0, new);
                    super::satisfied::after_landing(self.svc, self.board, &t0, new);
                    crate::service::integration::after_landing(
                        self.svc,
                        &crate::service::grant::default_dir(),
                        &self.board.repo_root,
                        new,
                    );
                }
                (Step::Next, after)
            }
            End::Stale(why) => {
                let why = format!(
                    "{why}; thrust merge approve {id} to try again, or thrust merge reject {id} <reason>",
                    id = task.id
                );
                let it2 = self.svc.tx(|tx| {
                    let i = queue::set_state_in(tx, &it.id, ItemState::Stale, Some(&why))?;
                    message(
                        tx,
                        &self.board.id,
                        planner.as_deref(),
                        &format!("merge of {key} is stale: {why}"),
                    )?;
                    Ok(i)
                })?;
                (Step::Next, it2)
            }
            End::Held(why) => (Step::Next, self.hold(it, key, &why, None, None)?),
            End::Paused(t0) => {
                let why = format!(
                    "base red: verify is red on the target at {} as well; merges of this board are paused until the target moves (or thrust merge approve {})",
                    short(&t0),
                    task.id
                );
                (
                    Step::Paused(t0.clone()),
                    self.hold(it, key, &why, Some(&t0), None)?,
                )
            }
            End::Awaiting(notes) => {
                let mut why = format!(
                    "green at {}; waiting for thrust merge approve {}",
                    short(it.gate_sha.as_deref().unwrap_or("")),
                    task.id
                );
                for note in notes {
                    why.push_str("; ");
                    why.push_str(&note);
                }
                let it2 = self.svc.tx(|tx| {
                    let i =
                        queue::set_state_in(tx, &it.id, ItemState::AwaitingApproval, Some(&why))?;
                    message(
                        tx,
                        &self.board.id,
                        planner.as_deref(),
                        &format!("merge of {key}: {why}"),
                    )?;
                    Ok(i)
                })?;
                (Step::Next, it2)
            }
            End::Requeued(why) => {
                let it2 = self.svc.tx(|tx| {
                    let i = queue::requeue(tx, &it.id, Some(&why), false)?;
                    message(
                        tx,
                        &self.board.id,
                        planner.as_deref(),
                        &format!(
                            "merge of {key} {why}. Commit or stash there, then run thrust merge run."
                        ),
                    )?;
                    Ok(i)
                })?;
                (Step::Stop(why), it2)
            }
            End::Joined(i, fk) => {
                fix_task = Some(fk);
                (Step::Next, i)
            }
            End::Wait(fk) => (Step::Next, fixes::wait(self.svc, it, &fk)?),
            End::Fix {
                kind,
                note,
                tail,
                paths,
                files,
            } => {
                let first = match tail.as_deref() {
                    Some(t) if fixes::settings(&self.repo).wait_for_fix => {
                        fixes::wait_on_red(self.svc, it, task, t)?
                    }
                    _ => None,
                };
                if let Some(fk) = first {
                    let i = fixes::wait(self.svc, it, &fk)?;
                    return Ok((report(&i, task, None), Step::Next));
                }
                match self.fix(it, task, kind, &note, tail.as_deref(), &paths, files)? {
                    Ok((i, fk)) => {
                        fix_task = Some(fk);
                        (Step::Next, i)
                    }
                    // No fix task can be made: the item fails for good unless a person steps in.
                    Err(why) => (Step::Next, self.hold(it, key, &why, None, Some(task))?),
                }
            }
        };
        // Outside the item's transaction: the ledgers never change how it ended.
        crate::service::landings::after_item(self.svc, &self.board.repo_root);
        Ok((report(&after, task, fix_task), step))
    }

    /// Holds the item for a person. With `failed`, the item cannot land without one, so the
    /// task's failed outcome is recorded in the same transaction (an approval that later lands
    /// it replaces the outcome).
    fn hold(
        &self,
        it: &MergeItem,
        key: &str,
        why: &str,
        pause: Option<&str>,
        failed: Option<&Task>,
    ) -> Result<MergeItem> {
        let planner = self.board.created_by_session.clone();
        self.svc.tx(|tx| {
            let i = queue::set_state_in(tx, &it.id, ItemState::Held, Some(why))?;
            if let Some(t0) = pause {
                set_paused(tx, &self.board.id, Some(t0))?;
            }
            if let Some(task) = failed {
                outcome::record(tx, &i, task, Outcome::Failed, Some(why))?;
            }
            message(
                tx,
                &self.board.id,
                planner.as_deref(),
                &format!("merge of {key} held: {why}"),
            )?;
            Ok(i)
        })
    }

    /// A fix task for a conflict or an owned red, or the reason none can be made (`Err`). For an
    /// owned red (`tail`), a fix that failed with its predecessor's signature gets no successor,
    /// and a new fix gets the failing test files in its scope. Every fix also gets the stub and
    /// placeholder test files the board's scaffold gave the task. A fix keeps its task's plan
    /// `tier`; for an owned red it gets the one above the first task's, whose model fell short.
    #[allow(clippy::too_many_arguments)]
    fn fix(
        &self,
        it: &MergeItem,
        task: &Task,
        kind: &'static str,
        note: &str,
        tail: Option<&str>,
        paths: &[String],
        files: Vec<String>,
    ) -> Result<std::result::Result<(MergeItem, String), String>> {
        let planner = self.board.created_by_session.clone();
        let wt_head = task
            .review_worktree
            .as_deref()
            .and_then(|w| commit_of(&Git::new(w), "HEAD").ok());
        let sig = tail.map(signature).filter(|s| !s.is_empty());
        let mut tests = match (tail, task.review_worktree.as_deref()) {
            (Some(t), Some(wt)) => failing_test_files(t, Path::new(wt)),
            _ => Vec::new(),
        };
        // The stub and placeholder test files the board's scaffold gave the task: the fix
        // finishes them.
        let root = crate::service::scaffold::root_key(&task.key);
        for op in self.svc.scaffold_ops(&task.board_id)? {
            if op.owner.as_deref() == Some(root)
                && matches!(op.role, "source" | "test")
                && !tests.contains(&op.path)
            {
                tests.push(op.path);
            }
        }
        let more = [tests.as_slice(), &files].concat();
        let write_scope = widen_scope(&task.write_scope, &more, self.svc.fold_case);
        self.svc.tx(|tx| {
            if let (Some(sig), Some(_)) = (&sig, &it.fix_of)
                && let Some((prev_key, prev)) = predecessor_signature(tx, &task.board_id, &task.key)?
                && prev == *sig
            {
                return Ok(Err(format!(
                    "{kind}: {} failed the same way as {prev_key}, so no further fix task; a person has to look",
                    task.key
                )));
            }
            let root = match &it.fix_of {
                Some(id) => must_task(tx, id)?,
                None => task.clone(),
            };
            let generation = match &it.fix_of {
                None => 0,
                Some(_) => task
                    .key
                    .strip_prefix(&format!("{}-fix-", root.key))
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or(u32::MAX),
            };
            let limit = fix_limit(tx, &self.board.id);
            if generation >= limit {
                return Ok(Err(format!(
                    "{kind} after {limit} fix generations; a person has to look"
                )));
            }
            let fix_key = format!("{}-fix-{}", root.key, generation + 1);
            if list_tasks(tx, &task.board_id)?.iter().any(|t| t.key == fix_key) {
                return Ok(Err(format!("{kind}, and fix task {fix_key} already exists")));
            }
            let fix_id = crate::service::board::new_task_id();
            let ids: HashMap<String, String> = [
                (fix_key.clone(), fix_id.clone()),
                (task.key.clone(), task.id.clone()),
            ]
            .into_iter()
            .collect();
            let tier_of = |t: &Task| {
                let tier = t.plan.as_ref()?.extra.get("tier")?.as_str()?;
                Some(tier.to_owned())
            };
            let tier = match tail {
                Some(_) => tier_of(&root).map(|t| tier_up(&t).to_owned()),
                None => tier_of(task),
            };
            let planned = PlannedTask {
                key: fix_key.clone(),
                title: format!("Fix {} of {}", kind.replace('_', " "), task.key),
                acceptance: task.acceptance.clone(),
                write_scope,
                // The fix stands in for the failed task: same dependencies, never the failed
                // task itself (that would never be done until the fix lands).
                depends_on_keys: task.depends_on.clone(),
                workflow_id: "default".into(),
                criteria: None,
                extra: tier
                    .into_iter()
                    .map(|t| ("tier".to_owned(), json!(t)))
                    .collect(),
            };
            self.svc.insert_planned(tx, &task.board_id, &planned, &ids, &tx.now())?;
            let pending = must_task(tx, &fix_id)?;
            Service::set_status(
                tx,
                &pending,
                TaskStatus::Ready,
                StatusOpts {
                    patch: TaskPatch {
                        note: Some(Some(note.to_owned())),
                        review_worktree: Some(task.review_worktree.clone()),
                        review_branch: Some(Some(it.branch.clone())),
                        review_head: Some(wt_head.clone()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )?;
            Service::event(
                tx,
                &task.board_id,
                EventType::BoardEdited,
                json!({ "added": [fix_key], "removed": [], "updated": [] }),
                None,
                Some(RUNNER_SESSION),
            )?;
            if let Some(sig) = &sig {
                // What the fix is compared against when it fails in turn.
                Service::write_evidence(
                    tx,
                    &task.id,
                    RUNNER_SESSION,
                    "merge",
                    false,
                    &json!({ "item": it.id, "redSignature": sig, "fixTask": fix_key, "testFiles": tests }),
                )?;
            }
            if !paths.is_empty() {
                Service::write_evidence(
                    tx,
                    &task.id,
                    RUNNER_SESSION,
                    "merge",
                    false,
                    &json!({ "item": it.id, "fixTask": fix_key, "conflictPaths": paths }),
                )?;
            }
            let why = fix_reason(kind, &fix_key);
            let state = if kind == "merge_conflict" {
                ItemState::Conflict
            } else {
                ItemState::Red
            };
            let i = queue::set_state_in(tx, &it.id, state, Some(&why))?;
            let t = must_task(tx, &task.id)?;
            if t.status == TaskStatus::Review {
                Service::set_status(
                    tx,
                    &t,
                    TaskStatus::Failed,
                    StatusOpts {
                        reason: Some(&why),
                        clear_claim: true,
                        session: Some(RUNNER_SESSION),
                        ..Default::default()
                    },
                )?;
            }
            message(
                tx,
                &task.board_id,
                planner.as_deref(),
                &format!("merge of {} failed ({kind}); fix task {fix_key} ({fix_id}) is ready on the same worktree", task.key),
            )?;
            Ok(Ok((i, fix_key)))
        })
    }

    /// Step 8's branch rule: thrust deletes only what it made (a `thrust/` branch in
    /// `.thrust/worktrees/`), only when everything on it landed, and never a worktree with
    /// changes (untracked files included). Returns a note when it kept one.
    fn cleanup(&self, it: &MergeItem, task: &Task) -> Option<String> {
        let gate = self
            .svc
            .read(|c| queue::must(c, &it.id))
            .ok()
            .and_then(|i| i.gate_sha)?;
        let wt = PathBuf::from(task.review_worktree.as_deref()?);
        if !is_thrust_branch(&it.branch) {
            return None;
        }
        let main = main_worktree(&self.repo).ok()?;
        let ours = canon(&wt).starts_with(canon(&main.join(WORKTREES_DIR)));
        let tip = branch_sha(&self.repo, &it.branch).ok().flatten();
        // Everything on the branch landed: its tip is the gated commit, or lies inside it (a
        // batch's gated commit is the item's merge commit).
        let landed = tip.as_deref().is_some_and(|t| {
            t == gate || worktree::is_ancestor(&self.repo, t, &gate).unwrap_or(false)
        });
        if !ours || !landed {
            return None;
        }
        if worktree::is_dirty(&wt).unwrap_or(true) {
            return Some(format!(
                "kept worktree {}: it has uncommitted changes",
                wt.display()
            ));
        }
        if pool::is_slot(&main, &wt) {
            // A pool slot stays, warm, for the next task: detached, its branch deleted.
            return pool::release(&self.repo, &main, &wt, Some(&it.branch))
                .err()
                .map(|e| format!("kept pool slot {} on its branch: {e}", wt.display()));
        }
        let _ = worktree::remove(&self.repo, &wt, false);
        None
    }
}

/// Fix generations a failed merge may spawn on this board: the person's `ui.fix_limit:<board>`
/// setting (0..=3), else [`FIX_GENERATIONS`].
pub fn fix_limit(c: &Conn, board: &str) -> u32 {
    c.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        [format!("ui.fix_limit:{board}")],
        |r| r.get::<_, String>(0),
    )
    .ok()
    .and_then(|v| v.parse::<u32>().ok())
    .filter(|n| *n <= MAX_FIX_LIMIT)
    .unwrap_or(FIX_GENERATIONS)
}

/// `scope` plus each of `tests` it does not already cover, qualified with the scope's repo when
/// every glob names the same one.
fn widen_scope(scope: &[String], tests: &[String], fold_case: bool) -> Vec<String> {
    let mut out = scope.to_vec();
    if tests.is_empty() {
        return out;
    }
    let parsed = Scope::parse(scope, fold_case).ok();
    let repos: Vec<Option<String>> = scope
        .iter()
        .filter_map(|g| to_repo_path(g).ok())
        .map(|p| p.repo().map(str::to_owned))
        .collect();
    let repo = match repos.first() {
        Some(Some(r)) if repos.iter().all(|x| x.as_deref() == Some(r.as_str())) => Some(r.clone()),
        _ => None,
    };
    for t in tests {
        let raw = match &repo {
            Some(r) => format!("{r}:{t}"),
            None => t.clone(),
        };
        let Ok(p) = to_repo_path(&raw) else { continue };
        let covered = parsed.as_ref().is_some_and(|s| s.matches(&p));
        // `./` anchors a glob such as `./*.rs` at the root; normalising would drop it.
        let glob = if t.starts_with("./") {
            raw.as_str()
        } else {
            p.as_str()
        };
        if !covered && !out.iter().any(|g| g == glob) {
            out.push(glob.to_owned());
        }
    }
    out
}

/// The task the fix `fix_key` was made for, and the red signature recorded then: what the fix
/// is compared against when it fails.
fn predecessor_signature(c: &Conn, board: &str, fix_key: &str) -> Result<Option<(String, String)>> {
    use thrust_store::rusqlite::{OptionalExtension, params};
    let prev: Option<(String, String)> = c
        .query_row(
            "SELECT m.task_id, t.key FROM merge_items m JOIN tasks t ON t.id = m.task_id
             WHERE m.board_id = ?1 AND m.state = 'red' AND m.reason = ?2
             ORDER BY m.rowid DESC LIMIT 1",
            params![board, fix_reason("gate_red", fix_key)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((task_id, key)) = prev else {
        return Ok(None);
    };
    let mut st = c.prepare(
        "SELECT data_json FROM evidence WHERE task_id = ?1 AND kind = 'merge' ORDER BY id DESC",
    )?;
    let rows: Vec<String> = st
        .query_map([&task_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for row in rows {
        let v: serde_json::Value = serde_json::from_str(&row).unwrap_or_default();
        if v["fixTask"] == fix_key
            && let Some(s) = v["redSignature"].as_str()
        {
            return Ok(Some((key, s.to_owned())));
        }
    }
    Ok(None)
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The infra verdict on `output` from a verify in `cwd`, when it holds for the path as given
/// and as resolved (a symlinked temp dir must not make a path look foreign).
fn infra_of(output: &str, cwd: &Path) -> Option<Infra> {
    let Verdict::Infra(infra) = classify(output, cwd) else {
        return None;
    };
    match classify(output, &canon(cwd)) {
        Verdict::Infra(_) => Some(infra),
        Verdict::Red => None,
    }
}

/// The infra verdict for a check killed at its timeout, from the output it left.
fn timeout_infra(output: &str) -> Infra {
    super::classify::timed_out(output).unwrap_or_else(|| Infra {
        kind: super::classify::InfraKind::Timeout,
        line: format!("verify exited {EXIT_TIMEOUT}"),
    })
}

/// The infra retry's env for a verify in `cwd`. With CARGO_TARGET_DIR in the env, cargo's own
/// default for the checkout (`<cwd>/target`), set explicitly so a `build.target-dir` in a cargo
/// config cannot put the shared dir back; without one, a fresh per-item dir under
/// `.thrust/worktrees` (wiped before first use, removed when the item ends), one for the task's
/// worktree and one for the base check, never shared between checkouts.
fn retry_env(
    cwd: &Path,
    wt: &Path,
    main: &Path,
    item: &str,
    fresh: &mut Vec<PathBuf>,
) -> Vec<(OsString, OsString)> {
    let dir = if std::env::var_os(TARGET_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        cwd.join("target")
    } else {
        let id: String = item
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(12)
            .collect();
        let name = if cwd == wt {
            format!(".target-{id}")
        } else {
            format!(".target-{id}-base")
        };
        let d = main.join(WORKTREES_DIR).join(name);
        if !fresh.contains(&d) {
            let _ = std::fs::remove_dir_all(&d);
            fresh.push(d.clone());
        }
        d
    };
    vec![(TARGET_DIR_ENV.into(), dir.into_os_string())]
}

/// Whether a person approved this item (`merge approve`), alone or with another reason.
fn is_approved(it: &MergeItem) -> bool {
    it.reason.as_deref() == Some(APPROVED)
        || it
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with(&format!("{APPROVED};")))
}

/// The end of an item whose target checkout is in a person's hands: back to the queue, keeping
/// its approval.
fn requeue_waiting(it: &MergeItem, why: String) -> End {
    let why = format!("waiting: {why}; thrust never touches a person's checkout");
    End::Requeued(if is_approved(it) {
        format!("{APPROVED}; {why}")
    } else if it.reason.as_deref().is_some_and(|r| r.starts_with(HOLD_OK)) {
        format!("{HOLD_OK}; {why}")
    } else {
        why
    })
}

/// Why an item is held when its verify failed on build infrastructure on every try.
fn infra_hold(infra: &Infra, used: u32, task_id: &str) -> String {
    format!(
        "infra: verify failed on build infrastructure ({}), not on the task's code, again after {used} {} in a clean target dir; no fix task. Fix the environment, then thrust merge approve {task_id}",
        infra.kind.describe(),
        if used == 1 { "retry" } else { "retries" },
    )
}

/// Why an item is held when its verify could not run, after a retry in a clean target dir.
fn env_hold(exit: i32, task_id: &str) -> String {
    format!(
        "environment failure: verify exited {exit} (timeout, missing program or signal), again after a retry in a clean target dir; no fix task. Fix the environment, then thrust merge approve {task_id}"
    )
}

pub(super) fn short(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

fn report(it: &MergeItem, task: &Task, fix_task: Option<String>) -> ItemReport {
    ItemReport {
        item_id: it.id.clone(),
        task_id: it.task_id.clone(),
        key: task.key.clone(),
        state: it.state,
        reason: it.reason.clone(),
        fix_task,
    }
}

pub(super) fn message(tx: &Tx, board: &str, to: Option<&str>, body: &str) -> Result<()> {
    let at = tx.now();
    let id = Service::insert_message(tx, board, RUNNER_SESSION, to, body, &at)?;
    Service::event(
        tx,
        board,
        EventType::Message,
        json!({ "messageId": id, "to": to }),
        None,
        Some(RUNNER_SESSION),
    )?;
    Ok(())
}

/// Step 8: the item landed, the task is done (when it is still the reviewed claim), settle.
/// Also used by recovery for an item whose gated SHA already reached the target.
pub(crate) fn record_landed(
    svc: &Service<'_>,
    it: &MergeItem,
    note: Option<String>,
) -> Result<MergeItem> {
    svc.tx(|tx| {
        let i = queue::set_state_in(tx, &it.id, ItemState::Landed, note.as_deref())?;
        let t = must_task(tx, &it.task_id)?;
        if t.status == TaskStatus::Review && t.claim_token == Some(it.claim_token) {
            Service::write_evidence(
                tx,
                &t.id,
                RUNNER_SESSION,
                "merge",
                true,
                &json!({ "landed": i.gate_sha, "branch": i.branch }),
            )?;
            Service::set_status(
                tx,
                &t,
                TaskStatus::Done,
                StatusOpts {
                    clear_claim: true,
                    session: Some(RUNNER_SESSION),
                    ..Default::default()
                },
            )?;
            if let Some(root) = &i.fix_of {
                close_chain(tx, &i.board_id, root, &t.key)?;
            }
            outcome::record(tx, &i, &t, Outcome::Landed, i.reason.as_deref())?;
            Service::settle(tx, &t.board_id)?;
        }
        Ok(i)
    })
}

/// Promotes the landed task's memory against the commit that reached the target. A failure is
/// logged and the item stays quarantined: memory never changes the land result.
pub(crate) fn promote_landed(svc: &Service<'_>, repo: &Git, it: &MergeItem) {
    let Some(gate) = it.gate_sha.as_deref() else {
        crate::hooks::log_error(
            svc.store().path(),
            "merge",
            &format!("landed item {} has no gate sha; memory not promoted", it.id),
        );
        return;
    };
    if let Err(e) = crate::service::promote_at(svc, repo, &it.task_id, gate) {
        crate::hooks::log_error(svc.store().path(), "merge", &e.to_string());
    }
}

/// A fix landed: every failed task of its chain (the first task and earlier fixes) is done,
/// with reason `landed via <fix key>`, so their dependents unblock and the board can settle.
fn close_chain(tx: &Tx, board: &str, root: &str, fix_key: &str) -> Result<()> {
    let mut st = tx.prepare(
        "SELECT DISTINCT task_id FROM merge_items WHERE board_id = ?1
           AND (task_id = ?2 OR fix_of = ?2) AND state IN ('conflict', 'red')",
    )?;
    let mut ids: Vec<String> = st
        .query_map(thrust_store::rusqlite::params![board, root], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    ids.extend(fixes::joined_tasks(tx, board, &must_task(tx, root)?.key)?);
    let why = format!("landed via {fix_key}");
    for id in ids {
        let t = must_task(tx, &id)?;
        if t.status != TaskStatus::Failed {
            continue;
        }
        // failed -> review -> done: the transition table has no shorter way.
        let review = Service::set_status(
            tx,
            &t,
            TaskStatus::Review,
            StatusOpts {
                session: Some(RUNNER_SESSION),
                ..Default::default()
            },
        )?;
        Service::set_status(
            tx,
            &review,
            TaskStatus::Done,
            StatusOpts {
                reason: Some(&why),
                clear_claim: true,
                session: Some(RUNNER_SESSION),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

fn landed_note(adv: &Advanced, tip: &str, gate: &str, branch: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if let Advanced::FastForwarded(w) = adv {
        parts.push(format!("fast-forwarded in {}", w.display()));
    }
    if tip != gate {
        parts.push(format!(
            "{branch} has commits after the gated {} that did not land",
            short(gate)
        ));
    }
    parts
}

/// Caps `s` at `FIX_NOTE_CAP` characters, keeping its end.
fn cap_note(head: String, tail: &str) -> String {
    let room = FIX_NOTE_CAP.saturating_sub(head.chars().count());
    format!("{head}{}", tail_chars(tail, room))
}

fn conflict_note(target: &str, t0: &str, branch: &str, wt: &Path, paths: &[String]) -> String {
    let head = format!(
        "Merge conflict with {target} at {}. The conflict is committed with its markers on {branch} in {}; resolve them, commit, then task done.\nConflicted paths:\n",
        short(t0),
        wt.display()
    );
    let list: Vec<String> = paths.iter().map(|p| format!("- {p}")).collect();
    let mut out = head;
    for l in list {
        if out.chars().count() + l.chars().count() + 1 > FIX_NOTE_CAP {
            break;
        }
        out.push_str(&l);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

fn red_note(target: &str, t0: &str, branch: &str, tail: &str, hint: Option<&str>) -> String {
    let hint = hint.map(|h| format!("{h}\n")).unwrap_or_default();
    cap_note(
        format!(
            "Merge gate red on {branch} (twice), green on {target} at {}.\n{hint}Failure tail:\n",
            short(t0)
        ),
        tail,
    )
}

/// Paths for a note, at most a few, `<` escaped (they come from a diff).
fn holds_list(paths: &[String]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(5)
        .map(|p| p.replace('<', "&lt;"))
        .collect();
    let more = paths.len().saturating_sub(5);
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// Directories (relative, `/`-separated) under `root` that hold a `CACHEDIR.TAG`; a few levels
/// deep, never inside `.git`.
fn cachedir_dirs(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: u32, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = e.file_name();
            if name == ".git" {
                continue;
            }
            let p = e.path();
            if p.join("CACHEDIR.TAG").is_file() {
                if let Ok(rel) = p.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            } else if depth > 0 {
                walk(root, &p, depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, 3, &mut out);
    out.sort();
    out
}

/// The status rows `thrust merge status` prints: every item of `board` (or all), oldest first.
/// A running item whose runner died or stalled says so in its reason (the row is not changed),
/// and a waiting item whose branch is not finished work (its task is not done, or its tip is a
/// WIP commit) starts its reason with `incomplete:`.
pub fn status(svc: &Service<'_>, board: Option<&str>) -> Result<Vec<MergeItem>> {
    let mut items = queue::list(svc, board)?;
    for it in items.iter_mut().filter(|i| {
        matches!(
            i.state,
            ItemState::Queued | ItemState::AwaitingApproval | ItemState::Held
        )
    }) {
        let task = svc.read(|c| must_task(c, &it.task_id))?;
        let wt = task.review_worktree.as_deref().map(Path::new);
        if let Some(why) = super::incomplete_reason(task.status, wt) {
            it.reason = Some(match it.reason.take() {
                Some(r) => format!("incomplete: {why}; {r}"),
                None => format!("incomplete: {why}"),
            });
        }
    }
    if items.iter().any(|i| i.state == ItemState::Running) {
        let state = lock::inspect(svc.store().path(), jiff::Timestamp::now());
        for it in items.iter_mut().filter(|i| i.state == ItemState::Running) {
            if let Some(why) = stall(it, &state) {
                it.reason = Some(match it.reason.take() {
                    Some(r) => format!("stalled: {why}; {r}"),
                    None => format!("stalled: {why}"),
                });
            }
        }
    }
    Ok(items)
}

/// Why a running item makes no progress, if it does not.
fn stall(it: &MergeItem, lock: &LockState) -> Option<String> {
    let pid = it.runner_pid.and_then(|p| u32::try_from(p).ok());
    let runner = pid.map_or_else(|| "its runner".to_owned(), |p| format!("runner pid {p}"));
    match lock {
        LockState::Free => Some(format!(
            "{runner} is gone; the next trigger (or thrust merge run) recovers the item"
        )),
        LockState::Dead(h) => Some(format!(
            "the merge lock is held, but its recorded holder pid {} is gone",
            h.pid
        )),
        LockState::Stalled { holder, since } => Some(format!(
            "runner pid {} made no progress since {}; {}",
            holder.pid,
            crate::clock::iso(*since),
            if holder.detached {
                "the next trigger replaces it"
            } else {
                "stop it, then run thrust merge run"
            }
        )),
        // Another runner holds the lock: this item's runner died, and the next drain recovers it.
        LockState::Alive(Some(h))
            if pid.is_some_and(|p| p != h.pid && !crate::proc::pid_alive(p)) =>
        {
            Some(format!(
                "{runner} is gone; recovered once runner pid {} finishes",
                h.pid
            ))
        }
        LockState::Alive(_) => None,
    }
}

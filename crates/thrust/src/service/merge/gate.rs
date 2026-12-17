//! Step 5 of the queue (spec §5): the board's verify argv in the task worktree, the same
//! executor as `task verify`. Red is rerun once (green then is flaky), and red twice is checked
//! at the target's tip in a scratch detached worktree to tell owned red from base red. Exit 124,
//! 127 or 128 means the check could not run: an environment failure, held for a person.
//!
//! Speed: a verify result is kept in `verify_cache` under the tree it ran on and a key of the
//! argv plus the hashes of `rust-toolchain.toml` and `Cargo.lock` as they are on disk (either may
//! be ignored, so outside the tree). A known green skips the task's verify; the base check is
//! answered from the cache for a target tip already checked, green or red. Only a clean
//! worktree is keyed: changes outside HEAD make its tree a lie. A base red whose output reads as
//! build infrastructure is never kept. Each verify waits for a build slot ([`super::slots`]) and
//! every step, run or cached, lands in `gate_steps` with its time and exit code.
//!
//! The repo's `.thrust/commands.json`, read from the gate worktree, adds two steps before the
//! verify: `setup` once per worktree (marked in its git dir) and `related`, the related tests,
//! when [`commands::select`] picks them for the change. Without the file the gate is unchanged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thrust_core::commands::{self, Commands, Selection};
use thrust_git::{Git, worktree};
use thrust_store::rusqlite::{self, OptionalExtension};

use super::classify::{Verdict, classify};
use super::pool;
use super::slots::{self, Priority};
use super::{GateStep, MergeItem, WORKTREES_DIR, commit_of, git_err, main_worktree};
use crate::proc::{EXIT_SIGNAL, EXIT_SPAWN, EXIT_TIMEOUT, RunResult};
use crate::service::{DEFAULT_VERIFY_TIMEOUT, Result, Service, VERIFY_OUTPUT_TAIL, must_board};

/// The session name the merge runner writes evidence and messages as.
pub const RUNNER_SESSION: &str = "thrust-merge";

/// Files whose content changes a build and may live outside the tree, hashed into the cache key.
pub const KEY_FILES: [&str; 2] = ["rust-toolchain.toml", "Cargo.lock"];

/// Rows of `verify_cache` kept per repo; the oldest go first.
pub const CACHE_KEEP: i64 = 500;

/// The longest a gate verify waits for a build slot before it runs without one.
const SLOT_WAIT: Duration = DEFAULT_VERIFY_TIMEOUT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOutcome {
    /// Verify passed at `sha`; `flaky` when only the rerun did.
    Green { sha: String, flaky: bool },
    /// Red twice here, green at the target: the task's own failure.
    OwnedRed { tail: String },
    /// Red at the target too: nobody can merge until the base is fixed.
    BaseRed,
    /// The check could not run (timeout, missing program, signal).
    Env { exit: i32 },
}

/// What the gate needs from the runner.
pub struct GateCx<'a, 'v> {
    pub svc: &'a Service<'a>,
    pub argv: &'a [String],
    pub worktree: &'a Path,
    /// The repo, for the scratch worktree.
    pub repo: &'a Git,
    /// The target's SHA this gate runs against.
    pub t0: &'a str,
    pub verify: &'a mut (dyn FnMut(&[String], &Path) -> RunResult + 'v),
    /// Base results per target SHA, for this drain.
    pub base_cache: &'a mut HashMap<String, bool>,
}

/// What a verify result is cached under (`verify_cache`'s `tree` and `argv_json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    pub tree: String,
    /// The argv and the [`KEY_FILES`] hashes, as JSON.
    pub argv_json: String,
}

impl CacheKey {
    fn new(tree: String, argv: &[String], hashes: &[Option<String>; 2]) -> CacheKey {
        CacheKey {
            tree,
            argv_json: json!({
                "argv": argv,
                "rustToolchain": hashes[0],
                "cargoLock": hashes[1],
            })
            .to_string(),
        }
    }
}

pub(crate) fn is_env_failure(exit: i32) -> bool {
    matches!(exit, EXIT_TIMEOUT | EXIT_SPAWN | EXIT_SIGNAL)
}

/// The last `n` characters of `s`.
pub(crate) fn tail_chars(s: &str, n: usize) -> &str {
    if n == 0 {
        return "";
    }
    match s.char_indices().rev().nth(n - 1) {
        Some((i, _)) => &s[i..],
        None => s,
    }
}

fn ms_since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub fn run(cx: &mut GateCx<'_, '_>, item: &MergeItem) -> Result<GateOutcome> {
    let wt_git = Git::new(cx.worktree);
    // The SHA that is tested is the SHA that may land.
    let sha = commit_of(&wt_git, "HEAD")?;
    let board = cx.svc.read(|c| must_board(c, &item.board_id))?;
    let repo_key = board.repo_root;
    let key = worktree_key(&wt_git, cx.worktree, cx.argv);
    if let Some(k) = &key {
        let t = Instant::now();
        if let Some((true, ms)) = lookup(cx.svc, &repo_key, k)? {
            cached_step(cx, item, "verify", true, &sha, ms, t)?;
            return Ok(GateOutcome::Green { sha, flaky: false });
        }
    }
    // A bad commands file is no gate of its own: the board verify still decides.
    if let Ok(Some(c)) = commands::load(cx.worktree)
        && let Some(o) = repo_commands(cx, item, &c, &sha)?
    {
        return Ok(o);
    }
    let first = run_one(cx, item, cx.worktree, &sha, 1)?;
    if first.r.exit == 0 {
        if let Some(k) = &key {
            remember(cx.svc, &repo_key, k, true, first.ms)?;
        }
        return Ok(GateOutcome::Green { sha, flaky: false });
    }
    let exit = first.r.exit;
    if is_env_failure(exit) {
        return Ok(GateOutcome::Env { exit });
    }
    let second = run_one(cx, item, cx.worktree, &sha, 2)?;
    if second.r.exit == 0 {
        cx.svc.tx(|tx| {
            Service::write_evidence(
                tx,
                &item.task_id,
                RUNNER_SESSION,
                "merge",
                true,
                &json!({ "flaky": true, "sha": sha, "firstExit": first.r.exit }),
            )?;
            Ok(())
        })?;
        return Ok(GateOutcome::Green { sha, flaky: true });
    }
    let exit = second.r.exit;
    if is_env_failure(exit) {
        return Ok(GateOutcome::Env { exit });
    }
    let base_green = match cx.base_cache.get(cx.t0).copied() {
        Some(g) => {
            let t0 = cx.t0.to_owned();
            cached_step(cx, item, "base", g, &t0, 0, Instant::now())?;
            g
        }
        None => match check_base(cx, item, &repo_key)? {
            Base::Verdict(g) => g,
            // A check that cannot run keeps the failure: a person looks.
            Base::Env(exit) => return Ok(GateOutcome::Env { exit }),
        },
    };
    if base_green {
        Ok(GateOutcome::OwnedRed {
            tail: tail_chars(&second.r.output_tail, VERIFY_OUTPUT_TAIL).to_owned(),
        })
    } else {
        Ok(GateOutcome::BaseRed)
    }
}

/// The file in the worktree's git dir that says setup ran there, holding the setup argv.
const SETUP_MARKER: &str = "thrust-gate-setup";

/// The repo's own steps before the verify: `setup` once per gate worktree, then the related
/// tests when [`commands::select`] picks them for the change from `t0`. `Some` is the gate's
/// outcome when a step failed; `None` lets the verify run.
fn repo_commands(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    c: &Commands,
    sha: &str,
) -> Result<Option<GateOutcome>> {
    let wt_git = Git::new(cx.worktree);
    if let Some(setup) = &c.setup {
        let marker = wt_git
            .run(&["rev-parse", "--absolute-git-dir"])
            .ok()
            .map(|o| PathBuf::from(o.text().trim()).join(SETUP_MARKER));
        let want = json!(setup).to_string();
        let done = marker
            .as_ref()
            .and_then(|m| std::fs::read_to_string(m).ok())
            .is_some_and(|t| t == want);
        if !done {
            let r = repo_step(cx, item, "setup", setup, sha)?;
            if r.exit != 0 {
                // A worktree that cannot be set up is no verdict on the task: a person looks.
                return Ok(Some(GateOutcome::Env { exit: r.exit }));
            }
            if let Some(m) = &marker {
                let _ = std::fs::write(m, &want);
            }
        }
    }
    let changed = changed_files(&wt_git, cx.t0);
    let Selection::Related(argv) = commands::select(c, &changed) else {
        return Ok(None);
    };
    let r = repo_step(cx, item, "related", &argv, sha)?;
    if r.exit == 0 {
        return Ok(None);
    }
    if is_env_failure(r.exit) {
        return Ok(Some(GateOutcome::Env { exit: r.exit }));
    }
    Ok(Some(GateOutcome::OwnedRed {
        tail: tail_chars(&r.output_tail, VERIFY_OUTPUT_TAIL).to_owned(),
    }))
}

/// The repo paths changed between the merge base with `t0` and HEAD; empty when git cannot
/// say, which [`commands::select`] reads as the full suite.
fn changed_files(git: &Git, t0: &str) -> Vec<String> {
    let range = format!("{t0}...HEAD");
    match git.run(&["diff", "--name-only", "-z", "--no-renames", &range, "--"]) {
        Ok(out) => out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// One repo command run in a build slot, recorded as a `gate_steps` row named `step` and
/// through the timings seam.
fn repo_step(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    step: &str,
    argv: &[String],
    sha: &str,
) -> Result<RunResult> {
    let cwd = cx.worktree;
    let s = slotted(cx, argv, cwd);
    cx.svc.tx(|tx| {
        super::record_gate_step(
            tx,
            &item.id,
            &GateStep {
                step,
                ok: s.r.exit == 0,
                ms: s.ms,
                cached: false,
                detail: json!({
                    "exit": s.r.exit,
                    "sha": sha,
                    "argv": argv,
                    "slot": s.slot,
                    "slotWaitMs": s.wait_ms,
                }),
            },
        )
    })?;
    let _ = crate::service::timings::record_gate_output(
        cx.svc,
        &item.id,
        step,
        &s.r.output_tail,
        s.ms,
        s.r.exit,
    );
    Ok(s.r)
}

enum Base {
    Verdict(bool),
    Env(i32),
}

/// Green or red at the target's tip `t0`: from `verify_cache` when this tip was checked before,
/// else a run in a scratch worktree.
fn check_base(cx: &mut GateCx<'_, '_>, item: &MergeItem, repo_key: &str) -> Result<Base> {
    let key = base_key(cx.repo, cx.t0, cx.argv);
    let t0 = cx.t0.to_owned();
    if let Some(k) = &key {
        let t = Instant::now();
        if let Some((ok, ms)) = lookup(cx.svc, repo_key, k)? {
            cached_step(cx, item, "base", ok, &t0, ms, t)?;
            cx.base_cache.insert(t0, ok);
            return Ok(Base::Verdict(ok));
        }
    }
    let (run, dir) = run_at_base(cx, item)?;
    if is_env_failure(run.r.exit) {
        return Ok(Base::Env(run.r.exit));
    }
    let ok = run.r.exit == 0;
    cx.base_cache.insert(t0, ok);
    // A red that reads as build infrastructure is no verdict on the base: never kept.
    let keep = ok || matches!(classify(&run.r.output_tail, &dir), Verdict::Red);
    if let Some(k) = key.as_ref().filter(|_| keep) {
        remember(cx.svc, repo_key, k, ok, run.ms)?;
    }
    Ok(Base::Verdict(ok))
}

/// The cache key of the clean worktree `dir` at HEAD; `None` when it has changes outside HEAD
/// (tracked or untracked) or git cannot say.
pub(crate) fn worktree_key(git: &Git, dir: &Path, argv: &[String]) -> Option<CacheKey> {
    let status = git
        .run(&["status", "--porcelain", "-z", "--untracked-files=normal"])
        .ok()?;
    if !status.stdout.is_empty() {
        return None;
    }
    let tree = git
        .run(&["rev-parse", "--verify", "-q", "HEAD^{tree}"])
        .ok()?
        .text()
        .trim()
        .to_owned();
    let mut hashes: [Option<String>; 2] = [None, None];
    for (h, f) in hashes.iter_mut().zip(KEY_FILES) {
        if dir.join(f).is_file() {
            let out = git.run(&["hash-object", "--", f]).ok()?;
            *h = Some(out.text().trim().to_owned());
        }
    }
    Some(CacheKey::new(tree, argv, &hashes))
}

/// The cache key of the commit `t0`, as a fresh checkout of it has the [`KEY_FILES`].
fn base_key(repo: &Git, t0: &str, argv: &[String]) -> Option<CacheKey> {
    let tree = repo
        .run(&["rev-parse", "--verify", "-q", &format!("{t0}^{{tree}}")])
        .ok()?
        .text()
        .trim()
        .to_owned();
    let out = repo
        .run(&["ls-tree", "-z", t0, "--", KEY_FILES[0], KEY_FILES[1]])
        .ok()?;
    let mut hashes: [Option<String>; 2] = [None, None];
    for entry in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        // `<mode> <type> <hash>\t<path>`
        if let Some((meta, path)) = entry.split_once('\t')
            && let [_, "blob", hash] = meta.split(' ').collect::<Vec<_>>()[..]
            && let Some(i) = KEY_FILES.iter().position(|f| *f == path)
        {
            hashes[i] = Some(hash.to_owned());
        }
    }
    Some(CacheKey::new(tree, argv, &hashes))
}

/// The cached result under `k`: whether it was green, and how long the verify took.
pub(crate) fn lookup(
    svc: &Service<'_>,
    repo_key: &str,
    k: &CacheKey,
) -> Result<Option<(bool, u64)>> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT ok, ms FROM verify_cache
             WHERE repo_key = ?1 AND tree = ?2 AND argv_json = ?3",
            rusqlite::params![repo_key, k.tree, k.argv_json],
            |r| {
                let ms: i64 = r.get(1)?;
                Ok((r.get(0)?, u64::try_from(ms).unwrap_or(0)))
            },
        )
        .optional()?)
    })
}

/// Records a verify result under `k`, keeping the newest [`CACHE_KEEP`] rows of the repo.
pub(crate) fn remember(
    svc: &Service<'_>,
    repo_key: &str,
    k: &CacheKey,
    ok: bool,
    ms: u64,
) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "INSERT OR REPLACE INTO verify_cache (repo_key, tree, argv_json, ok, ms, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                repo_key,
                k.tree,
                k.argv_json,
                ok,
                i64::try_from(ms).unwrap_or(i64::MAX),
                tx.now()
            ],
        )?;
        tx.execute(
            "DELETE FROM verify_cache WHERE repo_key = ?1 AND rowid NOT IN (
               SELECT rowid FROM verify_cache WHERE repo_key = ?1
               ORDER BY at DESC, rowid DESC LIMIT ?2)",
            rusqlite::params![repo_key, CACHE_KEEP],
        )?;
        Ok(())
    })
}

/// A step answered without running: `verify` evidence marked cached, and its `gate_steps` row.
fn cached_step(
    cx: &GateCx<'_, '_>,
    item: &MergeItem,
    step: &str,
    ok: bool,
    sha: &str,
    cached_ms: u64,
    since: Instant,
) -> Result<()> {
    let run = if step == "base" { 3 } else { 1 };
    // A cached red's exit code is not kept.
    let exit = if ok { json!(0) } else { Value::Null };
    cx.svc.tx(|tx| {
        Service::write_evidence(
            tx,
            &item.task_id,
            RUNNER_SESSION,
            "verify",
            ok,
            &json!({
                "argv": cx.argv,
                "exitCode": exit,
                "gate": true,
                "cached": true,
                "sha": sha,
                "run": run,
            }),
        )?;
        super::record_gate_step(
            tx,
            &item.id,
            &GateStep {
                step,
                ok,
                ms: ms_since(since),
                cached: true,
                detail: json!({ "exit": exit, "sha": sha, "run": run, "cachedMs": cached_ms }),
            },
        )
    })
}

/// One verify run and how long it took.
struct Timed {
    r: RunResult,
    ms: u64,
}

/// One run in a build slot: the result, its time, the slot taken and the wait for it.
struct Slotted {
    r: RunResult,
    ms: u64,
    slot: Value,
    wait_ms: u64,
}

fn slotted(cx: &mut GateCx<'_, '_>, argv: &[String], cwd: &Path) -> Slotted {
    let waited = Instant::now();
    let slot = slots::acquire(
        &slots::dir(cx.svc.store().path()),
        slots::count(),
        Priority::Gate,
        SLOT_WAIT,
    );
    let wait_ms = ms_since(waited);
    // The cap saves memory; it never stops a merge. No slot in time, or none to be had: run.
    let note = match &slot {
        Ok(Some(s)) => json!(s.index()),
        Ok(None) => json!("timeout"),
        Err(e) => json!(format!("error: {e}")),
    };
    let started = Instant::now();
    let r = (cx.verify)(argv, cwd);
    let ms = ms_since(started);
    drop(slot);
    Slotted {
        r,
        ms,
        slot: note,
        wait_ms,
    }
}

/// One verify run in a build slot, recorded as `verify` evidence on the task and as a
/// `gate_steps` row of the item.
fn run_one(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    cwd: &Path,
    sha: &str,
    run: u32,
) -> Result<Timed> {
    let argv = cx.argv;
    let Slotted {
        r,
        ms,
        slot: slot_note,
        wait_ms,
    } = slotted(cx, argv, cwd);
    let step = match run {
        1 => "verify",
        2 => "verify_rerun",
        _ => "base",
    };
    cx.svc.tx(|tx| {
        Service::write_evidence(
            tx,
            &item.task_id,
            RUNNER_SESSION,
            "verify",
            r.exit == 0,
            &json!({
                "argv": cx.argv,
                "exitCode": r.exit,
                "output": tail_chars(&r.output_tail, VERIFY_OUTPUT_TAIL),
                "gate": true,
                "sha": sha,
                "run": run,
                "ms": ms,
            }),
        )?;
        super::record_gate_step(
            tx,
            &item.id,
            &GateStep {
                step,
                ok: r.exit == 0,
                ms,
                cached: false,
                detail: json!({
                    "exit": r.exit,
                    "sha": sha,
                    "run": run,
                    "slot": slot_note,
                    "slotWaitMs": wait_ms,
                }),
            },
        )
    })?;
    // Per-test timings are advisory: a failure to record them never stops a merge.
    let _ = crate::service::timings::record_gate_output(
        cx.svc,
        &item.id,
        step,
        &r.output_tail,
        ms,
        r.exit,
    );
    Ok(Timed { r, ms })
}

/// Verify at `t0`: in the pool's persistent base slot when the pool is on and the slot is free,
/// else in a scratch detached worktree, removed afterwards. Returns the run and where it ran.
fn run_at_base(cx: &mut GateCx<'_, '_>, item: &MergeItem) -> Result<(Timed, PathBuf)> {
    let main = main_worktree(cx.repo)?;
    if pool::enabled(&main)
        && let Some(slot) = pool::base_slot(cx.repo, &main, cx.t0)
    {
        let t0 = cx.t0.to_owned();
        let r = run_one(cx, item, &slot.path, &t0, 3);
        return Ok((r?, slot.path.clone()));
    }
    let short: String = cx.t0.chars().take(12).collect();
    let dir = main.join(WORKTREES_DIR).join(format!(".base-{short}"));
    let p = dir.to_string_lossy().into_owned();
    if dir.exists() {
        let _ = worktree::remove(cx.repo, &dir, true);
    }
    let _ = cx.repo.run_admin(&["worktree", "prune"]);
    cx.repo
        .run_admin(&["worktree", "add", "-q", "--detach", "--", &p, cx.t0])
        .map_err(git_err)?;
    let t0 = cx.t0.to_owned();
    let r = run_one(cx, item, &dir, &t0, 3);
    let _ = worktree::remove(cx.repo, &dir, true);
    Ok((r?, dir))
}

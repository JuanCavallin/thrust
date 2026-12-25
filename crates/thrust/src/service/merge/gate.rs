//! Step 5 of the queue (spec §5): the board's verify argv in the task worktree, the same
//! executor as `task verify`. Red is rerun once (green then is flaky), and red twice is checked
//! at the target's tip in a scratch detached worktree to tell owned red from base red. Exit 124,
//! 127 or 128 means the check could not run: an environment failure, held for a person.
//!
//! When a red's cargo output names its failing tests ([`rerun_targets`]), only those are rerun,
//! up to [`TEST_RERUNS`] times (`cargo nextest run --retries` when cargo-nextest is on PATH,
//! else `cargo test <target> -- <ids> --exact`), and the base check runs only them too, cached
//! per tip. A green rerun is flaky; when the verify stops at the first failing target (no
//! `--no-fail-fast`), one whole run first says the targets it never reached are green. Output
//! without test ids (a build error, a doctest, a non-cargo verify) takes the whole-verify path.
//! A failing test that does not exist at the base (the task added it) is not run there and
//! counts for neither verdict: it is rerun in the task's worktree only; when no failing test is
//! at the base, the whole base check answers.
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
//! when [`commands::select`] picks them for the change. A red `related` ends the gate only when
//! its failing tests stay red on a rerun and the target answers for them; else the verify
//! decides. Without the file the gate is unchanged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use thrust_core::commands::{self, Commands, Selection};
use thrust_core::digest::{RerunTarget, rerun_targets, run_counts};
use thrust_git::{Git, worktree};
use thrust_store::rusqlite::{self, OptionalExtension};

use super::classify::{Verdict, classify};
use super::pool;
use super::slots::{self, Priority};
use super::{GateStep, MergeItem, WORKTREES_DIR, commit_of, git_err, main_worktree};
use crate::proc::{EXIT_SIGNAL, EXIT_SPAWN, EXIT_TIMEOUT, RunResult};
use crate::service::structure;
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
    /// The task's own failure: red twice here and green at the target, or a structure violation.
    OwnedRed {
        tail: String,
        split: Vec<String>,
        structure: bool,
    },
    /// Red at the target too: nobody can merge until the base is fixed.
    BaseRed,
    /// The check could not run (timeout, missing program, signal).
    Env { exit: i32 },
}

/// What the gate needs from the runner.
pub struct GateCx<'a, 'v> {
    pub svc: &'a Service<'a>,
    pub argv: &'a [String],
    /// `argv` is a check workers must not see: records leave out the command.
    pub private: bool,
    pub worktree: &'a Path,
    /// The repo, for the scratch worktree.
    pub repo: &'a Git,
    /// The target's SHA this gate runs against.
    pub t0: &'a str,
    pub verify: &'a mut (dyn FnMut(&[String], &Path) -> RunResult + 'v),
    /// Base results per target SHA, for this drain.
    pub base_cache: &'a mut HashMap<String, bool>,
}

impl GateCx<'_, '_> {
    /// `argv` as a record may show it.
    fn shown(&self, argv: &[String]) -> Value {
        if self.private {
            json!(["merge", "check"])
        } else {
            json!(argv)
        }
    }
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

/// The structure guide's verdict, recorded as a `structure` step when the target has a guide.
fn structure_step(
    cx: &GateCx<'_, '_>,
    item: &MergeItem,
    git: &Git,
    sha: &str,
) -> Result<Option<structure::Red>> {
    let t = Instant::now();
    let Some(guide) = structure::load_at(git, cx.t0)? else {
        return Ok(None);
    };
    // An invalid guide checks nothing (the landing's note says why), so the step says so.
    let (red, detail) = match guide {
        Ok(guide) => (
            structure::gate(git, &guide, cx.t0, sha)?,
            json!({ "sha": sha }),
        ),
        Err(_) => (None, json!({ "sha": sha, "skipped": "invalid guide" })),
    };
    cx.svc.tx(|tx| {
        super::record_gate_step(
            tx,
            &item.id,
            &GateStep {
                step: "structure",
                ok: red.is_none(),
                ms: ms_since(t),
                cached: false,
                detail,
            },
        )
    })?;
    Ok(red)
}

pub fn run(cx: &mut GateCx<'_, '_>, item: &MergeItem) -> Result<GateOutcome> {
    let wt_git = Git::new(cx.worktree);
    // The SHA that is tested is the SHA that may land.
    let sha = commit_of(&wt_git, "HEAD")?;
    let board = cx.svc.read(|c| must_board(c, &item.board_id))?;
    let repo_key = board.repo_root;
    // Before the verify cache: a cached green must not hide a violation. No base rerun, since
    // the check already compares with the target.
    if let Some(red) = structure_step(cx, item, &wt_git, &sha)? {
        return Ok(GateOutcome::OwnedRed {
            tail: red.report,
            split: red.split,
            structure: true,
        });
    }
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
        && let Some(o) = repo_commands(cx, item, &repo_key, &c, &sha)?
    {
        return Ok(o);
    }
    let first = run_one(cx, item, cx.worktree, &sha, 1)?;
    if first.r.exit == 0 {
        let out = green(cx, item, &repo_key, sha, false)?;
        if let (Some(k), GateOutcome::Green { .. }) = (&key, &out) {
            remember(cx.svc, &repo_key, k, true, first.ms)?;
        }
        return Ok(out);
    }
    let exit = first.r.exit;
    if is_env_failure(exit) {
        return Ok(GateOutcome::Env { exit });
    }
    let flaky = |cx: &GateCx<'_, '_>, tests: Option<&[String]>| {
        cx.svc.tx(|tx| {
            let mut data = json!({ "flaky": true, "sha": sha, "firstExit": first.r.exit });
            if let Some(t) = tests {
                data["tests"] = json!(t);
            }
            Service::write_evidence(tx, &item.task_id, RUNNER_SESSION, "merge", true, &data)?;
            Ok(())
        })
    };
    // The failing tests alone, when the output names them; else (or when the rerun cannot say)
    // the whole verify again.
    let targets = rerun_targets(&first.r.output_tail);
    let mut red: Option<(String, Option<Vec<RerunTarget>>)> = None;
    if let Some(t) = &targets {
        match targeted(cx, item, &sha, t)? {
            Targeted::Green => {
                // A verify that stops at the first failing target never ran the rest: one
                // whole run says the rest is green too.
                if fails_slow(cx.argv) {
                    flaky(cx, Some(&ids(t)))?;
                    return green(cx, item, &repo_key, sha, true);
                }
            }
            Targeted::Red => red = Some((first.r.output_tail.clone(), Some(t.clone()))),
            Targeted::Env(exit) => return Ok(GateOutcome::Env { exit }),
            Targeted::Unusable => {}
        }
    }
    let (red_tail, base_targets) = match red {
        Some(r) => r,
        None => {
            let second = run_one(cx, item, cx.worktree, &sha, 2)?;
            if second.r.exit == 0 {
                flaky(cx, None)?;
                return green(cx, item, &repo_key, sha, true);
            }
            let exit = second.r.exit;
            if is_env_failure(exit) {
                return Ok(GateOutcome::Env { exit });
            }
            (second.r.output_tail, None)
        }
    };
    let mut base = None;
    if let Some(t) = &base_targets {
        base = match targeted_base(cx, item, &repo_key, t)? {
            Base::Verdict(g) => Some(g),
            Base::Env(exit) => return Ok(GateOutcome::Env { exit }),
            Base::Unusable => None,
        };
    }
    let base_green = match base {
        Some(g) => g,
        None => match cx.base_cache.get(cx.t0).copied() {
            Some(g) => {
                let t0 = cx.t0.to_owned();
                cached_step(cx, item, "base", g, &t0, 0, Instant::now())?;
                g
            }
            None => match check_base(cx, item, &repo_key)? {
                Base::Verdict(g) => g,
                // A check that cannot run keeps the failure: a person looks.
                Base::Env(exit) => return Ok(GateOutcome::Env { exit }),
                Base::Unusable => unreachable!("a whole base check always gives a verdict"),
            },
        },
    };
    if base_green {
        Ok(GateOutcome::OwnedRed {
            tail: tail_chars(&red_tail, VERIFY_OUTPUT_TAIL).to_owned(),
            split: Vec::new(),
            structure: false,
        })
    } else {
        Ok(GateOutcome::BaseRed)
    }
}

/// The outcome of a verify that passed in the task's worktree at `sha`. Ignored files lying there
/// (a fixture `.gitignore` hides, never committed) can be why it passed, and would leave the
/// target red for every later task; with any, the verify must also pass in a clean checkout of
/// `sha`. A clean checkout of the target that is red too says this repo cannot be checked that way
/// (it needs installed modules, say), and the worktree's green stands.
fn green(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    repo_key: &str,
    sha: String,
    flaky: bool,
) -> Result<GateOutcome> {
    let loose = loose_ignored(cx.worktree);
    if loose.is_empty() {
        return Ok(GateOutcome::Green { sha, flaky });
    }
    let repo = cx.repo;
    let (clean, _) = at_commit(repo, &sha, Slot::Base, |dir| {
        run_one(cx, item, dir, &sha, 4)
    })?;
    if clean.r.exit == 0 {
        return Ok(GateOutcome::Green { sha, flaky });
    }
    if is_env_failure(clean.r.exit) {
        return Ok(GateOutcome::Env { exit: clean.r.exit });
    }
    let base_green = match cx.base_cache.get(cx.t0).copied() {
        Some(g) => g,
        None => match check_base(cx, item, repo_key)? {
            Base::Verdict(g) => g,
            Base::Env(exit) => return Ok(GateOutcome::Env { exit }),
            Base::Unusable => unreachable!("a whole base check always gives a verdict"),
        },
    };
    if !base_green {
        return Ok(GateOutcome::Green { sha, flaky });
    }
    let shown: Vec<&str> = loose.iter().take(LOOSE_SHOWN).map(String::as_str).collect();
    let more = match loose.len().saturating_sub(LOOSE_SHOWN) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let why = format!(
        "\nThe check passes in the task's worktree and fails in a clean checkout of the same \
         commit. Ignored files that were never committed: {}{more}. For each one the check \
         needs: rename it to a name git does not ignore and commit it, or get its `.gitignore` \
         changed.",
        shown.join(", ")
    );
    let out = tail_chars(
        &clean.r.output_tail,
        VERIFY_OUTPUT_TAIL.saturating_sub(why.chars().count()),
    );
    Ok(GateOutcome::OwnedRed {
        tail: format!("{out}{why}"),
        split: Vec::new(),
        structure: false,
    })
}

/// How many ignored files a red names.
const LOOSE_SHOWN: usize = 10;

/// Ignored files in `dir` outside ignored directories (`target/`, `node_modules/`) and the files
/// the cache key already covers. None when git cannot say: the worktree's verdict stands.
fn loose_ignored(dir: &Path) -> Vec<String> {
    let git = Git::new(dir);
    let args = [
        "status",
        "--porcelain",
        "-z",
        "--ignored=matching",
        "--untracked-files=all",
    ];
    let Ok(out) = git.run(&args) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter_map(|l| l.strip_prefix("!! "))
        .filter(|p| !p.ends_with('/') && !KEY_FILES.contains(p))
        .map(str::to_owned)
        .collect()
}

/// How many times a failing test is rerun in the task's worktree.
pub const TEST_RERUNS: u32 = 2;

/// Whether `cargo-nextest` is on PATH: targeted reruns then use `cargo nextest run --retries`.
pub fn nextest_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path)
        .any(|d| d.join("cargo-nextest").is_file() || d.join("cargo-nextest.exe").is_file())
}

/// Whether the verify runs every test target even when one fails (`--no-fail-fast`), so a
/// failing target's green rerun leaves nothing untested.
fn fails_slow(argv: &[String]) -> bool {
    argv.iter().any(|a| a == "--no-fail-fast")
}

fn ids(targets: &[RerunTarget]) -> Vec<String> {
    targets.iter().flat_map(|t| t.tests.clone()).collect()
}

/// Where a targeted run is: the task's worktree (reruns until green), or the target's tip
/// (once each).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Where {
    Task,
    Base,
}

/// The argv that runs just `t`'s tests: `cargo nextest run` (retrying in the task's worktree)
/// when cargo-nextest is on PATH, else `cargo test <selector> -- <ids> --exact`.
pub fn rerun_argv(t: &RerunTarget, nextest: bool, at_base: bool) -> Vec<String> {
    let mut argv: Vec<String> = vec!["cargo".into()];
    if nextest {
        argv.extend(["nextest".into(), "run".into(), "--no-fail-fast".into()]);
        if at_base {
            // A test the task added is not at the base: none to run passes the command, and
            // `targeted_in` then reads that as no evidence about the base, not as green.
            argv.push("--no-tests=pass".into());
        } else {
            argv.push(format!("--retries={}", TEST_RERUNS - 1));
        }
        argv.extend(t.selector.iter().cloned());
        let filter: Vec<String> = t.tests.iter().map(|id| format!("test(={id})")).collect();
        argv.extend(["-E".into(), filter.join(" | ")]);
    } else {
        argv.push("test".into());
        argv.extend(t.selector.iter().cloned());
        argv.push("--".into());
        argv.extend(t.tests.iter().cloned());
        argv.push("--exact".into());
    }
    argv
}

enum Targeted {
    /// Every target's tests passed.
    Green,
    /// Some target's tests failed every time.
    Red,
    /// A run timed out or was killed.
    Env(i32),
    /// A run's output does not show the tests ran (a wrong selector, a missing cargo): the
    /// whole verify decides instead.
    Unusable,
}

/// Runs the failing tests of each target in `cwd`: in the task's worktree up to
/// [`TEST_RERUNS`] times until green (one nextest run retries itself), at the base once.
fn targeted_in(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    cwd: &Path,
    sha: &str,
    targets: &[RerunTarget],
    at: Where,
) -> Result<Targeted> {
    let nextest = nextest_on_path();
    let tries = if nextest || at == Where::Base {
        1
    } else {
        TEST_RERUNS
    };
    let mut all_green = true;
    // Targets that gave a verdict; at the base, one whose tests are not there gives none.
    let mut decided = 0;
    for t in targets {
        let argv = rerun_argv(t, nextest, at == Where::Base);
        let mut green = false;
        let mut missing = false;
        for attempt in 1..=tries {
            let s = slotted(cx, &argv, cwd);
            let step = if at == Where::Base {
                "base"
            } else {
                "verify_rerun"
            };
            let counts = run_counts(&s.r.output_tail);
            let ok = s.r.exit == 0;
            let none_ran = counts.is_none_or(|(run, _)| run == 0);
            cx.svc.tx(|tx| {
                super::record_gate_step(
                    tx,
                    &item.id,
                    &GateStep {
                        step,
                        ok,
                        ms: s.ms,
                        cached: false,
                        detail: json!({
                            "exit": s.r.exit,
                            "sha": sha,
                            "targeted": true,
                            "missing": at == Where::Base && ok && none_ran,
                            "argv": cx.shown(&argv),
                            "tests": t.tests,
                            "attempt": attempt,
                            "slot": s.slot,
                            "slotWaitMs": s.wait_ms,
                        }),
                    },
                )
            })?;
            // Per-test results (the flake signal) are advisory, as for a whole run.
            let _ = crate::service::timings::record_gate_output(
                cx.svc,
                &item.id,
                step,
                &s.r.output_tail,
                s.ms,
                s.r.exit,
            );
            if s.r.exit == EXIT_SPAWN {
                return Ok(Targeted::Unusable);
            }
            if is_env_failure(s.r.exit) {
                return Ok(Targeted::Env(s.r.exit));
            }
            // Green counts when tests ran (or, at the base, when the command passed: a test
            // the task added is not there); red only when the output shows a test failed.
            let usable = match (ok, counts) {
                (true, Some((run, _))) => run > 0 || at == Where::Base,
                (true, None) => at == Where::Base,
                (false, Some((_, failed))) => failed > 0,
                (false, None) => false,
            };
            if !usable {
                return Ok(Targeted::Unusable);
            }
            if ok {
                // A base run that ran nothing: the tests are not at the base, so it says
                // nothing about the base (they are rerun in the task's worktree only).
                missing = at == Where::Base && none_ran;
                green = true;
                break;
            }
        }
        if missing {
            continue;
        }
        decided += 1;
        if !green {
            all_green = false;
            if at == Where::Task {
                // One target red after every rerun is red enough.
                break;
            }
        }
    }
    if decided == 0 && at == Where::Base {
        // Nothing at the base to judge: the whole base check decides.
        return Ok(Targeted::Unusable);
    }
    Ok(if all_green {
        Targeted::Green
    } else {
        Targeted::Red
    })
}

/// The failing tests rerun in the task's worktree.
fn targeted(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    sha: &str,
    targets: &[RerunTarget],
) -> Result<Targeted> {
    let wt = cx.worktree;
    targeted_in(cx, item, wt, sha, targets, Where::Task)
}

/// The failing tests alone at the target's tip `t0`: from `verify_cache` (keyed by the tip's
/// tree and the targeted argvs) or the per-drain cache when this tip ran them before, else a
/// run at the base. A red that reads as build infrastructure is never kept.
fn targeted_base(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    repo_key: &str,
    targets: &[RerunTarget],
) -> Result<Base> {
    let nextest = nextest_on_path();
    let argvs: Vec<Vec<String>> = targets
        .iter()
        .map(|t| rerun_argv(t, nextest, true))
        .collect();
    let flat = vec!["targeted".to_owned(), json!(argvs).to_string()];
    let t0 = cx.t0.to_owned();
    let drain_key = format!("{t0} {}", flat[1]);
    if let Some(g) = cx.base_cache.get(&drain_key).copied() {
        cached_step(cx, item, "base", g, &t0, 0, Instant::now())?;
        return Ok(Base::Verdict(g));
    }
    let key = base_key(cx.repo, cx.t0, &flat);
    if let Some(k) = &key {
        let t = Instant::now();
        if let Some((ok, ms)) = lookup(cx.svc, repo_key, k)? {
            cached_step(cx, item, "base", ok, &t0, ms, t)?;
            cx.base_cache.insert(drain_key, ok);
            return Ok(Base::Verdict(ok));
        }
    }
    let started = Instant::now();
    let (r, _) = at_base(cx, |cx, dir| {
        targeted_in(cx, item, dir, &t0, targets, Where::Base)
    })?;
    let ms = ms_since(started);
    let ok = match r {
        Targeted::Green => true,
        Targeted::Red => false,
        Targeted::Env(exit) => return Ok(Base::Env(exit)),
        Targeted::Unusable => return Ok(Base::Unusable),
    };
    // Red at the base came from test output (`failed > 0`), never from a build that broke, so
    // the verdict is kept.
    cx.base_cache.insert(drain_key, ok);
    if let Some(k) = &key {
        remember(cx.svc, repo_key, k, ok, ms)?;
    }
    Ok(Base::Verdict(ok))
}

/// The file in the worktree's git dir that says setup ran there, holding the setup argv.
const SETUP_MARKER: &str = "thrust-gate-setup";

/// The repo's own steps before the verify: `setup` once per gate worktree, then the related
/// tests when [`commands::select`] picks them for the change from `t0`. A red related step gets
/// the verify's care: its failing tests are rerun here, then run at the target. `Some` is the
/// gate's outcome when that settles it; `None` lets the verify run, also when a red proves
/// nothing (a flake, a build error, tests the target does not have).
fn repo_commands(
    cx: &mut GateCx<'_, '_>,
    item: &MergeItem,
    repo_key: &str,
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
    // Without test ids (a build error, a runner that is not cargo) there is nothing to rerun.
    let Some(targets) = rerun_targets(&r.output_tail) else {
        return Ok(None);
    };
    match targeted(cx, item, sha, &targets)? {
        Targeted::Red => {}
        Targeted::Green => {
            // `relatedSha`, not `sha`: the drift report reads a flaky `sha` as "the verify of
            // this commit recovered", and that verify has not run yet.
            let data = json!({
                "flaky": true,
                "step": "related",
                "relatedSha": sha,
                "firstExit": r.exit,
                "tests": ids(&targets),
            });
            cx.svc.tx(|tx| {
                Service::write_evidence(tx, &item.task_id, RUNNER_SESSION, "merge", true, &data)?;
                Ok(())
            })?;
            return Ok(None);
        }
        Targeted::Env(exit) => return Ok(Some(GateOutcome::Env { exit })),
        Targeted::Unusable => return Ok(None),
    }
    Ok(match targeted_base(cx, item, repo_key, &targets)? {
        Base::Verdict(true) => Some(GateOutcome::OwnedRed {
            tail: tail_chars(&r.output_tail, VERIFY_OUTPUT_TAIL).to_owned(),
            split: Vec::new(),
            structure: false,
        }),
        Base::Verdict(false) => Some(GateOutcome::BaseRed),
        Base::Env(exit) => Some(GateOutcome::Env { exit }),
        // The tests are not at the target: no verdict from here.
        Base::Unusable => None,
    })
}

/// The repo paths changed between the merge base with `t0` and HEAD; empty when git cannot
/// say, which [`commands::select`] reads as the full suite.
pub(crate) fn changed_files(git: &Git, t0: &str) -> Vec<String> {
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
                    "argv": cx.shown(argv),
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
    /// A targeted check whose output does not show the tests ran.
    Unusable,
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
    let (run, dir) = at_base(cx, |cx, dir| {
        let t0 = cx.t0.to_owned();
        run_one(cx, item, dir, &t0, 3)
    })?;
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
                "argv": cx.shown(cx.argv),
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
        4 => "verify_clean",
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
                "argv": cx.shown(cx.argv),
                "exitCode": r.exit,
                // A green run's output only names the tests that ran.
                "output": if cx.private && r.exit == 0 {
                    ""
                } else {
                    tail_chars(&r.output_tail, VERIFY_OUTPUT_TAIL)
                },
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

/// `f` run at `t0`: in the pool's persistent base slot when the pool is on and the slot is free,
/// else in a scratch detached worktree, removed afterwards. Returns its result and where it ran.
fn at_base<T>(
    cx: &mut GateCx<'_, '_>,
    f: impl FnOnce(&mut GateCx<'_, '_>, &Path) -> Result<T>,
) -> Result<(T, PathBuf)> {
    let (repo, t0) = (cx.repo, cx.t0);
    at_commit(repo, t0, Slot::Base, |dir| f(cx, dir))
}

/// Which persistent pool slot a run at a commit prefers.
#[derive(Clone, Copy)]
pub(super) enum Slot {
    /// The base check's.
    Base,
    /// A batch's integration branch.
    Batch,
    /// A checkup's look at the target ([`super::checkup`]): never a pool slot, which the
    /// gate may want meanwhile.
    Checkup,
}

/// `f` run in a detached worktree at `rev`: the pool's persistent slot when the pool is on and
/// the slot is free, else a scratch worktree under `.thrust/worktrees`, removed afterwards.
/// Returns its result and where it ran. A slot keeps its build output, so the next run starts
/// warm; a scratch worktree builds from nothing.
pub(super) fn at_commit<T>(
    repo: &Git,
    rev: &str,
    slot: Slot,
    f: impl FnOnce(&Path) -> Result<T>,
) -> Result<(T, PathBuf)> {
    let main = main_worktree(repo)?;
    if pool::enabled(&main) {
        let held = match slot {
            Slot::Base => pool::base_slot(repo, &main, rev),
            Slot::Batch => pool::batch_slot(repo, &main, rev),
            Slot::Checkup => None,
        };
        if let Some(slot) = held {
            let r = f(&slot.path);
            return Ok((r?, slot.path.clone()));
        }
    }
    let short: String = rev.chars().take(12).collect();
    let prefix = match slot {
        Slot::Base => ".base-",
        Slot::Batch => ".batch-",
        Slot::Checkup => ".checkup-",
    };
    let dir = main.join(WORKTREES_DIR).join(format!("{prefix}{short}"));
    let p = dir.to_string_lossy().into_owned();
    if dir.exists() {
        let _ = worktree::remove(repo, &dir, true);
    }
    let _ = repo.run_admin(&["worktree", "prune"]);
    repo.run_admin(&["worktree", "add", "-q", "--detach", "--", &p, rev])
        .map_err(git_err)?;
    let r = f(&dir);
    let _ = worktree::remove(repo, &dir, true);
    Ok((r?, dir))
}

//! After a landing, close the queued tasks whose criteria the landing already satisfied
//! (`merge.closeSatisfied` in `.thrust/settings.json`, off by default). The criterion tests of
//! ready, unclaimed tasks run in a scratch detached worktree at the new tip, at most
//! [`MAX_PARALLEL`] at once and [`TEST_BUDGET`] each. A task whose tests all pass there, with at
//! least one failing at the old tip, is done with a note and no session; a task with only some
//! passing gets a note for the next replan. Nothing here ever stops a merge.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use thrust_core::setup::Settings;
use thrust_core::state::TaskStatus;
use thrust_git::{Git, worktree};
use thrust_store::{EventType, Tx};

use super::{WORKTREES_DIR, ensure_excluded, git_err, main_worktree};
use crate::gate::shell::{self, Dialect, ShellVerdict};
use crate::proc::RunResult;
use crate::service::setup::SETTINGS_FILE;
use crate::service::{
    Board, NOTE_CAP, Result, Service, StatusOpts, Task, TaskPatch, list_tasks, must_board,
    must_task,
};

/// The most one criterion test may take.
pub const TEST_BUDGET: Duration = Duration::from_secs(120);
/// Criterion tests run at once, at most.
pub const MAX_PARALLEL: usize = 3;

/// Runs one test: its argv, where, and its budget.
pub type TestFn<'a> = dyn Fn(&[String], &Path, Duration) -> RunResult + Sync + 'a;

/// What a check after a landing did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Satisfied {
    /// Keys of the tasks closed as done.
    pub closed: Vec<String>,
    /// Keys of the tasks noted as partly passing.
    pub noted: Vec<String>,
    /// Test runs made, at both tips.
    pub runs: usize,
}

/// Whether `merge.closeSatisfied` is on in `<root>/.thrust/settings.json`.
pub fn enabled(root: &Path) -> bool {
    std::fs::read_to_string(root.join(SETTINGS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .is_some_and(|s| s.merge.close_satisfied)
}

/// A criterion's `test` as the argv of a known runner: plain words the gate reads as a
/// read-only runner call. A lone file name, a pipeline or anything else is not run.
pub fn runner_argv(test: &str) -> Option<Vec<String>> {
    let argv = shell::argv(test)?;
    if argv.is_empty() || (argv.len() == 1 && argv[0].contains(['/', '\\', '.'])) {
        return None;
    }
    matches!(
        shell::write_targets(test, Dialect::Bash),
        ShellVerdict::ReadOnly
    )
    .then_some(argv)
}

/// The check the merge runner makes after each landing, with the real bounded executor.
/// An error (git cannot make the scratch worktree) closes nothing and never reaches the merge.
pub fn after_landing(svc: &Service<'_>, board: &Board, old: &str, new: &str) -> Satisfied {
    let run = |argv: &[String], cwd: &Path, budget: Duration| {
        super::runner::real_verify(argv, cwd, budget)
    };
    after_landing_with(svc, board, old, new, &run)
}

/// [`after_landing`] with `run` standing in for the executor. Runs nothing when the setting is
/// off.
pub fn after_landing_with(
    svc: &Service<'_>,
    board: &Board,
    old: &str,
    new: &str,
    run: &TestFn<'_>,
) -> Satisfied {
    // `repo_root` may name the repository's git dir: the settings live in its main worktree.
    let root = main_worktree(&Git::new(&board.repo_root))
        .unwrap_or_else(|_| PathBuf::from(&board.repo_root));
    if !enabled(&root) {
        return Satisfied::default();
    }
    close_satisfied(svc, &board.id, old, new, run).unwrap_or_default()
}

/// The ready, unclaimed tasks of the board whose every criterion has a runner test, with their
/// argvs (in criterion order, without repeats).
fn candidates(tasks: &[Task]) -> Vec<(Task, Vec<Vec<String>>)> {
    tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Ready && t.claimed_by.is_none())
        .filter_map(|t| {
            let crit = t.plan.as_ref()?.criteria.as_ref()?;
            if crit.is_empty() {
                return None;
            }
            let mut argvs: Vec<Vec<String>> = Vec::new();
            for c in crit {
                let a = c.test.as_deref().and_then(runner_argv)?;
                if !argvs.contains(&a) {
                    argvs.push(a);
                }
            }
            Some((t.clone(), argvs))
        })
        .collect()
}

/// Checks the board's candidates against the landing `old..new` and closes or notes them.
/// Runs whatever the setting says: [`after_landing_with`] is the gated entry.
pub fn close_satisfied(
    svc: &Service<'_>,
    board_id: &str,
    old: &str,
    new: &str,
    run: &TestFn<'_>,
) -> Result<Satisfied> {
    let board = svc.read(|c| must_board(c, board_id))?;
    let tasks = svc.read(|c| list_tasks(c, board_id))?;
    let cands = candidates(&tasks);
    let mut out = Satisfied::default();
    if cands.is_empty() {
        return Ok(out);
    }
    let repo = Git::new(&board.repo_root);
    let all: Vec<Vec<String>> = unique(cands.iter().flat_map(|(_, a)| a.iter().cloned()));
    let at_new = run_at(&repo, new, &all, run)?;
    out.runs += at_new.len();
    let passes = |r: &BTreeMap<Vec<String>, bool>, a: &Vec<String>| r.get(a).copied() == Some(true);
    let full: Vec<&(Task, Vec<Vec<String>>)> = cands
        .iter()
        .filter(|(_, a)| a.iter().all(|x| passes(&at_new, x)))
        .collect();
    let old_argvs = unique(full.iter().flat_map(|(_, a)| a.iter().cloned()));
    let at_old = if old_argvs.is_empty() {
        BTreeMap::new()
    } else {
        run_at(&repo, old, &old_argvs, run)?
    };
    out.runs += at_old.len();
    let new_s = short(new);
    for (t, argvs) in &cands {
        let passing: Vec<&Vec<String>> = argvs.iter().filter(|a| passes(&at_new, a)).collect();
        if passing.len() == argvs.len() {
            if argvs.iter().all(|a| passes(&at_old, a)) {
                // Green before this landing too: not this landing's doing.
                continue;
            }
            let note = format!(
                "closed by the merge runner: every criterion test passes at {new_s} and one failed at {} before the landing",
                short(old)
            );
            if svc.tx(|tx| close(tx, &t.id, &note))? {
                out.closed.push(t.key.clone());
            }
        } else if !passing.is_empty() {
            let failing: Vec<String> = argvs
                .iter()
                .filter(|a| !passes(&at_new, a))
                .map(|a| a.join(" "))
                .collect();
            let note = format!(
                "partly satisfied at {new_s}: {} of {} criterion tests pass; still failing: {}",
                passing.len(),
                argvs.len(),
                failing.join(", ")
            );
            if svc.tx(|tx| note_only(tx, &t.id, &note))? {
                out.noted.push(t.key.clone());
            }
        }
    }
    if !out.closed.is_empty() {
        svc.tx(|tx| Service::settle(tx, board_id))?;
    }
    Ok(out)
}

fn unique(it: impl Iterator<Item = Vec<String>>) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = Vec::new();
    for a in it {
        if !v.contains(&a) {
            v.push(a);
        }
    }
    v
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// Runs `argvs` in a scratch detached worktree at `rev`, removed afterwards: green or not.
fn run_at(
    repo: &Git,
    rev: &str,
    argvs: &[Vec<String>],
    run: &TestFn<'_>,
) -> Result<BTreeMap<Vec<String>, bool>> {
    let main = main_worktree(repo)?;
    ensure_excluded(repo, &[format!("/{WORKTREES_DIR}/")])?;
    let tag: String = rev.chars().take(12).collect();
    let dir: PathBuf = main.join(WORKTREES_DIR).join(format!(".satisfied-{tag}"));
    if dir.exists() {
        let _ = worktree::remove(repo, &dir, true);
    }
    let _ = repo.run_admin(&["worktree", "prune"]);
    let p = dir.to_string_lossy().into_owned();
    repo.run_admin(&["worktree", "add", "-q", "--detach", "--", &p, rev])
        .map_err(git_err)?;
    let out = run_parallel(&dir, argvs, run);
    let _ = worktree::remove(repo, &dir, true);
    Ok(out)
}

/// Each of `argvs` once in `cwd`, [`MAX_PARALLEL`] at a time.
fn run_parallel(
    cwd: &Path,
    argvs: &[Vec<String>],
    run: &TestFn<'_>,
) -> BTreeMap<Vec<String>, bool> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::new());
    std::thread::scope(|s| {
        for _ in 0..MAX_PARALLEL.min(argvs.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(a) = argvs.get(i) else { break };
                    let r = run(a, cwd, TEST_BUDGET);
                    let ok = r.exit == 0 && !r.timed_out;
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(a.clone(), ok);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Appends `line` to the task's note, as the runner (no session).
fn append_note(tx: &Tx, t: &Task, line: &str) -> Result<Task> {
    let note = match t.note.as_deref().filter(|n| !n.is_empty()) {
        Some(old) => format!("{old}\n[note by thrust merge {}] {line}", tx.now()),
        None => line.to_owned(),
    };
    let start = note
        .char_indices()
        .map(|(i, _)| i)
        .find(|i| note[*i..].encode_utf16().count() <= NOTE_CAP)
        .unwrap_or(note.len());
    let next = Service::patch(
        tx,
        &t.id,
        TaskPatch {
            note: Some(Some(note[start..].to_owned())),
            ..Default::default()
        },
    )?;
    Service::event(
        tx,
        &t.board_id,
        EventType::TaskNote,
        json!({ "text": line }),
        Some(&t.id),
        None,
    )?;
    Ok(next)
}

/// The task is still ready and unclaimed: ready -> running -> review -> done (the transition
/// table has no shorter way), with `note`. False when it moved on meanwhile.
fn close(tx: &Tx, id: &str, note: &str) -> Result<bool> {
    let t = must_task(tx, id)?;
    if t.status != TaskStatus::Ready || t.claimed_by.is_some() {
        return Ok(false);
    }
    let t = append_note(tx, &t, note)?;
    let mut t = t;
    for to in [TaskStatus::Running, TaskStatus::Review, TaskStatus::Done] {
        let reason = (to == TaskStatus::Done).then_some("criteria satisfied by a landing");
        t = Service::set_status(
            tx,
            &t,
            to,
            StatusOpts {
                reason,
                clear_claim: true,
                ..Default::default()
            },
        )?;
    }
    Ok(true)
}

/// Notes a partly passing task that is still ready. False when it moved on meanwhile.
fn note_only(tx: &Tx, id: &str, note: &str) -> Result<bool> {
    let t = must_task(tx, id)?;
    if t.status != TaskStatus::Ready || t.claimed_by.is_some() {
        return Ok(false);
    }
    append_note(tx, &t, note)?;
    Ok(true)
}

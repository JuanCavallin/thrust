//! How the merge runner keeps related failures from each costing a fix of their own. Four
//! settings of `.thrust/settings.json`, each off unless set:
//!
//! - `merge.fixScope`: a conflict fix may also edit the files the landed changes it conflicts
//!   with had touched, and is told what those changes were for.
//! - `merge.groupConflicts`: a branch that conflicts where an unclaimed conflict fix already
//!   works is merged into that fix, when their conflicts do not overlap.
//! - `merge.joinRunning`: a branch that conflicts where a running conflict fix works is handed
//!   to that fix's worker, who merges it with `thrust task join` ([`running`]).
//! - `merge.waitForFix`: a first failure that an open fix of another task probably settles waits
//!   for that fix, once, and is then gated again.
//!
//! A fix task's own item never waits or joins, so two chains cannot wait for each other.

pub(crate) mod running;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use thrust_core::protected::loop_protected;
use thrust_core::setup::{MergeSettings, Settings};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, worktree};
use thrust_store::{Conn, Tx};

use super::super::classify::signature;
use super::super::gate::RUNNER_SESSION;
use super::super::queue::{self, ItemState, MergeItem, fix_reason};
use super::super::{branch_sha, commit_of, main_worktree, run_ident, unmerged_paths};
use super::{FIX_NOTE_CAP, message, widen_scope};
use crate::service::{Board, Result, Service, StatusOpts, Task, TaskPatch, list_tasks, must_task};

/// The most files `merge.fixScope` adds to a fix.
const MAX_EXTRA_FILES: usize = 20;
/// A joined branch must leave the fix well inside the size hold (5,000 lines, 150 files).
const MAX_JOINED_LINES: u64 = 4000;
const MAX_JOINED_FILES: u64 = 120;
/// The reason of a fix task while another branch is merged into it.
const JOINING: &str = "thrust is merging another conflict into this fix";
const WAITING: &str = "waiting for fix ";
const JOINED: &str = " (joined)";

/// The `merge` settings of the repo `git` is in; the defaults when they cannot be read.
pub(crate) fn settings(git: &Git) -> MergeSettings {
    main_worktree(git)
        .ok()
        .and_then(|root| crate::service::settings::read_text(&root))
        .and_then(|t| serde_json::from_str::<Settings>(&t).ok())
        .map(|s| s.merge)
        .unwrap_or_default()
}

/// What a conflict fix gets besides the conflicted paths.
#[derive(Default)]
pub(super) struct Beside {
    /// The files the landed changes on the other side touched.
    pub files: Vec<String>,
    /// What those changes were for.
    pub note: String,
}

fn names(git: &Git, from: &str, to: &str) -> Vec<String> {
    git.run(&["diff", "--name-only", "-z", "--no-renames", from, to, "--"])
        .map(|o| {
            o.stdout
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The board's landings between `base` and `t0` that touched one of `paths`.
pub(super) fn landed_beside(
    svc: &Service<'_>,
    board: &Board,
    git: &Git,
    base: Option<&str>,
    t0: &str,
    paths: &[String],
) -> Result<Beside> {
    let mut out = Beside::default();
    let Some(base) = base else { return Ok(out) };
    let landed = svc.read(|c| queue::list_in(c, Some(&board.id), Some(ItemState::Landed)))?;
    for it in landed {
        let Some(gate) = it.gate_sha.as_deref() else {
            continue;
        };
        let inside = |tip: &str| worktree::is_ancestor(git, gate, tip).unwrap_or(false);
        if !inside(t0) || inside(base) {
            continue;
        }
        // A batch lands an item as a merge commit; alone, it is the commits past its base.
        let from = if commit_of(git, &format!("{gate}^2")).is_ok() {
            format!("{gate}^1")
        } else {
            let base: Option<String> = svc.read(|c| {
                Ok(c.query_row(
                    "SELECT base_sha FROM merge_items WHERE id = ?1",
                    [&it.id],
                    |r| r.get(0),
                )?)
            })?;
            base.unwrap_or_else(|| format!("{gate}^"))
        };
        let files = names(git, &from, gate);
        if !files.iter().any(|f| paths.contains(f)) {
            continue;
        }
        for f in files {
            if out.files.len() < MAX_EXTRA_FILES
                && !out.files.contains(&f)
                && !loop_protected(&f, &[])
            {
                out.files.push(f);
            }
        }
        let t = svc.read(|c| must_task(c, &it.task_id))?;
        let goal: String = t.acceptance.chars().take(300).collect();
        out.note
            .push_str(&format!("\n- {}: {}. {goal}", t.key, t.title));
    }
    if !out.note.is_empty() {
        out.note = format!(
            "\nKeep both sides working. Landed changes to these files:{}",
            out.note
        );
    }
    Ok(out)
}

/// `note` with `more` after it, inside the note limit.
pub(super) fn with_more(note: String, more: &str) -> String {
    let room = FIX_NOTE_CAP.saturating_sub(note.chars().count());
    note + &more.chars().take(room).collect::<String>()
}

/// The first task's key of fix `key` (`a` of `a-fix-2`).
fn root_of(key: &str) -> Option<&str> {
    let (root, n) = key.rsplit_once("-fix-")?;
    n.parse::<u32>().is_ok().then_some(root)
}

/// Whether work on fix `t` is still going on: it will run, runs, or its branch is in the queue.
/// A blocked fix, or one held for a person, is not worth waiting for.
fn active(c: &Conn, t: &Task) -> Result<bool> {
    Ok(match t.status {
        TaskStatus::Pending | TaskStatus::Ready | TaskStatus::Queued | TaskStatus::Running => true,
        TaskStatus::Review => queue::latest_for_task(c, &t.id)?
            .is_some_and(|i| matches!(i.state, ItemState::Queued | ItemState::Running)),
        _ => false,
    })
}

/// The merge evidence written for the board's fixes: each names its `fixTask`.
fn fix_evidence(c: &Conn, board: &str) -> Result<Vec<Value>> {
    let mut st = c.prepare_cached(
        "SELECT e.data_json FROM evidence e JOIN tasks t ON t.id = e.task_id
         WHERE t.board_id = ?1 AND e.kind = 'merge' AND e.ok = 0 ORDER BY e.id",
    )?;
    let rows: Vec<String> = st
        .query_map([board], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r).ok())
        .filter(|v| v["fixTask"].is_string())
        .collect())
}

/// The board's active fixes of other tasks than `root` whose evidence `same` accepts.
fn related(c: &Conn, board: &str, root: &str, same: impl Fn(&Value) -> bool) -> Result<Vec<Task>> {
    let keys: Vec<String> = fix_evidence(c, board)?
        .iter()
        .filter(|v| same(v))
        .filter_map(|v| v["fixTask"].as_str().map(str::to_owned))
        .filter(|k| root_of(k).is_some_and(|r| r != root))
        .collect();
    let mut out = Vec::new();
    for t in list_tasks(c, board)? {
        if keys.contains(&t.key) && active(c, &t)? {
            out.push(t);
        }
    }
    Ok(out)
}

fn shares(v: &Value, paths: &[String]) -> bool {
    v["conflictPaths"].as_array().is_some_and(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .any(|p| paths.iter().any(|q| q == p))
    })
}

/// Whether `it` already waited for a fix.
fn waited(c: &Conn, it: &MergeItem) -> Result<bool> {
    let mut st =
        c.prepare_cached("SELECT data_json FROM evidence WHERE task_id = ?1 AND kind = 'merge'")?;
    let rows: Vec<String> = st
        .query_map([&it.task_id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r).ok())
        .any(|v| v["waitFor"].is_string() && v["item"] == it.id.as_str()))
}

fn wait_for(
    svc: &Service<'_>,
    it: &MergeItem,
    task: &Task,
    same: impl Fn(&Value) -> bool,
) -> Result<Option<String>> {
    // Waiting replaces the item's reason, which is where a person's approval is.
    let approved = super::is_approved(it)
        || it
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with(super::HOLD_OK));
    if it.fix_of.is_some() || approved {
        return Ok(None);
    }
    svc.read(|c| {
        if waited(c, it)? {
            return Ok(None);
        }
        Ok(related(c, &it.board_id, &task.key, same)?
            .into_iter()
            .next()
            .map(|t| t.key))
    })
}

/// The open fix of another task that works on one of the conflicted `paths`.
pub(super) fn wait_on_conflict(
    svc: &Service<'_>,
    it: &MergeItem,
    task: &Task,
    paths: &[String],
) -> Result<Option<String>> {
    wait_for(svc, it, task, |v| shares(v, paths))
}

/// The open fix of another task that failed the way `tail` shows.
pub(super) fn wait_on_red(
    svc: &Service<'_>,
    it: &MergeItem,
    task: &Task,
    tail: &str,
) -> Result<Option<String>> {
    let sig = signature(tail);
    if sig.is_empty() {
        return Ok(None);
    }
    wait_for(svc, it, task, |v| v["redSignature"] == sig.as_str())
}

/// Puts `it` back in the queue until fix `key` is over.
pub(super) fn wait(svc: &Service<'_>, it: &MergeItem, key: &str) -> Result<MergeItem> {
    svc.tx(|tx| {
        Service::write_evidence(
            tx,
            &it.task_id,
            RUNNER_SESSION,
            "merge",
            false,
            &json!({ "item": it.id, "waitFor": key }),
        )?;
        queue::requeue(tx, &it.id, Some(&format!("{WAITING}{key}")), false)
    })
}

/// Whether a queued item is still waiting for the fix chain it was put behind.
pub(crate) fn is_waiting(c: &Conn, it: &MergeItem) -> Result<bool> {
    let Some(root) = it
        .reason
        .as_deref()
        .and_then(|r| r.strip_prefix(WAITING))
        .and_then(root_of)
    else {
        return Ok(false);
    };
    for t in list_tasks(c, &it.board_id)? {
        if root_of(&t.key) == Some(root) && active(c, &t)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The board's queued items that can be gated now.
pub(crate) fn gateable(c: &Conn, board: Option<&str>) -> Result<Vec<MergeItem>> {
    let mut out = Vec::new();
    for it in queue::list_in(c, board, Some(ItemState::Queued))? {
        if !is_waiting(c, &it)? {
            out.push(it);
        }
    }
    Ok(out)
}

/// Whether the text has a conflict inside another conflict.
fn nested(text: &str) -> bool {
    let (mut open, mut split) = (false, false);
    for l in text.lines() {
        if l.starts_with("<<<<<<< ") {
            if open {
                return true;
            }
            (open, split) = (true, false);
        } else if l == "=======" && open {
            if split {
                return true;
            }
            split = true;
        } else if l.starts_with(">>>>>>> ") {
            if !open || !split {
                return true;
            }
            open = false;
        }
    }
    open
}

/// Lines and files that differ between two commits.
fn size(git: &Git, from: &str, to: &str) -> Option<(u64, u64)> {
    let out = git.run(&["diff", "--numstat", from, to, "--"]).ok()?;
    let (mut lines, mut files) = (0, 0);
    for l in out.text().lines() {
        let mut p = l.split('\t');
        let mut n = || p.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        lines += n() + n();
        files += 1;
    }
    Some((lines, files))
}

/// Whether the changes of `a` and `b` since they left `t0` are together small enough for one fix.
fn fits(git: &Git, t0: &str, a: &str, b: &str) -> bool {
    let since = |h: &str| {
        let out = git.run(&["merge-base", t0, h]).ok()?;
        size(git, out.text().trim(), h)
    };
    let (Some(a), Some(b)) = (since(a), since(b)) else {
        return false;
    };
    a.0 + b.0 <= MAX_JOINED_LINES && a.1 + b.1 <= MAX_JOINED_FILES
}

/// Merges `head` into the fix's worktree and commits it, conflicts with their markers included.
/// `None` when the two conflicts overlap or a side deleted a file: the caller resets the worktree.
fn merge_into(wt: &Path, head: &str, key: &str, fix: &str) -> Option<String> {
    let git = Git::new(wt);
    let run = || -> Option<String> {
        let merged = git.run(&["merge", "--squash", "--no-commit", head]);
        let open = unmerged_paths(&git);
        if merged.is_err() && open.is_empty() {
            return None;
        }
        let both = both_sides(&git)?;
        for p in &open {
            // A side that deleted the file, or a binary one, leaves no markers to resolve. The
            // file may still hold those of the fix's own conflict.
            if !both.contains(p) {
                return None;
            }
            let text = std::fs::read_to_string(wt.join(p)).ok()?;
            if !text.contains("<<<<<<< ") || nested(&text) {
                return None;
            }
        }
        git.run(&["add", "-A"]).ok()?;
        let subject = format!("thrust: add {key} to {fix}");
        run_ident(
            &git,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                &subject,
            ],
        )
        .ok()?;
        commit_of(&git, "HEAD").ok()
    };
    run()
}

/// The unmerged paths that both sides still have: only those get conflict markers.
fn both_sides(git: &Git) -> Option<HashSet<String>> {
    let out = git.run(&["ls-files", "-u", "-z"]).ok()?;
    let (mut ours, mut theirs) = (HashSet::new(), HashSet::new());
    for e in out.stdout.split(|b| *b == 0) {
        let e = String::from_utf8_lossy(e);
        match e.split_once('\t') {
            Some((meta, p)) if meta.ends_with(" 2") => ours.insert(p.to_owned()),
            Some((meta, p)) if meta.ends_with(" 3") => theirs.insert(p.to_owned()),
            _ => continue,
        };
    }
    Some(ours.intersection(&theirs).cloned().collect())
}

/// Merges the conflicting branch of `it` (at `head`) into an unclaimed conflict fix that works on
/// the same files. The fix takes over the task's goal and scope, and the task is done when the
/// fix lands. `None` when there is no such fix, or the merge would not leave a readable conflict.
#[allow(clippy::too_many_arguments)]
pub(super) fn join(
    svc: &Service<'_>,
    board: &Board,
    it: &MergeItem,
    task: &Task,
    paths: &[String],
    head: &str,
    t0: &str,
    beside: &Beside,
) -> Result<Option<(MergeItem, String)>> {
    if it.fix_of.is_some() {
        return Ok(None);
    }
    let repo = Git::new(&board.repo_root);
    let open = svc.read(|c| related(c, &board.id, &task.key, |v| shares(v, paths)))?;
    for fix in open {
        let (Some(wt), Some(fix_head)) = (
            fix.review_worktree.as_deref().map(PathBuf::from),
            fix.review_head.clone(),
        ) else {
            continue;
        };
        let Some(branch) = fix.review_branch.as_deref() else {
            continue;
        };
        if fix.status != TaskStatus::Ready
            || fix.claimed_by.is_some()
            || !wt.is_dir()
            || worktree::is_dirty(&wt).unwrap_or(true)
            || branch_sha(&repo, branch)?.as_deref() != Some(fix_head.as_str())
            || super::current_branch(&wt).as_deref() != Some(branch)
        {
            continue;
        }
        if !fits(&repo, t0, &fix_head, head) {
            continue;
        }
        if !take(svc, &fix.id)? {
            continue;
        }
        let new = merge_into(&wt, head, &task.key, &fix.key);
        let Some(new) = new else {
            free(svc, &fix.id, &wt, &fix_head)?;
            continue;
        };
        let done = svc.tx(|tx| joined(tx, svc, board, it, task, &fix, &new, paths, beside));
        if done.is_err() {
            free(svc, &fix.id, &wt, &fix_head)?;
        }
        return done.map(|i| Some((i, fix.key)));
    }
    Ok(None)
}

/// Blocks the ready fix so no worker starts it while its branch moves.
fn take(svc: &Service<'_>, fix: &str) -> Result<bool> {
    svc.tx(|tx| {
        let t = must_task(tx, fix)?;
        if t.status != TaskStatus::Ready || t.claimed_by.is_some() {
            return Ok(false);
        }
        Service::set_status(
            tx,
            &t,
            TaskStatus::Blocked,
            StatusOpts {
                reason: Some(JOINING),
                session: Some(RUNNER_SESSION),
                ..Default::default()
            },
        )?;
        Ok(true)
    })
}

/// Puts a taken fix's worktree back at `head` and the fix back to ready. When git can't do
/// that, the fix stays blocked and says why: a worker must not start on a half-made merge, and
/// one broken worktree must not stop the queue.
fn free(svc: &Service<'_>, fix: &str, wt: &Path, head: &str) -> Result<()> {
    // Without its worktree the fix starts in a new one, from its branch.
    let reset = if wt.is_dir() {
        Git::new(wt).run(&["reset", "-q", "--hard", head]).err()
    } else {
        None
    };
    svc.tx(|tx| {
        release(tx, fix, TaskPatch::default())?;
        let Some(e) = &reset else { return Ok(()) };
        let why = format!("its worktree could not be reset after a stopped merge: {e}");
        Service::set_status(
            tx,
            &must_task(tx, fix)?,
            TaskStatus::Blocked,
            StatusOpts {
                reason: Some(&why),
                session: Some(RUNNER_SESSION),
                ..Default::default()
            },
        )?;
        Ok(())
    })
}

fn release(tx: &Tx, fix: &str, patch: TaskPatch) -> Result<()> {
    let t = must_task(tx, fix)?;
    Service::set_status(
        tx,
        &t,
        TaskStatus::Ready,
        StatusOpts {
            patch,
            session: Some(RUNNER_SESSION),
            ..Default::default()
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn joined(
    tx: &Tx,
    svc: &Service<'_>,
    board: &Board,
    it: &MergeItem,
    task: &Task,
    fix: &Task,
    head: &str,
    paths: &[String],
    beside: &Beside,
) -> Result<MergeItem> {
    let more = format!(
        "\n{} is merged into this branch too; resolve its conflicts as well:\n- {}",
        task.key,
        paths.join("\n- ")
    );
    release(
        tx,
        &fix.id,
        TaskPatch {
            review_head: Some(Some(head.to_owned())),
            ..taken_over(svc, fix, task, beside, &more)
        },
    )?;
    let evidence =
        json!({ "item": it.id, "fixTask": fix.key, "conflictPaths": paths, "joined": true });
    settle_joined(
        tx,
        board,
        it,
        task,
        fix,
        &evidence,
        "it was merged into fix task",
    )
}

/// What a fix gets when it takes over `task`: its goal, its scope, and `more` in the note.
fn taken_over(
    svc: &Service<'_>,
    fix: &Task,
    task: &Task,
    beside: &Beside,
    more: &str,
) -> TaskPatch {
    let mut scope = fix.write_scope.clone();
    for g in &task.write_scope {
        if !scope.contains(g) {
            scope.push(g.clone());
        }
    }
    TaskPatch {
        write_scope: Some(widen_scope(&scope, &beside.files, svc.fold_case)),
        acceptance: Some(format!(
            "{}\n\nAlso, for {}: {}",
            fix.acceptance, task.key, task.acceptance
        )),
        note: Some(Some(with_more(fix.note.clone().unwrap_or_default(), more))),
        ..Default::default()
    }
}

/// Ends the item of `task`: its fix is `fix`, and it is done when that lands.
fn settle_joined(
    tx: &Tx,
    board: &Board,
    it: &MergeItem,
    task: &Task,
    fix: &Task,
    evidence: &Value,
    what: &str,
) -> Result<MergeItem> {
    let why = format!("{}{JOINED}", fix_reason("merge_conflict", &fix.key));
    let i = queue::set_state_in(tx, &it.id, ItemState::Conflict, Some(&why))?;
    Service::write_evidence(tx, &task.id, RUNNER_SESSION, "merge", false, evidence)?;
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
        &board.id,
        board.created_by_session.as_deref(),
        &format!(
            "merge of {} conflicted (merge_conflict); {what} {}",
            task.key, fix.key
        ),
    )?;
    Ok(i)
}

/// The tasks merged into a fix of `root`'s chain: they are done when the chain lands.
pub(super) fn joined_tasks(c: &Conn, board: &str, root: &str) -> Result<Vec<String>> {
    let prefix = fix_reason("merge_conflict", "");
    Ok(queue::list_in(c, Some(board), Some(ItemState::Conflict))?
        .into_iter()
        .filter(|i| {
            i.reason
                .as_deref()
                .and_then(|r| r.strip_prefix(&prefix)?.strip_suffix(JOINED))
                .and_then(root_of)
                == Some(root)
        })
        .map(|i| i.task_id)
        .collect())
}

/// Frees the fixes a runner died on while it merged a branch into them. The merge lock proves
/// no other runner is at it.
pub(super) fn recover(svc: &Service<'_>, board: Option<&str>) -> Result<()> {
    let stuck: Vec<String> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT id FROM tasks WHERE status = 'blocked' AND reason = ?1
               AND (?2 IS NULL OR board_id = ?2)",
        )?;
        let ids = st
            .query_map(thrust_store::rusqlite::params![JOINING, board], |r| {
                r.get(0)
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(ids)
    })?;
    for id in stuck {
        let t = svc.read(|c| must_task(c, &id))?;
        match (&t.review_worktree, &t.review_head) {
            (Some(wt), Some(head)) => free(svc, &id, Path::new(wt), head)?,
            _ => svc.tx(|tx| release(tx, &id, TaskPatch::default()))?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_conflicts_are_told_apart() {
        let one = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x\n";
        assert!(!nested(one));
        assert!(!nested(&format!("{one}mid\n{one}")));
        assert!(nested(&format!(
            "<<<<<<< HEAD\n{one}=======\nc\n>>>>>>> y\n"
        )));
        assert!(nested("<<<<<<< HEAD\na\n"));
    }

    #[test]
    fn the_first_task_of_a_fix() {
        assert_eq!(root_of("a-fix-2"), Some("a"));
        assert_eq!(root_of("a-fix-b"), None);
        assert_eq!(root_of("a"), None);
    }
}

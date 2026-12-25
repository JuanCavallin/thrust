//! `merge.joinRunning`: a branch that conflicts on the files a running conflict fix works on is
//! handed to that fix.
//!
//! The runner never writes in a worktree someone works in. It widens the fix and records what the
//! fix owes; the worker holding it merges the branch with `thrust task join <id>` once its own
//! work is committed, and `task done` is refused until then. A fix owes one branch at a time.

use serde::{Deserialize, Serialize};

use super::*;
use crate::service::{BoardMode, Code, WorktreeInfo, err, must_board};

/// The commit trailer that names a joined branch's tip.
const TRAILER: &str = "Thrust-Joined: ";

/// The branch a running fix still has to merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Owed {
    /// The key of the task whose branch it is.
    pub key: String,
    /// The branch's tip.
    pub head: String,
}

/// What `thrust task join` did.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Joined {
    /// The task whose branch was merged; `None` when the fix owed nothing.
    pub joined: Option<String>,
    /// Files with conflict markers to resolve.
    pub conflicts: Vec<String>,
    /// Files one side deleted, or binary ones: they hold one side's version.
    pub undecided: Vec<String>,
}

fn owed_key(fix: &str) -> String {
    format!("fix.owed:{fix}")
}

/// What fix task `fix` (an id) still has to merge.
pub(crate) fn owed(c: &Conn, fix: &str) -> Result<Option<Owed>> {
    Ok(crate::service::settings::meta(c, &owed_key(fix))?
        .and_then(|v| serde_json::from_str(&v).ok()))
}

fn clear(tx: &Tx, fix: &str) -> Result<()> {
    tx.execute("DELETE FROM meta WHERE key = ?1", [owed_key(fix)])?;
    Ok(())
}

/// Hands the conflicting branch of `it` (at `head`) to the worker of a running fix of the same
/// files. `None` when there is no such fix, or it already owes one, or it would grow too big.
#[allow(clippy::too_many_arguments)]
pub(in super::super) fn hand_over(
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
        let Some(branch) = fix.review_branch.as_deref() else {
            continue;
        };
        if fix.status != TaskStatus::Running {
            continue;
        }
        let Some(tip) = branch_sha(&repo, branch)? else {
            continue;
        };
        if !fits(&repo, t0, &tip, head) {
            continue;
        }
        let done = svc.tx(|tx| handed(tx, svc, board, it, task, &fix.id, head, paths, beside))?;
        if let Some(i) = done {
            return Ok(Some((i, fix.key)));
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn handed(
    tx: &Tx,
    svc: &Service<'_>,
    board: &Board,
    it: &MergeItem,
    task: &Task,
    fix: &str,
    head: &str,
    paths: &[String],
    beside: &Beside,
) -> Result<Option<MergeItem>> {
    // Read again under the lock: the worker may have finished meanwhile.
    let fix = must_task(tx, fix)?;
    let Some(worker) = fix.claimed_by.as_deref() else {
        return Ok(None);
    };
    if fix.status != TaskStatus::Running || owed(tx, &fix.id)?.is_some() {
        return Ok(None);
    }
    let more = format!(
        "\n{} conflicts here too. Commit your work, run `thrust task join {}` to merge it into this branch, and resolve its conflicts as well:\n- {}",
        task.key,
        fix.id,
        paths.join("\n- ")
    );
    let patch = taken_over(svc, &fix, task, beside, &more);
    let added: Vec<String> = patch
        .write_scope
        .iter()
        .flatten()
        .filter(|g| !fix.write_scope.contains(g))
        .cloned()
        .collect();
    match svc.widen_conflict(tx, board, &fix, &added) {
        Err(e) if e.code == Code::Conflict => return Ok(None),
        r => r?,
    }
    Service::patch(tx, &fix.id, patch)?;
    let owes = Owed {
        key: task.key.clone(),
        head: head.to_owned(),
    };
    crate::service::settings::set_meta(tx, &owed_key(&fix.id), &json!(owes).to_string())?;
    let evidence = json!({
        "item": it.id, "fixTask": fix.key, "conflictPaths": paths, "joined": true, "head": head,
    });
    let what = "it was handed to the running fix task";
    let i = settle_joined(tx, board, it, task, &fix, &evidence, what)?;
    message(
        tx,
        &board.id,
        Some(worker),
        &format!(
            "{} conflicts on the files of your task {}, which now covers it too. When your current work is committed, run `thrust task join {}` in the worktree, resolve what it lists, then finish the task; task done is refused until then",
            task.key, fix.key, fix.id
        ),
    )?;
    Ok(Some(i))
}

/// `thrust task join <id>`: merges the branch the held fix owes into its worktree `wt` and commits
/// it, conflict markers included. Running it again after it stopped halfway is safe.
pub fn join_owed(
    svc: &Service<'_>,
    task_id: &str,
    session: &str,
    wt: Option<&WorktreeInfo>,
) -> Result<Joined> {
    let (t, owes) = svc.read(|c| {
        let t = must_task(c, task_id)?;
        if t.status != TaskStatus::Running || t.claimed_by.as_deref() != Some(session) {
            return err(Code::Conflict, "task is not held by this session");
        }
        if must_board(c, &t.board_id)?.mode != BoardMode::Worktree {
            return err(
                Code::Conflict,
                "only a task of a worktree board can join a branch",
            );
        }
        let o = owed(c, &t.id)?;
        Ok((t, o))
    })?;
    let Some(owes) = owes else {
        return Ok(Joined::default());
    };
    let Some(wt) = wt.filter(|w| !w.main && w.branch.is_some() && w.branch == t.review_branch)
    else {
        return err(
            Code::Conflict,
            "run task join inside the task's own worktree",
        );
    };
    let dir = Path::new(&wt.worktree);
    let git = Git::new(dir);
    let mut out = Joined {
        joined: Some(owes.key.clone()),
        ..Joined::default()
    };
    if !has_joined(&git, &owes.head)? {
        if worktree::is_dirty(dir).map_err(super::super::super::git_err)? {
            return err(
                Code::Conflict,
                "task join refused: the worktree has uncommitted changes; commit your work first",
            );
        }
        let before = commit_of(&git, "HEAD")?;
        if let Err(e) = merge_in(&git, dir, &owes, &t.key, &mut out) {
            // The tree was clean, so this drops nothing but the stopped merge.
            git.run(&["reset", "-q", "--hard", &before])
                .map_err(super::super::super::git_err)?;
            return Err(e);
        }
    }
    svc.tx(|tx| {
        // Only what was merged: the task may owe another branch by now.
        if owed(tx, &t.id)?.as_ref() == Some(&owes) {
            clear(tx, &t.id)?;
        }
        Ok(())
    })?;
    Ok(out)
}

fn has_joined(git: &Git, head: &str) -> Result<bool> {
    let grep = format!("--grep=^{TRAILER}{head}$");
    git.run(&["log", "-1", "--format=%H", &grep, "HEAD"])
        .map(|o| !o.text().trim().is_empty())
        .map_err(super::super::super::git_err)
}

fn merge_in(git: &Git, dir: &Path, owes: &Owed, fix: &str, out: &mut Joined) -> Result<()> {
    let merged = git.run(&["merge", "--squash", "--no-commit", &owes.head]);
    let open = unmerged_paths(git);
    if let Err(e) = merged
        && open.is_empty()
    {
        return Err(super::super::super::git_err(e));
    }
    let both = both_sides(git).unwrap_or_default();
    for p in open {
        let text = both
            .contains(&p)
            .then(|| std::fs::read_to_string(dir.join(&p)).ok())
            .flatten()
            .filter(|t| t.contains("<<<<<<< "));
        match text {
            Some(t) if nested(&t) => {
                return err(
                    Code::Conflict,
                    format!(
                        "task join refused: {p} still has conflict markers where the other branch conflicts too; resolve them, commit, and run it again"
                    ),
                );
            }
            Some(_) => out.conflicts.push(p),
            None => out.undecided.push(p),
        }
    }
    git.run(&["add", "-A"])
        .map_err(super::super::super::git_err)?;
    let subject = format!("thrust: add {} to {fix}", owes.key);
    let trailer = format!("{TRAILER}{}", owes.head);
    run_ident(
        git,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "-m",
            &subject,
            "-m",
            &trailer,
        ],
    )
    .map_err(super::super::super::git_err)?;
    Ok(())
}

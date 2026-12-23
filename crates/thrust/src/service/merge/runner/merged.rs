//! `merge run --merged`: records the queued items a person already merged into the target by hand.
//! Nothing is rebased, tested or advanced, and the landed note says that thrust ran no check.
//! Only a person asks for it: an agent that could would skip its own gate.

use super::*;

pub const MERGED_NOTE: &str = "merged by hand; thrust ran no check on it";

/// Records every queued item of `board` whose reviewed work the target already holds. Every
/// other item stays queued as it was. Holding `lock` proves no other runner is alive.
pub fn land_merged(svc: &Service<'_>, lock: &MergeLock, board: &str) -> Result<DrainReport> {
    let mut rep = DrainReport::default();
    lock.beat();
    for it in svc.read(|c| queue::list_in(c, Some(board), Some(ItemState::Running)))? {
        rep.recovered.push(recover_running(svc, &it)?);
    }
    let board = svc.read(|c| must_board(c, board))?;
    let repo = Git::new(&board.repo_root);
    let mut o = DrainOptions::new(true);
    let mut base_cache = HashMap::new();
    let mut verifying = Vec::new();
    let mut run = Run {
        svc,
        lock,
        o: &mut o,
        board: &board,
        repo,
        base_cache: &mut base_cache,
        fresh: Vec::new(),
        prepare_only: false,
        together: Vec::new(),
        verifying: &mut verifying,
    };
    for it in svc.read(|c| queue::list_in(c, Some(&board.id), Some(ItemState::Queued)))? {
        let task = svc.read(|c| must_task(c, &it.task_id))?;
        let Some((tip, target)) = run.merged_at(&it, &task)? else {
            continue;
        };
        let mine = svc.tx(|tx| {
            Ok(queue::mark_running(tx, &it.id, std::process::id())? && {
                queue::set_sha(tx, &it.id, "gate_sha", &tip)?;
                true
            })
        })?;
        if mine {
            let (item, _) =
                run.finish(&it, &task, End::Landed(vec![MERGED_NOTE.into()], target))?;
            rep.items.push(item);
        }
    }
    Ok(rep)
}

impl Run<'_, '_, '_> {
    /// The branch tip and the target tip, when the target holds all of the item's work: the
    /// claim still stands, the branch still holds what was reviewed, has commits of its own and
    /// no uncommitted edits.
    fn merged_at(&self, it: &MergeItem, task: &Task) -> Result<Option<(String, String)>> {
        let Some(target) = self.board.target_ref.as_deref() else {
            return Ok(None);
        };
        let (Some(tip), Some(t0)) = (
            branch_sha(&self.repo, &it.branch)?,
            branch_sha(&self.repo, target)?,
        ) else {
            return Ok(None);
        };
        let base = self.svc.read(|c| recorded_base(c, &task.id))?;
        let dirty = match task.review_worktree.as_deref().map(Path::new) {
            Some(wt) if wt.is_dir() => worktree::is_dirty(wt).map_err(git_err)?,
            _ => false,
        };
        let merged = !dirty
            && base.as_deref() != Some(tip.as_str())
            && self.claim_check(it)?.is_none()
            && Self::tip_holds(&self.repo, Some(&tip), &it.head_sha)
            && worktree::is_ancestor(&self.repo, &tip, &t0).map_err(git_err)?;
        Ok(merged.then_some((tip, t0)))
    }
}

//! What `thrust merge status` shows.

use super::*;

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
        if let Some(why) = super::super::incomplete_reason(task.status, wt) {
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
pub(super) fn stall(it: &MergeItem, lock: &LockState) -> Option<String> {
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

//! Starts a task again, cancels it or blocks it.

use super::*;

impl Service<'_> {
    /// failed, cancelled or blocked -> ready, or pending while its dependencies are not done or
    /// the board is not running (a retry never skips the readiness rule).
    pub fn retry(&self, task_id: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            if !matches!(
                t.status,
                TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Blocked
            ) {
                return err(Code::Conflict, format!("cannot retry a {} task", t.status));
            }
            let board = must_board(tx, &t.board_id)?;
            if !board.status.is_open() {
                return err(
                    Code::Conflict,
                    format!("board is {}; nothing can be retried", board.status),
                );
            }
            let ready = Self::set_status(
                tx,
                &t,
                TaskStatus::Ready,
                StatusOpts {
                    clear_claim: true,
                    ..Default::default()
                },
            )?;
            let done: Vec<String> = list_tasks(tx, &t.board_id)?
                .into_iter()
                .filter(|x| x.status == TaskStatus::Done)
                .map(|x| x.id)
                .collect();
            if board.status != BoardStatus::Running
                || !t.depends_on.iter().all(|d| done.contains(d))
            {
                return Self::set_status(tx, &ready, TaskStatus::Pending, StatusOpts::default());
            }
            Ok(ready)
        })
    }

    /// Cancels a task. When its worktree is a worktree-pool slot, a clean slot goes back to the
    /// pool (the branch is kept); a dirty one stays as it is and the task's note says so.
    pub fn cancel_task(&self, task_id: &str) -> Result<Task> {
        let t = self.cancel_status(task_id)?;
        let Some(wt) = t.review_worktree.as_deref().map(Path::new) else {
            return Ok(t);
        };
        let git = Git::new(wt);
        let Ok(main) = merge::main_worktree(&git) else {
            return Ok(t);
        };
        if !wt.is_dir() || !merge::pool::is_slot(&main, wt) {
            return Ok(t);
        }
        let msg = match worktree::is_dirty(wt) {
            Ok(false) => match merge::pool::release(&Git::new(&main), &main, wt, None) {
                Ok(()) => return Ok(t),
                Err(e) => format!("pool slot {} not released: {}", wt.display(), e.message),
            },
            Ok(true) => format!(
                "pool slot {} kept on cancel: it has uncommitted changes",
                wt.display()
            ),
            Err(e) => format!("pool slot {} kept on cancel: {e}", wt.display()),
        };
        self.note(&t.id, "thrust", &msg)
    }

    pub(super) fn cancel_status(&self, task_id: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = Self::set_status(
                tx,
                &must_task(tx, task_id)?,
                TaskStatus::Cancelled,
                StatusOpts {
                    clear_claim: true,
                    ..Default::default()
                },
            )?;
            Self::settle(tx, &t.board_id)?;
            Ok(t)
        })
    }

    pub fn block(&self, task_id: &str, reason: &str) -> Result<Task> {
        self.tx(|tx| {
            Self::set_status(
                tx,
                &must_task(tx, task_id)?,
                TaskStatus::Blocked,
                StatusOpts {
                    reason: Some(reason),
                    clear_claim: true,
                    ..Default::default()
                },
            )
        })
    }
}

//! Bounded reordering of queued, automatically approved merges.

use std::collections::HashSet;
use std::time::Duration;

use thrust_core::state::TaskStatus;
use thrust_store::{EventType, rusqlite::OptionalExtension};

use crate::clock;
use crate::runner::adaptive::Mode;
use crate::runner::admit::{ChainTask, chain_weights};
use crate::service::{Board, Service, Task, list_tasks};

use super::{ItemState, MergeItem, queue};

/// Give the oldest queued item priority again once it has waited this long.
const MAX_FIFO_WAIT: Duration = Duration::from_secs(10 * 60);

/// Pick within the same board and preserve the original batch order for any items
/// kept in the batch. A manual gate, a stale queue snapshot or an aged head uses FIFO.
pub(super) fn reorder(svc: &Service<'_>, board: &Board, group: &mut [MergeItem]) {
    if board.merge_approval != "auto" {
        return;
    }
    let Some(first) = group.first() else {
        return;
    };
    let wait = clock::parse_iso(&svc.store().now())
        .zip(clock::parse_iso(&first.updated_at))
        .map(|(now, queued)| now.duration_since(queued).as_secs_f64());
    if wait.is_none_or(|seconds| seconds >= MAX_FIFO_WAIT.as_secs_f64()) {
        return;
    }
    let Ok(Some((run_id, mode, queued, tasks))) =
        svc.read(|c| {
            let run: Option<(String, String, u32)> = c.query_row(
            "SELECT id, adaptive_route, pid FROM runs WHERE board_id=?1 AND ended_at IS NULL
             ORDER BY rowid DESC LIMIT 1", [&board.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
            let Some((id, mode, pid)) = run else {
                return Ok(None);
            };
            let Some(mode @ (Mode::Shadow | Mode::On)) = Mode::parse(&mode) else {
                return Ok(None);
            };
            if !crate::proc::pid_alive(pid) {
                return Ok(None);
            }
            let queued = queue::list_in(c, Some(&board.id), Some(ItemState::Queued))?;
            let tasks = list_tasks(c, &board.id)?;
            Ok(Some((id, mode, queued, tasks)))
        })
    else {
        return;
    };
    // The queue can advance while a different process changes approvals.
    if !queued.iter().zip(group.iter()).all(|(q, g)| q.id == g.id) || queued.len() <= group.len() {
        return;
    }
    let batch_size = group.len();
    let Some(index) = preferred(&queued, &tasks, batch_size) else {
        return;
    };
    let candidate = &queued[index];
    let Some(displaced) = group.last_mut() else {
        return;
    };
    let _ = svc.tx(|tx| {
        tx.append_event(
            &board.id,
            EventType::RouteMerge,
            Some(&candidate.task_id),
            None,
            serde_json::json!({
                "runId": run_id, "applied": mode == Mode::On,
                "selected": candidate.id, "displaced": displaced.id, "batchSize": batch_size,
            }),
        )?;
        Ok(())
    });
    if mode == Mode::On {
        *displaced = candidate.clone();
    }
}

fn preferred(queued: &[MergeItem], tasks: &[Task], batch: usize) -> Option<usize> {
    let done: HashSet<_> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| t.id.as_str())
        .collect();
    let chain: Vec<_> = tasks
        .iter()
        .map(|t| ChainTask {
            id: t.id.clone(),
            key: t.key.clone(),
            depends_on: t.depends_on.clone(),
            minutes: t.plan.as_ref().and_then(|p| p.estimate()).map(|e| e.mode),
            open: matches!(
                t.status,
                TaskStatus::Pending
                    | TaskStatus::Ready
                    | TaskStatus::Queued
                    | TaskStatus::Running
                    | TaskStatus::Review
            ),
            ready: false,
        })
        .collect();
    let weights = chain_weights(&chain);
    let mut best: Option<(usize, f64)> = None;
    for (i, item) in queued.iter().enumerate() {
        if !tasks.iter().any(|t| {
            t.id == item.task_id
                && t.status == TaskStatus::Review
                && t.claim_token == Some(item.claim_token)
        }) {
            continue;
        }
        let gain = tasks
            .iter()
            .zip(&weights)
            .filter(|(t, _)| {
                t.status == TaskStatus::Pending
                    && t.depends_on.contains(&item.task_id)
                    && t.depends_on
                        .iter()
                        .all(|dep| dep == &item.task_id || done.contains(dep.as_str()))
            })
            .map(|(_, w)| *w)
            .fold(0.0, f64::max);
        if gain > best.map_or(0.0, |(_, gain)| gain) {
            best = Some((i, gain));
        }
    }
    best.map(|(i, _)| i).filter(|&i| i >= batch)
}

//! Blocks that clear themselves (spec: runner resilience, section 4): `task block --until`
//! stores a normalized [`Unblock`] condition, and [`Service::release_satisfied`] moves blocked
//! tasks whose condition holds back to ready. Hooks never call it: it probes the machine.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::json;
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_core::unblock::{Cond, Probe, Unblock};
use thrust_store::{EventType, rusqlite};

use super::decision::decision_answered_in;
use super::{
    BoardError, Code, Result, Service, StatusOpts, Task, TaskPatch, get_board, list_tasks,
    must_board, must_task,
};
use crate::clock;

const UNBLOCK_WHEN_SQL: &str = "SELECT unblock_when FROM tasks WHERE id = ?1";

/// The live machine: PATH lookups on a fresh PATH, available memory, files under the repo root;
/// plus the board facts (answered decisions, settled boards) read from the store beforehand.
pub struct SystemProbe {
    root: PathBuf,
    path: OsString,
    now: i64,
    answered: HashSet<String>,
    settled: HashSet<String>,
}

impl SystemProbe {
    /// `root` is the repository's main worktree; `now` is Unix seconds. No decision is answered
    /// and no board settled until [`SystemProbe::with_facts`] says so.
    pub fn new(root: PathBuf, now: i64) -> SystemProbe {
        let path = crate::proc::fresh_path()
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        SystemProbe {
            root,
            path,
            now,
            answered: HashSet::new(),
            settled: HashSet::new(),
        }
    }

    /// The decision ids that are answered and the board ids that are done or cancelled.
    pub fn with_facts(mut self, answered: HashSet<String>, settled: HashSet<String>) -> Self {
        self.answered = answered;
        self.settled = settled;
        self
    }
}

impl Probe for SystemProbe {
    fn resolves(&self, program: &str) -> bool {
        crate::proc::resolve_binary(program, &self.path).is_some()
    }

    fn available_memory(&self) -> Option<u64> {
        crate::proc::system_memory().map(|m| m.available)
    }

    fn file_exists(&self, rel: &str) -> bool {
        // `rel` was validated at parse time: relative, no `..`, no drive or stream colon.
        self.root.join(rel).exists()
    }

    fn now(&self) -> i64 {
        self.now
    }

    fn decision_answered(&self, id: &str) -> bool {
        self.answered.contains(id)
    }

    fn board_settled(&self, id: &str) -> bool {
        self.settled.contains(id)
    }
}

/// The main worktree of a board's repo: its key is the git common dir, `<main>/.git` for an
/// ordinary repository. `None` for a repo laid out otherwise (a bare or separate git dir), where
/// `file:` conditions then never hold.
pub(crate) fn main_worktree(repo_root: &str) -> Option<PathBuf> {
    let mut root = repo_root.strip_suffix("/.git")?.to_owned();
    if root.is_empty() {
        return None;
    }
    // `c:` alone means the drive's current directory; the repo is at the drive root.
    if root.ends_with(':') {
        root.push('/');
    }
    Some(PathBuf::from(root))
}

impl Service<'_> {
    /// Unix seconds by the store's clock.
    fn unix_now(&self) -> Result<i64> {
        let s = self.store().now();
        clock::parse_iso(&s)
            .map(|t| t.as_second())
            .ok_or_else(|| BoardError::new(Code::Unavailable, format!("bad clock value: {s}")))
    }

    /// Blocks a task like [`Service::block`], with a condition that releases it on its own.
    /// `until` is parsed and stored normalized (`after:30m` becomes an absolute time now).
    pub fn block_until(&self, task_id: &str, reason: &str, until: &str) -> Result<Task> {
        let cond = Unblock::parse(until, self.unix_now()?)
            .map_err(|e| BoardError::new(Code::Invalid, e.to_string()))?;
        self.tx(|tx| {
            Self::set_status(
                tx,
                &must_task(tx, task_id)?,
                TaskStatus::Blocked,
                StatusOpts {
                    reason: Some(reason),
                    clear_claim: true,
                    patch: TaskPatch {
                        unblock_when: Some(Some(cond.to_string())),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        })
    }

    /// A task's stored `--until` condition.
    pub fn unblock_when(&self, task_id: &str) -> Result<Option<String>> {
        self.read(|c| {
            must_task(c, task_id)?;
            Ok(c.query_row(UNBLOCK_WHEN_SQL, [task_id], |r| r.get(0))?)
        })
    }

    /// Task id to condition, for the blocked tasks of a board that have one.
    pub fn unblock_conditions(&self, board_id: &str) -> Result<HashMap<String, String>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT id, unblock_when FROM tasks
                 WHERE board_id = ?1 AND status = 'blocked' AND unblock_when IS NOT NULL",
            )?;
            let rows = st.query_map([board_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// [`Service::release_satisfied_with`] against the live machine.
    pub fn release_satisfied(&self, board_id: &str) -> Result<Vec<String>> {
        // Most boards have nothing blocked: answer from a read, with no probe and no write lock.
        if self.unblock_conditions(board_id)?.is_empty() {
            return Ok(Vec::new());
        }
        let board = self.read(|c| must_board(c, board_id))?;
        let root = main_worktree(&board.repo_root).unwrap_or_default();
        let now = self.unix_now()?;
        let (answered, settled) = self.board_facts(board_id, now)?;
        let probe = SystemProbe::new(root, now).with_facts(answered, settled);
        self.release_satisfied_with(board_id, &probe)
    }

    /// Of the decisions and boards the board's `--until` conditions name, the answered and the
    /// settled (done or cancelled) ones.
    fn board_facts(&self, board_id: &str, now: i64) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut decisions = HashSet::new();
        let mut boards = HashSet::new();
        for c in self.unblock_conditions(board_id)?.values() {
            let Ok(u) = Unblock::parse(c, now) else {
                continue;
            };
            for cond in u.conds() {
                match cond {
                    Cond::Decision(id) => {
                        decisions.insert(id.clone());
                    }
                    Cond::Board(id) => {
                        boards.insert(id.clone());
                    }
                    _ => {}
                }
            }
        }
        if decisions.is_empty() && boards.is_empty() {
            return Ok((HashSet::new(), HashSet::new()));
        }
        self.read(|c| {
            let mut answered = HashSet::new();
            for id in decisions {
                if decision_answered_in(c, &id)? {
                    answered.insert(id);
                }
            }
            let mut settled = HashSet::new();
            for id in boards {
                if get_board(c, &id)?
                    .is_some_and(|b| matches!(b.status, BoardStatus::Done | BoardStatus::Cancelled))
                {
                    settled.insert(id);
                }
            }
            Ok((answered, settled))
        })
    }

    /// Moves every blocked task of an open board whose condition holds on `probe` back to ready
    /// (or pending, by the same readiness rule as `retry`), without counting an attempt, and
    /// records `task.unblocked` with the condition. Returns the released task ids in board order.
    /// A stored condition that no longer parses is left alone: the task stays blocked.
    pub fn release_satisfied_with(&self, board_id: &str, probe: &dyn Probe) -> Result<Vec<String>> {
        let conds = self.unblock_conditions(board_id)?;
        if conds.is_empty() {
            return Ok(Vec::new());
        }
        // Probe outside the write lock: PATH lookups and file checks take real time.
        let now = probe.now();
        let holding: HashMap<&str, &str> = conds
            .iter()
            .filter(|(_, c)| Unblock::parse(c, now).is_ok_and(|u| u.holds(probe)))
            .map(|(id, c)| (id.as_str(), c.as_str()))
            .collect();
        if holding.is_empty() {
            return Ok(Vec::new());
        }
        self.tx(|tx| {
            let board = must_board(tx, board_id)?;
            if !board.status.is_open() {
                return Ok(Vec::new());
            }
            let tasks = list_tasks(tx, board_id)?;
            let done: Vec<&str> = tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Done)
                .map(|t| t.id.as_str())
                .collect();
            let mut released = Vec::new();
            for t in &tasks {
                let Some(cond) = holding.get(t.id.as_str()) else {
                    continue;
                };
                // Re-checked under the lock: the task may have been retried or re-blocked since.
                let current: Option<String> =
                    tx.query_row(UNBLOCK_WHEN_SQL, [&t.id], |r| r.get(0))?;
                if t.status != TaskStatus::Blocked || current.as_deref() != Some(*cond) {
                    continue;
                }
                let ready = Self::set_status(tx, t, TaskStatus::Ready, StatusOpts::default())?;
                if board.status != BoardStatus::Running
                    || !t.depends_on.iter().all(|d| done.contains(&d.as_str()))
                {
                    Self::set_status(tx, &ready, TaskStatus::Pending, StatusOpts::default())?;
                }
                Self::event(
                    tx,
                    board_id,
                    EventType::TaskUnblocked,
                    json!({ "until": cond }),
                    Some(&t.id),
                    None,
                )?;
                released.push(t.id.clone());
            }
            Ok(released)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::main_worktree;

    #[test]
    fn main_worktree_strips_the_git_dir() {
        assert_eq!(main_worktree("/r/x/.git"), Some(PathBuf::from("/r/x")));
        assert_eq!(
            main_worktree("c:/repo/.git"),
            Some(PathBuf::from("c:/repo"))
        );
        assert_eq!(main_worktree("c:/.git"), Some(PathBuf::from("c:/")));
        assert_eq!(main_worktree("/r/x.git"), None);
        assert_eq!(main_worktree("/.git"), None);
    }
}

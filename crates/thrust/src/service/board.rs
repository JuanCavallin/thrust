//! Boards: create, lifecycle, settle, edit, replan, list and the resolve order.

use std::collections::HashMap;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::json;
use thrust_core::edit::{EditOp, PlanDiff, TaskChange, apply_edits, plan_diff, scope_additions};
use thrust_core::plan::{PlanFile, PlannedTask, WaveNode, check_plan, check_scope, plan_waves};
use thrust_core::scope::Scope;
use thrust_core::state::{BoardStatus, TaskStatus, board_can_transition};
use thrust_git::RepoId;
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::settings::BoardDefaults;
use super::{
    Board, BoardError, Code, Result, Service, StatusOpts, Task, TaskPatch, err, list_boards,
    list_tasks, must_board, must_task,
};

/// `shared` (the lite board) or `worktree` (merge queue), spec §4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardMode {
    #[default]
    Shared,
    Worktree,
}

impl BoardMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BoardMode::Shared => "shared",
            BoardMode::Worktree => "worktree",
        }
    }

    pub fn parse(s: &str) -> Option<BoardMode> {
        match s {
            "shared" => Some(BoardMode::Shared),
            "worktree" => Some(BoardMode::Worktree),
            _ => None,
        }
    }

    pub fn is_shared(&self) -> bool {
        *self == BoardMode::Shared
    }
}

/// Tasks per status, serialized as an object in `TASK_STATUSES` order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts(pub [usize; 9]);

impl Counts {
    fn index(s: TaskStatus) -> usize {
        TaskStatus::ALL
            .iter()
            .position(|x| *x == s)
            .expect("a known status")
    }

    pub fn get(&self, s: TaskStatus) -> usize {
        self.0[Self::index(s)]
    }
}

impl Serialize for Counts {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(9))?;
        for (st, n) in TaskStatus::ALL.iter().zip(self.0) {
            m.serialize_entry(st.as_str(), &n)?;
        }
        m.end()
    }
}

/// A board with its tasks, counts and waves (plan keys per wave).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoardView {
    pub board: Board,
    pub tasks: Vec<Task>,
    pub counts: Counts,
    pub waves: Vec<Vec<String>>,
}

/// What `board replan` found and, unless a dry run, applied.
#[derive(Debug, Clone, PartialEq)]
pub struct Replan {
    pub dry_run: bool,
    pub diff: PlanDiff,
    /// The edited board, when ops were applied.
    pub board: Option<BoardView>,
}

pub(crate) fn is_settled(s: TaskStatus) -> bool {
    matches!(s, TaskStatus::Done | TaskStatus::Cancelled)
}

/// The columns of a new board row besides its id, status and timestamps.
pub(crate) struct BoardRow<'a> {
    pub repo_key: &'a str,
    pub title: String,
    /// The verify argv as stored JSON.
    pub verify: Option<String>,
    pub session: Option<&'a str>,
    pub mode: BoardMode,
    pub target: Option<&'a str>,
    pub merge_approval: &'a str,
    /// The parent task and the board's depth, for a child board.
    pub parent: Option<(&'a str, u32)>,
}

/// `title`, else `plan.request`, else `file_name` without its extension.
pub(crate) fn board_title(plan: &PlanFile, title: Option<&str>, file_name: &str) -> String {
    title
        .map(str::to_owned)
        .or_else(|| plan.request.clone())
        .unwrap_or_else(|| strip_extension(file_name).to_owned())
}

/// The plan's verify argv as stored JSON, when it has a non-empty one.
pub(crate) fn plan_verify(plan: &PlanFile) -> Option<String> {
    plan.verify
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| serde_json::to_string(v).expect("strings serialize"))
}

/// Stores `check` as `boards.check_json`; an empty argv is stored as none.
fn set_check(tx: &Tx, board_id: &str, check: Option<&[String]>) -> Result<()> {
    let json = check
        .filter(|c| !c.is_empty())
        .map(|c| serde_json::to_string(c).expect("strings serialize"));
    tx.execute(
        "UPDATE boards SET check_json = ?1 WHERE id = ?2",
        rusqlite::params![json, board_id],
    )?;
    Ok(())
}

/// TS `basename(file).replace(/\.[^.]*$/, '')`.
fn strip_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) => &name[..i],
        None => name,
    }
}

impl<'s> Service<'s> {
    // ---- create and lifecycle

    /// The title is `title`, else `plan.request`, else `file_name` without its extension.
    /// `session` is recorded as the creator, which never changes (see roles).
    #[allow(clippy::too_many_arguments)]
    pub fn create_board(
        &self,
        repo: &RepoId,
        plan: &PlanFile,
        title: Option<&str>,
        file_name: &str,
        mode: BoardMode,
        target: Option<&str>,
        session: Option<&str>,
    ) -> Result<BoardView> {
        let defaults = BoardDefaults::default();
        self.create_board_with_check(
            repo, plan, None, title, file_name, mode, target, session, &defaults,
        )
    }

    /// [`Service::create_board`] that also stores the plan's `check` argv
    /// (`thrust_core::plan::parse_plan_check`) on the board, and the values `defaults` sets
    /// (its approval on a worktree board only), in the same transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn create_board_with_check(
        &self,
        repo: &RepoId,
        plan: &PlanFile,
        check: Option<&[String]>,
        title: Option<&str>,
        file_name: &str,
        mode: BoardMode,
        target: Option<&str>,
        session: Option<&str>,
        defaults: &BoardDefaults,
    ) -> Result<BoardView> {
        if target.is_some() && mode != BoardMode::Worktree {
            return err(Code::Invalid, "--target needs --mode worktree");
        }
        self.assert_plan(&plan.tasks)?;
        let row = BoardRow {
            repo_key: &repo.key,
            title: board_title(plan, title, file_name),
            verify: plan_verify(plan),
            session,
            mode,
            target,
            merge_approval: match mode {
                BoardMode::Worktree => defaults.approval.unwrap_or("auto"),
                BoardMode::Shared => "auto",
            },
            parent: None,
        };
        self.tx(|tx| {
            let board_id = self.insert_board(tx, plan, &row)?;
            set_check(tx, &board_id, check)?;
            super::settings::save_defaults(tx, &board_id, defaults)?;
            self.view(tx, &board_id)
        })
    }

    /// Sets (or with `None` clears) the board's `check` argv.
    pub fn set_board_check(&self, id: &str, check: Option<&[String]>) -> Result<()> {
        self.tx(|tx| {
            must_board(tx, id)?;
            set_check(tx, id, check)
        })
    }

    /// The board's `check` argv, when it has a non-empty one of strings.
    pub fn board_check(&self, id: &str) -> Result<Option<Vec<String>>> {
        self.read(|c| {
            must_board(c, id)?;
            let sql = "SELECT check_json FROM boards WHERE id = ?1";
            let json: Option<String> = c.query_row(sql, [id], |r| r.get(0))?;
            let argv = json.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
            Ok(argv.filter(|v| !v.is_empty()))
        })
    }

    /// Inserts a draft board, its tasks and `board.created`; returns the board id. A child
    /// board's event also names its parent task and depth.
    pub(crate) fn insert_board(
        &self,
        tx: &Tx,
        plan: &PlanFile,
        row: &BoardRow<'_>,
    ) -> Result<String> {
        let at = tx.now();
        let board_id = format!("b_{}", uuid::Uuid::new_v4());
        // Below a board of the loop, only the verify command the person approved runs.
        let approved = match row.parent {
            Some((t, _)) => {
                super::looprun::approved_verify(tx, &super::must_task(tx, t)?.board_id)?
            }
            None => None,
        };
        let verify = approved.or_else(|| row.verify.clone());
        let (parent_task, depth) = row.parent.map_or((None, 0), |(t, d)| (Some(t), d));
        tx.execute(
            "INSERT INTO boards (id, repo_root, title, status, verify_json, remote_json,
               created_by_session, created_at, updated_at, mode, target_ref, merge_approval,
               parent_task_id, depth)
             VALUES (?1, ?2, ?3, 'draft', ?4, NULL, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                board_id,
                row.repo_key,
                row.title,
                verify,
                row.session.filter(|s| !s.is_empty()),
                at,
                row.mode.as_str(),
                row.target,
                row.merge_approval,
                parent_task,
                depth
            ],
        )?;
        let ids: HashMap<String, String> = plan
            .tasks
            .iter()
            .map(|t| (t.key.clone(), new_task_id()))
            .collect();
        for p in &plan.tasks_with_rules() {
            self.insert_planned(tx, &board_id, p, &ids, &at)?;
        }
        let mut data = json!({ "title": row.title, "tasks": plan.tasks.len() });
        if let Some(t) = parent_task {
            data["parentTaskId"] = json!(t);
            data["depth"] = json!(depth);
        }
        Self::event(tx, &board_id, EventType::BoardCreated, data, None, None)?;
        Ok(board_id)
    }

    pub fn start(&self, id: &str) -> Result<BoardView> {
        self.tx(|tx| {
            Self::set_board_status(tx, &must_board(tx, id)?, BoardStatus::Running)?;
            Self::settle(tx, id)?;
            self.view(tx, id)
        })
    }

    pub fn pause(&self, id: &str) -> Result<BoardView> {
        self.tx(|tx| {
            Self::set_board_status(tx, &must_board(tx, id)?, BoardStatus::Paused)?;
            self.view(tx, id)
        })
    }

    pub fn resume(&self, id: &str) -> Result<BoardView> {
        self.start(id)
    }

    /// Cancels the board and every unsettled task. A failed task has no path to cancelled; it
    /// stays as the record of what failed.
    pub fn cancel(&self, id: &str) -> Result<BoardView> {
        self.tx(|tx| {
            Self::set_board_status(tx, &must_board(tx, id)?, BoardStatus::Cancelled)?;
            for t in list_tasks(tx, id)? {
                if !is_settled(t.status) && t.status != TaskStatus::Failed {
                    Self::set_status(
                        tx,
                        &t,
                        TaskStatus::Cancelled,
                        StatusOpts {
                            clear_claim: true,
                            ..Default::default()
                        },
                    )?;
                }
            }
            self.view(tx, id)
        })
    }

    /// Readies pending tasks whose dependencies are done, then completes the board when every
    /// task is done or cancelled. Only on a running board (TS `settle`). An unattended board stays
    /// open: its goals decide when it is done.
    pub fn settle(tx: &Tx, board_id: &str) -> Result<()> {
        let board = must_board(tx, board_id)?;
        if board.status != BoardStatus::Running {
            return Ok(());
        }
        let tasks = list_tasks(tx, board_id)?;
        let done: Vec<&str> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .map(|t| t.id.as_str())
            .collect();
        for t in &tasks {
            if t.status == TaskStatus::Pending
                && t.depends_on.iter().all(|d| done.contains(&d.as_str()))
            {
                Self::set_status(tx, t, TaskStatus::Ready, StatusOpts::default())?;
            }
        }
        if !tasks.is_empty()
            && tasks.iter().all(|t| is_settled(t.status))
            && super::unattended::goals::closes_itself(tx, board_id)?
        {
            Self::set_board_status(tx, &board, BoardStatus::Done)?;
        }
        Ok(())
    }

    pub(crate) fn set_board_status(tx: &Tx, board: &Board, to: BoardStatus) -> Result<()> {
        if !board_can_transition(board.status, to) {
            return err(
                Code::Conflict,
                format!("board cannot go from {} to {to}", board.status),
            );
        }
        tx.execute(
            "UPDATE boards SET status = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![to.as_str(), tx.now(), board.id],
        )?;
        Self::event(
            tx,
            &board.id,
            EventType::BoardStatus,
            json!({ "from": board.status, "to": to }),
            None,
            None,
        )?;
        Ok(())
    }

    // ---- edit and replan

    /// Applies a batch of edit ops as one transaction: only pending or ready tasks are edited,
    /// a removal leaves no dependents, and the edited plan is re-checked as a whole.
    pub fn edit(&self, id: &str, ops: &[EditOp]) -> Result<BoardView> {
        self.tx(|tx| {
            let board = must_board(tx, id)?;
            if !board.status.is_open() {
                return err(Code::Conflict, format!("board is {}", board.status));
            }
            let current = list_tasks(tx, id)?;
            let views: Vec<_> = current.iter().map(Task::view).collect();
            // A running task may gain scope paths if no other running task holds them.
            let mut widened: Vec<serde_json::Value> = Vec::new();
            for op in ops {
                let EditOp::Scope {
                    task_id,
                    write_scope,
                } = op
                else {
                    continue;
                };
                let Some((t, v)) = current.iter().zip(&views).find(|(t, _)| t.id == *task_id)
                else {
                    continue;
                };
                let Some(added) = scope_additions(v, write_scope, self.fold_case) else {
                    continue;
                };
                if added.is_empty() {
                    continue;
                }
                self.widen_conflict(tx, &board, t, &added)?;
                widened.push(json!({ "task": t.key, "added": added }));
            }
            let changes = apply_edits(&views, ops, self.fold_case)?;
            let key_of = |task_id: &str| {
                current
                    .iter()
                    .find(|t| t.id == task_id)
                    .map_or_else(|| task_id.to_owned(), |t| t.key.clone())
            };

            let at = tx.now();
            let mut added: Vec<&PlannedTask> = Vec::new();
            let mut to_pending: Vec<String> = Vec::new();
            for c in &changes {
                match c {
                    TaskChange::Remove { id } => {
                        tx.execute("DELETE FROM tasks WHERE id = ?1", [id])?;
                    }
                    TaskChange::Update {
                        id,
                        plan,
                        depends_on,
                        to_pending: pend,
                    } => {
                        // The column follows the plan only when the plan's choice changed.
                        let changed = current.iter().any(|t| {
                            t.id == *id
                                && t.plan_or_fallback().extra.get("executor")
                                    != plan.extra.get("executor")
                        });
                        let executor = changed.then(|| self.planned_executor(plan)).transpose()?;
                        Self::patch(
                            tx,
                            id,
                            TaskPatch {
                                executor,
                                title: Some(plan.title.clone()),
                                acceptance: Some(plan.acceptance.clone()),
                                write_scope: Some(plan.write_scope.clone()),
                                depends_on: depends_on.clone(),
                                plan: Some(plan.clone()),
                                ..Default::default()
                            },
                        )?;
                        if *pend {
                            to_pending.push(id.clone());
                        }
                    }
                    TaskChange::Add { plan } => added.push(plan),
                }
            }
            let mut ids: HashMap<String, String> = current
                .iter()
                .map(|t| (t.key.clone(), t.id.clone()))
                .collect();
            for p in &added {
                ids.insert(p.key.clone(), new_task_id());
            }
            for p in &added {
                self.insert_planned(tx, id, p, &ids, &at)?;
            }
            for task_id in &to_pending {
                let t = must_task(tx, task_id)?;
                if t.status == TaskStatus::Ready {
                    Self::set_status(tx, &t, TaskStatus::Pending, StatusOpts::default())?;
                }
            }
            tx.execute(
                "UPDATE boards SET updated_at = ?1 WHERE id = ?2",
                rusqlite::params![at, id],
            )?;
            // Removed and updated in the order the ops first named them, as TS does.
            let mut removed: Vec<String> = Vec::new();
            let mut updated: Vec<String> = Vec::new();
            for op in ops {
                let (list, task_id) = match op {
                    EditOp::Remove { task_id } => (&mut removed, task_id),
                    EditOp::Scope { task_id, .. } => (&mut updated, task_id),
                    EditOp::Update(u) => (&mut updated, &u.task_id),
                    EditOp::Add { .. } => continue,
                };
                if !list.contains(task_id) {
                    list.push(task_id.clone());
                }
            }
            let mut data = json!({
                "added": added.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(),
                "removed": removed.iter().map(|t| key_of(t)).collect::<Vec<_>>(),
                "updated": updated.iter().map(|t| key_of(t)).collect::<Vec<_>>(),
            });
            if !widened.is_empty() {
                data["widened"] = widened.into();
            }
            Self::event(tx, id, EventType::BoardEdited, data, None, None)?;
            Self::settle(tx, id)?;
            self.view(tx, id)
        })
    }

    /// Diffs the board against a revised plan by key and, unless `dry_run`, applies the ops.
    /// Started work the plan dropped is listed, never removed.
    pub fn replan(&self, id: &str, revised: &[PlannedTask], dry_run: bool) -> Result<Replan> {
        let current = self.read(|c| {
            must_board(c, id)?;
            list_tasks(c, id)
        })?;
        let views: Vec<_> = current.iter().map(Task::view).collect();
        let diff = plan_diff(&views, revised);
        let board = if !dry_run && !diff.ops.is_empty() {
            Some(self.edit(id, &diff.ops)?)
        } else {
            None
        };
        Ok(Replan {
            dry_run,
            diff,
            board,
        })
    }

    // ---- reads

    /// Every board, or one repo's, oldest first.
    pub fn list(&self, repo: Option<&str>) -> Result<Vec<Board>> {
        self.read(|c| list_boards(c, repo, false))
    }

    pub fn show(&self, id: &str) -> Result<BoardView> {
        self.read(|c| self.view(c, id))
    }

    /// The repo's open boards: running, then paused, then draft; newest first within each, so
    /// a fresh draft never hides live work.
    pub fn open_boards(&self, repo: &str) -> Result<Vec<BoardView>> {
        self.read(|c| {
            ranked_open_boards(c, repo)?
                .iter()
                .map(|b| self.view(c, &b.id))
                .collect()
        })
    }

    /// The first of [`Service::open_boards`]; only that board's view is built.
    pub fn board_for_repo(&self, repo: &str) -> Result<Option<BoardView>> {
        self.read(|c| match ranked_open_boards(c, repo)?.first() {
            Some(b) => Ok(Some(self.view(c, &b.id)?)),
            None => Ok(None),
        })
    }

    /// `explicit` if given (it must exist); else the first open board; else the newest board;
    /// else NOT_FOUND. Reads board rows only: hooks call this often.
    /// The repository's open board, if it has one ([`Service::resolve_board`] also finds closed
    /// ones).
    pub(crate) fn open_board(&self, repo: &str) -> Result<Option<Board>> {
        self.read(|c| Ok(ranked_open_boards(c, repo)?.into_iter().next()))
    }

    pub fn resolve_board(&self, repo: &str, explicit: Option<&str>) -> Result<Board> {
        self.read(|c| {
            if let Some(id) = explicit {
                return must_board(c, id);
            }
            if let Some(b) = ranked_open_boards(c, repo)?.into_iter().next() {
                return Ok(b);
            }
            list_boards(c, Some(repo), false)?
                .pop()
                .ok_or_else(|| BoardError::new(Code::NotFound, "no board for this repository"))
        })
    }

    pub(crate) fn view(&self, c: &Conn, id: &str) -> Result<BoardView> {
        let board = must_board(c, id)?;
        let tasks = list_tasks(c, id)?;
        let mut counts = Counts::default();
        for t in &tasks {
            counts.0[Counts::index(t.status)] += 1;
        }
        let waves = self.waves(&tasks);
        Ok(BoardView {
            board,
            tasks,
            counts,
            waves,
        })
    }

    /// TS `planWaves` over the stored tasks, by plan key.
    fn waves(&self, tasks: &[Task]) -> Vec<Vec<String>> {
        let scopes: Vec<Option<Scope>> = tasks
            .iter()
            .map(|t| Scope::parse(&t.write_scope, self.fold_case).ok())
            .collect();
        // Dependencies are task ids; the waves speak in keys. An unknown id stays as it is and
        // is ignored by `plan_waves`.
        let deps: Vec<Vec<String>> = tasks
            .iter()
            .map(|t| {
                t.depends_on
                    .iter()
                    .map(|d| {
                        tasks
                            .iter()
                            .find(|x| x.id == *d)
                            .map_or_else(|| d.clone(), |x| x.key.clone())
                    })
                    .collect()
            })
            .collect();
        let nodes: Vec<WaveNode<'_>> = tasks
            .iter()
            .zip(&deps)
            .zip(&scopes)
            .map(|((t, d), s)| WaveNode {
                id: &t.key,
                deps: d,
                scope: s.as_ref(),
            })
            .collect();
        plan_waves(&nodes)
    }

    // ---- internals

    pub(crate) fn assert_plan(&self, tasks: &[PlannedTask]) -> Result<()> {
        if tasks.is_empty() {
            return err(Code::Invalid, "a board needs at least one task");
        }
        let report = check_plan(tasks, self.fold_case);
        if !report.ok {
            let messages: Vec<&str> = report.problems.iter().map(|p| p.message.as_str()).collect();
            return Err(BoardError {
                code: Code::Invalid,
                message: format!("invalid plan: {}", messages.join("; ")),
                problems: report.problems,
            });
        }
        Ok(())
    }

    /// The plan's `executor`, else the service's default.
    fn planned_executor(&self, p: &PlannedTask) -> Result<thrust_core::executor::Executor> {
        match p.extra.get("executor") {
            Some(v) => v
                .as_str()
                .and_then(thrust_core::executor::Executor::parse)
                .ok_or_else(|| BoardError::new(Code::Invalid, "executor must be claude or codex")),
            None => Ok(self.executor.unwrap_or(self.provider)),
        }
    }

    pub(crate) fn insert_planned(
        &self,
        tx: &Tx,
        board_id: &str,
        p: &PlannedTask,
        ids: &HashMap<String, String>,
        at: &str,
    ) -> Result<()> {
        let (scope, _) = check_scope(&p.write_scope, self.fold_case)
            .map_err(|m| BoardError::new(Code::Invalid, m))?;
        let deps: Vec<&str> = p
            .depends_on_keys
            .iter()
            .map(|k| ids.get(k).map_or(k.as_str(), String::as_str))
            .collect();
        let executor = self.planned_executor(p)?;
        tx.execute(
            "INSERT INTO tasks (id, board_id, key, title, acceptance, write_scope_json,
               depends_on_json, status, plan_json, created_at, updated_at, created_by, executor)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9, ?9, ?10, ?11)",
            rusqlite::params![
                ids[&p.key],
                board_id,
                p.key,
                p.title,
                p.acceptance,
                serde_json::to_string(&scope).expect("strings serialize"),
                serde_json::to_string(&deps).expect("strings serialize"),
                serde_json::to_string(p).expect("a plan serializes"),
                at,
                self.provider.name(),
                executor.name()
            ],
        )?;
        Ok(())
    }

    /// Records the route the board skill chose. With no board the event lands under
    /// `repo:<key>` (or `repo:none`): events have no foreign key.
    pub fn record_intent(
        &self,
        session: &str,
        mode: &str,
        explicit: bool,
        board_id: Option<&str>,
        repo_key: Option<&str>,
    ) -> Result<i64> {
        let board = board_id.map_or_else(
            || format!("repo:{}", repo_key.unwrap_or("none")),
            str::to_owned,
        );
        self.tx(|tx| {
            Self::event(
                tx,
                &board,
                EventType::IntentChosen,
                json!({ "mode": mode, "explicit": explicit }),
                None,
                Some(session),
            )
        })
    }
}

/// Open boards of a repo ranked running, paused, draft; newest first within each.
fn ranked_open_boards(c: &Conn, repo: &str) -> Result<Vec<Board>> {
    let mut boards = list_boards(c, Some(repo), true)?;
    // Oldest first from the store; the stable sort keeps newest first per status.
    boards.reverse();
    boards.sort_by_key(|b| match b.status {
        BoardStatus::Running => 0,
        BoardStatus::Paused => 1,
        BoardStatus::Draft => 2,
        _ => 3,
    });
    Ok(boards)
}

pub(crate) fn new_task_id() -> String {
    format!("t_{}", uuid::Uuid::new_v4())
}

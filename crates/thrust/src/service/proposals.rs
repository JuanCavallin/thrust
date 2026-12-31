//! Task proposals: a worker suggests a new task or an edit to a pending one; the planner
//! accepts or dismisses on the user's word. Accepting goes through the same `add_task` and
//! `edit` paths as the planner's own commands, so every guard there still holds.

use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::json;
use thrust_core::edit::{EditOp, TaskView, Update, apply_edits, scope_additions};
use thrust_core::plan::PlannedTask;
use thrust_core::related::{RelatedQuery, RelatedTask, Strength};
use thrust_core::state::TaskStatus;
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::merge::classify::is_test_path;
use super::task::unique_key;
use super::{
    BoardError, BoardView, Code, NewTask, Result, Service, bad_row, err, list_tasks, must_board,
    strings_col, to_json,
};

pub const MAX_OPEN_PER_SESSION: usize = 5;
/// The sender and `decided_by` when the caller gave no session.
const PLANNER: &str = "planner";
pub const MAX_OPEN_PER_BOARD: usize = 40;
/// `decided_by` (and message sender) of a proposal the board accepted itself: a fix task's
/// session adding test or fixture paths to its own running task's scope.
pub const SYSTEM: &str = "system";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProposalOp {
    Add,
    Update,
}

impl ProposalOp {
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalOp::Add => "add",
            ProposalOp::Update => "update",
        }
    }

    pub fn parse(s: &str) -> Option<ProposalOp> {
        match s {
            "add" => Some(ProposalOp::Add),
            "update" => Some(ProposalOp::Update),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProposalStatus {
    Proposed,
    Accepted,
    Dismissed,
    Duplicate,
}

impl ProposalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ProposalStatus::Proposed => "proposed",
            ProposalStatus::Accepted => "accepted",
            ProposalStatus::Dismissed => "dismissed",
            ProposalStatus::Duplicate => "duplicate",
        }
    }

    pub fn parse(s: &str) -> Option<ProposalStatus> {
        match s {
            "proposed" => Some(ProposalStatus::Proposed),
            "accepted" => Some(ProposalStatus::Accepted),
            "dismissed" => Some(ProposalStatus::Dismissed),
            "duplicate" => Some(ProposalStatus::Duplicate),
            _ => None,
        }
    }
}

/// A `task_proposals` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub id: String,
    pub board_id: String,
    pub op: ProposalOp,
    pub task_id: Option<String>,
    pub title: Option<String>,
    pub acceptance: Option<String>,
    pub write_scope: Option<Vec<String>>,
    pub depends_on_keys: Vec<String>,
    pub reason: String,
    pub proposed_by: String,
    pub proposed_from_task: Option<String>,
    pub status: ProposalStatus,
    pub duplicate_of: Option<String>,
    pub possible_duplicate_of: Option<String>,
    pub decided_by: Option<String>,
    pub decided_reason: Option<String>,
    pub decided_at: Option<String>,
    pub created_at: String,
}

/// What a worker proposes. `Add` needs title, acceptance and scope; `Update` needs a task and
/// at least one of title, acceptance, scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProposal {
    pub op: ProposalOp,
    pub task_id: Option<String>,
    pub title: Option<String>,
    pub acceptance: Option<String>,
    pub write_scope: Option<Vec<String>>,
    pub depends_on_keys: Vec<String>,
    pub reason: String,
}

const COLS: &str = "id, board_id, op, task_id, title, acceptance, write_scope_json, \
     depends_on_json, reason, proposed_by, proposed_from_task, status, duplicate_of, \
     possible_duplicate_of, decided_by, decided_reason, decided_at, created_at";

fn proposal_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Proposal> {
    let op: String = r.get(2)?;
    let status: String = r.get(11)?;
    let scope: Option<String> = r.get(6)?;
    Ok(Proposal {
        id: r.get(0)?,
        board_id: r.get(1)?,
        op: ProposalOp::parse(&op).ok_or_else(|| bad_row("proposal op", &op))?,
        task_id: r.get(3)?,
        title: r.get(4)?,
        acceptance: r.get(5)?,
        write_scope: scope.map(|s| strings_col(Some(s))),
        depends_on_keys: strings_col(r.get(7)?),
        reason: r.get(8)?,
        proposed_by: r.get(9)?,
        proposed_from_task: r.get(10)?,
        status: ProposalStatus::parse(&status)
            .ok_or_else(|| bad_row("proposal status", &status))?,
        duplicate_of: r.get(12)?,
        possible_duplicate_of: r.get(13)?,
        decided_by: r.get(14)?,
        decided_reason: r.get(15)?,
        decided_at: r.get(16)?,
        created_at: r.get(17)?,
    })
}

fn get_proposal(c: &Conn, id: &str) -> Result<Option<Proposal>> {
    Ok(c.query_row(
        &format!("SELECT {COLS} FROM task_proposals WHERE id = ?1"),
        [id],
        proposal_from,
    )
    .optional()?)
}

fn must_proposal(c: &Conn, id: &str) -> Result<Proposal> {
    get_proposal(c, id)?.ok_or_else(|| BoardError::new(Code::NotFound, format!("no proposal {id}")))
}

fn count_open(c: &Conn, column: &str, value: &str) -> Result<usize> {
    let n: i64 = c.query_row(
        &format!("SELECT COUNT(*) FROM task_proposals WHERE {column} = ?1 AND status = 'proposed'"),
        [value],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

fn nonempty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.trim().is_empty())
}

impl<'s> Service<'s> {
    /// Stores a proposal after the checks `task add` / `edit` would apply, the caps and the
    /// duplicate check; all in one transaction so the caps cannot be raced.
    pub fn propose(
        &self,
        board_id: &str,
        session: &str,
        from_task: Option<&str>,
        p: &NewProposal,
    ) -> Result<Proposal> {
        self.tx(|tx| {
            let board = must_board(tx, board_id)?;
            if !board.status.is_open() {
                return err(Code::Conflict, format!("board is {}", board.status));
            }
            if p.reason.trim().is_empty() {
                return err(Code::Invalid, "a proposal needs a reason");
            }
            self.validate_proposal(tx, board_id, p)?;

            if count_open(tx, "proposed_by", session)? >= MAX_OPEN_PER_SESSION {
                return err(
                    Code::Conflict,
                    format!("this session already has {MAX_OPEN_PER_SESSION} open proposals"),
                );
            }
            if count_open(tx, "board_id", board_id)? >= MAX_OPEN_PER_BOARD {
                return err(
                    Code::Conflict,
                    format!("this board already has {MAX_OPEN_PER_BOARD} open proposals"),
                );
            }

            let (mut status, mut duplicate_of, mut possible) =
                (ProposalStatus::Proposed, None, None);
            let mut similar = Vec::new();
            if p.op == ProposalOp::Add {
                let hits = Self::related_in_with(
                    tx,
                    board_id,
                    &RelatedQuery {
                        text: Some(format!(
                            "{}\n{}",
                            p.title.as_deref().unwrap_or_default(),
                            p.acceptance.as_deref().unwrap_or_default()
                        )),
                        paths: p.write_scope.clone().unwrap_or_default(),
                        // Only open work counts; finished tasks are not duplicates.
                        exclude_task_ids: list_tasks(tx, board_id)?
                            .into_iter()
                            .filter(|t| t.status == TaskStatus::Done)
                            .map(|t| t.id)
                            .collect(),
                        ..Default::default()
                    },
                    open_add_proposals(tx, board_id)?,
                )?;
                similar.extend(hits.iter().map(|h| h.task_id.clone()));
                if let Some(top) = hits.first() {
                    if top.strength == Strength::Strong {
                        status = ProposalStatus::Duplicate;
                        duplicate_of = Some(top.task_id.clone());
                    } else {
                        possible = Some(top.task_id.clone());
                    }
                }
            }

            let id = format!("p_{}", uuid::Uuid::new_v4().simple());
            let at = tx.now();
            tx.execute(
                "INSERT INTO task_proposals (id, board_id, op, task_id, title, acceptance, \
                 write_scope_json, depends_on_json, reason, proposed_by, proposed_from_task, \
                 status, duplicate_of, possible_duplicate_of, created_at, created_by) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                rusqlite::params![
                    id,
                    board_id,
                    p.op.as_str(),
                    p.task_id,
                    p.title,
                    p.acceptance,
                    p.write_scope.as_ref().map(to_json),
                    to_json(&p.depends_on_keys),
                    p.reason,
                    session,
                    from_task,
                    status.as_str(),
                    duplicate_of,
                    possible,
                    at,
                    self.provider.name(),
                ],
            )?;
            Self::event(
                tx,
                board_id,
                EventType::ProposalCreated,
                json!({
                    "proposalId": id, "op": p.op, "status": status,
                    "duplicateOf": duplicate_of, "possibleDuplicateOf": possible,
                }),
                p.task_id.as_deref(),
                Some(session),
            )?;
            if status == ProposalStatus::Proposed
                && (self.auto_accepts(tx, &board, session, from_task, p)?
                    || self.leaf_accepts(tx, &board, p, &similar)?)
            {
                self.accept_proposal(&id, Some(SYSTEM), None)?;
            }
            must_proposal(tx, &id)
        })
    }

    /// Whether a fix task's own session widens its running task's scope with test or fixture
    /// paths only, and no other running task holds them: the one proposal that needs no person.
    /// Anything else (a title or acceptance change, a narrowing, a source path, an overlap, a
    /// task that is not a running fix held by the proposer) waits for the planner as usual.
    fn auto_accepts(
        &self,
        tx: &Tx,
        board: &super::Board,
        session: &str,
        from_task: Option<&str>,
        p: &NewProposal,
    ) -> Result<bool> {
        let (ProposalOp::Update, Some(task_id), Some(scope)) =
            (p.op, p.task_id.as_deref(), p.write_scope.as_ref())
        else {
            return Ok(false);
        };
        if from_task != Some(task_id) || p.title.is_some() || p.acceptance.is_some() {
            return Ok(false);
        }
        let Some(t) = super::get_task(tx, task_id)? else {
            return Ok(false);
        };
        if t.status != TaskStatus::Running
            || t.claimed_by.as_deref() != Some(session)
            || super::merge::queue::fix_parent(tx, &t)?.is_none()
        {
            return Ok(false);
        }
        let Some(added) = scope_additions(&t.view(), scope, self.fold_case) else {
            return Ok(false);
        };
        if added.is_empty()
            || !added
                .iter()
                .all(|g| is_test_path(g.strip_prefix("./").unwrap_or(g)))
        {
            return Ok(false);
        }
        Ok(self.widen_conflict(tx, board, &t, &added).is_ok())
    }

    /// Whether an unattended board takes the new task `p` without asking its planner: it names
    /// its files, no unfinished task it does not wait for writes any of them, and the board has
    /// room. The caller has ruled out a similar task.
    fn leaf_accepts(
        &self,
        tx: &Tx,
        board: &super::Board,
        p: &NewProposal,
        similar: &[String],
    ) -> Result<bool> {
        use super::unattended::stuck::{unfinished, waits_for};
        let scope = p.write_scope.as_deref().unwrap_or_default();
        if p.op != ProposalOp::Add
            || scope.is_empty()
            || super::unattended::load(tx, &board.id)?.is_none()
        {
            return Ok(false);
        }
        let tasks = list_tasks(tx, &board.id)?;
        let waits = |id: &str| {
            let mut on = tasks.iter().filter(|t| p.depends_on_keys.contains(&t.key));
            on.any(|t| waits_for(&tasks, &t.id, id))
        };
        let mut open = tasks.iter().filter(|t| unfinished(t));
        Ok(open.clone().count() < super::unattended::MAX_UNFINISHED
            // A task shares files with the one it follows, which makes the two look alike.
            && similar.iter().all(|id| waits(id))
            && open.all(|t| waits(&t.id) || !self.scopes_overlap(&t.write_scope, scope)))
    }

    /// A board's proposals, oldest first; of one status when given.
    pub fn proposals(
        &self,
        board_id: &str,
        status: Option<ProposalStatus>,
    ) -> Result<Vec<Proposal>> {
        self.read(|c| {
            let mut st = c.prepare_cached(&format!(
                "SELECT {COLS} FROM task_proposals \
                 WHERE board_id = ?1 AND (?2 IS NULL OR status = ?2) ORDER BY created_at, rowid"
            ))?;
            let rows = st.query_map(
                rusqlite::params![board_id, status.map(ProposalStatus::as_str)],
                proposal_from,
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Applies a proposal through `add_task` / `edit`. If they refuse, nothing is written and
    /// the proposal stays `proposed`. Accepting an accepted proposal returns it unchanged.
    pub fn accept_proposal(
        &self,
        id: &str,
        by: Option<&str>,
        related: Option<(&str, &str)>,
    ) -> Result<(Proposal, BoardView)> {
        self.tx(|tx| {
            let p = must_proposal(tx, id)?;
            match p.status {
                ProposalStatus::Accepted => return Ok((p.clone(), self.show(&p.board_id)?)),
                ProposalStatus::Dismissed => {
                    return err(Code::Conflict, format!("proposal {id} was dismissed"));
                }
                ProposalStatus::Duplicate => {
                    return err(
                        Code::Conflict,
                        format!(
                            "proposal {id} duplicates {}",
                            p.duplicate_of.as_deref().unwrap_or("existing work")
                        ),
                    );
                }
                ProposalStatus::Proposed => {}
            }
            let board = must_board(tx, &p.board_id)?;
            if !board.status.is_open() {
                return err(Code::Conflict, format!("board is {}", board.status));
            }
            match p.op {
                ProposalOp::Add => {
                    let taken: Vec<String> = list_tasks(tx, &p.board_id)?
                        .into_iter()
                        .map(|t| t.key)
                        .collect();
                    let title = p.title.clone().unwrap_or_default();
                    let provider = tx.query_row(
                        "SELECT created_by FROM task_proposals WHERE id=?1",
                        [id],
                        |r| super::executor_col(r, 0),
                    )?;
                    Service::new(self.store, self.fold_case)
                        .with_routing(Some(provider), self.executor)
                        .add_task(
                            &p.board_id,
                            &NewTask {
                                key: unique_key(&title, &taken),
                                title,
                                acceptance: p.acceptance.clone().unwrap_or_default(),
                                write_scope: p.write_scope.clone().unwrap_or_default(),
                                depends_on_keys: p.depends_on_keys.clone(),
                            },
                            by,
                            related,
                        )?;
                }
                ProposalOp::Update => {
                    self.edit(&p.board_id, &update_ops(&p))?;
                }
            }
            let at = tx.now();
            tx.execute(
                "UPDATE task_proposals SET status = 'accepted', decided_by = ?1, decided_at = ?2 \
                 WHERE id = ?3",
                rusqlite::params![by.unwrap_or(PLANNER), at, id],
            )?;
            Self::insert_message(
                tx,
                &p.board_id,
                by.unwrap_or(PLANNER),
                Some(&p.proposed_by),
                &format!("proposal {id} accepted"),
                &at,
            )?;
            Self::event(
                tx,
                &p.board_id,
                EventType::ProposalAccepted,
                json!({ "proposalId": id, "op": p.op }),
                p.task_id.as_deref(),
                by,
            )?;
            Ok((must_proposal(tx, id)?, self.show(&p.board_id)?))
        })
    }

    /// Dismisses a `proposed` proposal. Dismissing a dismissed one returns it unchanged.
    pub fn dismiss_proposal(
        &self,
        id: &str,
        by: Option<&str>,
        reason: Option<&str>,
    ) -> Result<Proposal> {
        self.tx(|tx| {
            let p = must_proposal(tx, id)?;
            match p.status {
                ProposalStatus::Dismissed => return Ok(p),
                ProposalStatus::Accepted => {
                    return err(
                        Code::Conflict,
                        format!("proposal {id} is already {}", p.status.as_str()),
                    );
                }
                ProposalStatus::Proposed | ProposalStatus::Duplicate => {}
            }
            let reason = reason.filter(|r| !r.trim().is_empty());
            let at = tx.now();
            tx.execute(
                "UPDATE task_proposals SET status = 'dismissed', decided_by = ?1, \
                 decided_reason = ?2, decided_at = ?3 WHERE id = ?4",
                rusqlite::params![by.unwrap_or(PLANNER), reason, at, id],
            )?;
            let body = match reason {
                Some(r) => format!("proposal {id} dismissed: {r}"),
                None => format!("proposal {id} dismissed"),
            };
            Self::insert_message(
                tx,
                &p.board_id,
                by.unwrap_or(PLANNER),
                Some(&p.proposed_by),
                &body,
                &at,
            )?;
            Self::event(
                tx,
                &p.board_id,
                EventType::ProposalDismissed,
                json!({ "proposalId": id, "reason": reason }),
                p.task_id.as_deref(),
                by,
            )?;
            must_proposal(tx, id)
        })
    }

    /// Dry-runs the proposal through the edit logic, so it fails for the worker now with the
    /// error `task add` / `edit` would give later.
    fn validate_proposal(&self, tx: &Tx, board_id: &str, p: &NewProposal) -> Result<()> {
        let tasks = list_tasks(tx, board_id)?;
        let views: Vec<TaskView> = tasks.iter().map(|t| t.view()).collect();
        let ops = match p.op {
            ProposalOp::Add => {
                let (Some(title), Some(acceptance), Some(scope)) =
                    (nonempty(&p.title), nonempty(&p.acceptance), &p.write_scope)
                else {
                    return err(
                        Code::Invalid,
                        "an added task needs a title, acceptance and scope",
                    );
                };
                let taken: Vec<String> = tasks.iter().map(|t| t.key.clone()).collect();
                vec![EditOp::Add {
                    tasks: vec![PlannedTask {
                        key: unique_key(title, &taken),
                        title: title.to_owned(),
                        acceptance: acceptance.to_owned(),
                        write_scope: scope.clone(),
                        depends_on_keys: p.depends_on_keys.clone(),
                        workflow_id: "default".into(),
                        criteria: None,
                        extra: Default::default(),
                    }],
                }]
            }
            ProposalOp::Update => {
                let Some(task_id) = p.task_id.as_deref() else {
                    return err(Code::Invalid, "an update needs a task id");
                };
                if p.title.is_none() && p.acceptance.is_none() && p.write_scope.is_none() {
                    return err(
                        Code::Invalid,
                        "an update needs a title, acceptance or scope",
                    );
                }
                if !p.depends_on_keys.is_empty() {
                    return err(Code::Invalid, "an update cannot change dependencies");
                }
                if p.title.is_some() && nonempty(&p.title).is_none()
                    || p.acceptance.is_some() && nonempty(&p.acceptance).is_none()
                {
                    return err(Code::Invalid, "title and acceptance cannot be empty");
                }
                update_ops_of(task_id, &p.title, &p.acceptance, &p.write_scope)
            }
        };
        apply_edits(&views, &ops, self.fold_case)?;
        Ok(())
    }
}

fn update_ops(p: &Proposal) -> Vec<EditOp> {
    update_ops_of(
        p.task_id.as_deref().unwrap_or_default(),
        &p.title,
        &p.acceptance,
        &p.write_scope,
    )
}

fn update_ops_of(
    task_id: &str,
    title: &Option<String>,
    acceptance: &Option<String>,
    scope: &Option<Vec<String>>,
) -> Vec<EditOp> {
    let mut ops = Vec::new();
    if title.is_some() || acceptance.is_some() {
        ops.push(EditOp::Update(Update {
            task_id: task_id.to_owned(),
            title: title.clone(),
            acceptance: acceptance.clone(),
            ..Default::default()
        }));
    }
    if let Some(write_scope) = scope {
        ops.push(EditOp::Scope {
            task_id: task_id.to_owned(),
            write_scope: write_scope.clone(),
        });
    }
    ops
}

/// Open `add` proposals as matcher inputs, so a second proposal of the same work is caught.
fn open_add_proposals(c: &Conn, board_id: &str) -> Result<Vec<RelatedTask>> {
    let mut st = c.prepare_cached(&format!(
        "SELECT {COLS} FROM task_proposals \
         WHERE board_id = ?1 AND status = 'proposed' AND op = 'add' ORDER BY created_at, rowid"
    ))?;
    let rows = st.query_map([board_id], proposal_from)?;
    let mut out = Vec::new();
    for p in rows {
        let p = p?;
        out.push(RelatedTask {
            id: p.id,
            key: None,
            title: p.title.unwrap_or_default(),
            acceptance: p.acceptance.unwrap_or_default(),
            write_scope: p.write_scope.unwrap_or_default(),
            status: TaskStatus::Pending,
            criteria: Vec::new(),
        });
    }
    Ok(out)
}

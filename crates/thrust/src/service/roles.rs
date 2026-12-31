//! Session roles and the role gate, exactly board-lite's `roles.ts`. A session is a worker iff
//! it holds a running task on a board another session created; workers may only act on their
//! own task, and editing or replanning is the planner's.

use std::str::FromStr;

use serde::Serialize;
use thrust_core::state::{BoardStatus, TaskStatus};

use super::{BoardError, BoardView, Code, Result, Service, get_board, held_by};

/// What a worker session may do with an action. Planners may run every action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerAccess {
    /// Any task, or none: reads, and commands whose service checks that the caller holds the
    /// task it names (`decision raise`, `plan subplan`; spec 2026-12-15 sections 5 and 6); a
    /// check's output is read by its handle, which its service ties to the task that ran it.
    Any,
    /// Only on one of the worker's own tasks.
    Own,
    /// Planners only.
    Never,
}

/// The action table, one line per `group.cmd` of the CLI: the variant, its name, and what a
/// worker may do with it (`[any]`, `[own]`, or nothing for planners only). Adding a CLI command
/// that goes through the role gate is a line here, beside its entry in the CLI registry
/// (`cli/registry.rs`); a test there fails when the two drift. `task claim` and `task start`
/// carry no tag: [`authorize`] treats them on their own.
macro_rules! actions {
    (@access) => { WorkerAccess::Never };
    (@access any) => { WorkerAccess::Any };
    (@access own) => { WorkerAccess::Own };
    ($($variant:ident => $name:literal $([$access:ident])?,)*) => {
        /// Every `group.cmd` of the CLI; the CLI's command table is keyed on this.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum BoardAction {
            $($variant,)*
        }

        impl BoardAction {
            pub const ALL: &'static [BoardAction] = &[$(BoardAction::$variant,)*];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(BoardAction::$variant => $name,)*
                }
            }

            /// What a worker session may do with the action.
            pub fn worker_access(self) -> WorkerAccess {
                match self {
                    $(BoardAction::$variant => actions!(@access $($access)?),)*
                }
            }
        }

        impl FromStr for BoardAction {
            type Err = BoardError;
            fn from_str(s: &str) -> Result<Self> {
                match s {
                    $($name => Ok(BoardAction::$variant),)*
                    _ => Err(BoardError::new(Code::Invalid, format!("unknown command: {s}"))),
                }
            }
        }
    };
}

actions! {
    PlanCheck => "plan.check" [any],
    BoardCreate => "board.create",
    BoardStart => "board.start",
    BoardPause => "board.pause",
    BoardResume => "board.resume",
    BoardCancel => "board.cancel",
    BoardShow => "board.show" [any],
    BoardList => "board.list" [any],
    BoardEdit => "board.edit",
    BoardReplan => "board.replan",
    BoardPush => "board.push",
    BoardContext => "board.context" [any],
    BoardIntent => "board.intent" [any],
    BoardReport => "board.report" [any],
    BoardWait => "board.wait" [any],
    TaskAdd => "task.add",
    TaskUpdate => "task.update",
    TaskRm => "task.rm",
    TaskShow => "task.show" [any],
    TaskClaim => "task.claim",
    TaskStart => "task.start",
    TaskRelease => "task.release" [own],
    TaskNote => "task.note" [own],
    TaskDone => "task.done" [own],
    TaskVerify => "task.verify" [own],
    TaskRetry => "task.retry",
    TaskCancel => "task.cancel",
    TaskBlock => "task.block" [own],
    TaskRelated => "task.related" [any],
    TaskAmend => "task.amend" [own],
    TaskPropose => "task.propose" [any],
    TaskProposals => "task.proposals" [any],
    TaskAccept => "task.accept",
    TaskDismiss => "task.dismiss",
    // Who may answer one is settled by who holds its task (`service::unattended::findings`).
    FindingAdd => "finding.add" [any],
    FindingTake => "finding.take" [any],
    FindingDecline => "finding.decline" [any],
    FindingLs => "finding.ls" [any],
    FindingShow => "finding.show" [any],
    MemoryPropose => "memory.propose" [own],
    MemoryLs => "memory.ls" [any],
    MemoryShow => "memory.show" [any],
    MemoryReject => "memory.reject",
    MemoryRestore => "memory.restore",
    MemoryApprove => "memory.approve",
    MsgSend => "msg.send" [any],
    MsgInbox => "msg.inbox" [any],
    MergeRun => "merge.run",
    MergeCheck => "merge.check",
    MergeStatus => "merge.status" [any],
    MergeApprove => "merge.approve",
    MergeReject => "merge.reject",
    // The planner (spec 2026-12-15).
    MapArch => "map.arch" [any],
    PlanLint => "plan.lint" [any],
    PlanRepair => "plan.repair",
    PlanRoute => "plan.route" [any],
    PlanPrompt => "plan.prompt" [any],
    PlanApply => "plan.apply" [any],
    PlanReeval => "plan.reeval",
    PlanSubplan => "plan.subplan" [any],
    DecisionRaise => "decision.raise" [any],
    DecisionAnswer => "decision.answer",
    DecisionLs => "decision.ls",
    // A worker's checks and scope requests (schema v11). The CLI spells them `check <kind>`,
    // `check output`, `task scope-request` and `task sibling-diff`.
    TaskCheck => "task.check" [own],
    TaskCheckOutput => "task.check_output" [any],
    TaskScopeRequest => "task.scope_request" [own],
    TaskSiblingDiff => "task.sibling_diff" [own],
    TaskJoin => "task.join" [own],
    // The plan scaffold (ADR 0002): lands a commit on the target, so planners only.
    PlanScaffold => "plan.scaffold",
    PlanBacktest => "plan.backtest",
}

impl std::fmt::Display for BoardAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Planner,
    Worker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRole {
    pub id: String,
    pub role: Role,
    /// Running tasks the session holds on open boards of the repo.
    pub own_tasks: Vec<String>,
}

impl Service<'_> {
    /// The session's role over the repo's open boards (all repos when `repo` is `None`). A
    /// board with no recorded creator (made before roles existed) never makes anyone a worker.
    pub fn role_of(&self, session: &str, repo: Option<&str>) -> Result<SessionRole> {
        self.read(|c| {
            let held = held_by(c, session, repo)?;
            let mut worker = false;
            for t in &held {
                let creator = get_board(c, &t.board_id)?.and_then(|b| b.created_by_session);
                if creator.is_some_and(|c| c != session) {
                    worker = true;
                    break;
                }
            }
            Ok(SessionRole {
                id: session.to_owned(),
                role: if worker { Role::Worker } else { Role::Planner },
                own_tasks: held.into_iter().map(|t| t.id).collect(),
            })
        })
    }
}

/// FORBIDDEN when the role may not run `action` (on `task_id`). Planners may run everything.
pub fn authorize(r: &SessionRole, action: BoardAction, task_id: Option<&str>) -> Result<()> {
    if r.role == Role::Planner || action.worker_access() == WorkerAccess::Any {
        return Ok(());
    }
    let own = r.own_tasks.join(", ");
    let only_own = || {
        Err(BoardError::new(
            Code::Forbidden,
            format!("workers may only act on their own task {own}"),
        ))
    };
    // `task start` is a claim plus a worktree. On a task the worker already holds (a dispatched,
    // pre-bound worker) it only makes or reprints that task's worktree, so it is allowed: without
    // it no worktree is recorded and the gate treats the main checkout as the worker's.
    let holds = |id: Option<&str>| id.is_some_and(|id| r.own_tasks.iter().any(|t| t == id));
    if action == BoardAction::TaskStart && holds(task_id) {
        return Ok(());
    }
    if matches!(action, BoardAction::TaskClaim | BoardAction::TaskStart) {
        return if r.own_tasks.is_empty() {
            Ok(())
        } else {
            only_own()
        };
    }
    if action.worker_access() == WorkerAccess::Own {
        return match task_id {
            Some(id) if r.own_tasks.iter().any(|t| t == id) => Ok(()),
            _ => only_own(),
        };
    }
    Err(BoardError::new(
        Code::Forbidden,
        format!(
            "workers may not {}; ask the planner (msg send)",
            action.as_str().replacen('.', " ", 1)
        ),
    ))
}

/// The modes the board skill may route to (TS `BoardMode` in `@thrust/shared`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteMode {
    Show,
    Add,
    Update,
    Rm,
    Replan,
    New,
    Plan,
    Run,
    Work,
}

impl RouteMode {
    pub const ALL: [RouteMode; 9] = [
        RouteMode::Show,
        RouteMode::Add,
        RouteMode::Update,
        RouteMode::Rm,
        RouteMode::Replan,
        RouteMode::New,
        RouteMode::Plan,
        RouteMode::Run,
        RouteMode::Work,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RouteMode::Show => "show",
            RouteMode::Add => "add",
            RouteMode::Update => "update",
            RouteMode::Rm => "rm",
            RouteMode::Replan => "replan",
            RouteMode::New => "new",
            RouteMode::Plan => "plan",
            RouteMode::Run => "run",
            RouteMode::Work => "work",
        }
    }

    pub fn parse(s: &str) -> Option<RouteMode> {
        RouteMode::ALL.into_iter().find(|m| m.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeBoard {
    pub status: BoardStatus,
    pub ready: usize,
    /// Pushed and started on a server: local claims are closed.
    pub managed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeState {
    pub boards: Vec<ModeBoard>,
    /// How many tasks the session holds.
    pub held: usize,
}

pub fn mode_state(views: &[BoardView], held: &[String]) -> ModeState {
    ModeState {
        boards: views
            .iter()
            .map(|v| ModeBoard {
                status: v.board.status,
                ready: v.counts.get(TaskStatus::Ready),
                managed: v.board.managed_on().is_some(),
            })
            .collect(),
        held: held.len(),
    }
}

/// The modes the board skill may route to for this session; it never works around the gate.
pub fn allowed_modes(r: &SessionRole, s: &ModeState) -> Vec<RouteMode> {
    let can_work = s.held > 0
        || s.boards
            .iter()
            .any(|b| !b.managed && b.status == BoardStatus::Running && b.ready > 0);
    if r.role == Role::Worker {
        return if can_work {
            vec![RouteMode::Show, RouteMode::Work]
        } else {
            vec![RouteMode::Show]
        };
    }
    let mut modes = vec![RouteMode::Show];
    if !s.boards.is_empty() {
        modes.extend([
            RouteMode::Add,
            RouteMode::Update,
            RouteMode::Rm,
            RouteMode::Replan,
        ]);
    }
    modes.extend([RouteMode::New, RouteMode::Plan]);
    if !s.boards.is_empty() {
        modes.push(RouteMode::Run);
    }
    if can_work {
        modes.push(RouteMode::Work);
    }
    modes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_may_plan_apply_but_not_replan() {
        let worker = SessionRole {
            id: "w".to_owned(),
            role: Role::Worker,
            own_tasks: vec!["t_1".to_owned()],
        };
        assert!(authorize(&worker, BoardAction::PlanApply, None).is_ok());
        assert!(authorize(&worker, BoardAction::BoardReplan, None).is_err());
    }

    #[test]
    fn report_and_wait_are_reads_any_session_may_run() {
        let worker = SessionRole {
            id: "w".to_owned(),
            role: Role::Worker,
            own_tasks: vec!["t_1".to_owned()],
        };
        for (a, name) in [
            (BoardAction::BoardReport, "board.report"),
            (BoardAction::BoardWait, "board.wait"),
        ] {
            assert_eq!(a.as_str(), name);
            assert_eq!(name.parse::<BoardAction>().unwrap(), a);
            assert!(BoardAction::ALL.contains(&a));
            assert!(authorize(&worker, a, None).is_ok());
        }
    }

    #[test]
    fn checks_and_scope_requests_are_on_the_workers_own_task() {
        let worker = SessionRole {
            id: "w".to_owned(),
            role: Role::Worker,
            own_tasks: vec!["t_1".to_owned()],
        };
        for (a, name) in [
            (BoardAction::TaskCheck, "task.check"),
            (BoardAction::TaskScopeRequest, "task.scope_request"),
            (BoardAction::TaskSiblingDiff, "task.sibling_diff"),
            (BoardAction::TaskJoin, "task.join"),
        ] {
            assert_eq!(name.parse::<BoardAction>().unwrap(), a);
            assert!(authorize(&worker, a, Some("t_1")).is_ok());
            assert!(authorize(&worker, a, Some("t_2")).is_err());
        }
        let out = BoardAction::TaskCheckOutput;
        assert_eq!(out.as_str(), "task.check_output");
        assert!(authorize(&worker, out, None).is_ok());
    }
    #[test]
    fn a_worker_may_start_the_task_it_holds_but_claim_nothing_more() {
        let worker = SessionRole {
            id: "w".to_owned(),
            role: Role::Worker,
            own_tasks: vec!["t_1".to_owned()],
        };
        // A pre-bound (dispatched) worker makes or reprints the worktree of its own task.
        assert!(authorize(&worker, BoardAction::TaskStart, Some("t_1")).is_ok());
        // Any other start or claim by a holder is Forbidden, with or without a task id.
        for (action, id) in [
            (BoardAction::TaskStart, Some("t_2")),
            (BoardAction::TaskStart, None),
            (BoardAction::TaskClaim, Some("t_2")),
            (BoardAction::TaskClaim, Some("t_1")),
            (BoardAction::TaskClaim, None),
        ] {
            let e = authorize(&worker, action, id).unwrap_err();
            assert_eq!(e.code, Code::Forbidden, "{action:?} {id:?}");
        }
        let fresh = SessionRole {
            own_tasks: vec![],
            ..worker
        };
        assert!(authorize(&fresh, BoardAction::TaskStart, Some("t_2")).is_ok());
    }
}

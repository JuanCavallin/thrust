//! One tick of `thrust loop`: from what is known to what to do next. Pure, so every rule about
//! what the loop may do on its own is a table test. Ledgers are read and due predictions are
//! settled before the state is built; neither needs permission.

use serde::Serialize;

use crate::causes::{Cause, CauseKind, may_file};
use crate::evlog::Subject;
use crate::explore::Change;
use crate::limits::{Limits, Room, Spend, board_room, may_act, tokens_room};
use crate::reeval::autonomy::Autonomy;
use crate::study::{MAX_UNKNOWN, Plan, RunState};

/// Proposals a person must have judged before `full` acts, and how many must be worth doing.
pub const PROBATION: (u32, u32) = (10, 7);
/// Most proposals one tick files.
pub const MAX_FILED: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopBoard {
    /// Written and checked, or its runner ended with work left.
    Ready,
    Running,
    /// Nothing can go on until the person decides (an approval, a question, their own pause).
    Held,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StudyView {
    pub name: String,
    /// The study file and its scripts are the ones the person approved.
    pub approved: bool,
    /// The runs that hold a slot, with their unknown checks: one, or one per code variant.
    pub open: Vec<(String, RunState, u32)>,
    /// `None` while the open run is not a code variant or the facts could not be read (`problem` says why).
    pub plan: Option<Plan>,
    pub problem: Option<String>,
}

/// Where an exploration that is not over stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exploring {
    Running,
    /// Its driver died, so it can go on. `true` when the loop started it.
    Idle(bool),
    /// Its winner waits to be filed.
    Won,
}

/// An approved goal with a score.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoalView {
    pub name: String,
    /// Why nothing can be said about it, as when its score command gives no number.
    pub problem: Option<String>,
    /// Main has no believable score for this goal as it is now.
    pub unscored: bool,
    /// Its newest score against the best one before.
    pub last: Option<Change>,
    /// What made it worse, once the one attempt at a fix is over and it is still worse.
    pub missed: Option<String>,
    /// Explored since the last landing that touched its paths.
    pub explored: bool,
    /// What one exploration may spend; without it only the person starts one.
    pub tokens: Option<u64>,
}

/// Asking a planner for ideas.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ideas {
    /// The goal to ask about next; `None` while ideas are open or it is too early to ask again.
    pub goal: Option<String>,
    /// Tokens ideas used today, and what asking once may take.
    pub used: u64,
    pub cost: u64,
}

/// Ideas get at most one part in this many of the daily tokens.
pub const IDEA_SHARE: u64 = 5;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub mode: Autonomy,
    /// Why the loop is stopped (`thrust loop stop`, or the failure limit).
    pub stopped: Option<String>,
    /// A ledger write failed.
    pub ledger_error: Option<String>,
    /// The duplicate check failed, so nothing may be filed.
    pub filing_error: Option<String>,
    pub limits: Limits,
    pub spend: Spend,
    /// Loop proposals the person judged, and those judged worth doing.
    pub judged: u32,
    pub worth: u32,
    /// Loop proposals nobody judged yet.
    pub unjudged: usize,
    /// The open board the person made, if any.
    pub user_board: Option<String>,
    /// The open board the loop made, if any.
    pub loop_board: Option<(String, LoopBoard)>,
    /// Whether this repository is thrust's own checkout.
    pub is_thrust: bool,
    /// Ranked causes, each with the evidence count it was last filed at.
    pub causes: Vec<(Cause, Option<u32>)>,
    /// Tuned parameters whose promotion regressed.
    pub regressions: Vec<String>,
    /// Parameters whose recorded eval run passes the promotion rule.
    pub promotions: Vec<String>,
    pub studies: Vec<StudyView>,
    /// Tokens a loop board is expected to need.
    pub forecast: u64,
    /// A newer checked build is waiting.
    pub new_build: Option<String>,
    pub goals: Vec<GoalView>,
    /// The exploration that is not over.
    pub exploration: Option<(String, Exploring)>,
    pub ideas: Ideas,
    /// What only the person can act on.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Action {
    /// A proposal on the person's open board.
    File {
        cause: String,
        board: String,
    },
    /// A headless planner writes a board for the cause.
    PlanBoard {
        cause: String,
    },
    RunBoard {
        board: String,
    },
    /// The board spent past the daily tokens: it admits nothing more until they are back.
    PauseBoard {
        board: String,
    },
    RevertTune {
        param: String,
    },
    /// Promotes on the eval runs in the ledger, never on a file.
    PromoteTune {
        param: String,
    },
    CheckRun {
        study: String,
        key: String,
    },
    CollectRun {
        study: String,
        key: String,
    },
    LaunchRun {
        study: String,
        key: String,
        hypothesis: String,
        attempt: u32,
    },
    AdoptBuild {
        build: String,
    },
    /// One run of a goal's score on main.
    ScoreGoal {
        goal: String,
    },
    /// Variants for a goal, `aim` saying what a single attempt did not fix.
    Explore {
        goal: String,
        aim: String,
    },
    /// Goes on with an exploration whose driver died.
    ResumeExploration {
        id: String,
    },
    FileWinner {
        id: String,
    },
    /// A planner is asked for ideas that serve a goal.
    Suggest {
        goal: String,
        board: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Tick {
    pub actions: Vec<Action>,
    /// Why something else was not done, for `loop status`.
    pub waiting: Vec<String>,
}

/// Decides one tick.
pub fn tick(s: &State) -> Tick {
    let mut t = Tick::default();
    if let Some(e) = &s.ledger_error {
        t.waiting
            .push(format!("the ledger could not be written: {e}"));
        return t;
    }
    // Following work that already runs is not a new action: it frees slots and reservations.
    for (v, (key, state, unknown)) in s
        .studies
        .iter()
        .flat_map(|v| v.open.iter().map(move |r| (v, r)))
    {
        let (study, key) = (v.name.clone(), key.clone());
        if let (false, Some(p)) = (v.approved, &v.problem) {
            t.waiting.push(format!(
                "run {key} of study {study} is not followed: {p}; or `thrust study close {key}`"
            ));
        } else if !v.approved {
            t.waiting.push(format!(
                "study {study} changed since it was approved; run {key} is not followed until \
                 `thrust loop allow`"
            ));
        } else if *state == RunState::Done {
            t.actions.push(Action::CollectRun { study, key });
        } else if *unknown >= MAX_UNKNOWN {
            t.waiting.push(format!(
                "run {key} of study {study} has had no known state for {unknown} checks; look at \
                 it yourself, then `thrust loop resume` to ask again or `thrust study close {key}`"
            ));
        } else {
            t.actions.push(Action::CheckRun { study, key });
        }
    }
    if let Some(why) = &s.stopped {
        t.waiting.push(format!("stopped: {why}"));
        return t;
    }
    file(s, &mut t);
    t.waiting.extend(s.notes.iter().cloned());
    if s.mode == Autonomy::Full {
        match may_act(&s.limits, &s.spend) {
            Room::Fits => act(s, &mut t),
            Room::Wait(w) | Room::Stop(w) => t.waiting.push(w),
        }
    } else {
        for p in &s.regressions {
            t.waiting
                .push(format!("{p} regressed; `thrust tune revert {p}`"));
        }
        for p in &s.promotions {
            t.waiting.push(format!(
                "{p} has a better value measured; `thrust tune promote {p} --recorded`"
            ));
        }
        for v in &s.studies {
            if let Some(Plan::Launch { hypothesis, .. }) = &v.plan {
                t.waiting.push(format!(
                    "study {} is ready to test {hypothesis}; launching needs `full`",
                    v.name
                ));
            }
        }
    }
    t
}

/// The causes that may be filed now, in rank order.
fn fileable(s: &State) -> impl Iterator<Item = &Cause> {
    s.causes
        .iter()
        .filter(|(c, filed)| {
            (c.subject == Subject::Repo || s.is_thrust) && may_file(*filed, c.count)
        })
        .map(|(c, _)| c)
}

/// Whether the loop has yet to show that what it finds is worth doing.
fn probation(s: &State) -> bool {
    s.judged < PROBATION.0 || s.worth < PROBATION.1
}

fn file(s: &State, t: &mut Tick) {
    if let Some(e) = &s.filing_error {
        t.waiting
            .push(format!("nothing is filed, the duplicate check failed: {e}"));
        return;
    }
    let elsewhere = s
        .causes
        .iter()
        .filter(|(c, _)| c.subject == Subject::Thrust && !s.is_thrust)
        .count();
    if elsewhere > 0 {
        t.waiting.push(format!(
            "{elsewhere} causes in thrust itself are recorded for its own checkout"
        ));
    }
    // A task needs files to work on; without them only a planner can turn it into one.
    let unscoped = fileable(s).filter(|c| c.paths.is_empty()).count();
    // Where the loop may do a TODO item itself, the item waits for its turn instead.
    let plans = s.mode == Autonomy::Full && !probation(s);
    let mut ready = fileable(s)
        .filter(|c| !c.paths.is_empty() && !(plans && c.kind == CauseKind::Todo))
        .peekable();
    let Some(board) = &s.user_board else {
        if s.loop_board.is_none() && ready.peek().is_some() {
            t.waiting
                .push("no open board of yours to file proposals on".into());
        }
        return;
    };
    if unscoped > 0 {
        t.waiting.push(format!(
            "{unscoped} causes name no files, so they are listed but not filed"
        ));
    }
    t.actions.extend(
        ready
            .take(MAX_FILED.saturating_sub(s.unjudged))
            .map(|c| Action::File {
                cause: c.key.clone(),
                board: board.clone(),
            }),
    );
}

/// What only `full` does, once every limit is set.
fn act(s: &State, t: &mut Tick) {
    if probation(s) {
        t.waiting.push(format!(
            "proposals only until you have judged {} with {} worth doing (now {} judged, {} worth \
             doing)",
            PROBATION.0, PROBATION.1, s.judged, s.worth
        ));
        return;
    }
    for param in &s.regressions {
        t.actions.push(Action::RevertTune {
            param: param.clone(),
        });
    }
    // One change at a time: a later regression can then be put down to it.
    if s.regressions.is_empty()
        && let Some(param) = s.promotions.first()
    {
        t.actions.push(Action::PromoteTune {
            param: param.clone(),
        });
    }
    launch(s, t);
    let running = matches!(s.loop_board, Some((_, LoopBoard::Running)));
    if let Some(b) = &s.new_build
        && !running
    {
        // The next tick runs in the new build; nothing else starts in the old one.
        t.actions.push(Action::AdoptBuild { build: b.clone() });
        return;
    }
    let exploring = matches!(s.exploration, Some((_, Exploring::Running)));
    if !running && !exploring {
        // The next tick decides with the score.
        if let Some(g) = s.goals.iter().find(|g| g.unscored && g.problem.is_none()) {
            match tokens_room(&s.limits, &s.spend, 0) {
                Room::Fits => {
                    t.actions.push(Action::ScoreGoal {
                        goal: g.name.clone(),
                    });
                    return;
                }
                Room::Wait(w) | Room::Stop(w) => {
                    t.waiting
                        .push(format!("goal {} is not measured: {w}", g.name));
                }
            }
        }
    }
    if let (None, Some((id, x))) = (&s.loop_board, &s.exploration) {
        match x {
            Exploring::Running => t.waiting.push(format!("exploration {id} is running")),
            Exploring::Idle(true) => t.actions.push(Action::ResumeExploration { id: id.clone() }),
            Exploring::Idle(false) => t.waiting.push(format!(
                "exploration {id} of yours stopped part way; `thrust explore show {id}`"
            )),
            Exploring::Won if s.user_board.is_some() => t.waiting.push(format!(
                "the winner of exploration {id} waits until no other board is open"
            )),
            Exploring::Won => t.actions.push(Action::FileWinner { id: id.clone() }),
        }
        // One of yours that nobody drives holds nothing else up.
        if *x != Exploring::Idle(false) {
            return;
        }
    }
    match &s.loop_board {
        // Its tokens were reserved when it was planned, so only an overrun is short of room.
        Some((board, LoopBoard::Running)) => match tokens_room(&s.limits, &s.spend, 0) {
            Room::Fits => t.waiting.push(format!("board {board} is running")),
            Room::Wait(w) | Room::Stop(w) => {
                t.waiting.push(format!("board {board} pauses: {w}"));
                t.actions.push(Action::PauseBoard {
                    board: board.clone(),
                });
            }
        },
        Some((board, LoopBoard::Ready)) => match tokens_room(&s.limits, &s.spend, 0) {
            Room::Fits => t.actions.push(Action::RunBoard {
                board: board.clone(),
            }),
            Room::Wait(w) | Room::Stop(w) => {
                t.waiting.push(format!("board {board} waits: {w}"));
            }
        },
        Some((board, LoopBoard::Held)) => t.waiting.push(format!(
            "board {board} waits for you; `thrust board show --board {board}`"
        )),
        None if s.user_board.is_some() => {
            t.waiting
                .push("a board of yours is open, so causes go to it as proposals".into());
            suggest(s, t);
        }
        None if s.filing_error.is_some() => {}
        None => {
            let Some(c) = fileable(s).next() else {
                t.waiting.push("no cause has enough new evidence".into());
                explore(s, t);
                return;
            };
            match board_room(&s.limits, &s.spend, s.forecast) {
                Room::Fits => t.actions.push(Action::PlanBoard {
                    cause: c.key.clone(),
                }),
                Room::Wait(w) | Room::Stop(w) => {
                    t.waiting.push(format!("no board for {}: {w}", c.key));
                }
            }
        }
    }
}

/// Variants for the first goal that is due: one a single attempt did not repair, then one whose
/// score does not move.
fn explore(s: &State, t: &mut Tick) {
    if s.exploration.is_some() {
        return;
    }
    let due = |g: &&GoalView| {
        g.problem.is_none()
            && !g.explored
            && (g.missed.is_some() || matches!(g.last, None | Some(Change::Flat)))
    };
    let first = s.goals.iter().filter(due).find(|g| g.missed.is_some());
    let Some(g) = first.or_else(|| s.goals.iter().find(due)) else {
        if s.ideas.goal.is_some() {
            t.waiting
                .push("suggestions need an open board of yours to go to".into());
        }
        return;
    };
    let Some(need) = g.tokens else {
        t.waiting.push(format!(
            "goal {} names no `tokens`, so only you can explore it",
            g.name
        ));
        return;
    };
    match tokens_room(&s.limits, &s.spend, need) {
        Room::Fits => t.actions.push(Action::Explore {
            goal: g.name.clone(),
            aim: g.missed.clone().unwrap_or_default(),
        }),
        Room::Wait(w) | Room::Stop(w) => {
            t.waiting
                .push(format!("goal {} is not explored: {w}", g.name));
        }
    }
}

/// Asks for ideas only when no cause is waiting to be filed or judged.
fn suggest(s: &State, t: &mut Tick) {
    let (Some(goal), Some(board)) = (&s.ideas.goal, &s.user_board) else {
        return;
    };
    if s.filing_error.is_some() || s.unjudged > 0 || fileable(s).next().is_some() {
        return;
    }
    let share = s.limits.tokens_per_day.unwrap_or(0) / IDEA_SHARE;
    if s.ideas.used.saturating_add(s.ideas.cost) > share {
        t.waiting
            .push("suggestions have had their part of the daily tokens".into());
        return;
    }
    match tokens_room(&s.limits, &s.spend, s.ideas.cost) {
        Room::Fits => t.actions.push(Action::Suggest {
            goal: goal.clone(),
            board: board.clone(),
        }),
        Room::Wait(w) | Room::Stop(w) => t.waiting.push(format!("no suggestions: {w}")),
    }
}

fn launch(s: &State, t: &mut Tick) {
    // One launch per tick: each plan was checked against the same spend.
    let mut launched = false;
    for v in &s.studies {
        // An open run that is not followed was named already.
        let named = !v.approved && !v.open.is_empty();
        if let Some(p) = v.problem.as_ref().filter(|_| !named) {
            t.waiting.push(format!("study {}: {p}", v.name));
        }
        if !v.approved {
            if v.open.is_empty() && v.problem.is_none() {
                t.waiting.push(format!(
                    "study {} is not approved; `thrust loop allow`",
                    v.name
                ));
            }
            continue;
        }
        match &v.plan {
            Some(Plan::Launch { .. }) if launched => {
                t.waiting
                    .push(format!("study {} launches on a later tick", v.name));
            }
            Some(Plan::Launch {
                key,
                hypothesis,
                attempt,
                ..
            }) => {
                launched = true;
                t.actions.push(Action::LaunchRun {
                    study: v.name.clone(),
                    key: key.clone(),
                    hypothesis: hypothesis.clone(),
                    attempt: *attempt,
                });
            }
            Some(Plan::Wait(w) | Plan::Exhausted(w)) => {
                t.waiting.push(format!("study {}: {w}", v.name));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cause(key: &str, subject: Subject, count: u32) -> Cause {
        Cause {
            key: key.into(),
            kind: CauseKind::Failure,
            subject,
            count,
            minutes: 1.0,
            summary: String::new(),
            evidence: Vec::new(),
            paths: vec!["src/a.rs".into()],
        }
    }

    /// `full`, past probation, limits set, one repo cause, nothing open.
    fn full() -> State {
        State {
            mode: Autonomy::Full,
            limits: Limits {
                tokens_per_day: Some(1_000),
                gpu_hours_per_week: Some(10.0),
                study_jobs: Some(1),
                boards_per_day: Some(1),
                max_failures: Some(2),
            },
            judged: 10,
            worth: 7,
            causes: vec![(cause("c1", Subject::Repo, 2), None)],
            forecast: 100,
            ..State::default()
        }
    }

    fn plan_board() -> Action {
        Action::PlanBoard { cause: "c1".into() }
    }

    fn launch_view(approved: bool) -> StudyView {
        StudyView {
            name: "s".into(),
            approved,
            open: vec![],
            plan: Some(Plan::Launch {
                key: "k".into(),
                hypothesis: "h".into(),
                params: Default::default(),
                commit: String::new(),
                attempt: 1,
            }),
            problem: None,
        }
    }

    #[test]
    fn full_plans_a_board_and_every_brake_stops_it() {
        assert_eq!(tick(&full()).actions, [plan_board()]);
        type Edit = fn(&mut State);
        let brakes: [(&str, Edit); 11] = [
            ("manual", |s| s.mode = Autonomy::Manual),
            ("bounded", |s| s.mode = Autonomy::Bounded),
            ("stopped", |s| s.stopped = Some("by you".into())),
            ("ledger", |s| s.ledger_error = Some("disk".into())),
            ("filing", |s| s.filing_error = Some("disk".into())),
            ("limit unset", |s| s.limits.max_failures = None),
            ("failures", |s| s.spend.failures = 2),
            ("tokens", |s| s.spend.tokens = 950),
            ("boards", |s| s.spend.boards = 1),
            ("judged", |s| s.judged = 9),
            ("worth", |s| s.worth = 6),
        ];
        for (name, edit) in brakes {
            let mut s = full();
            edit(&mut s);
            assert_eq!(tick(&s).actions, [], "{name}");
        }
    }

    #[test]
    fn an_open_board_of_the_person_only_gets_proposals() {
        for mode in [Autonomy::Manual, Autonomy::Bounded, Autonomy::Full] {
            let s = State {
                mode,
                user_board: Some("b".into()),
                ..full()
            };
            assert_eq!(
                tick(&s).actions,
                [Action::File {
                    cause: "c1".into(),
                    board: "b".into()
                }],
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_filed_cause_and_a_thrust_cause_elsewhere_are_not_filed() {
        let mut s = full();
        s.causes = vec![
            (cause("old", Subject::Repo, 3), Some(2)),
            (cause("t", Subject::Thrust, 9), None),
        ];
        assert_eq!(tick(&s).actions, []);
        s.is_thrust = true;
        assert_eq!(tick(&s).actions, [Action::PlanBoard { cause: "t".into() }]);
    }

    #[test]
    fn one_loop_board_at_a_time_and_builds_change_between_boards() {
        let mut s = full();
        s.loop_board = Some(("lb".into(), LoopBoard::Ready));
        assert_eq!(tick(&s).actions, [Action::RunBoard { board: "lb".into() }]);
        s.new_build = Some("v2".into());
        assert_eq!(
            tick(&s).actions,
            [Action::AdoptBuild { build: "v2".into() }]
        );
        s.loop_board = Some(("lb".into(), LoopBoard::Running));
        assert_eq!(tick(&s).actions, []);
    }

    #[test]
    fn studies_launch_only_in_full_and_approved() {
        let mut s = full();
        s.causes.clear();
        s.studies = vec![launch_view(true), launch_view(true)];
        assert_eq!(tick(&s).actions.len(), 1, "one launch per tick");
        s.studies = vec![launch_view(false)];
        assert_eq!(tick(&s).actions, []);
        s.studies = vec![launch_view(true)];
        s.mode = Autonomy::Bounded;
        assert_eq!(tick(&s).actions, []);
    }

    #[test]
    fn a_stopped_loop_still_follows_a_running_job_until_its_state_is_lost() {
        let open = |st, n| StudyView {
            open: vec![("k".into(), st, n)],
            plan: None,
            ..launch_view(true)
        };
        let mut s = full();
        s.stopped = Some("by you".into());
        s.studies = vec![open(RunState::Launching, 0)];
        assert!(matches!(tick(&s).actions[..], [Action::CheckRun { .. }]));
        s.studies = vec![open(RunState::Done, 0)];
        assert!(matches!(tick(&s).actions[..], [Action::CollectRun { .. }]));
        s.studies = vec![open(RunState::Unknown, MAX_UNKNOWN)];
        let t = tick(&s);
        assert_eq!(t.actions, []);
        assert!(t.waiting[0].contains("no known state"));
    }

    #[test]
    fn a_regression_is_reverted_in_full_and_reported_otherwise() {
        let mut s = full();
        s.causes.clear();
        s.regressions = vec!["knee".into()];
        let revert = Action::RevertTune {
            param: "knee".into(),
        };
        assert_eq!(tick(&s).actions, [revert]);
        // Nothing is promoted while something regressed, and then one at a time.
        s.promotions = vec!["a".into(), "b".into()];
        assert_eq!(tick(&s).actions.len(), 1);
        s.regressions.clear();
        let promote = Action::PromoteTune { param: "a".into() };
        assert_eq!(tick(&s).actions, [promote]);
        s.judged = 0;
        assert_eq!(tick(&s).actions, []);
        s.mode = Autonomy::Manual;
        s.regressions = vec!["knee".into()];
        let t = tick(&s);
        assert_eq!(t.actions, []);
        assert!(t.waiting[0].contains("tune revert knee"));
        assert!(t.waiting[1].contains("tune promote a --recorded"));
    }

    #[test]
    fn a_loop_board_past_the_tokens_pauses_and_a_held_one_is_left_alone() {
        let mut s = full();
        s.spend.tokens = 1_001;
        s.loop_board = Some(("lb".into(), LoopBoard::Running));
        assert_eq!(
            tick(&s).actions,
            [Action::PauseBoard { board: "lb".into() }]
        );
        s.loop_board = Some(("lb".into(), LoopBoard::Ready));
        assert_eq!(tick(&s).actions, []);
        s.spend.tokens = 0;
        s.loop_board = Some(("lb".into(), LoopBoard::Held));
        assert_eq!(tick(&s).actions, []);
    }

    #[test]
    fn a_cause_without_files_and_a_full_inbox_file_nothing() {
        let mut s = full();
        s.user_board = Some("b".into());
        s.unjudged = MAX_FILED;
        assert_eq!(tick(&s).actions, []);
        s.unjudged = 0;
        s.causes[0].0.paths.clear();
        assert_eq!(tick(&s).actions, []);
    }

    /// `full` with nothing to fix and one goal whose score did not move.
    fn with_goal(edit: impl FnOnce(&mut State)) -> Vec<Action> {
        let mut s = State {
            causes: Vec::new(),
            goals: vec![GoalView {
                name: "g".into(),
                last: Some(Change::Flat),
                tokens: Some(500),
                ..GoalView::default()
            }],
            ..full()
        };
        edit(&mut s);
        tick(&s).actions
    }

    fn explores(aim: &str) -> Action {
        Action::Explore {
            goal: "g".into(),
            aim: aim.into(),
        }
    }

    #[test]
    fn a_flat_goal_is_explored_once_and_every_brake_stops_it() {
        assert_eq!(with_goal(|_| {}), [explores("")]);
        assert_eq!(with_goal(|s| s.goals[0].last = None), [explores("")]);
        type Edit = fn(&mut State);
        let brakes: [(&str, Edit); 12] = [
            ("bounded", |s| s.mode = Autonomy::Bounded),
            ("stopped", |s| s.stopped = Some("by you".into())),
            ("probation", |s| s.judged = 9),
            ("limit unset", |s| s.limits.tokens_per_day = None),
            ("tokens", |s| s.spend.tokens = 600),
            ("no budget", |s| s.goals[0].tokens = None),
            ("explored", |s| s.goals[0].explored = true),
            ("better", |s| s.goals[0].last = Some(Change::Better)),
            ("worse, no fix tried", |s| {
                s.goals[0].last = Some(Change::Worse)
            }),
            ("broken score", |s| s.goals[0].problem = Some("x".into())),
            ("a board of yours", |s| s.user_board = Some("b".into())),
            ("a held board", |s| {
                s.loop_board = Some(("b".into(), LoopBoard::Held))
            }),
        ];
        for (name, edit) in brakes {
            assert_eq!(with_goal(edit), [], "{name}");
        }
    }

    #[test]
    fn causes_come_before_todo_items_and_both_before_explorations() {
        let mut todo = cause("todo:1", Subject::Repo, 1);
        todo.kind = CauseKind::Todo;
        let got = with_goal(|s| {
            s.causes = vec![(cause("c1", Subject::Repo, 2), None), (todo.clone(), None)];
        });
        assert_eq!(got, [plan_board()]);
        let got = with_goal(|s| s.causes = vec![(todo.clone(), None)]);
        assert_eq!(
            got,
            [Action::PlanBoard {
                cause: "todo:1".into()
            }]
        );
        // Started once, it is not started again.
        assert_eq!(
            with_goal(|s| s.causes = vec![(todo.clone(), Some(1))]),
            [explores("")]
        );
    }

    #[test]
    fn a_missing_score_is_measured_first_and_a_missed_fix_goes_before_a_flat_goal() {
        let score = [Action::ScoreGoal { goal: "g".into() }];
        assert_eq!(with_goal(|s| s.goals[0].unscored = true), score);
        assert_eq!(
            with_goal(|s| {
                s.goals[0].unscored = true;
                s.spend.tokens = 1_001;
            }),
            []
        );
        assert_eq!(
            with_goal(|s| {
                s.goals[0].unscored = true;
                s.loop_board = Some(("b".into(), LoopBoard::Running));
            }),
            []
        );
        let got = with_goal(|s| {
            s.goals.insert(
                0,
                GoalView {
                    name: "flat".into(),
                    tokens: Some(1),
                    ..GoalView::default()
                },
            );
            s.goals[1].last = Some(Change::Worse);
            s.goals[1].missed = Some("l1 made it worse".into());
        });
        assert_eq!(got, [explores("l1 made it worse")]);
    }

    #[test]
    fn an_exploration_that_is_not_over_holds_the_slot() {
        let with = |x: Exploring| {
            with_goal(|s| {
                s.causes = vec![(cause("c1", Subject::Repo, 2), None)];
                s.exploration = Some(("x".into(), x));
            })
        };
        assert_eq!(with(Exploring::Running), []);
        assert_eq!(
            with(Exploring::Idle(true)),
            [Action::ResumeExploration { id: "x".into() }]
        );
        assert_eq!(
            with(Exploring::Won),
            [Action::FileWinner { id: "x".into() }]
        );
        // Yours is not resumed for you, and it stops nothing.
        assert_eq!(with(Exploring::Idle(false)), [plan_board()]);
        let waits = with_goal(|s| {
            s.user_board = Some("b".into());
            s.exploration = Some(("x".into(), Exploring::Won));
        });
        assert_eq!(waits, []);
    }

    #[test]
    fn ideas_are_asked_for_last_and_within_their_part_of_the_tokens() {
        let asked = |edit: fn(&mut State)| {
            with_goal(|s| {
                s.user_board = Some("b".into());
                s.ideas = Ideas {
                    goal: Some("g".into()),
                    used: 0,
                    cost: 200,
                };
                edit(s);
            })
        };
        assert_eq!(
            asked(|_| {}),
            [Action::Suggest {
                goal: "g".into(),
                board: "b".into()
            }]
        );
        assert_eq!(asked(|s| s.ideas.used = 1), []);
        assert_eq!(asked(|s| s.ideas.goal = None), []);
        assert_eq!(asked(|s| s.unjudged = 1), []);
        assert_eq!(asked(|s| s.mode = Autonomy::Bounded), []);
        assert_eq!(asked(|s| s.user_board = None), [explores("")]);
        assert!(matches!(
            asked(|s| s.causes = vec![(cause("c1", Subject::Repo, 2), None)])[..],
            [Action::File { .. }]
        ));
    }
}

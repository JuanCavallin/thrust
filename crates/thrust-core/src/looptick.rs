//! One tick of `thrust loop`: from what is known to what to do next. Pure, so every rule about
//! what the loop may do on its own is a table test. Ledgers are read and due predictions are
//! settled before the state is built; neither needs permission.

use serde::Serialize;

use crate::causes::{Cause, may_file};
use crate::evlog::Subject;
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
    /// The run that holds the slot, with its unknown checks.
    pub open: Option<(String, RunState, u32)>,
    /// `None` while a run is open or the facts could not be read (`problem` says why).
    pub plan: Option<Plan>,
    pub problem: Option<String>,
}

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
    for v in &s.studies {
        let Some((key, state, unknown)) = &v.open else {
            continue;
        };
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
    let mut ready = fileable(s).filter(|c| !c.paths.is_empty()).peekable();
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
    if s.judged < PROBATION.0 || s.worth < PROBATION.1 {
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
        None if s.user_board.is_some() => t
            .waiting
            .push("a board of yours is open, so causes go to it as proposals".into()),
        None if s.filing_error.is_some() => {}
        None => {
            let Some(c) = fileable(s).next() else {
                t.waiting.push("no cause has enough new evidence".into());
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

fn launch(s: &State, t: &mut Tick) {
    // One launch per tick: each plan was checked against the same spend.
    let mut launched = false;
    for v in &s.studies {
        // An open run that is not followed was named already.
        let named = !v.approved && v.open.is_some();
        if let Some(p) = v.problem.as_ref().filter(|_| !named) {
            t.waiting.push(format!("study {}: {p}", v.name));
        }
        if !v.approved {
            if v.open.is_none() && v.problem.is_none() {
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
    use crate::causes::CauseKind;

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
            open: None,
            plan: Some(Plan::Launch {
                key: "k".into(),
                hypothesis: "h".into(),
                params: Default::default(),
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
            open: Some(("k".into(), st, n)),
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
}

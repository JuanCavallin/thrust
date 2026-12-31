//! The request goals of an unattended board, and that they decide when it is done.

mod gitrepo;

use std::sync::atomic::AtomicBool;

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::unattended::goals::{CheckRun, Goal, GoalStatus, GoalVerdict, NewGoal};
use thrust_board::service::wait::WaitOutcome;
use thrust_board::service::{Board, BoardMode, Code, Service};
use thrust_core::state::BoardStatus;
use thrust_store::{OpenMode, Store};

const REQUEST: &str = "Build a clock.\r\n\r\n- It shows the\r\n  time.\r\n- It rings at noon.\r\n";

struct Env {
    repo: Repo,
    store: Store,
    board: String,
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
        let mut store =
            Store::open(&repo.dir.path().join("board.sqlite"), OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let board = board(
            &svc,
            &repo,
            BoardMode::Worktree,
            Some("main"),
            &[("a", "src")],
            None,
        );
        svc.start_unattended(&board, REQUEST).unwrap();
        Env { repo, store, board }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn row(&self) -> Board {
        self.svc().show(&self.board).unwrap().board
    }

    fn goal(&self, id: &str) -> Goal {
        let all = self.svc().list_goals(&self.board).unwrap();
        all.into_iter().find(|g| g.id == id).unwrap()
    }

    /// The run of `id`'s check at `main`.
    fn check(&self, id: &str) -> CheckRun {
        let goals = [self.goal(id)];
        let stop = AtomicBool::new(false);
        let mut runs = self
            .svc()
            .check_goals(&self.row(), &goals, "refs/heads/main", None, &stop)
            .unwrap();
        assert_eq!(runs.len(), 1);
        runs.remove(0)
    }

    fn commit(&self, file: &str, text: Option<&str>) {
        match text {
            Some(t) => write(&self.repo.root, file, t),
            None => std::fs::remove_file(self.repo.root.join(file)).unwrap(),
        }
        git(&self.repo.root, &["add", "-A"]);
        git(&self.repo.root, &["commit", "-q", "-m", file]);
    }

    fn finish_tasks(&self) {
        // Times are kept in milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(5));
        self.store
            .write(|tx| {
                tx.execute(
                    "UPDATE tasks SET status = 'done', updated_at = ?1",
                    [tx.now()],
                )?;
                Service::settle(tx, &self.board)
                    .map_err(|e| thrust_store::StoreError::Invalid(e.to_string()))
            })
            .unwrap();
    }
}

/// A goal whose check passes once `file` is committed.
fn new(quote: &str, title: &str, file: &str) -> NewGoal {
    NewGoal {
        quote: quote.to_owned(),
        title: title.to_owned(),
        check: ["git", "ls-files", "--error-unmatch", file]
            .map(str::to_owned)
            .to_vec(),
    }
}

fn time() -> NewGoal {
    new("It shows the time.", "Show the time", "time.txt")
}

fn noon() -> NewGoal {
    new("It rings at noon.", "Ring at noon", "noon.txt")
}

fn ids(goals: &[Goal]) -> Vec<&str> {
    goals.iter().map(|g| g.id.as_str()).collect()
}

#[test]
fn only_goals_from_the_request_are_added_and_all_or_none() {
    let e = Env::new();
    let svc = e.svc();
    let invented = new("It plays music.", "Play music", "m.txt");
    let err = svc.add_goals(&e.board, &[time(), invented]).unwrap_err();
    assert!(err.message.contains("not in the request"), "{err:?}");
    assert_eq!(svc.list_goals(&e.board).unwrap(), []);

    let added = svc.add_goals(&e.board, &[time(), noon()]).unwrap();
    assert_eq!(ids(&added), ["g1", "g2"]);
    let err = svc.add_goals(&e.board, &[time()]).unwrap_err();
    assert_eq!(err.code, Code::Conflict);
}

#[test]
fn a_split_goal_stays_until_all_its_parts_are_met() {
    let e = Env::new();
    let svc = e.svc();
    svc.add_goals(&e.board, &[time()]).unwrap();
    let parts = [
        new("It shows the time.", "Show hours", "hours.txt"),
        new("It shows the time.", "Show minutes", "minutes.txt"),
    ];
    assert_eq!(
        ids(&svc.split_goal(&e.board, "g1", &parts).unwrap()),
        ["g2", "g3"]
    );
    for f in ["time.txt", "hours.txt", "minutes.txt"] {
        e.commit(f, Some("x"));
    }
    let met = |id: &str| svc.judge_goal(&e.board, id, &GoalVerdict::Met(e.check(id)));
    met("g2").unwrap();
    let err = met("g1").unwrap_err();
    assert!(err.message.contains("parts not met: g3"), "{err:?}");
    met("g3").unwrap();
    assert_eq!(met("g1").unwrap().status, GoalStatus::Met);

    // The goal is open again with any of its parts.
    e.commit("hours.txt", None);
    assert!(svc.recheck_goal(&e.board, &e.check("g2")).unwrap());
    assert_eq!(e.goal("g2").status, GoalStatus::Open);
    let whole = e.goal("g1");
    assert_eq!(whole.status, GoalStatus::Partly);
    assert!(whole.missing.unwrap().contains("g2"));
}

#[test]
fn met_needs_a_passing_run_of_its_own_check_on_main() {
    let e = Env::new();
    let svc = e.svc();
    svc.add_goals(&e.board, &[time(), noon()]).unwrap();
    let judge = |run: CheckRun| svc.judge_goal(&e.board, "g1", &GoalVerdict::Met(run));

    let red = e.check("g1");
    assert!(!red.passed());
    assert!(judge(red).is_err());

    e.commit("noon.txt", Some("x"));
    // Another goal's green run.
    assert!(judge(e.check("g2")).is_err());

    // Green, but only on a branch.
    git(&e.repo.root, &["checkout", "-q", "-b", "side"]);
    e.commit("time.txt", Some("x"));
    git(&e.repo.root, &["checkout", "-q", "main"]);
    let stop = AtomicBool::new(false);
    let side = svc
        .check_goals(&e.row(), &[e.goal("g1")], "refs/heads/side", None, &stop)
        .unwrap()
        .remove(0);
    assert!(side.passed());
    let err = judge(side.clone()).unwrap_err();
    assert!(err.message.contains("is not on main"), "{err:?}");
    assert_eq!(e.goal("g1").status, GoalStatus::Open);

    git(&e.repo.root, &["merge", "-q", "--ff-only", "side"]);
    let met = judge(side.clone()).unwrap();
    assert_eq!(met.status, GoalStatus::Met);
    assert_eq!(met.commit, Some(side.commit));
}

#[test]
fn a_goal_that_stops_working_is_open_again_and_the_third_failure_parks_it() {
    let e = Env::new();
    let svc = e.svc();
    svc.add_goals(&e.board, &[time()]).unwrap();
    let failed = GoalVerdict::Failed {
        missing: "a stub".to_owned(),
    };
    // Only work that was finished since the last look makes another attempt.
    let g = svc.judge_goal(&e.board, "g1", &failed).unwrap();
    assert_eq!((g.status, g.attempts), (GoalStatus::Open, 0));
    e.finish_tasks();
    let g = svc.judge_goal(&e.board, "g1", &failed).unwrap();
    assert_eq!(g.attempts, 1);
    let g = svc.judge_goal(&e.board, "g1", &failed).unwrap();
    assert_eq!(g.attempts, 1);
    e.commit("time.txt", Some("x"));
    svc.judge_goal(&e.board, "g1", &GoalVerdict::Met(e.check("g1")))
        .unwrap();
    assert!(!svc.recheck_goal(&e.board, &e.check("g1")).unwrap());

    e.commit("time.txt", None);
    let red = e.check("g1");
    // A run that never got going says nothing about the goal.
    let never_ran = CheckRun {
        exit: thrust_board::proc::EXIT_TIMEOUT,
        ..red.clone()
    };
    assert!(!svc.recheck_goal(&e.board, &never_ran).unwrap());
    e.finish_tasks();
    assert!(svc.recheck_goal(&e.board, &red).unwrap());
    let g = e.goal("g1");
    assert_eq!((g.status, g.attempts), (GoalStatus::Open, 2));
    assert_eq!(g.commit, None);

    e.finish_tasks();
    let g = svc.judge_goal(&e.board, "g1", &failed).unwrap();
    assert_eq!((g.status, g.attempts), (GoalStatus::Parked, 3));
    svc.retry_goal(&e.board, "g1").unwrap();
    assert_eq!(e.goal("g1").status, GoalStatus::Open);
    // Its words are what they were from the start.
    let g = e.goal("g1");
    assert_eq!((g.quote, g.title), (time().quote, time().title));
}

#[test]
fn only_its_goals_close_an_unattended_board() {
    let e = Env::new();
    let svc = e.svc();
    let code = || svc.complete_board(&e.board).unwrap_err().code;
    e.finish_tasks();
    assert_eq!(e.row().status, BoardStatus::Running);
    // No goals, then one that isn't met.
    assert_eq!(code(), Code::Conflict);
    svc.add_goals(&e.board, &[time()]).unwrap();
    assert_eq!(code(), Code::Conflict);

    let head = svc.wait_head(&e.board).unwrap();
    let s = svc.wait_state(&e.board, head).unwrap();
    assert_eq!(s.outcome, Some(WaitOutcome::NeedsPerson));
    e.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r', ?1, 1, 'x', 1)",
                [&e.board],
            )?;
            Ok(())
        })
        .unwrap();
    let s = svc.wait_state(&e.board, head).unwrap();
    assert_eq!((s.settled, s.outcome), (false, None));

    e.commit("time.txt", Some("x"));
    svc.judge_goal(&e.board, "g1", &GoalVerdict::Met(e.check("g1")))
        .unwrap();
    svc.complete_board(&e.board).unwrap();
    assert_eq!(e.row().status, BoardStatus::Done);
}

#[test]
fn the_report_lists_every_goal_and_an_ordinary_board_has_none() {
    let e = Env::new();
    let svc = e.svc();
    svc.add_goals(&e.board, &[time(), noon()]).unwrap();
    let partly = GoalVerdict::Partly {
        missing: "no sound".to_owned(),
    };
    svc.judge_goal(&e.board, "g2", &partly).unwrap();
    let r = svc.report(&e.board).unwrap();
    let got: Vec<_> = r.goals.iter().map(|g| (&*g.id, g.status)).collect();
    assert_eq!(got, [("g1", GoalStatus::Open), ("g2", GoalStatus::Partly)]);

    let other = Repo::new();
    let id = board(
        &svc,
        &other,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src")],
        None,
    );
    let err = svc.add_goals(&id, &[time()]).unwrap_err();
    assert_eq!(err.code, Code::Forbidden);
    let json = serde_json::to_value(svc.report(&id).unwrap()).unwrap();
    assert!(json.get("goals").is_none());
}

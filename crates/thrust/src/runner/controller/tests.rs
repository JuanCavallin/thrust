use super::*;

const MIN: Duration = Duration::from_secs(60);

/// A board with one open goal and a worker on it, planned an hour ago.
fn busy() -> Snapshot {
    Snapshot {
        limited: true,
        goals: 2,
        unmet: 1,
        reviewable: 1,
        active: 1,
        unfinished: 1,
        room: true,
        since_plan: Some(60 * MIN),
        since_review: Some(60 * MIN),
        ..Snapshot::default()
    }
}

fn idle() -> Snapshot {
    Snapshot {
        active: 0,
        unfinished: 0,
        ..busy()
    }
}

fn need(s: Snapshot, why: Why) -> Snapshot {
    Snapshot {
        needs: vec![Need {
            key: "k".into(),
            why,
        }],
        fresh: true,
        ..s
    }
}

fn step(s: &Snapshot) -> Step {
    next(s, &Pace::default())
}

fn plan(why: Why) -> Step {
    Step::Do(Call::Plan(vec![why]))
}

#[test]
fn a_hold_comes_before_planning_and_one_call_runs_at_a_time() {
    let mut s = need(busy(), Why::Stuck);
    assert_eq!(step(&s), plan(Why::Stuck));
    s.held = 1;
    assert_eq!(step(&s), Step::Do(Call::ReviewHold));
    s.open = true;
    assert_eq!(step(&s), Step::Wait);
    s.open = false;
    s.paused = true;
    assert_eq!(step(&s), Step::Wait);
    // A reviewer that keeps failing holds up nothing else.
    s.paused = false;
    s.failing[Kind::Hold as usize] = Failing {
        times: 1,
        since: Duration::ZERO,
    };
    assert_eq!(step(&s), plan(Why::Stuck));
}

#[test]
fn a_new_board_is_planned_first() {
    let s = Snapshot {
        goals: 0,
        unmet: 0,
        reviewable: 0,
        since_plan: None,
        ..idle()
    };
    assert_eq!(step(&need(s, Why::Request)), plan(Why::Request));
}

#[test]
fn goals_are_reviewed_after_finished_work_when_a_worker_could_start() {
    let review = Step::Do(Call::ReviewGoals(Look::Finished));
    assert_eq!(step(&busy()), Step::Wait);
    let s = Snapshot {
        unseen: true,
        ..busy()
    };
    assert_eq!(step(&s), review);
    for no in [
        Snapshot {
            ready: 1,
            ..s.clone()
        },
        Snapshot {
            room: false,
            ..s.clone()
        },
        Snapshot {
            since_review: Some(9 * MIN),
            ..s.clone()
        },
        Snapshot {
            reviewable: 0,
            ..s.clone()
        },
    ] {
        assert_eq!(step(&no), Step::Wait, "{no:?}");
    }
    // With nothing left to do it is due at once, and before the next plan.
    let s = Snapshot {
        unseen: true,
        room: false,
        since_review: Some(MIN),
        ..need(idle(), Why::Idle)
    };
    assert_eq!(step(&s), review);
}

#[test]
fn the_same_needs_are_planned_less_and_less_often() {
    let mut s = need(busy(), Why::Goals);
    s.since_plan = Some(MIN);
    assert_eq!(step(&s), Step::Wait);
    s.since_plan = Some(2 * MIN);
    assert_eq!(step(&s), plan(Why::Goals));
    s.fresh = false;
    s.repeats = 3;
    s.since_plan = Some(7 * MIN);
    assert_eq!(step(&s), Step::Wait);
    s.since_plan = Some(8 * MIN);
    assert_eq!(step(&s), plan(Why::Goals));
    s.repeats = 30;
    s.since_plan = Some(60 * MIN);
    assert_eq!(step(&s), plan(Why::Goals));
    // Nothing would ever end an idle run without a limit.
    let s = Snapshot {
        limited: false,
        fresh: false,
        repeats: 3,
        ..need(idle(), Why::Idle)
    };
    assert_eq!(step(&s), Step::End);
}

#[test]
fn no_new_work_is_planned_at_the_end() {
    let s = Snapshot {
        winding_down: true,
        ..need(busy(), Why::Stuck)
    };
    assert_eq!(step(&s), Step::Wait);
    let held = Snapshot { held: 1, ..s };
    assert_eq!(step(&held), Step::Do(Call::ReviewHold));
    let s = Snapshot {
        winding_down: true,
        unseen: true,
        ..need(idle(), Why::Idle)
    };
    assert_eq!(step(&s), Step::Do(Call::ReviewGoals(Look::Finished)));
    assert_eq!(step(&Snapshot { unseen: false, ..s }), Step::End);
}

#[test]
fn the_board_closes_only_after_a_look_at_the_whole_list() {
    let mut s = Snapshot {
        unmet: 0,
        reviewable: 0,
        at_least_passed: true,
        ..idle()
    };
    assert_eq!(step(&s), Step::Do(Call::ReviewGoals(Look::Whole)));
    s.whole = true;
    assert_eq!(step(&s), Step::Do(Call::Close));
    s.at_least_passed = false;
    assert_eq!(step(&s), Step::Do(Call::ReviewGoals(Look::Deeper)));
    s.deeper = 2;
    s.since_review = Some(39 * MIN);
    assert_eq!(step(&s), Step::Wait);
    s.since_review = Some(40 * MIN);
    assert_eq!(step(&s), Step::Do(Call::ReviewGoals(Look::Deeper)));
    s.unfinished = 1;
    assert_eq!(step(&s), Step::Wait);
}

#[test]
fn a_failed_call_is_tried_again_after_growing_waits() {
    let mut s = need(idle(), Why::Idle);
    let mut at = |times, since, limited| {
        s.failing[Kind::Plan as usize] = Failing { times, since };
        s.limited = limited;
        step(&s)
    };
    assert_eq!(at(1, MIN / 2, false), Step::Wait);
    assert_eq!(at(1, MIN, false), plan(Why::Idle));
    assert_eq!(at(3, 14 * MIN, false), Step::Wait);
    assert_eq!(at(3, 15 * MIN, false), plan(Why::Idle));
    assert_eq!(at(4, 15 * MIN, false), Step::End);
    assert_eq!(at(9, 29 * MIN, true), Step::Wait);
    assert_eq!(at(9, 30 * MIN, true), plan(Why::Idle));
}

fn past(kind: Kind, input: Value, applied: bool) -> Past {
    Past {
        kind,
        input,
        applied,
        more: false,
        ended: None,
    }
}

#[test]
fn the_calls_so_far_say_what_is_new() {
    let now = Clock::now();
    let mut s = idle();
    s.remember(&[], 0, now);
    assert_eq!(s.needs[0].key, "idle:0:1");
    assert!(s.fresh && s.unseen && !s.whole);

    // A plan was asked about this very state and changed nothing.
    let asked = json!({"needs": ["idle:3:1", "stuck:t:1"]});
    let calls = [
        past(Kind::Goals, calls::looked("finished", 3), true),
        past(Kind::Plan, asked.clone(), true),
        past(Kind::Plan, asked, true),
        past(Kind::Plan, json!({}), false),
    ];
    let mut s = idle();
    s.remember(&calls, 3, now);
    assert_eq!((s.fresh, s.repeats), (false, 2));
    assert_eq!(s.failing(Kind::Plan).times, 1);
    // One more task finished: it is a new state again.
    let mut s = idle();
    s.remember(&calls, 4, now);
    assert!(s.fresh && s.unseen);

    let calls = [past(Kind::Goals, calls::looked("deeper", 3), true)];
    let mut s = idle();
    s.remember(&calls, 3, now);
    assert!(s.whole && !s.unseen);
    assert_eq!((s.deeper, s.needs[0].why), (1, Why::Goals));
}

use super::*;
use proptest::prelude::*;
use proptest::sample::Index;

fn est(low: f64, mode: f64, high: f64) -> Estimate {
    Estimate { low, mode, high }
}

fn task(key: &str, deps: &[&str], mode: f64) -> SimTask {
    SimTask {
        key: key.to_string(),
        deps: deps.iter().map(|d| d.to_string()).collect(),
        est: est(mode, mode, mode),
        conflict_p: 0.0,
    }
}

fn bare() -> CostModel {
    CostModel {
        spinup_min: 0.0,
        spinup_tokens: 0,
        tokens_per_min: 0,
        merge_gate_min: 0.0,
        rework_frac: 0.0,
        lambda_min_per_mtok: 0.0,
    }
}

fn no_dur() -> BTreeMap<String, f64> {
    BTreeMap::new()
}

fn slot<'a>(s: &'a Schedule, key: &str) -> &'a Slot {
    s.slots.iter().find(|x| x.key == key).unwrap()
}

#[test]
fn remaining_schedule_accounts_for_finish_order_and_batches() {
    // A unblocks C. B may finish first, but only A can release the long chain.
    let tasks = [
        task("a", &[], 2.0),
        task("b", &[], 2.0),
        task("c", &["a"], 10.0),
    ];
    let mut cost = bare();
    cost.merge_gate_min = 3.0;
    let running = BTreeMap::new();
    let after_b_then_a = ["b".into(), "a".into()];
    let after_a_then_b = ["a".into(), "b".into()];
    let mut live = LiveWork {
        running: &running,
        queued: &after_b_then_a,
        gating: &[],
        gate_remaining: 0.0,
        merge_batch: 1,
    };
    assert_eq!(remaining_minutes(&tasks, &live, 2, &cost), Ok(19.0));
    live.queued = &after_a_then_b;
    assert_eq!(remaining_minutes(&tasks, &live, 2, &cost), Ok(16.0));
    live.queued = &after_b_then_a;
    live.merge_batch = 2;
    assert_eq!(remaining_minutes(&tasks, &live, 2, &cost), Ok(16.0));
    // Once B is gating, a new recommendation cannot move A ahead of it.
    live.gating = &after_b_then_a[..1];
    live.queued = &after_b_then_a[1..];
    live.gate_remaining = 1.0;
    assert_eq!(remaining_minutes(&tasks, &live, 2, &cost), Ok(17.0));
}

#[test]
fn lowering_the_cap_keeps_active_workers_and_does_not_recharge_startup() {
    let tasks = [
        task("a", &[], 40.0),
        task("b", &[], 30.0),
        task("c", &[], 3.0),
    ];
    let mut cost = bare();
    cost.spinup_min = 1.0;
    let running = BTreeMap::from([("a".into(), 4.0), ("b".into(), 2.0)]);
    let live = LiveWork {
        running: &running,
        queued: &[],
        gating: &[],
        gate_remaining: 0.0,
        merge_batch: 1,
    };
    assert_eq!(remaining_minutes(&tasks, &live, 1, &cost), Ok(8.0));
    assert_eq!(remaining_minutes(&tasks, &live, 2, &cost), Ok(6.0));
    assert_eq!(remaining_minutes(&tasks, &live, 3, &cost), Ok(4.0));
}

#[test]
fn a_forecast_names_what_limits_it() {
    let limit = |tasks: &[SimTask], workers, gate| {
        let mut cost = bare();
        cost.merge_gate_min = gate;
        monte_carlo(tasks, workers, &cost, 1, 0).unwrap()
    };
    let three = [
        task("a", &[], 20.0),
        task("b", &[], 20.0),
        task("c", &[], 20.0),
    ];
    // The first free worker takes the third task: 40 minutes, not a third session.
    let two = limit(&three, 2, 0.0);
    assert_eq!((two.p50, two.bottleneck), (40.0, Some(Bottleneck::Workers)));
    assert_eq!(
        limit(&three, 3, 0.0).bottleneck,
        Some(Bottleneck::CriticalPath)
    );
    // A slow serial gate takes back what the third worker would have saved.
    let (g2, g3) = (limit(&three, 2, 25.0), limit(&three, 3, 25.0));
    assert_eq!(g3.bottleneck, Some(Bottleneck::MergeGate));
    assert_eq!((g2.p50, g3.p50), (95.0, 95.0));
    let chain = [task("a", &[], 20.0), task("b", &["a"], 20.0)];
    let chained = limit(&chain, 2, 0.0);
    assert_eq!(chained.bottleneck, Some(Bottleneck::CriticalPath));
    assert_eq!(limit(&[], 2, 0.0).bottleneck, None);
}

#[test]
fn critical_path_of_a_diamond_takes_the_heavy_side() {
    let t = vec![
        task("a", &[], 1.0),
        task("b", &["a"], 5.0),
        task("c", &["a"], 2.0),
        task("d", &["b", "c"], 1.0),
        task("x", &[], 3.0),
    ];
    let (path, len) = critical_path(&t, &no_dur()).unwrap();
    assert_eq!(path, vec!["a", "b", "d"]);
    assert_eq!(len, 7.0);
    let dur = BTreeMap::from([("c".to_string(), 10.0)]);
    let (path, len) = critical_path(&t, &dur).unwrap();
    assert_eq!(path, vec!["a", "c", "d"]);
    assert_eq!(len, 12.0);
}

#[test]
fn critical_path_edge_cases() {
    assert_eq!(critical_path(&[], &no_dur()).unwrap(), (Vec::new(), 0.0));
    let zero = vec![task("a", &[], 0.0), task("b", &["a"], 0.0)];
    assert_eq!(critical_path(&zero, &no_dur()).unwrap().1, 0.0);
    // A duplicate key keeps the first task.
    let dup = vec![task("a", &[], 2.0), task("a", &[], 9.0)];
    assert_eq!(
        critical_path(&dup, &no_dur()).unwrap(),
        (vec!["a".to_string()], 2.0)
    );
}

#[test]
fn cycles_and_unknown_deps_are_errors() {
    let cyc = vec![
        task("a", &["c"], 1.0),
        task("b", &["a"], 1.0),
        task("c", &["b"], 1.0),
        task("d", &[], 1.0),
    ];
    let err = critical_path(&cyc, &no_dur()).unwrap_err();
    assert!(matches!(err, SimError::Cycle(ref k) if ["a", "b", "c"].contains(&k.as_str())));
    assert_eq!(
        critical_path(&[task("a", &["a"], 1.0)], &no_dur()),
        Err(SimError::Cycle("a".into()))
    );
    let unknown = vec![task("a", &["ghost"], 1.0)];
    assert_eq!(
        list_schedule(&unknown, &no_dur(), 2, &bare()),
        Err(SimError::UnknownDep("ghost".into()))
    );
    assert!(monte_carlo(&cyc, 2, &bare(), 10, 1).is_err());
    let input = RouteInput {
        tasks: &unknown,
        deferred: &[],
        max_workers: 2,
        max_coupling: 0,
        cost: CostModel::default(),
        runs: 10,
        seed: 1,
        thresholds: RouteThresholds::default(),
        rot: None,
        merge_batch: 1,
    };
    assert!(route(&input).is_err());
}

#[test]
fn schedule_chain_pays_spinup_rework_and_gate() {
    let mut t = vec![task("a", &[], 10.0), task("b", &["a"], 20.0)];
    t[1].conflict_p = 0.5;
    let cost = CostModel {
        spinup_min: 4.0,
        merge_gate_min: 3.0,
        rework_frac: 0.5,
        ..bare()
    };
    let s = list_schedule(&t, &no_dur(), 3, &cost).unwrap();
    let a = slot(&s, "a");
    assert_eq!((a.start, a.end, a.merged), (0.0, 14.0, 17.0));
    let b = slot(&s, "b");
    // 4 spin-up + 20 work + 20 * 0.5 * 0.5 rework.
    assert_eq!((b.start, b.end, b.merged), (17.0, 46.0, 49.0));
    assert_eq!(s.makespan, 49.0);
}

#[test]
fn merge_queue_is_serial_and_fifo() {
    let t = vec![
        task("a", &[], 10.0),
        task("b", &[], 10.0),
        task("c", &[], 12.0),
    ];
    let cost = CostModel {
        merge_gate_min: 5.0,
        ..bare()
    };
    let s = list_schedule(&t, &no_dur(), 3, &cost).unwrap();
    let merged: Vec<f64> = ["a", "b", "c"].iter().map(|k| slot(&s, k).merged).collect();
    assert_eq!(merged, vec![15.0, 20.0, 25.0]);
    assert_eq!(s.makespan, 25.0);
}

#[test]
fn workers_are_reused_and_zero_means_one() {
    let t = vec![
        task("a", &[], 5.0),
        task("b", &[], 5.0),
        task("c", &[], 5.0),
    ];
    let s = list_schedule(&t, &no_dur(), 0, &bare()).unwrap();
    assert!(s.slots.iter().all(|x| x.worker == 0));
    assert_eq!(s.makespan, 15.0);
    let s = list_schedule(&t, &no_dur(), 2, &bare()).unwrap();
    assert_eq!(s.makespan, 10.0);
    let empty = list_schedule(&[], &no_dur(), 2, &bare()).unwrap();
    assert_eq!(empty.slots.len(), 0);
    assert_eq!(empty.makespan, 0.0);
}

#[test]
fn higher_rank_starts_first() {
    // "long" heads a chain, so it outranks the isolated "short" even though it comes later.
    let t = vec![
        task("short", &[], 1.0),
        task("long", &[], 5.0),
        task("tail", &["long"], 5.0),
    ];
    let s = list_schedule(&t, &no_dur(), 1, &bare()).unwrap();
    let order: Vec<&str> = s.slots.iter().map(|x| x.key.as_str()).collect();
    assert_eq!(order, vec!["long", "tail", "short"]);
}

/// Ruling: a second worker can be slower than one. With two workers the short independent task
/// finishes first and takes the merge queue ahead of the chain head; with one worker the chain
/// head runs first and the short task's merge waits behind it.
#[test]
fn merge_queue_anomaly_two_workers_slower_than_one() {
    let t = vec![
        task("h", &[], 10.0),
        task("h2", &["h"], 10.0),
        task("l", &[], 1.0),
    ];
    let cost = CostModel {
        merge_gate_min: 10.0,
        ..bare()
    };
    let one = list_schedule(&t, &no_dur(), 1, &cost).unwrap();
    let two = list_schedule(&t, &no_dur(), 2, &cost).unwrap();
    assert_eq!(one.makespan, 40.0);
    assert_eq!(two.makespan, 41.0);
    // The sound bound: at most (n - 1) merge gates worse.
    assert!(two.makespan <= one.makespan + 2.0 * cost.merge_gate_min);
}

#[test]
fn monte_carlo_with_fixed_estimates_is_exact() {
    let t = vec![task("a", &[], 10.0), task("b", &["a"], 20.0)];
    let cost = CostModel {
        spinup_min: 2.0,
        spinup_tokens: 1000,
        tokens_per_min: 100,
        merge_gate_min: 1.0,
        ..bare()
    };
    let f = monte_carlo(&t, 2, &cost, 50, 7).unwrap();
    assert_eq!(f.p50, 36.0);
    assert_eq!(f.p80, 36.0);
    assert_eq!(f.tokens, 2 * 1000 + 30 * 100);
    assert_eq!(f.criticality.get("a"), Some(&1.0));
    assert_eq!(f.criticality.get("b"), Some(&1.0));
    assert!((f.utilization - 34.0 / 72.0).abs() < 1e-12);
    let z = monte_carlo(&t, 0, &cost, 0, 7).unwrap();
    assert_eq!(z.workers, 1);
}

#[test]
fn monte_carlo_samples_inside_the_range() {
    let t = vec![SimTask {
        key: "a".into(),
        deps: vec![],
        est: est(10.0, 20.0, 50.0),
        conflict_p: 0.0,
    }];
    let f = monte_carlo(&t, 1, &bare(), 2000, 3).unwrap();
    assert!(f.p50 > 10.0 && f.p80 < 50.0 && f.p50 <= f.p80);
    // PERT mean (10 + 4 * 20 + 50) / 6 = 23.3; the median sits near it.
    assert!((f.p50 - 22.5).abs() < 2.0, "p50 {}", f.p50);
}

fn ranged(key: &str) -> SimTask {
    SimTask {
        key: key.into(),
        deps: vec![],
        est: est(5.0, 10.0, 40.0),
        conflict_p: 0.0,
    }
}

#[test]
fn streams_are_per_task() {
    let base = vec![ranged("a"), ranged("b"), ranged("c")];
    let mut more = vec![ranged("z")];
    more.extend(base.iter().cloned());
    more.insert(2, ranged("new"));
    let g1 = Graph::new(&base).unwrap();
    let g2 = Graph::new(&more).unwrap();
    for run in 0..20 {
        let d1 = draw(&g1, 42, run);
        let d2 = draw(&g2, 42, run);
        for (i, k) in g1.keys.iter().enumerate() {
            let j = g2.keys.iter().position(|x| x == k).unwrap();
            assert_eq!(d1[i], d2[j], "task {k} run {run}");
        }
        assert_ne!(d1[0], d1[1], "tasks must not share a stream");
    }
    assert_ne!(draw(&g1, 42, 0), draw(&g1, 42, 1));
    assert_ne!(draw(&g1, 42, 0), draw(&g1, 43, 0));
}

fn route_of(tasks: &[SimTask], deferred: &[String], coupling: u32) -> RouteReport {
    route(&RouteInput {
        tasks,
        deferred,
        max_workers: 4,
        max_coupling: coupling,
        cost: CostModel::default(),
        runs: 200,
        seed: 11,
        thresholds: RouteThresholds::default(),
        rot: None,
        merge_batch: 1,
    })
    .unwrap()
}

fn independent(n: usize) -> Vec<SimTask> {
    (0..n)
        .map(|i| SimTask {
            key: format!("t{i}"),
            deps: vec![],
            est: est(30.0, 40.0, 60.0),
            conflict_p: 0.1,
        })
        .collect()
}

#[test]
fn route_two_task_chain_is_single() {
    let t = vec![
        SimTask {
            key: "a".into(),
            deps: vec![],
            est: est(20.0, 40.0, 80.0),
            conflict_p: 0.1,
        },
        SimTask {
            key: "b".into(),
            deps: vec!["a".into()],
            est: est(20.0, 40.0, 80.0),
            conflict_p: 0.1,
        },
    ];
    let r = route_of(&t, &[], 0);
    assert_eq!(r.route, Route::Single);
    assert_eq!(r.critical_path, vec!["a", "b"]);
    assert_eq!(r.boards.len(), 4);
    assert!(!r.reasons.is_empty());
    assert!(r.reasons.iter().any(|s| s.contains("above 70%")));
}

#[test]
fn route_six_independent_tasks_is_a_board() {
    let r = route_of(&independent(6), &[], 0);
    let Route::Board { workers } = r.route else {
        panic!("expected a board, got {:?}: {:?}", r.route, r.reasons);
    };
    assert!(workers >= 2);
    assert!(r.speedup > 1.15);
    assert_eq!(
        r.boards.iter().map(|f| f.workers).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(r.reasons.len() >= 5);
    // Reasons carry numbers, never task keys.
    assert!(r.reasons.iter().all(|s| !s.contains("t0")));
}

#[test]
fn route_with_a_deferred_key_is_a_skeleton() {
    let deferred = vec!["t3".to_string(), "t3".to_string(), "missing".to_string()];
    let r = route_of(&independent(6), &deferred, 0);
    let Route::Skeleton { workers, deferred } = r.route else {
        panic!("expected a skeleton, got {:?}", r.route);
    };
    assert!(workers >= 2);
    assert_eq!(deferred, vec!["t3"]);
}

#[test]
fn route_with_heavy_coupling_is_single() {
    let r = route_of(&independent(6), &[], 75);
    assert_eq!(r.route, Route::Single);
    assert!(r.reasons.iter().any(|s| s.contains("at or above 60")));
}

fn route_with(
    tasks: &[SimTask],
    coupling: u32,
    thresholds: RouteThresholds,
    rot: Option<RouteRot<'_>>,
) -> RouteReport {
    route(&RouteInput {
        tasks,
        deferred: &[],
        max_workers: 4,
        max_coupling: coupling,
        cost: CostModel::default(),
        runs: 200,
        seed: 11,
        thresholds,
        rot,
        merge_batch: 1,
    })
    .unwrap()
}

fn route_batched(tasks: &[SimTask], cost: CostModel, merge_batch: usize) -> RouteReport {
    route(&RouteInput {
        tasks,
        deferred: &[],
        max_workers: 4,
        max_coupling: 0,
        cost,
        runs: 200,
        seed: 11,
        thresholds: RouteThresholds::default(),
        rot: None,
        merge_batch,
    })
    .unwrap()
}

#[test]
fn route_with_batch_one_matches_serial() {
    let mut t = independent(6);
    t[5].deps = vec!["t0".into()];
    let cost = CostModel::default();
    let one = route_batched(&t, cost, 1);
    assert_eq!(route_batched(&t, cost, 0), one, "0 and 1 are both serial");
    // `monte_carlo` always merges one task per gate.
    for f in &one.boards {
        assert_eq!(&monte_carlo(&t, f.workers, &cost, 200, 11).unwrap(), f);
    }
}

#[test]
fn route_batches_merges() {
    let t: Vec<SimTask> = (0..4).map(|i| task(&format!("t{i}"), &[], 10.0)).collect();
    let cost = CostModel {
        merge_gate_min: 5.0,
        ..bare()
    };
    let serial = route_batched(&t, cost, 1);
    let batched = route_batched(&t, cost, 4);
    // Four tasks end at 10 and wait for four gates, or share one.
    assert_eq!(serial.boards[3].p50, 30.0);
    assert_eq!(batched.boards[3].p50, 15.0);
    assert_eq!(serial.boards[3].bottleneck, Some(Bottleneck::MergeGate));
    assert_eq!(
        batched.boards[3].bottleneck,
        Some(Bottleneck::CriticalPath),
        "one gate no longer sets the finish time"
    );
    // A batch of 3 leaves the fourth task a gate of its own.
    assert_eq!(route_batched(&t, cost, 3).boards[3].p50, 20.0);
    // One session merges once either way.
    assert_eq!(batched.single, serial.single);
}

#[test]
fn route_thresholds_default_to_the_constants_and_decide_when_given() {
    let t = independent(6);
    let d = RouteThresholds::default();
    assert_eq!(
        (d.cp_share_single, d.min_gain, d.coupling_single),
        (0.7, 0.15, 60)
    );
    let base = route_of(&t, &[], 20);
    assert_eq!(route_with(&t, 20, d, None), base);
    assert!(matches!(base.route, Route::Board { .. }));

    // Each threshold alone moves the decision, and the reasons print the number in force.
    let share = RouteThresholds {
        cp_share_single: 0.1,
        ..d
    };
    let r = route_with(&t, 20, share, None);
    assert_eq!(r.route, Route::Single);
    assert!(
        r.reasons.iter().any(|s| s.contains("above 10%")),
        "{:?}",
        r.reasons
    );
    let gain = RouteThresholds {
        min_gain: 0.99,
        ..d
    };
    let r = route_with(&t, 20, gain, None);
    assert_eq!(r.route, Route::Single);
    assert!(
        r.reasons.iter().any(|s| s.contains("needs 99%")),
        "{:?}",
        r.reasons
    );
    let coupling = RouteThresholds {
        coupling_single: 10,
        ..d
    };
    let r = route_with(&t, 20, coupling, None);
    assert_eq!(r.route, Route::Single);
    assert!(
        r.reasons.iter().any(|s| s.contains("at or above 10")),
        "{:?}",
        r.reasons
    );
    // Looser thresholds keep the board where the defaults would pick one session.
    let r = route_with(
        &t,
        75,
        RouteThresholds {
            coupling_single: 90,
            ..d
        },
        None,
    );
    assert!(matches!(r.route, Route::Board { .. }), "{:?}", r.reasons);
}

fn curve() -> RotCurve {
    RotCurve {
        knee_tokens: 40_000,
        per_10k: 0.2,
        cap: 0.5,
    }
}

fn ctx_of(tasks: &[SimTask], tokens: u64) -> BTreeMap<String, u64> {
    tasks.iter().map(|t| (t.key.clone(), tokens)).collect()
}

#[test]
fn a_curve_nothing_reaches_changes_no_number() {
    let t = independent(6);
    let base = route_of(&t, &[], 0);
    assert_eq!(base.context_rot, None);
    // Every estimate under the knee, one session's sum under it too; and no estimates at all.
    let low = ctx_of(&t, 22_000);
    let none = BTreeMap::new();
    for ctx in [&low, &none] {
        let rot = RouteRot {
            curve: curve(),
            ctx_tokens: ctx,
        };
        let r = route_with(&t, 0, RouteThresholds::default(), Some(rot));
        let rep = r.context_rot.clone().expect("a supplied curve is reported");
        assert!(rep.tasks.is_empty());
        assert_eq!(rep.single_p_fail, 0.0);
        assert_eq!(
            RouteReport {
                context_rot: None,
                ..r
            },
            base
        );
    }
}

#[test]
fn context_rot_adds_rework_to_tasks_past_the_knee_and_to_one_long_session() {
    let t = independent(6);
    let base = route_of(&t, &[], 0);
    let big = ctx_of(&t, 100_000);
    let rot = RouteRot {
        curve: curve(),
        ctx_tokens: &big,
    };
    let r = route_with(&t, 0, RouteThresholds::default(), Some(rot));
    let rep = r.context_rot.clone().unwrap();
    assert_eq!(rep.tasks.len(), 6);
    assert!(rep.tasks.values().all(|&p| p == 0.5), "{rep:?}");
    // One spin-up, then each task's growth over it.
    assert_eq!(rep.single_ctx_tokens, 20_000 + 6 * 80_000);
    assert_eq!(rep.single_p_fail, 0.5);
    for (a, b) in r.boards.iter().zip(&base.boards) {
        assert!(a.p50 > b.p50 && a.tokens > b.tokens, "{a:?} vs {b:?}");
    }
    assert!(r.single.p50 > base.single.p50 && r.single.tokens > base.single.tokens);
    assert!(
        r.reasons
            .iter()
            .any(|s| s.starts_with("Past 40000 context tokens"))
    );
    assert!(r.reasons.iter().all(|s| !s.contains("t0")), "numbers only");
}

#[test]
fn only_the_one_long_session_rots_when_each_task_is_small() {
    let t = independent(6);
    let base = route_of(&t, &[], 0);
    // 30k each is under the 40k knee; one session doing all six reaches 80k.
    let small = ctx_of(&t, 30_000);
    let rot = RouteRot {
        curve: curve(),
        ctx_tokens: &small,
    };
    let r = route_with(&t, 0, RouteThresholds::default(), Some(rot));
    assert_eq!(r.boards, base.boards);
    assert!(r.single.p50 > base.single.p50);
    assert!(r.speedup > base.speedup);
    let rep = r.context_rot.unwrap();
    assert!(rep.tasks.is_empty());
    assert_eq!(rep.single_ctx_tokens, 80_000);
}

#[test]
fn a_task_with_no_estimate_does_not_rot() {
    let t = independent(3);
    let one = BTreeMap::from([("t1".to_string(), 100_000u64)]);
    let rot = RouteRot {
        curve: curve(),
        ctx_tokens: &one,
    };
    let rep = route_with(&t, 0, RouteThresholds::default(), Some(rot))
        .context_rot
        .unwrap();
    assert_eq!(rep.tasks.keys().collect::<Vec<_>>(), ["t1"]);
}

#[test]
fn route_tiny_work_and_empty_plans_are_single() {
    // 4 min of work, under 3 x 0.5 min spin-up x 4 tasks.
    let tiny: Vec<SimTask> = (0..4).map(|i| task(&format!("t{i}"), &[], 1.0)).collect();
    let r = route_of(&tiny, &[], 0);
    assert_eq!(r.route, Route::Single);
    assert!(
        r.reasons
            .iter()
            .any(|s| s.contains("spin-up would dominate"))
    );
    let r = route_of(&[], &[], 0);
    assert_eq!(r.route, Route::Single);
    assert!(!r.reasons.is_empty());
}

#[test]
fn route_startup_floor_follows_the_calibrated_spinup() {
    // 6 x 12 min = 72 min of work: above 3 x 4 x 6 = 72 with the constants, under it once
    // history says a session takes 5 min to start.
    let tasks: Vec<SimTask> = (0..6).map(|i| task(&format!("t{i}"), &[], 12.0)).collect();
    let floor_reason = |cost: CostModel| {
        let r = route(&RouteInput {
            tasks: &tasks,
            deferred: &[],
            max_workers: 4,
            max_coupling: 0,
            cost,
            runs: 50,
            seed: 3,
            thresholds: RouteThresholds::default(),
            rot: None,
            merge_batch: 1,
        })
        .unwrap();
        r.reasons
            .into_iter()
            .find(|s| s.starts_with("Total work"))
            .unwrap()
    };
    let constant = floor_reason(CostModel::default());
    assert!(
        constant.contains("3 x 0.5 min spin-up x 6 tasks = 9 min"),
        "{constant}"
    );
    let calibrated = crate::sim::estimate::Priors::default()
        .with_spinup(
            &[crate::sim::estimate::SessionSample {
                minutes: 30.0,
                startup_min: Some(5.0),
                tokens: 0,
            }; 3],
        )
        .cost_model();
    let slow = floor_reason(calibrated);
    assert!(
        slow.contains("under 3 x 5.0 min spin-up x 6 tasks = 90 min: spin-up would dominate"),
        "{slow}"
    );
}

#[test]
fn route_serializes_with_a_kind_tag() {
    let v = serde_json::to_value(Route::Board { workers: 3 }).unwrap();
    assert_eq!(v, serde_json::json!({"kind": "board", "workers": 3}));
}

/// Random DAGs: task i may depend on earlier tasks; the list is then shuffled so input order is
/// not a topological order.
fn dag() -> impl Strategy<Value = Vec<SimTask>> {
    let row = (
        0.0f64..30.0,
        0.0f64..30.0,
        0.0f64..30.0,
        prop_oneof![Just(0.0), 0.0f64..1.0],
        proptest::collection::vec(any::<Index>(), 0..3),
    );
    proptest::collection::vec(row, 0..10)
        .prop_map(|rows| {
            rows.into_iter()
                .enumerate()
                .map(|(i, (a, b, c, p, deps))| {
                    let mut d: Vec<String> = if i == 0 {
                        Vec::new()
                    } else {
                        deps.iter().map(|x| format!("t{}", x.index(i))).collect()
                    };
                    d.sort();
                    d.dedup();
                    SimTask {
                        key: format!("t{i}"),
                        deps: d,
                        est: est(a, a + b, a + b + c),
                        conflict_p: p,
                    }
                })
                .collect::<Vec<_>>()
        })
        .prop_shuffle()
}

fn cost_model() -> impl Strategy<Value = CostModel> {
    (
        prop_oneof![Just(0.0), 0.0f64..8.0],
        prop_oneof![Just(0.0), 0.0f64..8.0],
        0.0f64..1.0,
    )
        .prop_map(|(spinup, gate, rework)| CostModel {
            spinup_min: spinup,
            merge_gate_min: gate,
            rework_frac: rework,
            ..CostModel::default()
        })
}

fn tol(x: f64) -> f64 {
    1e-9 * (1.0 + x.abs())
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn schedule_respects_deps_workers_and_the_queue(
        tasks in dag(), workers in 1u32..5, cost in cost_model()
    ) {
        let s = list_schedule(&tasks, &no_dur(), workers, &cost).unwrap();
        prop_assert_eq!(s.slots.len(), tasks.len());
        let by_key: BTreeMap<&str, &Slot> = s.slots.iter().map(|x| (x.key.as_str(), x)).collect();
        prop_assert_eq!(by_key.len(), tasks.len());
        for t in &tasks {
            let me = by_key[t.key.as_str()];
            prop_assert!(me.worker < workers);
            prop_assert!(me.end >= me.start);
            prop_assert!(me.merged + tol(me.merged) >= me.end + cost.merge_gate_min);
            for d in &t.deps {
                let dep = by_key[d.as_str()];
                prop_assert!(me.start + tol(me.start) >= dep.merged, "{} starts before {} merges", t.key, d);
            }
        }
        // No worker runs two tasks at once.
        for w in 0..workers {
            let mut mine: Vec<&Slot> = s.slots.iter().filter(|x| x.worker == w).collect();
            mine.sort_by(|a, b| a.start.total_cmp(&b.start));
            for pair in mine.windows(2) {
                prop_assert!(pair[1].start + tol(pair[1].start) >= pair[0].end);
            }
        }
        // One merge at a time.
        let mut merges: Vec<f64> = s.slots.iter().map(|x| x.merged).collect();
        merges.sort_by(f64::total_cmp);
        for pair in merges.windows(2) {
            prop_assert!(pair[1] + tol(pair[1]) >= pair[0] + cost.merge_gate_min);
        }
        let top = s.slots.iter().map(|x| x.merged).fold(0.0, f64::max);
        prop_assert_eq!(s.makespan, top);
    }

    #[test]
    fn makespan_is_at_least_the_critical_path(
        tasks in dag(), workers in 1u32..5, cost in cost_model()
    ) {
        let (_, cp) = critical_path(&tasks, &no_dur()).unwrap();
        let s = list_schedule(&tasks, &no_dur(), workers, &cost).unwrap();
        prop_assert!(s.makespan + tol(s.makespan) >= cp);
    }

    /// Ruling: "1 worker is never faster than N" is false with a FIFO merge queue (see
    /// `merge_queue_anomaly_two_workers_slower_than_one`). Sound instead: N workers are never
    /// idle together with the queue, so makespan_N <= total worker time + n gates, while
    /// makespan_1 >= total worker time + 1 gate; and with no gate the order holds exactly.
    #[test]
    fn more_workers_are_at_most_n_minus_1_gates_slower(
        tasks in dag(), workers in 2u32..5, cost in cost_model()
    ) {
        let one = list_schedule(&tasks, &no_dur(), 1, &cost).unwrap().makespan;
        let many = list_schedule(&tasks, &no_dur(), workers, &cost).unwrap().makespan;
        let n = tasks.len() as f64;
        let gate = cost.merge_gate_min;
        prop_assert!(many <= one + (n - 1.0).max(0.0) * gate + tol(one), "1: {one}, {workers}: {many}");
        let free = CostModel { merge_gate_min: 0.0, ..cost };
        let one = list_schedule(&tasks, &no_dur(), 1, &free).unwrap().makespan;
        let many = list_schedule(&tasks, &no_dur(), workers, &free).unwrap().makespan;
        prop_assert!(many <= one + tol(one), "no gate, 1: {one}, {workers}: {many}");
    }

    #[test]
    fn monte_carlo_is_deterministic_and_ordered(
        tasks in dag(), workers in 1u32..4, seed in any::<u64>()
    ) {
        let cost = CostModel::default();
        let a = monte_carlo(&tasks, workers, &cost, 40, seed).unwrap();
        let b = monte_carlo(&tasks, workers, &cost, 40, seed).unwrap();
        prop_assert_eq!(&a, &b);
        prop_assert!(a.p80 >= a.p50);
        prop_assert!(a.utilization >= 0.0 && a.utilization <= 1.0 + 1e-9);
        prop_assert_eq!(a.criticality.len(), tasks.len());
        prop_assert!(a.criticality.values().all(|c| (0.0..=1.0).contains(c)));
    }

    #[test]
    fn route_always_explains_itself(tasks in dag(), coupling in 0u32..100) {
        let r = route(&RouteInput {
            tasks: &tasks,
            deferred: &[],
            max_workers: 3,
            max_coupling: coupling,
            cost: CostModel::default(),
            runs: 20,
            seed: 5,
            thresholds: RouteThresholds::default(),
            rot: None,
            merge_batch: 1,
        })
        .unwrap();
        prop_assert!(!r.reasons.is_empty());
        prop_assert_eq!(r.boards.len(), 3);
        if let Route::Board { workers } = r.route {
            prop_assert!(workers >= 2);
        }
    }
}

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use thrust_core::reeval::autonomy::{AutoEdit, AutoLimits, AutoTask, Autonomy, plan_auto};
use thrust_core::reeval::stall::{STALL_REPLAN_AT, StallState, stall_step};
use thrust_core::state::TaskStatus;

fn task(id: &str, status: TaskStatus, deps: &[&str]) -> AutoTask {
    AutoTask {
        id: id.into(),
        status,
        deps: deps.iter().map(|d| d.to_string()).collect(),
        scope: vec!["src/x.rs".into()],
    }
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

const WIDE: AutoLimits = AutoLimits {
    max_per_generation: 10,
    max_per_board: 10,
};

#[test]
fn manual_returns_nothing() {
    assert_eq!(Autonomy::default(), Autonomy::Manual);
    let tasks = [
        task("a", TaskStatus::Ready, &[]),
        task("b", TaskStatus::Ready, &[]),
    ];
    assert!(plan_auto(Autonomy::Manual, &WIDE, 0, &tasks, &[pair("a", "b")]).is_empty());
}

#[test]
fn bounded_adds_one_edge_and_respects_caps() {
    let tasks = [
        task("a", TaskStatus::Ready, &[]),
        task("b", TaskStatus::Ready, &[]),
        task("c", TaskStatus::Ready, &[]),
        task("d", TaskStatus::Ready, &[]),
    ];
    let edits = plan_auto(
        Autonomy::Bounded,
        &WIDE,
        0,
        &tasks,
        &[pair("b", "a"), pair("a", "b")],
    );
    assert_eq!(
        edits,
        [AutoEdit::AddEdge {
            task: "b".into(),
            after: "a".into(),
            why: "write scope overlaps with a (src/x.rs)".into()
        }]
    );
    // Already ordered: nothing.
    let ordered = [
        task("a", TaskStatus::Ready, &[]),
        task("b", TaskStatus::Pending, &["a"]),
    ];
    assert!(plan_auto(Autonomy::Bounded, &WIDE, 0, &ordered, &[pair("a", "b")]).is_empty());

    let conflicts = [pair("a", "b"), pair("c", "d")];
    let gen1 = AutoLimits {
        max_per_generation: 1,
        max_per_board: 10,
    };
    assert_eq!(
        plan_auto(Autonomy::Bounded, &gen1, 0, &tasks, &conflicts).len(),
        1
    );
    let board = AutoLimits {
        max_per_generation: 10,
        max_per_board: 3,
    };
    assert_eq!(
        plan_auto(Autonomy::Bounded, &board, 2, &tasks, &conflicts).len(),
        1
    );
    assert!(plan_auto(Autonomy::Bounded, &board, 3, &tasks, &conflicts).is_empty());
    assert!(plan_auto(Autonomy::Bounded, &board, 9, &tasks, &conflicts).is_empty());
}

#[test]
fn running_task_is_never_edited() {
    let tasks = [
        task("a", TaskStatus::Ready, &[]),
        task("b", TaskStatus::Running, &[]),
        task("c", TaskStatus::Running, &[]),
    ];
    let edits = plan_auto(
        Autonomy::Bounded,
        &WIDE,
        0,
        &tasks,
        &[pair("a", "b"), pair("b", "c")],
    );
    assert_eq!(
        edits,
        [AutoEdit::AddEdge {
            task: "a".into(),
            after: "b".into(),
            why: "write scope overlaps with b (src/x.rs)".into()
        }]
    );
}

fn arb_status() -> impl Strategy<Value = TaskStatus> {
    prop::sample::select(TaskStatus::ALL.to_vec())
}

/// A random acyclic board: task i may only depend on tasks with a smaller index.
fn arb_board() -> impl Strategy<Value = (Vec<AutoTask>, Vec<(String, String)>)> {
    (
        prop::collection::vec((arb_status(), prop::collection::vec(0usize..8, 0..3)), 1..8),
        prop::collection::vec((0usize..9, 0usize..9), 0..12),
    )
        .prop_map(|(raw, conf)| {
            let tasks = raw
                .into_iter()
                .enumerate()
                .map(|(i, (status, deps))| AutoTask {
                    id: format!("t{i}"),
                    status,
                    deps: deps
                        .into_iter()
                        .filter(|d| *d < i)
                        .map(|d| format!("t{d}"))
                        .collect(),
                    scope: vec!["s".into()],
                })
                .collect();
            let conflicts = conf
                .into_iter()
                .map(|(a, b)| (format!("t{a}"), format!("t{b}")))
                .collect();
            (tasks, conflicts)
        })
}

fn has_cycle(tasks: &[AutoTask], extra: &[(String, String)]) -> bool {
    let mut g: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in tasks {
        g.entry(&t.id)
            .or_default()
            .extend(t.deps.iter().map(String::as_str));
    }
    for (t, a) in extra {
        g.entry(t).or_default().push(a);
    }
    // 0 unvisited, 1 on stack, 2 done
    fn dfs<'a>(
        n: &'a str,
        g: &BTreeMap<&'a str, Vec<&'a str>>,
        st: &mut BTreeMap<&'a str, u8>,
    ) -> bool {
        match st.get(n) {
            Some(1) => return true,
            Some(2) => return false,
            _ => {}
        }
        st.insert(n, 1);
        for d in g.get(n).into_iter().flatten() {
            if dfs(d, g, st) {
                return true;
            }
        }
        st.insert(n, 2);
        false
    }
    let mut st = BTreeMap::new();
    g.keys().any(|k| dfs(k, &g, &mut st))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn autonomy_never_cycles_or_touches_running(
        (tasks, conflicts) in arb_board(),
        per_gen in 0u32..4,
        per_board in 0u32..6,
        applied in 0u32..6,
    ) {
        let limits = AutoLimits { max_per_generation: per_gen, max_per_board: per_board };
        let edits = plan_auto(Autonomy::Bounded, &limits, applied, &tasks, &conflicts);
        prop_assert!(edits.len() as u32 <= per_gen);
        prop_assert!(applied + edits.len() as u32 <= per_board.max(applied));
        prop_assert!(plan_auto(Autonomy::Manual, &limits, applied, &tasks, &conflicts).is_empty());
        let conflict_set: BTreeSet<(String, String)> = conflicts
            .iter()
            .flat_map(|(a, b)| [(a.clone(), b.clone()), (b.clone(), a.clone())])
            .collect();
        let mut added = Vec::new();
        let mut edited = BTreeSet::new();
        for AutoEdit::AddEdge { task, after, .. } in &edits {
            let t = tasks.iter().find(|x| &x.id == task).unwrap();
            prop_assert!(
                !matches!(t.status, TaskStatus::Running | TaskStatus::Review | TaskStatus::Done),
                "edited {:?} task {}", t.status, task
            );
            prop_assert!(conflict_set.contains(&(task.clone(), after.clone())));
            // One edge per pair.
            let key = if task < after { (task.clone(), after.clone()) } else { (after.clone(), task.clone()) };
            prop_assert!(edited.insert(key));
            added.push((task.clone(), after.clone()));
        }
        prop_assert!(!has_cycle(&tasks, &added));
        prop_assert_eq!(&edits, &plan_auto(Autonomy::Bounded, &limits, applied, &tasks, &conflicts));
    }
}

#[test]
fn stall_emits_once() {
    let mut s = StallState::default();
    let mut asks = 0;
    for i in 1..=3 {
        let (n, ask) = stall_step(s, false);
        s = n;
        assert_eq!(s.score, i);
        asks += ask as u32;
    }
    assert_eq!(s.score, STALL_REPLAN_AT);
    assert_eq!(asks, 1);
    assert!(s.asked);
    // Still stalled: no second ask.
    for _ in 0..5 {
        let (n, ask) = stall_step(s, false);
        s = n;
        assert!(!ask);
    }
    // Progress lowers the score by 1; a relapse to 3 does not ask again.
    let (n, ask) = stall_step(s, true);
    assert!(!ask);
    assert_eq!(n.score, STALL_REPLAN_AT - 1);
    let (n, ask) = stall_step(n, false);
    assert!(!ask);
    assert_eq!(n.score, STALL_REPLAN_AT);
    // Recovered fully, a new stall asks again.
    let mut s = n;
    for _ in 0..3 {
        s = stall_step(s, true).0;
    }
    assert_eq!(s, StallState::default());
    let mut asks = 0;
    for _ in 0..3 {
        let (n, ask) = stall_step(s, false);
        s = n;
        asks += ask as u32;
    }
    assert_eq!(asks, 1);
}

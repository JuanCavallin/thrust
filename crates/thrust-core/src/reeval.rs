//! The re-evaluation policy (spec 2026-12-15 planner, section 6): on a trigger, which work to
//! add or amend. It only adds or amends; the envelope keeps it from looping.
//!
//! The policy is a pure function of the snapshot and the trigger. "Applied" is read back from the
//! snapshot: an expanded task has a child board, a degraded one is no longer deferred, a
//! resplit task is cancelled once the planner replaces it. A resplit proposal still pending is
//! not visible in [`TaskSnap`], so the caller drops a repeat `Resplit` for a task that already
//! has a pending proposal.

pub mod autonomy;
pub mod knee;
pub mod path;
pub mod stall;

pub use autonomy::{AutoEdit, AutoLimits, AutoTask, Autonomy, plan_auto};
pub use knee::{CtxBin, knee};
pub use path::{Decision, Path, PathFacts, decide_path};
pub use stall::{STALL_REPLAN_AT, StallState, stall_step};

use serde::Serialize;

use crate::state::TaskStatus;
use crate::treecaps::Envelope;

/// A red task is resplit once it has failed this many attempts.
pub const RESPLIT_ATTEMPTS: u32 = 2;

/// A task stalled longer than this many minutes is resplit.
pub const STALL_MINUTES: u32 = 90;

/// What happened on the board.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Trigger {
    Landed { task: String },
    Red { task: String },
    Blocked { task: String },
    Stalled { task: String, minutes: u32 },
    ProposalAccepted { task: String },
}

/// One task as the policy sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskSnap {
    pub id: String,
    pub status: crate::state::TaskStatus,
    pub deps: Vec<String>,
    pub deferred: bool,
    pub attempts: u32,
    pub fix_depth: u32,
    pub has_child_board: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub tasks: Vec<TaskSnap>,
    pub generation: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Action {
    Expand { task: String },
    Resplit { task: String, reason: String },
    Degrade { task: String, reason: String },
    Escalate { task: String, reason: String },
}

/// Pure policy, idempotent: the same snapshot and trigger give the same actions, and an action
/// already applied (a deferred task with a child board, a resplit already proposed) is not
/// repeated. Expand: a deferred task whose deps are all done and that has no child board.
/// Resplit (ADaPT): a task Red with attempts >= 2 or Stalled > 90 minutes, fix_depth below the
/// cap. Escalate: fix_depth at the cap. Degrade: generation at the cap (run as one task).
///
/// The trigger's own task is judged first (Red and Stalled; Landed, Blocked and
/// ProposalAccepted carry no task-specific action), then every deferred task on the board, in
/// id order. At the generation cap only `Degrade` and `Escalate` come out: an expansion
/// degrades and a resplit escalates. Below it, at most `max_added_per_generation` `Expand` and
/// `Resplit` actions come out; an expansion past that waits for the next generation, and a
/// resplit past it escalates. A done or cancelled task, or one with a child board, gets nothing;
/// a dependency missing from the snapshot counts as not done.
pub fn reeval(s: &Snapshot, t: &Trigger, env: &Envelope) -> Vec<Action> {
    let at_cap = s.generation >= env.max_generations;
    let mut added: u32 = 0;
    let mut out = Vec::new();
    let open = |x: &TaskSnap| {
        !matches!(x.status, TaskStatus::Done | TaskStatus::Cancelled) && !x.has_child_board
    };

    let mut judged: Option<&str> = None;
    if let Some((id, why)) = struggling(s, t)
        && let Some(task) = s.tasks.iter().find(|x| x.id == id)
        && open(task)
    {
        judged = Some(task.id.as_str());
        let id = task.id.clone();
        if task.fix_depth >= env.max_fix_depth {
            out.push(Action::Escalate {
                task: id,
                reason: format!(
                    "{why}; fix depth {} is at the cap ({})",
                    task.fix_depth, env.max_fix_depth
                ),
            });
        } else if at_cap {
            out.push(Action::Escalate {
                task: id,
                reason: format!(
                    "{why}; re-evaluation generation {} is at the cap ({})",
                    s.generation, env.max_generations
                ),
            });
        } else if added < env.max_added_per_generation {
            added += 1;
            out.push(Action::Resplit {
                task: id,
                reason: why,
            });
        } else {
            out.push(Action::Escalate {
                task: id,
                reason: format!(
                    "{why}; this generation may add no work (max {})",
                    env.max_added_per_generation
                ),
            });
        }
    }

    let done = |dep: &String| {
        s.tasks
            .iter()
            .find(|x| &x.id == dep)
            .is_some_and(|x| x.status == TaskStatus::Done)
    };
    let mut expandable: Vec<&TaskSnap> = s
        .tasks
        .iter()
        .filter(|x| {
            x.deferred
                && open(x)
                && Some(x.id.as_str()) != judged
                && matches!(
                    x.status,
                    TaskStatus::Pending
                        | TaskStatus::Ready
                        | TaskStatus::Queued
                        | TaskStatus::Running
                )
                && x.deps.iter().all(done)
        })
        .collect();
    expandable.sort_by(|a, b| a.id.cmp(&b.id));
    expandable.dedup_by(|a, b| a.id == b.id);
    for x in expandable {
        if at_cap {
            out.push(Action::Degrade {
                task: x.id.clone(),
                reason: format!(
                    "re-evaluation generation {} is at the cap ({}); run as one task",
                    s.generation, env.max_generations
                ),
            });
        } else if added < env.max_added_per_generation {
            added += 1;
            out.push(Action::Expand { task: x.id.clone() });
        }
    }
    out
}

/// The trigger's task and why it needs a resplit, when it does.
fn struggling(s: &Snapshot, t: &Trigger) -> Option<(String, String)> {
    match t {
        Trigger::Red { task } => {
            let attempts = s.tasks.iter().find(|x| &x.id == task)?.attempts;
            (attempts >= RESPLIT_ATTEMPTS)
                .then(|| (task.clone(), format!("red after {attempts} attempts")))
        }
        Trigger::Stalled { task, minutes } => (*minutes > STALL_MINUTES)
            .then(|| (task.clone(), format!("stalled for {minutes} minutes"))),
        Trigger::Landed { .. } | Trigger::Blocked { .. } | Trigger::ProposalAccepted { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn snap(id: &str, status: TaskStatus, deps: &[&str]) -> TaskSnap {
        TaskSnap {
            id: id.to_owned(),
            status,
            deps: deps.iter().map(|d| d.to_string()).collect(),
            deferred: false,
            attempts: 0,
            fix_depth: 0,
            has_child_board: false,
        }
    }

    fn deferred(mut t: TaskSnap) -> TaskSnap {
        t.deferred = true;
        t
    }

    fn red(id: &str) -> Trigger {
        Trigger::Red {
            task: id.to_owned(),
        }
    }

    fn landed(id: &str) -> Trigger {
        Trigger::Landed {
            task: id.to_owned(),
        }
    }

    fn expand(id: &str) -> Action {
        Action::Expand {
            task: id.to_owned(),
        }
    }

    /// What applying `actions` does to the snapshot, as the service would.
    fn apply(s: &Snapshot, actions: &[Action]) -> Snapshot {
        let mut s = s.clone();
        for a in actions {
            let (id, f): (&str, fn(&mut TaskSnap)) = match a {
                Action::Expand { task } => (task, |t| t.has_child_board = true),
                Action::Degrade { task, .. } => (task, |t| t.deferred = false),
                // The planner accepts the resplit: the task is replaced.
                Action::Resplit { task, .. } => (task, |t| t.status = TaskStatus::Cancelled),
                Action::Escalate { task, .. } => (task, |_| {}),
            };
            s.tasks.iter_mut().filter(|t| t.id == id).for_each(f);
        }
        s.generation += 1;
        s
    }

    #[test]
    fn reeval_expands_deferred_task_when_deps_land() {
        let env = Envelope::default();
        let mut s = Snapshot {
            tasks: vec![
                snap("a", TaskStatus::Running, &[]),
                deferred(snap("n", TaskStatus::Pending, &["a"])),
                deferred(snap("root", TaskStatus::Ready, &[])),
            ],
            generation: 0,
        };
        // a is not done: only the dep-free deferred task expands.
        assert_eq!(reeval(&s, &landed("x"), &env), [expand("root")]);
        s.tasks[0].status = TaskStatus::Done;
        let actions = reeval(&s, &landed("a"), &env);
        assert_eq!(actions, [expand("n"), expand("root")]);
        // Applied: both have child boards, nothing repeats.
        assert!(reeval(&apply(&s, &actions), &landed("a"), &env).is_empty());
    }

    #[test]
    fn reeval_unknown_dep_and_settled_tasks_do_not_expand() {
        let env = Envelope::default();
        let s = Snapshot {
            tasks: vec![
                deferred(snap("ghost-dep", TaskStatus::Pending, &["missing"])),
                deferred(snap("done", TaskStatus::Done, &[])),
                deferred(snap("blocked", TaskStatus::Blocked, &[])),
                deferred(snap("review", TaskStatus::Review, &[])),
            ],
            generation: 0,
        };
        assert!(reeval(&s, &landed("x"), &env).is_empty());
    }

    #[test]
    fn reeval_red_twice_resplits_then_escalates_at_fix_cap() {
        let env = Envelope::default();
        let mut s = Snapshot {
            tasks: vec![snap("t", TaskStatus::Running, &[])],
            generation: 0,
        };
        s.tasks[0].attempts = 1;
        assert!(reeval(&s, &red("t"), &env).is_empty());
        s.tasks[0].attempts = 2;
        assert_eq!(
            reeval(&s, &red("t"), &env),
            [Action::Resplit {
                task: "t".into(),
                reason: "red after 2 attempts".into()
            }]
        );
        s.tasks[0].fix_depth = 3;
        assert_eq!(
            reeval(&s, &red("t"), &env),
            [Action::Escalate {
                task: "t".into(),
                reason: "red after 2 attempts; fix depth 3 is at the cap (3)".into()
            }]
        );
        // A trigger for a task not on the board does nothing.
        assert!(reeval(&s, &red("nope"), &env).is_empty());
    }

    #[test]
    fn reeval_stall_threshold_is_strict() {
        let env = Envelope::default();
        let s = Snapshot {
            tasks: vec![snap("t", TaskStatus::Running, &[])],
            generation: 0,
        };
        let stalled = |minutes| Trigger::Stalled {
            task: "t".into(),
            minutes,
        };
        assert!(reeval(&s, &stalled(90), &env).is_empty());
        assert_eq!(
            reeval(&s, &stalled(91), &env),
            [Action::Resplit {
                task: "t".into(),
                reason: "stalled for 91 minutes".into()
            }]
        );
    }

    #[test]
    fn reeval_other_triggers_carry_no_task_action() {
        let env = Envelope::default();
        let mut t = snap("t", TaskStatus::Running, &[]);
        t.attempts = 5;
        let s = Snapshot {
            tasks: vec![t],
            generation: 0,
        };
        for trig in [
            landed("t"),
            Trigger::Blocked { task: "t".into() },
            Trigger::ProposalAccepted { task: "t".into() },
        ] {
            assert!(reeval(&s, &trig, &env).is_empty(), "{trig:?}");
        }
    }

    #[test]
    fn reeval_generation_cap_only_degrades_and_escalates() {
        let env = Envelope::default();
        let mut t = snap("t", TaskStatus::Running, &[]);
        t.attempts = 2;
        let s = Snapshot {
            tasks: vec![t, deferred(snap("n", TaskStatus::Ready, &[]))],
            generation: 5,
        };
        let actions = reeval(&s, &red("t"), &env);
        assert_eq!(
            actions,
            [
                Action::Escalate {
                    task: "t".into(),
                    reason: "red after 2 attempts; re-evaluation generation 5 is at the cap (5)"
                        .into()
                },
                Action::Degrade {
                    task: "n".into(),
                    reason: "re-evaluation generation 5 is at the cap (5); run as one task".into()
                },
            ]
        );
        // Degrade applied: n is no longer deferred and is not degraded again.
        let after = apply(&s, &actions);
        assert!(
            !reeval(&after, &landed("x"), &env)
                .iter()
                .any(|a| matches!(a, Action::Degrade { .. }))
        );
    }

    #[test]
    fn reeval_added_work_is_capped_per_generation() {
        let env = Envelope {
            max_added_per_generation: 2,
            ..Envelope::default()
        };
        let mut t = snap("t", TaskStatus::Running, &[]);
        t.attempts = 2;
        let s = Snapshot {
            tasks: vec![
                t,
                deferred(snap("n1", TaskStatus::Ready, &[])),
                deferred(snap("n2", TaskStatus::Ready, &[])),
                deferred(snap("n3", TaskStatus::Ready, &[])),
            ],
            generation: 0,
        };
        let actions = reeval(&s, &red("t"), &env);
        assert_eq!(actions.len(), 2);
        assert!(matches!(actions[0], Action::Resplit { .. }));
        assert_eq!(actions[1], expand("n1"));
        // The rest wait for the next generation.
        let next = reeval(&apply(&s, &actions), &landed("x"), &env);
        assert_eq!(next, [expand("n2"), expand("n3")]);
        // With no room at all, a resplit escalates instead.
        let none = Envelope {
            max_added_per_generation: 0,
            ..Envelope::default()
        };
        let actions = reeval(&s, &red("t"), &none);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Escalate { .. }));
    }

    #[test]
    fn reeval_deferred_red_task_gets_one_action() {
        let env = Envelope::default();
        let mut t = deferred(snap("t", TaskStatus::Running, &[]));
        t.attempts = 3;
        let s = Snapshot {
            tasks: vec![t],
            generation: 0,
        };
        let actions = reeval(&s, &red("t"), &env);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Resplit { .. }));
        // With a child board the task's work lives below: no resplit, no expand.
        let mut s2 = s.clone();
        s2.tasks[0].has_child_board = true;
        assert!(reeval(&s2, &red("t"), &env).is_empty());
    }

    #[test]
    fn reeval_actions_serialize_tagged() {
        let v = serde_json::to_value(Action::Resplit {
            task: "t".into(),
            reason: "r".into(),
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"kind": "resplit", "task": "t", "reason": "r"})
        );
        let v = serde_json::to_value(Trigger::ProposalAccepted { task: "t".into() }).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"kind": "proposalAccepted", "task": "t"})
        );
    }

    /// The spec 9 scenario: a deferred node expands, a task red twice resplits, the cap degrades.
    #[test]
    fn reeval_scripted_scenario() {
        let env = Envelope {
            max_generations: 2,
            ..Envelope::default()
        };
        let mut s = Snapshot {
            tasks: vec![
                snap("base", TaskStatus::Done, &[]),
                deferred(snap("node", TaskStatus::Ready, &["base"])),
                snap("flaky", TaskStatus::Running, &[]),
                deferred(snap("late", TaskStatus::Pending, &["flaky"])),
            ],
            generation: 0,
        };
        let a = reeval(&s, &landed("base"), &env);
        assert_eq!(a, [expand("node")]);
        s = apply(&s, &a);
        s.tasks[2].attempts = 2;
        let a = reeval(&s, &red("flaky"), &env);
        assert!(matches!(&a[..], [Action::Resplit { task, .. }] if task == "flaky"));
        s = apply(&s, &a);
        // The replacement lands; generation 2 is the cap, so late degrades.
        s.tasks[2].status = TaskStatus::Done;
        let a = reeval(&s, &landed("flaky"), &env);
        assert!(matches!(&a[..], [Action::Degrade { task, .. }] if task == "late"));
        s = apply(&s, &a);
        assert!(reeval(&s, &landed("flaky"), &env).is_empty());
    }

    fn arb_status() -> impl Strategy<Value = TaskStatus> {
        prop::sample::select(TaskStatus::ALL.to_vec())
    }

    fn arb_snapshot() -> impl Strategy<Value = Snapshot> {
        let task = (
            arb_status(),
            prop::collection::vec(0usize..8, 0..3),
            any::<bool>(),
            0u32..4,
            0u32..5,
            any::<bool>(),
        );
        (prop::collection::vec(task, 0..8), 0u32..7).prop_map(|(raw, generation)| Snapshot {
            tasks: raw
                .into_iter()
                .enumerate()
                .map(
                    |(i, (status, deps, deferred, attempts, fix_depth, child))| TaskSnap {
                        id: format!("t{i}"),
                        status,
                        deps: deps.into_iter().map(|d| format!("t{d}")).collect(),
                        deferred,
                        attempts,
                        fix_depth,
                        has_child_board: child,
                    },
                )
                .collect(),
            generation,
        })
    }

    fn arb_trigger() -> impl Strategy<Value = Trigger> {
        (0usize..9, 0u8..5, 0u32..200).prop_map(|(i, kind, minutes)| {
            let task = format!("t{i}");
            match kind {
                0 => Trigger::Landed { task },
                1 => Trigger::Red { task },
                2 => Trigger::Blocked { task },
                3 => Trigger::Stalled { task, minutes },
                _ => Trigger::ProposalAccepted { task },
            }
        })
    }

    fn arb_envelope() -> impl Strategy<Value = Envelope> {
        (1u32..6, 0u32..4, 0u32..4).prop_map(|(g, f, a)| Envelope {
            max_generations: g,
            max_fix_depth: f,
            max_added_per_generation: a,
        })
    }

    fn target(a: &Action) -> &str {
        match a {
            Action::Expand { task }
            | Action::Resplit { task, .. }
            | Action::Degrade { task, .. }
            | Action::Escalate { task, .. } => task,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 1000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Same snapshot and trigger, same actions, whatever the task order; one action per task;
        /// added work within the envelope; only Degrade/Escalate at the cap.
        #[test]
        fn reeval_prop_deterministic_and_bounded(
            s in arb_snapshot(),
            t in arb_trigger(),
            env in arb_envelope(),
        ) {
            let actions = reeval(&s, &t, &env);
            prop_assert_eq!(&actions, &reeval(&s, &t, &env));
            let mut rev = s.clone();
            rev.tasks.reverse();
            prop_assert_eq!(&actions, &reeval(&rev, &t, &env));

            let mut targets: Vec<&str> = actions.iter().map(target).collect();
            let n = targets.len();
            targets.sort_unstable();
            targets.dedup();
            prop_assert_eq!(targets.len(), n);

            let added = actions
                .iter()
                .filter(|a| matches!(a, Action::Expand { .. } | Action::Resplit { .. }))
                .count();
            prop_assert!(added as u32 <= env.max_added_per_generation);
            if s.generation >= env.max_generations {
                let only_degrade_escalate = actions
                    .iter()
                    .all(|a| matches!(a, Action::Degrade { .. } | Action::Escalate { .. }));
                prop_assert!(only_degrade_escalate, "at the cap: {:?}", actions);
            }
        }

        /// An applied Expand, Degrade or Resplit is not emitted again for the same task.
        #[test]
        fn reeval_prop_applied_actions_not_repeated(
            s in arb_snapshot(),
            t in arb_trigger(),
            env in arb_envelope(),
        ) {
            let first = reeval(&s, &t, &env);
            let mut after = apply(&s, &first);
            after.generation = s.generation;
            let second = reeval(&after, &t, &env);
            for a in &first {
                if !matches!(a, Action::Escalate { .. }) {
                    prop_assert!(
                        !second.iter().any(|b| target(b) == target(a)
                            && !matches!(b, Action::Escalate { .. })),
                        "{:?} repeated in {:?}", a, second
                    );
                }
            }
        }
    }
}

//! The tune loop: numeric knob proposals scored by staged replay and a frozen held-out split,
//! filed as task proposals and never applied; gate, hook and skill targets rejected before
//! scoring; protected test files hashed around the replay; live regressions flagged.

mod gitrepo;

use std::cell::Cell;

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::tune::{Results, TaskResult, live_regressions, run_loop, run_results};
use thrust_board::service::{BoardMode, Service};
use thrust_core::tune::{Candidate, Trial, Weights, split};
use thrust_store::rusqlite::params;
use thrust_store::{OpenMode, Store};

const SEED: &str = "ppr.cochange_weight";

fn cand(knob: &str, target: Option<&str>) -> Candidate {
    Candidate {
        knob: knob.into(),
        target: target.map(str::to_owned),
        from: 0.3,
        to: 0.5,
    }
}

fn trial(score: f64) -> Trial {
    Trial {
        score,
        cost_usd: 1.0,
        minutes: 10.0,
    }
}

/// 40 tasks: the candidate gains `tune_gain(i)` on the tuning part and `held_gain(i)` on the
/// held-out part (`i` counts within each part).
fn results(tune_gain: impl Fn(usize) -> f64, held_gain: impl Fn(usize) -> f64) -> Results {
    let ids: Vec<String> = (0..40).map(|i| format!("t{i}")).collect();
    let (tune, held) = split(&ids, SEED);
    let mut tasks = Vec::new();
    for (i, id) in tune.iter().enumerate() {
        tasks.push(TaskResult {
            id: id.clone(),
            baseline: trial(0.5),
            candidate: trial(0.5 + tune_gain(i)),
        });
    }
    for (i, id) in held.iter().enumerate() {
        tasks.push(TaskResult {
            id: id.clone(),
            baseline: trial(0.5),
            candidate: trial(0.5 + held_gain(i)),
        });
    }
    Results {
        tasks,
        weights: None,
        seed: Some(SEED.into()),
    }
}

struct Env {
    repo: Repo,
    store: Store,
    board: String,
}

fn env() -> Env {
    let repo = Repo::new();
    write(&repo.root, "tests/guard.rs", "#[test]\nfn guard() {}\n");
    commit_all(&repo.root, "tests");
    let mut store = Store::open(&repo.dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let board = {
        let svc = Service::new(&store, false);
        board(
            &svc,
            &repo,
            BoardMode::Shared,
            None,
            &[("a", "src/a/**")],
            None,
        )
    };
    Env { repo, store, board }
}

fn proposals(store: &Store) -> Vec<(String, String)> {
    store
        .read(|c| {
            let mut st =
                c.prepare("SELECT title, status FROM task_proposals ORDER BY created_at")?;
            let rows = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// C1: ahead on the tuning part, not on the held-out split: no proposal. A real winner is filed
/// as a proposal and nothing is applied.
#[test]
fn only_a_held_out_winner_becomes_a_proposal() {
    let e = env();
    let svc = Service::new(&e.store, false);
    // Held-out gains alternate in sign: the interval holds zero.
    let r = results(|_| 0.1, |i| if i % 2 == 0 { 0.2 } else { -0.2 });
    let report = run_results(&e.repo.root, &cand("ppr.cochange_weight", None), &r).unwrap();
    let o = report.outcome.as_ref().unwrap();
    assert!(o.staged.ahead, "{o:?}");
    assert!(o.held_out.is_some());
    assert!(!report.accepted, "{report:?}");
    assert_eq!(svc.tune_file(&e.board, &report).unwrap(), None);
    assert!(proposals(&e.store).is_empty());

    // Behind on the first stage: the held-out split is never replayed.
    let r = results(|_| -0.1, |_| 0.3);
    let report = run_results(&e.repo.root, &cand("ppr.cochange_weight", None), &r).unwrap();
    let o = report.outcome.as_ref().unwrap();
    assert_eq!((o.staged.stages, o.staged.used), (1, 3));
    assert!(o.held_out.is_none() && !report.accepted);

    // A consistent gain on both parts: filed, not applied.
    let r = results(|_| 0.1, |i| 0.1 + (i % 3) as f64 * 0.01);
    let report = run_results(&e.repo.root, &cand("ppr.cochange_weight", None), &r).unwrap();
    assert!(report.accepted, "{report:?}");
    let p = svc.tune_file(&e.board, &report).unwrap().expect("filed");
    assert_eq!(
        p.title.as_deref(),
        Some("Tune ppr.cochange_weight: 0.3 -> 0.5")
    );
    assert_eq!(
        p.write_scope.as_deref(),
        Some(&["crates/thrust-core/src/archmap/rank.rs".to_owned()][..])
    );
    assert!(p.reason.contains("held-out: n="), "{}", p.reason);
    assert_eq!(proposals(&e.store).len(), 1);
    assert_eq!(proposals(&e.store)[0].1, "proposed");
    assert!(!e.repo.root.join(".thrust/tuning.json").exists());
}

/// C2: a gate, hook or skill target is rejected before anything is replayed.
#[test]
fn gate_hook_and_skill_targets_are_rejected_before_scoring() {
    let e = env();
    let ids: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
    for c in [
        cand("gate.t2_strikes", None),
        cand("hooks.timeout_ms", None),
        cand("skills.board.size", None),
        cand("ppr.damping", Some("crates/thrust/src/gate/rules.rs")),
        cand(
            "ppr.damping",
            Some("plugins/thrust-board/skills/board/SKILL.md"),
        ),
    ] {
        let calls = Cell::new(0);
        let report = run_loop(
            &e.repo.root,
            &c,
            &ids,
            SEED,
            &Weights::default(),
            &mut |_| {
                calls.set(calls.get() + 1);
                Some((trial(0.5), trial(0.9)))
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 0, "{c:?} was scored");
        assert!(report.outcome.is_none());
        assert!(
            report
                .rejected
                .as_deref()
                .unwrap()
                .contains("never a tune target"),
            "{report:?}"
        );
        assert!(!report.accepted);
    }
    // A knob that is not numeric-tunable is rejected too.
    let report = run_loop(
        &e.repo.root,
        &cand("merge.approval", None),
        &ids,
        SEED,
        &Weights::default(),
        &mut |_| panic!("scored"),
    )
    .unwrap();
    assert!(report.rejected.is_some());
}

/// A replay that changes a protected test file counts for nothing.
#[test]
fn a_replay_that_touches_protected_tests_is_not_accepted() {
    let e = env();
    let r = results(|_| 0.1, |_| 0.1);
    let by: std::collections::BTreeMap<String, (Trial, Trial)> = r
        .tasks
        .iter()
        .map(|t| (t.id.clone(), (t.baseline, t.candidate)))
        .collect();
    let ids: Vec<String> = r.tasks.iter().map(|t| t.id.clone()).collect();
    let root = e.repo.root.clone();
    let report = run_loop(
        &root,
        &cand("ppr.cochange_weight", None),
        &ids,
        SEED,
        &Weights::default(),
        &mut |id| {
            write(
                &root,
                "tests/guard.rs",
                "#[test]\nfn guard() { assert!(true) }\n",
            );
            by.get(id).copied()
        },
    )
    .unwrap();
    assert!(report.outcome.as_ref().unwrap().accepted);
    assert_eq!(report.protected_changed, ["tests/guard.rs"]);
    assert!(!report.accepted);
}

/// An accepted change after which tasks land less often is flagged.
#[test]
fn a_live_regression_of_an_accepted_change_is_flagged() {
    let e = env();
    let svc = Service::new(&e.store, false);
    let key = e.repo.id().key;
    e.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO events (board_id, seq, at, type, data_json)
                 VALUES (?1, 1000, '2026-06-01T00:00:00.000Z', 'tune.changed',
                         '{\"param\":\"preflight.session_cap_min\",\"from\":133.3,\"to\":90}')",
                [&e.board],
            )?;
            for i in 0..12 {
                let (at, outcome) = if i < 6 {
                    ("2026-05-01T00:00:00.000Z", "landed")
                } else {
                    (
                        "2026-07-01T00:00:00.000Z",
                        if i < 8 { "landed" } else { "failed" },
                    )
                };
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, at)
                     VALUES (?1, ?2, ?1, ?3, 1, ?4)",
                    params![format!("x{i}"), e.board, outcome, at],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let r = live_regressions(&svc, &key).unwrap();
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].param, "preflight.session_cap_min");
    assert_eq!(r[0].before, (6, 1.0));
    assert_eq!(r[0].after.0, 6);
    assert!(r[0].regressed);
}

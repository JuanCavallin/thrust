//! Calibration loops: the per-repo tier router and the token, context and startup calibration
//! per task shape. Both stay inactive (suggest and predict nothing) below their sample
//! thresholds.

mod common;

use common::*;
use serde_json::json;
use thrust_board::service::activity::{CTX_BINS_KEY, MODEL_KEY};
use thrust_board::service::calibrate::{
    MIN_TOKEN_SAMPLES, RepoFacts, RouteOpts, RouteTuning, route_out, tier_advice,
};
use thrust_board::service::reeval::regulate::{measured_knee, measured_knee_by_model};
use thrust_core::plan::PlannedTask;
use thrust_core::reeval::knee::KNEE_BIN_TOKENS;
use thrust_core::router::MIN_SIMILAR;
use thrust_core::sim::estimate::Priors;
use thrust_store::rusqlite;

const REPO: &str = "repo";

fn shaped(key: &str, tier: &str, effort: Option<&str>) -> PlannedTask {
    let mut t = planned_in(key, &[], "core");
    t.write_scope = vec!["crates/core/src/a.rs".into(), "crates/core/src/b.rs".into()];
    t.extra.insert("tier".into(), json!(tier));
    if let Some(e) = effort {
        t.extra.insert("effort".into(), json!(e));
    }
    t.extra
        .insert("estimate".into(), json!({"low": 5, "mode": 10, "high": 20}));
    t
}

/// Marks a task done with an outcome (landed with `attempts`, or failed) and one finished
/// headless session of 20 minutes, `tokens` and `peak` context, whose first step came 2
/// minutes in.
fn finish(f: &Fixture, board: &str, key: &str, attempts: u32, tokens: i64, peak: i64) {
    let t = task_by_key(&f.svc(), board, key);
    force_status(&f.store, &t.id, "done");
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('run-' || ?1, ?1, 1, '2026-01-01T00:00:00.000Z', 2)",
                [board],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at,
                   tokens_in, tokens_out, peak_ctx_tokens)
                 VALUES ('s-' || ?1, 'run-' || ?2, ?1, 'wt', '2026-01-01T00:00:00.000Z',
                   '2026-01-01T00:20:00.000Z', ?3, 0, ?4)",
                rusqlite::params![t.id, board, tokens, peak],
            )?;
            tx.execute(
                "INSERT INTO run_steps (session_id, at, tool, summary)
                 VALUES ('s-' || ?1, '2026-01-01T00:02:00.000Z', 'Read', 'x')",
                [&t.id],
            )?;
            tx.execute(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T01:00:00.000Z')",
                rusqlite::params![
                    t.id,
                    board,
                    key,
                    if attempts > 0 { "landed" } else { "failed" },
                    attempts.max(1)
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn router_suggests_a_cheaper_tier_once_it_has_the_data_and_not_before() {
    let f = setup();
    // Five frontier tasks and five cheap tasks of one shape: cheap lands first try 4 of 5.
    let mut tasks: Vec<PlannedTask> = (0..5)
        .map(|i| shaped(&format!("f{i}"), "frontier", None))
        .collect();
    tasks.extend((0..5).map(|i| shaped(&format!("c{i}"), "cheap", Some("high"))));
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..5 {
        finish(&f, &board, &format!("f{i}"), 1, 1000, 50_000);
    }
    for i in 0..4 {
        finish(&f, &board, &format!("c{i}"), 1, 1000, 50_000);
    }

    let new = plan(vec![shaped("next", "frontier", None)], None);
    // Four cheap samples: the router keeps the plan's tier.
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.len(), 9);
    let advice = tier_advice(&new, &history);
    assert!(advice.is_empty(), "{advice:?}");

    // The fifth cheap task needed a second gate attempt: 4/5 = 80% still qualifies.
    finish(&f, &board, "c4", 2, 1000, 50_000);
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.iter().filter(|p| p.first_try).count(), 9);
    let advice = tier_advice(&new, &history);
    assert_eq!(advice.len(), 1, "{advice:?}");
    let s = &advice[0].suggestion;
    assert_eq!(
        (s.tier.as_str(), s.effort.as_deref()),
        ("cheap", Some("high"))
    );
    assert_eq!((s.samples, s.similar), (MIN_SIMILAR, 10));
    assert_eq!(advice[0].plan_tier.as_deref(), Some("frontier"));

    // A plan that already asks for the suggestion gets no advice; another repo gets none.
    let same = plan(vec![shaped("next", "cheap", Some("high"))], None);
    assert!(tier_advice(&same, &history).is_empty());
    assert!(f.svc().tier_history("other").unwrap().is_empty());
}

#[test]
fn the_router_judges_a_tier_per_model_once_sessions_record_them() {
    let f = setup();
    // `cheap` was pointed at another model halfway: the old one needed a second attempt every
    // time, the new one lands first try. Pooled that is 5 of 10, under the router's 80 percent.
    let mut tasks: Vec<PlannedTask> = (0..5)
        .map(|i| shaped(&format!("o{i}"), "cheap", Some("high")))
        .collect();
    tasks.extend((0..5).map(|i| shaped(&format!("n{i}"), "cheap", Some("high"))));
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..5 {
        finish(&f, &board, &format!("o{i}"), 2, 1000, 50_000);
        finish(&f, &board, &format!("n{i}"), 1, 1000, 50_000);
    }
    let new = plan(vec![shaped("next", "frontier", None)], None);

    // No session recorded a model: the history is as it always was.
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.len(), 10);
    assert!(history.iter().all(|p| p.model.is_none()));
    assert!(tier_advice(&new, &history).is_empty());

    for i in 0..5 {
        ran_on(&f, &board, &format!("o{i}"), "m-old");
        ran_on(&f, &board, &format!("n{i}"), "m-new");
    }
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.iter().filter(|p| p.model.is_some()).count(), 10);
    let advice = tier_advice(&new, &history);
    assert_eq!(advice.len(), 1, "{advice:?}");
    let s = &advice[0].suggestion;
    assert_eq!(
        (s.tier.as_str(), s.effort.as_deref(), s.model.as_deref()),
        ("cheap", Some("high"), Some("m-new"))
    );
    assert_eq!((s.samples, s.similar), (5, 10));
    let json = serde_json::to_value(&advice[0]).unwrap();
    assert_eq!(json["suggestion"]["model"], "m-new");
}

#[test]
fn knees_are_measured_per_model_from_the_sessions_that_recorded_one() {
    let f = setup();
    let ours = |c: &thrust_store::Conn| {
        (
            measured_knee(c).unwrap(),
            measured_knee_by_model(c).unwrap(),
        )
    };
    // 60 sessions: waste rises from bin 2 on the first half, from bin 4 on the second.
    let board = record_sessions(&f, 60, |b| if b < 2 { 1 } else { 4 });
    for i in 30..60 {
        set_bins(&f, &board, &format!("h{i}"), |b| if b < 4 { 1 } else { 4 });
    }
    let (global, by_model) = f.store.read(|c| Ok(ours(c))).unwrap();
    assert!(global.is_some());
    assert!(by_model.is_empty(), "no model recorded: nothing per model");

    for i in 0..60 {
        let m = if i < 30 { "m-a" } else { "m-b" };
        ran_on(&f, &board, &format!("h{i}"), m);
    }
    let (after, by_model) = f.store.read(|c| Ok(ours(c))).unwrap();
    assert_eq!(after, global, "the global knee does not move");
    assert_eq!(
        by_model,
        std::collections::BTreeMap::from([
            ("m-a".to_owned(), 2 * KNEE_BIN_TOKENS),
            ("m-b".to_owned(), 4 * KNEE_BIN_TOKENS)
        ])
    );

    // A model needs 30 sessions of its own: with 29 it falls back to the global knee.
    ran_on(&f, &board, "h0", "m-c");
    let (_, by_model) = f.store.read(|c| Ok(ours(c))).unwrap();
    assert_eq!(
        by_model.keys().map(String::as_str).collect::<Vec<_>>(),
        ["m-b"]
    );
}

#[test]
fn token_calibration_predicts_per_shape_only_with_enough_samples() {
    let f = setup();
    let tasks: Vec<PlannedTask> = (0..MIN_TOKEN_SAMPLES)
        .map(|i| shaped(&format!("t{i}"), "standard", None))
        .collect();
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..MIN_TOKEN_SAMPLES - 1 {
        finish(
            &f,
            &board,
            &format!("t{i}"),
            1,
            1000 * (i as i64 + 1),
            40_000,
        );
    }
    let new = plan(vec![shaped("next", "standard", None)], None);
    let cal = f.svc().token_calibration(REPO).unwrap();
    assert!(cal.shapes.is_empty(), "{cal:?}");
    assert!(cal.predicted_tokens(&new).is_empty());
    assert!(cal.predicted_ctx(&new).is_empty());

    finish(
        &f,
        &board,
        &format!("t{}", MIN_TOKEN_SAMPLES - 1),
        1,
        9000,
        60_000,
    );
    let cal = f.svc().token_calibration(REPO).unwrap();
    assert_eq!(cal.shapes.len(), 1, "{cal:?}");
    let c = cal.shapes.values().next().unwrap();
    assert_eq!(c.samples, MIN_TOKEN_SAMPLES);
    // Tokens 1000, 2000, 3000, 4000, 9000: median 3000.
    assert_eq!(c.tokens, 3000);
    assert_eq!(c.peak_ctx, Some(40_000));
    assert!((c.startup_min.unwrap() - 2.0).abs() < 1e-6, "{c:?}");
    // 20 measured minutes against a 10-minute estimate.
    assert!((c.estimate_ratio.unwrap() - 2.0).abs() < 1e-6, "{c:?}");
    assert_eq!(c.estimate_samples, MIN_TOKEN_SAMPLES);
    assert_eq!(cal.predicted_tokens(&new)["next"], 3000);
    assert_eq!(cal.predicted_ctx(&new)["next"], 40_000);

    // A task of another shape predicts nothing.
    let mut other = planned_in("web", &[], "web");
    other.write_scope = vec!["web/app.ts".into()];
    assert!(cal.predicted_tokens(&plan(vec![other], None)).is_empty());
}

/// Records `key`'s session as having `turns` turns in each of the first 7 context bins, wasting
/// `waste(bin)` of them (replacing what it recorded before).
fn set_bins(f: &Fixture, board: &str, key: &str, waste: impl Fn(u64) -> u32) {
    let id = task_by_key(&f.svc(), board, key).id;
    let bins: Vec<_> = (0..7u64)
        .map(|b| json!({"lo": b * KNEE_BIN_TOKENS, "turns": 10, "wasted": waste(b)}))
        .collect();
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                rusqlite::params![format!("{CTX_BINS_KEY}s-{id}"), json!(bins).to_string()],
            )?;
            Ok(())
        })
        .unwrap();
}

/// Records that `key`'s session ran on `model`.
fn ran_on(f: &Fixture, board: &str, key: &str, model: &str) {
    let id = task_by_key(&f.svc(), board, key).id;
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                rusqlite::params![format!("{MODEL_KEY}s-{id}"), model],
            )?;
            Ok(())
        })
        .unwrap();
}

/// `n` finished tasks of one shape, each with a recorded session of `turns` turns in each of
/// the first 7 context bins, wasting `waste(bin)` of them, and a 100k peak context.
fn record_sessions(f: &Fixture, n: usize, waste: impl Fn(u64) -> u32) -> String {
    let tasks: Vec<PlannedTask> = (0..n)
        .map(|i| shaped(&format!("h{i}"), "standard", None))
        .collect();
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..n {
        let key = format!("h{i}");
        finish(f, &board, &key, 1, 1000, 100_000);
        set_bins(f, &board, &key, &waste);
    }
    board
}

fn independent_shaped(n: usize) -> thrust_core::plan::PlanFile {
    plan(
        (0..n)
            .map(|i| {
                let mut t = shaped(&format!("n{i}"), "standard", None);
                t.write_scope = vec![
                    format!("crates/core/src/n{i}_a.rs"),
                    format!("crates/core/src/n{i}_b.rs"),
                ];
                t
            })
            .collect(),
        None,
    )
}

#[test]
fn route_tuning_has_a_failure_curve_only_once_sessions_give_a_knee() {
    let f = setup();
    let new = independent_shaped(6);
    let root = f.dir.path();

    // No history: today's route, the same bytes with the default tuning and the computed one.
    let t = f.svc().route_tuning(root, REPO, &new).unwrap();
    assert_eq!(t, RouteTuning::default());

    // Waste rises from the fourth bin: 1 in 10 early, then 2, 3, 4, 5.
    record_sessions(&f, 29, |b| if b < 3 { 1 } else { b as u32 - 1 });
    assert_eq!(
        f.svc().rot_curve(REPO).unwrap(),
        None,
        "29 sessions: no knee"
    );
    assert_eq!(f.svc().route_tuning(root, REPO, &new).unwrap(), t);
    assert_eq!(f.svc().rot_curve("other").unwrap(), None);
}

#[test]
fn a_recorded_curve_makes_the_route_pay_for_long_contexts() {
    let f = setup();
    record_sessions(&f, 30, |b| if b < 3 { 1 } else { b as u32 - 1 });
    let new = independent_shaped(6);
    let t = f.svc().route_tuning(f.dir.path(), REPO, &new).unwrap();
    let curve = t.rot.expect("30 sessions with a rising waste rate");
    assert_eq!(curve.knee_tokens, 3 * KNEE_BIN_TOKENS);
    assert!(curve.per_10k > 0.0);
    // Each task is predicted from the finished tasks of its shape: a 100k peak.
    assert_eq!(t.ctx_tokens.len(), 6);
    assert!(t.ctx_tokens.values().all(|&c| c == 100_000));

    let go = |tuning: &RouteTuning| {
        route_out(
            &new,
            &RepoFacts::default(),
            &Priors::default(),
            RouteOpts {
                max_workers: 3,
                ..RouteOpts::default()
            },
            tuning,
            false,
        )
        .unwrap()
    };
    let plain = go(&RouteTuning::default());
    let rotted = go(&t);
    let rep = rotted.report.context_rot.clone().expect("reported");
    assert_eq!(rep.tasks.len(), 6);
    assert_eq!(plain.report.context_rot, None);
    assert!(
        rotted.report.boards[0].p50 > plain.report.boards[0].p50
            && rotted.report.single.p50 > plain.report.single.p50
    );
    // Without a curve nothing else differs, and the JSON has no trace of one.
    let json = serde_json::to_value(&plain).unwrap();
    assert!(json.get("context_rot").is_none() && json.get("tuned").is_none());
    assert!(
        serde_json::to_value(&rotted)
            .unwrap()
            .get("context_rot")
            .is_some()
    );
}

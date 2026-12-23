//! The restart policy on the fake `claude` (no model): a session whose context reaches the knee
//! is wound down with reason `context_knee` and its task restarts in place from the handoff;
//! without a knee or without `THRUST_CONTINUATION` nothing restarts early; a task restarted twice
//! with half its criteria unmet is escalated to the planner (a recommendation only).

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use gitrepo::*;
use serde_json::{Value, json};
use thrust_board::clock;
use thrust_board::proc::MemInfo;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::spawn::SessionConfig;
use thrust_board::runner::{Machine, RESTARTED, RUN_SENDER, RunOptions, run};
use thrust_board::service::calibrate::tuning::save;
use thrust_board::service::reeval::regulate::set_knee_tokens;
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::continuation::reason;
use thrust_core::plan::{Criterion, PlanFile};
use thrust_core::reeval::path::{ESCALATE_UNMET, Path as Way};
use thrust_core::state::TaskStatus;
use thrust_core::tuning::{Evidence, Registry, Source, registry_v1};
use thrust_store::rusqlite::params;
use thrust_store::{EventType, OpenMode, Store};

const GIB: u64 = 1 << 30;

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new(criteria: bool) -> Env {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let mut task = task_planned("a", "src/**");
        if criteria {
            task.criteria = Some(
                ["c1", "c2"]
                    .iter()
                    .map(|id| Criterion {
                        id: (*id).into(),
                        text: format!("{id} holds"),
                        test: Some(format!("cargo test {id}")),
                        manual: None,
                    })
                    .collect(),
            );
        }
        let plan = PlanFile {
            request: None,
            verify: Some(vec!["git".into(), "--version".into()]),
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![task],
        };
        let board = {
            let svc = Service::new(&store, repo.id().fold_case);
            let id = svc
                .create_board(
                    &repo.id(),
                    &plan,
                    Some("B"),
                    "plan.json",
                    BoardMode::Worktree,
                    Some("main"),
                    Some("planner"),
                )
                .unwrap()
                .board
                .id;
            svc.start(&id).unwrap();
            id
        };
        Env {
            repo,
            db,
            store,
            board,
        }
    }

    fn svc(&self) -> Service<'_> {
        Service::new(&self.store, self.repo.id().fold_case)
    }

    fn task(&self) -> Task {
        self.svc()
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    fn knee(&self, tokens: Option<u64>) {
        self.store
            .write(|tx| Ok(set_knee_tokens(tx, tokens)?))
            .unwrap();
    }

    /// An in-process run of `script` with the regulation tick every 200 ms.
    fn run(&self, script: &str, continuation: bool) -> Vec<String> {
        let path = self.path("script.txt");
        std::fs::write(&path, script).unwrap();
        let session = SessionConfig {
            claude: fake_claude::fake_claude().into(),
            thrust: PathBuf::from(env!("CARGO_BIN_EXE_thrust")),
            db: self.db.clone(),
            turn_cap: None,
            timeout: Duration::from_secs(60),
            env: vec![("FAKE_CLAUDE_SCRIPT".into(), path.into())],
        };
        let mut o = RunOptions::new(self.board.clone(), session, self.repo.root.clone());
        o.connected = |_, _| false;
        o.workers = Workers::Fixed(1);
        // The host's free disk is nobody's business here.
        o.disk = thrust_board::proc::DiskGuard::off();
        let free = Arc::new(AtomicU64::new(12 * GIB));
        o.machine = Machine {
            memory: Arc::new(move || {
                Some(MemInfo {
                    available: free.load(std::sync::atomic::Ordering::SeqCst),
                    total: 16 * GIB,
                })
            }),
            cpus: 8,
        };
        // Every loop turn: an ended session is decided before its task is launched again.
        o.unblock_every = Duration::ZERO;
        o.continuation = continuation;
        let mut lines = Vec::new();
        let mut log = |l: &str| lines.push(l.to_owned());
        run(&self.store, self.repo.id().fold_case, o, &mut log).unwrap();
        lines
    }

    fn outcomes(&self) -> Vec<String> {
        self.store
            .read(|c| {
                let mut st =
                    c.prepare("SELECT outcome FROM run_sessions ORDER BY started_at, rowid")?;
                let rows = st
                    .query_map([], |r| r.get::<_, Option<String>>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect()
    }

    fn restarts(&self) -> Vec<Value> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT data_json FROM events WHERE type = 'session.restart' ORDER BY seq",
                )?;
                let rows = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(|s| serde_json::from_str(&s).unwrap())
            .collect()
    }

    fn runner_messages(&self) -> Vec<String> {
        self.store
            .read(|c| {
                let mut st = c.prepare("SELECT body FROM messages WHERE from_session = ?1")?;
                let rows = st
                    .query_map([RUN_SENDER], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// The first session reaches 60k tokens of context, commits, leaves a file behind and idles
/// until the runner acts, then ends without `task done`; the next one records its prompt and
/// finishes the task.
fn long_then_short(env: &Env) -> String {
    let m = |n: &str| slash(&env.path(n));
    format!(
        "init\nfirst {} ctx 60000\nfirst {} commit src\nfirst {} stdin src/leftover.txt\n\
         first {} sleep 2500\nfirst {} result\nstdin {}\nedit src/leftover.txt resolved\n\
         commit src\ndone\nresult\n",
        m("m1"),
        m("m2"),
        m("m3"),
        m("m4"),
        m("m5"),
        m("prompt2.txt"),
    )
}

#[test]
fn the_knee_winds_the_session_down_and_restarts_it_from_its_handoff() {
    let env = Env::new(false);
    env.knee(Some(50_000));
    let log = env.run(&long_then_short(&env), true).join("\n");
    assert_eq!(env.outcomes(), [RESTARTED, "done"], "{log}");
    assert_eq!(env.task().status, TaskStatus::Done, "{log}");
    let ev = env.restarts();
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["source"], "knee");
    assert_eq!(ev[0]["reason"], reason::CONTEXT_KNEE);
    assert_eq!(ev[0]["path"], json!({"kind": "restart"}));
    assert_eq!(ev[0]["contextTokens"], 60_000);
    assert_eq!(ev[0]["kneeTokens"], 50_000);
    // The runner's own wind-down message, with the reason.
    let msgs = env.runner_messages();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(msgs[0].contains(reason::CONTEXT_KNEE), "{}", msgs[0]);
    assert!(msgs[0].contains("handoff.md"), "{}", msgs[0]);
    // The second session starts from the first one's checkpoint.
    let prompt = std::fs::read_to_string(env.path("prompt2.txt")).unwrap();
    assert!(prompt.contains("Previous attempt"), "{prompt}");
    assert!(prompt.contains(RESTARTED), "{prompt}");
}

/// Writes `.thrust/tuning.json` in the repo with the given active knees: the global
/// `restart.knee_tokens` and per-model `restart.knee_tokens.<model>` ones (`active` false: promoted
/// on too few pairs, so not in force).
fn registry(env: &Env, global: Option<u64>, models: &[(&str, u64, bool)]) {
    let mut r = Registry::default();
    let mut put = |name: String, value: u64, active: bool| {
        let mut p = registry_v1().param(&name).unwrap();
        p.value = json!(value);
        p.source = Source::Measured;
        p.evidence = Some(Evidence {
            kind: "paired".into(),
            n: if active { p.min_samples } else { 1 },
            interval: (0.1, 0.2),
            manifest_hash: "h".into(),
        });
        p.active = active;
        r.params.insert(name, p);
    };
    if let Some(g) = global {
        put("restart.knee_tokens".into(), g, true);
    }
    for (m, k, active) in models {
        put(format!("restart.knee_tokens.{m}"), *k, *active);
    }
    save(&env.repo.root, &r).unwrap();
    // The runner merges into a clean checkout: the registry is committed, as a repo's would be.
    commit_all(&env.repo.root, "tuning registry");
}

/// The `session.restart` events' `(kneeTokens, model)` after a run on `long_then_short`, whose
/// first session reports the model `fake-model` and reaches 60k tokens of context.
fn knees_after_run(env: &Env) -> (Vec<String>, Vec<(Value, Value)>) {
    let log = env.run(&long_then_short(env), true).join("\n");
    assert_eq!(env.task().status, TaskStatus::Done, "{log}");
    let ev = env
        .restarts()
        .into_iter()
        .map(|e| (e["kneeTokens"].clone(), e["model"].clone()))
        .collect();
    (env.outcomes(), ev)
}

#[test]
fn a_models_own_knee_restarts_its_session() {
    let env = Env::new(false);
    registry(&env, None, &[("fake-model", 50_000, true)]);
    let (outcomes, ev) = knees_after_run(&env);
    assert_eq!(outcomes, [RESTARTED, "done"]);
    assert_eq!(ev, [(json!(50_000), json!("fake-model"))]);
}

#[test]
fn a_models_knee_wins_over_the_global_one_and_other_models_fall_back_to_it() {
    // The global knee alone would restart at 40k; this model's own is 80k: the session at 60k
    // is not wound down. (It ends without landing its task, which is decided and recorded, at
    // the knee in force: the model's.)
    let env = Env::new(false);
    registry(&env, Some(40_000), &[("fake-model", 80_000, true)]);
    let (outcomes, ev) = knees_after_run(&env);
    assert_eq!(outcomes, ["NOT_DONE", "done"]);
    assert_eq!(ev, [(json!(80_000), json!("fake-model"))]);

    // Another model's knee does not apply to this one: it keeps the global knee.
    let env = Env::new(false);
    registry(&env, Some(40_000), &[("other-model", 80_000, true)]);
    let (outcomes, ev) = knees_after_run(&env);
    assert_eq!(outcomes, [RESTARTED, "done"]);
    assert_eq!(ev, [(json!(40_000), json!("fake-model"))]);
}

#[test]
fn another_models_knee_or_an_inactive_one_restarts_nothing() {
    // Only some other model has a knee, and there is no global one.
    let env = Env::new(false);
    registry(&env, None, &[("other-model", 50_000, true)]);
    let (outcomes, ev) = knees_after_run(&env);
    assert_eq!(outcomes, ["NOT_DONE", "done"]);
    assert!(ev.is_empty(), "{ev:?}");

    // This model's knee was promoted on too few pairs: not in force.
    let env = Env::new(false);
    registry(&env, None, &[("fake-model", 50_000, false)]);
    let (outcomes, ev) = knees_after_run(&env);
    assert_eq!(outcomes, ["NOT_DONE", "done"]);
    assert!(ev.is_empty(), "{ev:?}");
}

/// A running task with a session `s3` at 90k tokens of context on `model` (none: unrecorded).
fn staged<'a>(env: &'a Env, model: Option<&str>) -> Service<'a> {
    let svc = env.svc();
    let a = env.task();
    let (_, wt) = svc.start_task(&a.id, "s3", None, &env.repo.root).unwrap();
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', ?1, 0, '2026-01-01T00:00:00.000Z', 1)",
                [&env.board],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                   ctx_series_json)
                 VALUES ('s3', 'r1', ?1, 0, ?2, ?3, '[1000,90000]')",
                params![
                    a.id,
                    wt.path.display().to_string(),
                    clock::iso(jiff::Timestamp::now())
                ],
            )?;
            if let Some(m) = model {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES ('activity.model:s3', ?1)",
                    [m],
                )?;
            }
            Ok(())
        })
        .unwrap();
    svc
}

fn knee_of(svc: &Service<'_>, env: &Env) -> Option<Value> {
    let out = svc.restart_tick(&env.board, true).unwrap();
    assert!(out.len() <= 1, "{out:?}");
    let ev = env.restarts();
    out.first().map(|_| ev[0].clone())
}

#[test]
fn the_tick_picks_each_sessions_knee_by_its_recorded_model() {
    // Its model's knee (80k) is under the 90k context: decided, with the model on the event.
    let env = Env::new(false);
    let svc = staged(&env, Some("m-a"));
    registry(
        &env,
        Some(100_000),
        &[("m-a", 80_000, true), ("m-b", 10_000, true)],
    );
    let ev = knee_of(&svc, &env).expect("m-a's own knee is reached");
    assert_eq!(
        (ev["kneeTokens"].clone(), ev["model"].clone()),
        (json!(80_000), json!("m-a"))
    );

    // The global knee (100k) is not reached and this model has none: left alone, and not
    // marked decided, so a later knee still applies.
    let env = Env::new(false);
    let svc = staged(&env, Some("m-c"));
    registry(&env, Some(100_000), &[("m-a", 80_000, true)]);
    assert_eq!(knee_of(&svc, &env), None);
    registry(&env, Some(70_000), &[("m-a", 80_000, true)]);
    let ev = knee_of(&svc, &env).expect("the global knee, now reached");
    assert_eq!(
        (ev["kneeTokens"].clone(), ev["model"].clone()),
        (json!(70_000), json!("m-c"))
    );

    // A session with no recorded model gets the global knee only: no model on the event.
    let env = Env::new(false);
    let svc = staged(&env, None);
    registry(&env, None, &[("m-a", 10_000, true)]);
    assert_eq!(
        knee_of(&svc, &env),
        None,
        "per-model knees alone never match it"
    );
    registry(&env, Some(80_000), &[("m-a", 10_000, true)]);
    let ev = knee_of(&svc, &env).unwrap();
    assert_eq!(ev["kneeTokens"], 80_000);
    assert!(ev.get("model").is_none(), "{ev}");

    // The `meta` knee is an explicit pin and wins over every registry value.
    let env = Env::new(false);
    let svc = staged(&env, Some("m-a"));
    registry(&env, Some(100_000), &[("m-a", 100_000, true)]);
    env.knee(Some(60_000));
    let ev = knee_of(&svc, &env).unwrap();
    assert_eq!(ev["kneeTokens"], 60_000);
}

#[test]
fn no_knee_never_restarts_early() {
    let env = Env::new(false);
    let log = env.run(&long_then_short(&env), true).join("\n");
    // The first session is a plain not-done session; nothing was decided or wound down.
    assert_eq!(env.outcomes(), ["NOT_DONE", "done"], "{log}");
    assert!(env.restarts().is_empty());
    assert!(env.runner_messages().is_empty());
}

#[test]
fn without_the_flag_a_knee_changes_nothing() {
    let env = Env::new(false);
    env.knee(Some(50_000));
    let log = env.run(&long_then_short(&env), false).join("\n");
    assert_eq!(env.outcomes(), ["NOT_DONE", "done"], "{log}");
    assert!(env.restarts().is_empty());
}

#[test]
fn twice_restarted_with_half_unmet_escalates_to_the_planner() {
    let env = Env::new(true);
    let svc = env.svc();
    let a = env.task();
    let (_, wt) = svc.start_task(&a.id, "s3", None, &env.repo.root).unwrap();
    env.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('r1', ?1, 0, '2026-01-01T00:00:00.000Z', 1)",
                [&env.board],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                   ctx_series_json)
                 VALUES ('s3', 'r1', ?1, 0, ?2, ?3, '[1000,90000]')",
                params![
                    a.id,
                    wt.path.display().to_string(),
                    clock::iso(jiff::Timestamp::now())
                ],
            )?;
            for s in ["s1", "s2"] {
                tx.append_event(
                    &env.board,
                    EventType::SessionRestart,
                    Some(&a.id),
                    Some(s),
                    json!({"source": "knee", "path": {"kind": "restart"}}),
                )?;
            }
            Ok(())
        })
        .unwrap();
    // One criterion shown met: one of two unmet is half.
    svc.record_evidence(&a.id, "s3", "test", true, json!({"cmd": "cargo test c2"}))
        .unwrap();

    // Off, or with no knee: nothing.
    assert!(svc.restart_tick(&env.board, false).unwrap().is_empty());
    assert!(svc.restart_tick(&env.board, true).unwrap().is_empty());

    env.knee(Some(80_000));
    let out = svc.restart_tick(&env.board, true).unwrap();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0].decision.reason, ESCALATE_UNMET);
    assert_eq!(
        out[0].decision.path,
        Way::Escalate {
            unmet: vec!["c1".into()]
        }
    );
    assert!(
        !out[0].wound_down,
        "a recommendation: the session keeps going"
    );
    let inbox = svc.inbox("planner", &env.board).unwrap();
    assert!(
        inbox
            .iter()
            .any(|m| m.body.contains("c1") && m.body.contains("recommendation")),
        "{inbox:?}"
    );
    assert_eq!(
        env.task().status,
        TaskStatus::Running,
        "the board is not changed"
    );
    assert!(env.runner_messages().is_empty());
    // Decided once.
    assert!(svc.restart_tick(&env.board, true).unwrap().is_empty());
}

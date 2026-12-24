//! Execution modes (`thrust run --mode`, `run.mode` in `.thrust/settings.json`): a preset over
//! the worker count and the continuation decisions that fills only what the person did not set,
//! and is `default` when none is named. Runs the real binary with the fake `claude`.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use serde_json::Value;
use thrust_board::clock::{self, iso};
use thrust_board::runner::recover::CONTINUATION_ENV;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite::params;
use thrust_store::{OpenMode, Store};

const GIB: u64 = 1 << 30;
const WORK: &str = "commit src\n";
const QUICK: &str = "init\ncommit src\ndone\nresult\n";

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    /// A worktree board on `tasks`; `settings` is committed as `.thrust/settings.json` first.
    fn new(tasks: &[(&str, &str)], settings: Option<&str>) -> Env {
        let repo = Repo::new();
        if let Some(s) = settings {
            write(&repo.root, ".thrust/settings.json", s);
            commit_all(&repo.root, "settings");
        }
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        clock::install(&mut store);
        let board = {
            let svc = Service::new(&store, repo.id().fold_case);
            gitrepo::board(
                &svc,
                &repo,
                BoardMode::Worktree,
                Some("main"),
                tasks,
                Some(&["git", "--version"]),
            )
        };
        Env {
            repo,
            db,
            store,
            board,
        }
    }

    fn one(settings: Option<&str>) -> Env {
        Env::new(&[("a", "src/a/**")], settings)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    fn p(&self, name: &str) -> String {
        self.path(name).display().to_string().replace('\\', "/")
    }

    fn status(&self, key: &str) -> TaskStatus {
        let svc = Service::new(&self.store, self.repo.id().fold_case);
        svc.show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == key)
            .unwrap()
            .status
    }

    /// `thrust run --board <id> <args>` with `script` for the fake `claude`; `continuation` sets
    /// or (when `None`) removes `THRUST_CONTINUATION`.
    fn run(&self, script: &str, args: &[&str], continuation: Option<&str>) -> Output {
        self.run_on_machine(script, args, continuation, 8, 64 * GIB)
    }

    fn run_on_machine(
        &self,
        script: &str,
        args: &[&str],
        continuation: Option<&str>,
        cpus: usize,
        free: u64,
    ) -> Output {
        let script_path = self.path("script.txt");
        std::fs::write(&script_path, script).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.arg("run")
            .args(["--board", &self.board])
            .args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            .env("THRUST_TEST_MEM", format!("{free},{}", 64 * GIB))
            .env("THRUST_TEST_CPUS", cpus.to_string())
            .env_remove("THRUST_RUN_RESERVE")
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove(CONTINUATION_ENV)
            .stdin(Stdio::null());
        if let Some(v) = continuation {
            c.env(CONTINUATION_ENV, v);
        }
        c.output().unwrap()
    }

    /// The peak-concurrency readings `enter <name>` appended.
    fn counts(&self, name: &str) -> Vec<usize> {
        std::fs::read_to_string(self.path(&format!("{name}.count")))
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect()
    }

    /// The runner records each session before reaping any session from its admission batch.
    fn peak_sessions(&self) -> u32 {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COALESCE(MAX((
                    SELECT COUNT(*) FROM run_sessions AS live
                    WHERE live.started_at <= started.started_at
                      AND live.ended_at > started.started_at
                 )), 0) FROM run_sessions AS started",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
    }

    /// A session of a dead runner on task `a`, for the next run's recovery to requeue.
    fn dead_session(&self) {
        let svc = Service::new(&self.store, self.repo.id().fold_case);
        let a = svc
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap();
        let (_, wt) = svc
            .start_task(&a.id, "crashed", None, &self.repo.root)
            .unwrap();
        write(&wt.path, "src/a/half.txt", "half done\n");
        let started = iso(jiff::Timestamp::now());
        let run_id = uuid::Uuid::new_v4().to_string();
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO runs (id, board_id, pid, started_at, workers)
                     VALUES (?1, ?2, 0, ?3, 1)",
                    params![run_id, self.board, started],
                )?;
                tx.execute(
                    "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at)
                     VALUES ('crashed', ?1, ?2, 0, ?3, ?4)",
                    params![run_id, a.id, wt.path.display().to_string(), started],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn restarts(&self) -> Vec<Value> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT data_json FROM events WHERE board_id = ?1 AND type = 'session.restart'
                      ORDER BY seq",
                )?;
                let rows = st
                    .query_map([&self.board], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
            .into_iter()
            .map(|s| serde_json::from_str(&s).unwrap())
            .collect()
    }
}

fn text(o: &Output) -> String {
    format!(
        "exit {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn overnight_works_one_task_at_a_time() {
    let env = Env::new(
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
        None,
    );
    let dir = env.p("live");
    // Each session stays long enough that a second admitted one would overlap it.
    let script = format!("init\nenter {dir}\nsleep 1000\nleave {dir}\n{WORK}done\nresult\n");
    let out = env.run(&script, &["--mode", "overnight"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let counts = env.counts("live");
    assert_eq!(counts.len(), 3, "three sessions: {}", text(&out));
    assert_eq!(counts.iter().max(), Some(&1), "{counts:?}");
    let log = stderr(&out);
    assert!(
        log.contains("mode overnight: workers 1 (preset), continuation on (preset)"),
        "{log}"
    );
    assert!(log.contains("workers 1, reserve"), "{log}");
    for k in ["a", "b", "c"] {
        assert_eq!(env.status(k), TaskStatus::Done, "{k}\n{}", text(&out));
    }
}

#[test]
fn a_workers_flag_beats_the_preset() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")], None);
    let out = env.run(QUICK, &["--mode", "turbo", "--workers", "2"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let log = stderr(&out);
    assert!(
        log.contains("mode turbo: workers 2 (flag), continuation off (preset)"),
        "{log}"
    );
    assert_eq!(env.peak_sessions(), 2, "{log}");
}

#[test]
fn a_run_with_fewer_workers_than_planned_says_so() {
    for (planned, flag, warns) in [(4, "2", true), (2, "2", false), (4, "auto:8", false)] {
        let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**")], None);
        Service::new(&env.store, env.repo.id().fold_case)
            .record_forecast(
                &env.board,
                serde_json::json!({"route": "board", "workers": planned, "p50": 10.0, "p80": 12.0}),
            )
            .unwrap();
        let out = env.run(QUICK, &["--workers", flag], None);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let log = stderr(&out);
        assert_eq!(
            log.contains("the plan recommends 4 workers and this run allows 2"),
            warns,
            "{planned} planned, --workers {flag}: {log}"
        );
    }
}

#[test]
fn adaptive_admission_can_observe_or_apply_a_lower_cap() {
    // Each case has its own repository and board: side by side.
    std::thread::scope(|s| {
        for (policy, peak) in [("shadow", 2), ("on", 1)] {
            s.spawn(move || {
                let env = Env::new(
                    &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
                    None,
                );
                let signal = env.p("b-started");
                let wait = if policy == "shadow" {
                    format!("when a waitfile {signal} 120000\n")
                } else {
                    String::new()
                };
                let script = format!("init\n{wait}when b count {signal}\n{WORK}done\nresult\n");
                let out = env.run(
                    &script,
                    &[
                        "--workers",
                        "2",
                        "--adaptive-route",
                        policy,
                        "--route-token-budget",
                        "1",
                        "--json",
                    ],
                    None,
                );
                assert!(out.status.success(), "{}", text(&out));
                let run: Value = serde_json::from_slice(&out.stdout).unwrap();
                let first = &run["routeDecisions"][0];
                assert_eq!(first["availableCap"], 2, "{run}");
                assert_eq!(first["suggestedCap"], 1, "{run}");
                assert_eq!(first["applied"], policy == "on", "{run}");
                assert_eq!(first["overTokenBudget"], true, "{run}");
                assert_eq!(env.peak_sessions(), peak, "{}", text(&out));
                for key in ["a", "b", "c"] {
                    assert_eq!(env.status(key), TaskStatus::Done, "{}", text(&out));
                }
            });
        }
    });
}

#[test]
fn adaptive_admission_reuses_the_first_free_lane_without_waiting_for_the_other_worker() {
    let env = Env::new(
        &[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")],
        None,
    );
    let signal = env.p("c-started");
    let script = format!(
        "init\nwhen b waitfile {signal} 120000\nwhen c count {signal}\n{WORK}done\nresult\n"
    );
    let out = env.run(
        &script,
        &["--workers", "2", "--adaptive-route", "on", "--json"],
        None,
    );
    assert!(out.status.success(), "{}", text(&out));
    let overlapped = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT sc.started_at < sb.ended_at FROM run_sessions sc
         JOIN tasks tc ON tc.id=sc.task_id
         JOIN run_sessions sb ON sb.run_id=sc.run_id
         JOIN tasks tb ON tb.id=sb.task_id
         WHERE tc.key='c' AND tb.key='b'",
                [],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .unwrap();
    assert!(overlapped, "C should start before B exits: {}", text(&out));
    for key in ["a", "b", "c"] {
        assert_eq!(env.status(key), TaskStatus::Done, "{}", text(&out));
    }
}

#[test]
fn the_settings_mode_applies_and_a_settings_workers_beats_the_preset() {
    let env = Env::one(Some(r#"{"run": {"mode": "default"}}"#));
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        stderr(&out).contains("mode default: workers auto:8 (preset), continuation off (preset)"),
        "{}",
        text(&out)
    );
    assert_eq!(env.peak_sessions(), 1);
    // A workers setting also beats the preset through the legacy mode name.
    let env = Env::one(Some(r#"{"workers": "3", "run": {"mode": "sprint"}}"#));
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        stderr(&out)
            .contains("mode default: workers 3 (.thrust/settings.json), continuation off (preset)"),
        "{}",
        text(&out)
    );
    // The `auto` that `thrust setup` writes is no choice.
    let env = Env::one(Some(r#"{"workers": "auto", "run": {"mode": "overnight"}}"#));
    let out = env.run(QUICK, &[], None);
    assert!(
        stderr(&out).contains("mode overnight: workers 1 (preset)"),
        "{}",
        text(&out)
    );
}

#[test]
fn the_sprint_alias_selects_default_and_beats_the_settings_mode() {
    let env = Env::one(Some(r#"{"run": {"mode": "overnight"}}"#));
    let out = env.run(QUICK, &["--mode", "sprint"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let log = stderr(&out);
    assert!(
        log.contains("mode default: workers auto:8 (preset), continuation off (preset)"),
        "{log}"
    );
    assert!(!log.contains("mode overnight"), "{log}");
}

#[test]
fn default_uses_at_most_eight_ready_tasks_at_a_time() {
    let keys = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let scopes = keys.map(|key| format!("src/{key}/**"));
    let tasks: Vec<_> = keys
        .iter()
        .zip(&scopes)
        .map(|(&key, scope)| (key, scope.as_str()))
        .collect();
    let tasks = &tasks;
    // Each case has its own repository and board: side by side.
    std::thread::scope(|s| {
        for (ready, expected) in [(3, 3), (12, 8)] {
            s.spawn(move || {
                let env = Env::new(&tasks[..ready], None);
                let out = env.run_on_machine(QUICK, &["--mode", "default"], None, 32, 64 * GIB);
                assert_eq!(out.status.code(), Some(0), "{}", text(&out));
                assert_eq!(env.peak_sessions(), expected, "{}", text(&out));
            });
        }
    });
}

#[test]
fn turbo_claims_ready_tasks_up_to_available_memory_and_reports_no_cap() {
    let tasks = [("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")];
    // Each case has its own repository and board: side by side.
    std::thread::scope(|s| {
        for (free, expected) in [(4 * GIB, 2), (64 * GIB, 3)] {
            s.spawn(move || {
                let env = Env::new(&tasks, None);
                let args = [
                    "--mode",
                    "turbo",
                    "--reserve",
                    "2G",
                    "--session-mem",
                    "1G",
                    "--json",
                ];
                // One CPU would make auto serial. Turbo can use all the memory that fits.
                let script = "init\nsleep 500\ncommit src\ndone\nresult\n";
                let out = env.run_on_machine(script, &args, None, 1, free);
                assert_eq!(out.status.code(), Some(0), "{}", text(&out));
                let log = stderr(&out);
                assert!(
                    log.contains(
                        "mode turbo: workers unlimited (preset), continuation off (preset)"
                    ),
                    "{log}"
                );
                assert_eq!(env.peak_sessions(), expected, "{}", text(&out));

                let run: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(run.get("workersMax"), Some(&Value::Null));
                assert_eq!(run["sessions"].as_array().unwrap().len(), tasks.len());
                let svc = Service::new(&env.store, env.repo.id().fold_case);
                let report = svc.report(&env.board).unwrap();
                assert!(report.idle.is_none());
                assert_eq!(report.counterfactuals.unwrap().workers, expected);
            });
        }
    });
}

#[test]
fn without_a_mode_the_default_preset_runs() {
    let env = Env::one(None);
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let log = stderr(&out);
    assert!(
        log.contains("mode default: workers auto:8 (preset), continuation off (preset)"),
        "{log}"
    );

    let env = Env::one(Some(r#"{"workers": "3", "rails": {"timeout": "1h"}}"#));
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let log = stderr(&out);
    assert!(
        log.contains("mode default: workers 3 (.thrust/settings.json)"),
        "{log}"
    );
    assert!(log.contains("workers 3, reserve"), "{log}");
    assert_eq!(env.status("a"), TaskStatus::Done);
    assert!(env.restarts().is_empty());
}

#[test]
fn an_unknown_mode_is_refused_before_anything_runs() {
    let env = Env::one(None);
    let out = env.run(QUICK, &["--mode", "fast"], None);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let log = stderr(&out);
    assert!(log.contains("--mode: unknown mode `fast`"), "{log}");
    assert!(
        log.contains("[--mode default|overnight|thrifty|turbo]"),
        "{log}"
    );
    assert_eq!(env.status("a"), TaskStatus::Ready);

    let env = Env::one(Some(r#"{"run": {"mode": "fast"}}"#));
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out)
            .contains(".thrust/settings.json run.mode: takes default, overnight, thrifty or turbo"),
        "{}",
        text(&out)
    );
    assert_eq!(env.status("a"), TaskStatus::Ready);

    // The flag wins, so a bad settings mode does not matter.
    let out = env.run(QUICK, &["--mode", "default"], None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));

    let env = Env::one(Some(r#"{"workers": "0", "run": {"mode": "overnight"}}"#));
    let out = env.run(QUICK, &[], None);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        stderr(&out).contains(".thrust/settings.json workers:"),
        "{}",
        text(&out)
    );
}

#[test]
fn overnight_turns_the_continuation_choice_on_unless_the_variable_says_otherwise() {
    // (args, THRUST_CONTINUATION, decisions recorded for the recovered session)
    let cases: [(&[&str], Option<&str>, usize); 5] = [
        (&[], None, 0),
        (&["--mode", "overnight"], None, 1),
        (&["--mode", "overnight"], Some("0"), 0),
        (&["--mode", "thrifty"], None, 0),
        (&["--mode", "thrifty"], Some("1"), 1),
    ];
    for (args, var, want) in cases {
        let env = Env::one(None);
        env.dead_session();
        let out = env.run(QUICK, args, var);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?} {var:?}: {}",
            text(&out)
        );
        assert_eq!(
            env.restarts().len(),
            want,
            "{args:?} {var:?}: {}",
            text(&out)
        );
    }
    let env = Env::one(None);
    let out = env.run(QUICK, &["--mode", "overnight"], Some("0"));
    assert!(
        stderr(&out).contains("continuation off (THRUST_CONTINUATION)"),
        "{}",
        text(&out)
    );
}

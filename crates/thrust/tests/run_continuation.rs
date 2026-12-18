//! The continuation choice on recovery: off by default (recovery as before, no event), and with
//! `THRUST_CONTINUATION=1` a requeued session gets `choose_continuation` over its stop facts,
//! recorded as a `session.restart` event with the reason and the context size at the stop.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use serde_json::Value;
use thrust_board::clock::{self, iso};
use thrust_board::runner::recover::{self, CONTINUATION_ENV, RecoverAction};
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::continuation::{Continuation, reason};
use thrust_store::rusqlite::params;
use thrust_store::{OpenMode, Store};

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new() -> Env {
        let repo = Repo::new();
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
                &[("a", "src/a/**")],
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

    /// A session of a dead runner on task `a`, started at `started`, with optional context
    /// columns.
    fn dead_session(&self, sid: &str, started: &str, peak: Option<i64>, series: Option<&str>) {
        let a = self.task();
        let (_, wt) = self
            .svc()
            .start_task(&a.id, sid, None, &self.repo.root)
            .unwrap();
        write(&wt.path, "src/a/half.txt", "half done\n");
        self.insert(sid, &a, &wt.path, started, peak, series);
    }

    fn insert(
        &self,
        sid: &str,
        task: &Task,
        worktree: &Path,
        started: &str,
        peak: Option<i64>,
        series: Option<&str>,
    ) {
        let run_id = uuid::Uuid::new_v4().to_string();
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO runs (id, board_id, pid, started_at, workers)
                     VALUES (?1, ?2, 0, ?3, 1)",
                    params![run_id, self.board, started],
                )?;
                tx.execute(
                    "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at,
                       peak_ctx_tokens, ctx_series_json)
                     VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7)",
                    params![
                        sid,
                        run_id,
                        task.id,
                        worktree.display().to_string(),
                        started,
                        peak,
                        series
                    ],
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

    fn run(&self, flag: Option<&str>) -> Output {
        let script = self.repo.dir.path().join("script.txt");
        std::fs::write(&script, "init\ncommit src\ndone\nresult\n").unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.arg("run")
            .args(["--board", &self.board])
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &script)
            .env(
                "THRUST_TEST_MEM",
                format!("{},{}", 64u64 << 30, 64u64 << 30),
            )
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            .env_remove(CONTINUATION_ENV)
            .stdin(Stdio::null());
        if let Some(v) = flag {
            c.env(CONTINUATION_ENV, v);
        }
        c.output().unwrap()
    }
}

fn now() -> String {
    iso(jiff::Timestamp::now())
}

#[test]
fn off_by_default_records_nothing() {
    let env = Env::new();
    env.dead_session("crashed", &now(), None, None);
    let rec = recover::on_start_with(&env.svc(), &env.board, false).unwrap();
    assert_eq!(rec[0].action, RecoverAction::Requeued { interruptions: 1 });
    assert_eq!(rec[0].continuation, None);
    assert!(env.restarts().is_empty());
}

#[test]
fn a_warm_interrupted_session_is_forked() {
    let env = Env::new();
    env.dead_session("crashed", &now(), Some(52_000), Some("[1000,52000,48000]"));
    let rec = recover::on_start_with(&env.svc(), &env.board, true).unwrap();
    assert_eq!(rec[0].action, RecoverAction::Requeued { interruptions: 1 });
    assert_eq!(
        rec[0].continuation,
        Some((Continuation::Fork, reason::FORK_INTERRUPTED))
    );
    let ev = env.restarts();
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["choice"], "fork");
    assert_eq!(ev[0]["reason"], reason::FORK_INTERRUPTED);
    // The context at the stop is the series' last point, not the peak.
    assert_eq!(ev[0]["contextTokens"], 48_000);
}

#[test]
fn a_cold_session_starts_fresh_and_unknown_context_is_null() {
    let env = Env::new();
    env.dead_session("crashed", "2026-01-01T00:00:00.000Z", None, None);
    let rec = recover::on_start_with(&env.svc(), &env.board, true).unwrap();
    assert_eq!(
        rec[0].continuation,
        Some((Continuation::Fresh, reason::COLD_CONTEXT_OVER))
    );
    assert_eq!(env.restarts()[0]["contextTokens"], Value::Null);
}

#[test]
fn a_gone_worktree_starts_fresh() {
    let env = Env::new();
    let a = env.task();
    env.svc()
        .start_task(&a.id, "crashed", None, &env.repo.root)
        .unwrap();
    let gone = env.repo.dir.path().join("no-such-worktree");
    env.insert("crashed", &a, &gone, &now(), None, None);
    let rec = recover::on_start_with(&env.svc(), &env.board, true).unwrap();
    assert_eq!(
        rec[0].continuation,
        Some((Continuation::Fresh, reason::WORKTREE_RECREATED))
    );
}

#[test]
fn the_flag_gates_the_choice_in_thrust_run() {
    for (flag, want) in [(None, 0), (Some("0"), 0), (Some("1"), 1)] {
        let env = Env::new();
        env.dead_session("crashed", &now(), None, None);
        let out = env.run(flag);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{flag:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(env.restarts().len(), want, "{flag:?}");
    }
}

//! Each headless session's cache split, peak context, turns and context series (schema v13):
//! written from the stream's per-message usage, downsampled to at most 64 points that keep the
//! first, the last and the maximum, and NULL when the stream has no usage. The outcome ledger
//! reads them back. The model the `init` line names is kept in `meta` beside the context bins.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::service::{BoardMode, Service};
use thrust_store::{OpenMode, Store};

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

type Cols = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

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

    fn run(&self, script: &str) -> Output {
        let path = self.repo.dir.path().join("script.txt");
        std::fs::write(&path, script).unwrap();
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .arg("run")
            .args(["--board", &self.board])
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &path)
            .env(
                "THRUST_TEST_MEM",
                format!("{},{}", 64u64 << 30, 64u64 << 30),
            )
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The `(key, model)` rows of `activity.model:`.
    fn models(&self) -> Vec<(String, String)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT key, value FROM meta WHERE key LIKE 'activity.model:%' ORDER BY key",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }

    fn session_id(&self) -> String {
        self.store
            .read(|c| Ok(c.query_row("SELECT id FROM run_sessions", [], |r| r.get(0))?))
            .unwrap()
    }

    fn cols(&self) -> Cols {
        self.store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT cache_read_tokens, cache_creation_tokens, peak_ctx_tokens, turns,
                            ctx_series_json FROM run_sessions",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )?)
            })
            .unwrap()
    }
}

/// An assistant line of message `id` whose usage puts its context at `input + read + write`.
fn msg(id: &str, input: u64, read: u64, write: u64) -> String {
    format!(
        "raw {{\"type\":\"assistant\",\"session_id\":\"s\",\"message\":{{\"id\":\"{id}\",\
         \"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"step\"}}],\
         \"usage\":{{\"input_tokens\":{input},\"output_tokens\":3,\
         \"cache_read_input_tokens\":{read},\"cache_creation_input_tokens\":{write}}}}}}}\n"
    )
}

fn ok(out: &Output) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_session_records_its_turns_peak_and_series() {
    let env = Env::new();
    // m1 comes on two content lines (one turn); m2 is the peak.
    let script = format!(
        "init\n{}{}{}{}commit src\ndone\nresult\n",
        msg("m1", 10, 1000, 200),
        msg("m1", 10, 1000, 200),
        msg("m2", 5, 1400, 100),
        msg("m3", 5, 1300, 20),
    );
    ok(&env.run(&script));
    let (read, write, peak, turns, series) = env.cols();
    assert_eq!(peak, Some(1505));
    assert_eq!(turns, Some(3));
    assert_eq!(series.as_deref(), Some("[1210,1505,1325]"));
    // The split comes from the `result` line's totals (the fake reports no cache there).
    assert_eq!((read, write), (Some(0), Some(0)));
}

#[test]
fn a_long_session_keeps_at_most_64_points_with_first_last_and_max() {
    let env = Env::new();
    let mut script = String::from("init\n");
    for i in 0..150u64 {
        let ctx = if i == 77 { 999_999 } else { 1000 + i };
        script.push_str(&msg(&format!("m{i}"), ctx, 0, 0));
    }
    script.push_str("commit src\ndone\nresult\n");
    ok(&env.run(&script));
    let (_, _, peak, turns, series) = env.cols();
    assert_eq!((peak, turns), (Some(999_999), Some(150)));
    let pts: Vec<u64> = serde_json::from_str(&series.unwrap()).unwrap();
    assert!(pts.len() <= 64, "{}", pts.len());
    assert_eq!(pts.first(), Some(&1000));
    assert_eq!(pts.last(), Some(&1149));
    assert!(pts.contains(&999_999));
}

#[test]
fn a_session_records_the_model_its_init_line_named() {
    let env = Env::new();
    ok(&env.run(&format!(
        "init\n{}commit src\ndone\nresult\n",
        msg("m1", 10, 1000, 200)
    )));
    // The fake claude's init line names `fake-model`; it is stored under the run session's id,
    // as the context bins are.
    assert_eq!(
        env.models(),
        [(
            format!("activity.model:{}", env.session_id()),
            "fake-model".to_owned()
        )]
    );
}

#[test]
fn a_stream_without_usage_stores_null() {
    let env = Env::new();
    ok(&env.run("init\ntext working\ncommit src\ndone\nresult\n"));
    assert_eq!(env.cols(), (None, None, None, None, None));
}

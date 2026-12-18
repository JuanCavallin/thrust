//! `thrust run` with the fake `claude`: the board's MCP server in every headless session, and the
//! no-progress guard that blocks a task (telling the planner) instead of respawning sessions on
//! it forever.

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::runner::spawn::MCP_SERVER;
use thrust_board::service::{BoardMode, Service, Task};
use thrust_core::state::TaskStatus;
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

    fn path(&self, name: &str) -> PathBuf {
        self.repo.dir.path().join(name)
    }

    fn p(&self, name: &str) -> String {
        self.path(name).display().to_string().replace('\\', "/")
    }

    fn task(&self) -> Task {
        Service::new(&self.store, self.repo.id().fold_case)
            .show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap()
    }

    fn command(&self, script: &str) -> Command {
        let script_path = self.path(&format!("script-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&script_path, script).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.arg("run")
            .args(["--board", &self.board])
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            // Pin a roomy machine: the admission must not read the host's free memory.
            .env("THRUST_TEST_MEM", format!("{0},{0}", 64u64 << 30))
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            .stdin(Stdio::null());
        c
    }

    /// `(id, outcome)` of every session, in start order.
    fn sessions(&self) -> Vec<(String, String)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT id, COALESCE(outcome, '') FROM run_sessions ORDER BY started_at, rowid",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
    }

    /// `(from, to, body)` of every message on the board.
    fn messages(&self) -> Vec<(String, Option<String>, String)> {
        self.store
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT from_session, to_session, body FROM messages WHERE board_id = ?1
                      ORDER BY id",
                )?;
                let rows = st
                    .query_map([&self.board], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                Ok(rows)
            })
            .unwrap()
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

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The block and the planner's message both carry `reason_start` and the quoted last text.
fn assert_blocked_and_told(env: &Env, out: &Output, reason_start: &str, quote: &str) {
    let t = env.task();
    assert_eq!(t.status, TaskStatus::Blocked, "{t:?}\n{}", text(out));
    let reason = t.reason.unwrap_or_default();
    assert!(reason.starts_with(reason_start), "{reason}");
    let wrapped = format!("<untrusted-board-content>{quote}</untrusted-board-content>");
    assert!(reason.contains(&wrapped), "{reason}");
    let last = env.sessions().last().unwrap().0.clone();
    let msgs = env.messages();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    let (from, to, body) = &msgs[0];
    assert_eq!(from, &last);
    assert_eq!(to.as_deref(), Some("planner"), "the board's creator");
    assert!(body.contains(&t.id) && body.contains(&wrapped), "{body}");
}

#[test]
fn headless_session_gets_the_board_mcp_server() {
    let env = Env::new();
    let (mcp, args) = (env.p("mcp.json"), env.p("args.json"));
    // The headless gate denies anything it does not explicitly allow: the server's tools must
    // be ones it allows under the name the runner gives the server.
    let propose = format!("mcp__{MCP_SERVER}__task_propose");
    let out = env
        .command(&format!(
            "init\nmcp {mcp}\nargs {args}\ntool {propose} {{}}\ncommit src/a\ndone\nresult\n"
        ))
        .env("FAKE_CLAUDE_HOOK_LOG", env.path("hooks.jsonl"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let argv: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(env.path("args.json")).unwrap()).unwrap();
    let sid = argv[argv.iter().position(|a| a == "--session-id").unwrap() + 1].clone();
    assert!(argv.contains(&"--mcp-config".to_owned()), "{argv:?}");

    let got: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.path("mcp.json")).unwrap()).unwrap();
    let server = &got[MCP_SERVER];
    let config = &server["config"];
    assert_eq!(
        canon(Path::new(config["command"].as_str().unwrap())),
        canon(Path::new(env!("CARGO_BIN_EXE_thrust"))),
        "this binary: {got}"
    );
    assert_eq!(config["args"], serde_json::json!(["mcp"]), "{got}");
    assert_eq!(config["env"]["THRUST_SESSION"], sid.as_str(), "{got}");
    let tools: Vec<&str> = server["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.as_str())
        .collect();
    for want in ["task_propose", "memory_propose"] {
        assert!(tools.contains(&want), "{want} missing: {tools:?}");
    }
    let hooks = std::fs::read_to_string(env.path("hooks.jsonl")).unwrap();
    let call: serde_json::Value = serde_json::from_str(hooks.lines().next().unwrap()).unwrap();
    assert_eq!(call["tool"], propose.as_str(), "{hooks}");
    assert_eq!(call["denied"], false, "the gate allows it: {hooks}");
    assert_eq!(env.task().status, TaskStatus::Done, "{}", text(&out));
}

/// A session that ends well without `task done` and without touching its worktree blocks the
/// task: one session, no respawn.
fn no_progress_blocks(session_end_hook: bool) {
    let env = Env::new();
    let count = env.p("count.txt");
    let mut c = env.command(&format!(
        "init\ncount {count}\ntext Looking around\nresult success I am stuck on <the> build\n"
    ));
    if !session_end_hook {
        c.env("FAKE_CLAUDE_NO_SESSION_END", "1");
    }
    let out = c.output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let started = std::fs::read_to_string(env.path("count.txt")).unwrap();
    assert_eq!(started.lines().count(), 1, "no respawn\n{}", text(&out));
    let outcomes: Vec<String> = env.sessions().into_iter().map(|s| s.1).collect();
    assert_eq!(outcomes, ["NO_PROGRESS"], "{}", text(&out));
    let sid = env.sessions()[0].0.clone();
    let released: i64 = env
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM events WHERE type = 'task.released' AND session_id = ?1",
                [&sid],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(
        released,
        i64::from(session_end_hook),
        "released by its SessionEnd hook only when that ran"
    );
    assert_blocked_and_told(&env, &out, "NO_PROGRESS", "I am stuck on &lt;the> build");
}

#[test]
fn no_progress_after_session_end_release_blocks() {
    // The real CLI's SessionEnd hook releases the task before the runner looks.
    no_progress_blocks(true);
}

#[test]
fn no_progress_while_still_held_blocks() {
    no_progress_blocks(false);
}

#[test]
fn progress_without_done_gets_one_respawn_then_blocks() {
    let env = Env::new();
    let count = env.p("count.txt");
    // Two workers and a slow exit: the task is ready (released by the SessionEnd hook) well
    // before the session is reaped, and still only one session at a time may run it.
    let out = env
        .command(&format!(
            "init\ncount {count}\ncommit src/a\nresult success halfway there\n"
        ))
        .args(["--workers", "2"])
        .env("FAKE_CLAUDE_LINGER_MS", "1500")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let started = std::fs::read_to_string(env.path("count.txt")).unwrap();
    assert_eq!(started.lines().count(), 2, "one respawn\n{}", text(&out));
    let outcomes: Vec<String> = env.sessions().into_iter().map(|s| s.1).collect();
    assert_eq!(outcomes, ["NOT_DONE", "NOT_DONE"], "{}", text(&out));
    assert_blocked_and_told(&env, &out, "NOT_DONE: 2 sessions", "halfway there");
}

#[test]
fn respawn_continues_the_work_and_lands() {
    let env = Env::new();
    let marker = env.p("first");
    let out = env
        .command(&format!(
            "init\ncommit src/a\nfirst {marker} result success partway\ndone\nresult\n"
        ))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let outcomes: Vec<String> = env.sessions().into_iter().map(|s| s.1).collect();
    assert_eq!(outcomes, ["NOT_DONE", "done"], "{}", text(&out));
    assert_eq!(env.task().status, TaskStatus::Done, "{}", text(&out));
    assert!(
        env.messages().is_empty(),
        "nothing to tell: {:?}",
        env.messages()
    );
    // Both sessions' work reached the target.
    let files = git(
        &env.repo.root,
        &["ls-tree", "-r", "--name-only", "main", "src/a"],
    );
    assert_eq!(files.matches("fake-").count(), 2, "{files}");
}

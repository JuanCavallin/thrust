//! The live worker cap (`thrust ui set --workers`): a running `thrust run` admits by the board's
//! cap when one is set, over its own `--workers`, with the fake `claude` (never the real one).

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::runner::admit::Workers;
use thrust_board::runner::cap;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

const GIB: u64 = 1 << 30;
const WORK: &str = "commit src\n";

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    fn new(tasks: &[(&str, &str)]) -> Env {
        Env::with_repo(Repo::new(), tasks)
    }

    /// A board on a repo that is a one-package Cargo workspace, with a committed lockfile when
    /// `locked`.
    fn cargo(tasks: &[(&str, &str)], locked: bool) -> Env {
        let repo = Repo::new();
        write(
            &repo.root,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write(&repo.root, "src/lib.rs", "");
        if locked {
            write(
                &repo.root,
                "Cargo.lock",
                "version = 3\n\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            );
        }
        commit_all(&repo.root, "cargo");
        Env::with_repo(repo, tasks)
    }

    fn with_repo(repo: Repo, tasks: &[(&str, &str)]) -> Env {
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

    fn set_cap(&self, w: Option<Workers>) {
        self.store
            .write(|tx| Ok(cap::set(tx, &self.board, w)?))
            .unwrap();
    }

    fn run(&self, script: &str, args: &[&str]) -> Output {
        self.run_env(script, args, &[])
    }

    /// [`Env::run`] with `vars` set on the runner.
    fn run_env(&self, script: &str, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let script_path = self.path("script.txt");
        std::fs::write(&script_path, script).unwrap();
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .arg("run")
            .args(["--board", &self.board])
            .args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            .env("THRUST_TEST_MEM", format!("{},{}", 64 * GIB, 64 * GIB))
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            // The runner keeps a value the run already has; the tests check the ones it picks.
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("CARGO_INCREMENTAL")
            .env_remove("CARGO_TARGET_DIR")
            .envs(vars.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The peak-concurrency readings `enter <name>` appended.
    fn counts(&self, name: &str) -> Vec<usize> {
        std::fs::read_to_string(self.path(&format!("{name}.count")))
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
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

#[test]
fn board_cap_overrides_the_runs_workers() {
    let env = Env::new(&[("a", "src/a/**"), ("b", "src/b/**"), ("c", "src/c/**")]);
    env.set_cap(Some(Workers::Fixed(1)));
    let dir = env.p("live");
    // Each session stays long enough that a second admitted one would overlap it.
    let out = env.run(
        &format!("init\nenter {dir}\nsleep 1500\nleave {dir}\n{WORK}done\nresult\n"),
        &["--workers", "3"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let counts = env.counts("live");
    assert_eq!(counts.len(), 3, "three sessions: {}", text(&out));
    assert_eq!(
        counts.iter().max(),
        Some(&1),
        "the board cap of 1 holds over --workers 3: {counts:?}"
    );
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(log.contains("workers 3 -> 1 (board cap)"), "{log}");
    for k in ["a", "b", "c"] {
        assert_eq!(env.status(k), TaskStatus::Done, "{k}\n{}", text(&out));
    }
}

#[test]
fn sessions_get_a_build_jobs_share_a_warm_slot_target_and_a_fixed_session_mem() {
    let env = Env::cargo(&[("a", "src/a/**"), ("b", "src/b/**")], true);
    let dump = env.p("env.json");
    let out = env.run(
        &format!("init\nenv {dump}\n{WORK}done\nresult\n"),
        &["--workers", "1", "--session-mem", "512M"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(log.contains("512M per session"), "{log}");
    for k in ["a", "b"] {
        assert_eq!(env.status(k), TaskStatus::Done, "{k}\n{}", text(&out));
    }
    let seen: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.path("env.json")).unwrap()).unwrap();
    // One session at a time on 8 CPUs: the whole machine's jobs.
    assert_eq!(seen["CARGO_BUILD_JOBS"], "8", "{}", cargo_vars(&seen));
    // No incremental artifacts: they double a build's disk use.
    assert_eq!(seen["CARGO_INCREMENTAL"], "0", "{}", cargo_vars(&seen));
    let target = PathBuf::from(seen["CARGO_TARGET_DIR"].as_str().unwrap());
    assert!(target.ends_with("thrust-target/w0"), "{}", target.display());
    // In the repo's git dir (never in a worktree, never seen by `git status`), and marked with
    // the last worktree.
    assert_eq!(
        dunce(target.parent().unwrap().parent().unwrap()),
        dunce(&env.repo.root.join(".git"))
    );
    let mark = std::fs::read_to_string(target.join(".thrust-worktree")).unwrap();
    assert!(mark.replace('\\', "/").ends_with("/b"), "{mark}");
}

#[test]
fn a_run_that_sets_cargo_incremental_keeps_its_value() {
    let env = Env::cargo(&[("a", "src/a/**")], true);
    let dump = env.p("env.json");
    let out = env.run_env(
        &format!("init\nenv {dump}\n{WORK}done\nresult\n"),
        &["--workers", "1", "--session-mem", "512M"],
        &[("CARGO_INCREMENTAL", "1")],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let seen: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.path("env.json")).unwrap()).unwrap();
    assert_eq!(seen["CARGO_INCREMENTAL"], "1", "{}", cargo_vars(&seen));
}

#[test]
fn a_wide_cap_splits_the_build_jobs_from_the_first_session() {
    let env = Env::cargo(&[("a", "src/a/**")], true);
    let dump = env.p("env.json");
    let out = env.run(
        &format!("init\nenv {dump}\n{WORK}done\nresult\n"),
        &["--workers", "4", "--session-mem", "512M"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let seen: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.path("env.json")).unwrap()).unwrap();
    // The only session, but the cap is 4 on 8 CPUs: its share is 2, not the whole machine.
    assert_eq!(seen["CARGO_BUILD_JOBS"], "2", "{}", cargo_vars(&seen));
}

#[test]
fn without_a_lockfile_a_reused_slot_falls_back_and_writes_no_lock() {
    let env = Env::cargo(&[("a", "src/a/**"), ("b", "src/b/**")], false);
    let dump = env.p("env.json");
    let out = env.run(
        &format!("init\nenv {dump}\n{WORK}done\nresult\n"),
        &["--workers", "1", "--session-mem", "512M"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    for k in ["a", "b"] {
        assert_eq!(env.status(k), TaskStatus::Done, "{k}\n{}", text(&out));
    }
    // `b` reused `a`'s slot: the locked clean fails, so it builds in its own worktree.
    let seen: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(env.path("env.json")).unwrap()).unwrap();
    assert_eq!(seen.get("CARGO_TARGET_DIR"), None, "{}", cargo_vars(&seen));
}

/// The `CARGO_*` variables of an env dump, for assertion messages: the rest of a session's
/// environment can hold tokens.
fn cargo_vars(seen: &serde_json::Value) -> String {
    seen.as_object()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| {
                    k.starts_with("CARGO_BUILD")
                        || *k == "CARGO_TARGET_DIR"
                        || *k == "CARGO_INCREMENTAL"
                })
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

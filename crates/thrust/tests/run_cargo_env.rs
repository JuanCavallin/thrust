//! The cargo target dir a headless session builds in: a worktree-pool slot keeps its own
//! persistent `target/` (no `CARGO_TARGET_DIR`), any other worktree gets the per-worker warm
//! `thrust-target/w<slot>`, and a `CARGO_TARGET_DIR` the run already has is left alone. Uses the
//! fake `claude` (never the real one).

#[path = "common/fake_claude.rs"]
mod fake_claude;
mod gitrepo;

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use gitrepo::*;
use thrust_board::clock;
use thrust_board::runner::cargo_env;
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_store::{OpenMode, Store};

const GIB: u64 = 1 << 30;

struct Env {
    repo: Repo,
    db: PathBuf,
    store: Store,
    board: String,
}

impl Env {
    /// A one-package locked Cargo workspace with task `a`, the worktree pool on when `pool`.
    fn new(pool: bool) -> Env {
        let repo = Repo::new();
        write(
            &repo.root,
            "Cargo.toml",
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write(&repo.root, "src/lib.rs", "");
        write(
            &repo.root,
            "Cargo.lock",
            "version = 3\n\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        );
        write(&repo.root, ".gitignore", "/target/\n");
        if pool {
            write(
                &repo.root,
                ".thrust/settings.json",
                "{\"worktrees\": {\"pool\": true}}\n",
            );
        }
        commit_all(&repo.root, "cargo");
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

    /// Runs the board with one worker; the session dumps its environment to `env.json`.
    /// `target` is the run's own `CARGO_TARGET_DIR`, if any.
    fn run(&self, target: Option<&str>) -> Output {
        let dump = self
            .path("env.json")
            .display()
            .to_string()
            .replace('\\', "/");
        let script_path = self.path("script.txt");
        std::fs::write(
            &script_path,
            format!("init\nenv {dump}\ncommit src\ndone\nresult\n"),
        )
        .unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.arg("run")
            .args(["--board", &self.board, "--workers", "1"])
            .args(["--session-mem", "512M"])
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_CLAUDE_BIN", fake_claude::fake_claude())
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("FAKE_CLAUDE_SCRIPT", &script_path)
            .env("THRUST_TEST_MEM", format!("{},{}", 64 * GIB, 64 * GIB))
            .env("THRUST_TEST_CPUS", "8")
            .env_remove("THRUST_RUN_RESERVE")
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("CARGO_TARGET_DIR")
            .stdin(Stdio::null());
        if let Some(t) = target {
            c.env("CARGO_TARGET_DIR", t);
        }
        c.output().unwrap()
    }

    fn seen(&self) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(self.path("env.json")).unwrap()).unwrap()
    }

    fn status(&self) -> TaskStatus {
        let svc = Service::new(&self.store, self.repo.id().fold_case);
        svc.show(&self.board)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap()
            .status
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

/// The session's `CARGO_*` build variables, for assertion messages (the rest can hold tokens).
fn cargo_vars(seen: &serde_json::Value) -> String {
    seen.as_object()
        .map(|m| {
            m.iter()
                .filter(|(k, _)| k.starts_with("CARGO_BUILD") || *k == "CARGO_TARGET_DIR")
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

#[test]
fn a_pool_slot_builds_in_its_own_target() {
    let env = Env::new(true);
    let out = env.run(None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert_eq!(env.status(), TaskStatus::Done, "{}", text(&out));
    let seen = env.seen();
    assert_eq!(seen.get("CARGO_TARGET_DIR"), None, "{}", cargo_vars(&seen));
    // The build-jobs share is unchanged.
    assert_eq!(seen["CARGO_BUILD_JOBS"], "8", "{}", cargo_vars(&seen));
    // The session ran in a pool slot, whose own target/ is ignored and kept.
    assert!(
        env.repo.root.join(".thrust/worktrees/pool-1").is_dir(),
        "no pool slot was leased"
    );
    assert!(!env.path(".git/thrust-target/w0").exists());
}

#[test]
fn a_non_pool_worktree_gets_the_worker_slot_dir() {
    let env = Env::new(false);
    let out = env.run(None);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    let seen = env.seen();
    let target = PathBuf::from(seen["CARGO_TARGET_DIR"].as_str().unwrap());
    assert!(target.ends_with("thrust-target/w0"), "{}", target.display());
}

#[test]
fn an_explicit_target_dir_is_left_alone() {
    for pool in [true, false] {
        let env = Env::new(pool);
        let mine = env.path("mine-target").display().to_string();
        let out = env.run(Some(&mine));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out));
        let seen = env.seen();
        assert_eq!(
            seen["CARGO_TARGET_DIR"].as_str(),
            Some(mine.as_str()),
            "pool {pool}: {}",
            cargo_vars(&seen)
        );
    }
}

#[test]
fn slot_target_skips_pool_slots_by_path() {
    let repo = Repo::new();
    write(
        &repo.root,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    commit_all(&repo.root, "cargo");
    for (name, pooled) in [("pool-2", true), ("pool-base", true), ("t-a", false)] {
        let wt = repo.root.join(".thrust/worktrees").join(name);
        git(
            &repo.root,
            &["worktree", "add", "--detach", &wt.display().to_string()],
        );
        let got = cargo_env::slot_target(&wt, 3);
        if pooled {
            assert_eq!(got, None, "{name}");
        } else {
            assert!(got.unwrap().ends_with("thrust-target/w3"), "{name}");
        }
    }
}

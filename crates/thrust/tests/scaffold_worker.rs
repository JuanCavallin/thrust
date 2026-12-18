//! Workers and the scaffold (ADR 0002): the worker context lists the task's own stubs and
//! placeholder tests and, for a consumer, the stubs it codes against; `task done` refuses while
//! the task's markers remain; a fix task's scope gets the stub and placeholder files; the gate's
//! deny for a frozen file points at `scope_request`.

mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::Command;

use gitrepo::{Repo, commit_all, dunce, git, write};
use serde_json::{Value, json};
use thrust_board::gate::{Decision, GateCtx, HeldTask, PreToolUse, decide, discover};
use thrust_board::runner::spawn::worker_context;
use thrust_board::service::Service;
use thrust_store::{OpenMode, Store};

struct Fx {
    repo: Repo,
    board: String,
}

impl Fx {
    fn db(&self) -> PathBuf {
        self.repo.dir.path().join("board.sqlite")
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        self.run_in(&self.repo.root, args)
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(dir)
            .env("THRUST_BOARD_DB", self.db())
            .env("CARGO_TARGET_DIR", self.repo.dir.path().join("target"))
            .env_remove("THRUST_ASCII")
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }

    fn json(&self, args: &[&str]) -> Value {
        self.json_in(&self.repo.root, args)
    }

    fn json_in(&self, dir: &Path, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let (code, out, err) = self.run_in(dir, &a);
        assert_eq!(code, 0, "thrust {a:?}: {out}{err}");
        serde_json::from_str(&out).unwrap()
    }

    fn store(&self) -> Store {
        let mut s = Store::open(&self.db(), OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut s);
        s
    }

    fn task_id(&self, key: &str) -> String {
        let v = self.json(&["board", "show", "--board", &self.board]);
        v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["key"] == key)
            .unwrap_or_else(|| panic!("no task {key}: {v}"))["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Claims and starts `key` as session `s`; its worktree.
    fn start(&self, key: &str, s: &str) -> PathBuf {
        let id = self.task_id(key);
        self.json(&["task", "claim", &id, "--session", s]);
        let v = self.json(&["task", "start", &id, "--session", s]);
        let wt = v["worktree"]
            .as_str()
            .or_else(|| v["task"]["reviewWorktree"].as_str())
            .unwrap_or_else(|| panic!("no worktree: {v}"))
            .to_owned();
        dunce(Path::new(&wt))
    }
}

/// A crate repo, a worktree board over a plan where `router` implements `route` (stub at
/// `src/route.rs`, placeholder `tests/route.rs`), `user` consumes it with `needs: compile`, and
/// `Config` is a contract no task owns (frozen); the scaffold landed on `main`.
fn fixture() -> Fx {
    let repo = Repo::new();
    write(
        &repo.root,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    write(&repo.root, "src/lib.rs", "//! Demo.\n\npub mod util;\n");
    write(&repo.root, "src/util.rs", "//! Util.\n");
    write(&repo.root, ".gitignore", "/target\nCargo.lock\n");
    commit_all(&repo.root, "crate");
    let route = "pub fn route(n: u32) -> u32";
    let plan = json!({"request": "route things", "verify": ["git", "--version"], "tasks": [
        {"key": "router", "title": "Router", "acceptance": "routes",
         // The placeholder's file is left out of the scope on purpose: a fix gets it.
         "writeScope": ["src/route.rs"], "dependsOnKeys": [], "workflowId": "default",
         "interfaces": {"produces": [route], "spec": [
            {"kind": "fn", "name": "route", "at": "src/route.rs", "sig": route,
             "implementer": "router"},
            {"kind": "type", "name": "Config", "at": "src/config.rs",
             "fields": [{"name": "n", "ty": "u32"}]}
         ]},
         "criteria": [{"id": "c1", "text": "routes",
                       "test": "cargo test -p demo --test route route_works"}]},
        {"key": "user", "title": "User", "acceptance": "uses route",
         "writeScope": ["src/util.rs"], "dependsOnKeys": [], "workflowId": "default",
         "interfaces": {"consumes": [route], "needs": {route: "compile"}},
         "criteria": [{"id": "c1", "text": "uses", "test": "cargo test -p demo"}]}
    ]});
    let path = repo.dir.path().join("plan.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    let mut fx = Fx {
        repo,
        board: String::new(),
    };
    let p = path.to_string_lossy().into_owned();
    let b = fx.json(&[
        "board",
        "create",
        &p,
        "--mode",
        "worktree",
        "--session",
        "planner",
    ]);
    fx.board = b["board"]["id"].as_str().unwrap().to_owned();
    let s = fx.json(&["plan", "scaffold", &p, "--write", "--board", &fx.board]);
    assert_eq!(s["status"], "landed", "{s}");
    assert_eq!(s["frozen"], json!(["src/config.rs"]), "{s}");
    fx.json(&["board", "start", "--board", &fx.board]);
    fx
}

#[test]
fn done_refuses_while_markers_remain_and_the_context_lists_them() {
    let fx = fixture();
    let wt = fx.start("router", "w1");
    let id = fx.task_id("router");

    // The worker context lists the stub and the placeholder, path:line.
    let store = fx.store();
    let svc = Service::new(&store, false);
    let task = svc.get_task(&id).unwrap().unwrap();
    let ctx = worker_context(&svc, &task, &wt);
    assert!(ctx.contains("## Scaffold"), "{ctx}");
    assert!(ctx.contains("your stub: src/route.rs:2"), "{ctx}");
    assert!(
        ctx.contains("your placeholder test: tests/route.rs:2 for c1"),
        "{ctx}"
    );
    assert!(!ctx.contains("you code against: "), "{ctx}");

    // A consumer sees the stub it codes against and that it panics until router lands.
    let user = svc.get_task(&fx.task_id("user")).unwrap().unwrap();
    let uctx = worker_context(&svc, &user, &fx.repo.root);
    assert!(
        uctx.contains("you code against: pub fn route(n: u32) -> u32 (in src/route.rs, by router; it panics until that task lands)"),
        "{uctx}"
    );
    assert!(!uctx.contains("your stub: "), "{uctx}");

    // Some work, but the markers stay: refused, naming them.
    write(
        &wt,
        "src/route.rs",
        &format!(
            "{}\npub fn extra() {{}}\n",
            std::fs::read_to_string(wt.join("src/route.rs")).unwrap()
        ),
    );
    git(&wt, &["add", "src/route.rs"]);
    git(&wt, &["commit", "-q", "-m", "wip"]);
    let (code, out, err) = fx.run_in(&wt, &["task", "done", &id, "--session", "w1"]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(
        err.contains("scaffold's markers for task router remain"),
        "{err}"
    );
    assert!(err.contains("src/route.rs:2 (stub)"), "{err}");
    assert!(
        err.contains("tests/route.rs:2 (placeholder test c1)"),
        "{err}"
    );

    // Stub filled in and placeholder written: done goes through.
    write(
        &wt,
        "src/route.rs",
        "pub fn route(n: u32) -> u32 {\n    n + 1\n}\n",
    );
    write(
        &wt,
        "tests/route.rs",
        "#[test]\nfn route_works() {\n    assert_eq!(demo::route::route(1), 2);\n}\n",
    );
    git(&wt, &["add", "src/route.rs", "tests/route.rs"]);
    git(&wt, &["commit", "-q", "-m", "route"]);
    let v = fx.json_in(&wt, &["task", "done", &id, "--session", "w1"]);
    assert_eq!(v["status"], "review", "{v}");
}

#[test]
fn the_gate_points_a_frozen_file_at_scope_request() {
    let fx = fixture();
    let wt = fx.start("user", "w2");
    let store = fx.store();
    let svc = Service::new(&store, false);
    let task = svc.get_task(&fx.task_id("user")).unwrap().unwrap();
    let (worktree, fold_case) = discover(&wt).expect("a worktree");
    let ctx = GateCtx {
        headless: true,
        held: vec![HeldTask {
            repo_key: worktree.key.clone(),
            task,
        }],
        worktree: Some(worktree),
        fold_case,
        frozen: svc.scaffold_frozen(&fx.board).unwrap(),
        ..GateCtx::default()
    };
    let call = |path: &str| {
        let input = json!({"file_path": wt.join(path).to_string_lossy(), "content": "x"});
        decide(
            &PreToolUse {
                tool_name: "Write",
                tool_input: &input,
                cwd: &wt,
                agent_id: None,
            },
            &ctx,
        )
    };
    match call("src/config.rs") {
        Decision::Deny(why) => {
            assert!(why.contains("frozen by the board's scaffold"), "{why}");
            assert!(why.contains("scope_request"), "{why}");
        }
        d => panic!("{d:?}"),
    }
    // Any other file outside the scope keeps the usual text.
    match call("src/lib.rs") {
        Decision::Deny(why) => {
            assert!(why.contains("outside the writeScope"), "{why}");
            assert!(!why.contains("frozen"), "{why}");
        }
        d => panic!("{d:?}"),
    }
}

#[test]
fn a_fix_task_gets_the_stub_and_placeholder_files() {
    let fx = fixture();
    let wt = fx.start("router", "w1");
    let id = fx.task_id("router");
    // The task fills its stub but leaves the placeholder alone; a conflicting change lands on
    // main first, so the merge makes a fix task.
    write(
        &wt,
        "src/route.rs",
        "pub fn route(n: u32) -> u32 {\n    n + 1\n}\n",
    );
    write(
        &wt,
        "tests/route.rs",
        "#[test]\nfn route_works() {\n    assert_eq!(demo::route::route(1), 2);\n}\n",
    );
    git(&wt, &["add", "src/route.rs", "tests/route.rs"]);
    git(&wt, &["commit", "-q", "-m", "route"]);
    write(
        &fx.repo.root,
        "src/route.rs",
        "pub fn route(n: u32) -> u32 {\n    n * 2\n}\n",
    );
    commit_all(&fx.repo.root, "conflicting route");
    fx.json_in(&wt, &["task", "done", &id, "--session", "w1"]);
    let (code, out, err) = fx.run(&["merge", "run", "--board", &fx.board, "--once"]);
    assert!(code == 0 || code == 1, "{out}{err}");
    let v = fx.json(&["board", "show", "--board", &fx.board]);
    let fix = v["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == "router-fix-1")
        .unwrap_or_else(|| panic!("no fix task: {v}"));
    let scope: Vec<&str> = fix["writeScope"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert!(scope.contains(&"src/route.rs"), "{scope:?}");
    assert!(scope.contains(&"tests/route.rs"), "{scope:?}");
    assert!(!scope.contains(&"src/config.rs"), "{scope:?}");
}

//! `thrust plan scaffold` (ADR 0002): the preview changes nothing; `--write` builds the stubs in
//! a temporary worktree, checks and lints them, commits with the trailer and moves the target;
//! a rerun is a no-op; a red check or an unreachable file leaves the target as it was and
//! records `scaffold.failed`; `plan apply --yes` lands it on a new worktree board when the
//! scaffold is on.

mod gitrepo;
#[path = "common/machine.rs"]
mod machine;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite::Connection;

use gitrepo::{Repo, commit_all, git, read, write};

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

fn run(repo: &Repo, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
        // The check builds the fixture crate on its own, never in the test's target dir.
        .env("CARGO_TARGET_DIR", repo.dir.path().join("target"))
        .env_remove("THRUST_ASCII")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS");
    // `plan apply` routes, and routing reads the host's free memory.
    let out = machine::pin_machine(&mut cmd).output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn json_of(repo: &Repo, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = run(repo, &a);
    assert_eq!(code, 0, "thrust {a:?}: {out}{err}");
    serde_json::from_str(&out).unwrap()
}

/// A repo with a one-file library crate `demo` at the root.
fn crate_repo() -> Repo {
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
    repo
}

/// A plan file (outside the repo) whose task `router` implements `route` at `at`.
fn plan_file(repo: &Repo, at: &str, extra: Value) -> String {
    let mut plan = json!({"request": "route things", "tasks": [{
        "key": "router", "title": "Router", "acceptance": "routes",
        "writeScope": [at, "tests/route.rs"], "dependsOnKeys": [], "workflowId": "default",
        "interfaces": {"spec": [{
            "kind": "fn", "name": "route", "at": at,
            "sig": "pub fn route(n: u32) -> u32", "implementer": "router"
        }]},
        "criteria": [{"id": "c1", "text": "routes", "test": "cargo test -p demo --test route route_works"}]
    }]});
    if let (Some(o), Some(e)) = (plan.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    let path = repo.dir.path().join("plan.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn worktrees(root: &Path) -> usize {
    git(root, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

fn events(repo: &Repo, ty: &str) -> Vec<Value> {
    let c = Connection::open(db_of(repo)).unwrap();
    let mut st = c
        .prepare("SELECT data_json FROM events WHERE type = ?1 ORDER BY seq")
        .unwrap();
    st.query_map([ty], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
        .collect()
}

#[test]
fn preview_lists_the_ops_and_changes_nothing() {
    let repo = crate_repo();
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    let head = repo.sha("HEAD");
    let v = json_of(&repo, &["plan", "scaffold", &plan]);
    assert_eq!(v["status"], "preview", "{v}");
    assert_eq!(v["target"], "main");
    assert_eq!(v["base"], head.as_str());
    let ops: Vec<(String, String)> = v["ops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["kind"].as_str().unwrap().to_owned(),
                o["path"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        ops.contains(&("create".into(), "src/route.rs".into())),
        "{v}"
    );
    assert!(ops.contains(&("append".into(), "src/lib.rs".into())), "{v}");
    assert!(
        ops.contains(&("create".into(), "tests/route.rs".into())),
        "{v}"
    );
    assert_eq!(repo.sha("HEAD"), head);
    assert!(!repo.root.join("src/route.rs").exists());

    // The text form keeps paths inside the untrusted block.
    let (code, out, _) = run(&repo, &["plan", "scaffold", &plan]);
    assert_eq!(code, 0);
    let before_block = out.split("<untrusted-board-content>").next().unwrap();
    assert!(!before_block.contains("src/route.rs"), "{out}");
    assert!(out.contains("create src/route.rs"), "{out}");
}

#[test]
fn write_lands_a_checked_commit_with_the_trailer_and_a_rerun_is_a_noop() {
    let repo = crate_repo();
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    let head = repo.sha("HEAD");
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(v["status"], "landed", "{v}");
    let sha = v["commit"].as_str().unwrap().to_owned();
    assert_eq!(repo.sha("main"), sha);
    assert_eq!(repo.sha("main~1"), head);
    let msg = git(&repo.root, &["log", "-1", "--format=%B", "main"]);
    assert!(msg.starts_with("chore(scaffold): -"), "{msg}");
    let hash = v["planHash"].as_str().unwrap();
    assert!(msg.contains(&format!("Thrust-Scaffold: - {hash}")), "{msg}");
    // Only the ops' files: no lock file or build output.
    let files = git(&repo.root, &["show", "--name-only", "--format=", "main"]);
    let mut files: Vec<&str> = files.lines().collect();
    files.sort_unstable();
    assert_eq!(files, ["src/lib.rs", "src/route.rs", "tests/route.rs"]);
    // The checked-out target fast-forwarded.
    assert!(read(&repo.root, "src/route.rs").contains("todo!(\"thrust-scaffold:router\")"));
    assert!(read(&repo.root, "src/lib.rs").contains("pub mod route;"));
    assert_eq!(worktrees(&repo.root), 1);

    let again = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(again["status"], "unchanged", "{again}");
    assert_eq!(again["commit"], sha.as_str());
    assert_eq!(repo.sha("main"), sha);
}

/// Lints of code that was there before are not the scaffold's doing; those of its own lines are.
#[test]
fn only_lints_of_added_lines_refuse_a_scaffold() {
    let repo = crate_repo();
    write(
        &repo.root,
        "src/util.rs",
        "//! Util.\n\npub fn old(x: u32) -> u32 {\n    return x;\n}\n",
    );
    commit_all(&repo.root, "a lint");
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(v["status"], "landed", "{v}");

    let repo = crate_repo();
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    let text = std::fs::read_to_string(&plan).unwrap();
    let text = text
        .replace("pub fn route(", "pub fn Route(")
        .replace("\"name\":\"route\"", "\"name\":\"Route\"");
    std::fs::write(&plan, text).unwrap();
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(
        (&v["status"], &v["stage"]),
        (&json!("failed"), &json!("clippy")),
        "{v}"
    );
    assert!(v["tail"].as_str().unwrap().contains("snake case"), "{v}");
}

/// A plan with a type nobody reads yet, next to a stub or alone in its file.
fn dead_type_plan(repo: &Repo, type_at: &str) -> String {
    let many = "pub fn route(a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8) -> u8";
    let plan = json!({"request": "route things", "tasks": [{
        "key": "router", "title": "Router", "acceptance": "routes",
        "writeScope": ["src/route.rs", "src/table.rs"], "dependsOnKeys": [],
        "workflowId": "default",
        "interfaces": {"spec": [
            {"kind": "fn", "name": "route", "at": "src/route.rs", "sig": many,
             "implementer": "router"},
            {"kind": "type", "name": "Table", "at": type_at,
             "sig": "pub struct Table { pub(crate) rows: std::vec::Vec<u32> }",
             "implementer": "router"}
        ]}
    }]});
    let path = repo.dir.path().join("plan.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn clippy_is_clean(repo: &Repo) {
    let out = Command::new("cargo")
        .args(["clippy", "--all-targets", "--", "-D", "warnings"])
        .current_dir(&repo.root)
        .env("CARGO_TARGET_DIR", repo.dir.path().join("target"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What a stub cannot avoid (code nobody uses yet, the plan's own signature) is allowed in
/// place, so the target stays clean for the gates of the tasks that follow.
#[test]
fn lints_a_stub_cannot_avoid_are_allowed_in_place() {
    let repo = crate_repo();
    let plan = dead_type_plan(&repo, "src/route.rs");
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(v["status"], "landed", "{v}");
    let text = read(&repo.root, "src/route.rs");
    assert!(
        text.contains("#[allow(clippy::too_many_arguments)]\npub fn route("),
        "{text}"
    );
    assert!(
        text.contains("#[allow(dead_code)] // thrust-scaffold\npub struct Table"),
        "{text}"
    );
    clippy_is_clean(&repo);
}

/// No task may write a frozen file, so nothing in it may be left for one to remove.
#[test]
fn an_allow_in_a_frozen_file_carries_no_marker() {
    let repo = crate_repo();
    let plan = dead_type_plan(&repo, "src/table.rs");
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(v["status"], "landed", "{v}");
    assert_eq!(v["frozen"], json!(["src/table.rs"]), "{v}");
    let text = read(&repo.root, "src/table.rs");
    assert!(
        text.contains("#[allow(dead_code)]\npub struct Table"),
        "{text}"
    );
    assert!(!text.contains("thrust-scaffold"), "{text}");
    clippy_is_clean(&repo);
}

#[test]
fn a_red_check_leaves_the_target_and_records_scaffold_failed() {
    let repo = crate_repo();
    let plan = plan_file(
        &repo,
        "src/route.rs",
        json!({"check": ["cargo", "check", "--no-such-flag"]}),
    );
    let b = json_of(&repo, &["board", "create", &plan, "--mode", "worktree"]);
    let id = b["board"]["id"].as_str().unwrap().to_owned();
    let head = repo.sha("main");
    let v = json_of(
        &repo,
        &["plan", "scaffold", &plan, "--write", "--board", &id],
    );
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(v["stage"], "check", "{v}");
    assert!(
        v["tail"].as_str().unwrap().contains("--no-such-flag"),
        "{v}"
    );
    assert_eq!(repo.sha("main"), head);
    assert_eq!(worktrees(&repo.root), 1);
    let ev = events(&repo, "scaffold.failed");
    assert_eq!(ev.len(), 1, "{ev:?}");
    assert_eq!(ev[0]["stage"], "check");
    assert_eq!(ev[0]["planHash"], v["planHash"]);
}

#[test]
fn an_unreachable_file_is_scaffold_orphan() {
    let repo = crate_repo();
    // Not an identifier: no `mod` line can declare it.
    let plan = plan_file(&repo, "src/my-route.rs", json!({}));
    let head = repo.sha("main");
    let v = json_of(&repo, &["plan", "scaffold", &plan, "--write"]);
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(v["stage"], "orphan", "{v}");
    assert!(
        v["tail"].as_str().unwrap().contains("SCAFFOLD_ORPHAN"),
        "{v}"
    );
    assert!(
        v["tail"].as_str().unwrap().contains("src/my-route.rs"),
        "{v}"
    );
    assert_eq!(repo.sha("main"), head);
}

#[test]
fn a_moved_target_is_refused_by_the_cas() {
    let repo = crate_repo();
    // The check moves the target under the scaffold.
    let plan = plan_file(
        &repo,
        "src/route.rs",
        json!({"check": ["git", "-C", repo.root.to_str().unwrap(), "commit", "-q", "--allow-empty", "-m", "moved"]}),
    );
    let b = json_of(&repo, &["board", "create", &plan, "--mode", "worktree"]);
    let id = b["board"]["id"].as_str().unwrap().to_owned();
    let v = json_of(
        &repo,
        &["plan", "scaffold", &plan, "--write", "--board", &id],
    );
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(v["stage"], "advance", "{v}");
    assert_eq!(
        git(&repo.root, &["log", "-1", "--format=%s", "main"]),
        "moved"
    );
    assert!(!repo.root.join("src/route.rs").exists());
    assert_eq!(events(&repo, "scaffold.failed").len(), 1);
}

#[test]
fn plan_apply_yes_lands_the_scaffold_on_a_new_worktree_board_when_on() {
    let repo = crate_repo();
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    // Off by default: the board is made, the target untouched.
    let head = repo.sha("main");
    let v = json_of(
        &repo,
        &["plan", "apply", &plan, "--yes", "--mode", "worktree"],
    );
    assert!(v.get("scaffold").is_none(), "{v}");
    assert_eq!(repo.sha("main"), head);

    let repo = crate_repo();
    let plan = plan_file(&repo, "src/route.rs", json!({}));
    write(
        &repo.root,
        ".thrust/settings.json",
        "{\"scaffold\": true}\n",
    );
    commit_all(&repo.root, "scaffold on");
    let v = json_of(
        &repo,
        &["plan", "apply", &plan, "--yes", "--mode", "worktree"],
    );
    assert_eq!(v["target"], "new", "{v}");
    assert_eq!(v["scaffold"]["status"], "landed", "{v}");
    let board = v["results"][0]["board"]["id"].as_str().unwrap();
    assert_eq!(v["scaffold"]["boardId"], board);
    let msg = git(&repo.root, &["log", "-1", "--format=%B", "main"]);
    assert!(
        msg.starts_with(&format!("chore(scaffold): {board}")),
        "{msg}"
    );
    assert_eq!(events(&repo, "scaffold.landed").len(), 1);
}

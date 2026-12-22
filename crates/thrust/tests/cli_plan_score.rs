//! `thrust plan score`: a plan's write scopes against the files a landing changed, through the
//! binary: recall and spillover, collisions, a changed contract left unordered, the repo's tree
//! for precision, stdin, and the refusals.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn run(cwd: &Path, db: &Path, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(text) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn json_of(cwd: &Path, db: &Path, args: &[&str], stdin: Option<&str>) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = run(cwd, db, &a, stdin);
    assert_eq!(code, 0, "{args:?}: {out}{err}");
    serde_json::from_str(&out).unwrap()
}

fn git(cwd: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A committed repo of `files`, and a DB path beside it.
fn repo(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    git(r, &["init", "-q", "-b", "main"]);
    for (path, text) in files {
        let p = r.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "init"]);
    let db = r.join("board.sqlite");
    (d, db)
}

fn task(key: &str, scope: &[&str], deps: &[&str]) -> Value {
    json!({"key": key, "title": format!("Do {key}"), "acceptance": "works",
           "writeScope": scope, "dependsOnKeys": deps, "workflowId": "default"})
}

fn write(dir: &Path, name: &str, text: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p.to_string_lossy().into_owned()
}

fn plan_file(dir: &Path, name: &str, tasks: Vec<Value>) -> String {
    write(
        dir,
        name,
        &json!({"request": "x", "tasks": tasks}).to_string(),
    )
}

const TREE: [(&str, &str); 4] = [
    ("src/lib.rs", "pub mod api;\n"),
    ("src/api/mod.rs", "pub mod schema;\npub mod user;\n"),
    ("src/api/schema.rs", "pub struct Row;\n"),
    ("src/api/user.rs", "pub fn user() {}\n"),
];

#[test]
fn reward_batch_scores_without_a_checkout_and_keeps_row_order() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("absent.sqlite");
    let facts = write(
        dir.path(),
        "facts.json",
        r#"{"files":["src/a.ts","src/b.ts"]}"#,
    );
    let plan = json!({"tasks": [task("a", &["src/a.ts"], &[])]});
    let row = json!({"completion": plan, "changed": ["src/a.ts"], "mode": "turbo"});
    let input = format!("malformed\n{row}\n");
    let (code, out, err) = run(
        dir.path(),
        &db,
        &[
            "plan", "score", "--reward", "--facts", &facts, "--batch", "-", "--json",
        ],
        Some(&input),
    );
    assert_eq!(code, 0, "{err}");
    let scores: Vec<Value> = out
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(scores.len(), 2);
    assert_eq!(scores[0]["valid"], false);
    assert_eq!(scores[1]["valid"], true);
    assert_eq!(scores[1]["mode"], "turbo");
    assert_eq!(scores[1]["vector"]["coverage"], 1.0);
    assert!(!db.exists());
}

#[test]
fn scores_recall_spillover_collisions_and_a_loose_contract() {
    let (d, db) = repo(&TREE);
    let r = d.path();
    let plan = plan_file(
        r,
        "plan.json",
        vec![
            task("w", &["src/api/schema.rs"], &[]),
            task("u", &["src/api/user.rs", "src/lib.rs"], &[]),
            task("v", &["src/lib.rs"], &[]),
        ],
    );
    let diff = write(
        r,
        "diff.txt",
        "src/api/schema.rs\nsrc/api/user.rs\nsrc/lib.rs\nCargo.lock\n",
    );
    let before = std::fs::read_to_string(&plan).unwrap();
    let v = json_of(
        r,
        &db,
        &["plan", "score", "--plan", &plan, "--diff-files", &diff],
        None,
    );
    assert_eq!(v["archMap"], true, "{v}");
    assert_eq!(
        (v["tasks"].clone(), v["changed"].clone()),
        (json!(3), json!(4))
    );
    assert_eq!(
        (v["covered"].clone(), v["recall"].clone()),
        (json!(3), json!(0.75))
    );
    assert_eq!(v["spillover"], json!(["Cargo.lock"]));
    assert_eq!(v["spilloverRate"], 0.25);
    // `u` and `v` both cover lib.rs and neither waits for the other.
    assert_eq!(
        v["collisions"],
        json!([{"path": "src/lib.rs", "tasks": ["u", "v"]}])
    );
    // schema.rs is a contract (by name); the reader `u` under src/api has no order after `w`.
    let b = &v["barriers"][0];
    assert_eq!(b["path"], "src/api/schema.rs", "{v}");
    assert_eq!(b["kind"], "contract");
    assert_eq!(b["keys"], json!(["w", "u"]));
    // Precision is over the base tree plus the changed files: the scopes declare 3 files
    // (schema.rs, user.rs, lib.rs), and all 3 were changed.
    assert_eq!(v["precisionBasis"], "files");
    assert_eq!(v["precision"], 1.0);
    assert_eq!(v["clean"], false);
    assert_eq!(std::fs::read_to_string(&plan).unwrap(), before);

    // The text form: counts outside the untrusted block, keys and paths inside.
    let (code, out, _) = run(
        r,
        &db,
        &["plan", "score", "--plan", &plan, "--diff-files", &diff],
        None,
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("recall 75.0% (3 of 4 covered)"), "{out}");
    assert!(out.contains("not clean"), "{out}");
    let block = out.split("<untrusted-board-content>").nth(1).unwrap();
    assert!(
        block.contains("spillover Cargo.lock")
            && block.contains("collision src/lib.rs (tasks u, v)")
            && block.contains("barrier contract src/api/schema.rs"),
        "{out}"
    );
    let outside = out.split("<untrusted-board-content>").next().unwrap();
    assert!(!outside.contains("Cargo.lock"), "{out}");
}

#[test]
fn an_ordered_plan_that_covers_the_landing_is_clean_and_stdin_works() {
    let (d, db) = repo(&TREE);
    let r = d.path();
    let plan = plan_file(
        r,
        "plan.json",
        vec![
            task("w", &["src/api/schema.rs"], &[]),
            task("u", &["src/api/user.rs"], &["w"]),
        ],
    );
    let v = json_of(
        r,
        &db,
        &["plan", "score", "--plan", &plan, "--diff-files", "-"],
        Some("src/api/schema.rs\r\nsrc/api/user.rs\r\n"),
    );
    assert_eq!(v["recall"], 1.0, "{v}");
    assert_eq!(v["clean"], true, "{v}");
    assert_eq!(v["barriers"], json!([]));
    assert_eq!(v["collisions"], json!([]));
    // A positional plan file reads the same as --plan.
    let diff = write(r, "d.txt", "src/api/user.rs\n");
    let a = json_of(
        r,
        &db,
        &["plan", "score", &plan, "--diff-files", &diff],
        None,
    );
    assert_eq!(a["changed"], 1);
    assert_eq!(
        a["perTask"],
        json!([{"key": "w", "changed": 0}, {"key": "u", "changed": 1}])
    );
}

#[test]
fn without_a_repository_it_scores_scopes_alone() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    let db = r.join("board.sqlite");
    let plan = plan_file(r, "plan.json", vec![task("a", &["src/**"], &[])]);
    let diff = write(r, "d.txt", "src/a.rs\nsrc/b.rs\n");
    let v = json_of(
        r,
        &db,
        &["plan", "score", "--plan", &plan, "--diff-files", &diff],
        None,
    );
    assert_eq!(v["archMap"], false);
    assert_eq!(v["precisionBasis"], "entries");
    assert_eq!(
        (v["recall"].clone(), v["clean"].clone()),
        (json!(1.0), json!(true))
    );
}

#[test]
fn refuses_a_missing_flag_an_unreadable_file_and_an_invalid_plan() {
    let (d, db) = repo(&TREE);
    let r = d.path();
    let plan = plan_file(r, "plan.json", vec![task("a", &["src/**"], &[])]);
    let diff = write(r, "d.txt", "src/lib.rs\n");
    let (code, _, err) = run(r, &db, &["plan", "score", "--plan", &plan], None);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--diff-files"), "{err}");
    let (code, _, err) = run(r, &db, &["plan", "score", "--diff-files", &diff], None);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = run(
        r,
        &db,
        &["plan", "score", "--plan", &plan, "--diff-files", "nope.txt"],
        None,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("Cannot read nope.txt"), "{err}");
    // A dependency on a task that does not exist fails `plan check`: nothing is scored.
    let bad = plan_file(r, "bad.json", vec![task("a", &["src/**"], &["ghost"])]);
    let (code, _, err) = run(
        r,
        &db,
        &["plan", "score", "--plan", &bad, "--diff-files", &diff],
        None,
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("UNKNOWN_DEP"), "{err}");
}

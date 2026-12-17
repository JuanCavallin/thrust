//! `thrust check test|build|lint` and `thrust check output`: the repo's command runs in the
//! caller's checkout with the filter as its last word, the digest comes back with a handle,
//! and the full log pages from `.thrust/out/<handle>.log`.

mod gitrepo;

use std::path::Path;
use std::process::{Command, Output};

use gitrepo::*;
use serde_json::{Value, json};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap()
}

fn json_out(o: &Output) -> Value {
    let text = String::from_utf8_lossy(&o.stdout);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{e}: {text}{}", String::from_utf8_lossy(&o.stderr)))
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

const LIBTEST: &str = "\
running 2 tests
test m::good ... ok
test m::bad ... FAILED

failures:

---- m::bad stdout ----
thread 'm::bad' panicked at src/m.rs:4:5:
expected 1, got 2


failures:
    m::bad

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out
";

/// A started board (verify `git show`) with one claimed task (`w` holds it); `commands` is committed as
/// `.thrust/commands.json` when given, and `LIBTEST` as `fake.txt`.
fn setup(commands: Option<Value>) -> (Repo, std::path::PathBuf, String) {
    let repo = Repo::new();
    write(&repo.root, "fake.txt", LIBTEST);
    if let Some(c) = commands {
        write(&repo.root, ".thrust/commands.json", &c.to_string());
    }
    let plan = json!({"request": "demo", "verify": ["git", "show"], "tasks": [
        {"key": "a", "title": "Do A", "acceptance": "w", "writeScope": ["src/a.ts"],
         "dependsOnKeys": [], "workflowId": "default"}]});
    write(&repo.root, "plan.json", &plan.to_string());
    commit_all(&repo.root, "fixture");
    let db = repo.dir.path().join("board.sqlite");
    for args in [
        &["board", "create", "plan.json", "--session", "p"][..],
        &["board", "start", "--session", "p"],
    ] {
        let o = thrust(&repo.root, &db, args);
        assert!(o.status.success(), "{args:?}: {}", stderr(&o));
    }
    let o = thrust(
        &repo.root,
        &db,
        &["task", "claim", "--session", "w", "--json"],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let id = json_out(&o)["id"].as_str().unwrap().to_owned();
    (repo, db, id)
}

#[test]
fn test_check_runs_the_repo_command_with_the_filter_and_pages_its_log() {
    // `git cat-file -p` plus the filter prints the committed libtest output.
    let (repo, db, id) = setup(Some(json!({"test": ["git", "cat-file", "-p"]})));
    let o = thrust(
        &repo.root,
        &db,
        &[
            "check",
            "test",
            "--filter",
            "HEAD:fake.txt",
            "--session",
            "w",
            "--json",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let v = json_out(&o);
    assert_eq!(v["argv"], json!(["git", "cat-file", "-p", "HEAD:fake.txt"]));
    assert_eq!(v["task"], json!(id));
    assert_eq!(v["ok"], json!(true));
    let d = &v["digest"];
    assert_eq!(
        (d["passed"].as_u64(), d["failed"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(d["failing"], json!(["m::bad"]));
    assert!(
        d["text"].as_str().unwrap().contains("expected 1, got 2"),
        "{d}"
    );

    let handle = v["handle"].as_str().unwrap().to_owned();
    let log = repo.root.join(".thrust/out").join(format!("{handle}.log"));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), LIBTEST);
    assert_eq!(
        git(&repo.root, &["status", "--porcelain"]),
        "",
        "logs stay out of git status"
    );

    let o = thrust(
        &repo.root,
        &db,
        &["check", "output", &handle, "--failure", "1", "--json"],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let f = json_out(&o);
    assert_eq!(f["test"], json!("m::bad"));
    assert!(
        f["text"]
            .as_str()
            .unwrap()
            .contains("panicked at src/m.rs:4:5")
    );

    let o = thrust(&repo.root, &db, &["check", "output", &handle, "--json"]);
    let p = json_out(&o);
    assert_eq!(
        (p["page"].as_u64(), p["pages"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(p["text"], json!(LIBTEST));

    // Human output wraps the service's text as untrusted.
    let o = thrust(&repo.root, &db, &["check", "output", &handle]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("<untrusted-board-content>"), "{text}");

    for (args, want) in [
        (
            vec!["check", "output", &handle, "--failure", "2"],
            "1 failure",
        ),
        (vec!["check", "output", &handle, "--page", "3"], "1 page"),
        (vec!["check", "output", "test-0-0"], "no output for handle"),
        (vec!["check", "output", "../board"], "not a check handle"),
    ] {
        let o = thrust(&repo.root, &db, &args);
        assert_eq!(o.status.code(), Some(1), "{args:?}: {}", stderr(&o));
        assert!(stderr(&o).contains(want), "{args:?}: {}", stderr(&o));
    }
}

#[test]
fn a_failing_command_reports_its_exit_and_a_bad_filter_is_refused() {
    let (repo, db, _) = setup(Some(json!({"build": ["git", "cat-file", "-p"]})));
    let o = thrust(
        &repo.root,
        &db,
        &[
            "check",
            "build",
            "--filter",
            "HEAD:missing.txt",
            "--session",
            "w",
            "--json",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let v = json_out(&o);
    assert_eq!(v["ok"], json!(false));
    assert_ne!(v["exit"], json!(0));
    assert!(
        v["digest"]["text"]
            .as_str()
            .unwrap()
            .contains("missing.txt"),
        "{v}"
    );

    let o = thrust(
        &repo.root,
        &db,
        &["check", "build", "--filter", "--output=x", "--session", "w"],
    );
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("--filter must be"), "{}", stderr(&o));
}

#[test]
fn without_a_repo_command_the_board_verify_runs_and_lint_needs_one() {
    let (repo, db, id) = setup(None);
    let o = thrust(
        &repo.root,
        &db,
        &[
            "check",
            "test",
            "--task",
            &id,
            "--filter",
            "HEAD:fake.txt",
            "--json",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let v = json_out(&o);
    assert_eq!(v["argv"], json!(["git", "show", "HEAD:fake.txt"]));
    assert_eq!(v["digest"]["failing"], json!(["m::bad"]));
    let o = thrust(&repo.root, &db, &["check", "lint", "--task", &id]);
    assert_eq!(o.status.code(), Some(1), "{}", stderr(&o));
    assert!(stderr(&o).contains("no lint command"), "{}", stderr(&o));
    assert!(
        stderr(&o).contains(".thrust/commands.json"),
        "{}",
        stderr(&o)
    );
}

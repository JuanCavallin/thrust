//! The scope and test-ownership lints through the binary: SCOPE_MISS for a new file whose
//! declaring module is in no scope, CRITERION_TEST_OUT_OF_SCOPE, UNOWNED_TESTS from the cached
//! architecture map's test links, and STANDALONE_TESTS_STEP with `plan repair` folding the step.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use thrust_store::rusqlite::{Connection, params};

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_SESSION")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn json_of(cwd: &Path, db: &Path, args: &[&str], want: i32) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    let (code, out, err) = thrust(cwd, db, &a);
    assert_eq!(code, want, "{args:?}: {out}{err}");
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

/// A committed repo holding `files`, with its architecture map cached in `db`.
fn mapped_repo(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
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
    let (code, _, err) = thrust(r, &db, &["map", "arch", "--json"]);
    assert_eq!(code, 0, "{err}");
    (d, db)
}

/// A planned task with a tier and one tested criterion; `extra` fields are merged in.
fn task(key: &str, scope: &[&str], deps: &[&str], test: &str, extra: Value) -> Value {
    let mut t = json!({
        "key": key, "title": format!("Do {key}"), "acceptance": "works",
        "writeScope": scope, "dependsOnKeys": deps, "workflowId": "default", "tier": "standard",
        "criteria": [{"id": "c1", "text": "it works", "test": test}],
        "interfaces": {"consumes": [], "produces": []},
    });
    if let Value::Object(m) = extra {
        for (k, v) in m {
            t[k] = v;
        }
    }
    t
}

fn write_plan(dir: &Path, name: &str, request: &str, tasks: Vec<Value>) -> String {
    let path = dir.join(name);
    std::fs::write(
        &path,
        json!({"request": request, "tasks": tasks}).to_string(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

fn lints_of<'a>(v: &'a Value, code: &str) -> Vec<&'a Value> {
    v["lints"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["code"] == code)
        .collect()
}

#[test]
fn scope_miss_for_a_new_file_whose_mod_rs_is_in_no_scope() {
    let (d, db) = mapped_repo(&[
        ("src/lib.rs", "pub mod foo;\n"),
        ("src/foo/mod.rs", "pub mod a;\n"),
        ("src/foo/a.rs", "pub fn a() {}\n"),
    ]);
    let r = d.path();

    let plan = write_plan(
        r,
        "miss.json",
        "add b",
        vec![task("b", &["src/foo/b.rs"], &[], "cargo test", json!({}))],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 1);
    assert_eq!(v["arch_map"], true, "{v}");
    let miss = lints_of(&v, "SCOPE_MISS");
    assert_eq!(miss.len(), 1, "{v}");
    assert_eq!(miss[0]["severity"], "error");
    assert_eq!(miss[0]["keys"], json!(["b"]));
    let msg = miss[0]["message"].as_str().unwrap();
    assert!(
        msg.contains("src/foo/b.rs") && msg.contains("src/foo/mod.rs"),
        "{msg}"
    );
    let (_, out, _) = thrust(r, &db, &["plan", "lint", &plan]);
    assert!(out.contains("error SCOPE_MISS: "), "{out}");

    // The mod.rs in any task's scope, or a file that already exists: nothing to wire.
    let plan = write_plan(
        r,
        "wired.json",
        "add b",
        vec![
            task("b", &["src/foo/b.rs"], &[], "cargo test", json!({})),
            task("w", &["src/foo/mod.rs"], &["b"], "cargo test", json!({})),
        ],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "SCOPE_MISS").is_empty(), "{v}");
    let plan = write_plan(
        r,
        "edit.json",
        "edit a",
        vec![task("a", &["src/foo/a.rs"], &[], "cargo test", json!({}))],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "SCOPE_MISS").is_empty(), "{v}");

    // A new module directory needs lib.rs, which the later tasks reach it through.
    let plan = write_plan(
        r,
        "module.json",
        "add bar",
        vec![task(
            "bar",
            &["src/bar/mod.rs", "src/bar/x.rs"],
            &[],
            "cargo test",
            json!({}),
        )],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 1);
    let miss = lints_of(&v, "SCOPE_MISS");
    assert_eq!(miss.len(), 1, "{v}");
    assert!(
        miss[0]["message"].as_str().unwrap().contains("src/lib.rs"),
        "{v}"
    );
}

#[test]
fn test_ownership_lints_and_repair_folds_the_tests_only_task() {
    let (d, db) = mapped_repo(&[
        ("src/lib.rs", "pub mod store;\n"),
        ("src/store.rs", "pub fn open() {}\n"),
        ("tests/store_props.rs", "#[test]\nfn t() {}\n"),
    ]);
    let r = d.path();
    // Link the store's tests explicitly, as the map would from an import.
    let conn = Connection::open(&db).unwrap();
    let text: String = conn
        .query_row("SELECT json FROM arch_cache", [], |row| row.get(0))
        .unwrap();
    let mut m: Value = serde_json::from_str(&text).unwrap();
    m["tests_for"] = json!({"src/store.rs": ["tests/store_props.rs"]});
    conn.execute("UPDATE arch_cache SET json = ?1", params![m.to_string()])
        .unwrap();
    drop(conn);

    let plan = write_plan(
        r,
        "plan.json",
        "Make the store durable",
        vec![
            task(
                "store",
                &["src/store.rs"],
                &[],
                "cargo test --test store_props",
                json!({}),
            ),
            task(
                "store-tests",
                &["tests/more.rs"],
                &["store"],
                "cargo test --test more",
                json!({"acceptance": "more tests pass"}),
            ),
        ],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    let out_of_scope = lints_of(&v, "CRITERION_TEST_OUT_OF_SCOPE");
    assert_eq!(out_of_scope.len(), 1, "{v}");
    assert_eq!(out_of_scope[0]["keys"], json!(["store"]));
    assert_eq!(out_of_scope[0]["severity"], "warn");
    assert!(
        out_of_scope[0]["message"]
            .as_str()
            .unwrap()
            .contains("tests/store_props.rs"),
        "{v}"
    );
    let unowned = lints_of(&v, "UNOWNED_TESTS");
    assert_eq!(unowned.len(), 1, "{v}");
    assert_eq!(unowned[0]["keys"], json!(["store"]));
    assert_eq!(unowned[0]["severity"], "warn");
    let standalone = lints_of(&v, "STANDALONE_TESTS_STEP");
    assert_eq!(standalone.len(), 1, "{v}");
    assert_eq!(standalone[0]["keys"], json!(["store-tests", "store"]));
    assert_eq!(standalone[0]["severity"], "warn");
    assert!(lints_of(&v, "TIER_MISSING").is_empty(), "{v}");

    // Repair folds the tests-only task into the store task.
    let rep = json_of(r, &db, &["plan", "repair", &plan], 0);
    let fixes = rep["fixes"].as_array().unwrap();
    assert!(
        fixes.iter().any(|f| f["what"]
            .as_str()
            .unwrap()
            .contains("folded tests-only task store-tests into store")),
        "{rep}"
    );
    let tasks = rep["plan"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{rep}");
    assert_eq!(
        tasks[0]["writeScope"],
        json!(["src/store.rs", "tests/more.rs"])
    );
    assert_eq!(rep["check"]["ok"], true);

    let (code, _, err) = thrust(r, &db, &["plan", "repair", &plan, "--write"]);
    assert_eq!(code, 0, "{err}");
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "STANDALONE_TESTS_STEP").is_empty(), "{v}");

    // A request about tests keeps its tests-only tasks.
    let plan = write_plan(
        r,
        "tests.json",
        "Add tests for the store",
        vec![
            task("store", &["src/store.rs"], &[], "cargo test", json!({})),
            task(
                "store-tests",
                &["tests/more.rs"],
                &["store"],
                "cargo test --test more",
                json!({}),
            ),
        ],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "STANDALONE_TESTS_STEP").is_empty(), "{v}");
    let rep = json_of(r, &db, &["plan", "repair", &plan], 0);
    assert_eq!(rep["plan"]["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn tier_missing_warns_without_failing_the_lint() {
    let d = tempfile::tempdir().unwrap();
    let db = d.path().join("db").join("board.sqlite");
    let mut t = task("a", &["src/a.rs"], &[], "cargo test", json!({}));
    t.as_object_mut().unwrap().remove("tier");
    let plan = write_plan(d.path(), "p.json", "demo", vec![t]);
    let v = json_of(d.path(), &db, &["plan", "lint", &plan], 0);
    let tier = lints_of(&v, "TIER_MISSING");
    assert_eq!(tier.len(), 1, "{v}");
    assert_eq!(tier[0]["severity"], "warn");
    assert!(!db.exists());
}

/// Holds `path` so that reading it fails, as another program's lock would.
fn lock(path: &Path) -> std::fs::File {
    let file = std::fs::File::open(path).unwrap();
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        drop(file);
        let mut open = std::fs::OpenOptions::new();
        open.read(true).share_mode(0).open(path).unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0)).unwrap();
    }
    file
}

#[test]
fn a_large_file_that_cannot_be_read_is_named_inside_the_untrusted_block() {
    let big = "fn a() {}\n".repeat(30_000);
    let (d, db) = mapped_repo(&[("src/lib.rs", "pub fn a() {}\n"), ("src/held.rs", &big)]);
    let r = d.path();
    std::fs::create_dir_all(r.join(".thrust")).unwrap();
    std::fs::write(r.join(".thrust/structure.json"), r#"{"version":1}"#).unwrap();
    let plan = write_plan(
        r,
        "p.json",
        "edit a",
        vec![task("a", &["src/lib.rs"], &[], "cargo test", json!({}))],
    );
    // An old stamp lets `git status` call the file clean without reading it.
    let hour = std::time::Duration::from_secs(3600);
    let file = std::fs::File::options()
        .write(true)
        .open(r.join("src/held.rs"))
        .unwrap();
    file.set_modified(std::time::SystemTime::now() - hour)
        .unwrap();
    drop(file);
    git(r, &["update-index", "--refresh"]);
    let _held = lock(&r.join("src/held.rs"));
    let (code, out, err) = thrust(r, &db, &["plan", "lint", &plan]);
    let all = format!("{out}{err}");
    assert_ne!(code, 0, "{all}");
    assert!(
        all.contains("<untrusted-board-content>\n- src/held.rs: "),
        "{all}"
    );
}

#[test]
fn an_invalid_structure_file_fails_plan_lint() {
    let bad = r#"{"version":1,"limits":{"fileLines":0}}"#;
    let (d, db) = mapped_repo(&[("src/lib.rs", "pub fn a() {}\n")]);
    let r = d.path();
    std::fs::create_dir_all(r.join(".thrust")).unwrap();
    std::fs::write(r.join(".thrust/structure.json"), bad).unwrap();
    let plan = write_plan(
        r,
        "p.json",
        "edit a",
        vec![task("a", &["src/lib.rs"], &[], "cargo test", json!({}))],
    );
    // With a DB and without one, which lint still does not create.
    let absent = r.join("none").join("board.sqlite");
    for db in [&db, &absent] {
        let (code, out, err) = thrust(r, db, &["plan", "lint", &plan]);
        assert_ne!(code, 0, "{out}{err}");
        let all = format!("{out}{err}");
        assert!(all.contains("limits.fileLines"), "{all}");
        assert!(all.contains("<untrusted-board-content>"), "{all}");
    }
    assert!(!absent.exists());
}

#[test]
fn the_structure_guide_warns_about_full_and_misplaced_files() {
    let full = "pub fn a() {}\n".repeat(11);
    let guide = r#"{"version":1,"mode":"block","limits":{"fileLines":10},
        "areas":[{"path":"src/**"}]}"#;
    let (d, db) = mapped_repo(&[
        ("src/lib.rs", "pub mod big;\n"),
        ("src/big.rs", &full),
        (".thrust/structure.json", guide),
    ]);
    let r = d.path();
    let plan = write_plan(
        r,
        "p.json",
        "edit",
        vec![task(
            "a",
            &["src/big.rs", "tools/new.rs"],
            &[],
            "cargo test",
            json!({}),
        )],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 1);
    let large = lints_of(&v, "FILE_TOO_LARGE");
    assert_eq!(large.len(), 1, "{v}");
    assert_eq!(large[0]["severity"], "warn");
    let misplaced = lints_of(&v, "MISPLACED_FILE");
    assert_eq!(misplaced.len(), 1, "{v}");
    assert_eq!(misplaced[0]["severity"], "error");

    // Without a map the repo's files are unknown, so nothing is called new.
    let absent = r.join("none").join("board.sqlite");
    let v = json_of(r, &absent, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "MISPLACED_FILE").is_empty(), "{v}");
    assert!(!absent.exists());
}

/// The map leaves out files over 256 KB; they exist all the same, and count.
#[test]
fn files_the_map_leaves_out_are_neither_new_nor_unsized() {
    let huge = "pub fn a() {}\n".repeat(20_000);
    let guide = r#"{"version":1,"mode":"block","limits":{"fileLines":10},
        "areas":[{"path":"src/**"}]}"#;
    let (d, db) = mapped_repo(&[
        ("src/lib.rs", "pub mod big;\n"),
        ("src/big.rs", &huge),
        ("tools/old gén.rs", &huge),
        (".thrust/structure.json", guide),
    ]);
    let r = d.path();
    let plan = write_plan(
        r,
        "p.json",
        "edit",
        vec![task(
            "a",
            // `src/lib.rs` too: SCOPE_MISS reads the map alone and takes `big.rs` for new.
            &["src/lib.rs", "src/big.rs", "tools/old gén.rs"],
            &[],
            "cargo test",
            json!({}),
        )],
    );
    let v = json_of(r, &db, &["plan", "lint", &plan], 0);
    assert!(lints_of(&v, "MISPLACED_FILE").is_empty(), "{v}");
    let large = lints_of(&v, "FILE_TOO_LARGE");
    assert_eq!(large.len(), 2, "{v}");
    assert!(v.to_string().contains("has 20000 lines"), "{v}");
}

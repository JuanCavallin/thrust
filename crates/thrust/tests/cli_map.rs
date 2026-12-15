//! `thrust board map` through the binary: the UI mod depends on its no-board answer and on `v`.

use std::path::Path;
use std::process::Command;

fn thrust(cwd: &Path, db: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_ASCII")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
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

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git(d.path(), &["init", "-q", "-b", "main"]);
    git(d.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
    d
}

#[test]
fn map_json_without_a_board_is_null_and_exit_0_and_creates_no_db() {
    let r = repo();
    let db = r.path().join("db").join("board.sqlite");
    let (code, out, err) = thrust(r.path(), &db, &["board", "map", "--json"]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (0, "{\"v\":1,\"board\":null}\n", "")
    );
    assert!(!db.exists(), "board map must never create the DB");

    // Outside any repository too.
    let plain = tempfile::tempdir().unwrap();
    let (code, out, _) = thrust(plain.path(), &db, &["board", "map", "--json"]);
    assert_eq!((code, out.as_str()), (0, "{\"v\":1,\"board\":null}\n"));
}

#[test]
fn map_draws_an_open_board_in_text_and_json() {
    let r = repo();
    let db = r.path().join("board.sqlite");
    let plan = r#"{"request":"demo","tasks":[
        {"key":"a","title":"Do <A>","acceptance":"w","writeScope":["src/a.ts"],"dependsOnKeys":[],"workflowId":"default"},
        {"key":"b","title":"Do B","acceptance":"w","writeScope":["src/b.ts"],"dependsOnKeys":["a"],"workflowId":"default"}]}"#;
    std::fs::write(r.path().join("plan.json"), plan).unwrap();
    let (code, _, err) = thrust(r.path(), &db, &["board", "create", "plan.json"]);
    assert_eq!(code, 0, "{err}");

    let (code, out, _) = thrust(r.path(), &db, &["board", "map", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(out.lines().count(), 1, "--json prints one line");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["v"], 1);
    assert!(v["board"].as_str().unwrap().starts_with("b_"));
    assert_eq!(v["critical"], serde_json::json!(["a", "b"]));
    assert_eq!(v["edges"], serde_json::json!([["a", "b"]]));

    let (code, out, _) = thrust(r.path(), &db, &["board", "map", "--ascii", "--width", "60"]);
    assert_eq!(code, 0);
    assert!(out.contains("<untrusted-board-content>"), "{out}");
    assert!(!out.contains("<A>"), "titles are escaped: {out}");
    assert!(!out.contains('▸'), "--ascii uses ASCII marks: {out}");

    let (code, _, err) = thrust(r.path(), &db, &["board", "map", "--width", "wide"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("--width must be a positive number of columns\nusage: thrust "));
}

#[test]
fn map_json_counts_open_proposals() {
    let r = repo();
    let db = r.path().join("board.sqlite");
    let plan = r#"{"request":"demo","tasks":[
        {"key":"a","title":"Do A","acceptance":"w","writeScope":["src/a.ts"],"dependsOnKeys":[],"workflowId":"default"}]}"#;
    std::fs::write(r.path().join("plan.json"), plan).unwrap();
    for args in [
        vec!["board", "create", "plan.json", "--session", "p"],
        vec!["board", "start", "--session", "p"],
    ] {
        let (code, _, err) = thrust(r.path(), &db, &args);
        assert_eq!(code, 0, "{err}");
    }
    let open = || {
        let (code, out, _) = thrust(r.path(), &db, &["board", "map", "--json"]);
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["v"], 1);
        v["proposals"]["open"].clone()
    };
    assert_eq!(open(), 0);
    let (code, _, err) = thrust(
        r.path(),
        &db,
        &[
            "task",
            "propose",
            "--title",
            "More",
            "--acceptance",
            "ok",
            "--scope",
            "src/m.ts",
            "--reason",
            "r",
            "--session",
            "p",
        ],
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(open(), 1);
    let (_, out, _) = thrust(r.path(), &db, &["board", "show"]);
    assert!(out.contains("  proposals: 1 open\n"), "{out}");
}

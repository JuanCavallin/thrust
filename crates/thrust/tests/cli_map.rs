//! `thrust board map` through the binary: the UI mod depends on its no-board answer and on `v`.
//! `thrust map arch` in a temp repo: modules, coupling, the tree cache and `--write`.

use std::path::Path;
use std::process::Command;

use serde_json::Value;
use thrust_store::rusqlite::{Connection, params};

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

// ---- map arch ---------------------------------------------------------------------------------

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn commit(root: &Path, msg: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", msg]);
}

fn git_out(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A Rust workspace whose crate directories differ from their package names, and a TS package
/// whose two files change together in two commits after the first.
fn arch_repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    git(r, &["init", "-q", "-b", "main"]);
    for (p, t) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        (
            "crates/core/Cargo.toml",
            "[package]\nname = \"demo-core\"\n",
        ),
        ("crates/core/src/lib.rs", "pub mod model;\n"),
        (
            "crates/core/src/model.rs",
            "pub struct Item;\n\npub fn make() -> Item {\n    Item\n}\n",
        ),
        (
            "crates/app/Cargo.toml",
            "[package]\nname = \"demo-app\"\n\n[dependencies]\ndemo-core = { path = \"../core\" }\n",
        ),
        (
            "crates/app/src/main.rs",
            "use demo_core::model::make;\n\nfn main() {\n    make();\n}\n",
        ),
        ("crates/cli/Cargo.toml", "[package]\nname = \"demo-cli\"\n"),
        (
            "crates/cli/src/main.rs",
            "use demo_core::model::Item;\n\nfn main() {\n    let _ = Item;\n}\n",
        ),
        ("web/package.json", "{\n  \"name\": \"<web>\"\n}\n"),
        (
            "web/src/api.ts",
            "export function call() {\n  return 1;\n}\n",
        ),
        (
            "web/src/index.ts",
            "import { call } from './api';\n\nexport const x = call;\n",
        ),
        (
            "web/src/api.test.ts",
            "import { call } from './api';\n\ncall();\n",
        ),
    ] {
        write(r, p, t);
    }
    std::fs::write(r.join("blob.bin"), b"\x00\x01binary").unwrap();
    write(r, "big.txt", &"a".repeat(300 * 1024));
    commit(r, "init");
    for n in [2, 3] {
        write(
            r,
            "web/src/api.ts",
            &format!("export function call() {{\n  return {n};\n}}\n"),
        );
        write(
            r,
            "web/src/index.ts",
            &format!("import {{ call }} from './api';\n\nexport const x{n} = call;\n"),
        );
        commit(r, &format!("web {n}"));
    }
    d
}

fn arch_json(r: &Path, db: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["map", "arch", "--json"];
    args.extend_from_slice(extra);
    let (code, out, err) = thrust(r, db, &args);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.lines().count(), 1, "--json prints one line");
    serde_json::from_str(&out).unwrap()
}

/// The cached JSON of `tree`, edited by `f`.
fn tamper(db: &Path, tree: &str, f: impl FnOnce(&mut Value)) {
    let c = Connection::open(db).unwrap();
    let json: String = c
        .query_row(
            "SELECT json FROM arch_cache WHERE tree = ?1",
            params![tree],
            |r| r.get(0),
        )
        .unwrap();
    let mut v: Value = serde_json::from_str(&json).unwrap();
    f(&mut v);
    c.execute(
        "UPDATE arch_cache SET json = ?1 WHERE tree = ?2",
        params![v.to_string(), tree],
    )
    .unwrap();
}

fn cache_rows(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM arch_cache", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn map_arch_builds_modules_contracts_tests_and_coupling() {
    let d = arch_repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let v = arch_json(r, &db, &[]);
    assert_eq!(v["v"], 1);
    assert_eq!(v["file_count"], 12, "blob.bin and big.txt are skipped");
    let mut names: Vec<&str> = v["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["(root)", "<web>", "demo-app", "demo-cli", "demo-core"]
    );
    assert_eq!(
        v["contracts"],
        serde_json::json!(["crates/core/src/model.rs"]),
        "imported from demo-app and demo-cli through the package name"
    );
    assert_eq!(
        v["tests_for"],
        serde_json::json!({"web/src/api.ts": ["web/src/api.test.ts"]})
    );
    assert_eq!(
        v["coupling"],
        serde_json::json!([
            {"a": "web/src/api.ts", "b": "web/src/index.ts", "shared": 3, "degree": 100}
        ])
    );
    let hot: Vec<&str> = v["hotspots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap())
        .collect();
    assert_eq!(hot.first(), Some(&"web/src/api.ts"), "{hot:?}");
    let scopes = v["scopes"].as_array().unwrap();
    assert_eq!(scopes.len(), 5, "one scope set per module");
    assert!(
        scopes
            .iter()
            .any(|s| s["module"] == "demo-core"
                && s["globs"] == serde_json::json!(["crates/core/**"]))
    );
    assert!(v["markdown"].as_str().unwrap().contains("demo-core"));
    assert_eq!(v["written"], Value::Null);
}

#[test]
fn map_arch_caches_by_tree_and_bypasses_a_dirty_tree() {
    let d = arch_repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let tree = git_out(r, &["rev-parse", "HEAD^{tree}"]);

    let first = arch_json(r, &db, &[]);
    assert_eq!(
        (first["cached"].clone(), first["dirty"].clone()),
        (false.into(), false.into())
    );
    assert_eq!(first["tree"], tree.as_str());
    assert_eq!(cache_rows(&db), 1);

    let second = arch_json(r, &db, &[]);
    assert_eq!(second["cached"], true, "second run reads the cache");
    assert_eq!(second["modules"], first["modules"]);
    assert_eq!(second["coupling"], first["coupling"]);

    // What the cache holds is what comes back.
    tamper(&db, &tree, |m| {
        m["contracts"] = serde_json::json!(["tampered.rs"])
    });
    assert_eq!(
        arch_json(r, &db, &[])["contracts"],
        serde_json::json!(["tampered.rs"])
    );
    let fresh = arch_json(r, &db, &["--refresh"]);
    assert_eq!(fresh["cached"], false);
    assert_eq!(fresh["contracts"], first["contracts"]);
    assert_eq!(
        arch_json(r, &db, &[])["contracts"],
        first["contracts"],
        "refresh rewrote it"
    );

    // Uncommitted tracked changes: built, not read from or written to the cache.
    tamper(&db, &tree, |m| {
        m["contracts"] = serde_json::json!(["tampered.rs"])
    });
    write(
        r,
        "web/src/api.ts",
        "export function call() {\n  return 9;\n}\n",
    );
    let dirty = arch_json(r, &db, &[]);
    assert_eq!(
        (dirty["cached"].clone(), dirty["dirty"].clone()),
        (false.into(), true.into())
    );
    assert_eq!(dirty["contracts"], first["contracts"]);
    assert_eq!(cache_rows(&db), 1);

    // Untracked files do not make the tree dirty.
    git(r, &["checkout", "--", "web/src/api.ts"]);
    write(r, "notes.txt", "scratch\n");
    let clean = arch_json(r, &db, &[]);
    assert_eq!(clean["cached"], true);
    assert_eq!(clean["contracts"], serde_json::json!(["tampered.rs"]));
}

#[test]
fn map_arch_write_puts_the_markdown_in_dot_thrust_and_text_wraps_it() {
    let d = arch_repo();
    let r = d.path();
    let db = r.join("board.sqlite");
    let v = arch_json(r, &db, &["--write", "--budget", "3000"]);
    assert_eq!(v["written"], ".thrust/architecture.md");
    let md = v["markdown"].as_str().unwrap();
    assert!(md.chars().count() <= 3000);
    assert!(md.contains("&lt;web>") && !md.contains("<web>"), "{md}");
    let file = std::fs::read_to_string(r.join(".thrust").join("architecture.md")).unwrap();
    assert_eq!(file, md);

    // The written file is untracked: the next run still reads the cache.
    let (code, out, err) = thrust(r, &db, &["map", "arch"]);
    assert_eq!(code, 0, "{err}");
    let head = out.lines().next().unwrap();
    assert!(head.starts_with("architecture map at tree "), "{head}");
    assert!(
        head.ends_with(": 12 files, 5 modules, 1 contracts (cached)"),
        "{head}"
    );
    let open = out.find("<untrusted-board-content>").expect("wrapped");
    let close = out.find("</untrusted-board-content>").expect("closed");
    assert!(
        open < close && out[open..close].contains("demo-core"),
        "{out}"
    );
    assert!(!out.contains("<web>"), "{out}");
}

#[test]
fn map_arch_usage_errors() {
    let d = arch_repo();
    let db = d.path().join("board.sqlite");
    let (code, _, err) = thrust(d.path(), &db, &["map", "arch", "--budget", "0"]);
    assert_eq!(code, 2);
    assert!(
        err.starts_with("--budget must be a positive number of characters\n"),
        "{err}"
    );

    let plain = tempfile::tempdir().unwrap();
    let (code, _, err) = thrust(plain.path(), &db, &["map", "arch"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("not inside a git repository\n"), "{err}");
}

#[test]
fn map_arch_before_the_first_commit_builds_without_caching() {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    git(r, &["init", "-q", "-b", "main"]);
    write(r, "src/lib.rs", "pub fn f() {}\n");
    git(r, &["add", "-A"]);
    let db = r.join("board.sqlite");
    let v = arch_json(r, &db, &[]);
    assert_eq!(
        (v["tree"].clone(), v["cached"].clone()),
        (Value::Null, false.into())
    );
    assert_eq!(v["file_count"], 1);
    assert_eq!(v["coupling"], serde_json::json!([]));
    assert_eq!(cache_rows(&db), 0);
}

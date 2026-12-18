//! `tools/bench/check.mjs`, the bench fixture validator (tools/bench/FIXTURES.md): it runs over
//! the repo's fixtures, and on small Node fixtures built here it accepts a sound one and names
//! the fixture and the reason for each broken one. Without `node` the tests skip and say so;
//! check.mjs itself skips a fixture whose toolchain (python with pytest, cargo) is missing.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

/// The repo root, without the `\\?\` prefix Windows canonical paths carry (node rejects it).
fn repo() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

fn node_present() -> bool {
    let ok = Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("skipped: node is not installed, so tools/bench/check.mjs cannot run");
    }
    ok
}

fn check(args: &[&str]) -> Output {
    Command::new("node")
        .arg(repo().join("tools/bench/check.mjs"))
        .args(args)
        .output()
        .expect("node runs check.mjs")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn every_repo_fixture_passes_the_oracle_and_fails_the_noop() {
    if !node_present() {
        return;
    }
    let out = check(&[]);
    let t = text(&out);
    eprintln!("{t}");
    assert!(out.status.success(), "check.mjs failed:\n{t}");
    assert!(t.contains("check: "), "{t}");
}

const ADD_TODO: &str = "export function add(a, b) {\n  throw new Error(\"todo\");\n}\n";
const ADD_DONE: &str = "export function add(a, b) {\n  return a + b;\n}\n";
const HIDDEN: &str = "import { test } from \"node:test\";\nimport assert from \"node:assert/strict\";\nimport { add } from \"../src/add.mjs\";\n\ntest(\"adds\", () => assert.equal(add(1, 2), 3));\ntest(\"stays green\", () => assert.ok(true));\n";

/// A sound one-task Node fixture: one fail-to-pass and one pass-to-pass hidden test.
fn node_fixture(root: &Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    for d in ["repo/src", "hidden", "solution/src"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("repo/src/add.mjs"), ADD_TODO).unwrap();
    std::fs::write(dir.join("solution/src/add.mjs"), ADD_DONE).unwrap();
    std::fs::write(dir.join("hidden/hidden.test.mjs"), HIDDEN).unwrap();
    std::fs::write(dir.join("request.md"), "Implement add in src/add.mjs.\n").unwrap();
    let plan = json!({
        "request": "add",
        "tasks": [{"key": "add", "title": "add", "estimate": {"low": 2, "mode": 4, "high": 8}}]
    });
    std::fs::write(dir.join("plan.json"), plan.to_string()).unwrap();
    write_fixture(&dir, &fixture_json());
    dir
}

fn fixture_json() -> Value {
    json!({
        "schema": 2,
        "kind": "clear-single",
        "expectedRoute": "single",
        "strata": {
            "waveWidth": 1, "criticalPathShare": 1.0, "estTotalMin": 4, "coupling": 0,
            "files": 1, "loc": 1, "f2p": 1, "p2p": 1
        },
        "hiddenCount": 2,
        "caps": {"maxWallSec": 600, "maxCostUsd": 1.0},
        "own": ["node", "--version"],
        "hidden": ["node", "--test", "--test-reporter=tap", "tests/hidden.test.mjs"],
        "parse": "tap"
    })
}

fn write_fixture(dir: &Path, fx: &Value) {
    std::fs::write(dir.join("fixture.json"), fx.to_string()).unwrap();
}

fn check_root(root: &Path, fixture: &str) -> (bool, String) {
    let out = check(&["--root", root.to_str().unwrap(), "--fixture", fixture]);
    (out.status.success(), text(&out))
}

#[test]
fn a_sound_fixture_passes() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    node_fixture(tmp.path(), "good");
    let (ok, t) = check_root(tmp.path(), "good");
    assert!(ok, "{t}");
    assert!(t.contains("OK     good: no-op 1/2, oracle 2/2"), "{t}");
}

#[test]
fn a_noop_that_passes_fails_the_check() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = node_fixture(tmp.path(), "solved");
    std::fs::write(dir.join("repo/src/add.mjs"), ADD_DONE).unwrap();
    let mut fx = fixture_json();
    fx["strata"]["loc"] = json!(0);
    write_fixture(&dir, &fx);
    let (ok, t) = check_root(tmp.path(), "solved");
    assert!(!ok, "{t}");
    assert!(
        t.contains("FAIL   solved: no-op: hidden tests pass on the untouched repo"),
        "{t}"
    );
}

#[test]
fn a_broken_solution_fails_the_oracle() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = node_fixture(tmp.path(), "wrong");
    std::fs::write(
        dir.join("solution/src/add.mjs"),
        "export function add(a, b) {\n  return a - b;\n}\n",
    )
    .unwrap();
    let (ok, t) = check_root(tmp.path(), "wrong");
    assert!(!ok, "{t}");
    assert!(t.contains("FAIL   wrong: oracle: hidden tests fail"), "{t}");
}

#[test]
fn a_wrong_hidden_count_fails() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = node_fixture(tmp.path(), "count");
    let mut fx = fixture_json();
    fx["hiddenCount"] = json!(3);
    fx["strata"]["p2p"] = json!(2);
    write_fixture(&dir, &fx);
    let (ok, t) = check_root(tmp.path(), "count");
    assert!(!ok, "{t}");
    assert!(
        t.contains("hiddenCount is 3 but the hidden run has 2 tests"),
        "{t}"
    );
}

#[test]
fn incomplete_metadata_is_named() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = node_fixture(tmp.path(), "meta");
    let mut fx = fixture_json();
    fx["strata"]["f2p"] = json!(0);
    fx["strata"].as_object_mut().unwrap().remove("coupling");
    fx["kind"] = json!("clear-board");
    write_fixture(&dir, &fx);
    let (ok, t) = check_root(tmp.path(), "meta");
    assert!(!ok, "{t}");
    for want in [
        "FAIL   meta:",
        "a clear-board fixture expects route board",
        "strata.coupling is missing",
        "strata.f2p is 0",
    ] {
        assert!(t.contains(want), "missing {want:?} in:\n{t}");
    }
}

#[test]
fn strata_must_agree_with_the_plan() {
    if !node_present() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = node_fixture(tmp.path(), "strata");
    let mut fx = fixture_json();
    fx["strata"]["estTotalMin"] = json!(9);
    fx["strata"]["waveWidth"] = json!(2);
    write_fixture(&dir, &fx);
    let (ok, t) = check_root(tmp.path(), "strata");
    assert!(!ok, "{t}");
    assert!(
        t.contains("strata.waveWidth 2 but plan.json gives 1"),
        "{t}"
    );
    assert!(
        t.contains("strata.estTotalMin 9 but plan.json gives 4"),
        "{t}"
    );
}

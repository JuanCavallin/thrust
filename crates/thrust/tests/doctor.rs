//! `thrust doctor` through the binary. The Claude config dir and the `claude` binary are pointed at
//! temp paths, so the person's own settings and CLI are never read.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

const SECRET: &str = "sk-secret-do-not-print";

fn doctor(home: &Path, extra: &[(&str, &str)], args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.arg("doctor")
        .args(args)
        .current_dir(home)
        .env("THRUST_CLAUDE_HOME", home.join(".claude"))
        .env("THRUST_CLAUDE_BIN", home.join("no-claude-here"))
        .env("THRUST_CODEX_BIN", home.join("no-codex-here"))
        .env("THRUST_BOARD_DB", home.join("board.sqlite"));
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn settings(home: &Path, enabled: &str) {
    let dir = home.join(".claude");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        format!(r#"{{"theme":"dark","enabledPlugins":{enabled}}}"#),
    )
    .unwrap();
}

fn json(out: &str) -> Value {
    assert_eq!(out.lines().count(), 1, "--json prints one line: {out}");
    serde_json::from_str(out).unwrap()
}

#[test]
fn doctor_detects_both_plugins() {
    let home = tempfile::tempdir().unwrap();
    settings(
        home.path(),
        r#"{"thrust-board@thrust-local":true,"thrust-board@thrust-board":true,"thrust-board-ui@thrust-board":true}"#,
    );
    let (_, out, err) = doctor(home.path(), &[], &["--json"]);
    let v = json(&out);
    assert_eq!(v["plugins"]["node"], true, "{v} {err}");
    assert_eq!(v["plugins"]["rust"], true);
    assert_eq!(v["plugins"]["ui"], true);
    let warnings = v["warnings"].to_string();
    assert!(
        warnings.contains("claude plugin uninstall thrust-board@thrust-local"),
        "says what to do: {warnings}"
    );

    let (_, text, _) = doctor(home.path(), &[], &[]);
    assert!(text.contains("thrust-board@thrust-local"), "{text}");

    // Only this plugin: no warning about the Node one.
    settings(
        home.path(),
        r#"{"thrust-board@thrust-local":false,"thrust-board@thrust-board":true}"#,
    );
    let (_, out, _) = doctor(home.path(), &[], &["--json"]);
    let v = json(&out);
    assert_eq!(v["plugins"]["node"], false);
    assert_eq!(v["plugins"]["rust"], true);
    assert!(!v["warnings"].to_string().contains("thrust-local"), "{v}");
}

#[test]
fn doctor_reads_no_settings_when_absent() {
    let home = tempfile::tempdir().unwrap();
    let (_, out, _) = doctor(home.path(), &[], &["--json"]);
    let v = json(&out);
    assert_eq!(v["plugins"]["node"], false);
    assert_eq!(v["plugins"]["rust"], false);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["claude"]["found"], false);
    assert_eq!(v["mods"]["supported"], false);
    assert_eq!(v["db"]["exists"], false);
    assert!(
        !home.path().join("board.sqlite").exists(),
        "doctor must never create the DB"
    );
    assert_eq!(v["git"]["found"], true, "{v}");
    assert_eq!(v["git"]["ok"], true, "{v}");
}

#[test]
fn doctor_reports_db_version() {
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("board.sqlite");
    // Any command that opens the store read-write creates and migrates it.
    let st = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["board", "list", "--json"])
        .current_dir(home.path())
        .env("THRUST_BOARD_DB", &db)
        .output()
        .unwrap();
    assert!(db.exists(), "{st:?}");
    let (_, out, _) = doctor(home.path(), &[], &["--json"]);
    let v = json(&out);
    assert_eq!(v["db"]["exists"], true);
    assert_eq!(v["db"]["version"], thrust_store::SCHEMA_VERSION);
    assert_eq!(v["db"]["binaryVersion"], thrust_store::SCHEMA_VERSION);
    assert_eq!(v["db"]["writeLocked"], false);
}

#[test]
fn doctor_never_prints_secret_values() {
    let home = tempfile::tempdir().unwrap();
    let env = [("ANTHROPIC_API_KEY", SECRET), ("OPENAI_API_KEY", SECRET)];
    let (_, out, err) = doctor(home.path(), &env, &["--json"]);
    assert!(!out.contains(SECRET) && !err.contains(SECRET), "{out}{err}");
    let v = json(&out);
    let names = v["billingEnv"].to_string();
    assert!(names.contains("ANTHROPIC_API_KEY"), "{names}");
    assert!(names.contains("OPENAI_API_KEY"), "{names}");

    let (_, out, err) = doctor(home.path(), &env, &[]);
    assert!(!out.contains(SECRET) && !err.contains(SECRET), "{out}{err}");
    assert!(out.contains("ANTHROPIC_API_KEY"), "{out}");
}

#[test]
fn doctor_reports_dev_drive_as_recommendations_only() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("tgt");
    let cargo_home = home.path().join("cargo-home");
    let env = [
        ("CARGO_TARGET_DIR", target.to_str().unwrap()),
        ("CARGO_HOME", cargo_home.to_str().unwrap()),
    ];
    let (_, out, err) = doctor(home.path(), &env, &["--json"]);
    let v = json(&out);
    let d = &v["devDrive"];
    assert!(v["recommendations"].is_array(), "{v} {err}");
    // Recommendations never become warnings or errors.
    let warnings = v["warnings"].to_string() + &v["errors"].to_string();
    assert!(!warnings.contains("Dev Drive"), "{warnings}");
    if cfg!(windows) {
        let whats: Vec<&str> = d["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["what"].as_str().unwrap())
            .collect();
        assert_eq!(whats, ["worktrees", "target", "cargoHome"], "{d}");
        assert_eq!(d["paths"][1]["path"], target.to_str().unwrap());
        assert_eq!(d["paths"][2]["path"], cargo_home.to_str().unwrap());
        // The temp dir's volume is known even when it is not.
        assert!(d["paths"][0]["filesystem"].is_string(), "{d}");
        let (_, text, _) = doctor(home.path(), &env, &[]);
        assert!(text.contains("dev drive: enabled"), "{text}");
        assert!(text.contains("  target "), "{text}");
    } else {
        assert_eq!(d["paths"], serde_json::json!([]), "{d}");
        assert_eq!(d["enabled"], Value::Null);
    }
}

#[test]
fn doctor_reports_each_cli_on_its_own() {
    let home = tempfile::tempdir().unwrap();
    let (code, out, err) = doctor(home.path(), &[], &["--json"]);
    let v = json(&out);
    assert_eq!(v["claudeConnected"], false, "{v} {err}");
    assert_eq!(v["codexConnected"], false, "{v}");
    assert_eq!(v["codex"]["found"], false, "{v}");
    let (code2, text, _) = doctor(home.path(), &[], &[]);
    assert_eq!(code, code2);
    assert!(text.contains("codex:"), "{text}");
    assert!(text.contains("claude=false codex=false"), "{text}");
}

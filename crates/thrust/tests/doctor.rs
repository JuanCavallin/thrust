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

const GIB: u64 = 1 << 30;

#[test]
fn doctor_warns_when_the_build_volume_is_low_on_disk() {
    let home = tempfile::tempdir().unwrap();
    let low = (3 * GIB).to_string();
    // The repo's cargo config switches the check off for tests; these ask for the default.
    let env = [
        ("THRUST_TEST_DISK", low.as_str()),
        ("THRUST_MIN_FREE_DISK_GB", "10"),
    ];
    let (code, out, err) = doctor(home.path(), &env, &["--json"]);
    // A warning, not an error: the exit stays 0.
    assert_eq!(code, 0, "{out} {err}");
    let v = json(&out);
    assert_eq!(v["disk"]["freeBytes"], 3 * GIB, "{v}");
    assert_eq!(v["disk"]["minBytes"], 10 * GIB, "{v}");
    assert_eq!(v["disk"]["low"], true, "{v}");
    let warnings = v["warnings"].to_string();
    assert!(warnings.contains("low disk: 3G free"), "{warnings}");
    assert!(warnings.contains("THRUST_MIN_FREE_DISK_GB"), "{warnings}");
    let (_, text, _) = doctor(home.path(), &env, &[]);
    assert!(text.contains("disk: 3G free"), "{text}");
    assert!(text.contains("warning: low disk"), "{text}");
}

#[test]
fn doctor_stays_quiet_with_room_to_spare_or_with_the_check_off() {
    let home = tempfile::tempdir().unwrap();
    let roomy = (64 * GIB).to_string();
    let (_, out, _) = doctor(
        home.path(),
        &[
            ("THRUST_TEST_DISK", roomy.as_str()),
            ("THRUST_MIN_FREE_DISK_GB", "10"),
        ],
        &["--json"],
    );
    let v = json(&out);
    assert_eq!(v["disk"]["low"], false, "{v}");
    assert!(!v["warnings"].to_string().contains("low disk"), "{v}");

    // The threshold is the person's to move, or to switch off with 0.
    let tight = GIB.to_string();
    let (_, out, _) = doctor(
        home.path(),
        &[
            ("THRUST_TEST_DISK", tight.as_str()),
            ("THRUST_MIN_FREE_DISK_GB", "0"),
        ],
        &["--json"],
    );
    let v = json(&out);
    assert_eq!(
        (v["disk"]["low"].clone(), v["disk"]["minBytes"].clone()),
        (false.into(), 0.into())
    );
    let (_, out, _) = doctor(
        home.path(),
        &[
            ("THRUST_TEST_DISK", tight.as_str()),
            ("THRUST_MIN_FREE_DISK_GB", "1"),
        ],
        &["--json"],
    );
    assert_eq!(
        json(&out)["disk"]["low"],
        false,
        "1 GiB free meets a 1 GiB threshold"
    );
}

#[test]
fn doctor_reports_the_real_disk_when_nothing_is_faked() {
    let home = tempfile::tempdir().unwrap();
    // Debug builds read the fake when THRUST_TEST_MEM is set, so ask for neither.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    let out = cmd
        .args(["doctor", "--json"])
        .current_dir(home.path())
        .env("THRUST_CLAUDE_HOME", home.path().join(".claude"))
        .env("THRUST_CLAUDE_BIN", home.path().join("no-claude-here"))
        .env("THRUST_BOARD_DB", home.path().join("board.sqlite"))
        .env("THRUST_MIN_FREE_DISK_GB", "0")
        .env_remove("THRUST_TEST_MEM")
        .env_remove("THRUST_TEST_DISK")
        .output()
        .unwrap();
    let v = json(&String::from_utf8(out.stdout).unwrap());
    assert!(
        v["disk"]["freeBytes"].as_u64().is_some_and(|b| b > 0),
        "{v}"
    );
    assert_eq!(v["disk"]["low"], false);
}

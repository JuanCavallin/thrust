//! `.thrust/settings.json` through the binary: `board create` copies its board values onto the
//! board, `thrust run` refuses a value it cannot use, and `doctor` names each value's source.

mod gitrepo;

use std::process::{Command, Output, Stdio};

use gitrepo::*;
use serde_json::{Value, json};

const FULL: &str = r#"{"mode":"worktree","approval":"manual","autonomy":"bounded",
  "rails":{"fixLimit":1,"maxDepth":3,"maxChildren":2,"maxDescendants":9}}"#;

struct Env {
    repo: Repo,
}

impl Env {
    fn new(settings: Option<&str>) -> Env {
        let repo = Repo::new();
        if let Some(s) = settings {
            write(&repo.root, ".thrust/settings.json", s);
            commit_all(&repo.root, "settings");
        }
        Env { repo }
    }

    fn thrust(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_thrust"));
        c.args(args)
            .current_dir(&self.repo.root)
            .env("THRUST_BOARD_DB", self.repo.dir.path().join("board.sqlite"))
            .env("THRUST_CLAUDE_BIN", "thrust-no-such-claude")
            .env("THRUST_CODEX_BIN", "thrust-no-such-codex")
            .env("CLAUDE_CONFIG_DIR", self.repo.dir.path().join("claude"))
            .stdin(Stdio::null());
        for k in [
            "THRUST_JUDGE",
            "THRUST_VERIFIER",
            "THRUST_CONTINUATION",
            "THRUST_SUBAGENT_HINT",
        ] {
            c.env_remove(k);
        }
        c.envs(env.iter().copied()).output().unwrap()
    }

    fn create(&self, args: &[&str]) -> Output {
        let plan = self.repo.dir.path().join("plan.json");
        std::fs::write(
            &plan,
            json!({"version": 1, "title": "B", "verify": ["git", "--version"], "tasks": [
                {"key": "a", "title": "A", "writeScope": ["src/a/**"], "acceptance": "x", "dependsOnKeys": [], "workflowId": "default"}]})
            .to_string(),
        )
        .unwrap();
        let plan = plan.display().to_string();
        let mut all = vec!["board", "create", &plan, "--json"];
        all.extend(args);
        self.thrust(&all, &[])
    }

    fn meta(&self, key: &str) -> Option<String> {
        let db =
            thrust_store::rusqlite::Connection::open(self.repo.dir.path().join("board.sqlite"))
                .unwrap();
        db.query_row(
            "SELECT value FROM meta WHERE key LIKE ?1 || '%'",
            [key],
            |r| r.get(0),
        )
        .ok()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn board(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(0), "{}", text(out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["board"].clone()
}

#[test]
fn board_create_copies_the_settings_onto_the_board() {
    let env = Env::new(Some(FULL));
    let b = board(&env.create(&[]));
    assert_eq!(b["mode"], "worktree", "{b}");
    assert_eq!(b["mergeApproval"], "manual", "{b}");
    assert_eq!(env.meta("ui.fix_limit:").as_deref(), Some("1"));
    assert!(env.meta("reeval.autonomy:").unwrap().contains("bounded"));
    let limits = env.meta("tree.limits:").unwrap();
    assert!(limits.contains('9'), "{limits}");
}

#[test]
fn flags_beat_the_settings_and_no_settings_keep_the_old_defaults() {
    let env = Env::new(Some(FULL));
    let b = board(&env.create(&["--approval", "auto"]));
    assert_ne!(b["mergeApproval"], "manual", "{b}");
    // `approval` belongs to worktree boards, so a shared board leaves the setting alone.
    let b = board(&Env::new(Some(FULL)).create(&["--mode", "shared"]));
    assert!(b["mode"].is_null(), "shared is left out: {b}");
    assert_ne!(b["mergeApproval"], "manual", "{b}");

    let env = Env::new(None);
    let b = board(&env.create(&[]));
    assert!(b["mode"].is_null(), "shared is left out: {b}");
    assert_eq!(env.meta("ui.fix_limit:"), None);
    assert_eq!(env.meta("reeval.autonomy:"), None);
    assert_eq!(env.meta("tree.limits:"), None);
}

#[test]
fn a_setting_that_cannot_be_used_creates_no_board() {
    for (settings, names) in [
        ("{", ".thrust/settings.json"),
        (r#"{"mode":"both"}"#, ".thrust/settings.json mode:"),
        (r#"{"autonomy":"full"}"#, ".thrust/settings.json autonomy:"),
        (
            r#"{"rails":{"fixLimit":99}}"#,
            ".thrust/settings.json rails.fixLimit:",
        ),
    ] {
        let env = Env::new(Some(settings));
        let out = env.create(&[]);
        assert_ne!(out.status.code(), Some(0), "{settings}: {}", text(&out));
        assert!(text(&out).contains(names), "{settings}: {}", text(&out));
        let list = env.thrust(&["board", "list", "--json"], &[]);
        assert!(!text(&list).contains("b_"), "{}", text(&list));
    }
}

#[test]
fn a_run_refuses_settings_it_cannot_use() {
    for (settings, names) in [
        ("[]", ".thrust/settings.json"),
        (r#"{"rails":{"timeout":"soon"}}"#, "rails.timeout:"),
        (r#"{"rails":{"turnCap":-1}}"#, "rails.turnCap:"),
        (
            r#"{"experiments":{"adaptiveRoute":"maybe"}}"#,
            "experiments.adaptiveRoute:",
        ),
        (r#"{"experiments":{"judge":"on"}}"#, "experiments.judge:"),
    ] {
        let env = Env::new(Some(settings));
        // The run opens the database before it reads the settings.
        drop(
            thrust_store::Store::open(
                &env.repo.dir.path().join("board.sqlite"),
                thrust_store::OpenMode::ReadWrite,
            )
            .unwrap(),
        );
        let out = env.thrust(&["run", "--board", "b_none"], &[]);
        assert_eq!(out.status.code(), Some(1), "{settings}: {}", text(&out));
        assert!(text(&out).contains(names), "{settings}: {}", text(&out));
    }
}

#[test]
fn doctor_names_each_setting_and_its_source() {
    let env = Env::new(Some(
        r#"{"workers":"3","verifier":{"mode":"shadow"},"experiments":{"judge":"shadow"}}"#,
    ));
    let out = env.thrust(&["doctor", "--json"], &[("THRUST_JUDGE", "off")]);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = v["settings"].as_array().unwrap();
    let row = |name: &str| {
        rows.iter()
            .find(|r| r["name"] == name)
            .unwrap_or_else(|| panic!("no {name}: {rows:?}"))
    };
    assert_eq!(row("workers")["value"], "3");
    assert_eq!(row("run.mode")["value"], "default");
    assert_eq!(row("experiments.verifier")["value"], "shadow");
    assert_eq!(row("experiments.judge")["value"], "off");
    assert!(
        row("experiments.judge")["source"]
            .as_str()
            .unwrap()
            .contains("THRUST_JUDGE")
    );

    let env = Env::new(Some(r#"{"mode":"both"}"#));
    let out = env.thrust(&["doctor"], &[]);
    assert!(
        text(&out).contains(".thrust/settings.json mode:"),
        "{}",
        text(&out)
    );
    assert!(text(&out).contains("setting run.mode: default"));
}

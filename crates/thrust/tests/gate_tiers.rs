//! The tiered gate end to end (ADR 0001, T1 and T3): with settings `gate.interactive` set to
//! `tiered`, a headless worker runs the board's verify and check, its criteria's tests, the
//! repo's `.thrust/commands.json` (each with filter arguments), runner profiles and board
//! commands on its own task; what is still refused names a way forward.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    db: PathBuf,
    ids: Vec<(String, String)>,
}

fn git(args: &[&str], cwd: &Path) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn thrust(env: &Env, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&env.repo)
        .env("THRUST_BOARD_DB", &env.db)
        .output()
        .unwrap();
    assert!(out.status.success(), "thrust {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const SETTINGS: &str = r#"{"gate": {"interactive": "tiered"}}"#;

impl Env {
    /// A repo with `src/a.rs`; a running board whose verify is `cargo xtask verify` and check
    /// `just check`, with task `a` (scope `src/**`, criterion test `make test-gate`) claimed by
    /// session `w1` and task `b`; `.thrust/commands.json` declaring `npx biome check` and
    /// `cargo test -p {crate}`; and the tiered gate.
    fn new() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&["init", "-q", "-b", "main"], &repo);
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "init"], &repo);
        std::fs::create_dir_all(repo.join(".thrust")).unwrap();
        std::fs::write(
            repo.join(".thrust/commands.json"),
            json!({"lint": ["npx", "biome", "check"], "testRelated": ["cargo", "test", "-p", "{crate}"]})
                .to_string(),
        )
        .unwrap();
        std::fs::write(repo.join(".thrust/settings.json"), SETTINGS).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        let plan = json!({
            "request": "gate tiers",
            "verify": ["cargo", "xtask", "verify"],
            "check": ["just", "check"],
            "tasks": [
                {"key": "a", "title": "task a", "acceptance": "ok", "writeScope": ["src/**"],
                 "dependsOnKeys": [], "workflowId": "default",
                 "criteria": [{"id": "c1", "text": "gate", "test": "make test-gate"}]},
                {"key": "b", "title": "task b", "acceptance": "ok", "writeScope": ["docs/**"],
                 "dependsOnKeys": [], "workflowId": "default"},
            ],
        });
        std::fs::write(root.join("plan.json"), plan.to_string()).unwrap();
        let mut env = Env {
            db: root.join("board.sqlite"),
            root,
            repo,
            _tmp: tmp,
            ids: Vec::new(),
        };
        let plan_path = env.root.join("plan.json").display().to_string();
        let out = thrust(
            &env,
            &[
                "board",
                "create",
                &plan_path,
                "--session",
                "planner",
                "--json",
            ],
        );
        let v: Value = serde_json::from_str(&out).unwrap();
        env.ids = v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["key"].as_str().unwrap().to_owned(),
                    t["id"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        thrust(&env, &["board", "start"]);
        let a = env.id("a");
        thrust(&env, &["task", "claim", &a, "--session", "w1"]);
        env
    }

    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| k == key).unwrap().1.clone()
    }

    /// The headless hook's decision and reason for session `w1`.
    fn hook(&self, tool: &str, input: Value, cwd: &Path, agent: Option<&str>) -> (String, String) {
        let mut payload = json!({
            "session_id": "w1", "cwd": cwd.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input,
        });
        if let Some(a) = agent {
            payload["agent_id"] = json!(a);
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["hook", "PreToolUse"])
            .current_dir(cwd)
            .env("THRUST_BOARD_DB", &self.db)
            .env("THRUST_HEADLESS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(payload.to_string().as_bytes()).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let d = v["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap_or("none")
            .to_owned();
        assert_eq!(
            out.status.code(),
            Some(if d == "deny" { 2 } else { 0 }),
            "{payload}: {text}"
        );
        let reason = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        (d, reason)
    }

    fn shell(&self, tool: &str, command: &str) -> (String, String) {
        self.hook(tool, json!({ "command": command }), &self.repo, None)
    }

    fn expect(&self, tool: &str, want: &str, commands: &[String]) {
        let bad: Vec<String> = commands
            .iter()
            .filter_map(|c| {
                let (got, why) = self.shell(tool, c);
                (got != want).then(|| format!("{tool}: {c}: got {got} ({why})"))
            })
            .collect();
        assert!(bad.is_empty(), "want {want}:\n{}", bad.join("\n"));
    }
}

fn exe() -> String {
    env!("CARGO_BIN_EXE_thrust").replace('\\', "/")
}

/// C1: the board verify with filter arguments, the check, a criterion test, a commands.json
/// argv, `cargo fmt -p x`, runner profiles and quoted-exe board commands on the bound task.
#[test]
fn tiered_allows_declared_commands_profiles_and_board_calls() {
    let env = Env::new();
    let a = env.id("a");
    let exe = exe();
    let declared = vec![
        // The board's verify, with filter arguments, piped.
        "cargo xtask verify".to_owned(),
        "cargo xtask verify gate::tiers --nocapture 2>&1 | tail -40".to_owned(),
        "cargo xtask verify -- --test-threads=1".to_owned(),
        // The board's check.
        "just check".to_owned(),
        // A criterion's test.
        "make test-gate".to_owned(),
        "make test-gate -q 2>&1 | tail -5".to_owned(),
        // commands.json: lint with a path, testRelated with its `{crate}` filled in.
        "npx biome check src".to_owned(),
        "cargo test -p thrust-board --lib service::activity service::outcome 2>&1 | tail -40"
            .to_owned(),
        "cd src && make test-gate".to_owned(),
    ];
    let profiles = vec![
        "cargo fmt -p x".to_owned(),
        "cargo fmt -p thrust-core -- --check".to_owned(),
        "cargo clippy -p x --all-targets -- -D warnings".to_owned(),
        "cargo test -p thrust-board --test gate_tiers".to_owned(),
        "node --test src/".to_owned(),
        "pnpm test -- src/a.test.ts".to_owned(),
        "go test ./...".to_owned(),
        "python -m pytest -q src".to_owned(),
    ];
    let board = vec![
        format!("\"{exe}\" task note {a} \"red: stale asserts\" --session w1"),
        format!("\"{exe}\" task verify {a} --session w1"),
        format!("\"{exe}\" task claim {a} --session w1"),
        format!("\"{exe}\" task show {a} --session w1"),
        format!("\"{exe}\" task block {a} \"needs node\" --until needs:node --session w1"),
    ];
    env.expect("Bash", "allow", &declared);
    env.expect("Bash", "allow", &profiles);
    env.expect("Bash", "allow", &board);
    env.expect(
        "PowerShell",
        "allow",
        &[
            "cargo xtask verify 2>&1 | Select-Object -First 40".to_owned(),
            "& just check".to_owned(),
            format!("& \"{exe}\" task verify {a} --session w1"),
            format!("& \"{exe}\" task note {a} 'all green' --session w1"),
        ],
    );
    let (_, why) = env.shell("Bash", "just check");
    assert!(why.contains("declared command"), "{why}");

    // Only the tiered gate: with the default settings the declared commands are unknown.
    std::fs::remove_file(env.repo.join(".thrust/settings.json")).unwrap();
    env.expect("Bash", "deny", &declared);
    let (_, why) = env.shell("Bash", "cargo xtask verify");
    assert!(!why.contains("run the declared command"), "{why}");
    assert!(why.contains("leave this check to the merge gate"), "{why}");
    env.expect(
        "Bash",
        "deny",
        &[
            format!("\"{exe}\" task verify {a} --session w1"),
            format!("\"{exe}\" task claim {a} --session w1"),
        ],
    );
    // What the classifier knew before still passes.
    env.expect("Bash", "allow", &profiles[..4]);
    env.expect("Bash", "allow", &board[..1]);
}

/// C3: an unbound headless subagent that writes, a declared command run outside the worktree,
/// with a redirection or on another task: denied, with the T3 ways forward.
#[test]
fn tiered_still_denies_and_names_a_way_forward() {
    let env = Env::new();
    let (a, b) = (env.id("a"), env.id("b"));
    let exe = exe();

    // A subagent not bound to the task: neither an edit nor a declared command.
    let edit = env.repo.join("src/a.rs").display().to_string();
    let (d, why) = env.hook(
        "Edit",
        json!({"file_path": edit, "old_string": "a", "new_string": "b"}),
        &env.repo,
        Some("ag-x"),
    );
    assert_eq!(d, "deny", "{why}");
    assert!(why.contains("subagent that writes"), "{why}");
    let (d, why) = env.hook(
        "Bash",
        json!({"command": "cargo xtask verify"}),
        &env.repo,
        Some("ag-x"),
    );
    assert_eq!(d, "deny", "{why}");
    assert!(why.contains("subagent that writes"), "{why}");

    // A declared command run outside the worktree.
    let other = env.root.join("other");
    let (d, why) = env.hook(
        "Bash",
        json!({"command": "cargo xtask verify"}),
        &other,
        None,
    );
    assert_eq!(d, "deny", "{why}");
    assert!(why.contains("Ways forward"), "{why}");
    for cmd in [
        "cd ../other && cargo xtask verify",
        "make test-gate ../other",
    ] {
        let (d, why) = env.shell("Bash", cmd);
        assert_eq!(d, "deny", "{cmd}: {why}");
        assert!(why.contains("outside the worktree"), "{cmd}: {why}");
        assert!(why.contains("Ways forward"), "{cmd}: {why}");
    }

    // Redirections and options that write elsewhere: the reroute names the declared command.
    for cmd in [
        "cargo xtask verify > verify.log 2>&1",
        "cargo xtask verify --target-dir ../t",
    ] {
        let (d, why) = env.shell("Bash", cmd);
        assert_eq!(d, "deny", "{cmd}: {why}");
        for part in [
            "`cargo xtask verify`",
            "Edit/Write",
            &format!("task propose --update {a} --scope"),
            &format!("task block {a} \"<why>\" --until needs:cargo"),
        ] {
            assert!(why.contains(part), "{cmd}: {part}: {why}");
        }
        // This session is headless: it has no `run_check` tool to be sent to.
        assert!(!why.contains("run_check"), "{cmd}: {why}");
    }
    // A program nothing declares: the declared ones.
    let (d, why) = env.shell("Bash", "terraform apply");
    assert_eq!(d, "deny", "{why}");
    assert!(
        why.contains("`just check`") && why.contains("needs:terraform"),
        "{why}"
    );

    env.expect(
        "Bash",
        "deny",
        &[
            format!("\"{exe}\" task claim {b} --session w1"),
            format!("\"{exe}\" task verify {b} --session w1"),
            format!("\"{exe}\" task verify {a} --cwd ../other --session w1"),
            format!("\"{exe}\" task cancel {a} --session w1"),
            "make test-gate CC=x".to_owned(),
            "cargo xtask verify; rm docs/x.md".to_owned(),
            "cargo xtask verify && echo x > README.md".to_owned(),
        ],
    );
}

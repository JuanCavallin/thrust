//! The headless gate end to end on what workers run most (the read-only groups of
//! `thrust gate refusals`): formatting, their own task's board commands, `cd` into the
//! worktree, environment prefixes, printing variables and filtered pipelines.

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

impl Env {
    /// A repo with `README.md` and `src/a.rs`, a running board of `tasks` (key, scope), and
    /// task `a` claimed by session `w1`.
    fn new(tasks: &[(&str, &[&str])]) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&["init", "-q", "-b", "main"], &repo);
        std::fs::write(repo.join("README.md"), "r\n").unwrap();
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "init"], &repo);
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("other/x.rs"), "fn x() {}\n").unwrap();
        let plan = json!({
            "request": "gate",
            "tasks": tasks.iter().map(|(k, s)| json!({
                "key": k, "title": format!("task {k}"), "acceptance": "ok",
                "writeScope": s, "dependsOnKeys": [], "workflowId": "default",
            })).collect::<Vec<_>>(),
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

    /// The headless hook's decision on `command` for session `w1`.
    fn decide(&self, tool: &str, command: &str) -> String {
        let payload = json!({
            "session_id": "w1", "cwd": self.repo.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": tool,
            "tool_input": { "command": command },
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["hook", "PreToolUse"])
            .current_dir(&self.repo)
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
        // Headless, a deny blocks with exit 2; an allow exits 0.
        let code = out.status.code();
        assert_eq!(
            code,
            Some(if d == "deny" { 2 } else { 0 }),
            "{command}: {text}"
        );
        d
    }

    fn expect(&self, tool: &str, want: &str, commands: &[String]) {
        let bad: Vec<String> = commands
            .iter()
            .filter_map(|c| {
                let got = self.decide(tool, c);
                (got != want).then(|| format!("{tool}: {c}: got {got}"))
            })
            .collect();
        assert!(bad.is_empty(), "want {want}:\n{}", bad.join("\n"));
    }
}

fn all(cmds: &[&str]) -> Vec<String> {
    cmds.iter().map(|c| (*c).to_owned()).collect()
}

#[test]
fn formatting_checks_read_and_formatting_stays_in_the_worktree() {
    let env = Env::new(&[("a", &["src/**"])]);
    let checks = all(&[
        "cargo fmt --check",
        "cargo fmt --all --check",
        "cargo fmt --all -- --check",
        "cargo fmt -p thrust-core --check 2>&1 | head -30",
        "rustfmt --check --edition 2024 src/a.rs",
        "rustfmt --edition 2024 --emit stdout src/a.rs | diff src/a.rs - | head -50",
        // Formatting writes, but only inside the worktree.
        "cargo fmt",
        "cargo fmt --all",
        "cargo fmt -p thrust-core",
        "rustfmt --edition 2024 src/a.rs",
        "cd src && cargo fmt",
    ]);
    env.expect("Bash", "allow", &checks);
    env.expect(
        "PowerShell",
        "allow",
        &all(&[
            "cargo fmt --all --check 2>&1 | Select-Object -First 40",
            "cargo fmt --all; git diff --stat",
            "rustfmt --edition 2024 src/a.rs",
        ]),
    );
    env.expect(
        "Bash",
        "deny",
        &all(&[
            "rustfmt ../other/x.rs",
            "rustfmt --edition 2024 src/a.rs ../other/x.rs",
            "cd ../other && cargo fmt",
            "cargo fmt --manifest-path ../other/Cargo.toml",
            "rustfmt --config-path ../other src/a.rs",
            "rustfmt --emit files src/a.rs",
            "rustfmt --edition 2024 --emit stdout src/a.rs > README.md",
        ]),
    );
}

#[test]
fn own_task_board_commands_allowed_others_denied() {
    let env = Env::new(&[("a", &["src/**"]), ("b", &["docs/**"])]);
    let (a, b) = (env.id("a"), env.id("b"));
    let exe = env!("CARGO_BIN_EXE_thrust").replace('\\', "/");
    let ok = [
        format!("\"{exe}\" task show {a} --session w1"),
        format!("\"{exe}\" task show {a} --session w1 2>&1 | head -80"),
        format!("\"{exe}\" task note {a} \"red: stale asserts outside scope\" --session w1"),
        format!("\"{exe}\" task block {a} \"needs out-of-scope test edits\" --session w1"),
        format!(
            "\"{exe}\" task propose --title \"Update pins\" --acceptance \"tests pass\" --scope tests/x.rs --reason \"outside my scope\" --session w1"
        ),
        format!("\"{exe}\" task related --text \"gate\" --session w1"),
        format!("\"{exe}\" task done {a} --session w1"),
        format!("git status --short && \"{exe}\" task done {a} --session w1"),
    ];
    env.expect("Bash", "allow", &ok);
    env.expect(
        "PowerShell",
        "allow",
        &[
            format!("& \"{exe}\" task show {a} --session w1"),
            format!("& \"{exe}\" task note {a} 'all green' --session w1"),
            format!("& \"{exe}\" task show {a} --session w1 2>&1 | Select-Object -First 5"),
        ],
    );
    env.expect(
        "Bash",
        "deny",
        &[
            // Another task's id, or a command that is not the worker's.
            format!("\"{exe}\" task note {b} hi --session w1"),
            format!("\"{exe}\" task block {b} why --session w1"),
            format!("\"{exe}\" task show {b} --session w1"),
            format!("\"{exe}\" task claim {b} --session w1"),
            format!("\"{exe}\" task cancel {a} --session w1"),
            format!("\"{exe}\" board cancel --session w1"),
            format!("\"{exe}\" task note {a} hi --board x --session w1"),
            // Riding along: judged on its own.
            format!("\"{exe}\" task show {a} > README.md"),
            format!("\"{exe}\" task done {a}; rm README.md"),
            format!("thrust task done {a} --session w1"),
        ],
    );
    env.expect(
        "PowerShell",
        "deny",
        &[
            format!("& \"{exe}\" task note {b} hi --session w1"),
            format!("& \"{exe}\" task done {a}; Remove-Item README.md"),
            "& ./build.ps1".to_owned(),
        ],
    );
}

#[test]
fn cd_inside_the_worktree_then_allowed_commands() {
    let env = Env::new(&[("a", &["src/**"])]);
    let repo = env.repo.display().to_string().replace('\\', "/");
    env.expect(
        "Bash",
        "allow",
        &[
            format!("cd \"{repo}\" && git show --stat HEAD | head -60 && git log --oneline -3"),
            format!("cd \"{repo}\"; ls src; wc -l src/a.rs"),
            "cd src && ls && cat a.rs".to_owned(),
            "cd src && rm a.rs".to_owned(),
            "cd src && echo x > b.rs".to_owned(),
            "cd src && cargo test".to_owned(),
        ],
    );
    env.expect(
        "PowerShell",
        "allow",
        &all(&[
            "Set-Location src; Get-ChildItem",
            "cd src && Remove-Item a.rs",
        ]),
    );
    env.expect(
        "Bash",
        "deny",
        &all(&[
            // Out of the worktree, or out of scope from where the `cd` lands.
            "cd .. && ls",
            "cd ../other && cargo test",
            "cd src && rm ../README.md",
            "cd src && echo x > ../README.md",
            // After `;` a failed `cd` leaves the shell where it was: judged from both.
            "cd src; rm a.rs",
            "cd src || rm a.rs",
            // Not followed.
            "pushd src && ls",
            "cd src | rm a.rs",
            "cd $HOME && ls",
        ]),
    );
    env.expect(
        "PowerShell",
        "deny",
        &all(&["Set-Location ..; Get-ChildItem", "cd env: ; Remove-Item a"]),
    );
}

#[test]
fn env_prefixes_and_printed_variables() {
    let env = Env::new(&[("a", &["src/**"])]);
    env.expect(
        "Bash",
        "allow",
        &all(&[
            "echo \"$CARGO_TARGET_DIR\"",
            "git status --short; echo \"TARGET=$CARGO_TARGET_DIR\"",
            "echo \"exit ${PIPESTATUS[0]}\"",
            "printenv CARGO_TARGET_DIR",
            "export RUST_BACKTRACE=1 && git status",
            "RUST_LOG=debug CI=1 git status",
            "git log --oneline | head -5",
            "git diff | grep -v '^+++' | tail -n 20",
        ]),
    );
    env.expect(
        "PowerShell",
        "allow",
        &all(&[
            "Write-Output $env:CARGO_TARGET_DIR",
            "$env:CARGO_TARGET_DIR; git status --short",
            "git status; \"exit: $LASTEXITCODE\"",
            "$env:RUST_BACKTRACE=1; git status",
            "$env:RUST_BACKTRACE = '1'; git status",
            "git log --oneline | Select-Object -First 5",
        ]),
    );
    env.expect(
        "Bash",
        "deny",
        &all(&[
            "export GIT_DIR=../other && git status",
            "export CARGO_TARGET_DIR=src && cargo build",
            "CARGO_TARGET_DIR=src cargo build",
            "echo \"$(rm README.md)\"",
            "echo $[RUST_LOG]",
            "echo \"${PIPESTATUS[RUST_LOG]}\"",
            "cat \"$F\"",
        ]),
    );
    env.expect(
        "PowerShell",
        "deny",
        &all(&[
            "$env:GIT_DIR = '../other'; git status",
            "$env:CARGO_TARGET_DIR='src'; cargo build",
            "Write-Output \"$(Remove-Item README.md)\"",
            "Remove-Item $env:TEMP",
        ]),
    );
}

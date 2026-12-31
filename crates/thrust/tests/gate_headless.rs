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
        // The finish the runner's prompt asks for: tests, commit and done in one command.
        format!(
            "python -m pytest -q 2>&1 | tail -3 && git add src/a.py && git commit -q -m \"a: done\" && \"{exe}\" task done {a} --session w1"
        ),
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
            "sort -o \"$F\" a",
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

#[test]
fn commits_help_loops_and_reads_the_denied_run_needed() {
    let env = Env::new(&[("a", &["src/**"]), ("b", &["docs/**"])]);
    let (a, b) = (env.id("a"), env.id("b"));
    let exe = env!("CARGO_BIN_EXE_thrust").replace('\\', "/");
    let db = env.db.display().to_string().replace('\\', "/");
    let mut ok = all(&[
        // Staging and committing what the scope covers.
        "git add src/a.rs && git commit -q -m 'fix: a'",
        "git add -N src/a.rs; git status --short; git commit -m x -- src/a.rs",
        "git add src/a.rs && git commit -q -F - <<'EOF'\nfeat: a\n\nbody with $(rm README.md) and `x`\nEOF\ngit log --oneline -1",
        "git checkout HEAD~1 -- src/a.rs",
        "git branch -a --list 'feat/*'",
        "git stash list --format='%H %gs' | grep -i x",
        // Loops over read-only commands and sleep; a literal `$` ends a pattern.
        "for i in $(seq 1 5); do [ -s src/a.rs ] && break; sleep 5; done; echo waited",
        "until grep -qE \"error$|^done\" src/a.rs; do sleep 15; done",
        "for i in 1 2 3; do cargo test -p thrust-core 2>&1 | grep -E \"FAILED|panicked\" | head -30; echo \"--- iter $i\"; done",
        "cargo test -p thrust-core 2>&1 | grep -vE \"^test .* ok$\" | tail -80",
        "echo \"$(git rev-parse --short HEAD)\"",
        // Environment and home reads.
        "env | grep CARGO",
        "env THRUST_RUN_RESERVE=1M cargo test -p thrust-core",
        "ls ~/.thrust/ && wc -l ~/.thrust/gate-refusals.jsonl",
        "sqlite3 -readonly \"DBPATH\" \"SELECT id FROM tasks LIMIT 3\"",
        "cargo xtask ci",
        "cargo run -q -p xtask -- ci",
        "cargo xtask ci --brief",
        "cargo xtask brief",
        "cargo xtask brief --max-lines 50 -- test -p thrust-core plan::",
        "cargo run -q -p xtask -- brief -- test --workspace",
        "cargo clippy --manifest-path src/Cargo.toml --all-targets -- -D warnings",
    ]);
    ok.iter_mut().for_each(|c| *c = c.replace("DBPATH", &db));
    ok.extend([
        // This binary: usage by path or by name, the board's reads, a proposal on its own task.
        format!("\"{exe}\" task propose --help"),
        format!("\"{exe}\" task --help --session w1"),
        format!("\"{exe}\" help task 2>&1 | head -60"),
        "thrust task propose --help".to_owned(),
        format!("\"{exe}\" board show --json --session w1 | head -c 1500"),
        format!("\"{exe}\" task proposals --session w1"),
        format!("\"{exe}\" task propose --update {a} --scope \"docs/**\" --reason \"x\" --session w1"),
        format!("\"{exe}\" memory propose {a} --kind gotcha --title t --body b --paths src/a.rs --session w1"),
        // What a worker found outside its task, and its answer to what others found in it.
        format!("\"{exe}\" finding add --problem \"b is wrong\" --paths docs/b.md --evidence \"seen\" --blocking --session w1"),
        format!("\"{exe}\" finding take 3 --session w1"),
        format!("\"{exe}\" finding decline 3 --reason \"by design\" --session w1"),
        format!("\"{exe}\" finding show 3 --json --session w1"),
        format!("\"{exe}\" finding ls --session w1"),
    ]);
    env.expect("Bash", "allow", &ok);
    env.expect(
        "PowerShell",
        "allow",
        &[
            format!("& \"{exe}\" task propose --help"),
            "cargo clippy --all-targets -- -D warnings; if ($?) { cargo test --workspace 2>&1 | Select-String -Pattern \"FAILED$|panicked\" }".to_owned(),
            "git add src/a.rs; git commit -q -m @'\nfeat: a\n\nbody with \"$x\" and $(y)\n'@; git log --oneline -1".to_owned(),
            "Test-Path target; Get-ChildItem src | Where-Object Name -like 'a*'".to_owned(),
        ],
    );
    env.expect(
        "Bash",
        "deny",
        &[
            // Out of scope, sweeping or history-rewriting git.
            "git add README.md".to_owned(),
            "git add -A".to_owned(),
            "git add .".to_owned(),
            "git add src/a.rs README.md".to_owned(),
            "git commit -am x".to_owned(),
            "git commit --amend -m x".to_owned(),
            "git commit -m x README.md".to_owned(),
            "git checkout HEAD~1 -- README.md".to_owned(),
            "git push".to_owned(),
            "git reset --hard".to_owned(),
            "git clean -fd".to_owned(),
            "git checkout -- .".to_owned(),
            "git merge feat/x".to_owned(),
            "git stash apply".to_owned(),
            "git branch newbranch".to_owned(),
            "git -C ../other status".to_owned(),
            // A heredoc whose delimiter hides its end, or expands.
            "git commit -F - <<EOF\nm $(rm README.md)\nEOF".to_owned(),
            "cat <<'EOF'x\nhi\nEOF\nx\nrm README.md".to_owned(),
            "git commit -m x <<'EOF'\nhi".to_owned(),
            // Substitutions and loops that write, or move.
            "echo \"$(rm README.md)\"".to_owned(),
            "for i in $(rm README.md); do echo $i; done".to_owned(),
            "for i in 1 2; do rm README.md; done".to_owned(),
            "for i in 1 2; do cd src; ls; done".to_owned(),
            "for f in a b; do rm \"$f\"; done".to_owned(),
            "while true; do echo x > README.md; done".to_owned(),
            // sqlite3 that is not one read-only SELECT.
            "sqlite3 ~/.thrust/board.sqlite \"SELECT 1\"".to_owned(),
            "sqlite3 -readonly ~/.thrust/board.sqlite \".shell rm README.md\"".to_owned(),
            "sqlite3 -readonly ~/.thrust/board.sqlite \"SELECT writefile('x','y')\"".to_owned(),
            "sqlite3 -readonly ~/.thrust/board.sqlite \"SELECT 1; DELETE FROM tasks\"".to_owned(),
            "sqlite3 -readonly -cmd \".shell id\" ~/.thrust/board.sqlite \"SELECT 1\"".to_owned(),
            // A runner pointed away, or at the project's file-writing task.
            "cargo clippy --manifest-path ../other/Cargo.toml".to_owned(),
            "cargo xtask sync-skills".to_owned(),
            "cargo run -p xtask -- sync-skills".to_owned(),
            "cargo xtask brief -- install ripgrep".to_owned(),
            "cargo xtask brief -- test --manifest-path ../other/Cargo.toml".to_owned(),
            "cargo xtask brief --log ../secret.txt".to_owned(),
            "env GIT_DIR=../other git status".to_owned(),
            "env -i git status".to_owned(),
            // Redirects out of the scope or worktree stay denied.
            "cargo test > wait.log 2>&1".to_owned(),
            "cargo test > ../out.log 2>&1".to_owned(),
            // This binary on another task, or not for usage.
            format!("\"{exe}\" task propose --update {b} --scope x --session w1"),
            format!("\"{exe}\" memory propose {b} --kind gotcha --title t --body b --paths x --session w1"),
            format!("\"{exe}\" task propose --title x --help --session w1 --board other"),
            format!("\"{exe}\" task claim {b} --help; rm README.md"),
            format!("\"{exe}\" finding take 3 --session w2"),
            format!("\"{exe}\" finding take x --session w1"),
            format!("\"{exe}\" finding add --problem p --paths x --evidence e --board other --session w1"),
            "thrust task propose --title x --acceptance y --scope z --reason w".to_owned(),
            "thrust task done x".to_owned(),
        ],
    );
    env.expect(
        "PowerShell",
        "deny",
        &[
            "git add README.md; git commit -m x".to_owned(),
            "git commit -q -m @\"\nx\n\"@".to_owned(),
            "git commit -q -m @'\nx\n'@x".to_owned(),
            "git commit -q -m @'\nx".to_owned(),
            "cargo fmt --all; if ($?) { Remove-Item README.md }".to_owned(),
            "cargo fmt --all; if ($?) { cargo test".to_owned(),
            "if ($env:X) { Remove-Item README.md }".to_owned(),
            format!("& \"{exe}\" task note {b} hi --session w1"),
            format!("& \"{exe}\" task propose --update {b} --scope x"),
        ],
    );
}

/// Runs `thrust hook <event>` headless with `payload` (session `w1`, cwd the repo); returns
/// the exit code and the permission decision (`none` when there is none).
fn hook_event(env: &Env, event: &str, mut payload: Value) -> (i32, String) {
    payload["session_id"] = json!("w1");
    payload["cwd"] = json!(env.repo.display().to_string());
    payload["hook_event_name"] = json!(event);
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", event])
        .current_dir(&env.repo)
        .env("THRUST_BOARD_DB", &env.db)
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
    (out.status.code().unwrap_or(-1), d)
}

fn dispatch(env: &Env, prompt: &str) -> String {
    let (code, d) = hook_event(
        env,
        "PreToolUse",
        json!({ "tool_name": "Agent", "tool_input": {
            "description": "part", "subagent_type": "general-purpose", "prompt": prompt } }),
    );
    assert_eq!(code, if d == "deny" { 2 } else { 0 }, "{prompt}: {d}");
    d
}

fn start(env: &Env, agent: &str) {
    hook_event(
        env,
        "SubagentStart",
        json!({ "agent_id": agent, "agent_type": "general-purpose" }),
    );
}

fn write_as(env: &Env, agent: &str, path: &str) -> String {
    let file = env.repo.join(path).display().to_string();
    hook_event(
        env,
        "PreToolUse",
        json!({ "agent_id": agent, "tool_name": "Write",
            "tool_input": { "file_path": file, "content": "x" } }),
    )
    .1
}

/// Implementation subagents in one headless task: each writes only its tagged part, parts of
/// live subagents never overlap, and an untagged subagent may read but not write.
#[test]
fn scoped_subagents_write_only_their_part() {
    let env = Env::new(&[("a", &["src/**"])]);
    let a = env.id("a");

    let web = format!("Build the UI. [thrust-task:{a}] [thrust-scope:src/web/**]");
    assert_eq!(dispatch(&env, &web), "none");
    start(&env, "ag-web");
    assert_eq!(write_as(&env, "ag-web", "src/web/app.rs"), "allow");
    assert_eq!(write_as(&env, "ag-web", "src/api/routes.rs"), "deny");

    // A part overlapping a live subagent's is refused before anything is recorded.
    let nested = format!("More UI. [thrust-task:{a}] [thrust-scope:src/web/forms/**]");
    assert_eq!(dispatch(&env, &nested), "deny");
    // A part outside the task's scope is refused.
    let docs = format!("Docs. [thrust-task:{a}] [thrust-scope:docs/**]");
    assert_eq!(dispatch(&env, &docs), "deny");

    let api = format!("Build the API. [thrust-task:{a}] [thrust-scope:src/api/**]");
    assert_eq!(dispatch(&env, &api), "none");
    start(&env, "ag-api");
    assert_eq!(write_as(&env, "ag-api", "src/api/routes.rs"), "allow");
    assert_eq!(write_as(&env, "ag-api", "src/web/app.rs"), "deny");

    // A task tag alone claims the whole task, which overlaps the live parts.
    assert_eq!(
        dispatch(&env, &format!("All of it. [thrust-task:{a}]")),
        "deny"
    );

    // Untagged: reads pass, writes are refused with how to tag.
    assert_eq!(dispatch(&env, "Look around."), "none");
    start(&env, "ag-look");
    let (_, read) = hook_event(
        &env,
        "PreToolUse",
        json!({ "agent_id": "ag-look", "tool_name": "Read",
            "tool_input": { "file_path": env.repo.join("src/a.rs").display().to_string() } }),
    );
    assert_ne!(read, "deny");
    assert_eq!(write_as(&env, "ag-look", "src/a.rs"), "deny");

    // The worker itself keeps the whole task scope.
    let (_, own) = hook_event(
        &env,
        "PreToolUse",
        json!({ "tool_name": "Write", "tool_input": {
            "file_path": env.repo.join("src/a.rs").display().to_string(), "content": "x" } }),
    );
    assert_eq!(own, "allow");

    // Once the UI subagent stops, its part is free again.
    hook_event(
        &env,
        "SubagentStop",
        json!({ "agent_id": "ag-web", "agent_type": "general-purpose" }),
    );
    assert_eq!(dispatch(&env, &nested), "none");
}

/// `mktemp` and `cp` into the task's scope or into that temp folder are readable parts of a
/// compound command.
#[test]
fn compound_commands_with_a_temp_folder() {
    let env = Env::new(&[("a", &["src/**"])]);
    env.expect(
        "Bash",
        "allow",
        &all(&[
            "d=$(mktemp -d) && cp src/a.rs \"$d\"/ && git status",
            "d=\"$(mktemp -d)\" && cp -r README.md src \"$d\" && git status",
            "f=$(mktemp) && cp README.md \"$f\"",
            "export RUST_BACKTRACE=1 && d=$(mktemp -d) && cp README.md ${d}/r.md && cp \"$d/r.md\" src/b.rs",
            "cp src/a.rs src/b.rs && d=$(mktemp -d) && cp src/b.rs $d",
        ]),
    );
    env.expect(
        "Bash",
        "deny",
        &all(&[
            // Outside the scope, through or past the temp folder.
            "d=$(mktemp -d) && cp src/a.rs \"$d\" && cp src/a.rs README.md",
            "d=$(mktemp -d) && cp README.md \"$d\" && cp \"$d/README.md\" ./",
            "d=$(mktemp -d) && cp src/a.rs \"$d/../x\"",
            "d=$(mktemp -d) && cp src/a.rs \"$d\"-x",
            // The variable may be empty or changed by then.
            "d=$(mktemp -d); cp src/a.rs \"$d\"/",
            "true || d=$(mktemp -d) && cp src/a.rs \"$d\"/",
            "export d=$(mktemp -d) && cp src/a.rs \"$d\"/",
            "d=$(mktemp -d) && unset d && cp src/a.rs \"$d\"/",
            "d=$(mktemp -d) && read d && cp src/a.rs \"$d\"/",
            "d='$(mktemp -d)' && cp src/a.rs \"$d\"/",
            "d=$(mktemp -d)/.. && cp src/a.rs \"$d\"/",
            "d=$(mktemp -d -p .) && cp src/a.rs \"$d\"/",
            "PATH=$(mktemp -d) && cp src/a.rs \"$PATH\"/git && git status",
            "cp src/a.rs \"$d\"/",
            // A copied tree may hold links out of the folder.
            "d=$(mktemp -d) && cp -r src \"$d\" && cp README.md \"$d/src/link\"",
            // Not part of this: other writers, and what cannot be read.
            "d=$(mktemp -d) && cp -r src \"$d\" '$d'",
            "d=$(mktemp -d) && mv src/a.rs \"$d\"",
            "d=$(mktemp -d) && rm -rf \"$d\"",
            "d=$(mktemp -d) && echo x > \"$d/x\"",
            "d=$(mktemp -d) && cp src/a.rs '$d'/",
            "d=$(mktemp -d) && cd \"$d\" && cargo test",
            "export FOO=bar && git status",
        ]),
    );
}

//! The scope gate end to end: `thrust hook PreToolUse` on a real repo and board.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    db: PathBuf,
    /// Task ids by plan key.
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
    /// A repo with `README.md` and `package.json`, and a running board of `tasks` (key,
    /// scope) created by `creator`.
    fn new(tasks: &[(&str, &[&str])], creator: &str) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
        let repo = root.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&["init", "-q", "-b", "main"], &repo);
        if !cfg!(any(windows, target_os = "macos")) {
            // Judge like a case-insensitive filesystem (spec §9.1) on every OS.
            git(&["config", "core.ignorecase", "true"], &repo);
        }
        std::fs::write(repo.join("README.md"), "r\n").unwrap();
        std::fs::write(repo.join("package.json"), "{}\n").unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.ts"), "a\n").unwrap();
        git(&["add", "-A"], &repo);
        git(&["commit", "-q", "-m", "init"], &repo);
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
                creator,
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
        env
    }

    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| k == key).unwrap().1.clone()
    }

    fn claim(&self, session: &str, key: &str) {
        let id = self.id(key);
        thrust(self, &["task", "claim", &id, "--session", session]);
    }

    /// Runs the hook; returns (exit, stdout).
    fn pre(
        &self,
        session: &str,
        tool: &str,
        input: Value,
        extra: &[(&str, &str)],
    ) -> (i32, String) {
        self.pre_at(&self.repo, session, tool, input, extra)
    }

    fn pre_at(
        &self,
        cwd: &Path,
        session: &str,
        tool: &str,
        input: Value,
        extra: &[(&str, &str)],
    ) -> (i32, String) {
        let payload = json!({
            "session_id": session, "cwd": cwd.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input,
        });
        hook_raw(&self.db, cwd, "PreToolUse", &payload.to_string(), extra)
    }
}

fn hook_raw(
    db: &Path,
    cwd: &Path,
    event: &str,
    stdin: &str,
    extra: &[(&str, &str)],
) -> (i32, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_thrust"));
    cmd.args(["hook", event])
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", db)
        .env_remove("THRUST_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).trim().to_owned(),
    )
}

fn edit(path: &str) -> Value {
    json!({ "file_path": path, "old_string": "a", "new_string": "b" })
}

fn decision(out: &str) -> Option<String> {
    let v: Value = serde_json::from_str(out).ok()?;
    v["hookSpecificOutput"]["permissionDecision"]
        .as_str()
        .map(str::to_owned)
}

const HEADLESS: &[(&str, &str)] = &[("THRUST_HEADLESS", "1")];

#[test]
fn gate_denies_outside_scope() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    env.claim("w1", "a");
    let (code, out) = env.pre("w1", "Edit", edit("src/b.ts"), &[]);
    assert_eq!(code, 0);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(
        out.contains("outside the writeScope") && out.contains("src/a.ts"),
        "{out}"
    );
    // Write and absolute paths too.
    let abs = env.repo.join("README.md").display().to_string();
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": abs, "content": "x"}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"));
    // Headless: a deny blocks with exit 2.
    let (code, out) = env.pre("w1", "Edit", edit("src/b.ts"), HEADLESS);
    assert_eq!((code, decision(&out).as_deref()), (2, Some("deny")));
}

/// Benchmark runs' denials: `mkdir -p <dir>` before writing a file. An empty directory never
/// lands, so only containment and protected names apply; the file written after is judged.
#[test]
fn mkdir_inside_the_worktree_is_allowed_headless() {
    let env = Env::new(&[("a", &["src/a.ts", "lib/new/b.ts"])], "planner");
    env.claim("w1", "a");
    for cmd in [
        "mkdir -p src && cat > src/a.ts <<'EOF'\nx\nEOF",
        "mkdir -p lib/new",
        "mkdir lib",
        "mkdir -p src lib/new",
        "mkdir -p x && cat > src/a.ts <<'EOF'\nx\nEOF",
        "mkdir -p other/deep",
    ] {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (0, Some("allow")),
            "{cmd}: {out}"
        );
    }
    for cmd in [
        "mkdir -p x && cat > src/b.ts <<'EOF'\nx\nEOF",
        "mkdir -p ../outside",
        "mkdir -p .git/hooks",
        "mkdir -p .claude/x",
        "mkdir CLAUDE.md",
    ] {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
}

#[test]
fn gate_allows_inside_scope_noopinion_interactive() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    assert_eq!(
        env.pre("w1", "Edit", edit("src/a.ts"), &[]),
        (0, String::new())
    );
    let (code, out) = env.pre("w1", "Edit", edit("src/a.ts"), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (0, Some("allow")),
        "{out}"
    );
    // A read-only shell command: no opinion interactive, allow headless.
    let bash = json!({"command": "cargo test && git status"});
    assert_eq!(env.pre("w1", "Bash", bash.clone(), &[]), (0, String::new()));
    let (_, out) = env.pre("w1", "Bash", bash, HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"));
    // Shell write targets get the same check.
    let (_, out) = env.pre(
        "w1",
        "Bash",
        json!({"command": "echo x > src/new.ts"}),
        HEADLESS,
    );
    assert_eq!(decision(&out).as_deref(), Some("allow"));
    let (_, out) = env.pre("w1", "Bash", json!({"command": "echo x > ../y"}), &[]);
    assert!(out.contains("outside the worktree"), "{out}");
    let (_, out) = env.pre(
        "w1",
        "PowerShell",
        json!({"command": "Remove-Item -Force README.md"}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"));
}

/// The runner's prompt tells a headless worker to run `<thrust> task done <id> --session <sid>`.
/// That exact call is allowed (it writes only the board DB); anything riding on it is not.
#[test]
fn headless_worker_may_run_its_own_task_done() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let id = env.id("a");
    let exe = env!("CARGO_BIN_EXE_thrust").replace('\\', "/");
    let done = format!("\"{exe}\" task done {id} --session w1");
    let (_, out) = env.pre("w1", "Bash", json!({ "command": done }), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    let (_, out) = env.pre(
        "w1",
        "PowerShell",
        json!({ "command": format!("& {done}") }),
        HEADLESS,
    );
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    for bad in [
        format!("{done}; rm README.md"),
        format!("{done} > README.md"),
        format!("\"{exe}\" board cancel --session w1"),
        format!("thrust task done {id} --session w1"),
    ] {
        let (_, out) = env.pre("w1", "Bash", json!({ "command": bad }), HEADLESS);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{bad}: {out}");
    }
}

#[test]
fn gate_backslash_and_case_variants() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    env.claim("w1", "a");
    let mut same = vec!["src/A.ts", "./src/a.ts", "SRC/a.ts"];
    if cfg!(windows) {
        same.push(r"SRC\a.ts");
        same.push(r".\src\A.ts");
    }
    for p in same {
        let (_, out) = env.pre("w1", "Edit", edit(p), HEADLESS);
        assert_eq!(decision(&out).as_deref(), Some("allow"), "{p}: {out}");
    }
    for p in ["src/b.ts", "SRC/B.ts", "src/a.ts/../b.ts"] {
        let (_, out) = env.pre("w1", "Edit", edit(p), &[]);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{p}: {out}");
    }
}

#[test]
fn gate_denies_protected() {
    let env = Env::new(&[("a", &["**"])], "planner");
    env.claim("w1", "a");
    for p in [
        ".git/config",
        ".claude/settings.json",
        ".codex/config.toml",
        ".agents/x.md",
        ".thrust/verify.json",
        "AGENTS.md",
        "CLAUDE.md",
        "docs/CLAUDE.md",
        ".GIT/hooks/pre-commit",
        "claude.md",
    ] {
        let (_, out) = env.pre("w1", "Write", json!({"file_path": p, "content": ""}), &[]);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{p}: {out}");
        assert!(out.contains("protected"), "{p}: {out}");
    }
    // Spellings that dodge containment.
    for p in [
        "~/x",
        r"\\server\share\x",
        "//./c:/x",
        r"\\?\C:\x",
        "C:x",
        "",
    ] {
        let (_, out) = env.pre(
            "w1",
            "Write",
            json!({"file_path": p, "content": ""}),
            HEADLESS,
        );
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{p:?}: {out}");
    }
    let (_, out) = env.pre("w1", "Edit", edit("src/ok.ts"), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"));
}

#[test]
fn gate_symlink_escape_denied() {
    let env = Env::new(&[("a", &["**"])], "planner");
    env.claim("w1", "a");
    let outside = env.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, env.repo.join("link")).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_dir(&outside, env.repo.join("link")).is_err() {
        eprintln!("skipped: creating a symlink needs Developer Mode or admin");
        return;
    }
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": "link/x.ts", "content": ""}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(out.contains("outside the worktree"), "{out}");
}

#[cfg(windows)]
#[test]
fn gate_junction_escape_denied() {
    let env = Env::new(&[("a", &["**"])], "planner");
    env.claim("w1", "a");
    let outside = env.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let ok = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(env.repo.join("jn"))
        .arg(&outside)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "mklink /J");
    for p in ["jn/x.ts", r"jn\deep\y.ts"] {
        let (_, out) = env.pre("w1", "Write", json!({"file_path": p, "content": ""}), &[]);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{p}: {out}");
        assert!(out.contains("outside the worktree"), "{out}");
    }
}

#[test]
fn gate_hot_file_literal_only() {
    let env = Env::new(
        &[("a", &["**"]), ("b", &["package.json", "src/**"])],
        "planner",
    );
    env.claim("w1", "a");
    let (_, out) = env.pre("w1", "Edit", edit("package.json"), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(out.contains("manifest or lockfile"), "{out}");
    env.claim("w2", "b");
    let (_, out) = env.pre("w2", "Edit", edit("package.json"), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
}

#[test]
fn gate_hot_file_create_inside_scope() {
    let env = Env::new(&[("a", &["tools/new/**"])], "planner");
    env.claim("w1", "a");
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": "tools/new/package.json", "content": "{}"}),
        HEADLESS,
    );
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    std::fs::create_dir_all(env.repo.join("tools/new")).unwrap();
    std::fs::write(env.repo.join("tools/new/package.json"), "{}").unwrap();
    let (_, out) = env.pre("w1", "Edit", edit("tools/new/package.json"), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

#[test]
fn headless_unknown_denies() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let cmd = json!({"command": "bash -c \"rm -rf src\""});
    let (code, out) = env.pre("w1", "Bash", cmd.clone(), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    assert!(out.contains("cannot tell"), "{out}");
    // Interactive: no opinion, so the normal permission prompt runs.
    assert_eq!(env.pre("w1", "Bash", cmd, &[]), (0, String::new()));
    // A tool input the gate cannot read is unknown too.
    let (code, _) = env.pre("w1", "Edit", json!({"old_string": "a"}), HEADLESS);
    assert_eq!(code, 2);
}

#[test]
fn headless_internal_error_denies() {
    let tmp = tempfile::tempdir().unwrap();
    // The DB path is a directory: no board database can be opened.
    let db = tmp.path().join("db-dir");
    std::fs::create_dir(&db).unwrap();
    let payload = json!({
        "session_id": "w1", "cwd": tmp.path().display().to_string(),
        "tool_name": "Edit", "tool_input": edit("x.ts"),
    })
    .to_string();
    let (code, out) = hook_raw(&db, tmp.path(), "PreToolUse", &payload, HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    // Unparseable stdin and a corrupt DB fail closed as well.
    let (code, out) = hook_raw(&db, tmp.path(), "PreToolUse", "{not json", HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    let bad = tmp.path().join("bad.sqlite");
    std::fs::write(&bad, b"this is not a sqlite file, not at all, no").unwrap();
    let (code, out) = hook_raw(&bad, tmp.path(), "PreToolUse", &payload, HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
}

#[test]
fn interactive_internal_error_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("db-dir");
    std::fs::create_dir(&db).unwrap();
    let payload = json!({
        "session_id": "w1", "cwd": tmp.path().display().to_string(),
        "tool_name": "Edit", "tool_input": edit("x.ts"),
    })
    .to_string();
    assert_eq!(
        hook_raw(&db, tmp.path(), "PreToolUse", &payload, &[]),
        (0, String::new())
    );
    assert_eq!(
        hook_raw(&db, tmp.path(), "PreToolUse", "{not json", &[]),
        (0, String::new())
    );
    let bad = tmp.path().join("bad.sqlite");
    std::fs::write(&bad, b"this is not a sqlite file, not at all, no").unwrap();
    assert_eq!(
        hook_raw(&bad, tmp.path(), "PreToolUse", &payload, &[]),
        (0, String::new())
    );
    let log = std::fs::read_to_string(tmp.path().join("board-hook.log")).unwrap();
    assert!(log.contains("\tPreToolUse\t"), "{log}");
}

#[test]
fn non_worker_no_opinion() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    // The planner holds nothing; nobody's tool calls are judged until they hold a task.
    for s in ["planner", "someone"] {
        assert_eq!(
            env.pre(s, "Edit", edit("README.md"), &[]),
            (0, String::new())
        );
        let bash = json!({"command": "rm -rf ."});
        assert_eq!(env.pre(s, "Bash", bash, &[]), (0, String::new()));
    }
    // Tools the gate does not judge stay unjudged, even for a worker.
    env.claim("w1", "a");
    assert_eq!(
        env.pre("w1", "Read", json!({"file_path": "README.md"}), &[]),
        (0, String::new())
    );
}

#[test]
fn ambiguous_task_denied_for_worker() {
    // The creator may claim twice (planners may hold several tasks).
    let env = Env::new(&[("a", &["src/a.ts"]), ("b", &["src/b.ts"])], "lead");
    env.claim("lead", "a");
    env.claim("lead", "b");
    let (_, out) = env.pre("lead", "Edit", edit("src/a.ts"), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(out.contains("ambiguous task"), "{out}");
}

/// Claude Code payloads captured from a real worktree subagent (tests/fixtures/hook-payloads),
/// re-pointed at this test's repo: SubagentStart binds the subagent to the task its Agent call
/// tagged, so the subagent's edits are judged against that task alone.
#[test]
fn subagent_calls_judged_against_bound_task() {
    let env = Env::new(&[("a", &["src/a.ts"]), ("b", &["src/b/**"])], "lead");
    env.claim("lead", "a");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hook-payloads");
    let load = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(fixtures.join(name)).unwrap()).unwrap()
    };
    // The worktree Claude Code made for the subagent.
    let wt = env.root.join("wt");
    git(
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            &wt.display().to_string(),
        ],
        &env.repo,
    );
    let repo_s = env.repo.display().to_string();
    let wt_s = wt.display().to_string();

    let mut agent = load("pretooluse-agent-worktree.json");
    agent["session_id"] = json!("lead");
    agent["cwd"] = json!(repo_s);
    agent["tool_input"]["prompt"] = json!(format!("Do b. [thrust-task:{}]", env.id("b")));
    let (code, out) = hook_raw(&env.db, &env.repo, "PreToolUse", &agent.to_string(), &[]);
    assert_eq!((code, out.as_str()), (0, ""));

    let mut start = load("subagentstart-worktree.json");
    start["session_id"] = json!("lead");
    start["cwd"] = json!(wt_s);
    assert_eq!(
        hook_raw(&env.db, &wt, "SubagentStart", &start.to_string(), &[]),
        (0, String::new())
    );

    let mut write = load("pretooluse-write-in-subagent.json");
    write["session_id"] = json!("lead");
    write["cwd"] = json!(wt_s);
    write["tool_input"]["file_path"] = json!(wt.join("src/b/new.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &wt, "PreToolUse", &write.to_string(), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    // The lead's other task is not the subagent's.
    write["tool_input"]["file_path"] = json!(wt.join("src/a.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &wt, "PreToolUse", &write.to_string(), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    // Without the agent id the call is the lead's own: b is its subagent's, so only a counts.
    let (_, out) = env.pre("lead", "Edit", edit("src/a.ts"), &[]);
    assert_eq!(out, "", "{out}");
    let (_, out) = env.pre("lead", "Edit", edit("src/b/x.ts"), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(out.contains("outside the writeScope"), "{out}");
}

/// A planner that dispatched tagged subagents holds their tasks (they share its session), but
/// its own writes, in the repo or outside it, are not work on them.
#[test]
fn planner_not_gated_by_its_subagents_tasks() {
    let env = Env::new(&[("a", &["src/a.ts"]), ("b", &["src/b/**"])], "lead");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hook-payloads");
    let load = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(fixtures.join(name)).unwrap()).unwrap()
    };
    let repo_s = env.repo.display().to_string();
    for (key, agent_id) in [("a", "agent-a"), ("b", "agent-b")] {
        let mut agent = load("pretooluse-agent-worktree.json");
        agent["session_id"] = json!("lead");
        agent["cwd"] = json!(repo_s);
        agent["tool_input"]["prompt"] = json!(format!("Do it. [thrust-task:{}]", env.id(key)));
        assert_eq!(
            hook_raw(&env.db, &env.repo, "PreToolUse", &agent.to_string(), &[]).0,
            0
        );
        let mut start = load("subagentstart-worktree.json");
        start["session_id"] = json!("lead");
        start["cwd"] = json!(repo_s);
        start["agent_id"] = json!(agent_id);
        hook_raw(&env.db, &env.repo, "SubagentStart", &start.to_string(), &[]);
    }
    let memory = env.root.join("memory").join("x.md").display().to_string();
    let (_, out) = env.pre(
        "lead",
        "Write",
        json!({"file_path": memory, "content": "x"}),
        &[],
    );
    assert_eq!(out, "", "{out}");
    let (_, out) = env.pre("lead", "Edit", edit("README.md"), &[]);
    assert_eq!(out, "", "{out}");
    // A subagent is still held to its own task.
    let mut write = load("pretooluse-write-in-subagent.json");
    write["session_id"] = json!("lead");
    write["cwd"] = json!(repo_s);
    write["agent_id"] = json!("agent-a");
    write["tool_input"]["file_path"] = json!(env.repo.join("src/b/x.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &env.repo, "PreToolUse", &write.to_string(), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

/// Two running boards in one repo: the newer ranks first. A subagent tagged with a task on
/// the older board is bound to it, held to its scope, and its events land on that board.
#[test]
fn subagent_bound_to_a_task_on_a_lower_ranked_board() {
    let env = Env::new(&[("a", &["src/a.ts"])], "lead");
    let plan = json!({
        "request": "second",
        "tasks": [{ "key": "c", "title": "task c", "acceptance": "ok",
            "writeScope": ["src/c/**"], "dependsOnKeys": [], "workflowId": "default" }],
    });
    let plan_path = env.root.join("plan2.json");
    std::fs::write(&plan_path, plan.to_string()).unwrap();
    let v: Value = serde_json::from_str(&thrust(
        &env,
        &[
            "board",
            "create",
            &plan_path.display().to_string(),
            "--session",
            "lead",
            "--json",
        ],
    ))
    .unwrap();
    let second = v["board"]["id"]
        .as_str()
        .or_else(|| v["id"].as_str())
        .unwrap()
        .to_owned();
    thrust(&env, &["board", "start", "--board", &second]);
    // By id, without --board: the task's own board, not the first-ranked one.
    env.claim("lead", "a");

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hook-payloads");
    let load = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(fixtures.join(name)).unwrap()).unwrap()
    };
    let repo_s = env.repo.display().to_string();
    let mut agent = load("pretooluse-agent-worktree.json");
    agent["session_id"] = json!("lead");
    agent["cwd"] = json!(repo_s);
    agent["tool_input"]["prompt"] = json!(format!("Do it. [thrust-task:{}]", env.id("a")));
    assert_eq!(
        hook_raw(&env.db, &env.repo, "PreToolUse", &agent.to_string(), &[]).0,
        0
    );
    let mut start = load("subagentstart-worktree.json");
    start["session_id"] = json!("lead");
    start["cwd"] = json!(repo_s);
    start["agent_id"] = json!("agent-a");
    hook_raw(&env.db, &env.repo, "SubagentStart", &start.to_string(), &[]);

    let store = thrust_store::Store::open(&env.db, thrust_store::OpenMode::ReadOnly).unwrap();
    let boards: Vec<String> = store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT DISTINCT e.board_id FROM events e WHERE e.type = 'agent.started'
                   AND e.session_id = 'lead'",
            )?;
            let rows = st.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<String>, _>>()?)
        })
        .unwrap();
    let first: String = store
        .read(|c| {
            Ok(c.query_row(
                "SELECT board_id FROM tasks WHERE id = ?1",
                [env.id("a")],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(boards, vec![first], "agent events land on the task's board");

    let mut write = load("pretooluse-write-in-subagent.json");
    write["session_id"] = json!("lead");
    write["cwd"] = json!(repo_s);
    write["agent_id"] = json!("agent-a");
    write["tool_input"]["file_path"] = json!(env.repo.join("src/a.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &env.repo, "PreToolUse", &write.to_string(), &[]);
    assert_eq!(decision(&out), None, "in scope: {out}");
    write["tool_input"]["file_path"] = json!(env.repo.join("src/c/x.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &env.repo, "PreToolUse", &write.to_string(), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

/// A message on the board of the task a session holds reaches it, though another open board of
/// the repo ranks first.
#[test]
fn prompt_delivers_the_held_tasks_board_inbox() {
    let env = Env::new(&[("a", &["src/a.ts"])], "lead");
    let first = env.id("a");
    thrust(
        &env,
        &[
            "msg",
            "send",
            "--to",
            "w1",
            "--session",
            "lead",
            "hello-from-a",
        ],
    );
    let plan = json!({
        "request": "second",
        "tasks": [{ "key": "c", "title": "task c", "acceptance": "ok",
            "writeScope": ["src/c/**"], "dependsOnKeys": [], "workflowId": "default" }],
    });
    let plan_path = env.root.join("plan2.json");
    std::fs::write(&plan_path, plan.to_string()).unwrap();
    let v: Value = serde_json::from_str(&thrust(
        &env,
        &[
            "board",
            "create",
            &plan_path.display().to_string(),
            "--session",
            "lead",
            "--json",
        ],
    ))
    .unwrap();
    let second = v["board"]["id"]
        .as_str()
        .or_else(|| v["id"].as_str())
        .unwrap()
        .to_owned();
    thrust(&env, &["board", "start", "--board", &second]);
    thrust(&env, &["task", "claim", &first, "--session", "w1"]);
    let payload = json!({
        "session_id": "w1", "cwd": env.repo.display().to_string(),
        "hook_event_name": "UserPromptSubmit", "prompt": "go",
    });
    let (_, out) = hook_raw(
        &env.db,
        &env.repo,
        "UserPromptSubmit",
        &payload.to_string(),
        &[],
    );
    assert!(out.contains("hello-from-a"), "{out}");
}

/// Review round 1 (u10-findings-r1.md): each bypass, end to end, headless.
#[test]
fn review_shell_bypasses_denied_headless() {
    let env = Env::new(&[("a", &["src/**", "docs/**"])], "planner");
    env.claim("w1", "a");
    std::fs::create_dir_all(env.repo.join("docs")).unwrap();
    std::fs::write(env.repo.join("docs/CLAUDE.md"), "x").unwrap();
    let bash = [
        "echo pwned >& ../../outside.txt",
        "cat x >&CLAUDE.md",
        "git diff --output=../../x",
        "git log --output=CLAUDE.md",
        "git config core.hooksPath ../h",
        "sed -i -es/x/y/ CLAUDE.md src/a.ts",
        "sed -i --expression=s/x/y/ ../../etc/f src/a.ts",
        "sort -o ../x a",
        "sed 's/a/b/w ../../x' src/a.ts",
        "GIT_WORK_TREE=../other git checkout -- src/a.ts",
        "LD_PRELOAD=./x.so ls",
        "echo x > docs/CLAUD?.md",
        "git checkout -- 'docs/*.md'",
        "cp -l CLAUDE.md src/c.md",
        "rm -rf docs",
    ];
    for cmd in bash {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
    let ps = [
        "Get-Item CLAUDE.md | Move-Item -Destination src/x.md",
        "Remove-Item * -Recurse -Force",
        "New-Item -ItemType HardLink -Path src/c.md -Value CLAUDE.md",
    ];
    for cmd in ps {
        let (code, out) = env.pre("w1", "PowerShell", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
    // A directory inside the scope with nothing protected in it is fine.
    std::fs::create_dir_all(env.repo.join("src/old")).unwrap();
    std::fs::write(env.repo.join("src/old/x.ts"), "x").unwrap();
    let (_, out) = env.pre("w1", "Bash", json!({"command": "rm -rf src/old"}), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    // Read-only commands say so.
    let (_, out) = env.pre("w1", "Bash", json!({"command": "git status"}), HEADLESS);
    assert!(out.contains("writes no file"), "{out}");
}

#[cfg(windows)]
#[test]
fn review_windows_name_tricks_denied() {
    let env = Env::new(&[("a", &["**"])], "planner");
    env.claim("w1", "a");
    for p in [
        "AGENTS.md.",
        "CLAUDE.md ",
        r".claude.\settings.json",
        "docs/CLAUDE.md::$DATA",
        "src/a.ts:hidden",
    ] {
        let (_, out) = env.pre("w1", "Write", json!({"file_path": p, "content": ""}), &[]);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{p:?}: {out}");
    }
    let (_, out) = env.pre(
        "w1",
        "PowerShell",
        json!({"command": "Set-Content AGENTS.md. x"}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    let (_, out) = env.pre(
        "w1",
        "PowerShell",
        json!({"command": r"New-Item -Force -Path .claude.\settings.json"}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

#[test]
fn review_hard_link_denied() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    std::fs::write(env.repo.join("CLAUDE.md"), "rules").unwrap();
    std::fs::hard_link(env.repo.join("CLAUDE.md"), env.repo.join("src/c.md")).unwrap();
    let (_, out) = env.pre("w1", "Edit", edit("src/c.md"), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    assert!(out.contains("hard-linked"), "{out}");
}

#[cfg(unix)]
#[test]
fn review_dotdot_after_symlink_denied() {
    let env = Env::new(&[("a", &["**"])], "planner");
    env.claim("w1", "a");
    let deep = env.root.join("outside/deep");
    std::fs::create_dir_all(&deep).unwrap();
    std::os::unix::fs::symlink(&deep, env.repo.join("link")).unwrap();
    // The kernel resolves `link/..` to `outside`, not to the repo.
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": "link/../escape", "content": ""}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": "nope/../x.ts", "content": ""}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

#[test]
fn review_headless_tools_off_the_safe_list_denied() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    for tool in ["Monitor", "mcp__fs__write_file", "mcp__thrust__shell", ""] {
        let (code, out) = env.pre("w1", tool, json!({"command": "x"}), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{tool}: {out}"
        );
        // Interactive: Claude Code's own permissions decide.
        assert_eq!(
            env.pre("w1", tool, json!({}), &[]),
            (0, String::new()),
            "{tool}"
        );
    }
    for tool in ["Read", "Grep", "TodoWrite"] {
        assert_eq!(
            env.pre("w1", tool, json!({}), HEADLESS),
            (0, String::new()),
            "{tool}"
        );
    }
    // A board tool gets an explicit allow: `claude -p` refuses an MCP tool no permission rule
    // grants.
    let tool = "mcp__plugin_thrust-board_thrust__task_done";
    let (code, out) = env.pre("w1", tool, json!({}), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (0, Some("allow")),
        "{tool}: {out}"
    );
    // Interactive: still Claude Code's own permissions.
    assert_eq!(
        env.pre("w1", tool, json!({}), &[]),
        (0, String::new()),
        "{tool}"
    );
    // Not a worker, headless: only the safe list runs (final review I1).
    let (code, out) = env.pre("planner", "Monitor", json!({}), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    assert_eq!(
        env.pre("planner", "Read", json!({}), HEADLESS),
        (0, String::new())
    );
}

/// Final review I1: a headless session holding no running task (never claimed, or its task
/// blocked mid-session) must not fall back to Claude Code's own permissions.
#[test]
fn headless_session_without_task_denied() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    // Never held a task.
    for (tool, input) in [
        ("Edit", edit("src/a.ts")),
        ("Write", json!({"file_path": "src/a.ts", "content": "x"})),
        ("Bash", json!({"command": "echo x > src/a.ts"})),
    ] {
        let (code, out) = env.pre("w9", tool, input, HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{tool}: {out}"
        );
        assert!(out.contains("holds no running task"), "{out}");
    }
    // Board tools write only the DB, which checks the role itself: explicitly allowed.
    let (code, out) = env.pre("w9", "mcp__thrust__task_note", json!({}), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (0, Some("allow")),
        "{out}"
    );
    // Held, then blocked mid-session.
    env.claim("w1", "a");
    let (_, out) = env.pre("w1", "Edit", edit("src/a.ts"), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    thrust(&env, &["task", "block", &env.id("a"), "stuck"]);
    let write = json!({"file_path": "src/a.ts", "content": "x"});
    let (code, out) = env.pre("w1", "Write", write.clone(), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    // Interactive: still no opinion.
    assert_eq!(env.pre("w1", "Write", write, &[]), (0, String::new()));
}

#[test]
fn review_headless_agent_dispatch_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = json!({
        "session_id": "w1", "cwd": tmp.path().display().to_string(),
        "tool_name": "Agent", "tool_input": {"prompt": "x", "description": "d"},
    })
    .to_string();
    // No DB.
    let db = tmp.path().join("none.sqlite");
    let (code, out) = hook_raw(&db, tmp.path(), "PreToolUse", &payload, HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    // Interactive: silent.
    assert_eq!(
        hook_raw(&db, tmp.path(), "PreToolUse", &payload, &[]),
        (0, String::new())
    );
    // A DB, but the cwd is in no repository.
    let env = Env::new(&[("a", &["src/**"])], "planner");
    let (code, out) = hook_raw(&env.db, tmp.path(), "PreToolUse", &payload, HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
}

#[test]
fn review_interactive_unresolvable_worktree_silent() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let outside = tempfile::tempdir().unwrap();
    let (code, out) = env.pre_at(outside.path(), "w1", "Edit", edit("x.ts"), &[]);
    assert_eq!((code, out.as_str()), (0, ""));
    let log = std::fs::read_to_string(env.root.join("board-hook.log")).unwrap();
    assert!(log.contains("outside any repository"), "{log}");
    let (code, out) = env.pre_at(outside.path(), "w1", "Edit", edit("x.ts"), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
}

/// Finding 15: an untagged Agent call waiting alongside a tagged one makes the next
/// SubagentStart ambiguous, so it binds to nothing.
#[test]
fn review_untagged_dispatch_does_not_take_a_tag() {
    let env = Env::new(&[("a", &["src/a.ts"]), ("b", &["src/b/**"])], "lead");
    env.claim("lead", "a");
    env.claim("lead", "b");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hook-payloads");
    let load = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(fixtures.join(name)).unwrap()).unwrap()
    };
    let repo_s = env.repo.display().to_string();
    let dispatch = |prompt: String| {
        let mut agent = load("pretooluse-agent-worktree.json");
        agent["session_id"] = json!("lead");
        agent["cwd"] = json!(repo_s);
        agent["tool_input"]["prompt"] = json!(prompt);
        let (code, _) = hook_raw(&env.db, &env.repo, "PreToolUse", &agent.to_string(), &[]);
        assert_eq!(code, 0);
    };
    dispatch(format!("Do b. [thrust-task:{}]", env.id("b")));
    dispatch("Look around, untagged.".into());
    let mut start = load("subagentstart-worktree.json");
    start["session_id"] = json!("lead");
    start["cwd"] = json!(repo_s);
    hook_raw(&env.db, &env.repo, "SubagentStart", &start.to_string(), &[]);
    let mut write = load("pretooluse-write-in-subagent.json");
    write["session_id"] = json!("lead");
    write["cwd"] = json!(repo_s);
    write["tool_input"]["file_path"] = json!(env.repo.join("src/b/new.ts").display().to_string());
    let (_, out) = hook_raw(&env.db, &env.repo, "PreToolUse", &write.to_string(), &[]);
    assert!(out.contains("ambiguous task"), "{out}");
}

/// Review round 2 (u10-findings-r2.md), end to end, headless.
#[test]
fn review2_bypasses_denied_headless() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let evil = env.root.join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(evil.join("CLAUDE.md"), "x").unwrap();
    let bash = [
        // C1.
        "git grep -nO\"sh -c 'echo pwned > ../../x'\" foo",
        "git grep --op=\"sh -c 'x'\" foo",
        // C2.
        "sed -n ':a;w ../../x' src/a.ts",
        // I1.
        "sed --in-place='../../../outside/*' -e 's/a/a/' src/a.ts",
        // I2: into an existing directory, with or without a trailing slash.
        "cp ../evil/CLAUDE.md src/",
        "cp ../evil/CLAUDE.md src",
        "cp -r ../x/.claude src/",
        // I3.
        "go test -coverprofile=../../CLAUDE.md ./...",
        "cargo test --config 'build.target-dir=\"../x\"'",
        "pytest -ocache_dir=../x",
        "tsc --noEmit --generateTrace ../x",
        "tsc --noEmit --tsBuildInfoFile ../x",
    ];
    for cmd in bash {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
    let (code, out) = env.pre(
        "w1",
        "PowerShell",
        json!({"command": r"Copy-Item ..\evil\CLAUDE.md src"}),
        HEADLESS,
    );
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    // A copy into the scope by the same route is fine.
    std::fs::write(env.root.join("evil/ok.ts"), "x").unwrap();
    let (_, out) = env.pre(
        "w1",
        "Bash",
        json!({"command": "cp ../evil/ok.ts src"}),
        HEADLESS,
    );
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
    // I4: only thrust's own MCP server names.
    for tool in [
        "mcp__evil-thrust__task_done",
        "mcp__thrustx__task_done",
        "mcp__plugin_x_thrust__msg_send",
    ] {
        let (code, _) = env.pre("w1", tool, json!({}), HEADLESS);
        assert_eq!(code, 2, "{tool}");
    }
    for tool in [
        "mcp__thrust__task_done",
        "mcp__plugin_thrust-board_thrust__msg_send",
    ] {
        // An explicit allow: `claude -p` refuses an MCP tool no permission rule grants.
        let (code, out) = env.pre("w1", tool, json!({}), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (0, Some("allow")),
            "{tool}: {out}"
        );
    }
}

/// A headless worker may propose tasks and list proposals; deciding them is planner-only.
#[test]
fn headless_worker_may_propose_but_not_decide() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    for tool in ["mcp__thrust__task_propose", "mcp__thrust__task_proposals"] {
        // An explicit allow: `claude -p` refuses an MCP tool no permission rule grants.
        let (code, out) = env.pre("w1", tool, json!({}), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (0, Some("allow")),
            "{tool}: {out}"
        );
    }
    for tool in ["mcp__thrust__task_accept", "mcp__thrust__task_dismiss"] {
        let (code, out) = env.pre("w1", tool, json!({}), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{tool}: {out}"
        );
    }
}

/// A headless worker may propose, list and show repo memory.
#[test]
fn headless_worker_may_use_memory_tools() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    for tool in [
        "mcp__thrust__memory_propose",
        "mcp__thrust__memory_ls",
        "mcp__thrust__memory_show",
    ] {
        // An explicit allow: `claude -p` refuses an MCP tool no permission rule grants.
        let (code, out) = env.pre("w1", tool, json!({}), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (0, Some("allow")),
            "{tool}: {out}"
        );
    }
}

/// A worker on a worktree-mode board whose session cwd is the main checkout (an Agent
/// subagent bound by `[thrust-task:<id>]`) edits files in the worktree `task start` made: the
/// gate judges them against that worktree, not as `.thrust/...` paths of the main checkout.
#[test]
fn started_worktree_is_the_gate_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = thrust_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&["init", "-q", "-b", "main"], &repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/a.ts"), "a\n").unwrap();
    git(&["add", "-A"], &repo);
    git(&["commit", "-q", "-m", "init"], &repo);
    let plan = json!({ "request": "gate", "tasks": [{
        "key": "a", "title": "task a", "acceptance": "ok", "writeScope": ["src/**"],
        "dependsOnKeys": [], "workflowId": "default",
    }]});
    std::fs::write(root.join("plan.json"), plan.to_string()).unwrap();
    let env = Env {
        db: root.join("board.sqlite"),
        root: root.clone(),
        repo: repo.clone(),
        _tmp: tmp,
        ids: Vec::new(),
    };
    let plan_path = root.join("plan.json").display().to_string();
    let v: Value = serde_json::from_str(&thrust(
        &env,
        &[
            "board",
            "create",
            &plan_path,
            "--session",
            "planner",
            "--mode",
            "worktree",
            "--target",
            "main",
            "--json",
        ],
    ))
    .unwrap();
    let id = v["tasks"][0]["id"].as_str().unwrap().to_owned();
    thrust(&env, &["board", "start"]);
    thrust(&env, &["task", "start", &id, "--session", "w1"]);
    let board = v["board"]["id"]
        .as_str()
        .or_else(|| v["id"].as_str())
        .unwrap();
    let short = thrust_board::service::merge::board_short(board);
    let wt = repo
        .join(".thrust")
        .join("worktrees")
        .join(format!("{short}-a"));
    assert!(wt.join("src/a.ts").is_file());

    let inside = wt.join("src/a.ts").display().to_string();
    let (code, out) = env.pre("w1", "Edit", edit(&inside), &[]);
    assert_eq!((code, out.as_str()), (0, ""), "{out}");
    let (code, out) = env.pre("w1", "Edit", edit(&inside), HEADLESS);
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{code} {out}");
    // Out of scope inside the worktree is still denied, and so is the main checkout.
    let readme = wt.join("README.md").display().to_string();
    let (_, out) = env.pre(
        "w1",
        "Write",
        json!({"file_path": readme, "content": "x"}),
        &[],
    );
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
    let main_file = repo.join("src/a.ts").display().to_string();
    let (_, out) = env.pre("w1", "Edit", edit(&main_file), &[]);
    assert_eq!(decision(&out).as_deref(), Some("deny"), "{out}");
}

/// M1: a recorded worktree that no longer exists denies a headless worker.
#[test]
fn review2_missing_recorded_worktree_denied_headless() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let gone = env.root.join("gone-worktree").display().to_string();
    let c = thrust_store::rusqlite::Connection::open(&env.db).unwrap();
    c.execute(
        "UPDATE tasks SET review_worktree = ?1 WHERE id = ?2",
        thrust_store::rusqlite::params![gone, env.id("a")],
    )
    .unwrap();
    drop(c);
    let (code, out) = env.pre("w1", "Edit", edit("src/a.ts"), HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    assert!(out.contains("no longer exists"), "{out}");
    // Interactive: the cwd's worktree, as before.
    assert_eq!(
        env.pre("w1", "Edit", edit("src/a.ts"), &[]),
        (0, String::new())
    );
}

/// Review round 3 (u10-findings-r3.md), end to end, headless.
#[test]
fn review3_bypasses_denied_headless() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let other = env.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("CLAUDE.md"), "x").unwrap();
    let bash = [
        // N1.
        "git log -1 --pretty --output=CLAUDE.md --format='%H'",
        "git diff --relative --output=../../x",
        // N2.
        "xxd src/a.ts ../../CLAUDE.md",
        // N3.
        "tsc --noEmit false",
        // N4: the destination is made a directory first.
        "mkdir src/x && cp ../other/CLAUDE.md src/x",
        // N5.
        "tsc @args.txt",
        "cargo clippy -- @args",
        // N6.
        "gradle test publish",
        "mvn test deploy",
        "dotnet test ../other/x.csproj",
        "pytest ../other",
        "tsc --noEmit -p ../other",
        // N7.
        "npx eslint --format ./evil.js src",
    ];
    for cmd in bash {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
    // Runners pointed inside the worktree, the root included, are fine.
    for cmd in [
        "pytest -q src",
        "go test ./...",
        "cargo test parser::x",
        "tsc --noEmit -p .",
    ] {
        let (_, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(decision(&out).as_deref(), Some("allow"), "{cmd}: {out}");
    }
}

/// Review round 4 (u10-findings-r4.md), end to end, headless.
#[test]
fn review4_bypasses_denied_headless() {
    let env = Env::new(&[("a", &["src/**"])], "planner");
    env.claim("w1", "a");
    let other = env.root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("CLAUDE.md"), "x").unwrap();
    for cmd in [
        // 1.
        "cd ../other && pytest",
        "cd ../other && git commit -am x",
        // 2.
        "dotnet test -- RunConfiguration.DotnetHostPath=/abs/other/tool",
        // 4: the destination exists as a file now, and may be a directory by the time
        // the copy runs.
        "rm src/a.ts && mkdir src/a.ts && cp ../other/CLAUDE.md src/a.ts",
        "cp ../other/CLAUDE.md src/a.ts",
        // 5.
        "pytest -- -p some_module",
    ] {
        let (code, out) = env.pre("w1", "Bash", json!({ "command": cmd }), HEADLESS);
        assert_eq!(
            (code, decision(&out).as_deref()),
            (2, Some("deny")),
            "{cmd}: {out}"
        );
    }
    std::fs::write(other.join("b.ts"), "x").unwrap();
    let (_, out) = env.pre(
        "w1",
        "Bash",
        json!({"command": "cp ../other/b.ts src/a.ts"}),
        HEADLESS,
    );
    assert_eq!(decision(&out).as_deref(), Some("allow"), "{out}");
}

/// Every deny and every undecided call lands in the refusal record; allows do not.
/// `thrust gate refusals` groups them by program and reason.
#[test]
fn refusals_are_recorded_and_grouped() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    env.claim("w1", "a");
    // Allowed: no record.
    env.pre("w1", "Edit", edit("src/a.ts"), HEADLESS);
    // Outside scope, interactive and headless.
    env.pre("w1", "Edit", edit("src/b.ts"), &[]);
    env.pre("w1", "Edit", edit("src/b.ts"), HEADLESS);
    // A directory stack change: undecided, so denied headless.
    let (code, _) = env.pre(
        "w1",
        "Bash",
        json!({"command": "pushd src && ls"}),
        HEADLESS,
    );
    assert_eq!(code, 2);

    let file = env.root.join("gate-refusals.jsonl");
    let lines: Vec<Value> = std::fs::read_to_string(&file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0]["kind"], "denied");
    assert_eq!(lines[0]["headless"], false);
    assert_eq!(lines[0]["tasks"], json!(["a"]));
    assert_eq!(lines[2]["tool"], "Bash");
    assert_eq!(lines[2]["input"], "pushd src && ls");

    let v: Value = serde_json::from_str(&thrust(&env, &["gate", "refusals", "--json"])).unwrap();
    assert_eq!(
        (v["total"].as_u64(), v["headless"].as_u64()),
        (Some(3), Some(2))
    );
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{v}");
    assert_eq!(groups[0]["program"], "Edit");
    assert_eq!(groups[0]["count"], 2);
    assert_eq!(groups[1]["program"], "pushd");

    // The text form keeps inputs inside the untrusted block.
    let text = thrust(&env, &["gate", "refusals"]);
    let open = text.find("<untrusted-board-content>").expect(&text);
    assert!(text.find("pushd src").unwrap() > open, "{text}");
    assert!(
        text.starts_with("gate refusals in the last 7d: 3 (2 headless)"),
        "{text}"
    );
}

fn patch(files: &[(&str, &str)]) -> Value {
    let body: String = files
        .iter()
        .map(|(op, path)| format!("*** {op} File: {path}\n+x\n"))
        .collect();
    json!({ "command": format!("*** Begin Patch\n{body}*** End Patch\n") })
}

#[test]
fn codex_apply_patch_judges_every_target_file() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    env.claim("w1", "a");
    let (code, out) = env.pre("w1", "apply_patch", patch(&[("Update", "src/a.ts")]), &[]);
    assert_eq!((code, decision(&out)), (0, None), "{out}");
    // One file out of scope denies the whole patch, whichever position it is in.
    for files in [
        [("Update", "src/a.ts"), ("Add", "src/b.ts")],
        [("Delete", "README.md"), ("Update", "src/a.ts")],
    ] {
        let (_, out) = env.pre("w1", "apply_patch", patch(&files), &[]);
        assert_eq!(decision(&out).as_deref(), Some("deny"), "{files:?}: {out}");
    }
    // A patch the gate cannot read fails closed for a headless worker.
    let bogus = json!({ "command": "*** Begin Patch\n*** Rename File: x\n*** End Patch\n" });
    let (code, out) = env.pre("w1", "apply_patch", bogus, HEADLESS);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
}

#[test]
fn headless_codex_hooks_act_as_the_runner_session() {
    let env = Env::new(&[("a", &["src/a.ts"])], "planner");
    env.claim("w1", "a");
    // Codex reports its own thread id; the runner's THRUST_SESSION is the claimant.
    let codex = &[
        ("THRUST_HEADLESS", "1"),
        ("THRUST_PROVIDER", "codex"),
        ("THRUST_SESSION", "w1"),
    ];
    let (code, out) = env.pre("codex-thread", "Edit", edit("src/b.ts"), codex);
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
    assert!(out.contains("outside the writeScope"), "{out}");
    let (_, out) = env.pre("codex-thread", "Edit", edit("src/a.ts"), codex);
    assert_ne!(decision(&out).as_deref(), Some("deny"), "{out}");
    // Without the runner's session a Codex worker is not trusted.
    let (code, out) = env.pre(
        "codex-thread",
        "Edit",
        edit("src/a.ts"),
        &[("THRUST_HEADLESS", "1"), ("THRUST_PROVIDER", "codex")],
    );
    assert_eq!(
        (code, decision(&out).as_deref()),
        (2, Some("deny")),
        "{out}"
    );
}

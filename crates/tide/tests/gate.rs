//! The scope gate end to end: `tide hook PreToolUse` on a real repo and board.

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

fn tide(env: &Env, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(args)
        .current_dir(&env.repo)
        .env("TIDE_BOARD_DB", &env.db)
        .output()
        .unwrap();
    assert!(out.status.success(), "tide {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

impl Env {
    /// A repo with `README.md` and `package.json`, and a running board of `tasks` (key,
    /// scope) created by `creator`.
    fn new(tasks: &[(&str, &[&str])], creator: &str) -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let root = tide_board::gate::contain::strip_verbatim(tmp.path().canonicalize().unwrap());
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
        let out = tide(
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
        tide(&env, &["board", "start"]);
        env
    }

    fn id(&self, key: &str) -> String {
        self.ids.iter().find(|(k, _)| k == key).unwrap().1.clone()
    }

    fn claim(&self, session: &str, key: &str) {
        let id = self.id(key);
        tide(self, &["task", "claim", &id, "--session", session]);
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tide"));
    cmd.args(["hook", event])
        .current_dir(cwd)
        .env("TIDE_BOARD_DB", db)
        .env_remove("TIDE_HEADLESS")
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

const HEADLESS: &[(&str, &str)] = &[("TIDE_HEADLESS", "1")];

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
        ".tide/verify.json",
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
        assert_eq!(
            env.pre(s, "Edit", edit("README.md"), HEADLESS),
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
    agent["tool_input"]["prompt"] = json!(format!("Do b. [tide-task:{}]", env.id("b")));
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
    // Without the agent id the lead's own call is ambiguous: it holds a and b.
    let (_, out) = env.pre("lead", "Edit", edit("src/a.ts"), &[]);
    assert!(out.contains("ambiguous task"), "{out}");
}

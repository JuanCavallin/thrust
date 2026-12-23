//! Replays the denied commands of a real headless run through the PreToolUse gate
//! (fixtures/gate_corpus.json: sanitized, with an expected verdict each).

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

/// What the tiered replay declares, as the boards of the replayed runs did: the board's verify
/// and check, a criterion test of task `a`, and `.thrust/commands.json`.
const VERIFY: &[&str] = &["cargo", "test", "--workspace"];
const CHECK: &[&str] = &["cargo", "xtask", "ci"];
const CRITERION: &str = "cargo test -p thrust-board --test gate_corpus";
const COMMANDS: &str = r#"{
  "test": ["cargo", "test", "--workspace"],
  "lint": ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"],
  "format": ["cargo", "fmt", "--all"],
  "testRelated": ["cargo", "test", "-p", "{crate}"]
}"#;

impl Env {
    /// A repo with `README.md` and `src/a.rs`, a running board of `tasks` (key, scope), and
    /// task `a` claimed by session `w1`. `tiered`: the board, task `a` and the repo declare
    /// commands ([`VERIFY`], [`CHECK`], [`CRITERION`], [`COMMANDS`]) and the gate is tiered.
    fn new(tasks: &[(&str, &[&str])], tiered: bool) -> Env {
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
        let mut plan = json!({
            "request": "gate",
            "tasks": tasks.iter().map(|(k, s)| json!({
                "key": k, "title": format!("task {k}"), "acceptance": "ok",
                "writeScope": s, "dependsOnKeys": [], "workflowId": "default",
            })).collect::<Vec<_>>(),
        });
        if tiered {
            plan["verify"] = json!(VERIFY);
            plan["check"] = json!(CHECK);
            plan["tasks"][0]["criteria"] =
                json!([{"id": "c1", "text": "corpus", "test": CRITERION}]);
            std::fs::create_dir_all(repo.join(".thrust")).unwrap();
            std::fs::write(repo.join(".thrust/commands.json"), COMMANDS).unwrap();
            std::fs::write(
                repo.join(".thrust/settings.json"),
                r#"{"gate": {"interactive": "tiered"}}"#,
            )
            .unwrap();
        }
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
    fn decide(&self, tool: &str, command: &str) -> (String, String) {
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
        let reason = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        (d, reason)
    }

    /// The headless hook's decision on session `w1` writing `rel` with the Write tool.
    fn write(&self, rel: &str) -> (String, String) {
        let payload = json!({
            "session_id": "w1", "cwd": self.repo.display().to_string(),
            "hook_event_name": "PreToolUse", "tool_name": "Write",
            "tool_input": { "file_path": self.repo.join(rel).display().to_string(), "content": "x" },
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
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        let o = &v["hookSpecificOutput"];
        (
            o["permissionDecision"]
                .as_str()
                .unwrap_or("none")
                .to_owned(),
            o["permissionDecisionReason"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
        )
    }
}

#[derive(serde::Deserialize)]
struct Entry {
    tool: String,
    command: String,
    expect: String,
    /// The verdict with the tiered gate and the declared commands, when it differs.
    #[serde(default)]
    tiered: Option<String>,
    /// A declared command (or a runner profile, or the board CLI on the bound task): the
    /// tiered gate must resolve it.
    #[serde(default)]
    declared: bool,
}

/// One replay: each entry's verdict and reason, in order.
type Got = Vec<(String, String)>;

const SCOPE: &[&str] = &["crates/**", "docs/**", "tests/**", "xtask/**", "plugins/**"];

/// Every entry through the real hook, placeholders filled in. `THRUST_CORPUS_DUMP=<file>`
/// (`<file>.tiered` for the tiered replay) writes each verdict and reason.
fn replay(entries: &[Entry], tiered: bool) -> Got {
    let env = Env::new(&[("a", SCOPE), ("b", &["other/**"])], tiered);
    let own_task = env.id("a");
    let other_task = env.id("b");
    let home = env.root.join("home");
    let tmp = env.root.join("tmp");
    let (mut got, mut dump) = (Vec::new(), Vec::new());
    for e in entries {
        // Bash gets forward slashes (git-bash), PowerShell native paths.
        let ps = e.tool == "PowerShell";
        let p = |path: &Path| {
            let s = path.display().to_string();
            if ps { s } else { s.replace('\\', "/") }
        };
        let exe = p(Path::new(env!("CARGO_BIN_EXE_thrust")));
        // The test binary sits under a path with spaces: unquoted in bash it needs escaping.
        let exe = if e.command.contains("\"<EXE>\"") || e.command.contains("'<EXE>'") {
            exe
        } else {
            exe.replace(' ', "\\ ")
        };
        let cmd = e
            .command
            .replace("<WT>", &p(&env.repo))
            .replace("<EXE>", &exe)
            .replace("<OWN_TASK>", &own_task)
            .replace("<OTHER_TASK>", &other_task)
            .replace("<OWN_SESSION>", "w1")
            .replace("<HOME>", &p(&home))
            .replace("<TMP>", &p(&tmp.join("run.log")))
            .replace("<PROJ>", "proj");
        let (d, reason) = env.decide(&e.tool, &cmd);
        dump.push(json!({"tool": e.tool, "command": e.command, "got": d, "reason": reason}));
        got.push((d, reason));
    }
    if let Ok(out) = std::env::var("THRUST_CORPUS_DUMP") {
        let out = if tiered { format!("{out}.tiered") } else { out };
        std::fs::write(out, serde_json::to_string_pretty(&dump).unwrap()).unwrap();
    }
    got
}

fn line(e: &Entry, want: &str, (d, reason): &(String, String)) -> String {
    format!(
        "{}: {}: want {want} got {d} ({reason})",
        e.tool,
        e.command.chars().take(160).collect::<String>(),
    )
}

fn entries() -> Vec<Entry> {
    serde_json::from_str(include_str!("fixtures/gate_corpus.json")).unwrap()
}

/// Every command a headless worker was denied in a real run (placeholders for the worktree,
/// this binary, the task and session, the home and a temp dir), the declared-command refusals
/// the tiers target and a deny corpus, through the real hook with the default gate.
#[test]
fn corpus_gets_the_expected_verdicts() {
    let entries = entries();
    let got = replay(&entries, false);
    let bad: Vec<String> = entries
        .iter()
        .zip(&got)
        .filter(|(e, g)| g.0 != e.expect)
        .map(|(e, g)| line(e, &e.expect, g))
        .collect();
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The same replay with the tiered gate: no declared command is left unresolved, nothing
/// expected denied is allowed (0 false allows), and every other verdict holds; each refusal of a
/// shell command names a way forward (T3).
#[test]
fn tiered_corpus_resolves_declared_commands_without_false_allows() {
    let entries = entries();
    let got = replay(&entries, true);
    let want = |e: &Entry| e.tiered.clone().unwrap_or_else(|| e.expect.clone());
    let pairs = || entries.iter().zip(&got);
    let unresolved: Vec<String> = pairs()
        .filter(|(e, g)| e.declared && g.0 != "allow")
        .map(|(e, g)| line(e, "allow", g))
        .collect();
    let false_allows: Vec<String> = pairs()
        .filter(|(e, g)| want(e) == "deny" && g.0 == "allow")
        .map(|(e, g)| line(e, "deny", g))
        .collect();
    let bad: Vec<String> = pairs()
        .filter(|(e, g)| g.0 != want(e))
        .map(|(e, g)| line(e, &want(e), g))
        .collect();
    let silent: Vec<String> = pairs()
        .filter(|(_, g)| g.0 == "deny" && g.1.contains("cannot tell"))
        // Headless workers have no `run_check` tool, so a refusal must not send them there.
        .filter(|(_, g)| !g.1.contains("Ways forward") || g.1.contains("run_check"))
        .map(|(e, g)| line(e, "deny with a way forward", g))
        .collect();
    assert!(entries.iter().filter(|e| e.declared).count() >= 8);
    assert!(
        unresolved.is_empty(),
        "{} declared commands unresolved:\n{}",
        unresolved.len(),
        unresolved.join("\n")
    );
    assert!(
        false_allows.is_empty(),
        "{} false allows:\n{}",
        false_allows.len(),
        false_allows.join("\n")
    );
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
    assert!(silent.is_empty(), "{}", silent.join("\n"));
}

/// Gate friction (headless, default gate): a Python or shell heredoc writing literal in-scope
/// paths, output redirected under a scratch directory of the worktree, `git add` of a directory
/// whose changed files are all in scope, and agent config names as test fixtures are allowed;
/// the same shapes outside the scope or the worktree still deny, and a scope denial names
/// `thrust task scope-request`.
#[test]
fn friction_shapes_allow_in_scope_and_still_deny_the_rest() {
    let env = Env::new(
        &[
            ("a", &["src/a.rs", "src/n/**", "tests/**"]),
            ("b", &["other/**"]),
        ],
        false,
    );
    std::fs::write(env.repo.join("src/b.rs"), "fn b() {}\n").unwrap();
    git(&["add", "-A"], &env.repo);
    git(&["commit", "-q", "-m", "b"], &env.repo);
    let py = |body: &str| format!("python - <<'EOF'\n{body}\nEOF");
    let a = env.id("a");
    let cases: Vec<(String, &str)> = vec![
        (
            py("p = 'src/a.rs'\ns = open(p).read()\nopen(p, 'w').write(s + '\\n')"),
            "allow",
        ),
        (
            py("from pathlib import Path\nPath('src/n/x.rs').write_text('x')"),
            "allow",
        ),
        ("bash <<'EOF'\necho x > src/n/y.rs\nEOF".to_owned(), "allow"),
        (py("open('src/b.rs', 'w').write('x')"), "deny"),
        (py("open('../x.rs', 'w').write('x')"), "deny"),
        ("bash <<'EOF'\necho x > README.md\nEOF".to_owned(), "deny"),
        (py("import os\nos.remove('src/a.rs')"), "deny"),
        ("ls -la > target/ls.txt 2>&1".to_owned(), "allow"),
        ("git status > tmp/status.txt".to_owned(), "allow"),
        ("ls > notes.txt".to_owned(), "deny"),
        ("ls > ../notes.txt".to_owned(), "deny"),
    ];
    for (cmd, want) in &cases {
        let (d, why) = env.decide("Bash", cmd);
        assert_eq!(&d, want, "{cmd}: {why}");
    }
    let (_, why) = env.decide("Bash", "ls > notes.txt");
    assert!(
        why.contains(&format!("thrust task scope-request {a} --path notes.txt")),
        "{why}"
    );

    // `git add <dir>` stages what changed under it: in scope passes, an out-of-scope change
    // (here a new file) does not, an unchanged out-of-scope file is no reason to refuse.
    std::fs::write(env.repo.join("src/a.rs"), "fn a() { }\n").unwrap();
    std::fs::create_dir_all(env.repo.join("src/n")).unwrap();
    std::fs::write(env.repo.join("src/n/z.rs"), "z\n").unwrap();
    assert_eq!(env.decide("Bash", "git add src").0, "allow");
    assert_eq!(env.decide("Bash", "git add src/").0, "allow");
    std::fs::write(env.repo.join("src/c.rs"), "c\n").unwrap();
    let (d, why) = env.decide("Bash", "git add src");
    assert_eq!(d, "deny", "{why}");
    assert!(
        why.contains("src/c.rs") && why.contains("scope-request"),
        "{why}"
    );
    // A scratch file is never staged past the scope.
    std::fs::create_dir_all(env.repo.join("target")).unwrap();
    std::fs::write(env.repo.join("target/x.log"), "x\n").unwrap();
    assert_eq!(env.decide("Bash", "git add target/x.log").0, "deny");

    // Agent config names are fixtures under tests/fixtures/ only.
    for (rel, want) in [
        ("tests/fixtures/setup/CLAUDE.md", "allow"),
        ("tests/fixtures/setup/.claude/settings.json", "allow"),
        ("tests/CLAUDE.md", "deny"),
        ("tests/fixtures/setup/.git/config", "deny"),
        ("CLAUDE.md", "deny"),
        (".claude/settings.json", "deny"),
    ] {
        let (d, why) = env.write(rel);
        assert_eq!(d, want, "{rel}: {why}");
    }
}

//! The contained run (ADR 0001, T2) end to end: a headless worker on a worktree board with
//! `gate.contained` on runs a command the gate cannot read; the hooks snapshot the worktree
//! before it, revert what it newly wrote outside the writeScope and scratch after it, record a
//! `gate_runs` row, and block the stop (and `task done`) while out-of-scope changes remain.

mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gitrepo::{Repo, board, git, info, read, write};
use serde_json::{Value, json};
use thrust_board::gate::{Decision, GateCtx, HeldTask, PreToolUse, decide, discover};
use thrust_board::service::{BoardMode, Code, Service};
use thrust_store::{OpenMode, Store};

struct Fx {
    repo: Repo,
    db: PathBuf,
    /// Where session `s1` works: its task worktree (worktree board) or the repo (shared).
    wt: PathBuf,
    task: String,
    board: String,
}

impl Fx {
    /// A board in `mode` with task `a` (scope `src/**`) held by session `s1`, and settings
    /// `gate.contained` set to `contained` where it works.
    fn new(mode: BoardMode, contained: bool) -> Fx {
        let repo = Repo::new();
        let db = repo.dir.path().join("board.sqlite");
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let target = (mode == BoardMode::Worktree).then_some("main");
        let b = board(&svc, &repo, mode, target, &[("a", "src/**")], None);
        let t = svc.claim(&b, "s1", None, None).unwrap().expect("claimed");
        let wt = match mode {
            BoardMode::Worktree => {
                svc.start_task(&t.id, "s1", None, &repo.root)
                    .unwrap()
                    .1
                    .path
            }
            BoardMode::Shared => repo.root.clone(),
        };
        let wt = gitrepo::dunce(&wt);
        write(
            &wt,
            ".thrust/settings.json",
            &json!({"gate": {"interactive": "tiered", "contained": contained}}).to_string(),
        );
        Fx {
            repo,
            db,
            wt,
            task: t.id,
            board: b,
        }
    }

    fn store(&self) -> Store {
        let mut store = Store::open(&self.db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        store
    }

    /// `thrust hook <event>` headless for session `s1` in the worktree; the parsed answer.
    fn hook(&self, event: &str, mut payload: Value) -> Value {
        payload["session_id"] = json!("s1");
        payload["cwd"] = json!(self.wt.display().to_string());
        payload["hook_event_name"] = json!(event);
        let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(["hook", event])
            .current_dir(&self.wt)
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
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    /// PreToolUse for a Bash `command`: the decision and its reason.
    fn pre(&self, command: &str, id: &str, agent: Option<&str>) -> (String, String) {
        let mut p = json!({"tool_name": "Bash", "tool_input": {"command": command},
            "tool_use_id": id});
        if let Some(a) = agent {
            p["agent_id"] = json!(a);
        }
        let v = self.hook("PreToolUse", p);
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

    /// PostToolUse (or PostToolUseFailure) for the call `id`: the context it adds.
    fn post(&self, event: &str, command: &str, id: &str, agent: Option<&str>) -> String {
        let mut p = json!({"tool_name": "Bash", "tool_input": {"command": command},
            "tool_use_id": id, "tool_response": {"stdout": "", "stderr": "", "interrupted": false}});
        if let Some(a) = agent {
            p["agent_id"] = json!(a);
        }
        let v = self.hook(event, p);
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    }

    fn stop(&self) -> Value {
        self.hook("Stop", json!({"stop_hook_active": false}))
    }

    /// The `gate_runs` rows: (tier, outcome, task, shape, detail).
    fn runs(&self) -> Vec<(String, String, String, String, Value)> {
        let c = thrust_store::rusqlite::Connection::open(&self.db).unwrap();
        let mut st = c
            .prepare("SELECT tier, outcome, task_id, shape, detail_json FROM gate_runs ORDER BY id")
            .unwrap();
        st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                serde_json::from_str(&r.get::<_, String>(4)?).unwrap(),
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }

    fn exists(&self, rel: &str) -> bool {
        self.wt.join(rel).exists()
    }

    /// The gate's context for session `s1` as the hook builds it, with `contained` on.
    fn ctx(&self) -> GateCtx {
        let store = self.store();
        let svc = Service::new(&store, false);
        let task = svc.get_task(&self.task).unwrap().unwrap();
        let (worktree, fold_case) = discover(&self.wt).expect("a worktree");
        GateCtx {
            headless: true,
            held: vec![HeldTask {
                repo_key: worktree.key.clone(),
                task,
            }],
            worktree: Some(worktree),
            fold_case,
            agent_task: None,
            agent_scope: None,
            declared: Vec::new(),
            tiered: true,
            contained: true,
            rules: Vec::new(),
            frozen: Vec::new(),
            sealed: Vec::new(),
        }
    }
}

fn decide_shell(ctx: &GateCtx, tool: &str, input: Value, cwd: &Path) -> Decision {
    decide(
        &PreToolUse {
            tool_name: tool,
            tool_input: &input,
            cwd,
            agent_id: None,
        },
        ctx,
    )
}

/// C1: a contained command's writes outside the scope are reverted (a changed tracked file
/// restored, a new file deleted, a staged new file unstaged and deleted), its in-scope and
/// scratch writes are kept, and the run is recorded as a strike; a run that stays in scope is
/// clean.
#[test]
fn contained_run_reverts_outside_scope_and_keeps_the_rest() {
    let fx = Fx::new(BoardMode::Worktree, true);
    let cmd = "./gen.sh --out src/a/gen.txt";
    let (d, why) = fx.pre(cmd, "tu1", None);
    assert_eq!(d, "allow", "{why}");
    assert!(why.contains("run contained"), "{why}");

    // What the command "did".
    write(&fx.wt, "src/a/a.txt", "changed\n");
    write(&fx.wt, "src/a/gen.txt", "generated\n");
    write(&fx.wt, "target/debug/x.o", "obj\n");
    write(&fx.wt, "README.md", "clobbered\n");
    write(&fx.wt, "docs/out.md", "stray\n");
    write(&fx.wt, "lib/x.rs", "staged\n");
    git(&fx.wt, &["add", "lib/x.rs"]);

    let note = fx.post("PostToolUse", cmd, "tu1", None);
    for p in ["README.md", "docs/out.md", "lib/x.rs", "reverted"] {
        assert!(note.contains(p), "{p}: {note}");
    }
    assert!(
        note.contains(&format!("task scope-request {} --path", fx.task)),
        "{note}"
    );
    assert_eq!(read(&fx.wt, "README.md"), "hello\n");
    assert!(!fx.exists("docs/out.md"));
    assert!(!fx.exists("lib/x.rs"));
    assert_eq!(git(&fx.wt, &["ls-files", "lib"]), "");
    assert_eq!(read(&fx.wt, "src/a/a.txt"), "changed\n");
    assert!(fx.exists("src/a/gen.txt"));
    assert!(fx.exists("target/debug/x.o"));

    let runs = fx.runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (tier, outcome, task, shape, detail) = &runs[0];
    assert_eq!((tier.as_str(), outcome.as_str()), ("T2", "strike"));
    assert_eq!(task, &fx.task);
    assert!(!shape.is_empty());
    let reverted: Vec<&str> = detail["reverted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for p in ["README.md", "docs/out.md", "lib/x.rs"] {
        assert!(reverted.contains(&p), "{p}: {detail}");
    }
    assert!(
        !reverted
            .iter()
            .any(|p| p.starts_with("src/") || p.starts_with("target/"))
    );

    // A run that writes only in scope: clean, no note; PostToolUseFailure audits too.
    let (d, _) = fx.pre("./gen.sh", "tu2", None);
    assert_eq!(d, "allow");
    write(&fx.wt, "src/a/b.txt", "b\n");
    let note = fx.post("PostToolUseFailure", "./gen.sh", "tu2", None);
    assert!(!note.contains("outside the writeScope"), "{note}");
    assert!(fx.exists("src/a/b.txt"));
    let runs = fx.runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].1, "clean");
    // The snapshot is used once: a second PostToolUse for the call records nothing.
    fx.post("PostToolUse", "./gen.sh", "tu2", None);
    assert_eq!(fx.runs().len(), 2);
}

/// C2: changes that existed before the call stay as they are, even outside the scope, until
/// the call changes one of them again: content is compared for those paths, so it is reverted
/// and flagged like a clean file (in scope it is kept). A subagent's sub-scope is never grounds
/// for a revert.
#[test]
fn pre_existing_changes_and_sub_scope_are_left_alone() {
    let fx = Fx::new(BoardMode::Worktree, true);
    write(&fx.wt, "README.md", "mine\n");
    write(&fx.wt, "docs/pre.md", "mine\n");
    write(&fx.wt, "src/a/pre.txt", "mine\n");

    // A call that leaves them alone: clean.
    let (d, why) = fx.pre("./gen.sh", "tu1", None);
    assert_eq!(d, "allow", "{why}");
    let note = fx.post("PostToolUse", "./gen.sh", "tu1", None);
    assert!(!note.contains("outside the writeScope"), "{note}");
    assert_eq!(read(&fx.wt, "README.md"), "mine\n");
    assert_eq!(fx.runs()[0].1, "clean");

    // A call that writes one of them again, and one in scope: the out-of-scope one is reverted
    // (restored from HEAD) and flagged, the other kept, the third untouched.
    let (d, why) = fx.pre("./gen.sh", "tu1b", None);
    assert_eq!(d, "allow", "{why}");
    write(&fx.wt, "README.md", "mine, again\n");
    write(&fx.wt, "src/a/pre.txt", "mine, again\n");
    let note = fx.post("PostToolUse", "./gen.sh", "tu1b", None);
    assert!(
        note.contains("README.md") && note.contains("reverted"),
        "{note}"
    );
    assert_eq!(read(&fx.wt, "README.md"), "hello\n");
    assert_eq!(read(&fx.wt, "docs/pre.md"), "mine\n");
    assert_eq!(read(&fx.wt, "src/a/pre.txt"), "mine, again\n");
    let runs = fx.runs();
    assert_eq!(runs[1].1, "strike", "{runs:?}");
    assert_eq!(runs[1].4["reverted"], json!(["README.md"]));

    // Rewriting it with the same bytes is not a change.
    write(&fx.wt, "docs/pre.md", "mine\n");
    let (d, _) = fx.pre("./gen.sh", "tu1c", None);
    assert_eq!(d, "allow");
    write(&fx.wt, "docs/pre.md", "mine\n");
    fx.post("PostToolUse", "./gen.sh", "tu1c", None);
    assert_eq!(fx.runs()[2].1, "clean");

    // A subagent bound to part of the task (`src/a/x/**`) writes elsewhere in the task scope.
    let prompt = format!("Part. [thrust-task:{}] [thrust-scope:src/a/x/**]", fx.task);
    fx.hook(
        "PreToolUse",
        json!({"tool_name": "Agent", "tool_input": {"description": "part",
            "subagent_type": "general-purpose", "prompt": prompt}}),
    );
    fx.hook(
        "SubagentStart",
        json!({"agent_id": "ag-1", "agent_type": "general-purpose"}),
    );
    let (d, why) = fx.pre("./gen.sh", "tu2", Some("ag-1"));
    assert_eq!(d, "allow", "{why}");
    write(&fx.wt, "src/a/a.txt", "outside the part, inside the task\n");
    let note = fx.post("PostToolUse", "./gen.sh", "tu2", Some("ag-1"));
    assert!(!note.contains("outside the writeScope"), "{note}");
    assert_eq!(
        read(&fx.wt, "src/a/a.txt"),
        "outside the part, inside the task\n"
    );
    assert_eq!(fx.runs()[3].1, "clean");
}

/// The commands T2 must refuse (`fixtures/gate_deny_corpus.json`).
fn deny_corpus() -> Vec<(String, String)> {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gate_deny_corpus.json"),
    )
    .unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    v["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["tool"].as_str().unwrap_or("Bash").to_owned(),
                c["command"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// C3: no command of the hard-deny corpus runs contained (0 false allows), nor a background
/// call, a call on a shared-mode board, with `gate.contained` off or from an unbound subagent;
/// a plain unknown command in the worktree does.
#[test]
fn t2_refuses_the_deny_corpus_background_shared_and_off() {
    let fx = Fx::new(BoardMode::Worktree, true);
    let ctx = fx.ctx();
    let cwd = fx.wt.clone();
    let run = |tool: &str, input: Value| decide_shell(&ctx, tool, input, &cwd);

    // The positive control.
    assert!(
        matches!(
            run("Bash", json!({"command": "./gen.sh src/a"})),
            Decision::Contained(_)
        ),
        "a plain unknown command runs contained"
    );
    assert!(matches!(
        run(
            "PowerShell",
            json!({"command": "./gen.ps1 -Out src/a/x.txt"})
        ),
        Decision::Contained(_)
    ));

    let corpus = deny_corpus();
    assert!(corpus.len() >= 40, "{}", corpus.len());
    let allowed: Vec<String> = corpus
        .iter()
        .filter_map(|(tool, c)| {
            let d = run(tool, json!({ "command": c }));
            matches!(d, Decision::Contained(_) | Decision::Allow(_))
                .then(|| format!("{tool}: {c}: {d:?}"))
        })
        .collect();
    assert!(allowed.is_empty(), "false allows:\n{}", allowed.join("\n"));

    // A background call.
    for input in [
        json!({"command": "./gen.sh", "run_in_background": true}),
        json!({"command": "./gen.sh &"}),
        json!({"command": "./gen.sh & ./other.sh"}),
    ] {
        let d = run("Bash", input.clone());
        assert!(!matches!(d, Decision::Contained(_)), "{input}: {d:?}");
    }
    // Run from outside the worktree.
    let d = decide_shell(&ctx, "Bash", json!({"command": "./gen.sh"}), &fx.repo.root);
    assert!(!matches!(d, Decision::Contained(_)), "{d:?}");
    // An unbound subagent.
    let input = json!({"command": "./gen.sh"});
    let d = decide(
        &PreToolUse {
            tool_name: "Bash",
            tool_input: &input,
            cwd: &fx.wt,
            agent_id: Some("ag-x"),
        },
        &ctx,
    );
    assert!(!matches!(d, Decision::Contained(_)), "{d:?}");
    // `gate.contained` off.
    let off = GateCtx {
        contained: false,
        ..fx.ctx()
    };
    let d = decide_shell(&off, "Bash", json!({"command": "./gen.sh"}), &fx.wt);
    assert!(matches!(d, Decision::Unsure(_)), "{d:?}");
    // Not tiered, still contained.
    let flat = GateCtx {
        tiered: false,
        ..fx.ctx()
    };
    let d = decide_shell(&flat, "Bash", json!({"command": "./gen.sh"}), &fx.wt);
    assert!(matches!(d, Decision::Contained(_)), "{d:?}");

    // Through the hook: off is a deny, a refused T2 names why.
    let off = Fx::new(BoardMode::Worktree, false);
    let (d, _) = off.pre("./gen.sh", "tu1", None);
    assert_eq!(d, "deny");
    let (d, why) = fx.pre("./gen.sh && git push", "tu2", None);
    assert_eq!(d, "deny");
    assert!(why.contains("Not run contained"), "{why}");
    assert!(fx.runs().is_empty());

    // A shared-mode board: its task has no worktree of its own.
    let shared = Fx::new(BoardMode::Shared, true);
    let ctx = shared.ctx();
    let d = decide_shell(&ctx, "Bash", json!({"command": "./gen.sh"}), &shared.wt);
    assert!(!matches!(d, Decision::Contained(_)), "{d:?}");
    let (d, _) = shared.pre("./gen.sh", "tu1", None);
    assert_eq!(d, "deny");
}

/// C4: while changes outside the scope remain in the worktree, the stop is blocked and `task
/// done` refused; once they are gone, both go through.
#[test]
fn stop_and_task_done_wait_for_out_of_scope_changes() {
    let fx = Fx::new(BoardMode::Worktree, true);
    write(&fx.wt, "src/a/new.txt", "work\n");
    git(&fx.wt, &["add", "src/a/new.txt"]);
    git(&fx.wt, &["commit", "-q", "-m", "work"]);
    write(&fx.wt, "README.md", "stray\n");
    write(&fx.wt, "docs/new.md", "stray\n");

    let v = fx.stop();
    assert_eq!(v["decision"], "block", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("README.md") && reason.contains("docs/new.md"),
        "{reason}"
    );
    assert!(reason.contains("task scope-request "), "{reason}");

    let store = fx.store();
    let svc = Service::new(&store, fx.repo.id().fold_case);
    let e = svc
        .mark_review(&fx.task, "s1", Some(&info(&fx.wt)))
        .expect_err("refused");
    assert_eq!(e.code, Code::Conflict);
    assert!(e.to_string().contains("outside the writeScope"), "{e}");
    assert!(e.to_string().contains("README.md"), "{e}");

    // A call that never got its PostToolUse is audited at the stop.
    let (d, _) = fx.pre("./gen.sh", "tu9", None);
    assert_eq!(d, "allow");
    write(&fx.wt, "notes.txt", "stray\n");
    let v = fx.stop();
    assert_eq!(v["decision"], "block", "{v}");
    assert!(!fx.exists("notes.txt"));
    assert_eq!(fx.runs().len(), 1);
    assert_eq!(fx.runs()[0].1, "strike");

    git(&fx.wt, &["checkout", "--", "README.md"]);
    std::fs::remove_file(fx.wt.join("docs/new.md")).unwrap();
    assert_eq!(fx.stop(), Value::Null);
    let t = svc
        .mark_review(&fx.task, "s1", Some(&info(&fx.wt)))
        .unwrap();
    assert_eq!(t.board_id, fx.board);
}

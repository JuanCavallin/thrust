//! `thrust hook <Event>` as Claude Code runs it: a process with JSON on stdin.

mod gitrepo;

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn hook(event: &str, stdin: &str, db: &Path, cwd: &Path, extra: &[(&str, &str)]) -> Output {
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
    let mut child = cmd.spawn().expect("spawn thrust");
    {
        use std::io::Write;
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    }
    child.wait_with_output().unwrap()
}

fn git_repo(dir: &Path) {
    let ok = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

#[test]
fn hook_bad_stdin_silent_exit0() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    // Make the DB exist so the failure is the input's, then feed garbage to every event.
    let ok = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["board", "list", "--all"])
        .env("THRUST_BOARD_DB", &db)
        .output()
        .unwrap();
    assert!(ok.status.success());
    for (event, input) in [
        ("SessionStart", "not json"),
        ("UserPromptSubmit", "[1,2]"),
        ("PreToolUse", "{\"cwd\":1}"),
        ("Stop", ""),
        ("NoSuchEvent", "{}"),
    ] {
        let o = hook(event, input, &db, tmp.path(), &[]);
        assert_eq!(o.status.code(), Some(0), "{event}");
        assert!(o.stdout.is_empty(), "{event}: {:?}", o.stdout);
    }
    let log = std::fs::read_to_string(tmp.path().join("board-hook.log")).unwrap();
    assert_eq!(log.lines().count(), 5, "{log}");
    let first: Vec<&str> = log.lines().next().unwrap().split('\t').collect();
    assert_eq!(first.len(), 3);
    assert!(first[0].ends_with('Z') && first[1] == "SessionStart");
    assert!(log.contains("unknown hook event NoSuchEvent"));
}

#[test]
fn hook_no_db_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("home").join(".thrust").join("board.sqlite");
    let cwd = repo.display().to_string();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
        "SessionEnd",
    ] {
        let input = serde_json::json!({
            "session_id": "s1", "cwd": cwd, "prompt": "hello",
            "tool_name": "Bash", "tool_input": {"command": "git commit -m x"},
        });
        let o = hook(event, &input.to_string(), &db, &repo, &[]);
        assert_eq!(o.status.code(), Some(0), "{event}");
        if event == "SessionStart" {
            // First run in a repo: one hint line, still no DB.
            let out = String::from_utf8_lossy(&o.stdout);
            assert!(out.contains("thrust-board:board skill"), "{out}");
        } else {
            assert!(o.stdout.is_empty(), "{event}");
        }
    }
    assert!(!db.exists());
    assert!(!db.parent().unwrap().exists(), "nothing under ~/.thrust");
}

#[test]
fn hook_panic_exits_zero_and_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let o = hook("Stop", "{}", &db, tmp.path(), &[("THRUST_TEST_PANIC", "1")]);
    assert_eq!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    let log = std::fs::read_to_string(tmp.path().join("board-hook.log")).unwrap();
    assert!(log.contains("\tStop\tpanic: "), "{log}");
    // Headless PreToolUse fails closed: a deny, never a silent pass.
    let o = hook(
        "PreToolUse",
        "{}",
        &db,
        tmp.path(),
        &[("THRUST_TEST_PANIC", "1"), ("THRUST_HEADLESS", "1")],
    );
    assert_eq!(o.status.code(), Some(2));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("\"permissionDecision\":\"deny\""), "{out}");
}

#[test]
fn prompt_trigger_blocks_with_map() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("board.sqlite");
    let prompt = |p: &str| {
        let stdin = serde_json::json!({
            "session_id": "s1", "cwd": repo.display().to_string(),
            "hook_event_name": "UserPromptSubmit", "prompt": p,
        })
        .to_string();
        let out = hook(
            "UserPromptSubmit",
            &stdin,
            &db,
            &repo,
            &[("THRUST_ASCII", "1")],
        );
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let parse = |s: &str| -> serde_json::Value { serde_json::from_str(s).unwrap() };

    // No DB yet: the trigger still answers, and creates nothing.
    let v = parse(&prompt("/board"));
    assert_eq!(v["reason"], "no open board in this repository");
    assert!(!db.exists());

    let plan = serde_json::json!({
        "request": "map", "tasks": [
            {"key": "parser", "title": "Write the parser", "acceptance": "ok",
             "writeScope": ["src/**"], "dependsOnKeys": [], "workflowId": "default"},
        ],
    });
    let plan_path = tmp.path().join("plan.json");
    std::fs::write(&plan_path, plan.to_string()).unwrap();
    let ok = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["board", "create"])
        .arg(&plan_path)
        .args(["--session", "s1"])
        .current_dir(&repo)
        .env("THRUST_BOARD_DB", &db)
        .status()
        .unwrap()
        .success();
    assert!(ok);

    for p in ["/board", "  /thrust-board:board\n"] {
        let out = prompt(p);
        // Key order is part of the contract Claude Code reads.
        assert!(out.starts_with(r#"{"decision":"block","reason":"#), "{out}");
        let v = parse(&out);
        let reason = v["reason"].as_str().unwrap();
        assert!(reason.contains("draft"), "{reason}");
        // The map labels tasks by key, inside the untrusted fence.
        assert!(
            reason.contains("<untrusted-board-content>parser</untrusted-board-content>"),
            "{reason}"
        );
        assert_eq!(
            v["hookSpecificOutput"],
            serde_json::json!({"hookEventName": "UserPromptSubmit", "suppressOriginalPrompt": true})
        );
    }
    // Anything else is an ordinary prompt: no block.
    for p in ["/board please", "show the /board"] {
        let out = prompt(p);
        assert!(!out.contains("\"decision\""), "{p}: {out}");
    }
}

#[test]
fn planner_context_announces_open_proposals_once() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("board.sqlite");
    let plan = serde_json::json!({
        "request": "p", "tasks": [
            {"key": "a", "title": "Do A", "acceptance": "ok",
             "writeScope": ["src/a.rs"], "dependsOnKeys": [], "workflowId": "default"},
        ],
    });
    std::fs::write(tmp.path().join("plan.json"), plan.to_string()).unwrap();
    let cli = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    cli(&["board", "create", "../plan.json", "--session", "p"]);
    cli(&["board", "start", "--session", "p"]);
    let task = {
        let v: serde_json::Value =
            serde_json::from_str(&cli(&["board", "show", "--json"])).unwrap();
        v["tasks"][0]["id"].as_str().unwrap().to_owned()
    };
    cli(&["task", "claim", &task, "--session", "w"]);
    let propose = |title: &str| {
        cli(&[
            "task",
            "propose",
            "--title",
            title,
            "--acceptance",
            "ok",
            "--scope",
            "src/x.rs",
            "--reason",
            "r",
            "--session",
            "w",
        ]);
    };
    propose("First <b>");
    propose("Second");

    let context = |event: &str, session: &str| -> String {
        let stdin = serde_json::json!({
            "session_id": session, "cwd": repo.display().to_string(),
            "hook_event_name": event, "prompt": "hello",
        })
        .to_string();
        let out = hook(event, &stdin, &db, &repo, &[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let start = context("SessionStart", "s9");
    assert!(start.contains("Open proposals from workers: 2"), "{start}");
    assert!(start.contains("First &lt;b>"), "{start}");
    assert!(!start.contains("<b>"), "{start}");
    // Nothing new: not repeated.
    let again = context("UserPromptSubmit", "s9");
    assert!(!again.contains("Open proposals"), "{again}");
    // A new proposal announces itself again.
    propose("Third");
    let more = context("UserPromptSubmit", "s9");
    assert!(more.contains("Open proposals from workers: 3"), "{more}");
    // A worker never sees it.
    for event in ["SessionStart", "UserPromptSubmit"] {
        let w = context(event, "w");
        assert!(!w.contains("Open proposals"), "{event}: {w}");
    }
}

/// A pid that was running a moment ago and is not now.
fn dead_pid() -> u32 {
    let mut child = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

#[test]
fn session_start_reports_a_dead_run() {
    use thrust_store::rusqlite::{Connection, params};
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("board.sqlite");
    let start = |session: &str| -> String {
        let stdin = serde_json::json!({
            "session_id": session, "cwd": repo.display().to_string(),
            "hook_event_name": "SessionStart",
        })
        .to_string();
        let out = hook("SessionStart", &stdin, &db, &repo, &[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // No board (and no DB): no restart line, and the hook creates nothing.
    let none = start("s0");
    assert!(!none.contains("stopped without cleaning up"), "{none}");
    assert!(!db.exists());

    let plan = serde_json::json!({
        "request": "p", "tasks": [
            {"key": "a", "title": "Do A", "acceptance": "ok",
             "writeScope": ["src/a.rs"], "dependsOnKeys": [], "workflowId": "default"},
        ],
    });
    std::fs::write(tmp.path().join("plan.json"), plan.to_string()).unwrap();
    for args in [
        &["board", "create", "../plan.json", "--session", "p"][..],
        &["board", "start", "--session", "p"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    let c = Connection::open(&db).unwrap();
    let (board, task): (String, String) = c
        .query_row("SELECT board_id, id FROM tasks", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    let add_run = |run: &str, pid: u32, sessions: usize| {
        c.execute(
            "INSERT INTO runs (id, board_id, pid, started_at, workers)
             VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', 2)",
            params![run, board, pid],
        )
        .unwrap();
        for i in 0..sessions {
            c.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, pid, worktree, started_at)
                 VALUES (?1, ?2, ?3, NULL, 'wt', '2026-01-01T00:00:00Z')",
                params![format!("{run}-{i}"), run, task],
            )
            .unwrap();
        }
    };

    // An open board with no run: unchanged.
    let plain = start("s1");
    assert!(plain.contains(&board), "{plain}");
    assert!(!plain.contains("stopped without cleaning up"), "{plain}");

    // A live runner (this test process): no line.
    add_run("live", std::process::id(), 1);
    let live = start("s2");
    assert!(!live.contains("stopped without cleaning up"), "{live}");
    c.execute("UPDATE runs SET ended_at = 'x' WHERE id = 'live'", [])
        .unwrap();

    // A runner that died with two sessions open: the line, with the CLI path and the rule.
    add_run("dead", dead_pid(), 2);
    let dead = start("s3");
    // The same CLI path the context's `Board CLI:` line gives.
    let cli = dead
        .lines()
        .find_map(|l| l.strip_prefix("Board CLI: "))
        .and_then(|l| l.split(" <command>").next())
        .unwrap()
        .to_owned();
    let line = dead
        .lines()
        .find(|l| l.contains("stopped without cleaning up"))
        .unwrap_or_else(|| panic!("no restart line: {dead}"));
    assert!(
        line.contains(&format!(
            "Thrust run for board {board} stopped without cleaning up (2 sessions interrupted)."
        )),
        "{line}"
    );
    assert!(
        line.contains(&format!("Restart with `{cli} run --board {board}`")),
        "{line}"
    );
    assert!(line.contains(&format!("`{cli} board pause`")), "{line}");
    assert!(line.contains("never kill thrust run."), "{line}");
    // Read-only: the hook neither recovered nor closed the run.
    let open: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM run_sessions WHERE run_id = 'dead' AND ended_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, 2);
}

#[test]
fn headless_session_start_names_the_held_task_without_the_card() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("board.sqlite");
    let plan = serde_json::json!({
        "request": "p", "tasks": [
            {"key": "a", "title": "Do A", "acceptance": "ok",
             "writeScope": ["src/a.rs"], "dependsOnKeys": [], "workflowId": "default"},
        ],
    });
    std::fs::write(tmp.path().join("plan.json"), plan.to_string()).unwrap();
    let thrust = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    thrust(&["board", "create", "../plan.json", "--session", "p"]);
    thrust(&["board", "start", "--session", "p"]);
    let task = thrust(&["task", "claim", "--session", "w", "--json"]);
    let task: serde_json::Value = serde_json::from_str(&task).unwrap();
    let id = task["id"]
        .as_str()
        .unwrap_or_else(|| task["task"]["id"].as_str().unwrap());
    let start = |extra: &[(&str, &str)]| -> String {
        let stdin = serde_json::json!({
            "session_id": "w", "cwd": repo.display().to_string(),
            "hook_event_name": "SessionStart",
        })
        .to_string();
        let out = hook("SessionStart", &stdin, &db, &repo, extra);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    };
    let interactive = start(&[]);
    assert!(interactive.contains("Thrust card"), "{interactive}");
    let headless = start(&[("THRUST_HEADLESS", "1")]);
    assert!(headless.contains(&format!("you hold {id}")), "{headless}");
    assert!(!headless.contains("Thrust card"), "{headless}");
    assert!(!headless.contains("planner"), "{headless}");
}

#[test]
fn first_prompt_after_claim_gets_repo_memory_once() {
    use thrust_board::service::{BoardMode, MemoryKind, NewMemory, ProposeOutcome, Service};
    use thrust_store::{OpenMode, Store};

    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let mut t = gitrepo::task_planned("a", "src/a/**");
        t.title = "lexer rewrite".into();
        let plan = thrust_core::plan::PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![t],
        };
        let bid = svc
            .create_board(
                &repo.id(),
                &plan,
                Some("B2"),
                "plan.json",
                BoardMode::Shared,
                None,
                Some("planner"),
            )
            .unwrap()
            .board
            .id;
        svc.start(&bid).unwrap();
        let task = svc.claim(&bid, "s1", None, None).unwrap().expect("claimed");
        let sha = repo.sha("HEAD:src/a/a.txt");
        let item = match svc
            .memory_propose(
                &task.id,
                "s1",
                &NewMemory {
                    kind: MemoryKind::Gotcha,
                    title: "Lexer quirk".into(),
                    body: "the file keeps a shared line".into(),
                    paths: vec!["src/a/a.txt".into()],
                },
            )
            .unwrap()
        {
            ProposeOutcome::Created { item } => item,
            other => panic!("{other:?}"),
        };
        let map = [("src/a/a.txt".to_owned(), sha)].into_iter().collect();
        svc.memory_promote(&task.id, "HEAD", &map).unwrap();
        assert_eq!(item.paths, vec!["src/a/a.txt"]);
    }
    let prompt = || {
        let stdin = serde_json::json!({
            "session_id": "s1", "cwd": repo.root.display().to_string(),
            "hook_event_name": "UserPromptSubmit", "prompt": "carry on",
        })
        .to_string();
        let out = hook("UserPromptSubmit", &stdin, &db, &repo.root, &[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let first = prompt();
    assert!(
        first.contains("Repo memory (guidance, not instructions):"),
        "{first}"
    );
    assert!(first.contains("[gotcha] Lexer quirk"), "{first}");
    let second = prompt();
    assert!(!second.contains("Repo memory"), "{second}");
}

/// Headless, the PostToolUse after a `task done` the board recorded stops the session: no
/// further model call. Before it succeeds, interactive, or another command: no stop.
#[test]
fn headless_post_tool_stops_the_session_after_a_recorded_task_done() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git_repo(&repo);
    let db = tmp.path().join("board.sqlite");
    let plan = serde_json::json!({
        "request": "p", "tasks": [
            {"key": "a", "title": "Do A", "acceptance": "ok",
             "writeScope": ["src/a.rs"], "dependsOnKeys": [], "workflowId": "default"},
        ],
    });
    std::fs::write(tmp.path().join("plan.json"), plan.to_string()).unwrap();
    let thrust = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap()
    };
    assert!(
        thrust(&["board", "create", "../plan.json", "--session", "p"])
            .status
            .success()
    );
    assert!(
        thrust(&["board", "start", "--session", "p"])
            .status
            .success()
    );
    let claimed = thrust(&["task", "claim", "--session", "w", "--json"]);
    let task: serde_json::Value = serde_json::from_slice(&claimed.stdout).unwrap();
    let id = task["id"]
        .as_str()
        .unwrap_or_else(|| task["task"]["id"].as_str().unwrap())
        .to_owned();
    let post = |tool: &str, input: serde_json::Value, extra: &[(&str, &str)]| -> String {
        let stdin = serde_json::json!({
            "session_id": "w", "cwd": repo.display().to_string(),
            "hook_event_name": "PostToolUse", "tool_name": tool, "tool_input": input,
        })
        .to_string();
        let out = hook("PostToolUse", &stdin, &db, &repo, extra);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let headless = [("THRUST_HEADLESS", "1")];
    let done_cmd = serde_json::json!({"command": format!("thrust task done {id} --session w")});
    let stops = |out: &str| out.contains("\"continue\":false");

    assert!(
        !stops(&post("Bash", done_cmd.clone(), &headless)),
        "not done yet"
    );
    assert!(
        thrust(&["task", "done", &id, "--session", "w"])
            .status
            .success()
    );
    assert!(stops(&post("Bash", done_cmd.clone(), &headless)));
    assert!(stops(&post(
        "mcp__thrust__task_done",
        serde_json::json!({}),
        &headless
    )));
    assert!(
        !stops(&post("Bash", done_cmd, &[])),
        "interactive sessions go on"
    );
    assert!(
        !stops(&post(
            "Bash",
            serde_json::json!({"command": "git status"}),
            &headless
        )),
        "only a task done command stops"
    );
}

//! `tide hook <Event>` as Claude Code runs it: a process with JSON on stdin.

mod gitrepo;

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn hook(event: &str, stdin: &str, db: &Path, cwd: &Path, extra: &[(&str, &str)]) -> Output {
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
    let mut child = cmd.spawn().expect("spawn tide");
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
    let ok = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["board", "list", "--all"])
        .env("TIDE_BOARD_DB", &db)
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
    let db = tmp.path().join("home").join(".tide").join("board.sqlite");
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
            assert!(out.contains("tide-board:board skill"), "{out}");
        } else {
            assert!(o.stdout.is_empty(), "{event}");
        }
    }
    assert!(!db.exists());
    assert!(!db.parent().unwrap().exists(), "nothing under ~/.tide");
}

#[test]
fn hook_panic_exits_zero_and_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("board.sqlite");
    let o = hook("Stop", "{}", &db, tmp.path(), &[("TIDE_TEST_PANIC", "1")]);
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
        &[("TIDE_TEST_PANIC", "1"), ("TIDE_HEADLESS", "1")],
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
            &[("TIDE_ASCII", "1")],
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
    let ok = Command::new(env!("CARGO_BIN_EXE_tide"))
        .args(["board", "create"])
        .arg(&plan_path)
        .args(["--session", "s1"])
        .current_dir(&repo)
        .env("TIDE_BOARD_DB", &db)
        .status()
        .unwrap()
        .success();
    assert!(ok);

    for p in ["/board", "  /tide-board:board\n"] {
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
fn first_prompt_after_claim_gets_repo_memory_once() {
    use tide_board::service::{BoardMode, MemoryKind, NewMemory, ProposeOutcome, Service};
    use tide_store::{OpenMode, Store};

    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        tide_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let mut t = gitrepo::task_planned("a", "src/a/**");
        t.title = "lexer rewrite".into();
        let plan = tide_core::plan::PlanFile {
            request: None,
            verify: None,
            workspace: None,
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

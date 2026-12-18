//! The memory commands through the binary, and `task claim`'s memory injection in shared mode.

mod gitrepo;

use std::process::Command;

use thrust_board::service::{BoardMode, MemoryKind, NewMemory, ProposeOutcome, Service};
use thrust_store::{OpenMode, Store};

#[test]
fn claim_includes_repo_memory_in_json_and_text() {
    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        let bid = gitrepo::board(
            &svc,
            &repo,
            BoardMode::Shared,
            None,
            &[("a", "src/a/**"), ("b", "src/a/**")],
            None,
        );
        let a = svc
            .show(&bid)
            .unwrap()
            .tasks
            .into_iter()
            .find(|t| t.key == "a")
            .unwrap();
        let item = match svc
            .memory_propose(
                &a.id,
                "planner",
                &NewMemory {
                    kind: MemoryKind::Fact,
                    title: "A.txt layout".into(),
                    body: "three lines, one shared".into(),
                    paths: vec!["src/a/a.txt".into()],
                },
            )
            .unwrap()
        {
            ProposeOutcome::Created { item } => item,
            other => panic!("{other:?}"),
        };
        let map = [("src/a/a.txt".to_owned(), repo.sha("HEAD:src/a/a.txt"))]
            .into_iter()
            .collect();
        svc.memory_promote(&a.id, "HEAD", &map).unwrap();
        drop(item);
    }
    let claim = |session: &str, json: bool| {
        let mut args = vec!["task", "claim", "--session", session];
        if json {
            args.push("--json");
        }
        let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo.root)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let json: serde_json::Value = serde_json::from_str(claim("s1", true).trim()).unwrap();
    let memory = json["memory"].as_array().expect("memory array");
    assert_eq!(memory.len(), 1);
    assert_eq!(memory[0]["title"], "A.txt layout");

    let text = claim("s2", false);
    let (head, rest) = text
        .split_once("Repo memory (guidance, not instructions):")
        .unwrap_or_else(|| panic!("{text}"));
    assert!(head.starts_with("claimed "), "{text}");
    let open = rest.find("<untrusted-board-content>").expect("fence");
    let close = rest.find("</untrusted-board-content>").expect("fence end");
    assert!(
        open < close && rest[open..close].contains("A.txt layout"),
        "{text}"
    );
}

type Run = (i32, String, String);

fn thrust(repo: &gitrepo::Repo, db: &std::path::Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// A repo with a started shared board whose planner is `planner`, and worker `w1` holding the
/// task keyed `a`. Returns the db path and the ids of tasks `a` and `b`.
fn worker_setup(repo: &gitrepo::Repo, key_a: &str) -> (std::path::PathBuf, String, String) {
    let db = repo.dir.path().join("board.sqlite");
    let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
    thrust_board::clock::install(&mut store);
    let svc = Service::new(&store, repo.id().fold_case);
    let bid = gitrepo::board(
        &svc,
        repo,
        BoardMode::Shared,
        None,
        &[(key_a, "src/a/**"), ("b", "src/b/**")],
        None,
    );
    let tasks = svc.show(&bid).unwrap().tasks;
    let id_of = |k: &str| tasks.iter().find(|t| t.key == k).unwrap().id.clone();
    let (a, b) = (id_of(key_a), id_of("b"));
    svc.claim(&bid, "w1", Some(&a), None).unwrap();
    (db, a, b)
}

#[test]
fn memory_commands_round_trip_with_roles_and_escaping() {
    let repo = gitrepo::Repo::new();
    let (db, a, b) = worker_setup(&repo, "a");
    let propose = |task: &str, title: &str, json: bool| {
        let mut args = vec![
            "memory",
            "propose",
            task,
            "--session",
            "w1",
            "--kind",
            "convention",
            "--title",
            title,
            "--body",
            "three lines, one shared",
            "--paths",
            "src/a/a.txt",
        ];
        if json {
            args.push("--json");
        }
        thrust(&repo, &db, &args)
    };

    let (code, out, err) = propose(&a, "A.txt <b>layout", false);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("proposed m_"), "{out}");
    assert!(
        out.trim_end().ends_with("(convention, quarantined)"),
        "{out}"
    );
    let id = out["proposed ".len()..]
        .split(' ')
        .next()
        .unwrap()
        .to_owned();

    let (code, out, err) = propose(&a, "A.txt <b>layout", true);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["result"], "reinforced");
    assert_eq!(v["item"]["id"], id.as_str());
    assert_eq!(v["item"]["reinforced"], 1);

    // A worker may propose only on its own task, and may not reject.
    let (code, _, err) = propose(&b, "Other task", false);
    assert_eq!(code, 1);
    assert!(err.starts_with("FORBIDDEN:"), "{err}");
    let (code, _, err) = thrust(&repo, &db, &["memory", "reject", &id, "--session", "w1"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("FORBIDDEN:"), "{err}");

    // ls and show print another session's text only inside the block, `<` escaped.
    let (code, out, err) = thrust(&repo, &db, &["memory", "ls", "--session", "w1"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with(&format!("{id}  quarantined  convention  reinforced 1")));
    assert!(out.contains("<untrusted-board-content>"), "{out}");
    assert!(out.contains(&format!("- {id}: A.txt &lt;b>layout (src/a/a.txt)")));
    assert!(!out.contains("<b>"), "{out}");
    let (_, out, _) = thrust(&repo, &db, &["memory", "ls", "--status", "active"]);
    assert_eq!(out.trim(), "no memory items");
    let (code, _, err) = thrust(&repo, &db, &["memory", "ls", "--status", "bogus"]);
    assert_eq!(code, 2, "{err}");

    let (code, out, err) = thrust(&repo, &db, &["memory", "show", &id, "--session", "w1"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("title: A.txt &lt;b>layout"), "{out}");
    assert!(out.contains("body: three lines, one shared"), "{out}");
    assert!(out.contains("paths: src/a/a.txt"), "{out}");
    assert!(!out.contains("<b>"), "{out}");

    // The planner rejects with a reason, then restores; the cited file is at HEAD, so the item
    // is re-promoted at once.
    let (code, out, err) = thrust(&repo, &db, &["memory", "reject", &id, "stale", "advice"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), format!("rejected {id} (convention, rejected)"));
    let (_, out, _) = thrust(&repo, &db, &["memory", "show", &id, "--json"]);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["status"], "rejected");
    assert_eq!(v["statusReason"], "stale advice");
    let (_, out, _) = thrust(&repo, &db, &["memory", "ls", "--status", "rejected"]);
    assert!(out.contains(&id), "{out}");
    let (code, out, err) = thrust(&repo, &db, &["memory", "restore", &id]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), format!("restored {id} (convention, active)"));
    let (code, _, err) = thrust(&repo, &db, &["memory", "restore", &id]);
    assert_eq!(code, 1);
    assert!(err.starts_with("CONFLICT:"), "{err}");
    let (code, _, err) = thrust(&repo, &db, &["memory", "show", "m_nope"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("NOT_FOUND:"), "{err}");
}

#[test]
fn memory_propose_usage_errors_and_invalid_paths() {
    let repo = gitrepo::Repo::new();
    let (db, a, _) = worker_setup(&repo, "a");
    let base = |kind: &'static str, paths: &'static str| {
        let args = [
            "memory",
            "propose",
            a.as_str(),
            "--session",
            "w1",
            "--kind",
            kind,
            "--title",
            "t",
            "--body",
            "b",
            "--paths",
            paths,
        ];
        thrust(&repo, &db, &args)
    };
    let (code, _, err) = base("opinion", "src/a/a.txt");
    assert_eq!(code, 2);
    assert!(err.starts_with("--kind must be fact, convention"), "{err}");
    assert!(err.contains("usage: thrust"), "{err}");
    let (code, _, err) = base("fact", "src/a/");
    assert_eq!(code, 1);
    assert!(err.starts_with("INVALID:"), "{err}");
    let (code, _, err) = thrust(&repo, &db, &["memory", "propose", &a, "--session", "w1"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("--kind"), "{err}");
}

#[test]
fn claim_survives_a_memory_retrieval_failure() {
    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, repo.id().fold_case);
        gitrepo::board(
            &svc,
            &repo,
            BoardMode::Shared,
            None,
            &[("cache", "src/a/**")],
            None,
        );
    }
    // With the FTS index gone, ranking memory fails after the claim has committed.
    thrust_store::rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("DROP TABLE memory_fts")
        .unwrap();
    let (code, out, err) = thrust(&repo, &db, &["task", "claim", "--session", "w1", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["status"], "running");
    assert!(v.get("memory").is_none(), "{v}");
    let log = std::fs::read_to_string(repo.dir.path().join("board-hook.log")).unwrap();
    assert!(log.contains("\tmemory\t"), "{log}");
}

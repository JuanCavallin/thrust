//! `task claim` through the binary injects repo memory in shared mode.

mod gitrepo;

use std::process::Command;

use tide_board::service::{BoardMode, MemoryKind, NewMemory, ProposeOutcome, Service};
use tide_store::{OpenMode, Store};

#[test]
fn claim_includes_repo_memory_in_json_and_text() {
    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, OpenMode::ReadWrite).unwrap();
        tide_board::clock::install(&mut store);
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
        let out = Command::new(env!("CARGO_BIN_EXE_tide"))
            .args(args)
            .current_dir(&repo.root)
            .env("TIDE_BOARD_DB", &db)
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

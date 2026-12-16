//! `thrust plan apply` choosing a target among open boards: a worktree-mode board whose target
//! branch lacks the checkout's HEAD and a board whose tasks are all settled are skipped (and
//! printed with the reason), and `--board` naming either is a conflict.

mod gitrepo;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use thrust_board::service::{BoardMode, Service};
use thrust_core::plan::PlanFile;
use thrust_store::rusqlite::{Connection, params};
use thrust_store::{OpenMode, Store};

use gitrepo::{Repo, commit_all, git, task_planned, write};

fn db_of(repo: &Repo) -> PathBuf {
    repo.dir.path().join("board.sqlite")
}

fn run(repo: &Repo, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", db_of(repo))
        .env_remove("THRUST_ASCII")
        .env_remove("THRUST_SESSION")
        .env_remove("THRUST_HEADLESS")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn ok(repo: &Repo, args: &[&str]) -> String {
    let (code, out, err) = run(repo, args);
    assert_eq!(code, 0, "thrust {args:?}: {out}{err}");
    out
}

fn json_of(repo: &Repo, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    serde_json::from_str(&ok(repo, &a)).unwrap()
}

/// A started board titled `title` with one task `a` over `src/a/**`.
fn board(repo: &Repo, title: &str, mode: BoardMode, target: Option<&str>) -> String {
    let mut store = Store::open(&db_of(repo), OpenMode::ReadWrite).unwrap();
    thrust_board::clock::install(&mut store);
    let svc = Service::new(&store, repo.id().fold_case);
    let plan = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![task_planned("a", "src/a/**")],
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some(title),
            "plan.json",
            mode,
            target,
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

/// A one-task plan related to task `a` (same words, a path under its scope), outside the repo.
fn plan_file(repo: &Repo) -> String {
    let path = repo.dir.path().join("more.json");
    let plan = json!({"request": "more a", "tasks": [{
        "key": "a-more", "title": "Task a more", "acceptance": "do a more",
        "writeScope": ["src/a/more.txt"], "dependsOnKeys": [], "workflowId": "default",
        "criteria": [{"id": "c1", "text": "more a works", "test": "cargo test"}]}]});
    std::fs::write(&path, plan.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

/// The lines outside every untrusted block.
fn outside(text: &str) -> String {
    let mut inside = false;
    let mut out = Vec::new();
    for line in text.lines() {
        match line {
            "<untrusted-board-content>" => inside = true,
            "</untrusted-board-content>" => inside = false,
            _ if !inside => out.push(line),
            _ => {}
        }
    }
    out.join("\n")
}

fn skipped_ids(v: &Value) -> Vec<String> {
    v["skipped"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| s["boardId"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn branch(root: &Path, name: &str, from: &str, file: &str) {
    git(root, &["checkout", "-q", "-b", name, from]);
    write(root, file, &format!("{name}\n"));
    commit_all(root, name);
}

#[test]
fn a_related_board_on_an_other_branch_is_skipped_for_a_new_board() {
    let repo = Repo::new();
    // `other` and `feat` both fork from main; the checkout stays on `feat`.
    branch(&repo.root, "other", "main", "src/a/other.txt");
    branch(&repo.root, "feat", "main", "src/a/feat.txt");
    let other = board(&repo, "Elsewhere work", BoardMode::Worktree, Some("other"));
    let file = plan_file(&repo);

    let v = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(v["target"], "new", "{v}");
    assert_eq!(skipped_ids(&v), [other.as_str()]);
    let reason = v["skipped"][0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("other") && reason.contains("HEAD"),
        "{reason}"
    );
    assert!(v["reason"].as_str().unwrap().contains("1 skipped"), "{v}");

    // The text names the skipped board's title and reason only inside the untrusted block.
    let text = ok(&repo, &["plan", "apply", &file]);
    assert!(text.contains(&format!("skipped board {other} (Elsewhere work)")));
    assert!(!outside(&text).contains("Elsewhere work"), "{text}");

    // `--board` naming it is a conflict, not a silent switch.
    let (code, out, err) = run(&repo, &["plan", "apply", &file, "--board", &other]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(err.contains("cannot take this plan"), "{err}");
    assert!(err.contains("CONFLICT"), "{err}");

    // A board whose target branch holds HEAD still takes the plan.
    let here = board(&repo, "Feature work", BoardMode::Worktree, Some("feat"));
    let v = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(v["target"], "add", "{v}");
    assert_eq!(v["boardId"], json!(here));
    assert_eq!(skipped_ids(&v), [other.as_str()]);
    let v = json_of(&repo, &["plan", "apply", &file, "--board", &here]);
    assert_eq!(v["target"], "add", "{v}");
    assert!(v.get("skipped").is_none(), "{v}");

    // On main, both target branches contain HEAD (both fork from it): nothing is skipped.
    git(&repo.root, &["checkout", "-q", "main"]);
    let v = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(v["target"], "add", "{v}");
    assert!(v.get("skipped").is_none(), "{v}");
}

#[test]
fn a_done_board_is_skipped_and_a_shared_board_keeps_its_place() {
    let repo = Repo::new();
    // A shared board has no target branch: HEAD on its own branch does not matter.
    branch(&repo.root, "feat", "main", "src/a/feat.txt");
    let done = board(&repo, "Finished core", BoardMode::Shared, None);
    // Every task done while the board stays open (as when it was paused as the last one landed).
    {
        let c = Connection::open(db_of(&repo)).unwrap();
        c.execute(
            "UPDATE tasks SET status = 'done' WHERE board_id = ?1",
            params![done],
        )
        .unwrap();
    }
    let file = plan_file(&repo);

    let v = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(v["target"], "new", "{v}");
    assert_eq!(skipped_ids(&v), [done.as_str()]);
    assert_eq!(
        v["skipped"][0]["reason"], "every task is done or cancelled",
        "{v}"
    );
    let text = ok(&repo, &["plan", "apply", &file]);
    assert!(text.contains("every task is done or cancelled"), "{text}");
    assert!(!outside(&text).contains("Finished core"), "{text}");

    let (code, out, err) = run(&repo, &["plan", "apply", &file, "--board", &done]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(err.contains("every task is done or cancelled"), "{err}");

    // A live shared board is still chosen, whatever branch the checkout is on.
    let live = board(&repo, "Live core", BoardMode::Shared, None);
    let v = json_of(&repo, &["plan", "apply", &file]);
    assert_eq!(v["target"], "add", "{v}");
    assert_eq!(v["boardId"], json!(live));
    assert_eq!(skipped_ids(&v), [done]);
}

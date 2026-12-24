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
        // `plan route` caps workers at the runner's memory admission; pin a machine that
        // admits one session (1 GiB free of 16 GiB) so the single route is deterministic on
        // any host.
        .env("THRUST_TEST_MEM", format!("{},{}", 1u64 << 30, 16u64 << 30))
        .env("THRUST_TEST_CPUS", "16")
        .env_remove("THRUST_RUN_RESERVE")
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

#[test]
fn a_plan_title_names_the_new_board_before_the_request() {
    let repo = Repo::new();
    let request = "please do a long and winding request that goes on and on about many things";
    let task = |key: &str, scope: &str| {
        json!({"key": key, "title": format!("Task {key}"), "acceptance": format!("do {key}"),
            "writeScope": [scope], "dependsOnKeys": [], "workflowId": "default",
            "criteria": [{"id": "c1", "text": "works", "test": "cargo test"}]})
    };
    let write_plan = |name: &str, title: Option<&str>, tasks: Value| {
        let mut plan = json!({"request": request, "tasks": tasks});
        if let Some(t) = title {
            plan["title"] = json!(t);
        }
        let path = repo.dir.path().join(name);
        std::fs::write(&path, plan.to_string()).unwrap();
        path.to_string_lossy().into_owned()
    };
    let titled = write_plan(
        "titled.json",
        Some("  Short title  "),
        json!([task("x", "src/x/**")]),
    );
    let v = json_of(&repo, &["plan", "apply", &titled, "--yes"]);
    assert_eq!(v["results"][0]["board"]["title"], "Short title", "{v}");

    // Without a title the request still names the board.
    let plain = write_plan("plain.json", None, json!([task("y", "src/y/**")]));
    let out = json_of(&repo, &["board", "create", &plain]);
    assert_eq!(out["board"]["title"], request, "{out}");

    // A one-session route collapses the plan into one task named by the title.
    let two = write_plan(
        "two.json",
        Some("Two in one"),
        json!([task("p", "src/p/a.txt"), task("q", "src/p/b.txt")]),
    );
    let v = json_of(&repo, &["plan", "apply", &two]);
    assert_eq!(v["oneTask"], true, "{v}");
    let single: Value =
        serde_json::from_str(&std::fs::read_to_string(v["file"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(single["title"], "Two in one", "{single}");
    assert_eq!(single["tasks"][0]["title"], "Two in one", "{single}");
}

/// The requirement and constraint texts stored with task `key`.
fn rules_of(repo: &Repo, key: &str) -> (Value, Value) {
    let c = Connection::open(db_of(repo)).unwrap();
    let plan: String = c
        .query_row("SELECT plan_json FROM tasks WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .unwrap();
    let v: Value = serde_json::from_str(&plan).unwrap();
    (v["requirements"].clone(), v["constraints"].clone())
}

#[test]
fn a_plan_added_to_a_board_keeps_its_rules() {
    let repo = Repo::new();
    let id = board(&repo, "Live core", BoardMode::Shared, None);
    let mut plan: Value =
        serde_json::from_str(&std::fs::read_to_string(plan_file(&repo)).unwrap()).unwrap();
    plan["tasks"][0]["covers"] = json!(["R1"]);
    plan["requirements"] = json!([{"id": "R1", "text": "Rule one."}]);
    plan["constraints"] = json!(["No new crates."]);
    let path = repo.dir.path().join("rules.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    let path = path.to_string_lossy().into_owned();
    let v = json_of(&repo, &["plan", "apply", &path, "--board", &id, "--yes"]);
    assert_eq!(v["target"], "add", "{v}");
    assert_eq!(
        rules_of(&repo, "a-more"),
        (
            json!([{"id": "R1", "text": "Rule one."}]),
            json!(["No new crates."])
        )
    );
}

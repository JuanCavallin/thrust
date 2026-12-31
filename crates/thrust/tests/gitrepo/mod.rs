//! Real git repositories for the worktree-mode and merge-queue tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use thrust_board::service::{BoardMode, Service, WorktreeInfo};
use thrust_core::plan::{PlanFile, PlannedTask};
use thrust_git::RepoId;

/// Runs git in `dir` and returns trimmed stdout; panics with stderr on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_raw(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub fn git_raw(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git runs")
}

/// A repo on `main` with one commit, in a temp dir.
pub struct Repo {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Repo {
    pub fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        // A canonical path, so worktree paths git prints compare equal.
        let root = dunce(&root);
        for (rel, content) in template() {
            let path = root.join(rel);
            match content {
                Some(bytes) => std::fs::write(&path, bytes).unwrap(),
                None => std::fs::create_dir_all(&path).unwrap(),
            }
        }
        // The index holds the template files' times: read these instead.
        git(&root, &["reset", "-q"]);
        Repo { dir, root }
    }

    pub fn id(&self) -> RepoId {
        thrust_git::repo_key(&self.root).unwrap().unwrap()
    }

    pub fn sha(&self, rev: &str) -> String {
        git(&self.root, &["rev-parse", rev])
    }
}

/// What a new [`Repo`] holds, made with git once per test program and written out for each test:
/// seven git calls become one. Every directory comes before what is in it.
fn template() -> &'static [(PathBuf, Option<Vec<u8>>)] {
    static FILES: OnceLock<Vec<(PathBuf, Option<Vec<u8>>)>> = OnceLock::new();
    FILES.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        write(root, "README.md", "hello\n");
        write(root, "src/a/a.txt", "a1\nshared line\na3\n");
        commit_all(root, "init");
        let mut files = Vec::new();
        let mut dirs = vec![PathBuf::new()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(root.join(&d)).unwrap() {
                let e = e.unwrap();
                let rel = d.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    files.push((rel.clone(), None));
                    dirs.push(rel);
                } else if e.path().extension().is_none_or(|x| x != "sample") {
                    files.push((rel, Some(std::fs::read(e.path()).unwrap())));
                }
            }
        }
        files
    })
}

/// `canonicalize` without the `\\?\` prefix on Windows.
pub fn dunce(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap();
    let s = c.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => c,
    }
}

/// Where `task start` puts the worktree of `key` on `board`.
pub fn task_folder(root: &Path, board: &str, key: &str) -> PathBuf {
    let short = thrust_board::service::merge::board_short(board);
    root.join(".thrust")
        .join("worktrees")
        .join(format!("{short}-{key}"))
}

pub fn write(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

pub fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

/// `git add -A && git commit`; returns the new HEAD.
pub fn commit_all(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

pub fn task_planned(key: &str, scope: &str) -> PlannedTask {
    PlannedTask {
        key: key.into(),
        title: format!("Task {key}"),
        acceptance: format!("do {key}"),
        write_scope: vec![scope.into()],
        depends_on_keys: vec![],
        workflow_id: "default".into(),
        criteria: None,
        extra: Default::default(),
    }
}

/// A started board over `tasks` (key, scope), created by session `planner`.
pub fn board(
    svc: &Service<'_>,
    repo: &Repo,
    mode: BoardMode,
    target: Option<&str>,
    tasks: &[(&str, &str)],
    verify: Option<&[&str]>,
) -> String {
    let plan = PlanFile {
        request: None,
        verify: verify.map(|v| v.iter().map(|s| s.to_string()).collect()),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: tasks.iter().map(|(k, s)| task_planned(k, s)).collect(),
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some("B"),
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

pub fn info(dir: &Path) -> WorktreeInfo {
    thrust_board::service::merge::worktree_info(dir).expect("a worktree")
}

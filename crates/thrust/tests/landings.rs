//! The landings ledger: every first-parent commit of the main branch becomes one row, with its
//! task when a board landed it, and marks which landing reverted or soon fixed which.

mod common;
mod gitrepo;

use std::path::Path;
use std::process::Command;

use common::*;
use gitrepo::{Repo, git, write};
use thrust_board::service::{BoardMode, causes, landings};

/// 2026-01-01T00:00:00Z, the hour 0 of [`World::commit`].
const T0: i64 = 1_767_225_600;

#[derive(Debug, PartialEq, Clone, Default)]
struct Row {
    source: String,
    task: Option<String>,
    paths: Vec<String>,
    reverted_by: Option<String>,
    fixed_by: Option<String>,
}

struct World {
    f: Fixture,
    repo: Repo,
    board: String,
    key: String,
}

fn git_at(dir: &Path, hour: i64, args: &[&str]) {
    let at = format!("{} +0000", T0 + hour * 3600);
    let out = Command::new("git")
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_COMMITTER_DATE", &at)
        .env("GIT_AUTHOR_DATE", &at)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

impl World {
    /// A repo whose one commit is already captured.
    fn new() -> World {
        let f = setup();
        let repo = Repo::new();
        let key = repo.id().key;
        let board = gitrepo::board(
            &f.svc(),
            &repo,
            BoardMode::Worktree,
            None,
            &[("a", "src/a/**"), ("b", "src/b/**")],
            None,
        );
        let w = World {
            f,
            repo,
            board,
            key,
        };
        assert_eq!(w.capture(), 1);
        w
    }

    fn capture(&self) -> usize {
        landings::capture(&self.f.svc(), &self.key).unwrap()
    }

    /// Commits `text` to `path` at `hour`; returns the sha.
    fn commit(&self, hour: i64, path: &str, text: &str, msg: &str) -> String {
        write(&self.repo.root, path, text);
        git(&self.repo.root, &["add", "-A"]);
        git_at(&self.repo.root, hour, &["commit", "-q", "-m", msg]);
        self.repo.sha("HEAD")
    }

    fn id(&self, key: &str) -> String {
        task_by_key(&self.f.svc(), &self.board, key).id
    }

    /// A merge item of task `key` landed `gate`, the main branch having been at `base`.
    fn landed(&self, key: &str, gate: &str, base: Option<&str>) {
        let task = self.id(key);
        self.f
            .store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO merge_items (id, board_id, task_id, claim_token, branch,
                       head_sha, gate_sha, base_sha, state, updated_at)
                     VALUES ('m-' || ?2, ?1, ?2, 1, 'br', ?3, ?3, ?4, 'landed', 'x')",
                    (&self.board, &task, gate, base),
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn row(&self, sha: &str) -> Option<Row> {
        self.f
            .store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT source, task_id, paths_json, reverted_by, fixed_by FROM landings
                     WHERE repo_root = ?1 AND sha = ?2",
                    [&self.key, sha],
                    |r| {
                        let paths: String = r.get(2)?;
                        Ok(Row {
                            source: r.get(0)?,
                            task: r.get(1)?,
                            paths: serde_json::from_str(&paths).unwrap(),
                            reverted_by: r.get(3)?,
                            fixed_by: r.get(4)?,
                        })
                    },
                )
                .ok())
            })
            .unwrap()
    }

    fn count(&self) -> i64 {
        self.f
            .store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM landings", [], |r| r.get(0))?))
            .unwrap()
    }
}

#[test]
fn the_first_capture_is_history_and_later_commits_are_direct() {
    let w = World::new();
    let first = w.row(&w.repo.sha("HEAD")).unwrap();
    assert_eq!(first.source, "backfill");
    assert_eq!(first.paths, ["README.md", "src/a/a.txt"]);

    let one = w.commit(1, "src/a/ä b.txt", "x", "feat: one");
    let two = w.commit(2, "src/a/a.txt", "y", "feat: two");
    assert_eq!(w.capture(), 2);
    let row = w.row(&one).unwrap();
    assert_eq!((row.source.as_str(), row.task), ("direct", None));
    assert_eq!(row.paths, ["src/a/ä b.txt"], "an odd name stays as it is");
    assert_eq!(w.row(&two).unwrap().paths, ["src/a/a.txt"]);
    assert_eq!(w.capture(), 0, "the cursor has moved");
    let outcomes: i64 =
        w.f.store
            .read(|c| Ok(c.query_row("SELECT count(*) FROM task_outcomes", [], |r| r.get(0))?))
            .unwrap();
    assert_eq!(outcomes, 0, "a landing is not a task outcome");
}

#[test]
fn every_commit_a_task_landed_names_it() {
    let w = World::new();
    let base = w.repo.sha("HEAD");
    let one = w.commit(1, "src/a/1.txt", "1", "feat: one");
    let two = w.commit(2, "src/a/2.txt", "2", "feat: two");
    // Captured by another session before the item was marked landed.
    assert_eq!(w.capture(), 2);
    assert_eq!(w.row(&two).unwrap().source, "direct");
    w.landed("a", &two, Some(&base));
    assert_eq!(w.capture(), 0);
    for sha in [&one, &two] {
        let r = w.row(sha).unwrap();
        assert_eq!((r.source.as_str(), r.task), ("board", Some(w.id("a"))));
    }
    // An item from before its base was recorded names only the gated commit.
    let three = w.commit(3, "src/b/1.txt", "1", "feat: three");
    let four = w.commit(4, "src/b/2.txt", "2", "feat: four");
    w.landed("b", &four, None);
    assert_eq!(w.capture(), 2);
    assert_eq!(w.row(&three).unwrap().source, "direct");
    assert_eq!(w.row(&four).unwrap().task, Some(w.id("b")));
}

#[test]
fn a_merge_commit_is_one_landing_and_knows_what_it_brought_in() {
    let w = World::new();
    let root = &w.repo.root;
    git(root, &["checkout", "-q", "-b", "side"]);
    let gate = w.commit(1, "src/a/side.txt", "s", "feat: side");
    git(root, &["checkout", "-q", "main"]);
    w.commit(2, "src/b/main.txt", "m", "feat: main");
    git_at(
        root,
        3,
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );
    let merge = w.repo.sha("HEAD");
    git(root, &["checkout", "-q", "-b", "plain"]);
    w.commit(4, "src/b/plain.txt", "p", "feat: plain");
    git(root, &["checkout", "-q", "main"]);
    git_at(
        root,
        5,
        &["merge", "-q", "--no-ff", "-m", "merge plain", "plain"],
    );
    let plain = w.repo.sha("HEAD");
    w.landed("a", &gate, None);

    assert_eq!(w.capture(), 3);
    assert_eq!(w.row(&gate), None, "not on the first-parent line");
    let r = w.row(&merge).unwrap();
    assert_eq!((r.source.as_str(), r.task), ("board", Some(w.id("a"))));
    assert_eq!(r.paths, ["src/a/side.txt"], "what it changed on main");
    let r = w.row(&plain).unwrap();
    assert_eq!((r.source.as_str(), r.task), ("direct", None));
}

#[test]
fn a_revert_marks_its_landing_until_it_is_reverted_itself() {
    let w = World::new();
    let one = w.commit(1, "src/a/a.txt", "one", "feat: one");
    git_at(&w.repo.root, 2, &["revert", "--no-edit", &one]);
    let undo = w.repo.sha("HEAD");
    w.capture();
    assert_eq!(w.row(&one).unwrap().reverted_by, Some(undo.clone()));
    git_at(&w.repo.root, 3, &["revert", "--no-edit", &undo]);
    let redo = w.repo.sha("HEAD");
    w.capture();
    assert_eq!(w.row(&undo).unwrap().reverted_by, Some(redo));
    assert_eq!(w.row(&one).unwrap().reverted_by, None, "it is back");
}

#[test]
fn a_fix_marks_the_last_landing_that_shares_a_source_file() {
    let w = World::new();
    let old = w.commit(1, "src/a/a.txt", "1", "feat: old");
    let new = w.commit(2, "src/a/a.txt", "2", "feat: new");
    let docs = w.commit(3, "docs/x.md", "1", "docs: x");
    write(&w.repo.root, "docs/x.md", "2");
    let fix = w.commit(4, "src/a/a.txt", "3", "fix(a): it");
    // 60 hours later the window has closed.
    let late = w.commit(64, "src/a/a.txt", "4", "fix: late");
    w.capture();
    assert_eq!(w.row(&new).unwrap().fixed_by, Some(fix.clone()));
    for sha in [&old, &docs, &fix, &late] {
        assert_eq!(w.row(sha).unwrap().fixed_by, None, "{sha}");
    }
}

#[test]
fn rewritten_history_drops_the_landings_that_are_gone() {
    let w = World::new();
    let keep = w.commit(1, "src/a/a.txt", "1", "feat: keep");
    let gone = w.commit(2, "src/a/a.txt", "2", "feat: gone");
    assert_eq!(w.capture(), 2);
    git(&w.repo.root, &["reset", "-q", "--hard", &keep]);
    let new = w.commit(3, "src/a/a.txt", "3", "feat: new");
    assert_eq!(w.capture(), 1);
    assert_eq!(w.row(&gone), None);
    assert_eq!(w.row(&new).unwrap().source, "direct");
    assert_eq!(w.count(), 3);
}

/// An amended fix takes the place of the one it was, and a revert that is gone undoes nothing.
#[test]
fn rewritten_history_takes_back_its_marks() {
    let w = World::new();
    let x = w.commit(1, "src/a/a.txt", "1", "feat: x");
    let y = w.commit(2, "src/b/b.txt", "1", "feat: y");
    let old = w.commit(3, "src/a/a.txt", "2", "fix: x");
    let undo = w.commit(
        4,
        "src/b/b.txt",
        "2",
        &format!("undo\n\nThis reverts commit {y}."),
    );
    w.capture();
    assert_eq!(w.row(&x).unwrap().fixed_by, Some(old.clone()));
    assert_eq!(w.row(&y).unwrap().reverted_by, Some(undo));
    w.f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO failure_resolutions
                   (repo_root, signature, landing_sha, commit_sha, paths_json, at)
                 SELECT repo_root, 's-' || sha, sha, sha, '[]', 'x' FROM landings
                 WHERE sha IN (?1, ?2)",
                [&x, &old],
            )?;
            Ok(())
        })
        .unwrap();

    git(&w.repo.root, &["reset", "-q", "--hard", &y]);
    let new = w.commit(5, "src/a/a.txt", "3", "fix: x");
    w.capture();
    assert_eq!(w.row(&x).unwrap().fixed_by, Some(new));
    assert_eq!(w.row(&y).unwrap().reverted_by, None);
    let cited: Vec<String> =
        w.f.store
            .read(|c| {
                Ok(c.prepare("SELECT landing_sha FROM failure_resolutions")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            })
            .unwrap();
    assert_eq!(cited, [x]);
}

#[test]
fn a_cursor_git_no_longer_has_starts_over() {
    let w = World::new();
    w.commit(1, "src/a/a.txt", "1", "feat: one");
    w.f.store
        .write(|tx| {
            tx.execute(
                "UPDATE meta SET value = ?1 WHERE key LIKE 'landings.cursor:%'",
                ["d".repeat(40)],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(w.capture(), 2);
    assert_eq!(w.count(), 2);
    assert_eq!(w.capture(), 0);
}

#[test]
fn only_the_main_branch_counts() {
    let w = World::new();
    git(&w.repo.root, &["checkout", "-q", "-b", "topic"]);
    w.commit(1, "src/a/a.txt", "1", "feat: topic");
    assert_eq!(w.capture(), 0);

    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "-b", "trunk"]);
    let key = thrust_git::repo_key(bare.path()).unwrap().unwrap().key;
    assert_eq!(landings::capture(&w.f.svc(), &key).unwrap(), 0);
}

#[test]
fn a_file_that_is_gone_or_a_manifest_is_not_a_cause() {
    let w = World::new();
    w.commit(1, "src/a/old.txt", "1", "feat: old");
    w.commit(2, "src/a/old.txt", "2", "fix: old");
    std::fs::remove_file(w.repo.root.join("src/a/old.txt")).unwrap();
    write(&w.repo.root, "Cargo.toml", "1");
    w.commit(90, "src/a/new.txt", "1", "feat: rename");
    write(&w.repo.root, "Cargo.toml", "2");
    w.commit(91, "src/a/new.txt", "2", "fix: new");
    w.capture();
    let now = w.f.store.now();
    w.f.store
        .write(|tx| {
            tx.execute("UPDATE landings SET landed_at = ?1", [&now])?;
            Ok(())
        })
        .unwrap();
    let said: Vec<String> = causes::collect(&w.f.svc(), &w.key)
        .unwrap()
        .into_iter()
        .map(|c| c.summary)
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("src/a/new.txt"), "{said:?}");
}

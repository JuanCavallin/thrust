//! `thrust merge run` (spec §5): the test-gated merge queue, each case in a temp repo with real git.

mod common;
mod gitrepo;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::*;
use gitrepo::*;
use thrust_board::proc::RunResult;
use thrust_board::service::merge::lock::{Acquire, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, DrainReport, VerifyFn, drain_with};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};
use thrust_core::state::TaskStatus;
use thrust_store::rusqlite;

/// Every verify the gate ran: its cwd.
type Calls = Rc<RefCell<Vec<PathBuf>>>;

fn ran(exit: i32, out: &str) -> RunResult {
    RunResult {
        exit,
        output_tail: out.into(),
        timed_out: false,
    }
}

/// A verify that is red wherever `RED` exists in the checkout.
fn red_file_verify(calls: &Calls) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        if cwd.join("RED").exists() {
            ran(1, "boom: RED exists")
        } else {
            ran(0, "ok")
        }
    })
}

fn opts(verify: VerifyFn<'_>) -> DrainOptions<'_> {
    DrainOptions {
        verify,
        // No waiting between infra retries, and the host's free disk is nobody's business here.
        infra_backoff: Duration::ZERO,
        disk: thrust_board::proc::DiskGuard::off(),
        // Each item takes the gate alone here; batching has its own tests (merge_batch.rs).
        batch: Some(1),
        ..DrainOptions::new(true)
    }
}

fn lock(f: &Fixture) -> MergeLock {
    match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    }
}

fn run(svc: &Service<'_>, f: &Fixture, o: DrainOptions<'_>) -> DrainReport {
    let l = lock(f);
    drain_with(svc, &l, o).unwrap()
}

/// A started worktree-mode board on `main` with verify `["check"]`.
fn wboard(svc: &Service<'_>, repo: &Repo, tasks: &[(&str, &str)]) -> String {
    board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        tasks,
        Some(&["check"]),
    )
}

/// Starts `key` as `session`, lets `work` change its worktree, then `task done` there.
fn done(
    svc: &Service<'_>,
    repo: &Repo,
    b: &str,
    key: &str,
    session: &str,
    work: impl FnOnce(&Path),
) -> (String, PathBuf) {
    let t = task_by_key(svc, b, key);
    let (_, wt) = svc.start_task(&t.id, session, None, &repo.root).unwrap();
    work(&wt.path);
    svc.mark_review(&t.id, session, Some(&info(&wt.path)))
        .unwrap();
    (t.id, wt.path)
}

fn add_commit(wt: &Path, rel: &str, text: &str) -> String {
    write(wt, rel, text);
    commit_all(wt, &format!("edit {rel}"))
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

fn status(svc: &Service<'_>, task: &str) -> (TaskStatus, Option<String>) {
    let t = svc.get_task(task).unwrap().unwrap();
    (t.status, t.reason)
}

/// Whether `rev:path` exists.
fn has_file(repo: &Repo, rev: &str, path: &str) -> bool {
    git_raw(&repo.root, &["cat-file", "-e", &format!("{rev}:{path}")])
        .status
        .success()
}

/// Moves `main` (checked out nowhere) by one empty commit, as another merge would.
fn bump_main(root: &Path) -> String {
    let tree = git(root, &["rev-parse", "main^{tree}"]);
    let c = git(
        root,
        &["commit-tree", &tree, "-p", "main", "-m", "elsewhere"],
    );
    git(root, &["update-ref", "refs/heads/main", &c]);
    c
}

/// A commit on the checked-out `main` that rewrites line 2 of src/a/a.txt.
fn conflicting_main(repo: &Repo, line: &str) -> String {
    write(&repo.root, "src/a/a.txt", &format!("a1\n{line}\na3\n"));
    commit_all(&repo.root, "main changes line 2")
}

/// The item's `verify` gate steps: all of them, and those the verify cache answered.
fn verify_steps(f: &Fixture, item_id: &str) -> (i64, i64) {
    f.store
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*), coalesce(sum(cached), 0) FROM gate_steps
                 WHERE item_id = ?1 AND step = 'verify'",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap()
}

fn planner_inbox(svc: &Service<'_>, b: &str) -> Vec<String> {
    svc.inbox("planner", b)
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect()
}

#[test]
fn stop_flag_ends_drain_between_items() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let (bt, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let mut o = opts(Box::new(move |_, _| {
        // The runner is told to stop while the first gate runs.
        s2.store(true, Ordering::SeqCst);
        ran(0, "ok")
    }));
    o.stop = Some(stop);
    let r = run(&svc, &f, o);
    assert_eq!(r.stopped.as_deref(), Some("stopped"), "{r:?}");
    assert_eq!(
        item(&svc, &a).state,
        ItemState::Landed,
        "the item in hand finishes"
    );
    assert_eq!(item(&svc, &bt).state, ItemState::Queued, "the next waits");
}

/// While a person has the board paused no new merge gate starts: its queued items wait, the
/// report says so, and `board resume` lets them land. A board the runner paused for a plan limit
/// still merges (a gate takes none of the plan).
#[test]
fn a_paused_board_starts_no_merge_gate() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    svc.pause(&b).unwrap();
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(r.board_paused, std::slice::from_ref(&b), "{r:?}");
    assert!(r.items.is_empty(), "{r:?}");
    assert!(calls.borrow().is_empty(), "no gate ran");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);
    assert!(!has_file(&repo, "main", "src/a/new.txt"));
    let json = serde_json::to_string(&r).unwrap();
    assert!(json.contains("\"boardPaused\""), "{json}");

    // The runner's own plan-limit pause is not a person's: merging goes on.
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, '2099-01-01T00:00:00.000Z')",
                [format!("runner.pausedUntil:{b}")],
            )?;
            Ok(())
        })
        .unwrap();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert!(r.board_paused.is_empty(), "{r:?}");
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert!(has_file(&repo, "main", "src/a/new.txt"));
}

/// `merge run --force` is a person's call: it gates the items of a board they paused, so the
/// queue can be drained by hand without resuming the board's workers. The automatic drains never
/// set it, and the board stays paused afterwards.
#[test]
fn a_forced_drain_gates_a_paused_board_and_leaves_it_paused() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    svc.pause(&b).unwrap();
    let calls: Calls = Default::default();

    // The default (what the hook trigger and `thrust run` use) still waits.
    assert!(!DrainOptions::new(true).force);
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(r.board_paused, std::slice::from_ref(&b), "{r:?}");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);

    let forced = DrainOptions {
        force: true,
        ..opts(red_file_verify(&calls))
    };
    let r = run(&svc, &f, forced);
    assert!(r.board_paused.is_empty(), "{r:?}");
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert!(has_file(&repo, "main", "src/a/new.txt"));
    assert_eq!(
        svc.get_board(&b).unwrap().unwrap().status,
        thrust_core::state::BoardStatus::Paused,
        "forcing the queue does not resume the board"
    );
}

/// The flag on the command line: without it `merge run` says the board is paused and lands
/// nothing; with it the item lands.
#[test]
fn merge_run_force_drains_a_paused_board_by_hand() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["git", "--version"]),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    svc.pause(&b).unwrap();
    let merge_run = |extra: &[&str]| {
        let out = assert_cmd::Command::cargo_bin("thrust")
            .unwrap()
            .args(["merge", "run", "--once", "--board", &b])
            .args(extra)
            .current_dir(&repo.root)
            .env("THRUST_BOARD_DB", f.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{text} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        text
    };
    let text = merge_run(&[]);
    assert!(text.contains("is paused"), "{text}");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);

    let text = merge_run(&["--force"]);
    assert!(!text.contains("is paused"), "{text}");
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{text}");
    assert!(has_file(&repo, "main", "src/a/new.txt"));
}

/// A board's repository is its `.git` directory. Git before 2.45 refuses to work from inside one
/// when `safe.bareRepository` is `explicit`, which some terminals set for every command.
#[test]
fn merge_run_lands_where_git_refuses_bare_repositories() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["git", "--version"]),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let out = assert_cmd::Command::cargo_bin("thrust")
        .unwrap()
        .args(["merge", "run", "--once", "--board", &b])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.bareRepository")
        .env("GIT_CONFIG_VALUE_0", "explicit")
        .output()
        .unwrap();
    assert_eq!(
        item(&svc, &a).state,
        ItemState::Landed,
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(has_file(&repo, "main", "src/a/new.txt"));
}

/// Work a person merged by hand is recorded without a check, and says so; other queued work and
/// agents' own sessions get nothing from it.
#[test]
fn merge_run_merged_records_only_hand_merged_work() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    // This check always fails: anything that lands did so without it.
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**"), ("b", "src/b/**")],
        Some(&["git", "no-such-command"]),
    );
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let (other, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    let tip = git(&wt, &["rev-parse", "HEAD"]);
    git(&repo.root, &["update-ref", "refs/heads/main", &tip]);
    let merge_run = |agent: bool| {
        let mut c = assert_cmd::Command::cargo_bin("thrust").unwrap();
        c.args(["merge", "run", "--merged", "--board", &b])
            .current_dir(&repo.root)
            .env("THRUST_BOARD_DB", f.path())
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS");
        if agent {
            c.env("THRUST_HEADLESS", "1");
        }
        c.output().unwrap().status.code()
    };
    assert_ne!(merge_run(true), Some(0));
    assert_eq!(item(&svc, &a).state, ItemState::Queued);

    assert_eq!(merge_run(false), Some(0));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(it.gate_sha.as_deref(), Some(tip.as_str()));
    assert!(it.reason.unwrap().contains("ran no check"));
    assert_eq!(status(&svc, &a).0, TaskStatus::Done);
    assert_eq!(item(&svc, &other).state, ItemState::Queued);
    assert_eq!(repo.sha("refs/heads/main"), tip);
}

#[test]
fn a_related_check_runs_per_merge_is_hidden_and_the_last_merge_runs_the_full_one() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let related: Vec<String> = ["secret-check", "{files}"].map(String::from).into();
    merge::set_related_check(&svc, &b, Some(&related)).unwrap();
    let argvs: Rc<RefCell<Vec<Vec<String>>>> = Default::default();
    let verify = || -> VerifyFn<'static> {
        let argvs = argvs.clone();
        Box::new(move |argv, _| {
            argvs.borrow_mut().push(argv.to_vec());
            ran(0, "secret-output")
        })
    };

    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    run(&svc, &f, opts(verify()));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(*argvs.borrow(), [["secret-check", "src/a/new.txt"]]);
    let seen = format!("{:?}", svc.list_evidence(&a).unwrap());
    assert!(!seen.contains("secret"), "{seen}");
    let steps: String = rusqlite::Connection::open(f.path())
        .unwrap()
        .query_row(
            "SELECT coalesce(group_concat(detail), '') FROM gate_steps",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!steps.contains("secret"), "{steps}");

    // The board's last merge: its whole verify, on the same tree the related check passed.
    argvs.borrow_mut().clear();
    let (c, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    run(&svc, &f, opts(verify()));
    assert_eq!(item(&svc, &c).state, ItemState::Landed);
    assert_eq!(*argvs.borrow(), [["check"]]);
}

#[test]
fn a_worker_cannot_change_the_related_check() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let set = |agent: bool| {
        let mut c = assert_cmd::Command::cargo_bin("thrust").unwrap();
        c.args(["merge", "check", "--board", &b, "--related"])
            .arg(r#"["x","{files}"]"#)
            .current_dir(&repo.root)
            .env("THRUST_BOARD_DB", f.path())
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS");
        if agent {
            c.env("THRUST_HEADLESS", "1");
        }
        c.output().unwrap().status.code()
    };
    assert_ne!(set(true), Some(0));
    assert_eq!(set(false), Some(0));
}

#[test]
fn a_resumed_board_merges_again() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    svc.pause(&b).unwrap();
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Queued);
    svc.resume(&b).unwrap();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert!(r.board_paused.is_empty(), "{r:?}");
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
}

#[test]
fn green_lands_pinned_sha() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let calls: Calls = Default::default();
    let later = Rc::new(RefCell::new(None));
    let l2 = later.clone();
    let wt2 = wt.clone();
    let mut o = opts(red_file_verify(&calls));
    // A commit added to the branch after the gate must not land: the target is pinned.
    o.after_gate = Some(Box::new(move |_, _| {
        *l2.borrow_mut() = Some(add_commit(&wt2, "src/a/later.txt", "later\n"));
    }));
    let r = run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{r:?}");
    let gate = it.gate_sha.clone().unwrap();
    assert_eq!(repo.sha("refs/heads/main"), gate);
    assert_ne!(Some(gate.clone()), *later.borrow());
    assert!(has_file(&repo, "main", "src/a/new.txt"));
    assert!(!has_file(&repo, "main", "src/a/later.txt"));
    assert_eq!(status(&svc, &a).0, TaskStatus::Done);
    assert_eq!(calls.borrow().len(), 1);
    // The later commit is still on its branch: thrust never deletes unlanded work.
    let tip = git(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(Some(tip), *later.borrow());
}

#[test]
fn branch_moved_after_gate_regates_then_stale() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let before = repo.sha("refs/heads/main");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let calls: Calls = Default::default();
    let mut o = opts(red_file_verify(&calls));
    let n = Rc::new(RefCell::new(0));
    let n2 = n.clone();
    let root = repo.root.clone();
    // The first gate loses its CAS to another merge, so the item is re-gated; after the
    // re-gate the worker rewrites the branch: the gated SHA is no longer its work.
    o.after_gate = Some(Box::new(move |_, _| {
        *n2.borrow_mut() += 1;
        if *n2.borrow() == 1 {
            bump_main(&root);
        } else {
            git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
            add_commit(&wt, "src/a/new.txt", "rewritten\n");
        }
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Stale);
    // The foreign commit is empty: the rebased tree is the one already green, so the re-gate is
    // answered by the verify cache.
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(
        verify_steps(&f, &it.id),
        (2, 1),
        "the first gate plus one re-gate"
    );
    assert_ne!(
        repo.sha("refs/heads/main"),
        before,
        "only the foreign commit moved it"
    );
    assert!(!has_file(&repo, "main", "src/a/new.txt"));
    assert_eq!(status(&svc, &a).0, TaskStatus::Review);
    let why = it.reason.unwrap();
    assert!(why.contains(&format!("thrust merge approve {a}")), "{why}");
    assert!(planner_inbox(&svc, &b).iter().any(|m| m.contains("stale")));
}

#[test]
fn target_moved_cas_retries_twice_then_stale() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let calls: Calls = Default::default();
    let mut o = opts(red_file_verify(&calls));
    let moved = Rc::new(RefCell::new(Vec::new()));
    let m2 = moved.clone();
    let repo_root = repo.root.clone();
    // Another merge lands between every gate and its compare-and-swap.
    o.after_gate = Some(Box::new(move |_, _| {
        m2.borrow_mut().push(bump_main(&repo_root));
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Stale);
    // Three gates; the foreign commits are empty, so the tree never changes and only the first
    // gate runs verify.
    assert_eq!(verify_steps(&f, &it.id), (3, 2));
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(moved.borrow().len(), 3);
    // The target holds the last foreign commit, never a gated one.
    assert_eq!(&repo.sha("refs/heads/main"), moved.borrow().last().unwrap());
    assert!(!has_file(&repo, "main", "src/a/new.txt"));
}

#[test]
fn conflict_creates_fix_task_with_markers() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    let t0 = conflicting_main(&repo, "main line");
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Conflict, "{r:?}");
    assert_eq!(it.reason.as_deref(), Some("merge_conflict → a-fix-1"));
    assert_eq!(
        status(&svc, &a),
        (TaskStatus::Failed, Some("merge_conflict → a-fix-1".into()))
    );
    assert!(calls.borrow().is_empty());
    assert_eq!(repo.sha("refs/heads/main"), t0);

    let orig = svc.get_task(&a).unwrap().unwrap();
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert_eq!(fix.status, TaskStatus::Ready);
    assert_eq!(fix.write_scope, orig.write_scope);
    assert_eq!(fix.acceptance, orig.acceptance);
    assert!(fix.note.as_deref().unwrap().contains("src/a/a.txt"));
    assert_eq!(fix.review_worktree, orig.review_worktree);
    assert_eq!(fix.review_branch, orig.review_branch);
    // The conflict is staged as plain content on the branch, on top of the target.
    let text = read(&wt, "src/a/a.txt");
    assert!(text.contains("<<<<<<<"), "{text}");
    assert_eq!(git(&wt, &["rev-parse", "HEAD~1"]), t0);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    // Starting the fix task gives the same worktree back.
    let (_, w) = svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    assert_eq!(dunce(&w.path), dunce(&wt));
}

#[test]
fn conflict_staging_failure_restores_head() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let mut old = String::new();
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        old = add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(&repo, "main line");
    let calls: Calls = Default::default();
    let mut o = opts(red_file_verify(&calls));
    o.fail_at = Some("stage_commit".into());
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), old);
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert_eq!(read(&wt, "src/a/a.txt"), "a1\ntask line\na3\n");
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| !t.key.contains("-fix-"))
    );
    assert_eq!(status(&svc, &a).0, TaskStatus::Review);
}

#[test]
fn two_fix_generations_then_held() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(&repo, "main line 1");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Conflict);

    for (n, session) in [(1, "s2"), (2, "s3")] {
        let fix = task_by_key(&svc, &b, &format!("a-fix-{n}"));
        svc.start_task(&fix.id, session, None, &repo.root).unwrap();
        add_commit(&wt, "src/a/a.txt", &format!("a1\nresolved {n}\na3\n"));
        // The target moves again, conflicting with the resolution.
        conflicting_main(&repo, &format!("main line {}", n + 1));
        svc.mark_review(&fix.id, session, Some(&info(&wt))).unwrap();
        let fit = item(&svc, &fix.id);
        assert_eq!(fit.fix_of.as_deref(), Some(a.as_str()));
        run(&svc, &f, opts(red_file_verify(&calls)));
    }
    let f1 = task_by_key(&svc, &b, "a-fix-1");
    assert_eq!(item(&svc, &f1.id).state, ItemState::Conflict);
    let f2 = task_by_key(&svc, &b, "a-fix-2");
    let it = item(&svc, &f2.id);
    assert_eq!(it.state, ItemState::Held);
    assert!(
        it.reason.as_deref().unwrap().contains("2 fix"),
        "{:?}",
        it.reason
    );
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.key != "a-fix-3")
    );
    assert!(calls.borrow().is_empty());
}

#[test]
fn flaky_rerun_green_lands_with_signal() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let n = Rc::new(RefCell::new(0));
    let n2 = n.clone();
    let o = opts(Box::new(move |_, _| {
        *n2.borrow_mut() += 1;
        if *n2.borrow() == 1 {
            ran(1, "flake")
        } else {
            ran(0, "ok")
        }
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(*n.borrow(), 2);
    let ev = svc.list_evidence(&a).unwrap();
    assert!(
        ev.iter()
            .any(|e| e.data["flaky"] == serde_json::json!(true)),
        "{ev:?}"
    );
}

#[test]
fn owned_red_creates_fix() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "RED", "x\n");
    });
    let calls = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let c2 = calls.clone();
    let long = format!("{}\nTHE END", "x".repeat(5000));
    let o = opts(Box::new(move |_, cwd| {
        c2.borrow_mut().push(cwd.to_path_buf());
        if cwd.join("RED").exists() {
            ran(1, &long)
        } else {
            ran(0, "ok")
        }
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Red);
    assert_eq!(it.reason.as_deref(), Some("gate_red → a-fix-1"));
    assert_eq!(
        status(&svc, &a),
        (TaskStatus::Failed, Some("gate_red → a-fix-1".into()))
    );
    // Twice in the worktree, once at the target's tip in a scratch worktree.
    let calls = calls.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(dunce(&calls[0]), dunce(&wt));
    assert!(!calls[2].exists(), "the scratch worktree is removed");
    assert!(
        calls[2].to_string_lossy().contains(".base-"),
        "{:?}",
        calls[2]
    );
    let fix = task_by_key(&svc, &b, "a-fix-1");
    let note = fix.note.unwrap();
    assert!(note.contains("THE END"));
    assert!(note.chars().count() <= 2000, "{}", note.chars().count());
    assert_eq!(
        fix.review_worktree,
        svc.get_task(&a).unwrap().unwrap().review_worktree
    );
}

#[test]
fn base_red_holds_and_pauses_merges() {
    let repo = Repo::new();
    write(&repo.root, "RED", "base is red\n");
    commit_all(&repo.root, "red base");
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let (bt, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Held);
    assert_eq!(item(&svc, &bt).state, ItemState::Queued);
    assert_eq!(calls.borrow().len(), 3);
    assert!(!r.paused.is_empty(), "{r:?}");
    assert!(
        planner_inbox(&svc, &b)
            .iter()
            .any(|m| m.contains("base") && m.contains("red"))
    );
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| !t.key.contains("-fix-"))
    );

    // Paused at this target SHA: nothing runs.
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(calls.borrow().len(), 3);
    assert_eq!(item(&svc, &bt).state, ItemState::Queued);

    // Someone fixes the base: the target moved, so merges resume.
    git(&repo.root, &["rm", "-q", "RED"]);
    git(&repo.root, &["commit", "-q", "-m", "fix base"]);
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &bt).state, ItemState::Landed);
}

#[test]
fn env_failure_held_no_fix() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["does-not-exist"]),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let before = repo.sha("refs/heads/main");
    // The real executor: a missing program exits 127.
    run(&svc, &f, DrainOptions::new(true));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    assert!(
        it.reason.as_deref().unwrap().contains("127"),
        "{:?}",
        it.reason
    );
    assert_eq!(status(&svc, &a).0, TaskStatus::Review);
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| !t.key.contains("-fix-"))
    );
    assert_eq!(repo.sha("refs/heads/main"), before);
}

#[test]
fn manual_approval_parks_then_regates() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let before = repo.sha("refs/heads/main");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    assert_eq!(repo.sha("refs/heads/main"), before);
    assert_eq!(calls.borrow().len(), 1);

    let it = merge::approve(&svc, &a).unwrap();
    assert_eq!(it.state, ItemState::Queued);
    run(&svc, &f, opts(red_file_verify(&calls)));
    // Approval re-gates; the unchanged tree is a known green, answered by the verify cache.
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(verify_steps(&f, &item(&svc, &a).id), (2, 1));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(repo.sha("refs/heads/main"), it.gate_sha.unwrap());
}

#[test]
fn claim_token_mismatch_is_stale() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE tasks SET claim_token = claim_token + 1 WHERE id = ?1",
                rusqlite::params![a],
            )?;
            Ok(())
        })
        .unwrap();
    let before = repo.sha("refs/heads/main");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Stale);
    assert!(it.reason.as_deref().unwrap().contains("claim token"));
    assert!(calls.borrow().is_empty());
    assert_eq!(repo.sha("refs/heads/main"), before);
}

#[test]
fn target_worktree_dirty_requeues_and_stops() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**"), ("b", "src/b/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let (bt, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    // The person is editing in their own checkout of the target.
    write(&repo.root, "README.md", "my unsaved work\n");
    let before = repo.sha("HEAD");
    let calls: Calls = Default::default();
    let r = run(&svc, &f, opts(red_file_verify(&calls)));
    assert!(r.stopped.is_some(), "{r:?}");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);
    assert_eq!(item(&svc, &bt).state, ItemState::Queued);
    assert!(
        calls.borrow().is_empty(),
        "a dirty target is found before any rebase or verify"
    );
    assert_eq!(read(&repo.root, "README.md"), "my unsaved work\n");
    assert_eq!(repo.sha("HEAD"), before);
    assert_eq!(repo.sha("refs/heads/main"), before);
    assert_eq!(status(&svc, &a).0, TaskStatus::Review);
    assert!(planner_inbox(&svc, &b).iter().any(|m| m.contains("dirty")));
}

#[test]
fn target_checked_out_clean_ff_in_place() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let before = repo.sha("HEAD");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    let gate = it.gate_sha.unwrap();
    assert_eq!(repo.sha("HEAD"), gate);
    let base: String = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT base_sha FROM merge_items WHERE id = ?1",
                [&it.id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(base, before);
    assert_eq!(
        git(&repo.root, &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
    assert_eq!(read(&repo.root, "src/a/new.txt"), "new\n");
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), "");
    assert_eq!(status(&svc, &a).0, TaskStatus::Done);
    // Thrust made the branch and its worktree; both go once landed.
    assert!(!wt.exists());
    assert!(
        git_raw(&repo.root, &["rev-parse", "--verify", "-q", &it.branch])
            .status
            .code()
            != Some(0)
    );
}

#[test]
fn leftover_edits_committed() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
        write(wt, "src/a/left.txt", "forgot to commit\n");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert!(has_file(&repo, "main", "src/a/left.txt"));
    let log = git(&repo.root, &["log", "--format=%s", "main"]);
    assert!(log.contains("thrust: leftover edits for a"), "{log}");
}

#[test]
fn cachedir_excluded_before_add() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
        write(
            wt,
            "build/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        write(wt, "build/out.bin", "binary\n");
        write(wt, "src/a/left.txt", "left\n");
    });
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert!(has_file(&repo, "main", "src/a/left.txt"));
    assert!(!has_file(&repo, "main", "build/out.bin"));
    assert!(!has_file(&repo, "main", "build/CACHEDIR.TAG"));
    let exclude = read(&repo.root, ".git/info/exclude");
    assert!(exclude.lines().any(|l| l == "/build/"), "{exclude}");
}

#[test]
fn second_runner_exits_when_locked() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let held = lock(&f);
    match MergeLock::acquire(&f.path()).unwrap() {
        Acquire::Held(h) => assert_eq!(h.map(|h| h.pid), Some(std::process::id())),
        Acquire::Got(_) => panic!("a second lock while the first is held"),
    }
    // Another process: it names the holder and exits 0 without touching the queue.
    let out = assert_cmd::Command::cargo_bin("thrust")
        .unwrap()
        .args(["merge", "run", "--once"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("already running"), "{stdout}");
    assert!(stdout.contains(&std::process::id().to_string()), "{stdout}");
    assert_eq!(item(&svc, &a).state, ItemState::Queued);
    drop(held);
    assert!(matches!(
        MergeLock::acquire(&f.path()).unwrap(),
        Acquire::Got(_)
    ));
}

/// A pid that is certainly not running: a child that has exited.
fn dead_pid() -> i64 {
    let mut c = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = c.id();
    c.wait().unwrap();
    pid as i64
}

fn force_running(f: &Fixture, item: &str, gate: Option<&str>) {
    let pid = dead_pid();
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE merge_items SET state = 'running', runner_pid = ?1,
                   gate_sha = COALESCE(?2, gate_sha), started_at = updated_at WHERE id = ?3",
                rusqlite::params![pid, gate, item],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn recovers_mid_rebase_after_kill() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let mut head = String::new();
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        head = add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(&repo, "main line");
    // A runner was killed in the middle of the rebase.
    let r = git_raw(&wt, &["rebase", "main"]);
    assert!(!r.status.success());
    let rebasing = |wt: &Path| {
        let p = git(wt, &["rev-parse", "--git-path", "rebase-merge"]);
        wt.join(p).exists()
    };
    assert!(rebasing(&wt));
    let id = item(&svc, &a).id;
    force_running(&f, &id, None);

    let calls: Calls = Default::default();
    let rep = run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(rep.recovered.len(), 1, "{rep:?}");
    assert!(rep.recovered[0].aborted_rebase);
    assert!(!rebasing(&wt));
    let it = item(&svc, &a);
    assert_eq!(it.attempt, 2);
    // Requeued, then processed: the conflict is real, so it ends as a fix task.
    assert_eq!(it.state, ItemState::Conflict);
    assert!(
        task_by_key(&svc, &b, "a-fix-1")
            .note
            .unwrap()
            .contains("src/a/a.txt")
    );
    let _ = head;
}

#[test]
fn landed_but_unmarked_recovers_as_done() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    // The runner advanced the target, then died before recording it.
    let gate = git(&wt, &["rev-parse", "HEAD"]);
    git(&repo.root, &["update-ref", "refs/heads/main", &gate]);
    let id = item(&svc, &a).id;
    force_running(&f, &id, Some(&gate));
    let calls: Calls = Default::default();
    let rep = run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(rep.recovered.len(), 1);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert_eq!(status(&svc, &a).0, TaskStatus::Done);
    assert!(calls.borrow().is_empty());
}

#[test]
fn merge_git_runs_without_hooks() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
        write(wt, "src/a/left.txt", "leftover\n");
    });
    // The target moved (no conflict), so the merge rebases, commits and fast-forwards.
    write(&repo.root, "src/b/other.txt", "other\n");
    commit_all(&repo.root, "other work");
    let marker = repo.dir.path().join("hook-ran");
    let hooks = repo.root.join(".git").join("hooks");
    let script = format!(
        "#!/bin/sh\necho \"$0\" >> \"{}\"\nexit 1\n",
        marker.display().to_string().replace('\\', "/")
    );
    for h in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "pre-rebase",
        "post-rewrite",
        "post-checkout",
        "post-merge",
        "reference-transaction",
    ] {
        write(&hooks, h, &script);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(hooks.join(h), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
    }
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert!(
        !marker.exists(),
        "{}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
    assert!(has_file(&repo, "main", "src/a/left.txt"));
    assert!(has_file(&repo, "main", "src/b/other.txt"));
}

#[test]
fn stop_hook_spawns_detached_runner_that_lands() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    // A real verify that passes anywhere git does.
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["git", "--version"]),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let payload = serde_json::json!({
        "session_id": "s1",
        "cwd": repo.root,
        "hook_event_name": "Stop",
    })
    .to_string();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", "Stop"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .env_remove("THRUST_HEADLESS")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
    }
    assert_eq!(child.wait().unwrap().code(), Some(0));
    // The hook returned at once; the detached runner lands the item on its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while item(&svc, &a).state != ItemState::Landed {
        assert!(std::time::Instant::now() < deadline, "{:?}", item(&svc, &a));
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(has_file(&repo, "main", "src/a/new.txt"));
    // Let the runner exit and release its lock before the temp dir goes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !matches!(MergeLock::acquire(&f.path()).unwrap(), Acquire::Got(_)) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

// ---- review round 1 -----------------------------------------------------------------------------

#[test]
fn cancel_during_gate_does_not_land() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let before = repo.sha("refs/heads/main");
    let other = f.open_again();
    let a2 = a.clone();
    // A person cancels the task while its verify runs.
    let o = opts(Box::new(move |_, _| {
        thrust_board::service::Service::new(&other, false)
            .cancel_task(&a2)
            .unwrap();
        ran(0, "ok")
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Stale, "{:?}", it.reason);
    assert_eq!(repo.sha("refs/heads/main"), before);
    assert_eq!(status(&svc, &a).0, TaskStatus::Cancelled);
}

#[test]
fn branch_moved_during_gate_goes_stale() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let before = repo.sha("refs/heads/main");
    let calls: Calls = Default::default();
    let c2 = calls.clone();
    let wt2 = wt.clone();
    // The worker rewrites the branch while the gate runs: what was tested is not its work.
    let o = opts(Box::new(move |_, cwd| {
        c2.borrow_mut().push(cwd.to_path_buf());
        git(&wt2, &["reset", "-q", "--hard", "HEAD~1"]);
        add_commit(&wt2, "src/a/other.txt", "other\n");
        ran(0, "ok")
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Stale, "{:?}", it.reason);
    assert_eq!(calls.borrow().len(), 1, "no re-gate of rewritten work");
    assert_eq!(repo.sha("refs/heads/main"), before);
}

#[test]
fn recovery_never_resets_a_dirty_worktree() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    // The worker rewrote the branch and has edits in flight when a runner died.
    git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
    let rewritten = add_commit(&wt, "src/a/mine.txt", "mine\n");
    write(&wt, "src/a/mine.txt", "unsaved\n");
    force_running(&f, &item(&svc, &a).id, None);
    let calls: Calls = Default::default();
    let rep = run(&svc, &f, opts(red_file_verify(&calls)));
    assert!(!rep.recovered[0].restored_head);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), rewritten);
    assert_eq!(read(&wt, "src/a/mine.txt"), "unsaved\n");
    assert_eq!(item(&svc, &a).state, ItemState::Stale);
}

#[test]
fn recovery_restores_cut_short_conflict_staging() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let mut head = String::new();
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        head = add_commit(wt, "src/a/new.txt", "new\n");
    });
    // Killed after staging committed but before the fix task was recorded.
    git(&wt, &["reset", "-q", "--hard", "main"]);
    git(
        &wt,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "thrust: stage merge conflict of a for a fix",
        ],
    );
    force_running(&f, &item(&svc, &a).id, None);
    let calls: Calls = Default::default();
    let rep = run(&svc, &f, opts(red_file_verify(&calls)));
    assert!(rep.recovered[0].restored_head);
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
    assert!(has_file(&repo, "main", "src/a/new.txt"));
    let _ = head;
}

#[test]
fn recovery_holds_after_three_interruptions() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let id = item(&svc, &a).id;
    f.store
        .write(|tx| {
            tx.execute("UPDATE merge_items SET attempt = 3 WHERE id = ?1", [&id])?;
            Ok(())
        })
        .unwrap();
    force_running(&f, &id, None);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Held);
    assert!(it.reason.unwrap().contains("interrupted"));
    assert!(calls.borrow().is_empty());
}

#[test]
fn landing_keeps_a_dirty_task_worktree() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let calls: Calls = Default::default();
    let mut o = opts(red_file_verify(&calls));
    let wt2 = wt.clone();
    o.after_gate = Some(Box::new(move |_, _| write(&wt2, "notes.txt", "keep me\n")));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert_eq!(read(&wt, "notes.txt"), "keep me\n");
    assert!(it.reason.unwrap().contains("kept"));
}

#[test]
fn flaky_green_is_in_the_landed_note() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let n = Rc::new(RefCell::new(0));
    let o = opts(Box::new(move |_, _| {
        *n.borrow_mut() += 1;
        if *n.borrow() == 1 {
            ran(1, "flake")
        } else {
            ran(0, "ok")
        }
    }));
    run(&svc, &f, o);
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed);
    assert!(it.reason.unwrap().contains("flaky"));
}

#[test]
fn approving_a_held_item_still_parks_for_manual_approval() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let n = Rc::new(RefCell::new(0));
    let n2 = n.clone();
    // The first gate cannot run (exit 127), nor its retry in a clean target dir: held. A
    // person retries it.
    let verify = move || -> VerifyFn<'static> {
        let n = n2.clone();
        Box::new(move |_, _| {
            *n.borrow_mut() += 1;
            if *n.borrow() == 1 {
                ran(127, "missing")
            } else {
                ran(0, "ok")
            }
        })
    };
    run(
        &svc,
        &f,
        DrainOptions {
            verify_env: Box::new(|_, _, _, _| ran(127, "missing")),
            ..opts(verify())
        },
    );
    assert_eq!(item(&svc, &a).state, ItemState::Held);
    merge::approve(&svc, &a).unwrap();
    run(&svc, &f, opts(verify()));
    assert_eq!(item(&svc, &a).state, ItemState::AwaitingApproval);
    merge::approve(&svc, &a).unwrap();
    run(&svc, &f, opts(verify()));
    assert_eq!(item(&svc, &a).state, ItemState::Landed);
}

#[test]
fn enqueue_supersedes_earlier_items_of_the_task() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let first = item(&svc, &a).id;
    force_status(&f.store, &a, "running");
    add_commit(&wt, "src/a/more.txt", "more\n");
    svc.mark_review(&a, "s1", Some(&info(&wt))).unwrap();
    let items = merge::queue::list(&svc, Some(&b)).unwrap();
    assert_eq!(items.len(), 2);
    let old = items.iter().find(|i| i.id == first).unwrap();
    assert_eq!(old.state, ItemState::Stale);
    assert!(old.reason.as_deref().unwrap().contains("superseded"));
}

/// A started worktree board where `b` depends on `a` (different scopes).
fn chained_board(svc: &Service<'_>, repo: &Repo) -> String {
    let mut bt = task_planned("b", "src/b/**");
    bt.depends_on_keys = vec!["a".into()];
    let plan = thrust_core::plan::PlanFile {
        request: None,
        verify: Some(vec!["check".into()]),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![task_planned("a", "src/a/**"), bt],
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some("B"),
            "plan.json",
            BoardMode::Worktree,
            Some("main"),
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

/// Conflicts `a`, then resolves and lands its fix; returns (a, fix id).
fn land_through_fix(svc: &Service<'_>, f: &Fixture, repo: &Repo, b: &str) -> (String, String) {
    let (a, wt) = done(svc, repo, b, "a", "s1", |wt| {
        add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(repo, "main line");
    let calls: Calls = Default::default();
    run(svc, f, opts(red_file_verify(&calls)));
    let fix = task_by_key(svc, b, "a-fix-1");
    svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    add_commit(&wt, "src/a/a.txt", "a1\nresolved\na3\n");
    svc.mark_review(&fix.id, "s2", Some(&info(&wt))).unwrap();
    run(svc, f, opts(red_file_verify(&calls)));
    assert_eq!(item(svc, &fix.id).state, ItemState::Landed);
    (a, fix.id)
}

#[test]
fn board_settles_after_fix_lands() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, fix) = land_through_fix(&svc, &f, &repo, &b);
    assert_eq!(
        status(&svc, &a),
        (TaskStatus::Done, Some("landed via a-fix-1".into()))
    );
    assert_eq!(status(&svc, &fix).0, TaskStatus::Done);
    assert_eq!(
        svc.show(&b).unwrap().board.status,
        thrust_core::state::BoardStatus::Done
    );
}

#[test]
fn dependents_of_original_unblock_after_fix_lands() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = chained_board(&svc, &repo);
    assert_eq!(task_by_key(&svc, &b, "b").status, TaskStatus::Pending);
    land_through_fix(&svc, &f, &repo, &b);
    assert_eq!(task_by_key(&svc, &b, "b").status, TaskStatus::Ready);
}

#[test]
fn retry_of_blocked_fix_task_becomes_ready() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(&repo, "main line");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert!(
        fix.depends_on.is_empty(),
        "a fix inherits the original's deps, not the original"
    );
    svc.block(&fix.id, "needs a person").unwrap();
    assert_eq!(svc.retry(&fix.id).unwrap().status, TaskStatus::Ready);
}

#[test]
fn hook_returns_before_the_detached_runner_finishes() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    // A verify that takes 5 s.
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(&["git", "-c", "alias.nap=!sleep 5", "nap"]),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let payload = serde_json::json!({ "session_id": "s1", "cwd": repo.root }).to_string();
    let start = std::time::Instant::now();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", "Stop"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .env_remove("THRUST_HEADLESS")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
    }
    // Claude Code reads the hook's pipes to EOF: a runner holding them would hang it.
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while item(&svc, &a).state != ItemState::Landed {
        assert!(std::time::Instant::now() < deadline, "{:?}", item(&svc, &a));
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !matches!(MergeLock::acquire(&f.path()).unwrap(), Acquire::Got(_)) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn board_can_still_be_edited_with_a_fix_task() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/a.txt", "a1\ntask line\na3\n");
    });
    conflicting_main(&repo, "main line");
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    task_by_key(&svc, &b, "a-fix-1");
    let added = svc.add_task(
        &b,
        &thrust_board::service::NewTask {
            key: "c".into(),
            title: "Unrelated docs".into(),
            acceptance: "docs".into(),
            write_scope: vec!["docs/**".into()],
            depends_on_keys: vec![],
        },
        None,
        None,
    );
    assert!(added.is_ok(), "{added:?}");
}

#[test]
fn approve_after_rebase_lands_not_stale() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    svc.set_merge_approval(&b, "manual").unwrap();
    let (a, wt) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let done_head = git(&wt, &["rev-parse", "HEAD"]);
    // The target moves before the gate, so the merge really rebases (rewrites) the branch.
    bump_main(&repo.root);
    let calls: Calls = Default::default();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let parked = item(&svc, &a);
    assert_eq!(parked.state, ItemState::AwaitingApproval);
    let rebased = git(&wt, &["rev-parse", "HEAD"]);
    assert_ne!(rebased, done_head, "the branch was rebased");
    assert!(
        !git_raw(&wt, &["merge-base", "--is-ancestor", &done_head, &rebased])
            .status
            .success()
    );

    merge::approve(&svc, &a).unwrap();
    run(&svc, &f, opts(red_file_verify(&calls)));
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{:?}", it.reason);
    assert_eq!(repo.sha("refs/heads/main"), it.gate_sha.unwrap());
    // The rebased tree was green at the first gate: the re-gate comes from the verify cache.
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(verify_steps(&f, &it.id), (2, 1));
}

fn memory_for(svc: &Service<'_>, task: &str, title: &str, path: &str) -> String {
    use thrust_board::service::{MemoryKind, NewMemory, ProposeOutcome};
    match svc
        .memory_propose(
            task,
            "s1",
            &NewMemory {
                kind: MemoryKind::Fact,
                title: title.into(),
                body: format!("{title} body text"),
                paths: vec![path.into()],
            },
        )
        .unwrap()
    {
        ProposeOutcome::Created { item } => item.id,
        o => panic!("{o:?}"),
    }
}

#[test]
fn land_promotes_task_memory() {
    use thrust_board::service::MemoryStatus;
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let m = memory_for(&svc, &a, "Landed note", "src/a/new.txt");
    assert_eq!(
        svc.memory_get(&m).unwrap().status,
        MemoryStatus::Quarantined
    );
    let r = run(&svc, &f, opts(red_file_verify(&Default::default())));
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert_eq!(svc.memory_get(&m).unwrap().status, MemoryStatus::Active);
}

#[test]
fn land_rejects_memory_citing_missing_path() {
    use thrust_board::service::MemoryStatus;
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let b = wboard(&svc, &repo, &[("a", "src/a/**")]);
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    // Cites a file the landed commit does not have.
    let m = memory_for(&svc, &a, "Phantom note", "src/a/never.txt");
    let r = run(&svc, &f, opts(red_file_verify(&Default::default())));
    assert_eq!(item(&svc, &a).state, ItemState::Landed, "{r:?}");
    assert_eq!(status(&svc, &a).0, TaskStatus::Done);
    let got = svc.memory_get(&m).unwrap();
    assert_eq!(got.status, MemoryStatus::Rejected);
    assert!(got.status_reason.unwrap().contains("src/a/never.txt"));
}

// ---- fix chains: the spawn guard and the red test's scope ---------------------------------------

/// A cargo test failure in `tests/a_check.rs`; `run` changes what differs between runs.
fn test_failure(run: u32, left: &str) -> String {
    format!(
        "running 1 test
test a_checks ... FAILED

---- a_checks stdout ----

thread 'a_checks' ({}) panicked at tests\\a_check.rs:{}:5:
assertion `left == right` failed
  left: {left}
 right: ok

test result: FAILED. 0 passed; 1 failed; finished in {}.{}s

error: test failed, to rerun pass `-p a --test a_check`
",
        4000 + run,
        10 + run,
        run,
        run * 7
    )
}

/// Red wherever `RED` exists, with `test_failure(n, left(n))` for the n-th red run.
fn red_test_verify(calls: &Calls, left: fn(u32) -> String) -> VerifyFn<'static> {
    let calls = calls.clone();
    Box::new(move |_, cwd| {
        calls.borrow_mut().push(cwd.to_path_buf());
        if cwd.join("RED").exists() {
            let n = calls.borrow().len() as u32;
            ran(101, &test_failure(n, &left(n)))
        } else {
            ran(0, "ok")
        }
    })
}

/// Board `a` (scope `src/a/**`) done with RED and a failing test file; one drain makes a-fix-1.
fn red_chain(svc: &Service<'_>, f: &Fixture, repo: &Repo, calls: &Calls) -> (String, PathBuf) {
    let b = wboard(svc, repo, &[("a", "src/a/**")]);
    let (a, wt) = done(svc, repo, &b, "a", "s1", |wt| {
        add_commit(wt, "tests/a_check.rs", "#[test] fn a_checks() {}\n");
        add_commit(wt, "RED", "x\n");
    });
    run(
        svc,
        f,
        opts(red_test_verify(calls, |_| "\"red\"".to_owned())),
    );
    assert_eq!(item(svc, &a).reason.as_deref(), Some("gate_red → a-fix-1"));
    (b, wt)
}

#[test]
fn red_fix_task_gets_the_failing_test_files_in_scope() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, _) = red_chain(&svc, &f, &repo, &calls);
    let fix = task_by_key(&svc, &b, "a-fix-1");
    assert_eq!(
        fix.write_scope,
        vec!["src/a/**".to_owned(), "tests/a_check.rs".to_owned()]
    );
}

#[test]
fn fix_failing_the_same_way_stops_the_chain() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, wt) = red_chain(&svc, &f, &repo, &calls);
    let fix = task_by_key(&svc, &b, "a-fix-1");
    svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    // The fix changes something, but the test fails exactly as before (other line, thread id
    // and timing).
    add_commit(&wt, "src/a/try.txt", "attempt\n");
    svc.mark_review(&fix.id, "s2", Some(&info(&wt))).unwrap();
    run(
        &svc,
        &f,
        opts(red_test_verify(&calls, |_| "\"red\"".to_owned())),
    );
    let it = item(&svc, &fix.id);
    assert_eq!(it.state, ItemState::Held, "{it:?}");
    let reason = it.reason.unwrap();
    assert!(reason.contains("same way as a"), "{reason}");
    assert!(
        svc.show(&b)
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.key != "a-fix-2"),
        "no second fix"
    );
    assert!(
        planner_inbox(&svc, &b)
            .iter()
            .any(|m| m.contains("held") && m.contains("same way"))
    );
}

#[test]
fn fix_failing_another_way_gets_the_next_fix() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, wt) = red_chain(&svc, &f, &repo, &calls);
    let fix = task_by_key(&svc, &b, "a-fix-1");
    svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    add_commit(&wt, "src/a/try.txt", "attempt\n");
    svc.mark_review(&fix.id, "s2", Some(&info(&wt))).unwrap();
    run(
        &svc,
        &f,
        opts(red_test_verify(&calls, |_| "\"closer\"".to_owned())),
    );
    assert_eq!(item(&svc, &fix.id).state, ItemState::Red);
    let f2 = task_by_key(&svc, &b, "a-fix-2");
    assert!(f2.write_scope.contains(&"tests/a_check.rs".to_owned()));
}

// ---- a fix task: scope widening and the no-op resubmit ------------------------------------------

/// The red chain with `a-fix-1` started by `s2`; returns the board, the fix task id and the worktree.
fn started_fix(
    svc: &Service<'_>,
    f: &Fixture,
    repo: &Repo,
    calls: &Calls,
) -> (String, String, PathBuf) {
    let (b, wt) = red_chain(svc, f, repo, calls);
    let fix = task_by_key(svc, &b, "a-fix-1");
    svc.start_task(&fix.id, "s2", None, &repo.root).unwrap();
    (b, fix.id, wt)
}

fn scope_update(task: &str, scope: &[&str]) -> thrust_board::service::NewProposal {
    thrust_board::service::NewProposal {
        op: thrust_board::service::ProposalOp::Update,
        task_id: Some(task.to_owned()),
        title: None,
        acceptance: None,
        write_scope: Some(scope.iter().map(|s| (*s).to_owned()).collect()),
        depends_on_keys: Vec::new(),
        reason: "the fix needs these".into(),
    }
}

#[test]
fn fix_task_test_path_proposal_is_accepted_at_once() {
    use thrust_board::service::ProposalStatus;
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, fix, _) = started_fix(&svc, &f, &repo, &calls);
    let want = [
        "src/a/**",
        "tests/a_check.rs",
        "tests/golden/expected-rust/**",
        "tests/golden/DIVERGENCES.md",
        "crates/x/tests/**",
    ];
    let p = svc
        .propose(&b, "s2", Some(&fix), &scope_update(&fix, &want))
        .unwrap();
    assert_eq!(p.status, ProposalStatus::Accepted);
    assert_eq!(p.decided_by.as_deref(), Some("system"));
    let t = svc.get_task(&fix).unwrap().unwrap();
    assert_eq!(t.status, TaskStatus::Running);
    assert_eq!(t.write_scope, want.map(str::to_owned).to_vec());
    // The planner no longer has it to decide.
    assert!(
        svc.proposals(&b, Some(ProposalStatus::Proposed))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn fix_task_source_path_proposal_waits_for_the_planner() {
    use thrust_board::service::ProposalStatus;
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, fix, _) = started_fix(&svc, &f, &repo, &calls);
    let before = svc.get_task(&fix).unwrap().unwrap().write_scope;
    let scope = [
        "src/a/**",
        "tests/a_check.rs",
        "tests/x.rs",
        "crates/x/src/**",
    ];
    let p = svc
        .propose(&b, "s2", Some(&fix), &scope_update(&fix, &scope))
        .unwrap();
    assert_eq!(p.status, ProposalStatus::Proposed);
    assert_eq!(svc.get_task(&fix).unwrap().unwrap().write_scope, before);
}

#[test]
fn proposal_from_another_session_or_a_narrowing_is_not_auto_accepted() {
    use thrust_board::service::ProposalStatus;
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, fix, _) = started_fix(&svc, &f, &repo, &calls);
    let widened = ["src/a/**", "tests/a_check.rs", "tests/golden/**"];
    // Held by s2; a proposal from s3 stays proposed.
    let p = svc
        .propose(&b, "s3", Some(&fix), &scope_update(&fix, &widened))
        .unwrap();
    assert_eq!(p.status, ProposalStatus::Proposed);
    // A narrowing is refused outright on a running task.
    let e = expect_err(
        svc.propose(
            &b,
            "s2",
            Some(&fix),
            &scope_update(&fix, &["tests/a_check.rs"]),
        ),
        thrust_board::service::Code::Conflict,
    );
    assert!(e.message.contains("is running"), "{}", e.message);
}

#[test]
fn unchanged_fix_resubmit_is_refused_while_the_target_stands() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (b, fix, wt) = started_fix(&svc, &f, &repo, &calls);
    let e = expect_err(
        svc.mark_review(&fix, "s2", Some(&info(&wt))),
        thrust_board::service::Code::Conflict,
    );
    assert!(e.message.contains("changed nothing"), "{}", e.message);
    assert!(e.message.contains("task block"), "{}", e.message);
    assert_eq!(status(&svc, &fix).0, TaskStatus::Running);
    // Nothing was enqueued by the refused attempt.
    assert!(
        merge::queue::list(&svc, Some(&b))
            .unwrap()
            .iter()
            .all(|i| i.task_id != fix)
    );
}

#[test]
fn unchanged_fix_resubmit_is_allowed_once_the_target_moved() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (_, fix, wt) = started_fix(&svc, &f, &repo, &calls);
    git(
        &repo.root,
        &["commit", "-q", "--allow-empty", "-m", "elsewhere"],
    );
    svc.mark_review(&fix, "s2", Some(&info(&wt))).unwrap();
    assert_eq!(status(&svc, &fix).0, TaskStatus::Review);
}

#[test]
fn fix_resubmit_is_allowed_after_a_commit_or_with_uncommitted_edits() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let calls: Calls = Default::default();
    let (_, fix, wt) = started_fix(&svc, &f, &repo, &calls);
    // Uncommitted edit: the merge drain commits it as a leftover.
    write(&wt, "src/a/try.txt", "attempt\n");
    svc.mark_review(&fix, "s2", Some(&info(&wt))).unwrap();
    assert_eq!(status(&svc, &fix).0, TaskStatus::Review);

    let repo2 = Repo::new();
    let f2 = setup();
    let svc2 = f2.svc();
    let (_, fix2, wt2) = started_fix(&svc2, &f2, &repo2, &calls);
    add_commit(&wt2, "src/a/try.txt", "attempt\n");
    svc2.mark_review(&fix2, "s2", Some(&info(&wt2))).unwrap();
    assert_eq!(status(&svc2, &fix2).0, TaskStatus::Review);
}

/// Runs the two-task board `verify` drains with prefetch on: the gate's own verify (counted in
/// `calls`) and the queue's items after it.
fn prefetch_two(verify: &[&str]) -> (Calls, Vec<ItemState>, PathBuf, usize) {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        &repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**"), ("b", "src/b/**")],
        Some(verify),
    );
    let (a, _) = done(&svc, &repo, &b, "a", "s1", |wt| {
        add_commit(wt, "src/a/new.txt", "new\n");
    });
    let (bt, _) = done(&svc, &repo, &b, "b", "s2", |wt| {
        add_commit(wt, "src/b/new.txt", "new\n");
    });
    let calls: Calls = Rc::new(RefCell::new(Vec::new()));
    let mut o = opts(red_file_verify(&calls));
    o.prefetch = true;
    run(&svc, &f, o);
    let states = vec![item(&svc, &a).state, item(&svc, &bt).state];
    let cached: i64 = rusqlite::Connection::open(f.path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM gate_steps WHERE cached = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let cached = usize::try_from(cached).unwrap();
    (calls, states, repo.root.clone(), cached)
}

/// The item behind the one merging is verified ahead of time on the tree it lands with, so its
/// own gate is answered from the cache; no scratch worktree is left.
#[test]
fn prefetch_answers_the_next_gate_from_the_cache() {
    let (calls, states, root, cached) = prefetch_two(&["git", "--version"]);
    assert_eq!(states, vec![ItemState::Landed, ItemState::Landed]);
    assert_eq!(
        calls.borrow().len(),
        1,
        "only the first item ran its verify"
    );
    assert_eq!(cached, 1, "the second gate was the prefetched green");
    let left: Vec<_> = std::fs::read_dir(root.join(".thrust").join("worktrees"))
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(
        !left
            .iter()
            .any(|n| n.to_string_lossy().starts_with(".prefetch")),
        "{left:?}"
    );
}

/// A red prefetch is never kept: the next item's own gate verifies it, and green there lands.
#[test]
fn a_red_prefetch_leaves_the_gate_to_the_item() {
    let (calls, states, _, cached) = prefetch_two(&["git", "show", "HEAD:no-such-file"]);
    assert_eq!(states, vec![ItemState::Landed, ItemState::Landed]);
    assert_eq!(calls.borrow().len(), 2, "both items ran their own verify");
    assert_eq!(cached, 0);
}

/// Design 2026-12-24 (doc truth): a landing tells the running task whose own text names a changed
/// doc, and no other.
#[test]
fn a_landing_tells_only_the_running_task_it_affects() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = wboard(
        &svc,
        &repo,
        &[("a", "docs/**"), ("b", "src/b/**"), ("c", "src/c/**")],
    );
    let (b_task, c_task) = (task_by_key(&svc, &b, "b"), task_by_key(&svc, &b, "c"));
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE tasks SET acceptance = 'Follow docs/api.md.' WHERE id = ?1",
                [&b_task.id],
            )?;
            Ok(())
        })
        .unwrap();
    for (t, session) in [(&b_task, "sb"), (&c_task, "sc")] {
        svc.start_task(&t.id, session, None, &repo.root).unwrap();
    }
    done(&svc, &repo, &b, "a", "sa", |wt| {
        add_commit(wt, "docs/api.md", "v2\n");
    });
    let calls = Calls::default();
    run(&svc, &f, opts(red_file_verify(&calls)));

    let told = |session: &str| -> Vec<String> {
        svc.inbox(session, &b)
            .unwrap()
            .into_iter()
            .map(|m| m.body)
            .collect()
    };
    let got = told("sb");
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].starts_with("main changed: a landed"), "{got:?}");
    assert!(got[0].ends_with(": docs/api.md"), "{got:?}");
    assert!(told("sc").is_empty(), "{:?}", told("sc"));
    let feed = svc.recent_notices(&b).unwrap();
    assert_eq!(feed.len(), 1, "{feed:?}");
    assert!(feed[0].starts_with("told b: a landed"), "{feed:?}");
}

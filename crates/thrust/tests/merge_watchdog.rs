//! The merge runner's watchdog: a running item whose runner died gets a new runner on the next
//! trigger, a detached runner whose heartbeat stalled is killed and replaced, and
//! `merge status` names the stall. Anything but a detached runner is only reported.

mod common;
mod gitrepo;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::*;
use gitrepo::*;
use jiff::Timestamp;
use thrust_board::service::merge::lock::{self, Acquire, LockState, MergeLock};
use thrust_board::service::merge::runner::{DrainOptions, drain_with, status};
use thrust_board::service::merge::trigger::{Decision, decide};
use thrust_board::service::merge::{self, ItemState, MergeItem};
use thrust_board::service::{BoardMode, Service};
use thrust_store::rusqlite;

/// Where the helper verify leaves its marker.
const MARKER_ENV: &str = "THRUST_TEST_WATCHDOG_MARKER";

/// The verify of the end-to-end test, run as this test binary: the first run marks the marker
/// and hangs (until `<marker>.stop` or 120 s); once the marker exists it passes at once.
#[test]
#[ignore = "run by the watchdog test as its verify"]
fn watchdog_helper() {
    let Some(marker) = std::env::var_os(MARKER_ENV).map(PathBuf::from) else {
        return;
    };
    if marker.exists() {
        return;
    }
    std::fs::write(&marker, "").unwrap();
    let stop = marker.with_extension("stop");
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !stop.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn item(svc: &Service<'_>, task: &str) -> MergeItem {
    merge::queue::list(svc, None)
        .unwrap()
        .into_iter()
        .rev()
        .find(|i| i.task_id == task)
        .unwrap_or_else(|| panic!("no item for {task}"))
}

fn status_of(svc: &Service<'_>, task: &str) -> MergeItem {
    status(svc, None)
        .unwrap()
        .into_iter()
        .find(|i| i.task_id == task)
        .unwrap()
}

/// A started worktree-mode board on `main` with task `a` done (one commit), verify `verify`.
fn one_task(svc: &Service<'_>, repo: &Repo, verify: &[&str]) -> String {
    let b = board(
        svc,
        repo,
        BoardMode::Worktree,
        Some("main"),
        &[("a", "src/a/**")],
        Some(verify),
    );
    let t = task_by_key(svc, &b, "a");
    let (_, wt) = svc.start_task(&t.id, "s1", None, &repo.root).unwrap();
    write(&wt.path, "src/a/new.txt", "new\n");
    commit_all(&wt.path, "edit");
    svc.mark_review(&t.id, "s1", Some(&info(&wt.path))).unwrap();
    t.id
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

/// The item as a runner that died mid-merge left it.
fn force_running(f: &Fixture, item: &str, pid: i64) {
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE merge_items SET state = 'running', runner_pid = ?1,
                   started_at = updated_at WHERE id = ?2",
                rusqlite::params![pid, item],
            )?;
            Ok(())
        })
        .unwrap();
}

fn take(db: &Path) -> MergeLock {
    match MergeLock::acquire(db).unwrap() {
        Acquire::Got(l) => l,
        Acquire::Held(h) => panic!("lock held: {h:?}"),
    }
}

/// Rewrites the holder file as a holder whose last heartbeat was two hours ago.
fn stall_holder(db: &Path, detached: bool) -> lock::Holder {
    let mut h = lock::read_holder(db).expect("a holder file");
    let then = Timestamp::now() - jiff::SignedDuration::from_hours(2);
    h.beat_at = Some(thrust_board::clock::iso(then));
    h.detached = detached;
    std::fs::write(lock::holder_path(db), serde_json::to_string(&h).unwrap()).unwrap();
    h
}

#[test]
fn heartbeat_updates_the_holder_file() {
    let f = setup();
    let l = take(&f.path());
    let h = lock::read_holder(&f.path()).unwrap();
    assert_eq!(h.pid, std::process::id());
    assert!(!h.detached, "not started by the trigger");
    assert_eq!(h.beat_at, None);
    l.beat();
    let h = lock::read_holder(&f.path()).unwrap();
    assert!(h.beat_at.is_some());
    assert!(matches!(
        lock::inspect(&f.path(), Timestamp::now()),
        LockState::Alive(Some(_))
    ));
    drop(l);
    assert_eq!(lock::inspect(&f.path(), Timestamp::now()), LockState::Free);
}

#[test]
fn dead_runner_item_gets_a_runner_on_the_next_trigger() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    assert_eq!(decide(&f.store, Timestamp::now()), Decision::Idle);
    let a = one_task(&svc, &repo, &["git", "--version"]);
    let pid = dead_pid();
    force_running(&f, &item(&svc, &a).id, pid);

    // No runner holds the lock: merge status shows the stall, and a trigger starts a runner
    // although nothing is queued.
    let shown = status_of(&svc, &a);
    let reason = shown.reason.unwrap();
    assert!(
        reason.starts_with(&format!("stalled: runner pid {pid} is gone")),
        "{reason}"
    );
    assert_eq!(item(&svc, &a).reason, None, "status changes no row");
    assert_eq!(decide(&f.store, Timestamp::now()), Decision::Start);

    // Another runner holds the lock: no second runner; it recovers the item later.
    let l = take(&f.path());
    assert_eq!(decide(&f.store, Timestamp::now()), Decision::Busy);
    let reason = status_of(&svc, &a).reason.unwrap();
    assert!(reason.contains("recovered once runner pid"), "{reason}");

    // That runner's drain recovers and lands it.
    let r = drain_with(&svc, &l, DrainOptions::new(true)).unwrap();
    assert_eq!(r.recovered.len(), 1, "{r:?}");
    let it = item(&svc, &a);
    assert_eq!(it.state, ItemState::Landed, "{r:?}");
    assert_eq!(it.attempt, 2);
}

#[test]
fn stalled_holder_not_started_by_the_trigger_is_only_reported() {
    let repo = Repo::new();
    let f = setup();
    let svc = f.svc();
    let a = one_task(&svc, &repo, &["git", "--version"]);
    let l = take(&f.path());
    force_running(&f, &item(&svc, &a).id, i64::from(std::process::id()));
    let h = stall_holder(&f.path(), false);
    match lock::inspect(&f.path(), Timestamp::now()) {
        LockState::Stalled { holder, .. } => assert_eq!(holder, h),
        other => panic!("{other:?}"),
    }
    let reason = status_of(&svc, &a).reason.unwrap();
    assert!(
        reason.starts_with(&format!(
            "stalled: runner pid {} made no progress since",
            std::process::id()
        )),
        "{reason}"
    );
    assert!(
        reason.contains("stop it, then run thrust merge run"),
        "{reason}"
    );
    assert_eq!(decide(&f.store, Timestamp::now()), Decision::Busy);
    // Marked detached, it is still this very process: never killed.
    stall_holder(&f.path(), true);
    assert_eq!(decide(&f.store, Timestamp::now()), Decision::Busy);
    // Not stalled any more once it beats.
    l.beat();
    assert!(matches!(
        lock::inspect(&f.path(), Timestamp::now()),
        LockState::Alive(Some(_))
    ));
}

#[test]
fn stalled_detached_runner_is_replaced_on_the_next_trigger() {
    let repo = Repo::new();
    git(&repo.root, &["checkout", "-q", "--detach"]);
    let f = setup();
    let svc = f.svc();
    let marker = f.dir.path().join("verify.marker");
    let me = std::env::current_exe().unwrap();
    let me = me.to_string_lossy();
    let a = one_task(
        &svc,
        &repo,
        &[
            &me,
            "watchdog_helper",
            "--exact",
            "--ignored",
            "--nocapture",
        ],
    );

    // A runner as the trigger starts it, hanging in its verify.
    let mut first = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"));
    first
        .args(["merge", "run", "--once"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .env(lock::DETACHED_ENV, "1")
        .env(MARKER_ENV, &marker)
        .env_remove("THRUST_HEADLESS")
        .env_remove("THRUST_SESSION")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        first.process_group(0);
    }
    let mut first = first.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "{:?}", item(&svc, &a));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(item(&svc, &a).state, ItemState::Running);
    // It beat before its verify started and makes no progress now: make that two hours ago.
    let h = stall_holder(&f.path(), true);
    assert_eq!(h.pid, first.id());

    let reason = status_of(&svc, &a).reason.unwrap();
    assert!(
        reason.starts_with(&format!("stalled: runner pid {} made no progress", h.pid)),
        "{reason}"
    );
    assert!(reason.contains("the next trigger replaces it"), "{reason}");

    // The next trigger: a Stop hook.
    let payload = serde_json::json!({
        "session_id": "s1",
        "cwd": repo.root,
        "hook_event_name": "Stop",
    })
    .to_string();
    let mut hook = std::process::Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(["hook", "Stop"])
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", f.path())
        .env(MARKER_ENV, &marker)
        .env_remove("THRUST_HEADLESS")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        hook.stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
    }
    assert_eq!(hook.wait().unwrap().code(), Some(0));

    // The stalled runner is gone; its replacement recovers the item and lands it.
    let deadline = Instant::now() + Duration::from_secs(10);
    while first.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the stalled runner still runs");
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while item(&svc, &a).state != ItemState::Landed {
        assert!(Instant::now() < deadline, "{:?}", item(&svc, &a));
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(item(&svc, &a).attempt, 2, "recovered, then merged");
    assert!(
        git_raw(&repo.root, &["cat-file", "-e", "main:src/a/new.txt"])
            .status
            .success()
    );
    // Let the replacement exit and release its lock before the temp dir goes.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !matches!(MergeLock::acquire(&f.path()).unwrap(), Acquire::Got(_)) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(100));
    }
    // A unix verify outlives its killed runner: end it.
    std::fs::write(marker.with_extension("stop"), "").unwrap();
}

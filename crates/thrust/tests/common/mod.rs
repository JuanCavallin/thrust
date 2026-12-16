//! Shared setup for the service tests: a file-backed store with a settable clock, like the TS
//! tests' `setup()`.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use jiff::Timestamp;
use thrust_board::clock;
use thrust_board::service::{BoardError, BoardMode, BoardView, Code, Service, Task};
use thrust_core::plan::{PlanFile, PlannedTask};
use thrust_git::RepoId;
use thrust_store::{OpenMode, Store, rusqlite};

pub const T0: &str = "2026-01-01T00:00:00.000Z";

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub store: Store,
    pub ms: Arc<AtomicI64>,
}

impl Fixture {
    pub fn svc(&self) -> Service<'_> {
        Service::new(&self.store, false)
    }

    pub fn advance(&self, ms: i64) {
        self.ms.fetch_add(ms, Ordering::SeqCst);
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path().join("board.sqlite")
    }

    /// Another connection to the same file, on the same clock.
    pub fn open_again(&self) -> Store {
        let mut s = Store::open(&self.path(), OpenMode::ReadWrite).unwrap();
        let m = self.ms.clone();
        s.set_clock(move || {
            clock::iso(Timestamp::from_millisecond(m.load(Ordering::SeqCst)).unwrap())
        });
        s
    }
}

pub fn setup() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("board.sqlite"), OpenMode::ReadWrite).unwrap();
    let t0: Timestamp = T0.parse().unwrap();
    let ms = Arc::new(AtomicI64::new(t0.as_millisecond()));
    let m = ms.clone();
    store.set_clock(move || {
        clock::iso(Timestamp::from_millisecond(m.load(Ordering::SeqCst)).unwrap())
    });
    Fixture { dir, store, ms }
}

pub fn repo(key: &str) -> RepoId {
    RepoId {
        key: key.into(),
        toplevel: PathBuf::from(key),
        fold_case: false,
    }
}

/// The TS tests' `planned(key, deps, scope)`.
pub fn planned(key: &str, deps: &[&str]) -> PlannedTask {
    planned_in(key, deps, key)
}

pub fn planned_in(key: &str, deps: &[&str], scope: &str) -> PlannedTask {
    PlannedTask {
        key: key.into(),
        title: format!("Task {key}"),
        acceptance: format!("do {key}"),
        write_scope: vec![format!("src/{scope}/**")],
        depends_on_keys: deps.iter().map(|d| d.to_string()).collect(),
        workflow_id: "default".into(),
        criteria: None,
        extra: Default::default(),
    }
}

pub fn plan(tasks: Vec<PlannedTask>, verify: Option<&[&str]>) -> PlanFile {
    PlanFile {
        request: None,
        verify: verify.map(|v| v.iter().map(|s| s.to_string()).collect()),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks,
    }
}

/// `createBoard({repoRoot, title, tasks, verify})`.
pub fn create(
    svc: &Service<'_>,
    repo_key: &str,
    title: &str,
    tasks: Vec<PlannedTask>,
    verify: Option<&[&str]>,
) -> BoardView {
    create_by(svc, repo_key, title, tasks, verify, None)
}

pub fn create_by(
    svc: &Service<'_>,
    repo_key: &str,
    title: &str,
    tasks: Vec<PlannedTask>,
    verify: Option<&[&str]>,
    session: Option<&str>,
) -> BoardView {
    svc.create_board(
        &repo(repo_key),
        &plan(tasks, verify),
        Some(title),
        "plan.json",
        BoardMode::Shared,
        None,
        session,
    )
    .unwrap()
}

pub fn task_by_key(svc: &Service<'_>, board: &str, key: &str) -> Task {
    svc.show(board)
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.key == key)
        .unwrap_or_else(|| panic!("no task {key}"))
}

/// Sets a task's status behind the service's back, like the TS tests' `store.updateTask`.
pub fn force_status(store: &Store, id: &str, status: &str) {
    store
        .write(|tx| {
            tx.execute(
                "UPDATE tasks SET status = ?1 WHERE id = ?2",
                rusqlite::params![status, id],
            )?;
            Ok(())
        })
        .unwrap();
}

pub fn expect_err<T: std::fmt::Debug>(r: Result<T, BoardError>, code: Code) -> BoardError {
    match r {
        Ok(v) => panic!("expected {code:?}, got Ok({v:?})"),
        Err(e) => {
            assert_eq!(e.code, code, "{e}");
            e
        }
    }
}

/// Every event type of a board, in seq order.
pub fn event_types(store: &Store, board: &str) -> Vec<String> {
    store
        .read(|c| {
            let mut st = c.prepare("SELECT type FROM events WHERE board_id = ?1 ORDER BY seq")?;
            let rows = st.query_map([board], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

/// `(seq, type, task_id, session_id, data)` of one event.
pub type EventRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    serde_json::Value,
);

/// Every event of a board, in seq order.
pub fn events(store: &Store, board: &str) -> Vec<EventRow> {
    store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT seq, type, task_id, session_id, data_json FROM events \
                 WHERE board_id = ?1 ORDER BY seq",
            )?;
            let rows = st.query_map([board], |r| {
                let d: String = r.get(4)?;
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    serde_json::from_str(&d).unwrap(),
                ))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

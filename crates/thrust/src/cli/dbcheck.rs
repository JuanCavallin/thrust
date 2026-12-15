//! `thrust db check`: integrity, schema version, event seq gaps, orphans, status drift and merge
//! items stuck `running` with no live runner. Read-only: the file is opened without the store
//! (which would migrate it) and is never created. Exit 1 when any error is found.

use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use thrust_store::SCHEMA_VERSION;
use thrust_store::rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::output::clean;
use super::{Emit, Out};

/// A quarantined item older than this has not landed in a month: the planner should look at it.
const QUARANTINE_WARN_DAYS: i64 = 30;

/// The most rows one check reports; a badly damaged file would otherwise print thousands.
const MAX_PER_CHECK: usize = 50;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Finding {
    pub check: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    pub message: String,
}

impl Finding {
    fn new(check: &'static str, message: impl Into<String>) -> Finding {
        Finding {
            check,
            board: None,
            task: None,
            item: None,
            message: message.into(),
        }
    }
}

/// Memory items by status.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub struct MemoryCounts {
    pub active: i64,
    pub quarantined: i64,
    pub stale: i64,
    pub rejected: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub ok: bool,
    pub path: String,
    pub schema_version: Option<i64>,
    pub binary_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryCounts>,
    pub errors: Vec<Finding>,
    pub warnings: Vec<Finding>,
}

impl Report {
    fn text(&self) -> String {
        let version = self
            .schema_version
            .map(|v| format!("schema v{v}"))
            .unwrap_or_else(|| "no schema".to_owned());
        let mut lines = vec![if self.ok {
            format!("ok: {} ({version})", self.path)
        } else {
            format!(
                "{} error(s) in {} ({version})",
                self.errors.len(),
                self.path
            )
        }];
        if let Some(m) = &self.memory {
            lines.push(format!(
                "memory: {} active, {} quarantined, {} stale, {} rejected",
                m.active, m.quarantined, m.stale, m.rejected
            ));
        }
        // Ids and statuses come from the file, which anything could have written.
        for (kind, list) in [("error", &self.errors), ("warning", &self.warnings)] {
            for f in list {
                lines.push(format!("  {kind} [{}] {}", f.check, clean(&f.message, 300)));
            }
        }
        lines.join("\n")
    }
}

pub(super) fn cmd(e: &Emit, db: &Path) -> Out {
    let r = check(db);
    let code = i32::from(!r.ok);
    e.with(&r, || r.text(), code)
}

/// Runs every check on the board file at `db`.
pub fn check(db: &Path) -> Report {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut schema_version = None;
    let mut memory = None;
    match open(db) {
        Err(msg) => errors.push(Finding::new("open", msg)),
        Ok(conn) => {
            let mut c = Checker {
                conn: &conn,
                errors: &mut errors,
            };
            c.integrity();
            schema_version = c.schema(&mut warnings);
            // A newer schema may have moved any of these tables: only integrity is safe.
            if schema_version.is_some_and(|v| v > 0 && v <= SCHEMA_VERSION) {
                c.seq_gaps();
                c.orphans();
                c.status_drift();
                c.dead_runners();
                memory = c.memory(&mut warnings);
            }
        }
    }
    Report {
        ok: errors.is_empty(),
        path: db.display().to_string(),
        schema_version,
        binary_version: SCHEMA_VERSION,
        memory,
        errors,
        warnings,
    }
}

fn open(db: &Path) -> Result<Connection, String> {
    if !db.is_file() {
        return Err(format!("board database not found: {}", db.display()));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags).map_err(|e| format!("cannot open: {e}"))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("cannot open: {e}"))?;
    Ok(conn)
}

struct Checker<'a> {
    conn: &'a Connection,
    errors: &'a mut Vec<Finding>,
}

impl Checker<'_> {
    /// A query that fails is itself an error: the check could not be made.
    fn rows<T>(
        &mut self,
        check: &'static str,
        sql: &str,
        map: impl FnMut(&thrust_store::rusqlite::Row<'_>) -> thrust_store::rusqlite::Result<T>,
    ) -> Vec<T> {
        let run = || -> thrust_store::rusqlite::Result<Vec<T>> {
            let mut st = self.conn.prepare(sql)?;
            let rows = st.query_map([], map)?;
            rows.take(MAX_PER_CHECK).collect()
        };
        match run() {
            Ok(v) => v,
            Err(e) => {
                self.errors
                    .push(Finding::new(check, format!("check failed: {e}")));
                Vec::new()
            }
        }
    }

    fn integrity(&mut self) {
        let rows = self.rows("integrity", "PRAGMA quick_check", |r| r.get::<_, String>(0));
        if rows.len() == 1 && rows[0] == "ok" {
            return;
        }
        for msg in rows {
            self.errors.push(Finding::new("integrity", msg));
        }
    }

    /// The stamped version, or `None` when it cannot be read. Older is a warning (the next
    /// writer migrates it); newer, or no board schema at all, is an error.
    fn schema(&mut self, warnings: &mut Vec<Finding>) -> Option<i64> {
        let read = || -> thrust_store::rusqlite::Result<Option<String>> {
            let has_meta: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta')",
                [],
                |r| r.get(0),
            )?;
            if !has_meta {
                return Ok(None);
            }
            self.conn
                .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                    r.get(0)
                })
                .optional()
        };
        let v = match read() {
            Err(e) => {
                self.errors
                    .push(Finding::new("schema", format!("check failed: {e}")));
                return None;
            }
            Ok(None) => {
                self.errors.push(Finding::new(
                    "schema",
                    "not a board database (no meta version)",
                ));
                return Some(0);
            }
            Ok(Some(v)) => v,
        };
        let Ok(n) = v.parse::<i64>() else {
            self.errors.push(Finding::new(
                "schema",
                format!("meta version is not an integer: {v}"),
            ));
            return None;
        };
        if n > SCHEMA_VERSION {
            self.errors.push(Finding::new(
                "schema",
                format!(
                    "schema v{n} is newer than this binary (v{SCHEMA_VERSION}); upgrade thrust"
                ),
            ));
        } else if n < SCHEMA_VERSION {
            warnings.push(Finding::new(
                "schema",
                format!(
                    "schema v{n} is older than this binary (v{SCHEMA_VERSION}); the next thrust command that writes migrates it"
                ),
            ));
        }
        Some(n)
    }

    fn has_table(&self, name: &str) -> bool {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [name],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// Each board's events are numbered 1, 2, 3, ... with no gap.
    fn seq_gaps(&mut self) {
        let rows = self.rows(
            "seq_gap",
            "SELECT board_id, prev, seq FROM (
               SELECT board_id, seq, LAG(seq, 1, 0) OVER (PARTITION BY board_id ORDER BY seq) AS prev
               FROM events)
             WHERE seq != prev + 1 ORDER BY board_id, seq",
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        );
        for (board, prev, seq) in rows {
            let message = if prev == 0 {
                format!("board {board}: the first event is seq {seq}, not 1")
            } else {
                format!("board {board}: seq {prev} is followed by {seq}")
            };
            self.errors.push(Finding {
                board: Some(board),
                ..Finding::new("seq_gap", message)
            });
        }
    }

    fn orphans(&mut self) {
        let tasks = self.rows(
            "orphan_task",
            "SELECT t.id, t.board_id FROM tasks t LEFT JOIN boards b ON b.id = t.board_id
             WHERE b.id IS NULL ORDER BY t.id",
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        );
        for (task, board) in tasks {
            self.errors.push(Finding {
                task: Some(task.clone()),
                ..Finding::new(
                    "orphan_task",
                    format!("task {task} belongs to missing board {board}"),
                )
            });
        }
        let evidence = self.rows(
            "orphan_evidence",
            "SELECT e.id, e.task_id FROM evidence e LEFT JOIN tasks t ON t.id = e.task_id
             WHERE t.id IS NULL ORDER BY e.id",
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        );
        for (id, task) in evidence {
            self.errors.push(Finding {
                task: Some(task.clone()),
                item: Some(id.to_string()),
                ..Finding::new(
                    "orphan_evidence",
                    format!("evidence {id} belongs to missing task {task}"),
                )
            });
        }
        if !self.has_table("merge_items") {
            return;
        }
        let items = self.rows(
            "orphan_merge_item",
            "SELECT m.id, m.task_id FROM merge_items m LEFT JOIN tasks t ON t.id = m.task_id
             WHERE t.id IS NULL ORDER BY m.id",
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        );
        for (id, task) in items {
            self.errors.push(Finding {
                task: Some(task.clone()),
                item: Some(id.clone()),
                ..Finding::new(
                    "orphan_merge_item",
                    format!("merge item {id} belongs to missing task {task}"),
                )
            });
        }
    }

    /// A task's status is the `to` of its last `task.status` event. Tasks that never changed
    /// status have no such event and are not checked.
    fn status_drift(&mut self) {
        let rows = self.rows(
            "status_drift",
            "SELECT t.id, t.board_id, t.status, last.to_status FROM tasks t
             JOIN (
               SELECT e.board_id, e.task_id,
                 CASE WHEN json_valid(e.data_json) THEN json_extract(e.data_json, '$.to') END
                   AS to_status
               FROM events e
               WHERE e.type = 'task.status' AND e.seq = (
                 SELECT MAX(x.seq) FROM events x
                 WHERE x.board_id = e.board_id AND x.task_id = e.task_id AND x.type = 'task.status')
             ) last ON last.board_id = t.board_id AND last.task_id = t.id
             WHERE last.to_status IS NOT t.status ORDER BY t.id",
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        );
        for (task, board, status, to) in rows {
            let to = to.unwrap_or_else(|| "(unreadable)".to_owned());
            self.errors.push(Finding {
                board: Some(board),
                task: Some(task.clone()),
                ..Finding::new(
                    "status_drift",
                    format!("task {task} is {status} but its last task.status event says {to}"),
                )
            });
        }
    }

    /// Memory items by status, and a warning when quarantined ones have waited too long. `None`
    /// before the schema that has the table.
    fn memory(&mut self, warnings: &mut Vec<Finding>) -> Option<MemoryCounts> {
        if !self.has_table("memory_items") {
            return None;
        }
        let rows = self.rows(
            "memory",
            "SELECT status, COUNT(*) FROM memory_items GROUP BY status",
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        );
        let mut counts = MemoryCounts::default();
        for (status, n) in rows {
            match status.as_str() {
                "active" => counts.active = n,
                "quarantined" => counts.quarantined = n,
                "stale" => counts.stale = n,
                "rejected" => counts.rejected = n,
                _ => {}
            }
        }
        // Timestamps are fixed-width ISO strings, so they order as text.
        let cutoff = crate::clock::iso(
            crate::clock::Clock::now()
                - jiff::SignedDuration::from_hours(24 * QUARANTINE_WARN_DAYS),
        );
        let old: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memory_items WHERE status = 'quarantined' AND created_at < ?1",
                [cutoff],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if old > 0 {
            warnings.push(Finding::new(
                "memory_quarantine",
                format!("{old} quarantined memory items older than {QUARANTINE_WARN_DAYS} days"),
            ));
        }
        Some(counts)
    }

    /// A `running` merge item whose runner is gone holds the queue until someone resets it.
    fn dead_runners(&mut self) {
        if !self.has_table("merge_items") {
            return;
        }
        let rows = self.rows(
            "dead_runner",
            "SELECT id, board_id, task_id, runner_pid FROM merge_items
             WHERE state = 'running' ORDER BY id",
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            },
        );
        for (id, board, task, pid) in rows {
            let alive = pid
                .and_then(|p| u32::try_from(p).ok())
                .is_some_and(crate::proc::pid_alive);
            if alive {
                continue;
            }
            let message = match pid {
                Some(p) => format!("merge item {id} is running but runner pid {p} is not alive"),
                None => format!("merge item {id} is running with no runner pid"),
            };
            self.errors.push(Finding {
                board: Some(board),
                task: Some(task),
                item: Some(id),
                ..Finding::new("dead_runner", message)
            });
        }
    }
}

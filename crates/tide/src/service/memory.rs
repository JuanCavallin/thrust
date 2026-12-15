//! Repo memory: items a worker proposes about the code. They start quarantined, are cited to
//! repo files, and are listed, rejected and restored here. Promotion, staleness and injection
//! live elsewhere.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::json;
use tide_core::related::{RelatedQuery, RelatedTask, Strength, THRESHOLDS, find_related_with};
use tide_core::scope::to_repo_path;
use tide_core::state::TaskStatus;
use tide_git::{Git, tree::blobs_at};
use tide_store::{Conn, EventType, Tx, rusqlite};

use super::{BoardError, Code, Result, Service, bad_row, err, must_task};

pub const MAX_PER_SESSION: usize = 5;
pub const MAX_PER_BOARD: usize = 40;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_BODY_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
    Fact,
    Convention,
    Interface,
    Gotcha,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryKind::Fact => "fact",
            MemoryKind::Convention => "convention",
            MemoryKind::Interface => "interface",
            MemoryKind::Gotcha => "gotcha",
        }
    }

    pub fn parse(s: &str) -> Option<MemoryKind> {
        Some(match s {
            "fact" => MemoryKind::Fact,
            "convention" => MemoryKind::Convention,
            "interface" => MemoryKind::Interface,
            "gotcha" => MemoryKind::Gotcha,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryStatus {
    Quarantined,
    Active,
    Stale,
    Rejected,
}

impl MemoryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MemoryStatus::Quarantined => "quarantined",
            MemoryStatus::Active => "active",
            MemoryStatus::Stale => "stale",
            MemoryStatus::Rejected => "rejected",
        }
    }

    pub fn parse(s: &str) -> Option<MemoryStatus> {
        Some(match s {
            "quarantined" => MemoryStatus::Quarantined,
            "active" => MemoryStatus::Active,
            "stale" => MemoryStatus::Stale,
            "rejected" => MemoryStatus::Rejected,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryItem {
    pub id: String,
    pub repo_root: String,
    pub origin_board_id: String,
    pub origin_task_id: String,
    pub kind: MemoryKind,
    pub title: String,
    pub body: String,
    pub status: MemoryStatus,
    pub status_reason: Option<String>,
    pub proposed_by: String,
    pub reinforced: i64,
    pub paths: Vec<String>,
    pub promoted_at: Option<String>,
    pub stale_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteReport {
    pub promoted: Vec<String>,
    pub rejected: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NewMemory {
    pub kind: MemoryKind,
    pub title: String,
    pub body: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "lowercase")]
pub enum ProposeOutcome {
    Created { item: MemoryItem },
    Reinforced { item: MemoryItem },
}

const ITEM_COLS: &str = "id, repo_root, origin_board_id, origin_task_id, kind, title, body, \
     status, status_reason, proposed_by, reinforced, promoted_at, stale_at, created_at, updated_at";

fn item_from(c: &Conn, r: &rusqlite::Row<'_>) -> Result<MemoryItem> {
    let kind: String = r.get(4)?;
    let status: String = r.get(7)?;
    let id: String = r.get(0)?;
    let paths = item_paths(c, &id)?;
    Ok(MemoryItem {
        id,
        repo_root: r.get(1)?,
        origin_board_id: r.get(2)?,
        origin_task_id: r.get(3)?,
        kind: MemoryKind::parse(&kind).ok_or_else(|| bad_row("memory kind", &kind))?,
        title: r.get(5)?,
        body: r.get(6)?,
        status: MemoryStatus::parse(&status).ok_or_else(|| bad_row("memory status", &status))?,
        status_reason: r.get(8)?,
        proposed_by: r.get(9)?,
        reinforced: r.get(10)?,
        paths,
        promoted_at: r.get(11)?,
        stale_at: r.get(12)?,
        created_at: r.get(13)?,
        updated_at: r.get(14)?,
    })
}

fn item_paths(c: &Conn, id: &str) -> Result<Vec<String>> {
    let mut st =
        c.prepare_cached("SELECT path FROM memory_citations WHERE item_id = ?1 ORDER BY path")?;
    let rows = st.query_map([id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn query_items(
    c: &Conn,
    where_sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<MemoryItem>> {
    let sql = format!(
        "SELECT {ITEM_COLS} FROM memory_items WHERE {where_sql} ORDER BY updated_at DESC, rowid DESC"
    );
    let mut st = c.prepare_cached(&sql)?;
    let mut rows = st.query(params)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(item_from(c, r)?);
    }
    Ok(out)
}

fn get_item(c: &Conn, id: &str) -> Result<MemoryItem> {
    query_items(c, "id = ?1", &[&id])?
        .into_iter()
        .next()
        .ok_or_else(|| BoardError::new(Code::NotFound, format!("no memory item {id}")))
}

/// A cited path must be a plain repo-relative file path: no glob, directory, absolute, `..`,
/// drive or `repo:` form.
fn check_path(raw: &str) -> Result<String> {
    let bad = |why: &str| err(Code::Invalid, format!("bad cited path {raw:?}: {why}"));
    if raw.ends_with('/') {
        return bad("a directory, not a file");
    }
    if raw.contains(['*', '?', '[', '{']) {
        return bad("globs are not allowed");
    }
    let p = to_repo_path(raw)
        .map_err(|e| BoardError::new(Code::Invalid, format!("bad cited path {raw:?}: {e}")))?;
    if p.repo().is_some() {
        return bad("repo-qualified paths are not allowed");
    }
    Ok(p.as_str().to_owned())
}

fn validate(m: &NewMemory) -> Result<Vec<String>> {
    if m.title.trim().is_empty() {
        return err(Code::Invalid, "memory title is empty");
    }
    if m.title.chars().count() > MAX_TITLE_CHARS {
        return err(
            Code::Invalid,
            format!("memory title is over {MAX_TITLE_CHARS} chars"),
        );
    }
    if m.body.trim().is_empty() {
        return err(Code::Invalid, "memory body is empty");
    }
    if m.body.len() > MAX_BODY_BYTES {
        return err(
            Code::Invalid,
            format!("memory body is over {MAX_BODY_BYTES} bytes"),
        );
    }
    if m.paths.is_empty() {
        return err(Code::Invalid, "memory must cite at least one path");
    }
    let mut paths = Vec::new();
    for raw in &m.paths {
        let p = check_path(raw)?;
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    Ok(paths)
}

impl Service<'_> {
    /// Records a quarantined memory item from `task_id`, or reinforces a strongly matching
    /// non-rejected item of the same repo. Caps count every row, whatever its status.
    pub fn memory_propose(
        &self,
        task_id: &str,
        session: &str,
        m: &NewMemory,
    ) -> Result<ProposeOutcome> {
        let paths = validate(m)?;
        self.tx(|tx| {
            let task = must_task(tx, task_id)?;
            if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return err(
                    Code::Conflict,
                    format!("task {task_id} is {}", task.status.as_str()),
                );
            }
            let board = super::must_board(tx, &task.board_id)?;
            let at = tx.now();

            let existing: Vec<RelatedTask> =
                query_items(tx, "repo_root = ?1 AND status <> 'rejected'", &[&board.repo_root])?
                    .into_iter()
                    .map(|i| RelatedTask {
                        id: i.id,
                        key: None,
                        title: i.title,
                        acceptance: i.body,
                        write_scope: i.paths,
                        status: TaskStatus::Pending,
                        criteria: Vec::new(),
                    })
                    .collect();
            let q = RelatedQuery {
                text: Some(format!("{}\n{}", m.title, m.body)),
                paths: paths.clone(),
                ..Default::default()
            };
            if let Some(hit) = find_related_with(&q, &existing, &[], 1, THRESHOLDS)
                .into_iter()
                .find(|h| h.strength == Strength::Strong)
            {
                tx.execute(
                    "UPDATE memory_items SET reinforced = reinforced + 1, updated_at = ?2 WHERE id = ?1",
                    rusqlite::params![hit.task_id, at],
                )?;
                return Ok(ProposeOutcome::Reinforced { item: get_item(tx, &hit.task_id)? });
            }

            let by_session: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memory_items WHERE proposed_by = ?1",
                [session],
                |r| r.get(0),
            )?;
            if by_session as usize >= MAX_PER_SESSION {
                return err(
                    Code::Conflict,
                    format!("session already proposed {MAX_PER_SESSION} memory items"),
                );
            }
            let on_board: i64 = tx.query_row(
                "SELECT COUNT(*) FROM memory_items WHERE origin_board_id = ?1",
                [&board.id],
                |r| r.get(0),
            )?;
            if on_board as usize >= MAX_PER_BOARD {
                return err(
                    Code::Conflict,
                    format!("board already has {MAX_PER_BOARD} memory items"),
                );
            }

            let id = format!("m_{}", uuid::Uuid::new_v4());
            tx.execute(
                "INSERT INTO memory_items (id, repo_root, origin_board_id, origin_task_id, kind, \
                 title, body, status, proposed_by, reinforced, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'quarantined', ?8, 0, ?9, ?9)",
                rusqlite::params![
                    id,
                    board.repo_root,
                    board.id,
                    task.id,
                    m.kind.as_str(),
                    m.title,
                    m.body,
                    session,
                    at
                ],
            )?;
            for p in &paths {
                tx.execute(
                    "INSERT INTO memory_citations (item_id, path, blob_sha) VALUES (?1, ?2, NULL)",
                    rusqlite::params![id, p],
                )?;
            }
            Self::event(
                tx,
                &board.id,
                EventType::MemoryProposed,
                json!({ "id": id, "kind": m.kind.as_str(), "paths": paths }),
                Some(&task.id),
                Some(session),
            )?;
            Ok(ProposeOutcome::Created { item: get_item(tx, &id)? })
        })
    }

    /// A repo's items, newest update first; narrowed by status and by origin board.
    pub fn memory_list(
        &self,
        repo_root: &str,
        status: Option<MemoryStatus>,
        board: Option<&str>,
    ) -> Result<Vec<MemoryItem>> {
        let status = status.map(MemoryStatus::as_str);
        self.read(|c| {
            query_items(
                c,
                "repo_root = ?1 AND (?2 IS NULL OR status = ?2) AND (?3 IS NULL OR origin_board_id = ?3)",
                &[&repo_root, &status, &board],
            )
        })
    }

    pub fn memory_get(&self, id: &str) -> Result<MemoryItem> {
        self.read(|c| get_item(c, id))
    }

    pub fn memory_reject(&self, id: &str, reason: Option<&str>) -> Result<MemoryItem> {
        self.set_memory_status(id, MemoryStatus::Rejected, reason, |_| true)
    }

    /// Stale or rejected items go back to quarantine; anything else is a conflict.
    pub fn memory_restore(&self, id: &str) -> Result<MemoryItem> {
        self.set_memory_status(id, MemoryStatus::Quarantined, None, |from| {
            matches!(from, MemoryStatus::Stale | MemoryStatus::Rejected)
        })
    }

    fn set_memory_status(
        &self,
        id: &str,
        to: MemoryStatus,
        reason: Option<&str>,
        allowed: impl FnOnce(MemoryStatus) -> bool,
    ) -> Result<MemoryItem> {
        self.tx(|tx| {
            let item = get_item(tx, id)?;
            if !allowed(item.status) {
                return err(
                    Code::Conflict,
                    format!(
                        "memory item {id} is {}, not restorable",
                        item.status.as_str()
                    ),
                );
            }
            transition(tx, &item, to, reason)?;
            get_item(tx, id)
        })
    }

    /// Quarantined items of `task_id`: active iff every cited path is in `blobs` (their shas
    /// are recorded), else rejected. Also marks the task's exposures as landed.
    pub fn memory_promote(
        &self,
        task_id: &str,
        rev: &str,
        blobs: &BTreeMap<String, String>,
    ) -> Result<PromoteReport> {
        self.tx(|tx| {
            let items = query_items(
                tx,
                "origin_task_id = ?1 AND status = 'quarantined'",
                &[&task_id],
            )?;
            let mut rep = PromoteReport::default();
            for item in items {
                if let Some(missing) = item.paths.iter().find(|p| !blobs.contains_key(*p)) {
                    let why = format!(
                        "cited path missing at {}: {missing}",
                        rev.get(..12).unwrap_or(rev)
                    );
                    transition(tx, &item, MemoryStatus::Rejected, Some(&why))?;
                    rep.rejected.push(item.id);
                    continue;
                }
                for p in &item.paths {
                    tx.execute(
                        "UPDATE memory_citations SET blob_sha = ?3 WHERE item_id = ?1 AND path = ?2",
                        rusqlite::params![item.id, p, blobs[p]],
                    )?;
                }
                transition(tx, &item, MemoryStatus::Active, None)?;
                rep.promoted.push(item.id);
            }
            tx.execute(
                "UPDATE memory_exposures SET landed = 1 WHERE task_id = ?1",
                [task_id],
            )?;
            Ok(rep)
        })
    }

    /// The union of cited paths of the task's quarantined items.
    pub fn memory_paths_for_task(&self, task_id: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT DISTINCT mc.path FROM memory_citations mc \
                 JOIN memory_items mi ON mi.id = mc.item_id \
                 WHERE mi.origin_task_id = ?1 AND mi.status = 'quarantined' ORDER BY mc.path",
            )?;
            let rows = st.query_map([task_id], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

/// Moves `item` to `to`, stamping `promoted_at` on activation, and records the status event.
fn transition(tx: &Tx, item: &MemoryItem, to: MemoryStatus, reason: Option<&str>) -> Result<()> {
    let at = tx.now();
    tx.execute(
        "UPDATE memory_items SET status = ?2, status_reason = ?3, updated_at = ?4, \
         stale_at = CASE WHEN ?2 = 'quarantined' THEN NULL ELSE stale_at END, \
         promoted_at = CASE WHEN ?2 = 'active' THEN ?4 ELSE promoted_at END WHERE id = ?1",
        rusqlite::params![item.id, to.as_str(), reason, at],
    )?;
    Service::event(
        tx,
        &item.origin_board_id,
        EventType::MemoryStatus,
        json!({ "id": item.id, "from": item.status.as_str(), "to": to.as_str(), "reason": reason }),
        Some(&item.origin_task_id),
        None,
    )?;
    Ok(())
}

/// Promotes `task_id`'s quarantined items against the blobs of `rev` in `git`'s repo. A git
/// error is returned and the items stay quarantined; callers log it and carry on.
pub fn promote_at(svc: &Service<'_>, git: &Git, task_id: &str, rev: &str) -> Result<PromoteReport> {
    let paths = svc.memory_paths_for_task(task_id)?;
    if paths.is_empty() {
        return Ok(PromoteReport::default());
    }
    let blobs = blobs_at(git, rev, &paths)
        .map_err(|e| BoardError::new(Code::Unavailable, format!("memory promotion: {e}")))?;
    svc.memory_promote(task_id, rev, &blobs)
}

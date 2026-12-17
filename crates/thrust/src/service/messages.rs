//! Messages between sessions and the session rows that hold each inbox cursor.

use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::json;
use thrust_store::{EventType, Tx, rusqlite};

use super::{Result, Service};

/// A `messages` row. `to_session` `None` is a broadcast.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: i64,
    pub board_id: String,
    pub from_session: String,
    pub to_session: Option<String>,
    pub body: String,
    pub at: String,
}

/// A `sessions` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub repo_root: String,
    pub cwd: Option<String>,
    pub transcript_path: Option<String>,
    pub branch: Option<String>,
    pub started_at: String,
    pub last_seen_at: String,
    pub ended_at: Option<String>,
    /// Inbox cursor: the highest message id read. Never moves back.
    pub last_read_msg: i64,
}

fn session_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        repo_root: r.get(1)?,
        cwd: r.get(2)?,
        transcript_path: r.get(3)?,
        branch: r.get(4)?,
        started_at: r.get(5)?,
        last_seen_at: r.get(6)?,
        ended_at: r.get(7)?,
        last_read_msg: r.get(8)?,
    })
}

impl Service<'_> {
    /// Sends `body` to `to`, or to every other session when `to` is `None`; returns its id.
    pub fn send(&self, board_id: &str, from: &str, to: Option<&str>, body: &str) -> Result<i64> {
        self.tx(|tx| {
            let at = tx.now();
            let id = Self::insert_message(tx, board_id, from, to, body, &at)?;
            Self::event(
                tx,
                board_id,
                EventType::Message,
                json!({ "messageId": id, "to": to }),
                None,
                Some(from),
            )?;
            Ok(id)
        })
    }

    pub(crate) fn insert_message(
        tx: &Tx,
        board_id: &str,
        from: &str,
        to: Option<&str>,
        body: &str,
        at: &str,
    ) -> Result<i64> {
        let body = thrust_core::mask::mask_secrets(body);
        tx.execute(
            "INSERT INTO messages (board_id, from_session, to_session, body, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![board_id, from, to, body.as_ref(), at],
        )?;
        Ok(tx.last_insert_rowid())
    }

    /// Unread messages of `session` on a board: addressed to it, or broadcast by someone else,
    /// after its cursor. Reading does not move the cursor; [`Service::mark_read`] does.
    pub fn inbox(&self, session: &str, board_id: &str) -> Result<Vec<Message>> {
        self.read(|c| {
            let cursor: i64 = c
                .query_row(
                    "SELECT last_read_msg FROM sessions WHERE id = ?1",
                    [session],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            let mut st = c.prepare_cached(
                "SELECT id, board_id, from_session, to_session, body, at FROM messages
                 WHERE board_id = ?1 AND id > ?2
                   AND (to_session = ?3 OR (to_session IS NULL AND from_session != ?3))
                 ORDER BY id",
            )?;
            let rows = st.query_map(rusqlite::params![board_id, cursor, session], |r| {
                Ok(Message {
                    id: r.get(0)?,
                    board_id: r.get(1)?,
                    from_session: r.get(2)?,
                    to_session: r.get(3)?,
                    body: r.get(4)?,
                    at: r.get(5)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Up to `limit` unread messages of `session`, oldest first: addressed to it on any board,
    /// or broadcast by someone else on a board of its repository. One query, by the session's
    /// primary key and the messages rowid range past its cursor, so a session with nothing
    /// unread costs two index lookups. A session without a row has no cursor and gets nothing.
    pub fn unread(&self, session: &str, limit: usize) -> Result<Vec<Message>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT m.id, m.board_id, m.from_session, m.to_session, m.body, m.at
                 FROM sessions s JOIN messages m ON m.id > s.last_read_msg
                 WHERE s.id = ?1
                   AND (m.to_session = ?1
                     OR (m.to_session IS NULL AND m.from_session != ?1
                       AND m.board_id IN (SELECT id FROM boards WHERE repo_root = s.repo_root)))
                 ORDER BY m.id LIMIT ?2",
            )?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            let rows = st.query_map(rusqlite::params![session, limit], |r| {
                Ok(Message {
                    id: r.get(0)?,
                    board_id: r.get(1)?,
                    from_session: r.get(2)?,
                    to_session: r.get(3)?,
                    body: r.get(4)?,
                    at: r.get(5)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Moves the cursor to `upto` unless it is already past it. Only a session with a row has
    /// a cursor (hooks create the row), as in TS.
    pub fn mark_read(&self, session: &str, upto: i64) -> Result<()> {
        self.tx(|tx| {
            tx.execute(
                "UPDATE sessions SET last_read_msg = MAX(last_read_msg, ?1) WHERE id = ?2",
                rusqlite::params![upto, session],
            )?;
            Ok(())
        })
    }

    /// Inserts the session, or refreshes everything except `started_at` and the cursor.
    pub fn upsert_session(&self, s: &Session) -> Result<()> {
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO sessions (id, repo_root, cwd, transcript_path, branch, started_at,
                   last_seen_at, ended_at, last_read_msg)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET repo_root = excluded.repo_root, cwd = excluded.cwd,
                   transcript_path = excluded.transcript_path, branch = excluded.branch,
                   last_seen_at = excluded.last_seen_at, ended_at = excluded.ended_at",
                rusqlite::params![
                    s.id,
                    s.repo_root,
                    s.cwd,
                    s.transcript_path,
                    s.branch,
                    s.started_at,
                    s.last_seen_at,
                    s.ended_at,
                    s.last_read_msg
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT id, repo_root, cwd, transcript_path, branch, started_at, last_seen_at,
                   ended_at, last_read_msg FROM sessions WHERE id = ?1",
                [id],
                session_from,
            )
            .optional()?)
        })
    }

    /// Stamps the session ended (and last seen) now.
    pub fn end_session(&self, id: &str) -> Result<()> {
        self.tx(|tx| {
            let at = tx.now();
            tx.execute(
                "UPDATE sessions SET ended_at = ?1, last_seen_at = ?1 WHERE id = ?2",
                rusqlite::params![at, id],
            )?;
            Ok(())
        })
    }
}

//! The model calls of an unattended run, one row each. A row is written before the model is asked,
//! so a run that was killed knows what it was doing: the next one closes the row and asks again
//! from the board as it is then, which already holds whatever the lost call applied.

use jiff::Timestamp;
use serde_json::{Value, json};
use thrust_store::rusqlite::params;
use thrust_store::{Conn, Tx};

use crate::clock;
use crate::service::{Result, Service};

/// The error of a call whose run ended under it. It counts as no failure of the model.
pub(crate) const INTERRUPTED: &str = "interrupted";
/// The error of a call that was refused by a usage limit. It counts as no failure either.
pub(crate) const REFUSED: &str = "refused by a usage limit";
/// The error of a call whose thread ended without recording how.
pub(crate) const DIED: &str = "the call ended without a result";
/// Characters of an error that are kept.
const MAX_ERROR: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Hold,
    Plan,
    Goals,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Hold, Kind::Plan, Kind::Goals];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Hold => "hold",
            Kind::Plan => "plan",
            Kind::Goals => "goals",
        }
    }
}

/// A call that ended.
#[derive(Debug, Clone)]
pub struct Past {
    pub kind: Kind,
    /// What it was asked for ([`Service::call_started`]).
    pub input: Value,
    pub applied: bool,
    /// Whether more was left to do: more to plan already, or goals this review had no time for.
    pub more: bool,
    pub ended: Option<Timestamp>,
}

/// What a call cost, as the CLI reported it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spent {
    pub cost_usd: Option<f64>,
    pub tokens: u64,
}

impl Spent {
    pub fn add(&mut self, cost_usd: Option<f64>, tokens: u64) {
        if let Some(c) = cost_usd {
            *self.cost_usd.get_or_insert(0.0) += c;
        }
        self.tokens += tokens;
    }
}

/// The calls of `board` that ended, oldest first. Those that say nothing about the model
/// ([`INTERRUPTED`], [`REFUSED`]) are left out.
pub(crate) fn ended(c: &Conn, board: &str) -> Result<Vec<Past>> {
    let mut st = c.prepare_cached(
        "SELECT kind, input_json, state, ended_at,
                CASE WHEN json_valid(reply_json)
                     THEN coalesce(json_extract(reply_json, '$.more'), 0) ELSE 0 END
           FROM controller_calls
          WHERE board_id = ?1 AND state IN ('applied', 'failed') AND coalesce(error, '') NOT IN (?2, ?3)
          ORDER BY id",
    )?;
    let rows = st
        .query_map([board, INTERRUPTED, REFUSED], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                // Whatever the model put there: only a real yes counts.
                matches!(r.get_ref(4)?, thrust_store::rusqlite::types::ValueRef::Integer(n) if n != 0),
            ))
        })?
        .collect::<thrust_store::rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(kind, input, state, ended, more)| {
            Some(Past {
                kind: Kind::ALL.into_iter().find(|k| k.as_str() == kind)?,
                input: serde_json::from_str(&input).unwrap_or_default(),
                applied: state == "applied",
                more,
                ended: ended.as_deref().and_then(clock::parse_iso),
            })
        })
        .collect())
}

/// Marks call `id` as applied, in the transaction that applies it.
pub(super) fn applied(tx: &Tx, id: i64) -> Result<()> {
    tx.execute(
        "UPDATE controller_calls SET state = 'applied', ended_at = ?2 WHERE id = ?1",
        params![id, tx.now()],
    )?;
    Ok(())
}

impl Service<'_> {
    /// Records that `run` is about to ask for `input`; the row's id.
    pub fn call_started(&self, board: &str, run: &str, kind: Kind, input: &Value) -> Result<i64> {
        self.tx(|tx| {
            // The how-manieth try since this kind last worked.
            let attempt: i64 = tx.query_row(
                "SELECT count(*) + 1 FROM controller_calls WHERE board_id = ?1 AND kind = ?2
                   AND id > (SELECT coalesce(max(id), 0) FROM controller_calls
                              WHERE board_id = ?1 AND kind = ?2 AND state = 'applied')",
                params![board, kind.as_str()],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO controller_calls
                   (board_id, run_id, kind, input_json, state, attempt, started_at)
                 VALUES (?1, ?2, ?3, ?4, 'started', ?5, ?6)",
                params![
                    board,
                    run,
                    kind.as_str(),
                    input.to_string(),
                    attempt,
                    tx.now()
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// Keeps the model's `reply` and what the call has cost so far.
    pub(super) fn call_answered(&self, id: i64, reply: &Value, spent: Spent) -> Result<()> {
        self.tx(|tx| {
            tx.execute(
                "UPDATE controller_calls
                    SET state = 'answered', reply_json = ?2, cost_usd = ?3, tokens = ?4
                  WHERE id = ?1",
                params![
                    id,
                    reply.to_string(),
                    spent.cost_usd,
                    i64::try_from(spent.tokens).unwrap_or(i64::MAX)
                ],
            )?;
            Ok(())
        })
    }

    /// Keeps what a call has cost when there is no new reply to keep with it.
    pub(crate) fn call_spent(&self, id: i64, spent: Spent) -> Result<()> {
        self.tx(|tx| {
            tx.execute(
                "UPDATE controller_calls SET cost_usd = ?2, tokens = ?3 WHERE id = ?1",
                params![
                    id,
                    spent.cost_usd,
                    i64::try_from(spent.tokens).unwrap_or(i64::MAX)
                ],
            )?;
            Ok(())
        })
    }

    /// Ends call `id`: applied, or failed with `error`. One that already ended is left alone.
    pub fn call_ended(&self, id: i64, error: Option<&str>) -> Result<()> {
        self.tx(|tx| {
            let state = if error.is_some() { "failed" } else { "applied" };
            let error: Option<String> = error.map(|e| e.chars().take(MAX_ERROR).collect());
            tx.execute(
                "UPDATE controller_calls SET state = ?2, error = ?3, ended_at = ?4
                  WHERE id = ?1 AND state IN ('started', 'answered')",
                params![id, state, error, tx.now()],
            )?;
            Ok(())
        })
    }

    /// Fails the calls of `board` that are still open with `error`; how many there were. The
    /// caller holds the board's runner lock and knows that none of them is still at work.
    pub fn close_open_calls(&self, board: &str, error: &str) -> Result<usize> {
        self.tx(|tx| {
            Ok(tx.execute(
                "UPDATE controller_calls SET state = 'failed', error = ?2, ended_at = ?3
                  WHERE board_id = ?1 AND state IN ('started', 'answered')",
                params![board, error, tx.now()],
            )?)
        })
    }
}

/// The input of a goal review: how it looked, and how much was finished then.
pub fn looked(look: &str, finished: usize) -> Value {
    json!({ "look": look, "finished": finished })
}

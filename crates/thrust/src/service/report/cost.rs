//! What a session with no reported cost likely cost. The CLI reports a session's cost only in its
//! final result, so one that was stopped (a step-down, a limit, a kill) leaves tokens and no cost.
//! Its price is estimated from what sessions of the same model did cost per
//! [`weighted_tokens`] on this machine: no price table to keep current.

use std::collections::{BTreeMap, HashMap};

use super::{CACHE_CREATION_COL, CACHE_READ_COL, Conn, Result, has_cache_columns, u64_of};
use crate::runner::claude::Usage;
use crate::runner::limits::weighted_tokens;
use crate::service::activity::MODEL_KEY;

/// Costed sessions a model needs before it prices one without a cost.
const MIN_RATE_SAMPLES: usize = 3;

/// An estimate for each ended session of the board with tokens and no cost, by session id. A
/// session without a recorded model or cache split, or whose model has too few costed sessions,
/// is absent.
pub(super) fn estimates(c: &Conn, board_id: &str) -> Result<HashMap<String, f64>> {
    if !has_cache_columns(c)? {
        return Ok(HashMap::new());
    }
    let mut st = c.prepare(&format!(
        "SELECT rs.id, m.value, rs.cost_usd, rs.tokens_in, rs.tokens_out,
                rs.{CACHE_READ_COL}, rs.{CACHE_CREATION_COL}, r.board_id = ?1
         FROM run_sessions rs JOIN runs r ON r.id = rs.run_id
         JOIN meta m ON m.key = ?2 || rs.id
         WHERE rs.ended_at IS NOT NULL
           AND rs.{CACHE_READ_COL} IS NOT NULL AND rs.{CACHE_CREATION_COL} IS NOT NULL"
    ))?;
    let rows = st.query_map([board_id, MODEL_KEY], |r| {
        let (read, creation) = (u64_of(r.get(5)?), u64_of(r.get(6)?));
        let usage = Usage {
            // `tokens_in` is the whole prompt side.
            input: u64_of(r.get(3)?).saturating_sub(read.saturating_add(creation)),
            output: u64_of(r.get(4)?),
            cache_read: read,
            cache_creation: creation,
        };
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<f64>>(2)?,
            weighted_tokens(&usage) as f64,
            r.get::<_, bool>(7)?,
        ))
    })?;
    let mut rates: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut unpriced = Vec::new();
    for row in rows {
        let (id, model, cost, weight, here) = row?;
        if weight <= 0.0 {
            continue;
        }
        match cost {
            Some(cost) if cost > 0.0 => rates.entry(model).or_default().push(cost / weight),
            None if here => unpriced.push((id, model, weight)),
            _ => {}
        }
    }
    Ok(unpriced
        .into_iter()
        .filter_map(|(id, model, weight)| {
            let rates = rates.get_mut(&model)?;
            if rates.len() < MIN_RATE_SAMPLES {
                return None;
            }
            // The upper median: one session's odd bill must not set the price.
            let mid = rates.len() / 2;
            let (_, rate, _) = rates.select_nth_unstable_by(mid, f64::total_cmp);
            Some((id, *rate * weight))
        })
        .collect())
}

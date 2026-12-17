//! The worker cap a person sets on a running board (`thrust ui set --workers`).
//!
//! It lives in `meta` under `ui.workers:<board>`, apart from the run's own `--workers`, so a
//! running `thrust run` picks a change up on its next admission tick without a restart. Lowering
//! the cap never stops a session: the run only starts no new one until it is under the cap.

use thrust_store::rusqlite::{self, OptionalExtension};
use thrust_store::{Conn, Tx};

use super::admit::Workers;

fn key(board: &str) -> String {
    format!("ui.workers:{board}")
}

/// The cap set for `board`, if any. An unreadable value counts as none, so a bad row never
/// stalls a run: the run's own `--workers` applies.
pub fn get(c: &Conn, board: &str) -> rusqlite::Result<Option<Workers>> {
    let raw: Option<String> = c
        .query_row("SELECT value FROM meta WHERE key = ?1", [key(board)], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw.and_then(|v| Workers::parse(&v).ok()))
}

/// Sets the cap for `board`, or clears it with `None` (the run's own `--workers` applies again).
pub fn set(tx: &Tx, board: &str, workers: Option<Workers>) -> rusqlite::Result<()> {
    match workers {
        Some(w) => tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)",
            [key(board), w.to_string()],
        )?,
        None => tx.execute("DELETE FROM meta WHERE key = ?1", [key(board)])?,
    };
    Ok(())
}

/// Parses a `--workers` value for [`set`]: `N`, `auto`, `auto:N`, or `run` to clear the cap.
pub fn parse(s: &str) -> Result<Option<Workers>, String> {
    if s.trim() == "run" {
        return Ok(None);
    }
    Workers::parse(s).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_takes_counts_auto_and_run() {
        assert_eq!(parse("6"), Ok(Some(Workers::Fixed(6))));
        assert!(matches!(
            parse("auto:3"),
            Ok(Some(Workers::Auto { max: 3 }))
        ));
        assert_eq!(parse("run"), Ok(None));
        assert!(parse("0").is_err());
        assert!(parse("many").is_err());
    }
}

//! Plan recall: past tasks of the repo similar to a planning request, as record-only cards
//! (`thrust_core::recall::RecallCard`) for the plan brief and `thrust plan recall`.

use thrust_core::recall::RecallCard;

use super::{Result, Service};

/// Cards shown at most.
pub const MAX_CARDS: usize = 3;

/// Up to `limit` past tasks similar to `text`, best first; only tasks of `kind` when given.
/// (Stub until the plan-recall task.)
pub fn recall(
    svc: &Service<'_>,
    repo_root: &str,
    text: &str,
    kind: Option<&str>,
    limit: usize,
) -> Result<Vec<RecallCard>> {
    let _ = (svc, repo_root, text, kind, limit);
    Ok(Vec::new())
}

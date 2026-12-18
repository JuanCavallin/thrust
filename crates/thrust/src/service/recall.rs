//! Plan recall: past tasks of the repo similar to a planning request, as record-only cards
//! (`thrust_core::recall::RecallCard`) for the plan brief and `thrust plan recall`.
//!
//! One card per landed or failed task in `task_outcomes` (fix tasks are counted in their root's
//! card, not given their own): kind, title, scope, the plan's estimate against the time it took,
//! the outcome, how many fix tasks it needed and the known failures it hit. Notes never go into
//! a card. Cards of the request's kind are ranked by reciprocal rank fusion of three rankings:
//! FTS5 bm25 of the request over title and acceptance (an in-memory index, so the board DB is
//! only read), scope overlap with the paths the request names, and an exact match of their
//! scope fingerprint (`outcome::fingerprint`, the one calibration groups by). A card must match
//! a third of the request's tokens or a path it names, and clear [`FLOOR`]. Same repo only, unless the repo's
//! `.thrust/settings.json` sets `recall.crossRepo` to true.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;
use thrust_core::recall::{RRF_K, RecallCard, kind_of, rrf_tied};
use thrust_core::related::related_tokens;
use thrust_store::rusqlite::{self, params};

use super::{Result, Service};
use crate::clock;

/// Cards shown at most.
pub const MAX_CARDS: usize = 3;
/// The lowest fused score a card may have: one ranking at rank 10.
pub const FLOOR: f64 = 1.0 / (RRF_K + 10.0);
/// A text match needs `1/MIN_SHARE_DIV` of the request's tokens (rounded up).
const MIN_SHARE_DIV: usize = 3;
/// Known-failure signatures kept on a card, and their length.
const MAX_FAILURES: usize = 3;
const FAILURE_CHARS: usize = 120;

/// One past task before ranking.
struct Past {
    card: RecallCard,
    acceptance: String,
    fingerprint: String,
}

/// Up to `limit` past tasks similar to `text`, best first; only tasks of `kind` when given.
pub fn recall(
    svc: &Service<'_>,
    repo_root: &str,
    text: &str,
    kind: Option<&str>,
    limit: usize,
) -> Result<Vec<RecallCard>> {
    let cross = repo_root.is_empty() || cross_repo(repo_root);
    let mut past = load(svc, repo_root, cross)?;
    if let Some(k) = kind {
        past.retain(|p| p.card.kind == k);
    }
    if past.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let paths = named_paths(text);
    let by_text = fts_rank(&past, text)?;
    let by_paths = overlap_rank(&past, &paths);
    let mut rankings = vec![by_text.clone(), by_paths.clone()];
    if !paths.is_empty() {
        let fp = super::outcome::fingerprint(&paths);
        let same: Vec<String> = past
            .iter()
            .filter(|p| p.fingerprint == fp)
            .map(|p| p.card.task_id.clone())
            .collect();
        if !same.is_empty() {
            rankings.push(vec![same]);
        }
    }
    // A card must share a third of the request's tokens, or overlap a path it names.
    let query = related_tokens(text);
    let need = query.len().div_ceil(MIN_SHARE_DIV).max(1);
    let matched: BTreeSet<&String> = past
        .iter()
        .filter(|p| {
            let doc = related_tokens(&format!("{} {}", p.card.title, p.acceptance));
            query.intersection(&doc).count() >= need
        })
        .map(|p| &p.card.task_id)
        .chain(by_paths.iter().flatten())
        .collect();
    let fused = rrf_tied(&rankings, RRF_K);
    let mut out = Vec::new();
    for (id, score) in fused {
        if out.len() == limit || score < FLOOR {
            break;
        }
        if !matched.contains(&id) {
            continue;
        }
        if let Some(p) = past.iter().find(|p| p.card.task_id == id) {
            let mut card = p.card.clone();
            card.score = score;
            out.push(card);
        }
    }
    for card in &mut out {
        fill(svc, card)?;
    }
    Ok(out)
}

/// Whether the repo's settings allow cards from other repos (`recall.crossRepo`).
fn cross_repo(repo_root: &str) -> bool {
    let p = Path::new(repo_root);
    let top = if p.file_name().is_some_and(|n| n == ".git") {
        p.parent().unwrap_or(p)
    } else {
        p
    };
    std::fs::read_to_string(top.join(super::setup::SETTINGS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["recall"]["crossRepo"].as_bool())
        .unwrap_or(false)
}

/// Every landed or failed root task (of the repo unless `cross`).
fn load(svc: &Service<'_>, repo_root: &str, cross: bool) -> Result<Vec<Past>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT o.task_id, o.board_id, o.outcome, o.started_at, o.at, t.key, t.title,
                    t.acceptance, t.write_scope_json, t.plan_json
             FROM task_outcomes o JOIN tasks t ON t.id = o.task_id
             JOIN boards b ON b.id = o.board_id
             WHERE o.fix_of IS NULL AND (?2 OR b.repo_root = ?1)
             ORDER BY o.at DESC, o.task_id",
        )?;
        let rows = st.query_map(params![repo_root, cross], |r| {
            let started: Option<String> = r.get(3)?;
            let at: String = r.get(4)?;
            let key: String = r.get(5)?;
            let title: String = r.get(6)?;
            let scope: String = r.get(8)?;
            let plan: Option<String> = r.get(9)?;
            let scope: Vec<String> = serde_json::from_str(&scope).unwrap_or_default();
            let estimate_mode = plan
                .and_then(|p| serde_json::from_str::<Value>(&p).ok())
                .and_then(|v| v["estimate"]["mode"].as_f64());
            let actual_minutes = started
                .as_deref()
                .and_then(clock::parse_iso)
                .zip(clock::parse_iso(&at))
                .map(|(a, b)| b.duration_since(a).as_secs_f64() / 60.0)
                .filter(|m| *m >= 0.0);
            Ok(Past {
                fingerprint: super::outcome::fingerprint(&scope),
                acceptance: r.get(7)?,
                card: RecallCard {
                    task_id: r.get(0)?,
                    board_id: r.get(1)?,
                    kind: kind_of(&key, &title).to_owned(),
                    title,
                    scope,
                    estimate_mode,
                    actual_minutes,
                    outcome: r.get(2)?,
                    fix_chain: 0,
                    known_failures: Vec::new(),
                    score: 0.0,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

/// Words of `text` that look like repo paths or globs (`src/a.rs`, `crates/x/**`).
fn named_paths(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '`' | '"' | '\'' | '(' | ')'))
        .map(|w| w.trim_end_matches(['.', ':']))
        .filter(|w| w.contains('/') && !w.contains("://") && w.len() > 2)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Tie groups by FTS5 bm25 of the request's tokens over title and acceptance, best first. The
/// index lives in memory for this one query.
fn fts_rank(past: &[Past], text: &str) -> Result<Vec<Vec<String>>> {
    let tokens = related_tokens(text);
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let q = tokens
        .iter()
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch("CREATE VIRTUAL TABLE f USING fts5(id UNINDEXED, title, acceptance);")?;
    {
        let mut ins = db.prepare("INSERT INTO f (id, title, acceptance) VALUES (?1, ?2, ?3)")?;
        for p in past {
            ins.execute(params![p.card.task_id, p.card.title, p.acceptance])?;
        }
    }
    let mut st = db.prepare("SELECT id, bm25(f) FROM f WHERE f MATCH ?1 ORDER BY bm25(f), id")?;
    let rows: Vec<(String, f64)> = st
        .query_map([q], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut last: Option<f64> = None;
    for (id, score) in rows {
        if last.is_none_or(|l| (l - score).abs() > 1e-9) {
            out.push(Vec::new());
            last = Some(score);
        }
        out.last_mut().expect("pushed").push(id);
    }
    Ok(out)
}

/// A scope entry or named path without its trailing glob (`src/a/**` -> `src/a`).
fn stem(p: &str) -> String {
    let p = p.trim().replace('\\', "/");
    let p = p.strip_prefix("./").unwrap_or(&p);
    p.trim_end_matches("/**")
        .trim_end_matches("/*")
        .trim_end_matches('/')
        .to_owned()
}

/// Whether two stems overlap: equal, or one is a directory holding the other.
fn overlaps(a: &str, b: &str) -> bool {
    !a.is_empty()
        && !b.is_empty()
        && (a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/")))
}

/// Tie groups by how many named paths a task's scope overlaps, most first; tasks with none are
/// left out.
fn overlap_rank(past: &[Past], paths: &[String]) -> Vec<Vec<String>> {
    if paths.is_empty() {
        return Vec::new();
    }
    let named: Vec<String> = paths.iter().map(|p| stem(p)).collect();
    let mut by: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for p in past {
        let scope: Vec<String> = p.card.scope.iter().map(|s| stem(s)).collect();
        let n = named
            .iter()
            .filter(|q| scope.iter().any(|s| overlaps(s, q)))
            .count();
        if n > 0 {
            by.entry(n).or_default().push(p.card.task_id.clone());
        }
    }
    by.into_values().rev().collect()
}

/// The fix chain and the known failures it hit, for a card that made the cut.
fn fill(svc: &Service<'_>, card: &mut RecallCard) -> Result<()> {
    let (chain, repo, sigs): (u32, String, Vec<String>) = svc.read(|c| {
        let chain: u32 = c.query_row(
            "SELECT count(DISTINCT task_id) FROM merge_items WHERE fix_of = ?1 AND task_id <> ?1",
            [&card.task_id],
            |r| r.get(0),
        )?;
        let repo: String = c.query_row(
            "SELECT repo_root FROM boards WHERE id = ?1",
            [&card.board_id],
            |r| r.get(0),
        )?;
        let mut st = c.prepare(
            "SELECT DISTINCT signature FROM failure_signatures
             WHERE task_id = ?1 OR task_id IN (SELECT task_id FROM merge_items WHERE fix_of = ?1)
             ORDER BY signature",
        )?;
        let sigs = st
            .query_map([&card.task_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((chain, repo, sigs))
    })?;
    card.fix_chain = chain;
    for s in sigs {
        if card.known_failures.len() == MAX_FAILURES {
            break;
        }
        if super::failures::known_for(svc, &repo, &s)?.is_some() {
            card.known_failures
                .push(thrust_core::failures::clip(&s, FAILURE_CHARS));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_paths_are_words_with_a_slash() {
        assert_eq!(
            named_paths("Change `src/a.rs` and crates/x/** (see https://x.y/z)."),
            ["crates/x/**", "src/a.rs"]
        );
        assert!(named_paths("no paths here").is_empty());
    }

    #[test]
    fn stems_overlap_by_directory() {
        assert!(overlaps(&stem("src/a/**"), &stem("src/a/b.rs")));
        assert!(overlaps(&stem("src/a.rs"), &stem("./src/a.rs")));
        assert!(!overlaps(&stem("src/ab"), &stem("src/a")));
    }
}

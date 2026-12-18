//! `thrust failures ls [--json]` (the repo's known failures: repeated signatures with the
//! evidence that resolved them) and `thrust plan recall <text> [--kind <k>] [--json]` (past
//! tasks like a planning request, as record-only cards). Both read only: without a DB they
//! print empty lists and the DB is not created. Outside a repository they read every repo.
//!
//! Signatures, paths, titles and test ids come from tool output and plans, so the text output
//! shows them only inside `<untrusted-board-content>`.

use thrust_core::failures::{KnownFailure, render_known};
use thrust_core::recall::RecallCard;

use crate::cli::*;
use crate::service::{failures, recall};

/// Characters of one known failure in the text listing.
const LS_CHARS: usize = 600;

impl Cx {
    pub(in crate::cli) fn failures_ls(&self, e: &Emit) -> Out {
        let repo = self.repo_key()?.unwrap_or_default();
        let known = if db_path().exists() {
            failures::known(&self.svc()?, &repo)?
        } else {
            Vec::new()
        };
        e.ok(&json!({ "known": known }), || failures_text(&known))
    }

    pub(in crate::cli) fn plan_recall(&self, e: &Emit) -> Out {
        let text = self.a.rest(2);
        if text.trim().is_empty() {
            return Err(usage("missing text"));
        }
        let repo = self.repo_key()?.unwrap_or_default();
        // The request's kind unless --kind names one: a fix is recalled against fixes.
        let kind = self
            .a
            .nonempty("kind")
            .unwrap_or_else(|| thrust_core::recall::kind_of("", &text));
        let cards = if db_path().exists() {
            recall::recall(&self.svc()?, &repo, &text, Some(kind), recall::MAX_CARDS)?
        } else {
            Vec::new()
        };
        e.ok(&json!({ "cards": cards }), || recall_text(&cards))
    }
}

fn failures_text(known: &[KnownFailure]) -> String {
    if known.is_empty() {
        return "no known failures".to_owned();
    }
    let items: Vec<String> = known.iter().map(|k| render_known(k, LS_CHARS)).collect();
    format!(
        "{} known failures\n{}",
        known.len(),
        untrusted(
            &items,
            Cap {
                max_items: 50,
                item: LS_CHARS
            }
        )
    )
}

/// One card on one line: kind, outcome, estimate against actual, fix chain, title, scope.
pub(in crate::cli) fn card_line(c: &RecallCard) -> String {
    let mins = |m: Option<f64>| m.map_or("?".to_owned(), |m| format!("{m:.0}m"));
    let mut s = format!(
        "[{}] {} {}: est {} actual {}, fix chain {}; {}; scope {}",
        if c.kind.is_empty() { "-" } else { &c.kind },
        c.outcome,
        c.task_id,
        mins(c.estimate_mode),
        mins(c.actual_minutes),
        c.fix_chain,
        c.title,
        c.scope.join(", ")
    );
    if !c.known_failures.is_empty() {
        s.push_str(&format!("; known failures hit: {}", c.known_failures.len()));
    }
    s
}

/// Characters of one card in the plan brief: three cards stay under 600 tokens.
pub(in crate::cli) const BRIEF_CARD_CHARS: usize = 600;

/// The plan brief's "Similar past work" block; empty without cards.
pub(in crate::cli) fn recall_brief(cards: &[RecallCard]) -> String {
    if cards.is_empty() {
        return String::new();
    }
    let items: Vec<String> = cards.iter().map(card_line).collect();
    format!(
        "## Similar past work\nRecord only (what was planned, how long it took, how it ended); \
         weigh it, do not copy it:\n{}",
        untrusted(
            &items,
            Cap {
                max_items: crate::service::recall::MAX_CARDS,
                item: BRIEF_CARD_CHARS
            }
        )
    )
}

fn recall_text(cards: &[RecallCard]) -> String {
    if cards.is_empty() {
        return "no similar past work".to_owned();
    }
    let items: Vec<String> = cards.iter().map(card_line).collect();
    format!(
        "similar past work\n{}",
        untrusted(
            &items,
            Cap {
                max_items: 10,
                item: 400
            }
        )
    )
}

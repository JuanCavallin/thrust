//! `thrust decision raise|answer|ls` (spec 2026-12-15 planner, section 5): open choices classified
//! by code as ask, flag or default; workers never block on a two-way door. Raise weighs touches
//! with the cached architecture map's contracts; answer takes a listed option or `other: <x>`.

use crate::cli::*;
use crate::service::decision::{Decision, DecisionStatus, NewDecision, Raised};

fn way(one_way: bool) -> &'static str {
    if one_way { "one-way" } else { "two-way" }
}

/// The question, options, default and answer of a decision, for an untrusted block.
fn decision_items(d: &Decision) -> Vec<String> {
    let mut items = vec![
        format!("question: {}", d.question),
        format!("options: {}", d.options.join(", ")),
    ];
    if let Some(def) = &d.default_choice {
        items.push(format!("default: {def}"));
    }
    if let Some(a) = &d.answer {
        items.push(format!("answer: {a}"));
    }
    if let Some(w) = &d.why {
        items.push(format!("why: {w}"));
    }
    items
}

/// `<id>  <status>  <verdict>  <one-way|two-way>  task <id>` and its untrusted block.
fn decision_lines(rows: &[Decision]) -> String {
    rows.iter()
        .map(|d| {
            let verdict = serde_json::to_value(d.verdict)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            format!(
                "{}  {}  {verdict}  {}  task {}\n{}",
                d.id,
                d.status.as_str(),
                way(d.one_way),
                d.task_id.as_deref().unwrap_or("-"),
                untrusted(&decision_items(d), Cap::ALL)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl Cx {
    /// `decision raise --task <id> --question <q> --option <a>...`.
    pub(super) fn decision_raise(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let task_id = self
            .a
            .nonempty("task")
            .ok_or_else(|| usage("missing --task <id>"))?
            .to_owned();
        let question = self
            .a
            .nonempty("question")
            .ok_or_else(|| usage("missing --question <q>"))?
            .to_owned();
        let options: Vec<String> = self
            .a
            .values("option")
            .into_iter()
            .map(str::to_owned)
            .collect();
        if options.is_empty() {
            return Err(usage("missing --option <a>"));
        }
        let reversible = match self.a.nonempty("reversible") {
            None => None,
            Some("yes") => Some(true),
            Some("no") => Some(false),
            Some(_) => return Err(usage("--reversible must be yes or no")),
        };
        let d = NewDecision {
            task_id,
            question,
            options,
            default: self.a.nonempty("default").map(str::to_owned),
            touches: self
                .a
                .values("touch")
                .into_iter()
                .map(str::to_owned)
                .collect(),
            reversible,
        };
        let r = self.svc()?.decision_raise(&sid, &d)?;
        e.ok(&r, || match &r {
            Raised::Default { choice, classified } => format!(
                "default: proceed with the choice below (ADR noted on task {})\nreason: {}\n{}",
                d.task_id,
                classified.reason,
                untrusted(&[format!("choice: {choice}")], Cap::ALL)
            ),
            Raised::Flagged {
                decision,
                classified,
                blocked,
            } => {
                let next = if *blocked {
                    format!(
                        "task {} is blocked until decision:{}; stop and wait for the answer",
                        d.task_id, decision.id
                    )
                } else {
                    "open for the planner; the task goes on".to_owned()
                };
                format!(
                    "flagged {} ({})\n{next}\nreason: {}\n{}",
                    decision.id,
                    way(decision.one_way),
                    classified.reason,
                    untrusted(&decision_items(decision), Cap::ALL)
                )
            }
        })
    }

    /// `decision answer <id> <choice> [--why <t>]` (planner only). The choice is one of the
    /// stored options; a new one is spelled `other: <choice>` (the argv grammar refuses unknown
    /// flags, so there is no `--other`) and recorded with that prefix.
    pub(super) fn decision_answer(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "decision id")?.to_owned();
        let choice = self.a.rest(3);
        if choice.is_empty() {
            return Err(usage("missing choice"));
        }
        let svc = self.svc()?;
        // The loop planned the board, so its planner is no second opinion: a person answers.
        let sid = if svc.decision_of_loop(&id)? {
            self.person("answer a decision of the loop's board", "answer")?;
            crate::service::looprun::LOOP_SESSION.to_owned()
        } else {
            self.session()?
        };
        let d = svc.decision_answer(&sid, &id, &choice, self.a.nonempty("why"))?;
        e.ok(&d, || decision_lines(std::slice::from_ref(&d)))
    }

    /// `decision ls [--board <id>] [--status open|answered|all]`.
    pub(super) fn decision_ls(&self, e: &Emit) -> Out {
        let status = match self.a.nonempty("status") {
            None | Some("open") => Some(DecisionStatus::Open),
            Some("all") => None,
            Some(s) => Some(
                DecisionStatus::parse(s)
                    .ok_or_else(|| usage("--status must be open, answered or all"))?,
            ),
        };
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let rows = svc.decisions(&bid, status)?;
        e.ok(&rows, || {
            if rows.is_empty() {
                "no decisions".to_owned()
            } else {
                decision_lines(&rows)
            }
        })
    }
}

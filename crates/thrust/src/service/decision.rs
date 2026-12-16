//! Decisions (spec 2026-12-15 planner, section 5): `decision raise` classifies an open choice
//! with the caller's role and records a default as an ADR note, or flags it (a `decisions` row,
//! a planner inbox message and, when one-way, a block `--until decision:<id>`); `decision
//! answer` is the planner's.
//!
//! The caller's [`Asker`]: a worker when it holds the task (running, claimed by it), headless
//! when `THRUST_HEADLESS=1` (set by `thrust run`), else the planner. A planner's `Ask` verdict is
//! stored like a flag: the planner puts it to the person and answers it here.

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;
use rusqlite::types::Type;
use serde::Serialize;
use serde_json::json;
use thrust_core::clarify::{Asker, ClarifyCtx, Classified, Verdict, classify};
use thrust_core::plan::PlanDecision;
use thrust_core::state::{TaskStatus, can_transition};
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::{
    BoardError, Code, NOTE_CAP, Result, Role, Service, Task, TaskPatch, err, must_board, must_task,
};

/// Longest question, in chars.
pub const MAX_QUESTION_CHARS: usize = 1000;
/// Most options of one decision.
pub const MAX_OPTIONS: usize = 10;
/// Longest option (and answer), in chars.
pub const MAX_OPTION_CHARS: usize = 200;
/// Most `--touch` paths.
pub const MAX_TOUCHES: usize = 50;
/// Longest `--why`, in chars.
pub const MAX_WHY_CHARS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionStatus {
    Open,
    Answered,
}

impl DecisionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DecisionStatus::Open => "open",
            DecisionStatus::Answered => "answered",
        }
    }

    pub fn parse(s: &str) -> Option<DecisionStatus> {
        match s {
            "open" => Some(DecisionStatus::Open),
            "answered" => Some(DecisionStatus::Answered),
            _ => None,
        }
    }
}

/// A `decisions` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub id: String,
    pub board_id: String,
    pub task_id: Option<String>,
    pub question: String,
    pub options: Vec<String>,
    pub default_choice: Option<String>,
    pub verdict: Verdict,
    pub one_way: bool,
    pub status: DecisionStatus,
    pub answer: Option<String>,
    pub why: Option<String>,
    pub created_at: String,
    pub answered_at: Option<String>,
}

/// What `decision raise` is given.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewDecision {
    pub task_id: String,
    pub question: String,
    pub options: Vec<String>,
    pub default: Option<String>,
    pub touches: Vec<String>,
    pub reversible: Option<bool>,
}

/// The outcome of `decision raise`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum Raised {
    /// Proceed with `choice`; the ruling is recorded as an `ADR (proposed)` task note.
    Default {
        choice: String,
        classified: Classified,
    },
    /// Stored for the planner; `blocked` when the task now waits on the answer.
    Flagged {
        decision: Box<Decision>,
        classified: Classified,
        blocked: bool,
    },
}

const DECISION_COLS: &str = "id, board_id, task_id, question, options, default_choice, verdict, \
     one_way, status, answer, why, created_at, answered_at";

fn verdict_str(v: Verdict) -> &'static str {
    match v {
        Verdict::Ask => "ask",
        Verdict::Flag => "flag",
        Verdict::Default => "default",
    }
}

fn bad_column(i: usize, what: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(i, Type::Text, what.into())
}

fn decision_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Decision> {
    let options: String = r.get(4)?;
    let verdict: String = r.get(6)?;
    let status: String = r.get(8)?;
    Ok(Decision {
        id: r.get(0)?,
        board_id: r.get(1)?,
        task_id: r.get(2)?,
        question: r.get(3)?,
        options: serde_json::from_str(&options)
            .map_err(|e| bad_column(4, format!("decision options: {e}")))?,
        default_choice: r.get(5)?,
        verdict: match verdict.as_str() {
            "ask" => Verdict::Ask,
            "flag" => Verdict::Flag,
            "default" => Verdict::Default,
            v => return Err(bad_column(6, format!("unknown decision verdict {v}"))),
        },
        one_way: r.get(7)?,
        status: DecisionStatus::parse(&status)
            .ok_or_else(|| bad_column(8, format!("unknown decision status {status}")))?,
        answer: r.get(9)?,
        why: r.get(10)?,
        created_at: r.get(11)?,
        answered_at: r.get(12)?,
    })
}

fn get_decision(c: &Conn, id: &str) -> Result<Option<Decision>> {
    Ok(c.query_row(
        &format!("SELECT {DECISION_COLS} FROM decisions WHERE id = ?1"),
        [id],
        decision_from,
    )
    .optional()?)
}

fn must_decision(c: &Conn, id: &str) -> Result<Decision> {
    get_decision(c, id)?.ok_or_else(|| BoardError::new(Code::NotFound, format!("no decision {id}")))
}

/// Whether decision `id` exists and is answered (the `decision:<id>` unblock condition).
pub(crate) fn decision_answered_in(c: &Conn, id: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM decisions WHERE id = ?1 AND status = 'answered'",
        [id],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

/// The session that raised decision `id` and the asker it raised it as, from `decision.raised`.
fn raiser_of(c: &Conn, board_id: &str, id: &str) -> Result<(Option<String>, Option<String>)> {
    Ok(c.query_row(
        "SELECT session_id, json_extract(data_json, '$.asker') FROM events
         WHERE board_id = ?1 AND type = ?2 AND json_extract(data_json, '$.decisionId') = ?3
         ORDER BY seq LIMIT 1",
        rusqlite::params![board_id, EventType::DecisionRaised.as_str(), id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?
    .unwrap_or_default())
}

/// `THRUST_HEADLESS=1`, as the hooks read it: only `thrust run` sets it.
fn headless() -> bool {
    std::env::var("THRUST_HEADLESS").is_ok_and(|v| v == "1")
}

/// `s` trimmed; INVALID when blank or longer than `max` chars.
fn bounded<'a>(s: &'a str, what: &str, max: usize) -> Result<&'a str> {
    let s = s.trim();
    if s.is_empty() {
        return err(Code::Invalid, format!("{what} is empty"));
    }
    if s.chars().count() > max {
        return err(
            Code::Invalid,
            format!("{what} is longer than {max} characters"),
        );
    }
    Ok(s)
}

/// The last `cap` UTF-16 units of `s`, cut at a char boundary (the newest note lines win).
fn keep_tail(s: &str, cap: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices().rev() {
        used += c.len_utf16();
        if used > cap {
            return &s[i + c.len_utf8()..];
        }
    }
    s
}

impl Service<'_> {
    /// Appends `line` to the task's note (dropping its oldest text past [`NOTE_CAP`]) and
    /// records `task.note`.
    fn append_note(tx: &Tx, t: &Task, session: &str, line: &str) -> Result<Task> {
        let note = match t.note.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => format!("{n}\n{line}"),
            None => line.to_owned(),
        };
        let next = Self::patch(
            tx,
            &t.id,
            TaskPatch {
                note: Some(Some(keep_tail(&note, NOTE_CAP).to_owned())),
                ..Default::default()
            },
        )?;
        Self::event(
            tx,
            &t.board_id,
            EventType::TaskNote,
            json!({ "text": line }),
            Some(&t.id),
            Some(session),
        )?;
        Ok(next)
    }

    /// Classifies with `session`'s role (worker when it holds the task) and acts on the verdict.
    pub fn decision_raise(&self, session: &str, d: &NewDecision) -> Result<Raised> {
        let question = bounded(&d.question, "question", MAX_QUESTION_CHARS)?.to_owned();
        if d.options.is_empty() {
            return err(Code::Invalid, "a decision needs at least one option");
        }
        if d.options.len() > MAX_OPTIONS {
            return err(
                Code::Invalid,
                format!("a decision has at most {MAX_OPTIONS} options"),
            );
        }
        let mut options: Vec<String> = Vec::with_capacity(d.options.len());
        for o in &d.options {
            let o = bounded(o, "option", MAX_OPTION_CHARS)?;
            if options.iter().any(|x| x == o) {
                return err(Code::Invalid, format!("duplicate option: {o}"));
            }
            options.push(o.to_owned());
        }
        let default = match d.default.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(def) if options.iter().any(|o| o == def) => Some(def.to_owned()),
            Some(def) => {
                return err(
                    Code::Invalid,
                    format!("default {def} is not one of the options"),
                );
            }
        };
        if d.touches.len() > MAX_TOUCHES {
            return err(
                Code::Invalid,
                format!("a decision touches at most {MAX_TOUCHES} paths"),
            );
        }

        let (t, board) = self.read(|c| {
            let t = must_task(c, &d.task_id)?;
            let b = must_board(c, &t.board_id)?;
            Ok((t, b))
        })?;
        if !board.status.is_open() {
            return err(
                Code::Conflict,
                format!("board {} is {}", board.id, board.status),
            );
        }
        if matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled) {
            return err(Code::Conflict, format!("task {} is {}", t.id, t.status));
        }
        let holds = t.status == TaskStatus::Running && t.claimed_by.as_deref() == Some(session);
        let role = self.role_of(session, Some(&board.repo_root))?;
        if role.role == Role::Worker && !holds {
            return err(
                Code::Forbidden,
                format!(
                    "workers may only raise decisions on their own task {}",
                    role.own_tasks.join(", ")
                ),
            );
        }
        let asker = if holds {
            Asker::Worker
        } else if headless() {
            Asker::Headless
        } else {
            Asker::Planner
        };

        // No contract list or criticality here: path shapes weigh the touches, and the blocked
        // share is the unknown 0.5.
        let pd = PlanDecision {
            id: String::new(),
            question: question.clone(),
            options: options.clone(),
            default: default.clone(),
            touches: d.touches.clone(),
            reversible: d.reversible,
            blocks: Vec::new(),
        };
        let criticality = BTreeMap::new();
        let classified = classify(
            &pd,
            &ClarifyCtx {
                asker,
                contracts: &[],
                criticality: &criticality,
            },
        );

        if classified.verdict == Verdict::Default {
            // With no default given, the first option is the one to proceed with.
            let choice = default.unwrap_or_else(|| options[0].clone());
            let line = format!(
                "ADR (proposed): {question} -> {choice} | why: {}",
                classified.reason
            );
            self.tx(|tx| {
                let t = must_task(tx, &t.id)?;
                Self::append_note(tx, &t, session, &line)?;
                Self::event(
                    tx,
                    &t.board_id,
                    EventType::DecisionRaised,
                    json!({
                        "verdict": verdict_str(classified.verdict),
                        "choice": choice,
                        "oneWay": classified.one_way,
                        "score": classified.score,
                        "asker": asker,
                    }),
                    Some(&t.id),
                    Some(session),
                )?;
                Ok(())
            })?;
            return Ok(Raised::Default { choice, classified });
        }

        let id = format!("d_{}", uuid::Uuid::new_v4());
        let block = classified.one_way;
        let decision = self.tx(|tx| {
            let t = must_task(tx, &t.id)?;
            if block && !can_transition(t.status, TaskStatus::Blocked) {
                return err(
                    Code::Conflict,
                    format!(
                        "task {} is {}: a one-way decision needs a task that can wait on it",
                        t.id, t.status
                    ),
                );
            }
            let at = tx.now();
            tx.execute(
                &format!(
                    "INSERT INTO decisions ({DECISION_COLS})
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', NULL, NULL, ?9, NULL)"
                ),
                rusqlite::params![
                    id,
                    t.board_id,
                    t.id,
                    question,
                    serde_json::to_string(&options).expect("strings serialize"),
                    default,
                    verdict_str(classified.verdict),
                    classified.one_way,
                    at,
                ],
            )?;
            Self::event(
                tx,
                &t.board_id,
                EventType::DecisionRaised,
                json!({
                    "decisionId": id,
                    "verdict": verdict_str(classified.verdict),
                    "oneWay": classified.one_way,
                    "score": classified.score,
                    "asker": asker,
                    "blocked": block,
                }),
                Some(&t.id),
                Some(session),
            )?;
            // The planner's inbox: the board's creator, else everyone. A planner raising its own
            // question needs no message.
            let to = board.created_by_session.as_deref();
            if to != Some(session) {
                let body = format!(
                    "Decision {id} on task {} ({}) needs an answer: {question} | options: {}{} | \
                     answer with: thrust decision answer {id} <choice> [--why <text>]",
                    t.key,
                    if classified.one_way {
                        "one-way, the task waits"
                    } else {
                        "two-way"
                    },
                    options.join(", "),
                    default
                        .as_deref()
                        .map(|d| format!(" | default: {d}"))
                        .unwrap_or_default(),
                );
                Self::insert_message(tx, &t.board_id, session, to, &body, &at)?;
            }
            if block {
                self.block_until(
                    &t.id,
                    &format!("waiting on decision {id}"),
                    &format!("decision:{id}"),
                )?;
            }
            must_decision(tx, &id)
        })?;
        Ok(Raised::Flagged {
            decision: Box::new(decision),
            classified,
            blocked: block,
        })
    }

    /// Records the planner's answer, notes the task and messages its session.
    pub fn decision_answer(
        &self,
        session: &str,
        id: &str,
        choice: &str,
        why: Option<&str>,
    ) -> Result<Decision> {
        let choice = bounded(choice, "choice", MAX_OPTION_CHARS)?.to_owned();
        let why = match why.map(str::trim).filter(|w| !w.is_empty()) {
            Some(w) => Some(bounded(w, "why", MAX_WHY_CHARS)?.to_owned()),
            None => None,
        };
        let (dec, board) = self.read(|c| {
            let d = must_decision(c, id)?;
            let b = must_board(c, &d.board_id)?;
            Ok((d, b))
        })?;
        // A one-way flag blocks the task and drops the worker's claim, so the role alone would
        // let the raising worker answer itself: the raise remembers who asked and as what.
        let (raiser, raised_as) = self.read(|c| raiser_of(c, &dec.board_id, &dec.id))?;
        let raised_by_worker = raiser.as_deref() == Some(session)
            && raised_as.as_deref().is_some_and(|a| a != "planner");
        if headless()
            || raised_by_worker
            || self.role_of(session, Some(&board.repo_root))?.role == Role::Worker
        {
            return err(
                Code::Forbidden,
                "workers may not answer decisions; ask the planner (msg send)",
            );
        }
        let answered = self.tx(|tx| {
            let dec = must_decision(tx, &dec.id)?;
            if dec.status == DecisionStatus::Answered {
                return err(
                    Code::Conflict,
                    format!(
                        "decision {} is already answered: {}",
                        dec.id,
                        dec.answer.as_deref().unwrap_or("")
                    ),
                );
            }
            let at = tx.now();
            tx.execute(
                "UPDATE decisions SET status = 'answered', answer = ?2, why = ?3, answered_at = ?4
                 WHERE id = ?1",
                rusqlite::params![dec.id, choice, why, at],
            )?;
            Self::event(
                tx,
                &dec.board_id,
                EventType::DecisionAnswered,
                json!({ "decisionId": dec.id, "choice": choice }),
                dec.task_id.as_deref(),
                Some(session),
            )?;
            if let Some(t) = dec
                .task_id
                .as_deref()
                .map(|t| must_task(tx, t))
                .transpose()?
            {
                let line = format!(
                    "ADR (accepted): {} -> {choice}{}",
                    dec.question,
                    why.as_deref()
                        .map(|w| format!(" | why: {w}"))
                        .unwrap_or_default()
                );
                Self::append_note(tx, &t, session, &line)?;
                // Who raised it, and whoever works the task now (a two-way flag never blocked it).
                let claimant = t
                    .claimed_by
                    .clone()
                    .filter(|_| t.status == TaskStatus::Running);
                let mut to: Vec<String> = raiser.clone().into_iter().chain(claimant).collect();
                to.sort();
                to.dedup();
                let body = format!(
                    "Decision {} on task {} was answered: {} -> {choice}{}",
                    dec.id,
                    t.key,
                    dec.question,
                    why.as_deref()
                        .map(|w| format!(" | why: {w}"))
                        .unwrap_or_default()
                );
                for s in to.iter().filter(|s| !s.is_empty() && *s != session) {
                    Self::insert_message(tx, &dec.board_id, session, Some(s), &body, &at)?;
                }
            }
            must_decision(tx, &dec.id)
        })?;
        // The unblock re-check: a task waiting on `decision:<id>` is released now. The answer is
        // committed either way; a failed re-check leaves the release to the next `board show` or
        // runner tick, which re-check too.
        let _ = self.release_satisfied(&answered.board_id);
        Ok(answered)
    }

    /// A board's decisions, all of them when `status` is `None`, oldest first.
    pub fn decisions(
        &self,
        board_id: &str,
        status: Option<DecisionStatus>,
    ) -> Result<Vec<Decision>> {
        self.read(|c| {
            must_board(c, board_id)?;
            let mut st = c.prepare_cached(&format!(
                "SELECT {DECISION_COLS} FROM decisions
                 WHERE board_id = ?1 AND (?2 IS NULL OR status = ?2)
                 ORDER BY created_at, rowid"
            ))?;
            let rows = st.query_map(
                rusqlite::params![board_id, status.map(DecisionStatus::as_str)],
                decision_from,
            )?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::keep_tail;

    #[test]
    fn keep_tail_keeps_the_newest_units() {
        assert_eq!(keep_tail("abc", 5), "abc");
        assert_eq!(keep_tail("abcdef", 3), "def");
        // A surrogate pair is never split.
        assert_eq!(keep_tail("a\u{1F600}b", 2), "b");
        assert_eq!(keep_tail("a\u{1F600}b", 3), "\u{1F600}b");
    }
}

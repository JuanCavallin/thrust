//! Decisions (spec 2026-12-15 planner, section 5): `decision raise` classifies an open choice
//! with the caller's role and records a default as an ADR note, or flags it (a `decisions` row,
//! a planner inbox message and, when one-way, a block `--until decision:<id>`); `decision
//! answer` is the planner's.
//!
//! The caller's [`Asker`]: a worker when it holds the task (running, claimed by it), headless
//! when `THRUST_HEADLESS=1` (set by `thrust run`), else the planner. A planner's `Ask` verdict is
//! stored like a flag: the planner puts it to the person and answers it here.
//!
//! The classifier sees the contract files of the repo's cached architecture map (never a fresh
//! build) and, when the board's tasks carry estimates, each unfinished task's criticality from a
//! seeded Monte Carlo run; the decision blocks the task it is raised on. An answer is one of the
//! stored options, or a new choice spelled `other: <choice>` and recorded that way.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use rusqlite::OptionalExtension;
use rusqlite::types::Type;
use serde::Serialize;
use serde_json::json;
use thrust_core::clarify::{Asker, ClarifyCtx, Classified, Verdict, classify};
use thrust_core::optimize::RUNS;
use thrust_core::plan::{PlanDecision, PlannedTask};
use thrust_core::sim::{CostModel, Estimate, SimTask, monte_carlo};
use thrust_core::state::{TaskStatus, can_transition};
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::{
    BoardError, Code, NOTE_CAP, Result, Role, Service, Task, TaskPatch, err, list_tasks,
    must_board, must_task,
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
/// The prefix that records an answer outside the stored options.
pub const OTHER_PREFIX: &str = "other:";
/// Workers the criticality simulation assumes (the planner's default `max_workers`).
const SIM_WORKERS: usize = 4;
/// A fixed seed: the same board classifies the same way every time.
const SIM_SEED: u64 = 0;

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

pub(crate) fn must_decision(c: &Conn, id: &str) -> Result<Decision> {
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

/// The main worktree of a board's repo, whose key is the git common dir (`<main>/.git`); `None`
/// for a bare or separate git dir. Mirrors `unblock::main_worktree`.
fn main_checkout(repo_root: &str) -> Option<PathBuf> {
    let mut root = repo_root.strip_suffix("/.git")?.to_owned();
    if root.is_empty() {
        return None;
    }
    // `c:` alone means the drive's current directory; the repo is at the drive root.
    if root.ends_with(':') {
        root.push('/');
    }
    Some(PathBuf::from(root))
}

/// The lower median of `xs` (not empty).
fn lower_median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs[(xs.len() - 1) / 2]
}

/// Each unfinished task's criticality (share of runs on the longest chain), keyed by task key,
/// from [`monte_carlo`] over the board's unfinished tasks; empty when none carries an
/// `estimate` or the graph does not simulate. A task without an estimate takes the per-field
/// lower median of the others' (which keeps `low <= mode <= high`); dependencies on finished
/// tasks are met and dropped.
fn criticality_of(tasks: &[Task]) -> BTreeMap<String, f64> {
    let open: Vec<&Task> = tasks
        .iter()
        .filter(|t| !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled))
        .collect();
    let ests: Vec<Option<Estimate>> = open
        .iter()
        .map(|t| t.plan.as_ref().and_then(PlannedTask::estimate))
        .collect();
    let known: Vec<Estimate> = ests.iter().flatten().copied().collect();
    if known.is_empty() {
        return BTreeMap::new();
    }
    let fill = Estimate {
        low: lower_median(known.iter().map(|e| e.low).collect()),
        mode: lower_median(known.iter().map(|e| e.mode).collect()),
        high: lower_median(known.iter().map(|e| e.high).collect()),
    };
    let keys: HashMap<&str, &str> = open
        .iter()
        .map(|t| (t.id.as_str(), t.key.as_str()))
        .collect();
    let sim: Vec<SimTask> = open
        .iter()
        .zip(&ests)
        .map(|(t, e)| SimTask {
            key: t.key.clone(),
            deps: t
                .depends_on
                .iter()
                .filter_map(|id| keys.get(id.as_str()).map(|k| (*k).to_owned()))
                .collect(),
            est: e.unwrap_or(fill),
            conflict_p: 0.0,
        })
        .collect();
    let workers = u32::try_from(open.len().min(SIM_WORKERS)).unwrap_or(1);
    monte_carlo(&sim, workers, &CostModel::default(), RUNS, SIM_SEED)
        .map(|f| f.criticality)
        .unwrap_or_default()
}

/// The answer as recorded: a listed option (matched exactly, else case-insensitively when that
/// names one option, and kept in its listed spelling), or `other: <choice>` for a choice given
/// with the [`OTHER_PREFIX`]. Anything else is INVALID.
fn recorded_choice(id: &str, options: &[String], choice: &str) -> Result<(String, bool)> {
    if let Some(o) = options.iter().find(|o| *o == choice) {
        return Ok((o.clone(), false));
    }
    let folded: Vec<&String> = options
        .iter()
        .filter(|o| o.to_lowercase() == choice.to_lowercase())
        .collect();
    if let [o] = folded.as_slice() {
        return Ok(((*o).clone(), false));
    }
    if choice
        .get(..OTHER_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(OTHER_PREFIX))
    {
        let rest = bounded(
            &choice[OTHER_PREFIX.len()..],
            "the other choice",
            MAX_OPTION_CHARS,
        )?;
        return Ok((format!("{OTHER_PREFIX} {rest}"), true));
    }
    err(
        Code::Invalid,
        format!(
            "the choice is not one of decision {id}'s options (thrust decision ls --status all \
             lists them); answer `{OTHER_PREFIX} <choice>` to record a new one"
        ),
    )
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
    pub(crate) fn append_note(tx: &Tx, t: &Task, session: &str, line: &str) -> Result<Task> {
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

        let (t, board, tasks) = self.read(|c| {
            let t = must_task(c, &d.task_id)?;
            let b = must_board(c, &t.board_id)?;
            let tasks = list_tasks(c, &t.board_id)?;
            Ok((t, b, tasks))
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

        // Contracts from the main checkout's cached map only (a miss, a dirty tree, no main
        // worktree or an unreadable repo leaves the path shapes to weigh the touches); never a
        // fresh build. The decision blocks its own task, whose blocked
        // share is its criticality when the board has estimates, else the unknown 0.5.
        let contracts = match main_checkout(&board.repo_root) {
            Some(root) if !d.touches.is_empty() => self
                .arch_map_cached(&root)
                .ok()
                .flatten()
                .map(|m| m.contracts)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let criticality = criticality_of(&tasks);
        let pd = PlanDecision {
            id: String::new(),
            question: question.clone(),
            options: options.clone(),
            default: default.clone(),
            touches: d.touches.clone(),
            reversible: d.reversible,
            blocks: vec![t.key.clone()],
        };
        let classified = classify(
            &pd,
            &ClarifyCtx {
                asker,
                contracts: &contracts,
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

    /// Opens a question about `t` that the board's planner must answer; the task keeps its state.
    pub(crate) fn open_decision(
        tx: &Tx,
        t: &Task,
        by: &str,
        question: &str,
        options: &[&str],
    ) -> Result<()> {
        let id = format!("d_{}", uuid::Uuid::new_v4());
        let question: String = question.chars().take(MAX_QUESTION_CHARS / 2).collect();
        let verdict = verdict_str(Verdict::Flag);
        tx.execute(
            &format!(
                "INSERT INTO decisions ({DECISION_COLS})
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, 0, 'open', NULL, NULL, ?7, NULL)"
            ),
            rusqlite::params![
                id,
                t.board_id,
                t.id,
                question,
                serde_json::to_string(options).expect("strings serialize"),
                verdict,
                tx.now(),
            ],
        )?;
        let data =
            json!({ "decisionId": id, "verdict": verdict, "oneWay": false, "blocked": false });
        Self::event(
            tx,
            &t.board_id,
            EventType::DecisionRaised,
            data,
            Some(&t.id),
            Some(by),
        )?;
        Ok(())
    }

    /// Whether the decision is on a board the loop made.
    pub fn decision_of_loop(&self, id: &str) -> Result<bool> {
        let board = self.read(|c| Ok(must_decision(c, id)?.board_id))?;
        Ok(super::looprun::is_loop_board(self, &board))
    }

    /// Records the planner's answer, notes the task and messages its session. `choice` is one of
    /// the stored options, or `other: <choice>` for a new one (stored with that prefix).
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
        self.record_answer(session, id, &choice, why.as_deref(), "person")
    }

    /// Stores an answer whose giver (`by`) the caller has checked.
    pub(crate) fn record_answer(
        &self,
        session: &str,
        id: &str,
        choice: &str,
        why: Option<&str>,
        by: &str,
    ) -> Result<Decision> {
        let choice = bounded(choice, "choice", MAX_OPTION_CHARS)?.to_owned();
        let why = match why.map(str::trim).filter(|w| !w.is_empty()) {
            Some(w) => Some(bounded(w, "why", MAX_WHY_CHARS)?.to_owned()),
            None => None,
        };
        let (dec, raiser) = self.read(|c| {
            let d = must_decision(c, id)?;
            let (raiser, _) = raiser_of(c, &d.board_id, &d.id)?;
            Ok((d, raiser))
        })?;
        let (choice, other) = recorded_choice(&dec.id, &dec.options, &choice)?;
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
                json!({ "decisionId": dec.id, "choice": choice, "other": other, "by": by }),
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
    use super::{keep_tail, lower_median, recorded_choice};

    #[test]
    fn a_choice_is_a_listed_option_or_marked_other() {
        let opts = ["Postgres".to_owned(), "sqlite".to_owned()];
        let ok = |c: &str| recorded_choice("d_1", &opts, c).unwrap();
        assert_eq!(ok("sqlite"), ("sqlite".to_owned(), false));
        // Case folds to the listed spelling.
        assert_eq!(ok("postgres"), ("Postgres".to_owned(), false));
        assert_eq!(ok("other: duckdb"), ("other: duckdb".to_owned(), true));
        assert_eq!(ok("Other:duckdb"), ("other: duckdb".to_owned(), true));
        let e = recorded_choice("d_1", &opts, "duckdb").unwrap_err();
        assert!(e.message.contains("other: <choice>"), "{}", e.message);
        assert!(!e.message.contains("duckdb"), "no untrusted echo");
        assert!(recorded_choice("d_1", &opts, "other:  ").is_err());
        // A listed option that starts with the prefix is just that option.
        let opts = ["other: keep".to_owned()];
        assert_eq!(
            recorded_choice("d_1", &opts, "other: keep").unwrap(),
            ("other: keep".to_owned(), false)
        );
    }

    #[test]
    fn lower_median_picks_the_lower_middle() {
        assert_eq!(lower_median(vec![3.0]), 3.0);
        assert_eq!(lower_median(vec![4.0, 1.0, 3.0, 2.0]), 2.0);
    }

    #[test]
    fn keep_tail_keeps_the_newest_units() {
        assert_eq!(keep_tail("abc", 5), "abc");
        assert_eq!(keep_tail("abcdef", 3), "def");
        // A surrogate pair is never split.
        assert_eq!(keep_tail("a\u{1F600}b", 2), "b");
        assert_eq!(keep_tail("a\u{1F600}b", 3), "\u{1F600}b");
    }
}

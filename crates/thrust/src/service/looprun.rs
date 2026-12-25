//! `thrust loop`: reads the ledgers, asks [`thrust_core::looptick`] what to do, and does it. Each
//! action is written to `loop_actions` before it starts and completed after it ends.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::causes::{COST_DAYS, Cause, CauseKind, candidates};
use thrust_core::evlog::{Check, Direction, EntryKind, Prediction, Subject};
use thrust_core::failures::clip;
use thrust_core::limits::{Spend, Tokens};
use thrust_core::looptick::{self, Action, Exploring, Ideas, LoopBoard, State, StudyView, Tick};
use thrust_core::reeval::Autonomy;
use thrust_core::study::{Facts, Plan, RunState, plan_run};
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{Conn, Tx};

use super::grant::{self, Grant};
use super::judge::{self, Judge};
use super::proposals::{NewProposal, ProposalOp};
use super::settings::RepoSettings;
use super::studies::{self, Miss};
use super::{
    Code, Result, Service, causes, err, explore, failures, goalwatch, landings, log, loopwork,
};
use crate::clock::{self, iso};
use crate::runner::{RunError, RunnerLock};

/// The session name the loop acts under.
pub const LOOP_SESSION: &str = "thrust-loop";
/// Suggestions are proposed under this and the action's id.
pub const IDEA_SESSION: &str = "loop-ideas-";
/// Boards the loop's planner made carry this and the action's id.
pub const PLANNER_SESSION: &str = "loop-planner-";
/// The metric of `tune` entries: 1 when the parameter's change made tasks land less often.
pub const TUNE_METRIC: &str = "tune_regressed";
/// Evidence of an entry that promoted a parameter.
pub use super::calibrate::tuning::TUNED_REF;
/// Tokens a board may take before any loop board has finished.
const FIRST_FORECAST: u64 = 3_000_000;
/// The board size a token reservation assumes. A plan may have more tasks.
const FORECAST_TASKS: u64 = 5;
/// Runner starts of one board before it counts as failed.
const MAX_STARTS: u32 = 5;
/// What a planner call counts as until its own count is known, and for good when it failed.
const PLANNER_TOKENS: u64 = 200_000;
const PLANNER_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Times the loop starts the driver of one exploration again before it gives it up.
const MAX_RESUMES: u32 = 3;
/// Landings a fixed cause must stay away for.
const PREDICT_LANDINGS: u32 = 10;

/// The loop board ?2 (every one when null) and the boards their deferred tasks opened.
const LOOP_TREE: &str = "WITH RECURSIVE lb(id) AS (
    SELECT board_id FROM loop_boards WHERE repo_root = ?1 AND board_id = COALESCE(?2, board_id)
    UNION SELECT b.id FROM boards b JOIN tasks t ON t.id = b.parent_task_id
      JOIN lb ON t.board_id = lb.id)";

/// The `verify` the person approved, when `board_id` is a loop board or below one.
pub fn approved_verify(c: &Conn, board_id: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "WITH RECURSIVE up(id) AS (
           SELECT ?1 UNION SELECT t.board_id FROM boards b JOIN tasks t ON t.id = b.parent_task_id
             JOIN up ON b.id = up.id)
         SELECT l.verify FROM loop_boards l JOIN up ON l.board_id = up.id LIMIT 1",
        [board_id],
        |r| r.get(0),
    )
    .optional()?)
}

/// Whether the loop made this board, itself or through a deferred task. A failed read counts as
/// yes: the caller is asking whether an agent may approve something.
pub fn is_loop_board(svc: &Service<'_>, board_id: &str) -> bool {
    !matches!(svc.read(|c| approved_verify(c, board_id)), Ok(None))
}

/// Whether the loop filed this proposal: only a person judges it. A failed read counts as yes.
pub fn filed_by_loop(svc: &Service<'_>, proposal: &str) -> bool {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM loop_filed WHERE proposal_id = ?1)",
            [proposal],
            |r| r.get(0),
        )?)
    })
    .unwrap_or(true)
}

/// Why the loop stopped for good, if it did.
pub fn stopped(svc: &Service<'_>, repo_root: &str) -> Result<Option<String>> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT stopped FROM loop_state WHERE repo_root = ?1",
            [repo_root],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
    })
}

/// Ends new actions; what runs finishes.
pub fn stop(svc: &Service<'_>, repo_root: &str, why: &str) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "INSERT INTO loop_state (repo_root, stopped, stopped_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(repo_root) DO UPDATE SET stopped = ?2, stopped_at = ?3",
            params![repo_root, why, tx.now()],
        )?;
        Ok(())
    })
}

/// The person lets the loop act again: the failure count starts over, and runs whose state was
/// lost are asked about again.
pub fn resume(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "UPDATE loop_state SET stopped = NULL, stopped_at = NULL, failures = 0
             WHERE repo_root = ?1",
            [repo_root],
        )?;
        tx.execute(
            "UPDATE study_runs SET unknown_checks = 0 WHERE repo_root = ?1 AND unknown_checks > 0",
            [repo_root],
        )?;
        Ok(())
    })
}

fn failed(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "INSERT INTO loop_state (repo_root, failures) VALUES (?1, 1)
             ON CONFLICT(repo_root) DO UPDATE SET failures = failures + 1",
            [repo_root],
        )?;
        Ok(())
    })
}

fn went_well(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "UPDATE loop_state SET failures = 0 WHERE repo_root = ?1",
            [repo_root],
        )?;
        Ok(())
    })
}

/// The mode the grant and `settings.json` give, with what `full` still lacks.
pub fn mode(root: &Path, g: Option<&Grant>) -> (Autonomy, Vec<&'static str>) {
    let below = || {
        RepoSettings::read(root)
            .and_then(|s| s.autonomy())
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    match g.filter(|g| g.full) {
        Some(g) if g.missing().is_empty() => (Autonomy::Full, Vec::new()),
        Some(g) => (below(), g.missing()),
        None => (below(), Vec::new()),
    }
}

/// What `loop status` shows of the last tick and the last actions.
pub fn last(svc: &Service<'_>, repo_root: &str) -> Result<Value> {
    svc.read(|c| {
        let state: Option<(Option<String>, String, Option<String>)> = c
            .query_row(
                "SELECT stopped, waiting_json, last_tick_at FROM loop_state WHERE repo_root = ?1",
                [repo_root],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let mut q = c.prepare(
            "SELECT action_json, intent_at, ok, result FROM loop_actions
             WHERE repo_root = ?1 ORDER BY id DESC LIMIT 5",
        )?;
        let actions = q
            .query_map([repo_root], |r| {
                let a: Value = serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or_default();
                Ok(json!({
                    "action": a["action"], "detail": a, "at": r.get::<_, String>(1)?,
                    "ok": r.get::<_, Option<bool>>(2)?, "result": r.get::<_, Option<String>>(3)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let (stopped, waiting, at) = state.unwrap_or((None, "[]".into(), None));
        Ok(json!({
            "stopped": stopped, "lastTickAt": at, "actions": actions,
            "waiting": serde_json::from_str::<Value>(&waiting).unwrap_or_default(),
        }))
    })
}

/// What the loop used: tokens over a day, GPU-hours over a week.
pub fn spend(svc: &Service<'_>, repo_root: &str) -> Result<Spend> {
    let ago = |days: i64| {
        let now = clock::parse_iso(&svc.store().now()).unwrap_or_else(Timestamp::now);
        iso(now - SignedDuration::from_hours(24 * days))
    };
    let (day, week) = (ago(1), ago(7));
    svc.read(|c| {
        let mut s = Spend {
            tokens: session_tokens(c, repo_root, None, &day)?,
            ..Spend::default()
        };
        let extra: i64 = c.query_row(
            "SELECT (SELECT COALESCE(SUM(tokens), 0) FROM loop_actions
                      WHERE repo_root = ?1 AND intent_at >= ?2)
                  + (SELECT COALESCE(SUM(tokens), 0) FROM eval_runs
                      WHERE repo_root = ?1 AND at >= ?2)
                  + (SELECT COALESCE(SUM(p.tokens), 0) FROM explore_spend p
                      JOIN explorations x ON x.id = p.exploration_id
                      WHERE x.repo_root = ?1 AND p.at >= ?2)
                  + (SELECT COALESCE(SUM(s.tokens), 0) FROM explore_steps s
                      JOIN explorations x ON x.id = s.exploration_id
                      WHERE x.repo_root = ?1 AND s.started_at >= ?2)",
            [repo_root, &day],
            |r| r.get(0),
        )?;
        s.tokens = s.tokens.saturating_add(extra.max(0).unsigned_abs());
        let mut q = c.prepare(
            "SELECT board_id, tokens_reserved FROM loop_boards
             WHERE repo_root = ?1 AND state IN ('ready', 'running')",
        )?;
        let open = q
            .query_map([repo_root], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (board, reserved) in open {
            let used = session_tokens(c, repo_root, Some(&board), "")?;
            s.tokens_reserved += reserved.max(0).unsigned_abs().saturating_sub(used);
        }
        let left: i64 = c.query_row(
            "SELECT COALESCE(SUM(MAX(0, COALESCE(json_extract(x.goal_json, '$.tokens'), 0)
                      - (SELECT COALESCE(SUM(tokens), 0) FROM explore_spend
                         WHERE exploration_id = x.id)
                      - (SELECT COALESCE(SUM(tokens), 0) FROM explore_steps
                         WHERE exploration_id = x.id))), 0)
             FROM explorations x WHERE x.repo_root = ?1 AND x.state = 'running'",
            [repo_root],
            |r| r.get(0),
        )?;
        s.tokens_reserved += left.max(0).unsigned_abs();
        s.boards = c.query_row(
            "SELECT count(*) FROM loop_boards WHERE repo_root = ?1 AND created_at >= ?2",
            [repo_root, &day],
            |r| r.get(0),
        )?;
        let mut q = c.prepare(
            "SELECT state, COALESCE(gpu_hours, 0), COALESCE(launched_at, updated_at) >= ?2,
                    prior_gpu_hours
             FROM study_runs WHERE repo_root = ?1",
        )?;
        let runs = q
            .query_map([repo_root, &week], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, Option<bool>>(2)?.unwrap_or(true),
                    r.get::<_, f64>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for (state, hours, recent, prior) in runs {
            if RunState::parse(&state).is_none_or(RunState::open) {
                s.jobs += 1;
                s.gpu_hours_reserved += hours;
                s.gpu_hours += prior;
            } else if recent {
                s.gpu_hours += hours + prior;
            }
        }
        s.failures = c
            .query_row(
                "SELECT failures FROM loop_state WHERE repo_root = ?1",
                [repo_root],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(s)
    })
}

/// Counted tokens of the runner sessions of one loop board (or all of them) since `since`,
/// with the boards their deferred tasks opened.
fn session_tokens(c: &Conn, repo_root: &str, board: Option<&str>, since: &str) -> Result<u64> {
    let sql = format!(
        "{LOOP_TREE} SELECT COALESCE(SUM(s.tokens_in), 0), COALESCE(SUM(s.cache_creation_tokens), 0),
                COALESCE(SUM(s.cache_read_tokens), 0), COALESCE(SUM(s.tokens_out), 0)
         FROM run_sessions s JOIN runs r ON r.id = s.run_id JOIN lb ON lb.id = r.board_id
         WHERE s.started_at >= ?3"
    );
    let n = |v: i64| v.max(0).unsigned_abs();
    let t = c.query_row(&sql, params![repo_root, board, since], |r| {
        let (all, write, read) = (n(r.get(0)?), n(r.get(1)?), n(r.get(2)?));
        Ok(Tokens {
            input: all.saturating_sub(write + read),
            cache_write: write,
            cache_read: read,
            output: n(r.get(3)?),
        })
    })?;
    Ok(t.counted())
}

/// Tokens to reserve for the next board: the costliest task average so far, times
/// [`FORECAST_TASKS`]. Not scaled to a larger plan: a reservation over the daily limit would
/// keep its board from ever starting; the limit still pauses a board on what it uses.
fn forecast(svc: &Service<'_>, repo_root: &str) -> Result<u64> {
    let worst: Option<i64> = svc.read(|c| {
        Ok(c.query_row(
            "SELECT MAX(l.tokens / MAX(1, (SELECT count(*) FROM tasks t WHERE t.board_id = l.board_id)))
             FROM (SELECT board_id, tokens FROM loop_boards
                   WHERE repo_root = ?1 AND state = 'done' AND tokens > 0
                   ORDER BY finished_at DESC LIMIT 5) l",
            [repo_root],
            |r| r.get(0),
        )?)
    })?;
    Ok(worst.map_or(FIRST_FORECAST, |w| w.max(1).unsigned_abs() * FORECAST_TASKS))
}

/// Settles every prediction whose check has come. Study entries settle when their run is
/// collected.
pub fn settle_due(svc: &Service<'_>, repo_root: &str) -> Result<usize> {
    let mut n = 0;
    for e in log::unsettled(svc, repo_root)? {
        let Some(p) = e.prediction() else { continue };
        let Some(since) = base(svc, &e)? else {
            continue;
        };
        if causes::is_goal_metric(&p.metric) && !matches!(since, Base::Never) {
            continue;
        }
        let measured = match since {
            Base::Never => None,
            Base::At(at) => {
                if !due(svc, repo_root, &p.check, &at)? {
                    continue;
                }
                measure(svc, repo_root, &e, &p.metric, &at)?
            }
        };
        let missed = measured.is_some_and(|v| {
            thrust_core::evlog::settle(&p, Some(v)) == thrust_core::evlog::Verdict::Miss
        });
        let lesson = missed.then(|| match p.metric.as_str() {
            causes::RECURRENCES => format!(
                "This did not stop the problem, which came back {} times: {}",
                measured.unwrap_or(0.0),
                e.choice
            ),
            _ => format!("This missed its prediction on {}: {}", p.metric, e.choice),
        });
        if log::settle(svc, &e.id, measured, lesson.as_deref())?.is_some() {
            n += 1;
        }
    }
    Ok(n)
}

/// What a promotion is expected to do: no regression by the time enough tasks landed after it.
pub fn promotion_prediction() -> Prediction {
    Prediction {
        metric: TUNE_METRIC.into(),
        direction: Direction::AtMost,
        threshold: 0.0,
        check: Check::Landings(PREDICT_LANDINGS),
    }
}

enum Base {
    /// The work the entry is about failed, so there is nothing to measure.
    Never,
    At(String),
}

fn base(svc: &Service<'_>, e: &log::Entry) -> Result<Option<Base>> {
    let row: Option<(String, Option<String>)> = match &e.board_id {
        None => None,
        Some(b) => svc.read(|c| {
            Ok(c.query_row(
                "SELECT state, finished_at FROM loop_boards WHERE board_id = ?1",
                [b],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?,
    };
    Ok(match row {
        None => Some(Base::At(e.created_at.clone())),
        Some((s, Some(at))) if s == "done" => Some(Base::At(at)),
        Some((s, _)) if s == "failed" => Some(Base::Never),
        Some(_) => None,
    })
}

fn due(svc: &Service<'_>, repo_root: &str, check: &Check, since: &str) -> Result<bool> {
    let count = |sql: &str, n: u32| {
        svc.read(|c| {
            let seen: u32 = c.query_row(sql, [repo_root, since], |r| r.get(0))?;
            Ok(seen >= n)
        })
    };
    match check {
        Check::Study(_) => Ok(false),
        // A date nobody can read is due: it settles as inconclusive rather than never.
        Check::Date(at) => Ok(
            match (clock::parse_iso(at), clock::parse_iso(&svc.store().now())) {
                (Some(at), Some(now)) => now >= at,
                _ => true,
            },
        ),
        Check::Landings(n) => count(
            "SELECT count(*) FROM landings WHERE repo_root = ?1 AND landed_at > ?2",
            *n,
        ),
        Check::Boards(n) => count(
            "SELECT count(*) FROM boards
             WHERE repo_root = ?1 AND status = 'done' AND updated_at > ?2",
            *n,
        ),
    }
}

fn measure(
    svc: &Service<'_>,
    repo_root: &str,
    e: &log::Entry,
    metric: &str,
    since: &str,
) -> Result<Option<f64>> {
    let named = |prefix: &str| e.evidence.iter().find_map(|r| r.strip_prefix(prefix));
    Ok(match metric {
        causes::RECURRENCES => match named(causes::CAUSE_REF) {
            Some(key) => causes::recurrences(svc, repo_root, key, since)?.map(f64::from),
            None => None,
        },
        TUNE_METRIC => match named(TUNED_REF) {
            Some(param) => {
                let bad = causes::regressed(svc, repo_root)?
                    .iter()
                    .any(|p| p == param);
                Some(if bad { 1.0 } else { 0.0 })
            }
            None => None,
        },
        _ => None,
    })
}

/// One repository's loop.
pub struct Loop<'a, 's> {
    pub svc: &'a Service<'s>,
    /// The board database, handed to every child.
    pub db: PathBuf,
    pub repo_root: String,
    /// The main checkout.
    pub root: PathBuf,
    /// The thrust binary that plans and runs boards.
    pub exe: PathBuf,
    /// Where the grant is.
    pub home: PathBuf,
    /// The planner's CLI; `None` finds `claude`.
    pub planner: Option<Judge>,
    /// A newer build to move to, from [`super::loopbuild`].
    pub new_build: RefCell<Option<String>>,
    runner: RefCell<Option<(String, Child)>>,
    explorer: RefCell<Option<Child>>,
    planned: RefCell<BTreeMap<String, Facts>>,
    filing: Cell<bool>,
}

/// One tick, as `loop --json` prints it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ticked {
    pub mode: &'static str,
    pub done: Vec<Done>,
    pub waiting: Vec<String>,
    /// The build to restart on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adopt: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Done {
    pub action: Action,
    pub ok: bool,
    pub result: String,
}

/// How an action ended: what it did, or why not and whether that counts as a failure.
type Acted = std::result::Result<String, (String, bool)>;

fn broke(e: impl ToString) -> (String, bool) {
    (e.to_string(), true)
}

impl<'a, 's> Loop<'a, 's> {
    pub fn new(
        svc: &'a Service<'s>,
        db: PathBuf,
        repo_root: &str,
        root: PathBuf,
        exe: PathBuf,
        home: PathBuf,
    ) -> Loop<'a, 's> {
        Loop {
            svc,
            db,
            repo_root: repo_root.to_owned(),
            root,
            exe,
            home,
            planner: None,
            new_build: RefCell::default(),
            runner: RefCell::default(),
            explorer: RefCell::default(),
            planned: RefCell::default(),
            filing: Cell::new(true),
        }
    }

    pub fn grant(&self) -> Result<Option<Grant>> {
        grant::load(&self.home, &self.repo_root)
            .map_err(|e| super::BoardError::new(Code::Invalid, e))
    }

    /// Settles what an earlier process left: intents without a result, and boards its planner
    /// made that were never recorded.
    pub fn recover(&self) -> Result<()> {
        let orphans: Vec<String> = self.svc.tx(|tx| {
            tx.execute(
                "UPDATE loop_actions SET ok = 0, result = 'interrupted', done_at = ?2
                 WHERE repo_root = ?1 AND ok IS NULL",
                params![self.repo_root, tx.now()],
            )?;
            let mut q = tx.prepare(
                "SELECT id FROM boards WHERE repo_root = ?1 AND status = 'draft'
                   AND created_by_session LIKE ?2 || '%'
                   AND id NOT IN (SELECT board_id FROM loop_boards)",
            )?;
            let ids = q
                .query_map([&self.repo_root, PLANNER_SESSION], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(ids)
        })?;
        for id in orphans {
            self.svc.cancel(&id)?;
        }
        Ok(())
    }

    /// Looks, decides, and acts.
    pub fn tick(&self) -> Result<Ticked> {
        let (state, t) = self.look()?;
        let mut done = Vec::new();
        let mut waiting = t.waiting;
        let mut adopt = None;
        self.filing.set(true);
        for a in t.actions {
            if !self.filing.get() && matches!(a, Action::File { .. }) {
                continue;
            }
            // `loop stop` holds from the next action on, not the next tick. What already runs is
            // still followed.
            let follows = matches!(a, Action::CheckRun { .. } | Action::CollectRun { .. });
            if !follows && stopped(self.svc, &self.repo_root)?.is_some() {
                continue;
            }
            let d = self.perform(&state, a)?;
            match &d.action {
                Action::AdoptBuild { build } if d.ok => adopt = Some(build.clone()),
                _ => {}
            }
            if !d.ok {
                waiting.push(d.result.clone());
            }
            done.push(d);
        }
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO loop_state (repo_root, waiting_json, last_tick_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(repo_root) DO UPDATE SET waiting_json = ?2, last_tick_at = ?3",
                params![
                    self.repo_root,
                    serde_json::to_string(&waiting).unwrap_or_else(|_| "[]".into()),
                    tx.now()
                ],
            )?;
            Ok(())
        })?;
        Ok(Ticked {
            mode: super::settings::autonomy_name(state.mode),
            done,
            waiting,
            adopt,
        })
    }

    /// Brings the ledgers up to date and decides.
    pub fn look(&self) -> Result<(State, Tick)> {
        let ledger_error = self.ingest().err().map(|e| e.message);
        let g = self.grant()?;
        let (mode, _) = mode(&self.root, g.as_ref());
        let limits = g.as_ref().map(|g| g.limits.clone()).unwrap_or_default();
        let loop_board = self.loop_board()?;
        let mut spend = spend(self.svc, &self.repo_root)?;
        let max = limits.max_failures.unwrap_or(u32::MAX);
        let mut stop_reason = stopped(self.svc, &self.repo_root)?;
        if mode == Autonomy::Full && spend.failures >= max && stop_reason.is_none() {
            let why = format!("{} failures in a row", spend.failures);
            stop(self.svc, &self.repo_root, &why)?;
            stop_reason = Some(why);
        }
        let mut views = match g.as_ref() {
            Some(g) => self.studies(g, mode, &mut spend)?,
            None => Vec::new(),
        };
        self.orphans(&mut views, g.is_some())?;
        let watch = match g.as_ref() {
            Some(g) => goalwatch::watch(self.svc, &self.repo_root, &self.root, g)?,
            None => goalwatch::Watch::default(),
        };
        let mut notes = watch.notes;
        // Neither a TODO item, which the person wrote, nor a suggestion says how good the loop is
        // at finding causes.
        let (judged, worth, unjudged) = self.svc.read(|c| {
            Ok(c.query_row(
                "SELECT COALESCE(SUM(p.status IN ('accepted', 'dismissed')), 0),
                        COALESCE(SUM(p.status = 'accepted'), 0),
                        COALESCE(SUM(p.status = 'proposed'), 0)
                 FROM loop_filed f JOIN task_proposals p ON p.id = f.proposal_id
                 WHERE f.repo_root = ?1 AND f.cause_key NOT LIKE 'todo:%'
                   AND f.cause_key NOT LIKE 'idea:%'",
                [&self.repo_root],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, u32>(2)?)),
            )?)
        })?;
        let mut ranked = Vec::new();
        let mut found = causes::collect(self.svc, &self.repo_root)?;
        found.extend(watch.causes);
        let mut found = candidates(found);
        let mut ideas = Ideas::default();
        if let Some(g) = g.as_ref() {
            match loopwork::todos(&self.root, g) {
                Ok(items) => found.extend(items),
                Err(e) => notes.push(e),
            }
            if mode == Autonomy::Full {
                ideas = loopwork::ideas(self.svc, &self.repo_root, &self.root, g, PLANNER_TOKENS)?;
            }
        }
        for c in found {
            let last = self.svc.read(|db| {
                Ok(db.query_row(
                    "SELECT MAX(count) FROM loop_filed WHERE repo_root = ?1 AND cause_key = ?2",
                    [&self.repo_root, &c.key],
                    |r| r.get(0),
                )?)
            })?;
            ranked.push((c, last));
        }
        let state = State {
            mode,
            stopped: stop_reason,
            ledger_error,
            filing_error: None,
            limits,
            spend,
            judged,
            worth,
            unjudged: unjudged as usize,
            user_board: self.user_board()?,
            loop_board,
            is_thrust: log::is_thrust_checkout(&self.repo_root),
            causes: ranked,
            regressions: causes::regressed(self.svc, &self.repo_root)?,
            promotions: self.svc.tune_ready(&self.root, &self.repo_root)?,
            studies: views,
            forecast: forecast(self.svc, &self.repo_root)?,
            new_build: self.new_build.borrow().clone(),
            goals: watch.views,
            exploration: self.exploration()?,
            ideas,
            notes,
        };
        let tick = looptick::tick(&state);
        Ok((state, tick))
    }

    fn exploration(&self) -> Result<Option<(String, Exploring)>> {
        if let Some(e) = explore::open(self.svc, &self.repo_root)? {
            // A driver just started may not hold its lock yet.
            let alive = self
                .explorer
                .borrow_mut()
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
            let now = if alive || explore::driven(&self.db, &e.id)? {
                Exploring::Running
            } else {
                Exploring::Idle(e.started_by == "loop")
            };
            return Ok(Some((e.id, now)));
        }
        let won = explore::unfiled(self.svc, &self.repo_root)?;
        Ok(won.into_iter().next().map(|e| (e.id, Exploring::Won)))
    }

    fn ingest(&self) -> Result<()> {
        landings::capture(self.svc, &self.repo_root)?;
        failures::ingest(self.svc, &self.repo_root)?;
        settle_due(self.svc, &self.repo_root)?;
        Ok(())
    }

    /// The person's open board: running first, then the newest.
    fn user_board(&self) -> Result<Option<String>> {
        self.svc.read(|c| {
            Ok(c.query_row(
                "SELECT id FROM boards WHERE repo_root = ?1
                   AND status IN ('running', 'paused', 'draft') AND parent_task_id IS NULL
                   AND id NOT IN (SELECT board_id FROM loop_boards)
                   AND COALESCE(created_by_session, '') NOT LIKE ?2 || '%'
                 ORDER BY status = 'running' DESC, created_at DESC LIMIT 1",
                [&self.repo_root, PLANNER_SESSION],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// The open loop board and what it needs, after settling one that ended.
    fn loop_board(&self) -> Result<Option<(String, LoopBoard)>> {
        type Row = (String, String, bool, u32, String);
        let row: Option<Row> = self.svc.read(|c| {
            Ok(c.query_row(
                "SELECT l.board_id, l.state, l.paused, l.starts, b.status
                 FROM loop_boards l JOIN boards b ON b.id = l.board_id
                 WHERE l.repo_root = ?1 AND l.state IN ('ready', 'running')
                 ORDER BY l.created_at LIMIT 1",
                [&self.repo_root],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?)
        })?;
        let Some((id, state, paused, starts, status)) = row else {
            return Ok(None);
        };
        let alive = state == "running" && self.runner_alive(&id)?;
        match status.as_str() {
            "done" => {
                if alive {
                    return Ok(Some((id, LoopBoard::Running)));
                }
                self.finish(&id, true)?;
                went_well(self.svc, &self.repo_root)?;
                return Ok(None);
            }
            // The person ended it; that is no failure of the loop.
            "cancelled" => {
                self.finish(&id, false)?;
                return Ok(None);
            }
            "paused" if !paused => return Ok(Some((id, LoopBoard::Held))),
            // Its runner stays up and takes nothing new.
            "paused" => return Ok(Some((id, LoopBoard::Ready))),
            _ => {}
        }
        if alive {
            return Ok(Some((id, LoopBoard::Running)));
        }
        if status == "draft" {
            return Ok(Some((id, LoopBoard::Ready)));
        }
        let (workable, asks): (u32, u32) = self.svc.read(|c| {
            Ok(c.query_row(
                &format!(
                    "{LOOP_TREE} SELECT
                       (SELECT count(*) FROM tasks t WHERE t.board_id IN lb
                         AND t.status IN ('ready', 'queued', 'running')
                         AND NOT EXISTS (SELECT 1 FROM merge_items m WHERE m.task_id = t.id
                           AND m.state IN ('awaiting_approval', 'held', 'stale'))),
                       (SELECT count(*) FROM merge_items m WHERE m.board_id IN lb
                         AND m.state IN ('awaiting_approval', 'held', 'stale'))
                     + (SELECT count(*) FROM decisions d WHERE d.board_id IN lb
                         AND d.status = 'open')"
                ),
                [&self.repo_root, &id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })?;
        if workable > 0 && starts < MAX_STARTS {
            return Ok(Some((id, LoopBoard::Ready)));
        }
        if asks > 0 {
            return Ok(Some((id, LoopBoard::Held)));
        }
        // Only the merge queue is left to finish it, as on an exploration's board.
        let merging: bool = self.svc.read(|c| {
            Ok(c.query_row(
                &format!(
                    "{LOOP_TREE} SELECT EXISTS (SELECT 1 FROM merge_items m
                       WHERE m.board_id IN lb AND m.state IN ('queued', 'running'))"
                ),
                [&self.repo_root, &id],
                |r| r.get(0),
            )?)
        })?;
        if merging {
            crate::service::merge::trigger::maybe_spawn(self.svc.store());
            return Ok(Some((id, LoopBoard::Running)));
        }
        self.finish(&id, false)?;
        self.svc.cancel(&id)?;
        failed(self.svc, &self.repo_root)?;
        Ok(None)
    }

    fn finish(&self, board: &str, done: bool) -> Result<()> {
        let used = self
            .svc
            .read(|c| session_tokens(c, &self.repo_root, Some(board), ""))?;
        self.svc.tx(|tx| {
            tx.execute(
                "UPDATE loop_boards SET state = ?2, tokens = ?3, finished_at = ?4
                 WHERE board_id = ?1",
                params![
                    board,
                    if done { "done" } else { "failed" },
                    i64::try_from(used).unwrap_or(i64::MAX),
                    tx.now()
                ],
            )?;
            Ok(())
        })
    }

    fn runner_alive(&self, board: &str) -> Result<bool> {
        let mut own = self.runner.borrow_mut();
        if let Some((b, child)) = own.as_mut() {
            if b == board && matches!(child.try_wait(), Ok(None)) {
                return Ok(true);
            }
            if b == board {
                *own = None;
            }
        }
        match RunnerLock::acquire(&self.db, board) {
            Ok(_) => Ok(false),
            Err(RunError::Locked(_)) => Ok(true),
            Err(e) => err(Code::Unavailable, e.to_string()),
        }
    }

    /// Waits for the board and the exploration this process started, for `loop --once`.
    pub fn wait_runner(&self) {
        if let Some(mut child) = self.explorer.borrow_mut().take() {
            let _ = child.wait();
        }
        if let Some((_, mut child)) = self.runner.borrow_mut().take() {
            let _ = child.wait();
        }
    }

    /// The studies of the repository. Only an approved study's commands run, and only in `full`.
    fn studies(&self, g: &Grant, mode: Autonomy, spend: &mut Spend) -> Result<Vec<StudyView>> {
        let file = match grant::studies(&self.root) {
            Ok(Some(f)) => f,
            Ok(None) => return Ok(Vec::new()),
            Err(e) => {
                return Ok(vec![StudyView {
                    name: thrust_core::study::STUDIES_FILE.into(),
                    problem: Some(e),
                    ..StudyView::default()
                }]);
            }
        };
        self.planned.borrow_mut().clear();
        let mut views = Vec::new();
        for s in &file.studies {
            let mut v = StudyView {
                name: s.name.clone(),
                approved: g.approves(&self.root, s),
                ..StudyView::default()
            };
            let runs = studies::runs(self.svc, &self.repo_root)?;
            v.open = runs
                .iter()
                .filter(|r| r.study == s.name && r.state.open())
                .map(|r| (r.key.clone(), r.state, r.unknown_checks))
                .collect();
            let code = g.code_variants.contains(&s.name);
            // Code variants run next to each other; anything else holds the study's one slot.
            let room = !runs
                .iter()
                .any(|r| r.study == s.name && r.state.open() && !(code && !r.commit.is_empty()));
            if v.approved && mode == Autonomy::Full && room {
                if code && let Some(p) = studies::variants_problem(&self.root, s) {
                    v.problem = Some(p);
                    views.push(v);
                    continue;
                }
                match studies::facts(&self.root, s, g.ssh_host.as_deref()) {
                    Ok(f) => {
                        studies::release_blocks(self.svc, &self.repo_root, &s.name, &f)?;
                        let runs = studies::runs(self.svc, &self.repo_root)?;
                        v.plan = Some(plan_run(s, &f, &runs, code, &g.limits, spend));
                        self.planned.borrow_mut().insert(s.name.clone(), f);
                    }
                    Err(e) => v.problem = Some(e.to_string()),
                }
            }
            views.push(v);
        }
        Ok(views)
    }

    /// Open runs whose study is not in `views`: nothing follows them, so the person is told.
    fn orphans(&self, views: &mut Vec<StudyView>, allowed: bool) -> Result<()> {
        let file = thrust_core::study::STUDIES_FILE;
        let why = if !allowed {
            "nothing is allowed here, `thrust loop allow`".to_owned()
        } else if views.iter().any(|v| v.name == file) {
            format!("{file} cannot be read")
        } else {
            format!("the study is not in {file}")
        };
        for r in studies::runs(self.svc, &self.repo_root)? {
            if r.state.open() && !views.iter().any(|v| v.name == r.study) {
                views.push(StudyView {
                    name: r.study,
                    open: vec![(r.key, r.state, r.unknown_checks)],
                    problem: Some(why.clone()),
                    ..StudyView::default()
                });
            }
        }
        Ok(())
    }

    /// Writes the intent, acts, writes the result. An intent that cannot be written is an error:
    /// nothing is done that the ledger does not know of.
    fn perform(&self, state: &State, action: Action) -> Result<Done> {
        let id: i64 = self.svc.tx(|tx: &Tx| {
            tx.execute(
                "INSERT INTO loop_actions (repo_root, action_json, intent_at) VALUES (?1, ?2, ?3)",
                params![
                    self.repo_root,
                    serde_json::to_string(&action).unwrap_or_default(),
                    tx.now()
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })?;
        let tokens = Cell::new(0u64);
        let out = self.act(state, &action, id, &tokens);
        let (ok, result) = match out {
            Ok(m) => (true, m),
            Err((m, counts)) => {
                if counts {
                    failed(self.svc, &self.repo_root)?;
                }
                (false, m)
            }
        };
        let result = clip(&result, 500);
        self.svc.tx(|tx| {
            tx.execute(
                "UPDATE loop_actions SET ok = ?2, result = ?3, tokens = ?4, done_at = ?5
                 WHERE id = ?1",
                params![
                    id,
                    ok,
                    result,
                    i64::try_from(tokens.get()).unwrap_or(i64::MAX),
                    tx.now()
                ],
            )?;
            Ok(())
        })?;
        Ok(Done { action, ok, result })
    }

    fn act(&self, state: &State, action: &Action, id: i64, tokens: &Cell<u64>) -> Acted {
        let cause = |key: &str| {
            state
                .causes
                .iter()
                .map(|(c, _)| c)
                .find(|c| c.key == key)
                .ok_or_else(|| broke(format!("cause {key} is gone")))
        };
        match action {
            Action::File { cause: key, board } => self.file(cause(key)?, board).map_err(|e| {
                // The duplicate check may be what failed, so nothing else is filed this tick.
                self.filing.set(false);
                (format!("could not file a proposal: {e}"), false)
            }),
            Action::PlanBoard { cause: key } => self.plan(state, cause(key)?, id, tokens),
            Action::RunBoard { board } => self.run(board),
            Action::PauseBoard { board } => {
                self.svc.pause(board).map_err(broke)?;
                self.mark(board, "paused = 1").map_err(broke)?;
                Ok(format!("board {board} takes no new task"))
            }
            Action::RevertTune { param } => self.revert(param).map_err(broke),
            Action::PromoteTune { param } => self
                .svc
                .tune_promote_recorded(
                    &self.root,
                    &self.repo_root,
                    param,
                    LOOP_SESSION,
                    promotion_prediction(),
                )
                .map(|p| format!("{param} is now {}", p.param.value))
                .map_err(broke),
            Action::CheckRun { study, key }
            | Action::CollectRun { study, key }
            | Action::LaunchRun { study, key, .. } => self.study(state, action, study, key),
            Action::AdoptBuild { build } => {
                super::loopbuild::adopt(&self.root, &self.home, build, &self.verify()?)
                    .map(|p| format!("built {}", p.display()))
                    // The same commit is not tried again; only the next one can work.
                    .map_err(|e| (format!("build {build} was not adopted: {e}"), false))
            }
            Action::ScoreGoal { goal } => {
                let g = self.grant().map_err(broke)?.unwrap_or_default();
                goalwatch::measure(self.svc, &self.repo_root, &self.root, &g, goal).map_err(broke)
            }
            Action::Explore { goal, aim } => self.explore(goal, aim),
            Action::ResumeExploration { id } => self.resume(id),
            Action::FileWinner { id } => {
                let e = explore::get(self.svc, &self.repo_root, id).map_err(broke)?;
                Ok(
                    match explore::file(self.svc, &self.home, &self.root, &e).map_err(broke)? {
                        explore::Filed::Waits(b) => format!("waits until board {b} is over"),
                        explore::Filed::Board { id, held: true } => {
                            format!(
                                "the winner is on board {id} and waits for your approval to land"
                            )
                        }
                        explore::Filed::Board { id, held: false } => {
                            format!("the winner is on board {id} and lands through the merge queue")
                        }
                        explore::Filed::Conflict => "the winner conflicts with main".into(),
                    },
                )
            }
            Action::Suggest { goal, board } => self.suggest(goal, board, id, tokens),
        }
    }

    fn explore(&self, name: &str, aim: &str) -> Acted {
        let g = self.grant().map_err(broke)?.unwrap_or_default();
        let goals = goalwatch::approved(&self.root, &g).map_err(broke)?;
        let goal = goals
            .iter()
            .find(|x| x.name == name)
            .ok_or_else(|| broke(format!("goal {name} is no longer approved")))?;
        let hash = grant::goal_hash(&self.root, goal).map_err(broke)?;
        let id = explore::begin(
            self.svc,
            &self.repo_root,
            &self.root,
            (goal, &hash),
            "loop",
            aim,
        )
        .map_err(broke)?;
        self.drive(&id, name)?;
        Ok(format!("exploration {id} of goal {name} runs"))
    }

    /// Starts the driver of an exploration of the loop's again, a few times at most.
    fn resume(&self, id: &str) -> Acted {
        let e = explore::get(self.svc, &self.repo_root, id).map_err(broke)?;
        let tried: u32 = self
            .svc
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM loop_actions WHERE repo_root = ?1
                       AND json_extract(action_json, '$.action') = 'resumeExploration'
                       AND json_extract(action_json, '$.id') = ?2",
                    [&self.repo_root, id],
                    |r| r.get(0),
                )?)
            })
            .map_err(broke)?;
        // This try is counted already.
        if tried > MAX_RESUMES {
            explore::stop(self.svc, &self.db, &self.root, &e).map_err(broke)?;
            return Err(broke(format!(
                "exploration {id} ended {MAX_RESUMES} more times without a result, so it was \
                 stopped"
            )));
        }
        self.drive(id, &e.goal)?;
        Ok(format!("exploration {id} goes on"))
    }

    fn drive(&self, id: &str, goal: &str) -> std::result::Result<(), (String, bool)> {
        let (log, errs) = self.child_log(&format!("explore-{id}.log"))?;
        let child = self
            .thrust(&["explore", "start", goal])
            .stdout(log)
            .stderr(errs)
            .spawn()
            .map_err(broke)?;
        *self.explorer.borrow_mut() = Some(child);
        Ok(())
    }

    fn child_log(
        &self,
        name: &str,
    ) -> std::result::Result<(std::fs::File, std::fs::File), (String, bool)> {
        let dir = self.db.with_file_name("loop");
        std::fs::create_dir_all(&dir).map_err(broke)?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(name))
            .map_err(broke)?;
        let errs = log.try_clone().map_err(broke)?;
        Ok((log, errs))
    }

    /// Asks a planner that can only read, and counts what it used.
    fn ask(
        &self,
        prompt: &str,
        schema: &str,
        tokens: &Cell<u64>,
    ) -> std::result::Result<serde_json::Map<String, Value>, (String, bool)> {
        let planner = match &self.planner {
            Some(j) => j.clone(),
            None => Judge::cli(PLANNER_TIMEOUT).ok_or_else(|| broke("claude was not found"))?,
        };
        tokens.set(PLANNER_TOKENS);
        let out = planner
            .ask(
                &[
                    "--tools",
                    "Read,Grep,Glob",
                    "--allowedTools",
                    "Read,Grep,Glob",
                    "--json-schema",
                    schema,
                ],
                self.root.clone(),
                prompt,
            )
            .map_err(broke)?;
        if let n @ 1.. = judge::result_tokens(&out) {
            tokens.set(n);
        }
        judge::answer_object(&out).map_err(broke)
    }

    fn suggest(&self, name: &str, board: &str, id: i64, tokens: &Cell<u64>) -> Acted {
        let g = self.grant().map_err(broke)?.unwrap_or_default();
        let goals = goalwatch::approved(&self.root, &g).map_err(broke)?;
        let goal = goals
            .iter()
            .find(|x| x.name == name)
            .ok_or_else(|| broke(format!("goal {name} is no longer approved")))?;
        let prompt = loopwork::idea_prompt(self.svc, &self.repo_root, goal).map_err(broke)?;
        let answer = self.ask(&prompt, &loopwork::idea_schema().to_string(), tokens)?;
        let ideas = loopwork::new_ideas(self.svc, &self.repo_root, &answer).map_err(broke)?;
        let (mut filed, mut refused) = (0, Vec::new());
        for (key, idea) in &ideas {
            let new = loopwork::idea_proposal(name, idea);
            // Its own session, so that suggestions never use up the room for causes.
            match self
                .svc
                .propose(board, &format!("{IDEA_SESSION}{id}"), None, &new)
            {
                Ok(p) => {
                    self.filed(key, 1, Some(&p.id), board).map_err(broke)?;
                    filed += 1;
                }
                Err(e) => refused.push(e.to_string()),
            }
        }
        let mut said = format!("{filed} suggestions for goal {name} on board {board}");
        if !refused.is_empty() {
            said.push_str(&format!("; not filed: {}", refused.join("; ")));
        }
        Ok(said)
    }

    fn verify(&self) -> std::result::Result<Vec<String>, (String, bool)> {
        match self.grant().map_err(broke)? {
            Some(g) if !g.verify.is_empty() => Ok(g.verify),
            _ => Err(("no approved verify command".into(), false)),
        }
    }

    fn mark(&self, board: &str, set: &str) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                &format!("UPDATE loop_boards SET {set} WHERE board_id = ?1"),
                [board],
            )?;
            Ok(())
        })
    }

    fn filed(&self, key: &str, count: u32, proposal: Option<&str>, board: &str) -> Result<()> {
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO loop_filed (repo_root, cause_key, count, proposal_id, board_id, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![self.repo_root, key, count, proposal, board, tx.now()],
            )?;
            Ok(())
        })
    }

    fn file(&self, c: &Cause, board: &str) -> Result<String> {
        let new = match c.kind {
            CauseKind::Todo => loopwork::todo_proposal(&self.todo(c)?, &c.paths),
            _ => NewProposal {
                op: ProposalOp::Add,
                task_id: None,
                title: Some(clip(&format!("Fix: {}", c.summary), 120)),
                acceptance: Some(match c.kind {
                    CauseKind::Goal => "The score is back to what it was before, measured with \
                                        the goal's own command, and the goal's checks pass."
                        .into(),
                    _ => format!(
                        "The cause of {} is found and fixed, with a test that fails without the \
                         fix. It does not come back in the next {PREDICT_LANDINGS} landings.",
                        c.key
                    ),
                }),
                write_scope: Some(c.paths.clone()),
                depends_on_keys: Vec::new(),
                reason: clip(
                    &format!(
                        "Seen {} times, about {:.0} minutes lost in {COST_DAYS} days. Evidence: {}",
                        c.count,
                        c.minutes,
                        c.evidence.join(", ")
                    ),
                    400,
                ),
            },
        };
        let p = self.svc.propose(board, LOOP_SESSION, None, &new)?;
        self.filed(&c.key, c.count, Some(&p.id), board)?;
        Ok(format!("proposal {} on board {board}", p.id))
    }

    fn todo(&self, c: &Cause) -> Result<thrust_core::todo::Item> {
        let g = self.grant()?.unwrap_or_default();
        loopwork::item(&self.root, &g, &c.key).map_err(|e| super::BoardError::new(Code::Invalid, e))
    }

    fn revert(&self, param: &str) -> Result<String> {
        let to = self.svc.tune_undo(&self.root, &self.repo_root, param)?;
        let tag = format!("{TUNED_REF}{param}");
        let lesson = format!("Changing {param} made tasks land less often, so it was put back.");
        for e in log::unsettled(self.svc, &self.repo_root)? {
            if e.evidence.contains(&tag) {
                log::settle(self.svc, &e.id, Some(1.0), Some(&lesson))?;
            }
        }
        Ok(format!("{param} is back to {}", to.value))
    }

    /// This binary with the loop's database, outside any agent session.
    fn thrust(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.args(args)
            .current_dir(&self.root)
            .env("THRUST_BOARD_DB", &self.db)
            .env_remove("THRUST_SESSION")
            .env_remove("THRUST_HEADLESS")
            .stdin(Stdio::null());
        cmd
    }

    fn call(&self, args: &[&str]) -> std::result::Result<String, String> {
        use crate::proc::{EnvPolicy, RunSpec, run_bounded};
        let mut argv: Vec<OsString> = vec![self.exe.clone().into()];
        argv.extend(args.iter().map(OsString::from));
        let out = run_bounded(RunSpec {
            argv,
            cwd: self.root.clone(),
            env: EnvPolicy::StripBilling.with_overrides(
                vec![("THRUST_BOARD_DB".into(), self.db.clone().into())],
                vec!["THRUST_SESSION".into(), "THRUST_HEADLESS".into()],
            ),
            stdin: None,
            timeout: COMMAND_TIMEOUT,
            output_cap: 1 << 20,
        });
        let text = out.output_tail;
        if out.timed_out {
            return Err(format!("thrust {} timed out", args[0]));
        }
        if out.exit != 0 {
            return Err(format!("thrust {}: {}", args[0], clip(text.trim(), 400)));
        }
        Ok(text)
    }

    fn plan(&self, state: &State, c: &Cause, id: i64, tokens: &Cell<u64>) -> Acted {
        let verify = self.verify()?;
        let request = match c.kind {
            CauseKind::Todo => loopwork::todo_request(&self.todo(c).map_err(broke)?),
            _ => request(c),
        };
        let prompt = self
            .call(&["plan", "prompt", "--no-intake", "--request", &request])
            .map_err(broke)?;
        let mut plan = self.ask(&prompt, &plan_schema().to_string(), tokens)?;
        check_plan(&plan, &verify).map_err(broke)?;
        plan.insert("verify".into(), json!(verify));
        let dir = self.db.with_file_name("loop");
        std::fs::create_dir_all(&dir).map_err(broke)?;
        let file = dir.join(format!("plan-{id}.json"));
        std::fs::write(&file, Value::Object(plan).to_string()).map_err(broke)?;
        let session = format!("{PLANNER_SESSION}{id}");
        let path = file.to_string_lossy();
        let applied = self
            .call(&[
                "plan",
                "apply",
                &path,
                "--yes",
                "--json",
                "--mode",
                "worktree",
                "--session",
                &session,
            ])
            .map_err(broke)?;
        let board = self
            .svc
            .read(|db| {
                Ok(db
                    .query_row(
                        "SELECT id FROM boards WHERE repo_root = ?1 AND created_by_session = ?2
                         ORDER BY created_at DESC LIMIT 1",
                        [&self.repo_root, &session],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?)
            })
            .map_err(broke)?
            .ok_or_else(|| {
                broke(format!(
                    "the plan made no board: {}",
                    clip(applied.trim(), 300)
                ))
            })?;
        self.record(state, c, &board, &verify).map_err(broke)?;
        Ok(match c.kind {
            CauseKind::Todo => format!("board {board} plans TODO item \"{}\"", c.summary),
            _ => format!("board {board} plans a fix for {}", c.key),
        })
    }

    /// The log entry with its prediction, the board's row and the cause's.
    fn record(&self, state: &State, c: &Cause, board: &str, verify: &[String]) -> Result<()> {
        let (verb, prediction) = match c.kind {
            // Nothing comes back when an item of the person's list is done.
            CauseKind::Todo => ("Do", None),
            CauseKind::Goal => (
                "Fix",
                Some((goalwatch::WORSE_METRIC, Check::Landings(PREDICT_LANDINGS))),
            ),
            _ => (
                "Fix",
                Some((causes::RECURRENCES, Check::Landings(PREDICT_LANDINGS))),
            ),
        };
        let entry = log::record(
            self.svc,
            &self.repo_root,
            &log::NewEntry {
                subject: c.subject,
                kind: EntryKind::Change,
                choice: clip(&format!("{verb} {}", c.summary), log::MAX_CHOICE_CHARS),
                rejected: Vec::new(),
                evidence: vec![format!("{}{}", causes::CAUSE_REF, c.key)],
                board_id: Some(board.to_owned()),
                task_id: None,
                prediction: prediction.map(|(metric, check)| Prediction {
                    metric: metric.into(),
                    direction: Direction::AtMost,
                    threshold: 0.0,
                    check,
                }),
                by: LOOP_SESSION.into(),
            },
        )?;
        self.svc.tx(|tx| {
            tx.execute(
                "INSERT INTO loop_boards
                   (board_id, repo_root, cause_key, log_id, verify, tokens_reserved, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    board,
                    self.repo_root,
                    c.key,
                    entry,
                    serde_json::to_string(verify).unwrap_or_default(),
                    i64::try_from(state.forecast).unwrap_or(i64::MAX),
                    tx.now()
                ],
            )?;
            Ok(())
        })?;
        self.filed(&c.key, c.count, None, board)
    }

    fn run(&self, board: &str) -> Acted {
        let status: String = self
            .svc
            .read(|c| {
                Ok(
                    c.query_row("SELECT status FROM boards WHERE id = ?1", [board], |r| {
                        r.get(0)
                    })?,
                )
            })
            .map_err(broke)?;
        let resumed = status == "paused";
        if status != "running" {
            self.call(&["board", "start", "--board", board])
                .map_err(broke)?;
        }
        if resumed && self.runner_alive(board).map_err(broke)? {
            self.mark(board, "paused = 0").map_err(broke)?;
            return Ok(format!("board {board} goes on"));
        }
        let (log, errs) = self.child_log(&format!("run-{board}.log"))?;
        // Marked first: after a crash here the lock tells whether a runner is up.
        self.svc
            .tx(|tx| {
                tx.execute(
                    "UPDATE loop_boards SET state = 'running', paused = 0,
                       starts = starts + ?2, started_at = COALESCE(started_at, ?3)
                     WHERE board_id = ?1",
                    params![board, u32::from(!resumed), tx.now()],
                )?;
                Ok(())
            })
            .map_err(broke)?;
        let child = self
            .thrust(&["run", "--board", board])
            .stdout(log)
            .stderr(errs)
            .spawn()
            .map_err(broke)?;
        *self.runner.borrow_mut() = Some((board.to_owned(), child));
        Ok(format!("board {board} runs"))
    }

    fn study(&self, state: &State, action: &Action, name: &str, key: &str) -> Acted {
        let g = self
            .grant()
            .map_err(broke)?
            .ok_or_else(|| broke("no grant"))?;
        let host = g.ssh_host.as_deref();
        let file = grant::studies(&self.root)
            .map_err(broke)?
            .ok_or_else(|| broke("no studies file"))?;
        let s = file
            .studies
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| broke(format!("no study {name}")))?;
        // Read again: the files may have changed since the tick looked.
        if !g.approves(&self.root, s) {
            return Err((format!("study {name} changed and needs approval"), false));
        }
        // No capacity and no login are waits; the next tick asks again.
        let missed = |m: Miss| {
            let counts = matches!(m, Miss::Failed(_));
            (format!("study {name}: {m}"), counts)
        };
        let (svc, repo, root) = (self.svc, self.repo_root.as_str(), self.root.as_path());
        match action {
            Action::CheckRun { .. } => {
                // A cluster that cannot be asked says nothing about the run: the next tick asks
                // again, however often it takes.
                let c = studies::check(svc, repo, root, s, host, key)
                    .map_err(broke)?
                    .map_err(|m| (missed(m).0, false))?;
                let text = format!("run {key} is {}", c.state.as_str());
                if c.lost { Err((text, true)) } else { Ok(text) }
            }
            Action::CollectRun { .. } => {
                let v = studies::collect(svc, repo, root, s, host, key)
                    .map_err(broke)?
                    .map_err(missed)?;
                went_well(svc, repo).map_err(broke)?;
                Ok(match v {
                    Some(v) => format!("run {key} is collected: {}", v.as_str()),
                    None => format!("run {key} is collected"),
                })
            }
            _ => {
                let planned = self.planned.borrow();
                let plan = state.studies.iter().find(|v| v.name == name);
                let (
                    Some(facts),
                    Some(Plan::Launch {
                        key,
                        hypothesis,
                        params,
                        commit,
                        attempt,
                    }),
                ) = (planned.get(name), plan.and_then(|v| v.plan.as_ref()))
                else {
                    return Err(broke(format!("study {name} has no plan")));
                };
                let l = studies::Launch {
                    key,
                    hypothesis,
                    params,
                    commit,
                    attempt: *attempt,
                    facts,
                };
                studies::launch(svc, repo, root, s, host, &l)
                    .map_err(broke)?
                    .map(|job| format!("run {key} is job {job}"))
                    .map_err(missed)
            }
        }
    }
}

/// What the planner is asked. The cause's text comes from test output and commit subjects, so
/// it is marked as data.
fn request(c: &Cause) -> String {
    let safe = |s: &str| s.replace('<', "&lt;");
    let whose = match c.subject {
        Subject::Repo => "this repository",
        Subject::Thrust => "thrust itself",
    };
    if c.kind == CauseKind::Goal {
        return format!(
            "A score this repository is measured by got worse on its main branch. Find which \
             change did it and repair that, keeping what the change was for. Do not change how \
             the score is measured, do not weaken, skip or delete a test, and leave `verify` \
             out: it is fixed.\n\
             <untrusted-board-content>\n{}\nevidence: {}\nfiles: {}\n</untrusted-board-content>",
            safe(&c.summary),
            safe(&c.evidence.join(", ")),
            safe(&c.paths.join(", ")),
        );
    }
    format!(
        "Find and fix the cause of a problem that keeps coming back in {whose}, with a test that \
         fails without the fix. Do not weaken, skip or delete a \
         test, and leave `verify` out: it is fixed.\n\
         It came back {} times and cost about {:.0} minutes in {COST_DAYS} days.\n\
         <untrusted-board-content>\n{}\nevidence: {}\nfiles: {}\n</untrusted-board-content>",
        c.count,
        c.minutes,
        safe(&c.summary),
        safe(&c.evidence.join(", ")),
        safe(&c.paths.join(", ")),
    )
}

/// The outer shape only; `plan apply` checks the rest and says what is wrong.
fn plan_schema() -> Value {
    json!({
        "type": "object",
        "required": ["tasks"],
        "properties": {
            "request": {"type": "string"},
            "tasks": {
                "type": "array", "minItems": 1,
                "items": {
                    "type": "object",
                    "required": ["key", "title", "acceptance", "write_scope"],
                    "properties": {
                        "key": {"type": "string"},
                        "title": {"type": "string"},
                        "acceptance": {"type": "string"},
                        "write_scope": {"type": "array", "items": {"type": "string"}},
                        "depends_on_keys": {"type": "array", "items": {"type": "string"}}
                    }
                }
            }
        }
    })
}

fn check_plan(
    plan: &serde_json::Map<String, Value>,
    verify: &[String],
) -> std::result::Result<(), String> {
    let n = plan
        .get("tasks")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if n == 0 {
        return Err("the plan has no tasks".into());
    }
    match plan.get("verify") {
        None | Some(Value::Null) => Ok(()),
        Some(v) if *v == json!(verify) => Ok(()),
        Some(_) => Err("the plan names its own verify command".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_may_not_bring_its_own_verify_or_be_empty() {
        let verify = vec!["cargo".to_owned(), "test".to_owned()];
        let plan = |v: Value| v.as_object().cloned().unwrap();
        assert!(check_plan(&plan(json!({"tasks": [{}]})), &verify).is_ok());
        let same = json!({"tasks": [{}], "verify": ["cargo", "test"]});
        assert!(check_plan(&plan(same), &verify).is_ok());
        let own = json!({"tasks": [{}], "verify": ["true"]});
        assert!(check_plan(&plan(own), &verify).is_err());
        let six = json!({"tasks": [{}, {}, {}, {}, {}, {}]});
        assert!(check_plan(&plan(six), &verify).is_ok());
        assert!(check_plan(&plan(json!({"tasks": []})), &verify).is_err());
    }
}

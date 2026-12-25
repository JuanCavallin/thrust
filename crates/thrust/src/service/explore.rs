//! Explorations (docs/help/loop.md): several variants of one answer to an approved goal, tried a
//! few steps deep and compared by the goal's score. This file holds their rows, what the gate
//! needs of a running step, and how a winner becomes a board; [`drive`] runs them.

use std::path::{Path, PathBuf};

use serde::Serialize;
use thrust_core::explore::{Expect, Next, Step};
use thrust_core::failures::clip;
use thrust_core::goals::{Goal, Land};
use thrust_core::plan::{PlanFile, PlannedTask};
use thrust_core::state::TaskStatus;
use thrust_git::{Git, GitError, worktree};
use thrust_store::rusqlite::{self, OptionalExtension, params};

use super::merge::{self, WORKTREES_DIR, WORKTREES_EXCLUDE, ensure_excluded, git_err, run_ident};
use super::settings::RepoSettings;
use super::{BoardError, BoardMode, Code, Result, Service, Task, err, grant, landings};
use crate::gate::HeldTask;
use crate::runner::{RunError, RunnerLock};

pub mod drive;

/// The log metric of an exploration. Its entry is settled by the exploration itself.
pub const SCORE_METRIC: &str = "goal_score";
/// Loop boards that hold an exploration's winner carry this and the goal's name as their cause.
pub const GOAL_CAUSE: &str = "goal:";
/// Every variant's last commit stays under this and `<exploration>/<variant>`.
pub const ATTEMPTS: &str = "refs/thrust/attempts";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exploration {
    pub id: String,
    #[serde(skip)]
    pub repo_root: String,
    pub goal: String,
    #[serde(skip)]
    pub goal_hash: String,
    /// The goal as it was approved when the exploration started.
    #[serde(skip)]
    pub spec: Goal,
    pub aim: String,
    pub start_commit: String,
    pub started_by: String,
    /// `running`, `won` (a confirmed winner without a board yet), `filed`, `none` or `stopped`.
    pub state: String,
    pub base: Vec<f64>,
    pub stop_asked: bool,
    pub log_id: Option<String>,
    pub best_variant: Option<u32>,
    pub best_step: Option<u32>,
    pub best_score: Option<f64>,
    pub confirmed: Option<bool>,
    pub result: Option<String>,
    pub board_id: Option<String>,
    /// The planner's calls and the steps that were started over.
    pub planner_tokens: u64,
    pub created_at: String,
    pub finished_at: Option<String>,
    /// Everything spent so far, the planner's part included.
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Variant {
    pub variant: u32,
    pub route: String,
    #[serde(skip)]
    pub first_plan: String,
    pub state: String,
    pub why: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRow {
    pub variant: u32,
    pub step: u32,
    #[serde(skip)]
    pub session: String,
    pub route: String,
    pub plan: String,
    pub expect: Option<Expect>,
    /// `running` (its worker), `worked` (committed, to be scored), `done` or `broken`.
    pub state: String,
    pub commit: Option<String>,
    pub score: Option<f64>,
    pub met: Option<bool>,
    pub note: String,
    #[serde(skip)]
    pub next: Option<Next>,
    pub tokens: u64,
    pub minutes: f64,
    pub why: Option<String>,
    #[serde(skip)]
    pub worktree: String,
}

impl StepRow {
    pub fn finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "broken")
    }

    fn pure(&self) -> Step {
        Step {
            step: self.step,
            score: self.score,
            met: self.met,
        }
    }
}

const COLUMNS: &str = "id, repo_root, goal, goal_hash, goal_json, aim, start_commit, started_by,
    state, base_json, stop_asked, log_id, best_variant, best_step, best_score, confirmed, result,
    board_id, (SELECT COALESCE(SUM(p.tokens), 0) FROM explore_spend p
      WHERE p.exploration_id = explorations.id), created_at, finished_at,
    (SELECT COALESCE(SUM(s.tokens), 0) FROM explore_steps s
      WHERE s.exploration_id = explorations.id)";

fn json_column<T: serde::de::DeserializeOwned>(
    r: &rusqlite::Row<'_>,
    i: usize,
) -> rusqlite::Result<Option<T>> {
    let Some(text) = r.get::<_, Option<String>>(i)? else {
        return Ok(None);
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn count(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<u64> {
    Ok(u64::try_from(r.get::<_, i64>(i)?).unwrap_or(0))
}

fn exploration(r: &rusqlite::Row<'_>) -> rusqlite::Result<Exploration> {
    let planner_tokens = count(r, 18)?;
    Ok(Exploration {
        id: r.get(0)?,
        repo_root: r.get(1)?,
        goal: r.get(2)?,
        goal_hash: r.get(3)?,
        spec: json_column(r, 4)?.ok_or(rusqlite::Error::InvalidQuery)?,
        aim: r.get(5)?,
        start_commit: r.get(6)?,
        started_by: r.get(7)?,
        state: r.get(8)?,
        base: json_column(r, 9)?.unwrap_or_default(),
        stop_asked: r.get(10)?,
        log_id: r.get(11)?,
        best_variant: r.get(12)?,
        best_step: r.get(13)?,
        best_score: r.get(14)?,
        confirmed: r.get(15)?,
        result: r.get(16)?,
        board_id: r.get(17)?,
        planner_tokens,
        created_at: r.get(19)?,
        finished_at: r.get(20)?,
        tokens: planner_tokens.saturating_add(count(r, 21)?),
    })
}

/// The exploration `id` names: the whole id or a prefix only one has.
pub fn get(svc: &Service<'_>, repo_root: &str, id: &str) -> Result<Exploration> {
    let found = list_where(
        svc,
        "repo_root = ?1 AND substr(id, 1, length(?2)) = ?2",
        &[&repo_root, &id],
        2,
    )?;
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => err(Code::NotFound, format!("no exploration {id}")),
        _ => err(Code::Invalid, format!("{id} names several explorations")),
    }
}

/// The newest explorations of a repository first.
pub fn list(svc: &Service<'_>, repo_root: &str, max: u32) -> Result<Vec<Exploration>> {
    list_where(svc, "repo_root = ?1", &[&repo_root], max)
}

/// The one exploration of the repository that is still running, if any.
pub fn open(svc: &Service<'_>, repo_root: &str) -> Result<Option<Exploration>> {
    let mut v = list_where(
        svc,
        "repo_root = ?1 AND state = 'running'",
        &[&repo_root],
        1,
    )?;
    Ok(v.pop())
}

/// Confirmed winners that wait for a board, oldest last.
pub fn unfiled(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Exploration>> {
    list_where(svc, "repo_root = ?1 AND state = 'won'", &[&repo_root], 20)
}

fn list_where(
    svc: &Service<'_>,
    cond: &str,
    args: &[&dyn rusqlite::ToSql],
    max: u32,
) -> Result<Vec<Exploration>> {
    svc.read(|c| {
        let mut st = c.prepare(&format!(
            "SELECT {COLUMNS} FROM explorations WHERE {cond}
             ORDER BY created_at DESC, rowid DESC LIMIT {max}"
        ))?;
        let rows = st.query_map(args, exploration)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

pub fn variants(svc: &Service<'_>, id: &str) -> Result<Vec<Variant>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT variant, route, first_plan, state, why FROM explore_variants
             WHERE exploration_id = ?1 ORDER BY variant",
        )?;
        let rows = st.query_map([id], |r| {
            Ok(Variant {
                variant: r.get(0)?,
                route: r.get(1)?,
                first_plan: r.get(2)?,
                state: r.get(3)?,
                why: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

pub fn steps(svc: &Service<'_>, id: &str) -> Result<Vec<StepRow>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT variant, step, session_id, route, plan, expect_json, state, commit_sha, score,
                    met, note, next_json, tokens, minutes, why, worktree
             FROM explore_steps WHERE exploration_id = ?1 ORDER BY variant, step",
        )?;
        let rows = st.query_map([id], |r| {
            Ok(StepRow {
                variant: r.get(0)?,
                step: r.get(1)?,
                session: r.get(2)?,
                route: r.get(3)?,
                plan: r.get(4)?,
                expect: json_column(r, 5)?,
                state: r.get(6)?,
                commit: r.get(7)?,
                score: r.get(8)?,
                met: r.get(9)?,
                note: r.get(10)?,
                next: json_column(r, 11)?,
                tokens: count(r, 12)?,
                minutes: r.get(13)?,
                why: r.get(14)?,
                worktree: r.get(15)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}

// ---- what the gate needs -----------------------------------------------------------------------

/// What the headless gate holds an exploration's worker to.
pub struct GateStep {
    pub held: HeldTask,
    /// The files that decide the score; no variant writes them.
    pub sealed: Vec<String>,
    /// Commands the worker may run besides the safe ones.
    pub checks: Vec<Vec<String>>,
}

/// The running step whose worker is `session`, as the gate sees a held task. It has no board: the
/// goal's paths are its scope and its own worktree is where it may write.
pub fn gate_step(svc: &Service<'_>, session: &str) -> Result<Option<GateStep>> {
    let row = svc.read(|c| {
        Ok(c.query_row(
            "SELECT e.repo_root, e.goal_json, e.id, s.variant, s.step, s.worktree
             FROM explore_steps s JOIN explorations e ON e.id = s.exploration_id
             WHERE s.session_id = ?1 AND s.state = 'running' AND e.state = 'running'",
            [session],
            |r| {
                let goal: Goal = json_column(r, 1)?.ok_or(rusqlite::Error::InvalidQuery)?;
                Ok((
                    r.get::<_, String>(0)?,
                    goal,
                    r.get::<_, String>(2)?,
                    r.get::<_, u32>(3)?,
                    r.get::<_, u32>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?)
    })?;
    Ok(row.map(|(repo_key, goal, id, variant, step, wt)| GateStep {
        held: HeldTask {
            task: step_task(&goal, &id, variant, step, session, &wt),
            repo_key,
        },
        checks: vec![goal.verify.clone()],
        sealed: goal.files,
    }))
}

/// The stand-in task of a step, for the parts of the runner and the gate that take one.
fn step_task(goal: &Goal, id: &str, variant: u32, step: u32, session: &str, wt: &str) -> Task {
    Task {
        created_by: thrust_core::executor::Executor::Claude,
        executor: thrust_core::executor::Executor::Claude,
        running_with: None,
        display_status: None,
        id: format!("{id}-v{variant}-s{step}"),
        board_id: id.to_owned(),
        key: format!("v{variant}-s{step}"),
        title: goal.want.clone(),
        acceptance: String::new(),
        write_scope: goal.paths.clone(),
        depends_on: Vec::new(),
        status: TaskStatus::Running,
        reason: None,
        claimed_by: Some(session.to_owned()),
        agent_label: None,
        lease_expires_at: None,
        note: None,
        plan: None,
        review_worktree: Some(wt.to_owned()),
        review_branch: None,
        review_head: None,
        created_at: String::new(),
        updated_at: String::new(),
        claim_token: None,
    }
}

// ---- starting and stopping ---------------------------------------------------------------------

/// The approved goal `name` of the main checkout and its hash. A goal the person has not approved
/// as it stands now, or one without a score, cannot be explored.
pub fn approved_goal(
    home: &Path,
    repo_root: &str,
    root: &Path,
    name: &str,
) -> Result<(Goal, String)> {
    let bad = |m: String| BoardError::new(Code::Invalid, m);
    let file = grant::goals(root).map_err(bad)?;
    let Some(goal) = file.and_then(|f| f.goals.into_iter().find(|g| g.name == name)) else {
        return err(
            Code::NotFound,
            format!("no goal {name} in {}", thrust_core::goals::GOALS_FILE),
        );
    };
    let granted = grant::load(home, repo_root).map_err(bad)?;
    if !granted.is_some_and(|g| g.approves_goal(root, &goal)) {
        return err(
            Code::Forbidden,
            format!(
                "goal {name} is not approved as it stands now: run `thrust loop allow --goal \
                 {name}` in your own terminal"
            ),
        );
    }
    if goal.score.is_none() {
        return err(
            Code::Invalid,
            format!("goal {name} has no score, so its variants cannot be compared"),
        );
    }
    let hash = grant::goal_hash(root, &goal).map_err(bad)?;
    Ok((goal, hash))
}

/// Records a new exploration that starts from the tip of main. Only one is open at a time.
pub fn begin(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    (goal, hash): (&Goal, &str),
    by: &str,
    aim: &str,
) -> Result<String> {
    let Some(start) = landings::main_tip(&Git::new(root))? else {
        return err(Code::Unavailable, "the repository has no main branch");
    };
    let id = format!("x_{}", uuid::Uuid::new_v4().simple());
    let spec =
        serde_json::to_string(goal).map_err(|e| BoardError::new(Code::Invalid, e.to_string()))?;
    svc.tx(|tx| {
        let open: Option<String> = tx
            .query_row(
                "SELECT id FROM explorations WHERE repo_root = ?1 AND state = 'running'",
                [repo_root],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(open) = open {
            return err(Code::Conflict, format!("exploration {open} is still open"));
        }
        tx.execute(
            "INSERT INTO explorations
               (id, repo_root, goal, goal_hash, goal_json, aim, start_commit, started_by, state,
                created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'running', ?9)",
            params![
                id,
                repo_root,
                goal.name,
                hash,
                spec,
                aim,
                start,
                by,
                tx.now()
            ],
        )?;
        Ok(())
    })?;
    Ok(id)
}

/// Whether a process is driving `id` now.
pub fn driven(db: &Path, id: &str) -> Result<bool> {
    match RunnerLock::acquire(db, id) {
        Ok(_) => Ok(false),
        Err(RunError::Locked(_)) => Ok(true),
        Err(e) => err(Code::Unavailable, e.to_string()),
    }
}

/// Asks an exploration to stop. Its driver ends the workers; without one it ends here. What was
/// tried stays recorded.
pub fn stop(svc: &Service<'_>, db: &Path, root: &Path, e: &Exploration) -> Result<bool> {
    if e.state != "running" {
        return err(
            Code::Invalid,
            format!("exploration {} is over ({})", e.id, e.state),
        );
    }
    svc.tx(|tx| {
        tx.execute(
            "UPDATE explorations SET stop_asked = 1 WHERE id = ?1 AND state = 'running'",
            [&e.id],
        )?;
        Ok(())
    })?;
    let _lock = match RunnerLock::acquire(db, &e.id) {
        Ok(l) => l,
        Err(RunError::Locked(_)) => return Ok(false),
        Err(e) => return err(Code::Unavailable, e.to_string()),
    };
    finish(svc, &e.id, &Outcome::stopped("stopped by the person"))?;
    remove_worktrees(svc, root, &e.id);
    Ok(true)
}

/// How an exploration ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub state: &'static str,
    pub why: String,
    pub best: Option<(u32, u32, f64)>,
    pub confirmed: Option<bool>,
    /// What the log entry is judged on; nothing leaves it undecided.
    pub observed: Option<f64>,
}

impl Outcome {
    fn stopped(why: impl Into<String>) -> Outcome {
        Outcome {
            state: "stopped",
            why: why.into(),
            best: None,
            confirmed: None,
            observed: None,
        }
    }

    fn none(why: impl Into<String>, observed: Option<f64>) -> Outcome {
        Outcome {
            state: "none",
            observed,
            ..Outcome::stopped(why)
        }
    }
}

fn finish(svc: &Service<'_>, id: &str, o: &Outcome) -> Result<()> {
    let log_id: Option<Option<String>> = svc.tx(|tx| {
        let n = tx.execute(
            "UPDATE explorations SET state = ?2, result = ?3, best_variant = ?4, best_step = ?5,
               best_score = ?6, confirmed = ?7, finished_at = ?8
             WHERE id = ?1 AND state = 'running'",
            params![
                id,
                o.state,
                clip(&o.why, 500),
                o.best.map(|b| b.0),
                o.best.map(|b| b.1),
                o.best.map(|b| b.2),
                o.confirmed,
                tx.now()
            ],
        )?;
        tx.execute(
            "UPDATE explore_variants SET state = 'ended', why = COALESCE(why, ?2)
             WHERE exploration_id = ?1 AND state = 'open'",
            params![id, clip(&o.why, 300)],
        )?;
        // A step whose worker is gone must not leave the gate open for its session.
        tx.execute(
            "UPDATE explore_steps SET state = 'broken', why = 'the exploration ended first'
             WHERE exploration_id = ?1 AND state IN ('running', 'worked')",
            [id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        Ok(tx
            .query_row("SELECT log_id FROM explorations WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    })?;
    if let Some(Some(log)) = log_id {
        super::log::settle(svc, &log, o.observed, None)?;
    }
    Ok(())
}

// ---- worktrees ---------------------------------------------------------------------------------

fn worktree_prefix(id: &str) -> String {
    let short: String = id.trim_start_matches("x_").chars().take(8).collect();
    format!("x-{short}-")
}

fn worktree_path(root: &Path, id: &str, name: &str) -> PathBuf {
    root.join(WORKTREES_DIR)
        .join(format!("{}{name}", worktree_prefix(id)))
}

/// A new detached worktree of `rev`, in place of whatever was at its path.
pub(super) fn fresh_worktree(root: &Path, id: &str, name: &str, rev: &str) -> Result<PathBuf> {
    let git = Git::new(root);
    ensure_excluded(&git, &[WORKTREES_EXCLUDE.to_owned()])?;
    let path = worktree_path(root, id, name);
    if path.exists() {
        match worktree::remove(&git, &path, true) {
            Ok(()) => {}
            Err(GitError::NotLinkedWorktree(_)) => {
                std::fs::remove_dir_all(&path)
                    .map_err(|e| BoardError::new(Code::Unavailable, e.to_string()))?;
            }
            Err(e) => return Err(git_err(e)),
        }
    }
    worktree::add_detached(&git, &path, rev).map_err(git_err)?;
    Ok(path)
}

pub(super) fn drop_worktree(svc: &Service<'_>, root: &Path, path: &Path) {
    if let Err(e) = worktree::remove(&Git::new(root), path, true) {
        crate::hooks::log_error(svc.store().path(), "explore", &format!("worktree: {e}"));
    }
}

/// Removes every worktree the exploration made. A leftover costs only disk space.
fn remove_worktrees(svc: &Service<'_>, root: &Path, id: &str) {
    let Ok(dir) = std::fs::read_dir(root.join(WORKTREES_DIR)) else {
        return;
    };
    let prefix = worktree_prefix(id);
    for entry in dir.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            drop_worktree(svc, root, &entry.path());
        }
    }
}

// ---- the winner's board ------------------------------------------------------------------------

/// What became of a confirmed winner.
#[derive(Debug, Clone, PartialEq)]
pub enum Filed {
    /// Another board is open; it is filed once that one is over.
    Waits(String),
    Board {
        id: String,
        held: bool,
    },
    /// It no longer applies to main. Its commits stay under [`ATTEMPTS`].
    Conflict,
}

/// Files a confirmed winner as a board of one finished task, which lands through the merge queue
/// like any other. It waits while another board is open. It lands by itself only while the person's
/// approval of the goal, as it was explored, still stands.
pub fn file(svc: &Service<'_>, home: &Path, root: &Path, e: &Exploration) -> Result<Filed> {
    let session = format!("explore-{}", e.id);
    // An earlier try died after its board was complete.
    let made: Option<(String, String)> = svc.read(|c| {
        Ok(c.query_row(
            "SELECT b.id, b.merge_approval FROM boards b JOIN loop_boards l ON l.board_id = b.id
             WHERE b.repo_root = ?1 AND b.created_by_session = ?2 AND EXISTS
               (SELECT 1 FROM tasks t WHERE t.board_id = b.id
                AND t.status NOT IN ('pending', 'ready', 'running', 'cancelled'))",
            [&e.repo_root, &session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
    })?;
    if let Some((id, approval)) = made {
        set_filed(svc, &e.id, "filed", Some(&id), "")?;
        merge::trigger::maybe_spawn(svc.store());
        return Ok(Filed::Board {
            id,
            held: approval == "manual",
        });
    }
    let open: Vec<(String, bool)> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT id, COALESCE(created_by_session, '') = ?2 FROM boards
             WHERE repo_root = ?1 AND status IN ('running', 'paused', 'draft')
               AND parent_task_id IS NULL",
        )?;
        let rows = st.query_map([&e.repo_root, &session], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })?;
    for (id, half_made) in open {
        if !half_made {
            return Ok(Filed::Waits(id));
        }
        // An earlier try died before the board was complete.
        svc.cancel(&id)?;
    }
    let (Some(v), Some(s)) = (e.best_variant, e.best_step) else {
        return err(Code::Invalid, "the exploration has no winner");
    };
    let won = steps(svc, &e.id)?
        .into_iter()
        .find(|r| r.variant == v && r.step == s)
        .and_then(|r| r.commit)
        .ok_or_else(|| BoardError::new(Code::Invalid, "the winning step has no commit"))?;
    let git = Git::new(root);
    let Some((main_ref, tip)) = landings::main_ref(&git)? else {
        return err(Code::Unavailable, "the repository has no main branch");
    };
    let Some(commit) = on_main(svc, root, e, &won, &tip)? else {
        set_filed(svc, &e.id, "none", None, "the winner conflicts with main")?;
        return Ok(Filed::Conflict);
    };
    let goal = &e.spec;
    let approval = RepoSettings::read(root)
        .and_then(|s| s.approval())
        .map_err(|m| BoardError::new(Code::Invalid, m))?;
    let stands =
        approved_goal(home, &e.repo_root, root, &e.goal).is_ok_and(|(_, hash)| hash == e.goal_hash);
    let held = goal.land != Land::Auto || approval == Some("manual") || !stands;
    let repo = thrust_git::repo_key(root)
        .map_err(git_err)?
        .ok_or_else(|| BoardError::new(Code::Invalid, "not a git repository"))?;
    let plan = PlanFile {
        request: Some(clip(&goal.want, 500)),
        verify: Some(goal.verify.clone()),
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![PlannedTask {
            key: "winner".into(),
            title: clip(&format!("Winner for goal {}", goal.name), 120),
            acceptance: clip(
                &format!("{} The goal's checks pass on main.", goal.want),
                500,
            ),
            write_scope: goal.paths.clone(),
            depends_on_keys: Vec::new(),
            workflow_id: "default".into(),
            criteria: None,
            extra: serde_json::Map::new(),
        }],
    };
    let board = svc
        .create_board(
            &repo,
            &plan,
            Some(&clip(&format!("Goal {}", goal.name), 80)),
            "exploration",
            BoardMode::Worktree,
            main_ref.strip_prefix("refs/heads/"),
            Some(&session),
        )?
        .board
        .id;
    let made = land_task(svc, root, e, &board, &session, &commit, held);
    if let Err(e) = made {
        svc.cancel(&board)?;
        return Err(e);
    }
    set_filed(svc, &e.id, "filed", Some(&board), "")?;
    merge::trigger::maybe_spawn(svc.store());
    Ok(Filed::Board { id: board, held })
}

fn set_filed(
    svc: &Service<'_>,
    id: &str,
    state: &str,
    board: Option<&str>,
    more: &str,
) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            "UPDATE explorations SET state = ?2, board_id = ?3,
               result = CASE WHEN ?4 = '' THEN result ELSE COALESCE(result || '; ', '') || ?4 END
             WHERE id = ?1",
            params![id, state, board, more],
        )?;
        Ok(())
    })
}

/// The winner as one commit on top of main; `None` when it conflicts.
fn on_main(
    svc: &Service<'_>,
    root: &Path,
    e: &Exploration,
    won: &str,
    tip: &str,
) -> Result<Option<String>> {
    let path = fresh_worktree(root, &e.id, "land", tip)?;
    let git = Git::new(&path);
    let made = (|| {
        match run_ident(&git, &["merge", "--squash", "-q", won]) {
            Ok(_) => {}
            Err(GitError::Failed { .. }) => return Ok(None),
            Err(e) => return Err(git_err(e)),
        }
        let subject = clip(&format!("explore({}): {}", e.goal, e.spec.want), 100);
        let body = format!(
            "Exploration {}, variant {}, step {}. {}",
            e.id,
            e.best_variant.unwrap_or_default(),
            e.best_step.unwrap_or_default(),
            e.result.as_deref().unwrap_or_default()
        );
        // Nothing left to commit: main already has it.
        match run_ident(&git, &["commit", "-q", "-m", &subject, "-m", &body]) {
            Ok(_) => merge::commit_of(&git, "HEAD").map(Some),
            Err(GitError::Failed { .. }) => Ok(None),
            Err(e) => Err(git_err(e)),
        }
    })();
    drop_worktree(svc, root, &path);
    made
}

fn land_task(
    svc: &Service<'_>,
    root: &Path,
    e: &Exploration,
    board: &str,
    session: &str,
    commit: &str,
    held: bool,
) -> Result<()> {
    // The board is the loop's before anything on it can reach the merge queue, so the protected
    // paths and the approved checks apply to it.
    let verify = serde_json::to_string(&e.spec.verify)
        .map_err(|e| BoardError::new(Code::Invalid, e.to_string()))?;
    svc.tx(|tx| {
        tx.execute(
            "INSERT INTO loop_boards
               (board_id, repo_root, cause_key, log_id, verify, tokens_reserved, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![
                board,
                e.repo_root,
                format!("{GOAL_CAUSE}{}", e.goal),
                e.log_id,
                verify,
                tx.now()
            ],
        )?;
        Ok(())
    })?;
    svc.set_merge_approval(board, if held { "manual" } else { "auto" })?;
    svc.start(board)?;
    let task: String = svc.read(|c| {
        Ok(
            c.query_row("SELECT id FROM tasks WHERE board_id = ?1", [board], |r| {
                r.get(0)
            })?,
        )
    })?;
    let (_, wt) = svc.start_task(&task, session, None, root)?;
    Git::new(&wt.path)
        .run(&["merge", "-q", "--ff-only", commit])
        .map_err(git_err)?;
    svc.mark_review(&task, session, merge::worktree_info(&wt.path).as_ref())?;
    Ok(())
}

//! Request goals: what the request of an unattended board asks for, as a list that decides when
//! the board is done. Not the RSI loop's `.thrust/goals.json`.
//!
//! Nothing here deletes a goal or rewords one. A goal is met only when its own command passed in
//! a clean checkout of a commit on the target branch, and one that stops passing is open again.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use thrust_core::state::BoardStatus;
use thrust_git::Git;
use thrust_store::rusqlite::{Row, params};
use thrust_store::{Conn, EventType, Tx};

use super::{Unattended, load};
use crate::proc::EXIT_CANCELLED;
use crate::service::board::is_settled;
use crate::service::merge::gate::{Slot, at_commit, is_env_failure, tail_chars};
use crate::service::merge::runner::real_verify_until;
use crate::service::merge::{commit_of, git_err, main_worktree, slots};
use crate::service::{Board, Code, Result, Service, err, list_tasks, must_board};

/// A goal's check that a reviewer replaced with another one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplacedCheck {
    pub goal: String,
    pub old_check: Vec<String>,
    pub check: Vec<String>,
    pub reason: String,
}

/// Failures after which a goal waits while the others go on.
pub const MAX_ATTEMPTS: u32 = 3;
/// Goals a board may have, parts included.
pub const MAX_GOALS: usize = 300;
const MAX_TITLE: usize = 200;
const MAX_QUOTE: usize = 4000;
const MAX_NOTE: usize = 2000;
const MAX_ARGS: usize = 64;
/// One goal's check, a cold build included.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// Characters of a check's output that the reviewer sees.
const CHECK_TAIL: usize = 2000;
/// Programs that would run a goal's arguments as shell text.
const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "cmd",
    "powershell",
    "powershell_ise",
    "pwsh",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GoalStatus {
    Open,
    Partly,
    Met,
    /// Failed [`MAX_ATTEMPTS`] times; it waits for another approach.
    Parked,
}

impl GoalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            GoalStatus::Open => "open",
            GoalStatus::Partly => "partly",
            GoalStatus::Met => "met",
            GoalStatus::Parked => "parked",
        }
    }

    fn parse(s: &str) -> GoalStatus {
        match s {
            "partly" => GoalStatus::Partly,
            "met" => GoalStatus::Met,
            "parked" => GoalStatus::Parked,
            // The column's CHECK allows nothing else.
            _ => GoalStatus::Open,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    pub id: String,
    /// The goal this one is a part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The words of the request it comes from.
    pub quote: String,
    pub title: String,
    /// The command that passes once the goal works.
    pub check: Vec<String>,
    pub status: GoalStatus,
    /// What a review found missing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    /// What has to be known or built before it can be planned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// The commit its check last passed at when it was met.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGoal {
    pub quote: String,
    pub title: String,
    pub check: Vec<String>,
}

/// One run of a goal's check in a clean checkout of `commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRun {
    pub goal: String,
    pub check: Vec<String>,
    pub commit: String,
    pub exit: i32,
    pub tail: String,
}

impl CheckRun {
    pub fn passed(&self) -> bool {
        self.exit == 0
    }

    /// Whether the run says nothing about the goal: it was stopped, or never got going.
    fn says_nothing(&self) -> bool {
        self.exit == EXIT_CANCELLED || is_env_failure(self.exit)
    }
}

/// What the goal reviewer says about one goal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalVerdict {
    /// Works, shown by this run of its check.
    Met(CheckRun),
    Partly {
        missing: String,
    },
    /// Not worked on yet.
    Open {
        missing: String,
    },
    /// Work for it merged and it doesn't work.
    Failed {
        missing: String,
    },
}

/// `s` with every run of white space as one space.
pub(super) fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cut(s: &str) -> String {
    s.trim().chars().take(MAX_NOTE).collect()
}

/// Why `check` cannot be a goal's check.
pub(super) fn bad_check(check: &[String]) -> Option<String> {
    let Some(program) = check.first().filter(|p| !p.trim().is_empty()) else {
        return Some("it needs a check: the command that shows it works".to_owned());
    };
    if check.len() > MAX_ARGS || check.iter().any(|a| a.len() > MAX_NOTE || a.contains('\0')) {
        return Some("its check is too long".to_owned());
    }
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    SHELLS
        .contains(&name)
        .then(|| format!("its check runs a shell ({name}): give the program and its arguments"))
}

pub(super) fn why_refused(request: &str, g: &NewGoal) -> Option<String> {
    let quote = flat(&g.quote);
    if g.title.trim().is_empty() || g.title.chars().count() > MAX_TITLE {
        return Some(format!("its title is empty or over {MAX_TITLE} characters"));
    }
    if quote.is_empty() || quote.chars().count() > MAX_QUOTE {
        return Some(format!("its quote is empty or over {MAX_QUOTE} characters"));
    }
    if !request.contains(&quote) {
        return Some("its quote is not in the request".to_owned());
    }
    bad_check(&g.check)
}

const COLS: &str = "goal, parent, quote, title, check_json, status, missing, waiting_for, \
                    commit_sha, attempts, reviewed_at";

fn from_row(r: &Row<'_>) -> thrust_store::rusqlite::Result<Goal> {
    Ok(Goal {
        id: r.get(0)?,
        parent: r.get(1)?,
        quote: r.get(2)?,
        title: r.get(3)?,
        // An unreadable check is an empty one, which nothing can pass.
        check: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
        status: GoalStatus::parse(&r.get::<_, String>(5)?),
        missing: r.get(6)?,
        waiting_for: r.get(7)?,
        commit: r.get(8)?,
        attempts: r.get(9)?,
        reviewed_at: r.get(10)?,
    })
}

/// The goals of `board` in the order they were added.
pub(crate) fn list(c: &Conn, board: &str) -> Result<Vec<Goal>> {
    let mut st = c.prepare(&format!(
        "SELECT {COLS} FROM request_goals WHERE board_id = ?1 ORDER BY rowid"
    ))?;
    let rows = st.query_map([board], from_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn find<'a>(goals: &'a [Goal], id: &str) -> Result<&'a Goal> {
    match goals.iter().find(|g| g.id == id) {
        Some(g) => Ok(g),
        None => err(Code::NotFound, format!("no goal {id}")),
    }
}

fn parts<'a>(goals: &'a [Goal], id: &str) -> Vec<&'a Goal> {
    goals
        .iter()
        .filter(|g| g.parent.as_deref() == Some(id))
        .collect()
}

fn must_unattended(c: &Conn, board: &str) -> Result<Unattended> {
    match load(c, board)? {
        Some(u) => Ok(u),
        None => err(
            Code::Forbidden,
            format!("board {board} does not run unattended: it has no request goals"),
        ),
    }
}

/// Whether a board whose tasks are all finished may close by itself. An unattended one waits for
/// [`Service::complete_board`].
pub(crate) fn closes_itself(c: &Conn, board: &str) -> Result<bool> {
    Ok(load(c, board)?.is_none())
}

struct Change<'a> {
    status: GoalStatus,
    missing: Option<&'a str>,
    commit: Option<&'a str>,
    attempts: u32,
}

fn update(tx: &Tx, board: &str, g: &Goal, to: &Change<'_>) -> Result<()> {
    let missing = to.missing.map(cut).filter(|m| !m.is_empty());
    tx.execute(
        "UPDATE request_goals SET status = ?3, missing = ?4, commit_sha = ?5, attempts = ?6,
           reviewed_at = ?7, updated_at = ?7 WHERE board_id = ?1 AND goal = ?2",
        params![
            board,
            g.id,
            to.status.as_str(),
            missing,
            to.commit,
            to.attempts,
            tx.now()
        ],
    )?;
    let data = json!({
        "goal": g.id, "from": g.status, "to": to.status, "commit": to.commit,
        "attempts": to.attempts,
    });
    Service::event(tx, board, EventType::GoalStatus, data, None, None)?;
    Ok(())
}

/// Opens every met goal that `g` is a part of: it can't be met while a part of it isn't.
fn reopen_parents(tx: &Tx, board: &str, goals: &[Goal], g: &Goal) -> Result<()> {
    let mut parent = g.parent.as_deref();
    while let Some(p) = parent.and_then(|id| goals.iter().find(|x| x.id == id)) {
        if p.status == GoalStatus::Met {
            let missing = format!("its part {} is not met", g.id);
            let to = Change {
                status: GoalStatus::Partly,
                missing: Some(&missing),
                commit: None,
                attempts: p.attempts,
            };
            update(tx, board, p, &to)?;
        }
        parent = p.parent.as_deref();
    }
    Ok(())
}

/// When a task of `board` was last finished.
pub(super) fn last_done(c: &Conn, board: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT max(updated_at) FROM tasks WHERE board_id = ?1 AND status = 'done'",
        [board],
        |r| r.get(0),
    )?)
}

/// `g` did not work: open again, or parked at the [`MAX_ATTEMPTS`]th time. Only work that was
/// finished since the goal was last looked at makes this another attempt.
fn fail(tx: &Tx, board: &str, goals: &[Goal], g: &Goal, missing: &str) -> Result<()> {
    let tried =
        last_done(tx, board)?.is_some_and(|d| g.reviewed_at.as_ref().is_none_or(|r| d > *r));
    let attempts = g.attempts + u32::from(tried);
    let to = Change {
        status: if attempts >= MAX_ATTEMPTS {
            GoalStatus::Parked
        } else {
            GoalStatus::Open
        },
        missing: Some(missing),
        commit: None,
        attempts,
    };
    update(tx, board, g, &to)?;
    reopen_parents(tx, board, goals, g)
}

fn insert(tx: &Tx, board: &str, parent: Option<&str>, new: &[NewGoal]) -> Result<Vec<Goal>> {
    let request = flat(&must_unattended(tx, board)?.request);
    let have = list(tx, board)?;
    if have.len() + new.len() > MAX_GOALS {
        return err(
            Code::Invalid,
            format!("a board has at most {MAX_GOALS} goals"),
        );
    }
    let mut titles: Vec<String> = have.iter().map(|g| flat(&g.title).to_lowercase()).collect();
    for g in new {
        let title = flat(&g.title);
        if let Some(why) = why_refused(&request, g) {
            return err(Code::Invalid, format!("goal \"{title}\": {why}"));
        }
        if titles.contains(&title.to_lowercase()) {
            return err(
                Code::Conflict,
                format!("goal \"{title}\" is on the list already"),
            );
        }
        titles.push(title.to_lowercase());
    }
    for (i, g) in new.iter().enumerate() {
        let id = format!("g{}", have.len() + i + 1);
        let check = serde_json::to_string(&g.check).expect("strings serialize");
        tx.execute(
            "INSERT INTO request_goals (board_id, goal, parent, quote, title, check_json,
               created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                board,
                id,
                parent,
                flat(&g.quote),
                flat(&g.title),
                check,
                tx.now()
            ],
        )?;
        let data = json!({ "goal": id, "parent": parent });
        Service::event(tx, board, EventType::GoalAdded, data, None, None)?;
    }
    Ok(list(tx, board)?.split_off(have.len()))
}

impl Service<'_> {
    pub fn list_goals(&self, board: &str) -> Result<Vec<Goal>> {
        self.read(|c| list(c, board))
    }

    /// Adds `new` to the list of an unattended board: all of them, or none and why.
    pub fn add_goals(&self, board: &str, new: &[NewGoal]) -> Result<Vec<Goal>> {
        self.tx(|tx| insert(tx, board, None, new))
    }

    /// Adds `new` as parts of goal `id`, which stays and can be met only after all of them.
    pub fn split_goal(&self, board: &str, id: &str, new: &[NewGoal]) -> Result<Vec<Goal>> {
        self.tx(|tx| {
            let goals = list(tx, board)?;
            if find(&goals, id)?.status == GoalStatus::Met {
                return err(Code::Conflict, format!("goal {id} is met"));
            }
            if new.is_empty() {
                return err(Code::Invalid, format!("goal {id}: a split needs parts"));
            }
            insert(tx, board, Some(id), new)
        })
    }

    /// Notes what goal `id` waits for before it can be planned; `None` when it waits no longer.
    pub fn goal_waits(&self, board: &str, id: &str, what: Option<&str>) -> Result<()> {
        self.tx(|tx| {
            find(&list(tx, board)?, id)?;
            tx.execute(
                "UPDATE request_goals SET waiting_for = ?3, updated_at = ?4
                 WHERE board_id = ?1 AND goal = ?2",
                params![board, id, what.map(cut).filter(|w| !w.is_empty()), tx.now()],
            )?;
            Ok(())
        })
    }

    /// Opens a parked goal for another approach. One more failure parks it again.
    pub fn retry_goal(&self, board: &str, id: &str) -> Result<()> {
        self.tx(|tx| {
            let goals = list(tx, board)?;
            let g = find(&goals, id)?;
            if g.status != GoalStatus::Parked {
                return err(Code::Conflict, format!("goal {id} is not parked"));
            }
            let to = Change {
                status: GoalStatus::Open,
                missing: g.missing.as_deref(),
                commit: None,
                attempts: g.attempts,
            };
            update(tx, board, g, &to)
        })
    }

    /// Gives a goal that is not met another check, for one that can never pass because it names
    /// a command or a file the project did not end up with. The next verdict needs the new one.
    pub fn replace_check(&self, board: &str, id: &str, check: &[String], why: &str) -> Result<()> {
        self.tx(|tx| {
            must_unattended(tx, board)?;
            let goals = list(tx, board)?;
            let g = find(&goals, id)?;
            if g.status == GoalStatus::Met {
                return err(Code::Conflict, format!("goal {id} is met"));
            }
            if let Some(bad) = bad_check(check) {
                return err(Code::Invalid, format!("goal {id}: {bad}"));
            }
            if why.trim().is_empty() {
                return err(
                    Code::Invalid,
                    format!("goal {id}: say why its check is wrong"),
                );
            }
            tx.execute(
                "UPDATE request_goals SET check_json = ?3, updated_at = ?4
                 WHERE board_id = ?1 AND goal = ?2",
                params![board, id, json!(check).to_string(), tx.now()],
            )?;
            let data = json!({
                "goal": id, "from": g.status, "to": g.status, "oldCheck": g.check,
                "check": check, "reason": cut(why),
            });
            Self::event(tx, board, EventType::GoalStatus, data, None, None)?;
            Ok(())
        })
    }

    /// Records the reviewer's verdict. Met needs a passing run of this goal's own check at a
    /// commit on the target branch, and all of the goal's parts met.
    pub fn judge_goal(&self, board: &str, id: &str, verdict: &GoalVerdict) -> Result<Goal> {
        let row = self.read(|c| must_board(c, board))?;
        if let GoalVerdict::Met(run) = verdict {
            on_target(&row, &run.commit)?;
        }
        self.tx(|tx| {
            must_unattended(tx, board)?;
            let goals = list(tx, board)?;
            let g = find(&goals, id)?;
            let (status, missing) = match verdict {
                GoalVerdict::Failed { missing } => {
                    fail(tx, board, &goals, g, missing)?;
                    return Ok(find(&list(tx, board)?, id)?.clone());
                }
                GoalVerdict::Met(run) => {
                    if run.goal != g.id || run.check != g.check || !run.passed() {
                        return err(
                            Code::Invalid,
                            format!("goal {id}: no passing run of its own check"),
                        );
                    }
                    let open: Vec<&str> = parts(&goals, id)
                        .iter()
                        .filter(|p| p.status != GoalStatus::Met)
                        .map(|p| p.id.as_str())
                        .collect();
                    if !open.is_empty() {
                        return err(
                            Code::Conflict,
                            format!("goal {id}: parts not met: {}", open.join(", ")),
                        );
                    }
                    let to = Change {
                        status: GoalStatus::Met,
                        missing: None,
                        commit: Some(&run.commit),
                        attempts: g.attempts,
                    };
                    update(tx, board, g, &to)?;
                    return Ok(find(&list(tx, board)?, id)?.clone());
                }
                GoalVerdict::Partly { missing } => (GoalStatus::Partly, missing),
                GoalVerdict::Open { missing } => (GoalStatus::Open, missing),
            };
            if missing.trim().is_empty() {
                return err(Code::Invalid, format!("goal {id}: say what is missing"));
            }
            // Parked is a wait for another approach, not something a review undoes.
            let status = match g.status {
                GoalStatus::Parked => GoalStatus::Parked,
                _ => status,
            };
            let to = Change {
                status,
                missing: Some(missing),
                commit: None,
                attempts: g.attempts,
            };
            update(tx, board, g, &to)?;
            reopen_parents(tx, board, &goals, g)?;
            Ok(find(&list(tx, board)?, id)?.clone())
        })
    }

    /// The checks that a reviewer replaced, oldest first.
    pub fn replaced_checks(&self, board: &str) -> Result<Vec<ReplacedCheck>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2
                   AND json_extract(data_json, '$.oldCheck') IS NOT NULL ORDER BY seq",
            )?;
            let rows = st
                .query_map([board, EventType::GoalStatus.as_str()], |r| {
                    r.get::<_, String>(0)
                })?
                .collect::<thrust_store::rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .iter()
                .filter_map(|d| serde_json::from_str(d).ok())
                .collect())
        })
    }

    /// Opens a met goal whose check failed in `run`: `true` when it did. One that still passes is
    /// met at the commit of `run` from now on.
    pub fn recheck_goal(&self, board: &str, run: &CheckRun) -> Result<bool> {
        if run.says_nothing() {
            return Ok(false);
        }
        self.tx(|tx| {
            let goals = list(tx, board)?;
            let g = find(&goals, &run.goal)?;
            if g.status != GoalStatus::Met || g.check != run.check {
                return Ok(false);
            }
            if run.passed() {
                tx.execute(
                    "UPDATE request_goals SET commit_sha = ?3, reviewed_at = ?4
                      WHERE board_id = ?1 AND goal = ?2",
                    params![board, g.id, run.commit, tx.now()],
                )?;
                return Ok(false);
            }
            let missing = format!(
                "it worked, and its check exits {} at {}: {}",
                run.exit, run.commit, run.tail
            );
            fail(tx, board, &goals, g, &missing)?;
            Ok(true)
        })
    }

    /// Runs the checks of `goals` one after another in one clean checkout of `commit`. A run that
    /// `stop` cut short is not in the answer, nor are those that would start after `within`; the
    /// first one always runs.
    pub fn check_goals(
        &self,
        board: &Board,
        goals: &[Goal],
        commit: &str,
        within: Option<Duration>,
        stop: &AtomicBool,
    ) -> Result<Vec<CheckRun>> {
        if goals.is_empty() {
            return Ok(Vec::new());
        }
        let main = main_worktree(&Git::new(Path::new(&board.repo_root)))?;
        let git = Git::new(&main);
        let commit = commit_of(&git, commit)?;
        let (runs, _) = at_commit(&git, &commit, Slot::Goals, |dir| {
            // Like a merge gate, a check takes a build slot when there is one and never waits
            // for one forever.
            let _slot = slots::acquire(
                &slots::dir(self.store().path()),
                slots::count(),
                slots::Priority::Gate,
                CHECK_TIMEOUT,
            );
            let began = Instant::now();
            let mut runs = Vec::new();
            for g in goals {
                if !runs.is_empty() && within.is_some_and(|w| began.elapsed() >= w) {
                    break;
                }
                if bad_check(&g.check).is_some() {
                    continue;
                }
                let r = real_verify_until(&g.check, dir, CHECK_TIMEOUT, stop);
                if r.exit == EXIT_CANCELLED {
                    break;
                }
                runs.push(CheckRun {
                    goal: g.id.clone(),
                    check: g.check.clone(),
                    commit: commit.clone(),
                    exit: r.exit,
                    tail: tail_chars(&r.output_tail, CHECK_TAIL).to_owned(),
                });
            }
            Ok(runs)
        })?;
        Ok(runs)
    }

    /// Closes an unattended board: every task finished and every goal met.
    pub fn complete_board(&self, board: &str) -> Result<()> {
        self.tx(|tx| {
            must_unattended(tx, board)?;
            let row = must_board(tx, board)?;
            let goals = list(tx, board)?;
            let unmet = goals.iter().filter(|g| g.status != GoalStatus::Met).count();
            if goals.is_empty() || unmet > 0 {
                return err(
                    Code::Conflict,
                    format!("board {board}: {unmet} of {} goals not met", goals.len()),
                );
            }
            let left = list_tasks(tx, board)?
                .iter()
                .filter(|t| !is_settled(t.status))
                .count();
            if left > 0 {
                return err(
                    Code::Conflict,
                    format!("board {board}: {left} tasks not finished"),
                );
            }
            let open = super::findings::list(tx, board)?
                .iter()
                .filter(|f| f.undecided())
                .count();
            if open > 0 {
                return err(
                    Code::Conflict,
                    format!("board {board}: {open} findings not decided"),
                );
            }
            Self::set_board_status(tx, &row, BoardStatus::Done)
        })
    }
}

/// Fails unless `commit` is on the target branch of `board`.
fn on_target(board: &Board, commit: &str) -> Result<()> {
    let Some(target) = board.target_ref.as_deref() else {
        return err(Code::Invalid, "the board has no target branch");
    };
    let git = Git::new(Path::new(&board.repo_root));
    let tip = commit_of(&git, &format!("refs/heads/{target}"))?;
    if thrust_git::worktree::is_ancestor(&git, commit, &tip).map_err(git_err)? {
        return Ok(());
    }
    err(Code::Invalid, format!("commit {commit} is not on {target}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(quote: &str, check: &[&str]) -> NewGoal {
        NewGoal {
            quote: quote.to_owned(),
            title: "A title".to_owned(),
            check: check.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn a_quote_is_compared_without_its_line_endings_and_spacing() {
        let request = flat("Build a clock.\r\n\r\n- It shows\r\n  the time.\n");
        for quote in ["It shows the time.", " It  shows\n the\ttime. "] {
            assert_eq!(why_refused(&request, &goal(quote, &["x"])), None);
        }
        for quote in ["it shows the time.", "It shows the date.", " "] {
            assert!(why_refused(&request, &goal(quote, &["x"])).is_some());
        }
    }

    #[test]
    fn a_check_is_a_program_and_never_a_shell() {
        for bad in [
            &[][..],
            &[" "],
            &["sh", "-c", "true"],
            &["C:\\Windows\\System32\\CMD.EXE", "/c", "x"],
            &["/usr/bin/pwsh"],
        ] {
            assert!(why_refused("a", &goal("a", bad)).is_some(), "{bad:?}");
        }
        assert_eq!(why_refused("a", &goal("a", &["cargo", "test"])), None);
    }
}

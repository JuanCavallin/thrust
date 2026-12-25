//! The approved goals of a repository as the loop sees them: each one's score is measured on main
//! after a landing that touches its paths, and a score that got worse becomes a cause.

use std::path::Path;

use thrust_core::causes::{Cause, CauseKind, cause_key};
use thrust_core::evlog::Subject;
use thrust_core::explore::{Change, NOISY_RUNS, repeatable, trend};
use thrust_core::failures::clip;
use thrust_core::goals::Goal;
use thrust_core::looptick::GoalView;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_git::Git;
use thrust_store::rusqlite::{OptionalExtension, params};

use super::explore::{self, drive};
use super::grant::{self, Grant};
use super::merge::git_err;
use super::{BoardError, Code, Result, Service, causes, err, landings, log};

/// The metric of a fix for a goal that got worse: 1 when it is still worse afterwards.
pub const WORSE_METRIC: &str = "goal_worse";
/// Files a goal's cause names at most.
const MAX_PATHS: usize = 20;
/// A command is worth a goal once it ran this often and this many minutes in [`SLOW_DAYS`].
const SLOW_RUNS: u32 = 5;
const SLOW_MINUTES: i64 = 60;
const SLOW_DAYS: i64 = 14;

#[derive(Debug, Default)]
pub struct Watch {
    pub views: Vec<GoalView>,
    /// Goals whose score got worse on main.
    pub causes: Vec<Cause>,
    pub notes: Vec<String>,
}

struct Measured {
    sha: String,
    /// Empty when the score command gave no number.
    scores: Vec<f64>,
}

fn invalid(e: impl ToString) -> BoardError {
    BoardError::new(Code::Invalid, e.to_string())
}

/// The goals the person approved, as they are now.
pub fn approved(root: &Path, g: &Grant) -> std::result::Result<Vec<Goal>, String> {
    let file = grant::goals(root)?;
    Ok(file
        .map(|f| f.goals)
        .unwrap_or_default()
        .into_iter()
        .filter(|goal| g.approves_goal(root, goal))
        .collect())
}

fn history(svc: &Service<'_>, repo_root: &str, goal: &str, hash: &str) -> Result<Vec<Measured>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT commit_sha, scores_json FROM goal_scores
             WHERE repo_root = ?1 AND goal = ?2 AND goal_hash = ?3 ORDER BY rowid",
        )?;
        let rows = st.query_map([repo_root, goal, hash], |r| {
            Ok(Measured {
                sha: r.get(0)?,
                scores: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    })
}

/// The files that differ between two commits and lie in `scope`. `None` when git cannot tell,
/// as for a commit that is gone.
fn touched(git: &Git, from: &str, to: &str, scope: &Scope) -> Option<Vec<String>> {
    if from == to {
        return Some(Vec::new());
    }
    let out = git
        .run(&["diff", "--name-only", "--no-renames", "-z", from, to, "--"])
        .ok()?;
    Some(within(out.text().split('\0').map(str::to_owned), scope))
}

fn within(files: impl Iterator<Item = String>, scope: &Scope) -> Vec<String> {
    files
        .filter(|f| !f.is_empty() && to_repo_path(f).is_ok_and(|p| scope.matches(&p)))
        .collect()
}

/// Every approved goal with a score, and what follows from its measurements. Settles the
/// predictions of finished goal fixes on the way.
pub fn watch(svc: &Service<'_>, repo_root: &str, root: &Path, g: &Grant) -> Result<Watch> {
    let mut w = Watch::default();
    let goals = match approved(root, g) {
        Ok(v) => v,
        Err(e) => {
            w.notes.push(e);
            return Ok(w);
        }
    };
    slow_commands(svc, repo_root, &goals, &mut w.notes)?;
    let git = Git::new(root);
    let Some(tip) = landings::main_tip(&git)? else {
        return Ok(w);
    };
    let fold = fold_case(root)?;
    for goal in &goals {
        let Some(score) = &goal.score else { continue };
        let scope = Scope::parse(&goal.paths, fold).map_err(invalid)?;
        let hash = grant::goal_hash(root, goal).map_err(invalid)?;
        let seen = history(svc, repo_root, &goal.name, &hash)?;
        let changed = |from: &str| touched(&git, from, &tip, &scope).is_none_or(|f| !f.is_empty());
        let unscored = seen.last().is_none_or(|m| changed(&m.sha));
        let mut view = GoalView {
            name: goal.name.clone(),
            unscored,
            tokens: goal.tokens,
            explored: last_start(svc, repo_root, &goal.name, &hash)?.is_some_and(|c| !changed(&c)),
            ..GoalView::default()
        };
        if let Some(m) = seen.last().filter(|m| !unscored && m.scores.is_empty()) {
            let why = format!(
                "goal {} has no score at {}: its command gave no number, or its files there are \
                 not the ones you approved",
                goal.name,
                short(&m.sha)
            );
            w.notes.push(why.clone());
            view.problem = Some(why);
        }
        let runs: Vec<Vec<f64>> = seen.iter().map(|m| m.scores.clone()).collect();
        let t = trend(score.better, &runs);
        view.last = t.last;
        // The stretch lasts while the newest runs are only too noisy to tell.
        let worse = t.worse_from.map(|at| {
            let sha = &seen[at].sha;
            let what = format!(
                "goal {} got worse: {} at {}, {} at {}",
                goal.name,
                show(&runs[t.reference]),
                short(&seen[t.reference].sha),
                show(&runs[at]),
                short(sha)
            );
            (key(&goal.name, sha), what, at)
        });
        if view.problem.is_none() && !unscored {
            let now = worse.as_ref().map(|(k, ..)| k.as_str());
            settle_fixes(svc, repo_root, &goal.name, &seen, t.last, now)?;
        }
        if let (Some((key, what, at)), Some(Change::Worse)) = (worse, t.last) {
            let cause = regression(
                svc,
                repo_root,
                &git,
                &scope,
                (&seen[t.reference].sha, &seen[at].sha),
                (&key, &what),
            )?;
            if !unscored && fix_over(svc, repo_root, &key)? {
                view.missed = Some(cause.summary.clone());
            }
            w.causes.push(cause);
        }
        w.views.push(view);
    }
    Ok(w)
}

fn fold_case(root: &Path) -> Result<bool> {
    Ok(thrust_git::repo_key(root)
        .map_err(git_err)?
        .is_some_and(|r| r.fold_case))
}

/// A regression is known by the goal and the first commit it was measured at.
fn key(goal: &str, sha: &str) -> String {
    cause_key(CauseKind::Goal, &format!("{goal}:{sha}"))
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

fn show(runs: &[f64]) -> String {
    let mut v = runs.to_vec();
    v.sort_by(f64::total_cmp);
    match (v.first(), v.last()) {
        (Some(a), Some(b)) if a == b => a.to_string(),
        (Some(a), Some(b)) => format!("{a} to {b}"),
        _ => "nothing".into(),
    }
}

/// The cause of a score that got worse between two commits: the landings in between that touched
/// the goal's paths.
fn regression(
    svc: &Service<'_>,
    repo_root: &str,
    git: &Git,
    scope: &Scope,
    (from, to): (&str, &str),
    (key, what): (&str, &str),
) -> Result<Cause> {
    let range = format!("{from}..{to}");
    let shas = git
        .run(&["rev-list", "--first-parent", &range, "--"])
        .map(|o| o.text().lines().map(str::to_owned).collect::<Vec<_>>())
        .unwrap_or_default();
    let (mut blamed, mut paths, mut evidence) = (None, Vec::new(), Vec::new());
    // Newest first.
    for sha in shas {
        let row: Option<(String, String)> = svc.read(|c| {
            Ok(c.query_row(
                "SELECT subject, paths_json FROM landings WHERE repo_root = ?1 AND sha = ?2",
                [repo_root, &sha],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let Some((subject, files)) = row else {
            continue;
        };
        let files: Vec<String> = serde_json::from_str(&files).unwrap_or_default();
        let files = within(files.into_iter(), scope);
        if files.is_empty() {
            continue;
        }
        if evidence.len() < log::MAX_REFS {
            evidence.push(format!("landing:{sha}"));
        }
        blamed.get_or_insert((sha, subject));
        paths.extend(files);
    }
    if paths.is_empty() {
        paths = touched(git, from, to, scope).unwrap_or_default();
    }
    paths.sort();
    paths.dedup();
    paths.truncate(MAX_PATHS);
    if evidence.is_empty() {
        evidence.push(format!("commit:{to}"));
    }
    let by = blamed.map_or(String::new(), |(sha, subject)| {
        format!(", after landing {} \"{subject}\"", short(&sha))
    });
    Ok(Cause {
        key: key.to_owned(),
        kind: CauseKind::Goal,
        subject: Subject::Repo,
        count: 1,
        minutes: 0.0,
        summary: clip(&format!("{what}{by}"), 300),
        evidence,
        paths,
    })
}

/// Whether the loop's own fix for this cause is finished, landed or not.
fn fix_over(svc: &Service<'_>, repo_root: &str, key: &str) -> Result<bool> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM loop_boards WHERE repo_root = ?1 AND cause_key = ?2
                            AND state IN ('done', 'failed'))",
            [repo_root, key],
            |r| r.get(0),
        )?)
    })
}

/// The commit the goal's newest exploration started from.
fn last_start(
    svc: &Service<'_>,
    repo_root: &str,
    goal: &str,
    hash: &str,
) -> Result<Option<String>> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT start_commit FROM explorations
             WHERE repo_root = ?1 AND goal = ?2 AND goal_hash = ?3
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
            [repo_root, goal, hash],
            |r| r.get(0),
        )
        .optional()?)
    })
}

/// Settles the fixes of this goal that landed, now that main was measured after them.
fn settle_fixes(
    svc: &Service<'_>,
    repo_root: &str,
    goal: &str,
    seen: &[Measured],
    last: Option<Change>,
    worse: Option<&str>,
) -> Result<()> {
    if matches!(last, None | Some(Change::Unknown)) {
        return Ok(());
    }
    for e in log::unsettled(svc, repo_root)? {
        if e.metric.as_deref() != Some(WORSE_METRIC) {
            continue;
        }
        let Some(cause) = e
            .evidence
            .iter()
            .find_map(|r| r.strip_prefix(causes::CAUSE_REF))
        else {
            continue;
        };
        if !seen.iter().any(|m| key(goal, &m.sha) == cause) || !fix_over(svc, repo_root, cause)? {
            continue;
        }
        let still = worse == Some(cause);
        let lesson = still.then(|| format!("This did not bring the score back: {}", e.choice));
        log::settle(
            svc,
            &e.id,
            Some(f64::from(u8::from(still))),
            lesson.as_deref(),
        )?;
    }
    Ok(())
}

/// Measures an approved goal on main and stores it. What cannot be measured is stored too, so
/// the same commit is not tried again.
pub fn measure(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    g: &Grant,
    name: &str,
) -> Result<String> {
    let goals = approved(root, g).map_err(invalid)?;
    let Some(goal) = goals.iter().find(|x| x.name == name) else {
        return err(Code::Invalid, format!("goal {name} is not approved"));
    };
    let Some(score) = &goal.score else {
        return err(Code::Invalid, format!("goal {name} has no score"));
    };
    let hash = grant::goal_hash(root, goal).map_err(invalid)?;
    let Some(tip) = landings::main_tip(&Git::new(root))? else {
        return err(Code::Invalid, "there is no main branch to measure");
    };
    let wt = explore::fresh_worktree(root, "x_goal", "score", &tip)?;
    let runs = (|| {
        let mut runs: Vec<f64> = Vec::new();
        // The files the score depends on must be the approved ones on main as well.
        if !g.approves_goal(&wt, goal) {
            return Ok(runs);
        }
        while runs.len() < NOISY_RUNS && !repeatable(&runs) {
            match drive::run_score(&wt, &tip, &score.command, score)? {
                Some(v) => runs.push(v),
                None => return Ok(Vec::new()),
            }
        }
        Ok::<_, BoardError>(runs)
    })();
    explore::drop_worktree(svc, root, &wt);
    let runs = runs?;
    svc.tx(|tx| {
        // Written again rather than updated: the row order is the order of measuring.
        tx.execute(
            "INSERT OR REPLACE INTO goal_scores
               (repo_root, goal, goal_hash, commit_sha, scores_json, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                repo_root,
                name,
                hash,
                tip,
                serde_json::to_string(&runs).unwrap_or_default(),
                tx.now()
            ],
        )?;
        Ok(())
    })?;
    Ok(match runs.len() {
        0 => format!("goal {name} gave no score at {}", short(&tip)),
        n => format!("goal {name}: {} at {}, {n} runs", show(&runs), short(&tip)),
    })
}

/// Commands and gate steps that take much of the time and that no goal names.
fn slow_commands(
    svc: &Service<'_>,
    repo_root: &str,
    goals: &[Goal],
    notes: &mut Vec<String>,
) -> Result<()> {
    let since = causes::days_ago(svc, SLOW_DAYS);
    let rows: Vec<(String, u32, i64)> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT what, count(*), SUM(ms) / 60000 FROM (
               SELECT command AS what, ms FROM session_events
                WHERE repo_root = ?1 AND at >= ?2 AND command IS NOT NULL AND ms IS NOT NULL
               UNION ALL
               SELECT 'merge gate: ' || s.step, s.ms FROM gate_steps s
                 JOIN merge_items m ON m.id = s.item_id JOIN boards b ON b.id = m.board_id
                WHERE b.repo_root = ?1 AND s.at >= ?2 AND s.cached = 0)
             GROUP BY what HAVING count(*) >= ?3 AND SUM(ms) >= ?4 * 60000
             ORDER BY SUM(ms) DESC LIMIT 3",
        )?;
        let rows = st.query_map(params![repo_root, since, SLOW_RUNS, SLOW_MINUTES], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    })?;
    let named = |what: &str| {
        let what = what.trim_start_matches("merge gate: ");
        goals.iter().any(|g| {
            g.want.contains(what)
                || g.score
                    .as_ref()
                    .is_some_and(|s| s.command.join(" ").contains(what))
        })
    };
    for (what, runs, minutes) in rows.into_iter().filter(|r| !named(&r.0)) {
        notes.push(clip(
            &format!(
                "`{what}` took {minutes} minutes in {runs} runs over {SLOW_DAYS} days and no goal \
                 is about it; to have it made faster, write a goal with a score command that \
                 times it"
            ),
            400,
        ));
    }
    Ok(())
}

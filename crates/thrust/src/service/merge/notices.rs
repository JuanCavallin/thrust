//! Change notices (design 2026-12-24, doc truth): after a landing, each running task it affects
//! is told in one line. Paths alone decide; no model is called.

use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::state::TaskStatus;
use thrust_git::Git;

use super::gate::RUNNER_SESSION;
use super::runner::{message, short};
use crate::service::{Board, Result, Service, Task, list_boards, list_tasks};

/// How every notice starts; the watch screen finds them by it.
pub(crate) const PREFIX: &str = "main changed:";
/// Paths one notice names before it only counts the rest.
const MAX_PATHS: usize = 5;

/// The changed paths `task` should hear about: inside its write scope, or a doc its text names.
fn affected<'a>(task: &Task, scope: Option<&Scope>, changed: &'a [String]) -> Vec<&'a str> {
    let plan = serde_json::to_string(&task.plan).unwrap_or_default();
    let text = [task.title.as_str(), &task.acceptance, &plan].join("\n");
    changed
        .iter()
        .map(String::as_str)
        .filter(|p| {
            scope.is_some_and(|s| to_repo_path(p).is_ok_and(|p| s.matches(&p)))
                || (p.starts_with("docs/") && text.contains(p))
        })
        .collect()
}

fn line(key: &str, sha: &str, paths: &[&str]) -> String {
    let shown = paths.len().min(MAX_PATHS);
    let mut out = format!(
        "{PREFIX} {key} landed {}: {}",
        short(sha),
        paths[..shown].join(", ")
    );
    if paths.len() > shown {
        out.push_str(&format!(" (+{} more)", paths.len() - shown));
    }
    out
}

/// Tells the claimants of the other running tasks of `board`'s repository what landing `key`
/// (`t0..new`) changed for them.
pub(crate) fn after_landing(
    svc: &Service<'_>,
    board: &Board,
    key: &str,
    t0: &str,
    new: &str,
) -> Result<()> {
    let out = Git::new(&board.repo_root)
        .run(&["diff", "--name-only", "-z", "--no-renames", t0, new, "--"])
        .map_err(super::git_err)?;
    let changed: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    let fold_case = svc.fold_case;
    svc.tx(|tx| {
        for b in list_boards(tx, Some(&board.repo_root), true)? {
            for task in list_tasks(tx, &b.id)? {
                let Some(to) = task.claimed_by.as_deref() else {
                    continue;
                };
                if task.status != TaskStatus::Running {
                    continue;
                }
                let scope = Scope::parse(&task.write_scope, fold_case).ok();
                let paths = affected(&task, scope.as_ref(), &changed);
                if paths.is_empty() {
                    continue;
                }
                message(tx, &b.id, Some(to), &line(key, new, &paths))?;
            }
        }
        Ok(())
    })
}

impl Service<'_> {
    /// The board's last 5 notices, newest first, each led by the task that was told.
    pub fn recent_notices(&self, board_id: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT coalesce(t.key, '?'), substr(m.body, length(?3) + 2)
                 FROM messages m LEFT JOIN tasks t
                   ON t.board_id = m.board_id AND t.claimed_by = m.to_session
                 WHERE m.board_id = ?1 AND m.from_session = ?2
                   AND substr(m.body, 1, length(?3)) = ?3
                 GROUP BY m.id ORDER BY m.id DESC LIMIT 5",
            )?;
            let rows = st.query_map([board_id, RUNNER_SESSION, PREFIX], |r| {
                let line = format!(
                    "told {}: {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                );
                // A path may hold anything a file name can; the screen gets no control bytes.
                Ok(line.chars().filter(|c| !c.is_control()).collect())
            })?;
            Ok(rows.collect::<std::result::Result<_, _>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_five_paths_and_counts_the_rest() {
        let paths = ["a", "b", "c", "d", "e", "f", "g"];
        assert_eq!(
            line("t1", "0123456789abcdef", &paths),
            format!(
                "main changed: t1 landed {}: a, b, c, d, e (+2 more)",
                short("0123456789abcdef")
            )
        );
    }
}

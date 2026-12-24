//! Learned needed pairs (`thrust_core::learned`): the scope misses this repo's boards recorded
//! and the git co-change pairs of its architecture map, merged into the committed
//! `.thrust/learned.json` that `plan lint` reads.
//!
//! A scope miss is any of:
//! - a gate refusal of an edit outside the task's writeScope (`gate-refusals.jsonl` beside the
//!   DB): the scope the task had, and the path it needed;
//! - a `task update --scope` (or board edit) that widened a running task: its scope before, and what was
//!   added (the `widened` entries of `board.edited` events);
//! - a follow-up task proposed from a task (`task propose` from a held task): the proposer's
//!   scope, and the new task's; and a pending `task propose --update --scope`: the task's scope,
//!   and the entries it asks for.
//!
//! Collection only reads; [`refresh`] writes the file, and only when it changes.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;
use thrust_core::learned::{self, LEARNED_FILE, Learned, ScopeMiss};
use thrust_git::RepoId;

use super::{Result, Service};
use crate::hooks::refusals;

/// The learned file at `root`, when it exists and parses.
pub fn load(root: &Path) -> Option<Learned> {
    let text = std::fs::read_to_string(root.join(LEARNED_FILE)).ok()?;
    learned::parse(&text).ok()
}

/// `path` relative to `base` with `/` separators, when it lies inside it.
pub(crate) fn relative(path: &str, base: &str) -> Option<String> {
    let norm = |s: &str| s.replace('\\', "/").trim_end_matches('/').to_owned();
    let (p, b) = (norm(path), norm(base));
    if b.is_empty() {
        return None;
    }
    let rest = if cfg!(windows) {
        p.get(..b.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(&b))
            .then(|| &p[b.len()..])
    } else {
        p.strip_prefix(&b)
    }?;
    rest.strip_prefix('/')
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
}

/// A refused path made repo-relative: against the task's worktree, else the repo's checkout,
/// else past a `.thrust/worktrees/<name>/` segment. `None` for anything else.
pub(super) fn refused_path(input: &str, worktree: Option<&str>, toplevel: &Path) -> Option<String> {
    if let Some(r) = worktree.and_then(|w| relative(input, w)) {
        return Some(r);
    }
    if let Some(r) = relative(input, &toplevel.to_string_lossy()) {
        return Some(r);
    }
    let p = input.replace('\\', "/");
    let i = p.find("/.thrust/worktrees/")?;
    let after = &p[i + "/.thrust/worktrees/".len()..];
    after.split_once('/').map(|(_, r)| r.to_owned())
}

/// The task id an out-of-scope deny names: `... outside the writeScope of task <id> (...`.
pub(super) fn refused_task(reason: &str) -> Option<&str> {
    let rest = reason.split_once("outside the writeScope of task ")?.1;
    rest.split_whitespace().next()
}

fn str_list(v: Option<&str>) -> Vec<String> {
    v.and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

impl Service<'_> {
    /// Every scope miss recorded for the repo `repo_key` (`toplevel` makes refused paths
    /// relative). Misses with nothing needed are left out.
    pub fn scope_misses(&self, repo_key: &str, toplevel: &Path) -> Result<Vec<ScopeMiss>> {
        let mut out = Vec::new();
        // Scopes by task id, and by (board, key), for the repo's tasks.
        let (by_id, by_key, edits, proposals) = self.read(|c| {
            let mut st = c.prepare(
                "SELECT t.id, t.board_id, t.key, t.write_scope_json, t.review_worktree
                 FROM tasks t JOIN boards b ON b.id = t.board_id WHERE b.repo_root = ?1",
            )?;
            let rows = st
                .query_map([repo_key], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut by_id: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
            let mut by_key: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
            for (id, board, key, scope, wt) in rows {
                let scope = str_list(Some(&scope));
                by_key.insert((board, key), scope.clone());
                by_id.insert(id, (scope, wt));
            }
            let mut st = c.prepare(
                "SELECT e.board_id, e.data_json FROM events e JOIN boards b ON b.id = e.board_id
                 WHERE b.repo_root = ?1 AND e.type = 'board.edited' ORDER BY e.board_id, e.seq",
            )?;
            let edits = st
                .query_map([repo_key], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut st = c.prepare(
                "SELECT p.op, p.task_id, p.proposed_from_task, p.write_scope_json, p.status
                 FROM task_proposals p JOIN boards b ON b.id = p.board_id
                 WHERE b.repo_root = ?1 ORDER BY p.created_at, p.id",
            )?;
            let proposals = st
                .query_map([repo_key], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok((by_id, by_key, edits, proposals))
        })?;

        // Widened scopes.
        for (board, data) in edits {
            let Ok(v) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            for w in v
                .get("widened")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(key) = w.get("task").and_then(Value::as_str) else {
                    continue;
                };
                let added: Vec<String> = w
                    .get("added")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                let Some(now) = by_key.get(&(board.clone(), key.to_owned())) else {
                    continue;
                };
                let before: Vec<String> =
                    now.iter().filter(|g| !added.contains(g)).cloned().collect();
                if !before.is_empty() && !added.is_empty() {
                    out.push(ScopeMiss {
                        scope: before,
                        needed: added,
                    });
                }
            }
        }

        // Follow-up tasks and pending scope requests.
        for (op, task, from, scope, status) in proposals {
            if matches!(status.as_str(), "dismissed" | "duplicate") {
                continue;
            }
            let wanted = str_list(scope.as_deref());
            let (owner, needed) = match op.as_str() {
                "add" => (from, wanted),
                // An accepted update already shows as a widened edit.
                "update" if status == "proposed" => {
                    let have = task
                        .as_ref()
                        .and_then(|t| by_id.get(t))
                        .map(|(s, _)| s.clone())
                        .unwrap_or_default();
                    (
                        task,
                        wanted.into_iter().filter(|g| !have.contains(g)).collect(),
                    )
                }
                _ => continue,
            };
            let Some((scope, _)) = owner.as_ref().and_then(|t| by_id.get(t)) else {
                continue;
            };
            if !scope.is_empty() && !needed.is_empty() {
                out.push(ScopeMiss {
                    scope: scope.clone(),
                    needed,
                });
            }
        }

        // Gate refusals of edits outside the scope.
        for r in refusals::read(self.store().path()) {
            if r.kind != refusals::Kind::Denied || matches!(r.tool.as_str(), "Bash" | "PowerShell")
            {
                continue;
            }
            let Some(id) = refused_task(&r.reason) else {
                continue;
            };
            let Some((scope, wt)) = by_id.get(id) else {
                continue;
            };
            let Some(path) = refused_path(&r.input, wt.as_deref(), toplevel) else {
                continue;
            };
            out.push(ScopeMiss {
                scope: scope.clone(),
                needed: vec![path],
            });
        }
        Ok(out)
    }

    /// The learned pairs for `repo`: its scope misses and its cached map's co-change pairs,
    /// merged with the committed file. Reads only.
    pub fn learned_pairs(&self, repo: &RepoId) -> Result<Learned> {
        let misses = self.scope_misses(&repo.key, &repo.toplevel)?;
        let cochange = self
            .arch_map_cached(&repo.toplevel)?
            .map(|m| m.coupling)
            .unwrap_or_default();
        let prior = load(&repo.toplevel).unwrap_or_default();
        Ok(learned::build(&misses, &cochange, &prior))
    }

    /// [`Service::learned_pairs`], written to `<toplevel>/.thrust/learned.json` when it differs
    /// from what is there. Returns the pairs and whether the file changed.
    pub fn refresh_learned(&self, repo: &RepoId) -> Result<(Learned, bool)> {
        let l = self.learned_pairs(repo)?;
        let path = repo.toplevel.join(LEARNED_FILE);
        let text = learned::render(&l);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
            return Ok((l, false));
        }
        let io = |e: std::io::Error| {
            super::BoardError::new(
                super::Code::Unavailable,
                format!("cannot write {}: {e}", path.display()),
            )
        };
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(io)?;
        }
        std::fs::write(&path, &text).map_err(io)?;
        Ok((l, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_paths_become_repo_relative() {
        let top = Path::new("/r/repo");
        assert_eq!(
            refused_path(
                "/r/repo/.thrust/worktrees/a/src/x.rs",
                Some("/r/repo/.thrust/worktrees/a"),
                top
            )
            .as_deref(),
            Some("src/x.rs")
        );
        assert_eq!(
            refused_path("/r/repo/src/y.rs", None, top).as_deref(),
            Some("src/y.rs")
        );
        assert_eq!(
            refused_path("/elsewhere/.thrust/worktrees/b/docs/z.md", None, top).as_deref(),
            Some("docs/z.md")
        );
        assert_eq!(refused_path("/tmp/out.txt", None, top), None);
        assert_eq!(
            refused_task("thrust gate: x is outside the writeScope of task t_1 (src/a.rs). To"),
            Some("t_1")
        );
    }
}

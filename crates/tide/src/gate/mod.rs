//! The scope gate (spec §6): `tide hook PreToolUse` for Edit, Write, MultiEdit, NotebookEdit,
//! Bash and PowerShell. It decides only for workers (sessions holding a running task); for
//! anyone else it has no opinion and Claude Code's own permission flow runs.
//!
//! [`decide`] is pure: [`GateCtx`] carries every fact it needs (held tasks, the worktree, the
//! agent binding), loaded by [`load`] without spawning git, so the hook stays in its 30 ms
//! budget.
//!
//! Interactive: inside scope is no opinion, outside is deny, an unknown shell command or an
//! internal error is no opinion (logged). Headless (`TIDE_HEADLESS=1`): only a decided allow
//! allows; no opinion from a worker, unknown shell, any error and a missing DB all deny.

pub mod contain;
pub mod hot;
pub mod shell;

use std::path::{Path, PathBuf};

use serde_json::Value;
use tide_core::scope::Scope;

use crate::service::Task;
use shell::{Dialect, ShellVerdict, write_targets};

/// A PreToolUse call as the gate reads it.
#[derive(Debug, Clone)]
pub struct PreToolUse<'a> {
    pub tool_name: &'a str,
    pub tool_input: &'a Value,
    /// The session's cwd: relative targets resolve against it.
    pub cwd: &'a Path,
    /// Set when the call comes from a subagent (Claude Code sends `agent_id` then).
    pub agent_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    NoOpinion,
    Allow,
    Deny(String),
}

/// A task the session holds, with what the gate needs about its board.
#[derive(Debug, Clone)]
pub struct HeldTask {
    pub task: Task,
    /// The board's repo key.
    pub repo_key: String,
}

/// Everything [`decide`] needs.
#[derive(Debug, Clone, Default)]
pub struct GateCtx {
    pub headless: bool,
    /// Running tasks the session holds on open boards. Empty: not a worker.
    pub held: Vec<HeldTask>,
    /// The worktree the call runs in: its toplevel and repo key, `None` outside a repo.
    pub worktree: Option<Worktree>,
    /// Compare paths case-insensitively (the repo's `core.ignorecase`).
    pub fold_case: bool,
    /// The task an `agent_id` was bound to by the Agent hook, if any.
    pub agent_task: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub toplevel: PathBuf,
    pub key: String,
}

/// Tools the gate judges; anything else is not its business.
pub const GATED_TOOLS: [&str; 6] = [
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Bash",
    "PowerShell",
];

/// The targets a call writes: `Ok(None)` for a read-only command, `Err(())` when unknown.
fn targets(input: &PreToolUse<'_>) -> Result<Option<Vec<String>>, String> {
    let field = |k: &str| {
        input
            .tool_input
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let one = |k: &str| {
        field(k)
            .map(|p| Some(vec![p]))
            .ok_or_else(|| format!("{} input has no {k}", input.tool_name))
    };
    match input.tool_name {
        "Edit" | "Write" | "MultiEdit" => one("file_path"),
        "NotebookEdit" => one("notebook_path"),
        "Bash" | "PowerShell" => {
            let cmd = field("command").ok_or("shell input has no command")?;
            let d = if input.tool_name == "Bash" {
                Dialect::Bash
            } else {
                Dialect::PowerShell
            };
            match write_targets(&cmd, d) {
                ShellVerdict::ReadOnly => Ok(None),
                ShellVerdict::Writes(w) => Ok(Some(w)),
                ShellVerdict::Unknown => Err(format!(
                    "cannot tell which files this command writes: {}",
                    crate::cli::output::slice_utf16(&cmd, 200)
                )),
            }
        }
        _ => Err(format!("{} is not a gated tool", input.tool_name)),
    }
}

/// The decision for one call. See the module docs.
pub fn decide(input: &PreToolUse<'_>, ctx: &GateCtx) -> Decision {
    if ctx.held.is_empty() || !GATED_TOOLS.contains(&input.tool_name) {
        return Decision::NoOpinion;
    }
    let pass = || {
        if ctx.headless {
            Decision::Allow
        } else {
            Decision::NoOpinion
        }
    };
    let unsure = |why: String| {
        if ctx.headless {
            Decision::Deny(format!("tide gate: {why}"))
        } else {
            Decision::NoOpinion
        }
    };
    let targets = match targets(input) {
        Ok(None) => return pass(),
        Ok(Some(t)) => t,
        Err(why) => return unsure(why),
    };
    let Some(wt) = &ctx.worktree else {
        return Decision::Deny(
            "tide gate: you hold a task, and this call runs outside any repository".into(),
        );
    };

    // Containment first: a path outside the worktree is denied whatever the task.
    let mut paths = Vec::new();
    for raw in &targets {
        match contain::check(&wt.toplevel, input.cwd, raw, ctx.fold_case) {
            Ok(p) => paths.push((raw.as_str(), p)),
            Err(contain::Deny(why)) => return Decision::Deny(format!("tide gate: {why}")),
        }
    }

    // Which task the call belongs to: the subagent's bound task, else the only one held,
    // else the one whose recorded worktree is this one; else ambiguous.
    let in_repo: Vec<&HeldTask> = ctx.held.iter().filter(|h| h.repo_key == wt.key).collect();
    let task = if let Some(t) = ctx
        .agent_task
        .as_ref()
        .and_then(|id| ctx.held.iter().find(|h| &h.task.id == id))
    {
        Some(t)
    } else if ctx.held.len() == 1 {
        Some(&ctx.held[0])
    } else {
        let by_wt: Vec<&&HeldTask> = in_repo
            .iter()
            .filter(|h| {
                h.task
                    .review_worktree
                    .as_deref()
                    .is_some_and(|w| same_dir(Path::new(w), &wt.toplevel))
            })
            .collect();
        (by_wt.len() == 1).then(|| *by_wt[0])
    };
    let Some(task) = task else {
        let ids: Vec<&str> = ctx.held.iter().map(|h| h.task.id.as_str()).collect();
        return Decision::Deny(format!(
            "tide gate: ambiguous task: this session holds {}; work each task in its own subagent or worktree",
            ids.join(", ")
        ));
    };
    if task.repo_key != wt.key {
        return Decision::Deny(format!(
            "tide gate: task {} belongs to another repository",
            task.task.id
        ));
    }
    let scope = match Scope::parse(&task.task.write_scope, ctx.fold_case) {
        Ok(s) => s,
        Err(e) => {
            return unsure(format!(
                "task {} has an unreadable scope: {e}",
                task.task.id
            ));
        }
    };
    let shown = task.task.write_scope.join(", ");
    for (raw, p) in &paths {
        if !scope.matches(p) {
            return Decision::Deny(format!(
                "tide gate: {raw} is outside the writeScope of task {} ({shown})",
                task.task.id
            ));
        }
        if hot::is_hot(p.as_str()) {
            let exists = wt.toplevel.join(p.as_str()).exists();
            if !hot::granted(&scope, p, exists) {
                return Decision::Deny(format!(
                    "tide gate: {raw} is a shared manifest or lockfile; only a task whose writeScope names it literally may change it (task {} has {shown})",
                    task.task.id
                ));
            }
        }
    }
    pass()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        let s = contain::strip_verbatim(p.to_path_buf())
            .display()
            .to_string()
            .replace('\\', "/");
        let s = s.trim_end_matches('/').to_owned();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    n(a) == n(b)
}

/// Where `cwd` sits in git, read from the files git would read, without spawning it: the
/// nearest `.git` (a directory, or a file naming the worktree's gitdir), its common dir and
/// `core.ignorecase`. `None` when there is no `.git` above, or when git's discovery could
/// differ (`GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR` set): the caller then asks git.
pub fn discover(cwd: &Path) -> Option<(Worktree, bool)> {
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"]
        .iter()
        .any(|k| std::env::var_os(k).is_some())
    {
        return None;
    }
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        let dot = d.join(".git");
        if dot.is_dir() {
            return finish(d, &dot);
        }
        if dot.is_file() {
            let text = std::fs::read_to_string(&dot).ok()?;
            let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = d.join(gitdir);
            let common = match std::fs::read_to_string(gitdir.join("commondir")) {
                Ok(c) => gitdir.join(c.trim()),
                Err(_) => gitdir,
            };
            return finish(d, &common);
        }
        dir = d.parent();
    }
    None
}

fn finish(top: &Path, common: &Path) -> Option<(Worktree, bool)> {
    let common = contain::strip_verbatim(std::fs::canonicalize(common).ok()?);
    let toplevel = contain::strip_verbatim(std::fs::canonicalize(top).ok()?);
    let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
    Some((
        Worktree {
            toplevel,
            key: tide_git::normalize_repo_path(&common.to_string_lossy(), cfg!(windows)),
        },
        ignorecase(&config),
    ))
}

/// `core.ignorecase` from a git config file: the last value in a `[core]` section wins.
fn ignorecase(config: &str) -> bool {
    let mut in_core = false;
    let mut value = false;
    for line in config.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_core = l
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .eq_ignore_ascii_case("core");
            continue;
        }
        if !in_core {
            continue;
        }
        if let Some((k, v)) = l.split_once('=')
            && k.trim().eq_ignore_ascii_case("ignorecase")
        {
            let v = v.split(['#', ';']).next().unwrap_or("").trim();
            value = matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1");
        } else if l.eq_ignore_ascii_case("ignorecase") {
            value = true;
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignorecase_parsing() {
        assert!(ignorecase("[core]\n\tignorecase = true\n"));
        assert!(!ignorecase("[core]\n\tignorecase = false\n"));
        assert!(!ignorecase("[user]\n\tignorecase = true\n"));
        assert!(ignorecase("[core]\nIgnoreCase=yes ; c\n"));
        assert!(!ignorecase(""));
    }
}

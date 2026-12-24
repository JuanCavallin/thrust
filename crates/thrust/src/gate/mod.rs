//! The scope gate (spec §6): `thrust hook PreToolUse` for Edit, Write, MultiEdit, NotebookEdit,
//! Bash and PowerShell. Interactive, it decides only for workers (sessions holding a running
//! task); for anyone else it has no opinion and Claude Code's own permission flow runs.
//! Headless, a session holding no running task may use only the safe list.
//!
//! [`decide`] is pure: [`GateCtx`] carries every fact it needs (held tasks, the worktree, the
//! agent binding), loaded by [`load`] without spawning git, so the hook stays in its 30 ms
//! budget.
//!
//! Interactive: inside scope is no opinion, outside is deny, an unknown shell command or an
//! internal error is no opinion (logged). Headless (`THRUST_HEADLESS=1`): only a decided allow
//! allows; an unknown shell command, a tool off the safe list, any error and a missing DB all
//! deny.
//!
//! Tiered (`GateCtx::tiered`): a shell command the classifier leaves unknown is resolved by T1
//! ([`tiers`]: declared commands, runner profiles, board commands on the bound task) once the
//! call is bound to one task and is no unbound headless subagent; it then still goes through
//! containment, the scope, protected, hot-file and sub-scope checks for whatever else it writes.
//! A refused shell command names the ways forward (T3, [`tiers::reroute`]).
//!
//! Contained (`GateCtx::contained`, ADR 0001 T2): a shell command T0 and T1 leave unread is
//! [`Decision::Contained`] when it is bound to a task on a worktree board, runs in that task's
//! worktree, points nowhere outside it and names no hard-denied program; the hook then audits
//! the worktree around it (`hooks::audit`) and reverts what it wrote outside the scope.

pub mod contain;
pub mod hot;
pub mod owner;
pub mod rules;
pub mod shell;
pub mod tiers;

use std::path::{Path, PathBuf};

use serde_json::Value;
use thrust_core::scope::{RepoPath, Scope, to_repo_path};

use crate::service::Task;
use shell::{
    Dialect, Own, ShellVerdict, Target, Tier, write_targets, write_targets_own,
    write_targets_tiered,
};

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
    /// An explicit allow, with the reason shown (headless: only a decided allow allows).
    Allow(String),
    Deny(String),
    /// The gate cannot tell: headless denies, interactive logs and has no opinion.
    Unsure(String),
    /// A call the gate cannot read, allowed to run contained (`gate.contained`): the hook
    /// audits the worktree before it (`hooks::audit::before`) and after it, then allows.
    Contained(String),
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
    /// The part of `agent_task`'s write scope its Agent call gave it (`[thrust-scope:...]`).
    pub agent_scope: Option<Vec<String>>,
    /// The argv of the repo's declared commands (`.thrust/commands.json`, the board's verify
    /// and check) for the held tasks: [`tiers::declared`].
    pub declared: Vec<Vec<String>>,
    /// Interactive calls the scope cannot settle go to the learned rules and the tiers
    /// (settings `gate.interactive` is `tiered`).
    pub tiered: bool,
    /// A call the gate cannot read may run contained (settings `gate.contained`).
    pub contained: bool,
    /// The repo's active learned rules ([`tiers::rules`]): loaded for a shell call when the
    /// tiers or T2 are on.
    pub rules: Vec<rules::Rule>,
    /// Repo paths the held tasks' boards' landed scaffolds froze (ADR 0002): no task owns them.
    pub frozen: Vec<String>,
    /// Repo paths no call may write even inside the scope: the files that score an exploration.
    pub sealed: Vec<String>,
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

/// What a call touches: the paths it writes, the paths that must stay inside the worktree
/// (a runner's operands, a formatter's files, a `cd`'s directory), the directories `mkdir`
/// makes and the paths `git add` stages.
#[derive(Default)]
struct Touched {
    writes: Vec<String>,
    within: Vec<String>,
    mkdirs: Vec<String>,
    staged: Vec<String>,
}

impl GateCtx {
    /// The declared commands a refusal may name. Only the tiers allow one: without them, naming
    /// it sends the worker back to a call that is refused again.
    fn allowed_declared(&self) -> &[Vec<String>] {
        if self.tiered { &self.declared } else { &[] }
    }
}

/// What a call touches; `Err` when the gate cannot tell, with the T3 ways forward. The held
/// tasks' own board commands (`<thrust> task done|note|... <id>`) write only the board DB.
/// `bound`: the tiered gate's T1 for the task the call is bound to ([`tiers`]).
fn targets(input: &PreToolUse<'_>, ctx: &GateCtx, bound: Option<&str>) -> Result<Touched, String> {
    let held = &ctx.held;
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
            .map(|p| Touched {
                writes: vec![p],
                ..Touched::default()
            })
            .ok_or_else(|| format!("{} input has no {k}", input.tool_name))
    };
    match input.tool_name {
        "Edit" | "Write" | "MultiEdit" => one("file_path"),
        "NotebookEdit" => one("notebook_path"),
        "Bash" | "PowerShell" => {
            let cmd = field("command").ok_or("shell input has no command")?;
            let ids: Vec<&str> = held.iter().map(|h| h.task.id.as_str()).collect();
            let d = if input.tool_name == "Bash" {
                Dialect::Bash
            } else {
                Dialect::PowerShell
            };
            let exe = std::env::current_exe().ok();
            let own = exe.as_deref().map(|exe| Own { exe, tasks: &ids });
            let verdict = match (bound, &own) {
                (Some(task), _) => write_targets_tiered(
                    &cmd,
                    d,
                    own.as_ref(),
                    &Tier {
                        declared: &ctx.declared,
                        task,
                    },
                ),
                (None, Some(own)) => write_targets_own(&cmd, d, own),
                (None, None) => write_targets(&cmd, d),
            };
            match verdict {
                ShellVerdict::ReadOnly => Ok(Touched::default()),
                ShellVerdict::Writes(w) => {
                    let mut out = Touched::default();
                    for t in w {
                        match t {
                            Target::Path(p) => out.writes.push(p),
                            Target::Within(p) => out.within.push(p),
                            Target::MkDir(p) => out.mkdirs.push(p),
                            Target::Staged(p) => out.staged.push(p),
                            Target::Into { dest, names } => {
                                out.writes.extend(into_targets(input.cwd, &dest, &names)?)
                            }
                        }
                    }
                    Ok(out)
                }
                ShellVerdict::Unknown => Err(format!(
                    "cannot tell which files this command writes: {}. Run plain commands the gate can read (no `-c`/`eval`/scripts, no variables or temp-file redirects in a writer); cargo build/test/clippy/fmt, rustfmt, read-only git, `git add <paths in scope>`, `git commit -m`, ls/cat/grep/wc and `thrust task ...` on your own task pass.{}",
                    crate::cli::output::slice_utf16(&cmd, 200),
                    tiers::reroute(
                        &cmd,
                        d,
                        ctx.allowed_declared(),
                        bound.or(ids.first().copied()).unwrap_or("<id>"),
                        ctx.headless,
                    ),
                )),
            }
        }
        _ => Err(format!("{} is not a gated tool", input.tool_name)),
    }
}

/// What `cp`/`mv` of `names` into `dest` writes: each `dest/<name>` when `dest` is a
/// directory or ends with a separator, else `dest` itself (one source only).
fn into_targets(cwd: &Path, dest: &str, names: &[String]) -> Result<Vec<String>, String> {
    let native = if cfg!(windows) {
        dest.replace('/', "\\")
    } else {
        dest.to_owned()
    };
    let is_dir = dest.ends_with(['/', '\\']) || cwd.join(&native).is_dir();
    if is_dir {
        let base = dest.trim_end_matches(['/', '\\']);
        return Ok(names.iter().map(|n| format!("{base}/{n}")).collect());
    }
    if names.len() != 1 {
        return Err(format!(
            "{dest}: several sources into what is not a directory"
        ));
    }
    // `dest` may become a directory before the copy runs (`mkdir d && cp x d`, or a file
    // removed and remade as one): judge both what it names and what it would hold.
    Ok(vec![dest.to_owned(), format!("{dest}/{}", names[0])])
}

/// Which task a call in `wt` belongs to: the subagent's bound task, else the only one held,
/// else the one whose recorded worktree is this one; `None` when ambiguous.
fn bound_task<'a>(ctx: &'a GateCtx, wt: &Worktree) -> Option<&'a HeldTask> {
    if let Some(t) = ctx
        .agent_task
        .as_ref()
        .and_then(|id| ctx.held.iter().find(|h| &h.task.id == id))
    {
        return Some(t);
    }
    if ctx.held.len() == 1 {
        return Some(&ctx.held[0]);
    }
    let by_wt: Vec<&HeldTask> = ctx
        .held
        .iter()
        .filter(|h| h.repo_key == wt.key)
        .filter(|h| {
            h.task
                .review_worktree
                .as_deref()
                .is_some_and(|w| same_dir(Path::new(w), &wt.toplevel))
        })
        .collect();
    (by_wt.len() == 1).then(|| by_wt[0])
}

/// Headless, a subagent that writes must be bound to its part of the task.
fn unbound_subagent(task: &HeldTask) -> Decision {
    Decision::Deny(format!(
        "thrust gate: a subagent that writes needs its own part of task {id}: dispatch it with `[thrust-task:{id}] [thrust-scope:<globs>]` in its prompt, globs inside {shown} and disjoint from other writing subagents; or make this edit yourself",
        id = task.task.id,
        shown = task.task.write_scope.join(", ")
    ))
}

/// A shell call neither T0 nor T1 could read: T2 when it may run contained ([`contained`]),
/// else undecided with `why` (and, with `gate.contained` on, why T2 refused it).
fn unread(input: &PreToolUse<'_>, ctx: &GateCtx, why: String) -> Decision {
    if let Some(d) = learned(input, ctx) {
        return d;
    }
    match contained(input, ctx) {
        Ok(reason) => Decision::Contained(reason),
        Err(no) if ctx.contained => Decision::Unsure(format!("{why} Not run contained: {no}.")),
        Err(_) => Decision::Unsure(why),
    }
}

/// T1's learned rules ([`rules`], [`tiers::learned`]) for a shell call T0 could not read, bound
/// to one task of this repository: a pinned shape is denied; a promoted one skips the prompt
/// when it could run contained ([`containable`]) but is still [`Decision::Contained`], so the
/// audit and its `gate_runs` row stay. Applies with the tiers or T2 on. A learned allow
/// applies to headless sessions only, an interactive one honours it when a person pinned it
/// (a person is there to be asked; T2 still audits the call when `gate.contained` is on).
fn learned(input: &PreToolUse<'_>, ctx: &GateCtx) -> Option<Decision> {
    if ctx.rules.is_empty() || !matches!(input.tool_name, "Bash" | "PowerShell") {
        return None;
    }
    let wt = ctx.worktree.as_ref()?;
    let task = bound_task(ctx, wt).filter(|t| t.repo_key == wt.key)?;
    let root = match task.task.review_worktree.as_deref().map(PathBuf::from) {
        Some(p) if p.is_dir() => p,
        _ => wt.toplevel.clone(),
    };
    let scope = Scope::parse(&task.task.write_scope, ctx.fold_case).ok()?;
    let cmd = input.tool_input.get("command").and_then(Value::as_str)?;
    let d = if input.tool_name == "Bash" {
        Dialect::Bash
    } else {
        Dialect::PowerShell
    };
    let (rule, shape) = tiers::learned(&ctx.rules, cmd, d, &scope, &root)?;
    match rule.verdict.as_str() {
        "deny" => Some(Decision::Deny(format!(
            "thrust gate: learned rule {id} denies commands shaped `{shape}`: contained runs of it wrote outside the writeScope.{t3}",
            id = rule.id,
            t3 = tiers::reroute(cmd, d, ctx.allowed_declared(), &task.task.id, ctx.headless)
        ))),
        "allow" if ctx.headless || rule.pinned => containable(input, ctx).ok().map(|_| {
            let how = if rule.pinned {
                "pinned"
            } else {
                "promoted after clean contained runs across tasks"
            };
            Decision::Contained(format!(
                "thrust gate: learned rule {id} allows commands shaped `{shape}` (T1: {how}); the run is still audited",
                id = rule.id
            ))
        }),
        _ => None,
    }
}

/// The task a contained call runs for and its worktree, the root the audit snapshots: the
/// bound task of this repository, on a worktree board (it has a thrust branch), with its
/// recorded worktree being the one the call runs in.
pub fn contained_task(ctx: &GateCtx) -> Result<(&HeldTask, PathBuf), String> {
    let wt = ctx
        .worktree
        .as_ref()
        .ok_or("the call runs outside any repository")?;
    let task = bound_task(ctx, wt)
        .filter(|t| t.repo_key == wt.key)
        .ok_or("the call is not bound to one task of this repository")?;
    let on_worktree_board = task
        .task
        .review_branch
        .as_deref()
        .is_some_and(crate::service::merge::is_thrust_branch);
    match task.task.review_worktree.as_deref().map(PathBuf::from) {
        Some(p) if on_worktree_board && p.is_dir() && same_dir(&p, &wt.toplevel) => Ok((task, p)),
        _ => Err(format!(
            "task {} is not on a worktree board, or this is not its worktree",
            task.task.id
        )),
    }
}

/// Whether `raw` (from `cwd`) resolves inside the worktree at `root`, the root itself allowed.
fn within(root: &Path, cwd: &Path, raw: &str, fold: bool) -> bool {
    let probe = format!("{}/thrust-gate-probe", raw.trim_end_matches(['/', '\\']));
    contain::check(root, cwd, &probe, fold).is_ok()
}

/// Whether removing or moving `raw` (from `cwd`) leaves the worktree root in place: it names
/// something strictly inside (a trailing glob names its directory's contents).
fn strictly_inside(root: &Path, cwd: &Path, raw: &str, fold: bool) -> bool {
    let t = raw.trim_end_matches(['/', '\\']);
    if t.is_empty() {
        return false;
    }
    let (dir, last) = match t.rfind(['/', '\\']) {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => ("", t),
    };
    let target = if last.contains(['*', '?', '[']) {
        if dir.is_empty() && t.starts_with(['/', '\\']) {
            return false;
        }
        if dir.is_empty() { "." } else { dir }
    } else {
        t
    };
    // The worktree itself, or a path that dodges the check, is not "inside".
    contain::check(root, cwd, target, fold).is_ok()
}

/// The words of `w` that look like paths, as `within` should judge them: a quoted script's
/// absolute paths, an `--opt=<path>` value, a `-o/path` flag's path.
fn path_words(w: &str) -> Vec<&str> {
    let looks = |p: &str| {
        let b = p.as_bytes();
        p.contains(['/', '\\'])
            || p.starts_with(['.', '~'])
            || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
    };
    w.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\'' | '"' | '(' | ')' | ',' | ';' | '=' | '[' | ']' | '{' | '}' | '<' | '>' | '|'
            )
    })
    .filter(|p| !p.is_empty())
    .filter_map(|p| {
        if p.starts_with('-') {
            p.find(['/', '\\', '~']).map(|i| &p[i..])
        } else {
            looks(p).then_some(p)
        }
    })
    .collect()
}

/// T2 (ADR 0001): whether a shell call T0 and T1 left unread may run contained, with the
/// reason shown; `Err` says why not. It needs `gate.contained`, a foreground call, a task on a
/// worktree board run in its own worktree (a headless subagent bound to it), a cwd and every
/// path-looking word inside that worktree, and no program on the hard-deny list
/// ([`tiers::hard_deny`]).
fn contained(input: &PreToolUse<'_>, ctx: &GateCtx) -> Result<String, String> {
    if !ctx.contained {
        return Err("gate.contained is off".into());
    }
    containable(input, ctx)
}

/// [`contained`] without the `gate.contained` switch: whether the call could run contained.
fn containable(input: &PreToolUse<'_>, ctx: &GateCtx) -> Result<String, String> {
    if !matches!(input.tool_name, "Bash" | "PowerShell") {
        return Err(format!("{} is not a shell call", input.tool_name));
    }
    if input
        .tool_input
        .get("run_in_background")
        .is_some_and(|v| !v.is_null() && *v != Value::Bool(false))
    {
        return Err("a background command outlives the audit".into());
    }
    if input.agent_id.is_some() && ctx.agent_task.is_none() {
        return Err("a subagent not bound to the task may not write".into());
    }
    let (task, root) = contained_task(ctx)?;
    let fold = ctx.fold_case;
    if !within(&root, input.cwd, ".", fold) {
        return Err(format!(
            "the cwd is not inside the worktree {}",
            root.display()
        ));
    }
    let cmd = input
        .tool_input
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("");
    let d = if input.tool_name == "Bash" {
        Dialect::Bash
    } else {
        Dialect::PowerShell
    };
    let cmds = shell::simple_commands(cmd, d).ok_or(
        "it is not plain commands (a substitution, subshell, variable or `&` background job)",
    )?;
    let outside = |p: &str| format!("{p} resolves outside the worktree or into a protected path");
    for c in &cmds {
        // The program: a relative path (`./gen.sh`) must be in the worktree; an installed one
        // (`python`, `/usr/bin/env`) is not judged here.
        let prog = c.words.iter().position(|w| {
            d == Dialect::PowerShell
                || !w.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                })
        });
        for (i, w) in c.words.iter().enumerate() {
            if Some(i) == prog {
                let b = w.as_bytes();
                let absolute = w.starts_with(['/', '\\'])
                    || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
                if w.contains(['/', '\\']) && !absolute && !within(&root, input.cwd, w, fold) {
                    return Err(outside(w));
                }
                continue;
            }
            for p in path_words(w) {
                if !within(&root, input.cwd, p, fold) {
                    return Err(outside(p));
                }
            }
        }
        for r in &c.redirects {
            if !within(&root, input.cwd, r, fold) {
                return Err(outside(r));
            }
        }
    }
    if let Some(why) = tiers::hard_deny(cmd, &cmds, &|p| strictly_inside(&root, input.cwd, p, fold))
    {
        return Err(format!("{why} is on the hard-deny list"));
    }
    Ok(format!(
        "thrust gate: run contained (ADR 0001, T2): the gate cannot read this command, so it runs in task {id}'s worktree and whatever it newly changes outside the writeScope ({shown}) and scratch is reverted afterwards",
        id = task.task.id,
        shown = task.task.write_scope.join(", ")
    ))
}

/// The decision for one call. See the module docs.
pub fn decide(input: &PreToolUse<'_>, ctx: &GateCtx) -> Decision {
    if ctx.held.is_empty() {
        // Headless, only an explicit allow allows (spec §10.3): a session holding no running
        // task (never claimed, or blocked mid-session) may not fall back to Claude Code's own
        // permissions for a tool that could write.
        let gated = GATED_TOOLS.contains(&input.tool_name);
        if ctx.headless && board_mcp_tool(input.tool_name) {
            return board_tool_allow();
        }
        return if ctx.headless && (gated || !headless_safe(input.tool_name)) {
            Decision::Deny(format!(
                "thrust gate: this session holds no running task, so {} is not allowed headless",
                if input.tool_name.is_empty() {
                    "(no tool name)"
                } else {
                    input.tool_name
                }
            ))
        } else {
            Decision::NoOpinion
        };
    }
    let pass = |why: &str| {
        if ctx.headless {
            Decision::Allow(why.to_owned())
        } else {
            Decision::NoOpinion
        }
    };
    if !GATED_TOOLS.contains(&input.tool_name) {
        // Headless, a worker runs only tools known not to write: anything else (Monitor, an
        // MCP server's write tools, a tool added later) could write outside its scope.
        if ctx.headless && board_mcp_tool(input.tool_name) {
            return board_tool_allow();
        }
        return if !ctx.headless || headless_safe(input.tool_name) {
            Decision::NoOpinion
        } else {
            Decision::Unsure(format!(
                "{} is not a tool a headless worker may use",
                if input.tool_name.is_empty() {
                    "(no tool name)"
                } else {
                    input.tool_name
                }
            ))
        };
    }
    let shell = matches!(input.tool_name, "Bash" | "PowerShell");
    // T1 resolved the call: a refusal still names the ways forward.
    let mut tier_task: Option<&str> = None;
    let touched = match targets(input, ctx, None) {
        Ok(t) => t,
        Err(why) if !shell => return Decision::Unsure(why),
        Err(why) if !ctx.tiered => return unread(input, ctx, why),
        Err(why) => {
            // The tiers apply only to a call bound to one task of this repository, and never
            // for a headless subagent that is not bound to it (it may not write at all).
            let Some(task) = ctx
                .worktree
                .as_ref()
                .and_then(|wt| bound_task(ctx, wt).filter(|t| t.repo_key == wt.key))
            else {
                return unread(input, ctx, why);
            };
            if ctx.headless && input.agent_id.is_some() && ctx.agent_task.is_none() {
                return unbound_subagent(task);
            }
            match targets(input, ctx, Some(&task.task.id)) {
                Ok(t) => {
                    tier_task = Some(task.task.id.as_str());
                    t
                }
                Err(why) => return unread(input, ctx, why),
            }
        }
    };
    if touched.writes.is_empty()
        && touched.within.is_empty()
        && touched.mkdirs.is_empty()
        && touched.staged.is_empty()
    {
        return pass(if tier_task.is_some() {
            "a board command on the bound task"
        } else {
            "a command that writes no file"
        });
    }
    let targets = touched.writes;
    let Some(wt) = &ctx.worktree else {
        return Decision::Unsure(
            "you hold a task, and this call runs outside any repository".into(),
        );
    };

    let task = bound_task(ctx, wt);
    let Some(task) = task else {
        let ids: Vec<&str> = ctx.held.iter().map(|h| h.task.id.as_str()).collect();
        return Decision::Deny(format!(
            "thrust gate: ambiguous task: this session holds {}; work each task in its own subagent or worktree",
            ids.join(", ")
        ));
    };
    if task.repo_key != wt.key {
        return Decision::Deny(format!(
            "thrust gate: task {} belongs to another repository",
            task.task.id
        ));
    }
    // The containment root: the task's recorded worktree when it has one, else the toplevel
    // of the call's cwd.
    let root = match task.task.review_worktree.as_deref().map(PathBuf::from) {
        Some(p) if p.is_dir() => p,
        // A recorded worktree that is gone: headless, the gate cannot say where the task
        // may write.
        Some(p) => {
            if ctx.headless {
                return Decision::Unsure(format!(
                    "task {}'s recorded worktree {} no longer exists",
                    task.task.id,
                    p.display()
                ));
            }
            wt.toplevel.clone()
        }
        None => wt.toplevel.clone(),
    };

    // Containment: a path outside the worktree is denied whatever the scope.
    let mut paths = Vec::new();
    // A runner's operands only need to stay inside: checked as a child of themselves, so the
    // worktree root (`.`) and existing files pass the "strictly inside" test.
    for raw in &touched.within {
        let probe = format!(
            "{}/{}",
            raw.trim_end_matches(['/', '\\']),
            "thrust-gate-probe"
        );
        match contain::check(&root, input.cwd, &probe, ctx.fold_case) {
            Ok(_) => {}
            Err(contain::Refusal::Deny(_)) => {
                let t3 = tier_task
                    .map(|id| {
                        let cmd = input
                            .tool_input
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let d = if input.tool_name == "Bash" {
                            Dialect::Bash
                        } else {
                            Dialect::PowerShell
                        };
                        tiers::reroute(cmd, d, ctx.allowed_declared(), id, ctx.headless)
                    })
                    .unwrap_or_default();
                return Decision::Deny(format!(
                    "thrust gate: {raw} is outside the worktree {}: a runner, formatter, declared command or `cd` may only be pointed inside it; run it from inside the worktree.{t3}",
                    root.display()
                ));
            }
            Err(contain::Refusal::Error(why)) => return Decision::Unsure(why),
        }
    }
    // `mkdir` inside the worktree: an empty directory never lands (git tracks files only), and
    // what is later written into it is judged on its own. Protected directories stay denied.
    for raw in &touched.mkdirs {
        match contain::check(&root, input.cwd, raw, ctx.fold_case) {
            Ok(p) => {
                if let Some(seg) = contain::protected_segment(p.as_str(), ctx.fold_case) {
                    return Decision::Deny(format!(
                        "thrust gate: {raw} is protected ({seg}): no worker may create it"
                    ));
                }
            }
            Err(contain::Refusal::Deny(why)) => {
                return Decision::Deny(format!("thrust gate: {why}"));
            }
            Err(contain::Refusal::Error(why)) => return Decision::Unsure(why),
        }
    }
    if targets.is_empty() && touched.staged.is_empty() {
        return pass(if tier_task.is_some() {
            "a declared command or runner profile run inside the worktree"
        } else {
            "a command that writes no file"
        });
    }
    let staged = touched.staged.iter().map(|r| (r, true));
    for (raw, stage) in targets.iter().map(|r| (r, false)).chain(staged) {
        match contain::check(&root, input.cwd, raw, ctx.fold_case) {
            Ok(p) => paths.push((raw.as_str(), p, stage)),
            Err(contain::Refusal::Deny(why)) => {
                let hint = if why.contains("outside the worktree") {
                    ". Write only inside the worktree; to see command output pipe it (`| tail -n 50`, `| grep ...`) instead of redirecting it to a file there"
                } else {
                    ""
                };
                return Decision::Deny(format!("thrust gate: {why}{hint}"));
            }
            Err(contain::Refusal::Error(why)) => return Decision::Unsure(why),
        }
    }
    let scope = match Scope::parse(&task.task.write_scope, ctx.fold_case) {
        Ok(s) => s,
        Err(e) => {
            return Decision::Unsure(format!(
                "task {} has an unreadable scope: {e}",
                task.task.id
            ));
        }
    };
    let shown = task.task.write_scope.join(", ");
    // A subagent given part of the task (`[thrust-scope:...]`) writes only there.
    let sub = match (&ctx.agent_scope, input.agent_id) {
        (Some(globs), Some(_)) if ctx.agent_task.as_deref() == Some(task.task.id.as_str()) => {
            match Scope::parse(globs, ctx.fold_case) {
                Ok(s) => Some((s, globs.join(","))),
                Err(e) => return Decision::Unsure(format!("unreadable sub-scope: {e}")),
            }
        }
        _ => None,
    };
    // Headless, parallel writers in one worktree must not collide: a subagent that writes
    // must be bound to the task (its whole scope, or a part of it), which keeps live writers
    // disjoint. Read-only subagents need no tag.
    if ctx.headless && input.agent_id.is_some() && ctx.agent_task.is_none() {
        return unbound_subagent(task);
    }
    for (raw, p, stage) in &paths {
        // A shell command on a directory (`rm -rf docs`, `mv src x`) touches every file in
        // it: judge each one. `git add <dir>` stages only what changed under it.
        let dir = root.join(p.as_str());
        let files = if *stage && dir.is_dir() {
            match changed_files(&root, p) {
                Ok(f) => f,
                Err(why) => return Decision::Unsure(format!("{raw}: {why}")),
            }
        } else if shell && dir.is_dir() {
            match dir_files(&dir, p) {
                Ok(f) => f,
                Err(why) => return Decision::Unsure(format!("{raw}: {why}")),
            }
        } else {
            vec![p.clone()]
        };
        for f in &files {
            if let Some(seg) = contain::protected_segment(f.as_str(), ctx.fold_case) {
                return Decision::Deny(format!(
                    "thrust gate: {raw} holds {f}, which is protected ({seg}): no worker may write it"
                ));
            }
            if sealed(&ctx.sealed, f.as_str(), ctx.fold_case) {
                return Decision::Deny(format!(
                    "thrust gate: {raw} decides this exploration's score, so no variant may change it"
                ));
            }
            // Command output under a scratch directory (`target/`, `tmp/`, ...) never lands
            // unless staged; a staged file is judged like any other.
            if shell && !*stage && tiers::is_scratch(f.as_str()) {
                continue;
            }
            if !scope.matches(f) && ctx.frozen.iter().any(|z| z == f.as_str()) {
                return Decision::Deny(format!(
                    "thrust gate: {raw} was frozen by the board's scaffold: it holds shared contract items no task owns. If task {id} must change it, ask with the `scope_request` tool (`thrust task scope-request {id} --path {f} --kind <kind> --why <why>`)",
                    id = task.task.id
                ));
            }
            if !scope.matches(f) {
                return Decision::Deny(format!(
                    "thrust gate: {raw} is outside the writeScope of task {id} ({shown}). To write it, ask for it: `thrust task scope-request {id} --path {f} --kind mechanical|additive|modifying|breaking --why \"<why>\"` (code grants, defers or routes it to the planner); to keep command output, pipe it (`| tail -n 50`) or redirect it under a scratch directory (`target/`, `tmp/`)",
                    id = task.task.id
                ));
            }
            if let Some((s, globs)) = &sub
                && !s.matches(f)
            {
                return Decision::Deny(format!(
                    "thrust gate: {raw} is outside this subagent's part of task {id} ({globs}); leave it to the subagent or session that owns it",
                    id = task.task.id
                ));
            }
            if hot::is_hot(f.as_str()) {
                let exists = root.join(f.as_str()).exists();
                if !hot::granted(&scope, f, exists) {
                    return Decision::Deny(format!(
                        "thrust gate: {raw} is a shared manifest or lockfile; only a task whose writeScope names it literally may change it (task {id} has {shown}). Ask for it: `thrust task scope-request {id} --path {f} --kind mechanical|additive|modifying|breaking --why \"<why>\"`",
                        id = task.task.id
                    ));
                }
            }
        }
    }
    pass("inside the task's writeScope")
}

/// Whether `path` is one of the sealed files, or under a sealed directory.
pub fn sealed(files: &[String], path: &str, fold_case: bool) -> bool {
    let norm = |s: &str| {
        let s = s.replace('\\', "/");
        let s = s.trim_start_matches("./").trim_end_matches('/').to_owned();
        if fold_case { s.to_lowercase() } else { s }
    };
    let path = norm(path);
    files.iter().map(|f| norm(f)).any(|f| {
        path == f
            || path
                .strip_prefix(f.as_str())
                .is_some_and(|r| r.starts_with('/'))
    })
}

/// Most files a directory target may hold before the gate stops listing them.
const DIR_WALK_MAX: usize = 2000;

/// Every file and directory under `dir` (repo path `base`), without following links.
/// The changed files (tracked changes and untracked files, not ignored ones) under the
/// directory `dir` of the worktree at `root`: what `git add <dir>` stages. Spawns git, so only
/// a `git add` of a directory pays for it.
fn changed_files(root: &Path, dir: &RepoPath) -> Result<Vec<RepoPath>, String> {
    let out = thrust_git::Git::new(root)
        .run(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--",
            dir.as_str(),
        ])
        .map_err(|e| format!("cannot list its changes: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut files = Vec::new();
    for entry in text.split('\0').filter(|e| e.len() > 3) {
        files.push(to_repo_path(&entry[3..]).map_err(|e| e.to_string())?);
        if files.len() > DIR_WALK_MAX {
            return Err(format!("more than {DIR_WALK_MAX} changed files under it"));
        }
    }
    Ok(files)
}

fn dir_files(dir: &Path, base: &RepoPath) -> Result<Vec<RepoPath>, String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), base.as_str().to_owned())];
    while let Some((d, rel)) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("cannot list: {e}"))?;
        for e in entries {
            let e = e.map_err(|e| format!("cannot list: {e}"))?;
            let name = e.file_name().to_string_lossy().into_owned();
            let child = format!("{rel}/{name}");
            let ft = e.file_type().map_err(|e| format!("cannot list: {e}"))?;
            if ft.is_dir() {
                stack.push((e.path(), child.clone()));
            }
            out.push(to_repo_path(&child).map_err(|e| e.to_string())?);
            if out.len() > DIR_WALK_MAX {
                return Err(format!("more than {DIR_WALK_MAX} files under it"));
            }
        }
    }
    Ok(out)
}

/// Tools a headless worker may run without the gate judging them: they write no file.
const HEADLESS_SAFE: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "LS",
    "NotebookRead",
    "TodoWrite",
    "TodoRead",
    "WebFetch",
    "WebSearch",
    "Agent",
    "Task",
    "TaskCreate",
    "TaskUpdate",
    "TaskList",
    "TaskGet",
    "TaskOutput",
    "SendMessage",
    "ToolSearch",
    "Skill",
    "BashOutput",
    "KillShell",
    "KillBash",
    "ExitPlanMode",
    "ListMcpResourcesTool",
    "ReadMcpResourceTool",
];

/// The board's own MCP tools (spec §8): they write the board DB, never the worktree.
const BOARD_MCP_TOOLS: &[&str] = &[
    "board",
    "board_show",
    "board_map",
    "task_claim",
    "task_note",
    "task_done",
    "task_related",
    "task_propose",
    "task_proposals",
    "memory_propose",
    "memory_ls",
    "memory_show",
    "msg_send",
    "msg_inbox",
    // A worker's checks and scope requests: they run the repo's declared commands in its own
    // worktree or write the board DB.
    "run_check",
    "check_output",
    "scope_request",
    "sibling_diff",
];

/// The exact MCP server names thrust's board server runs under.
const BOARD_MCP_SERVERS: &[&str] = &["thrust", "plugin_thrust-board_thrust"];

/// Whether a headless session may call the board MCP tool `name` (the bare name, without the
/// `mcp__<server>__` prefix). The MCP server lists only these to a headless session.
pub fn headless_board_tool(name: &str) -> bool {
    BOARD_MCP_TOOLS.contains(&name)
}

fn headless_safe(tool: &str) -> bool {
    HEADLESS_SAFE.contains(&tool) || board_mcp_tool(tool)
}

/// Headless, a board MCP tool needs an explicit allow: `claude -p` refuses an MCP tool that no
/// permission rule grants, and a worker's settings carry none.
fn board_tool_allow() -> Decision {
    Decision::Allow("thrust gate: a board tool".to_owned())
}

/// `mcp__<server>__<tool>`, where the server is thrust's (`thrust` as `claude mcp add thrust`
/// registers it, or the thrust-board plugin's `thrust` server) and the tool one a headless
/// session may call.
fn board_mcp_tool(tool: &str) -> bool {
    tool.strip_prefix("mcp__")
        .and_then(|rest| rest.rsplit_once("__"))
        .is_some_and(|(server, name)| {
            BOARD_MCP_SERVERS.contains(&server) && BOARD_MCP_TOOLS.contains(&name)
        })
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
            key: thrust_git::normalize_repo_path(&common.to_string_lossy(), cfg!(windows)),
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

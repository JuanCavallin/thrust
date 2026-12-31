//! Worktree mode (spec §4) and its merge queue (spec §5): each task works in its own worktree on
//! its own branch, and `task done` enqueues the branch for a test-gated merge into the board's
//! target branch.

pub mod advance;
pub mod checkup;
pub mod classify;
pub mod conflict;
pub mod gate;
pub mod holds;
pub mod lock;
pub(crate) mod notices;
pub mod pool;
pub mod prefetch;
mod quality;
pub mod queue;
pub mod recover;
pub mod runner;
pub mod satisfied;
pub mod slots;
pub mod trigger;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use thrust_git::{Git, GitError, worktree};
use thrust_store::rusqlite;

pub use queue::{ItemState, MergeItem};
pub use runner::fixes::running::{Joined, join_owed};

use super::{BoardError, Code, Result, Service, WorktreeInfo};

/// Where `task start` puts task worktrees, relative to the main worktree.
pub const WORKTREES_DIR: &str = ".thrust/worktrees";
/// The `info/exclude` line that keeps task worktrees out of `git status`.
pub(crate) const WORKTREES_EXCLUDE: &str = "/.thrust/worktrees/";

pub(crate) fn git_err(e: GitError) -> BoardError {
    BoardError::new(Code::Unavailable, format!("git: {e}"))
}

/// The first 8 characters of a board id's uuid: `b_1234abcd-...` gives `1234abcd`.
pub fn board_short(board_id: &str) -> String {
    board_id
        .strip_prefix("b_")
        .unwrap_or(board_id)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect()
}

/// The branch `task start` creates: `thrust/<boardShort>/<key>`.
pub fn task_branch(board_id: &str, key: &str) -> String {
    format!("thrust/{}/{key}", board_short(board_id))
}

/// Whether thrust made this branch (so thrust may delete it once it lands).
pub fn is_thrust_branch(branch: &str) -> bool {
    branch.starts_with("thrust/")
}

/// The main worktree of the repo `git` runs in (entry 0 of `worktree list`). Listed once per
/// repository and process: git cannot move a main worktree, and the merge runner asks for it
/// several times per task. A cached path that no longer exists is listed again.
pub(crate) fn main_worktree(git: &Git) -> Result<PathBuf> {
    static CACHE: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());
    let common = git.common_dir().map_err(git_err)?;
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, main)) = cache().iter().find(|(c, m)| c == &common && m.is_dir()) {
        return Ok(main.clone());
    }
    let main = worktree::list(git)
        .map_err(git_err)?
        .into_iter()
        .next()
        .map(|w| w.path)
        .ok_or_else(|| BoardError::new(Code::Unavailable, "git listed no worktrees"))?;
    let mut c = cache();
    c.retain(|(k, _)| k != &common);
    c.push((common, main.clone()));
    Ok(main)
}

/// `<common-dir>/info/exclude`.
fn exclude_file(git: &Git) -> Result<PathBuf> {
    Ok(git
        .common_dir()
        .map_err(git_err)?
        .join("info")
        .join("exclude"))
}

/// Appends each of `patterns` missing from `info/exclude`. The file is shared by every worktree
/// of the repo.
pub(crate) fn ensure_excluded(git: &Git, patterns: &[String]) -> Result<()> {
    if patterns.is_empty() {
        return Ok(());
    }
    let file = exclude_file(git)?;
    let io = |e: std::io::Error| {
        BoardError::new(
            Code::Unavailable,
            format!("cannot update {}: {e}", file.display()),
        )
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io(e)),
    };
    let have: Vec<&str> = text.lines().map(str::trim).collect();
    let missing: Vec<&String> = patterns
        .iter()
        .filter(|p| !have.contains(&p.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut out = text.clone();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for p in missing {
        out.push_str(p);
        out.push('\n');
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    std::fs::write(&file, out).map_err(io)
}

/// The SHA a branch points at, or `None` when there is no such branch.
pub(crate) fn branch_sha(git: &Git, branch: &str) -> Result<Option<String>> {
    thrust_git::validate_rev(branch).map_err(git_err)?;
    let full = if branch.starts_with("refs/") {
        branch.to_owned()
    } else {
        format!("refs/heads/{branch}")
    };
    match git.run(&["rev-parse", "--verify", "-q", &format!("{full}^{{commit}}")]) {
        Ok(o) => Ok(Some(o.text().trim().to_owned())),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(e) => Err(git_err(e)),
    }
}

/// The branch checked out at `dir`, or `None` when HEAD is detached.
pub fn current_branch(dir: &Path) -> Option<String> {
    Git::new(dir)
        .run(&["symbolic-ref", "-q", "--short", "HEAD"])
        .ok()
        .map(|o| o.text().trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// What `task done` records for the worktree at `dir` (its toplevel, branch and HEAD).
pub fn worktree_info(dir: &Path) -> Option<WorktreeInfo> {
    let git = Git::new(dir);
    let top = git.run(&["rev-parse", "--show-toplevel"]).ok()?.text();
    let top = PathBuf::from(top.trim());
    // Three reads that do not need each other's answer: asked at the same time.
    std::thread::scope(|s| {
        let main = s.spawn(|| is_main_worktree(&top));
        let branch = s.spawn(|| current_branch(dir));
        let head = git
            .run(&["rev-parse", "HEAD"])
            .ok()
            .map(|o| o.text().trim().to_owned());
        Some(WorktreeInfo {
            // Fails closed, as `is_main_worktree` does.
            main: main.join().unwrap_or(true),
            worktree: top.display().to_string(),
            branch: branch.join().unwrap_or_default(),
            head,
        })
    })
}

/// True when `toplevel` is, or may be, the repository's main worktree (the first
/// `git worktree list` entry). Fails closed: when git cannot list the worktrees or `toplevel`
/// cannot be resolved, it counts as the main checkout, because a wrong "linked" lets the merge
/// drain commit, rebase and reset in the person's own checkout, while a wrong "main" only
/// refuses one `task done`.
pub fn is_main_worktree(toplevel: &Path) -> bool {
    let Ok(list) = thrust_git::worktree::list(&Git::new(toplevel)) else {
        return true;
    };
    let Ok(top) = std::fs::canonicalize(toplevel) else {
        return true;
    };
    list.first().is_some_and(|first| {
        !first.bare && std::fs::canonicalize(&first.path).is_ok_and(|f| f == top)
    })
}

/// Where `task start` puts (or found) a task's worktree.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StartedWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// False when an existing worktree was reused (a fix task, or a second start).
    pub created: bool,
}

/// Creates (or reuses) the worktree of `key` on `branch`, from `base` when the branch is new.
/// With the worktree pool on ([`pool::enabled`]) it leases a pool slot instead of making
/// `.thrust/worktrees/<boardShort>-<key>`: the board is in the name because two boards of one
/// repository often use the same key, and an ended board can leave its folder behind.
pub(crate) fn make_task_worktree(
    git: &Git,
    board_id: &str,
    key: &str,
    branch: &str,
    base: &str,
) -> Result<StartedWorktree> {
    let main = main_worktree(git)?;
    ensure_excluded(git, &[WORKTREES_EXCLUDE.to_owned()])?;
    let path = main
        .join(WORKTREES_DIR)
        .join(format!("{}-{key}", board_short(board_id)));
    let listed = worktree::list(git).map_err(git_err)?;
    if let Some(w) = listed
        .iter()
        .find(|w| !w.prunable && w.branch.as_deref() == Some(branch))
    {
        return Ok(StartedWorktree {
            path: w.path.clone(),
            branch: branch.to_owned(),
            created: false,
        });
    }
    if pool::enabled(&main) {
        return pool::lease(git, &main, branch, base);
    }
    if branch_sha(git, branch)?.is_some() {
        // The branch survived an earlier worktree (released task): check it out again.
        let p = path.to_str().ok_or_else(|| {
            BoardError::new(Code::Invalid, "the worktree path is not valid UTF-8")
        })?;
        git.run_admin(&["worktree", "add", "-q", "--", p, branch])
            .map_err(git_err)?;
    } else {
        worktree::add(git, &path, branch, base).map_err(git_err)?;
    }
    Ok(StartedWorktree {
        path,
        branch: branch.to_owned(),
        created: true,
    })
}

/// Whether a person paused the board (`board pause`), so no new merge gate starts on it: paused,
/// and not by the runner waiting out a plan limit, which holds nothing back from merging.
pub fn held_by_pause(c: &thrust_store::Conn, board: &super::Board) -> Result<bool> {
    use rusqlite::OptionalExtension;
    if board.status != thrust_core::state::BoardStatus::Paused {
        return Ok(false);
    }
    let plan_limit = c
        .query_row(
            "SELECT 1 FROM meta WHERE key = ?1",
            [crate::runner::pause_key(&board.id)],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(!plan_limit)
}

/// Whether a commit subject marks unfinished work: `wip`, `wip: ...`, `WIP(scope): ...`,
/// `[wip] ...` (also the checkpoint commits' `WIP: <key> attempt N`), but not `wipe the cache`.
pub fn is_wip_subject(subject: &str) -> bool {
    let s = subject.trim_start().to_ascii_lowercase();
    if s.starts_with("[wip]") || s.starts_with("(wip)") {
        return true;
    }
    s.strip_prefix("wip").is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(['(', ':', ' ', '-', '!', '.', '/', '['])
    })
}

/// `rev`'s short sha when its commit subject marks unfinished work ([`is_wip_subject`]): the tip
/// of a branch that is not ready to land. Only the sha is returned, never the subject, which is
/// text a session wrote. `None` when `rev` is not WIP or git cannot say.
pub fn wip_tip(git: &Git, rev: &str) -> Option<String> {
    let out = git
        .run(&["log", "-1", "--format=%h%x00%s", rev, "--"])
        .ok()?;
    let text = out.text();
    let (sha, subject) = text.split_once('\0')?;
    is_wip_subject(subject).then(|| sha.trim().to_owned())
}

/// Why the branch of a merge item is not complete work, for `merge status`: its task is not in
/// review (the work may still change) or its tip is a WIP commit.
pub(crate) fn incomplete_reason(
    status: thrust_core::state::TaskStatus,
    worktree: Option<&Path>,
) -> Option<String> {
    use thrust_core::state::TaskStatus;
    if status != TaskStatus::Review && status != TaskStatus::Done {
        return Some(format!("task is {status}, not done"));
    }
    let wt = worktree.filter(|w| w.is_dir())?;
    wip_tip(&Git::new(wt), "HEAD").map(|sha| format!("the branch tip {sha} is a WIP commit"))
}

/// The `meta` key holding the target commit task `task_id`'s branch was made from: what the
/// merge queue measures "changed on the target since" against ([`holds`]).
pub(crate) fn base_key(task_id: &str) -> String {
    format!("task.base:{task_id}")
}

/// The commit recorded for `task_id` by [`Service::start_task`], if any.
pub fn recorded_base(c: &thrust_store::Conn, task_id: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(c.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        [base_key(task_id)],
        |r| r.get(0),
    )
    .optional()?)
}

/// A task's branch starts from the target's current tip, not from the one it was first made
/// from: when the branch at `wt` holds no work of its own (its tip is an ancestor of `base`) and
/// the worktree is clean, it is moved up to `base`. Returns the commit the branch now forks from
/// the target at (`base` for a branch that holds no work, the old fork point for one that does),
/// or `None` when git cannot say.
pub(crate) fn start_from(wt: &Path, base: &str) -> Option<String> {
    let git = Git::new(wt);
    let head = commit_of(&git, "HEAD").ok()?;
    if head != base
        && worktree::is_ancestor(&git, &head, base).unwrap_or(false)
        && matches!(worktree::is_dirty(wt), Ok(false))
    {
        git.run(&["merge", "--ff-only", "-q", base]).ok()?;
    }
    git.run(&["merge-base", "HEAD", base])
        .ok()
        .map(|o| o.text().trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// What [`catch_up`] did to a task's branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatchUp {
    /// The branch already contains the target's tip.
    Current,
    /// The branch now sits on top of it.
    Moved,
    /// It could not be moved (uncommitted changes, a conflict, another branch); it is unchanged.
    Failed,
}

/// Rebases the task branch checked out at `wt` onto `base`, the target's tip. Untracked files
/// stay; tracked changes that are not committed, or a conflict, leave the branch as it was.
pub(crate) fn catch_up(wt: &Path, branch: Option<&str>, base: &str) -> CatchUp {
    let git = Git::new(wt);
    let on = git.run(&["symbolic-ref", "--short", "-q", "HEAD"]);
    if branch.is_none() || on.ok().map(|o| o.text().trim().to_owned()).as_deref() != branch {
        return CatchUp::Failed;
    }
    match worktree::is_ancestor(&git, base, "HEAD") {
        Ok(true) => return CatchUp::Current,
        Ok(false) if !mid_rebase(wt) => {}
        _ => return CatchUp::Failed,
    }
    if run_ident(
        &git,
        &["-c", "rebase.autoStash=false", "rebase", "-q", base],
    )
    .is_ok()
    {
        return CatchUp::Moved;
    }
    if mid_rebase(wt) {
        let _ = git.run(&["rebase", "--abort"]);
    }
    CatchUp::Failed
}

// ---- git helpers for the merge path (hooks are off in every `Git` call) -------------------------

/// `git rev-parse --verify <rev>^{commit}`.
pub(crate) fn commit_of(git: &Git, rev: &str) -> Result<String> {
    Ok(git
        .run(&["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")])
        .map_err(git_err)?
        .text()
        .trim()
        .to_owned())
}

/// `-c user.name=thrust -c user.email=...` when the repo has no identity, so thrust's own commits
/// (leftovers, staged conflicts, rebases) never fail on a machine without one. An identity once
/// found is remembered for the directory for the rest of the process (a merge rebases on every
/// item); a missing one is asked again.
pub(crate) fn ident(git: &Git) -> Vec<&'static str> {
    static HAS_IDENT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let known = || HAS_IDENT.lock().unwrap_or_else(PoisonError::into_inner);
    if known().iter().any(|d| d == git.cwd()) {
        return Vec::new();
    }
    match git.run(&["config", "--get", "user.email"]) {
        Ok(_) => {
            known().push(git.cwd().to_path_buf());
            Vec::new()
        }
        Err(_) => vec![
            "-c",
            "user.name=thrust",
            "-c",
            "user.email=thrust@localhost",
        ],
    }
}

/// Runs `args` with the identity fallback in front.
pub(crate) fn run_ident(
    git: &Git,
    args: &[&str],
) -> std::result::Result<thrust_git::Output, GitError> {
    let mut all = ident(git);
    all.extend_from_slice(args);
    git.run(&all)
}

/// Whether the worktree at `dir` is in the middle of a rebase.
pub(crate) fn mid_rebase(dir: &Path) -> bool {
    let git = Git::new(dir);
    ["rebase-merge", "rebase-apply"].iter().any(|p| {
        git.run(&["rev-parse", "--path-format=absolute", "--git-path", p])
            .map(|o| PathBuf::from(o.text().trim()).exists())
            .unwrap_or(false)
    })
}

/// Paths with unmerged entries in the index.
pub(crate) fn unmerged_paths(git: &Git) -> Vec<String> {
    git.run(&["diff", "--name-only", "--diff-filter=U", "-z"])
        .map(|o| {
            o.stdout
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

// ---- gate steps ---------------------------------------------------------------------------------

/// One step of a merge item's gate, with how long it took.
pub(crate) struct GateStep<'a> {
    pub step: &'a str,
    pub ok: bool,
    pub ms: u64,
    /// Answered from `verify_cache` rather than run.
    pub cached: bool,
    /// JSON: the exit code, the SHA and whatever else the step knows.
    pub detail: serde_json::Value,
}

/// Appends `s` to `gate_steps` for the item `item_id`.
pub(crate) fn record_gate_step(
    tx: &thrust_store::Tx,
    item_id: &str,
    s: &GateStep<'_>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO gate_steps (item_id, step, ok, ms, cached, detail, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            item_id,
            s.step,
            s.ok,
            i64::try_from(s.ms).unwrap_or(i64::MAX),
            s.cached,
            s.detail.to_string(),
            tx.now()
        ],
    )?;
    Ok(())
}

// ---- pause, approve, reject ---------------------------------------------------------------------

fn check_key(board_id: &str) -> String {
    format!("merge_check:{board_id}")
}

/// The command a person set to check merges with before the board's last one
/// (`merge check --related`): an argv with a `{files}` word. `None`: every merge runs the
/// board's verify. Kept in the DB and out of every prompt and evidence row, so a worker cannot
/// aim its work at the tests a merge runs.
pub(crate) fn related_check(c: &thrust_store::Conn, board_id: &str) -> Result<Option<Vec<String>>> {
    use rusqlite::OptionalExtension;
    let v: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [check_key(board_id)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.and_then(|v| serde_json::from_str(&v).ok()))
}

/// Sets (or with `None` clears) the board's [`related_check`].
pub fn set_related_check(svc: &Service<'_>, board_id: &str, argv: Option<&[String]>) -> Result<()> {
    svc.tx(|tx| {
        crate::service::must_board(tx, board_id)?;
        match argv {
            Some(a) => tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![check_key(board_id), serde_json::json!(a).to_string()],
            )?,
            None => tx.execute("DELETE FROM meta WHERE key = ?1", [check_key(board_id)])?,
        };
        Ok(())
    })
}

fn pause_key(board_id: &str) -> String {
    format!("merge_paused:{board_id}")
}

/// The target SHA at which a base-red gate paused the board's merges.
pub(crate) fn paused_at(c: &thrust_store::Conn, board_id: &str) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    Ok(c.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        [pause_key(board_id)],
        |r| r.get(0),
    )
    .optional()?)
}

/// Whether the board's target is still at `sha`, the tip a base-red gate paused its merges at
/// ([`paused_at`]). Once it moved, someone may have fixed the base and merges are gated again.
pub(crate) fn target_still_at(board: &super::Board, sha: &str) -> Result<bool> {
    let now = board
        .target_ref
        .as_deref()
        .map(|t| branch_sha(&Git::new(&board.repo_root), t))
        .transpose()?
        .flatten();
    Ok(now.as_deref() == Some(sha))
}

pub(crate) fn set_paused(tx: &thrust_store::Tx, board_id: &str, t0: Option<&str>) -> Result<()> {
    match t0 {
        Some(t) => tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![pause_key(board_id), t],
        )?,
        None => tx.execute("DELETE FROM meta WHERE key = ?1", [pause_key(board_id)])?,
    };
    Ok(())
}

/// The reason an approved item carries until it lands.
pub(crate) const APPROVED: &str = "approved";
/// The reason of an item a person sent back to the queue (held or stale): a retry, which is
/// not an approval, so a manual-approval board still parks it once it is green.
pub(crate) const RETRY: &str = "retry requested";

/// `thrust merge approve <taskId>`: re-queues the task's item that waits for a person
/// (awaiting approval, held, or stale while its task is still in review). It restarts at
/// validation, since the target may have moved. Approving lifts a base-red pause.
pub fn approve(svc: &Service<'_>, task_id: &str) -> Result<MergeItem> {
    svc.tx(|tx| {
        let it = queue::latest_for_task(tx, task_id)?.ok_or_else(|| {
            BoardError::new(Code::NotFound, format!("no merge item for {task_id}"))
        })?;
        let waiting = match it.state {
            ItemState::AwaitingApproval | ItemState::Held => true,
            ItemState::Stale => {
                crate::service::must_task(tx, task_id)?.status
                    == thrust_core::state::TaskStatus::Review
            }
            _ => false,
        };
        if !waiting {
            return crate::service::err(
                Code::Conflict,
                format!(
                    "the merge item of {task_id} is {}; nothing to approve",
                    it.state
                ),
            );
        }
        set_paused(tx, &it.board_id, None)?;
        // A person who approves an item held for weakened tests, size or a lock source has
        // looked: the hold is not raised again.
        let held_by_hold = it.state == ItemState::Held
            && it
                .reason
                .as_deref()
                .is_some_and(|r| r.starts_with(holds::HOLD_MARK));
        let why = if it.state == ItemState::AwaitingApproval {
            APPROVED
        } else if held_by_hold {
            holds::HOLD_OK
        } else {
            RETRY
        };
        queue::requeue(tx, &it.id, Some(why), false)
    })
}

/// `thrust merge reject <taskId> <reason>`: a person refuses the merge. The item goes stale and the
/// task fails with the reason, so it can be retried.
pub fn reject(svc: &Service<'_>, task_id: &str, reason: &str) -> Result<MergeItem> {
    if reason.trim().is_empty() {
        return crate::service::err(Code::Invalid, "reject needs a reason");
    }
    svc.tx(|tx| {
        let it = queue::latest_for_task(tx, task_id)?.ok_or_else(|| {
            BoardError::new(Code::NotFound, format!("no merge item for {task_id}"))
        })?;
        if matches!(it.state, ItemState::Landed | ItemState::Running) {
            return crate::service::err(
                Code::Conflict,
                format!("the merge item of {task_id} is {}", it.state),
            );
        }
        let why = format!("rejected: {reason}");
        let t = crate::service::must_task(tx, task_id)?;
        if t.status == thrust_core::state::TaskStatus::Review {
            Service::set_status(
                tx,
                &t,
                thrust_core::state::TaskStatus::Failed,
                crate::service::StatusOpts {
                    reason: Some(&why),
                    clear_claim: true,
                    ..Default::default()
                },
            )?;
        }
        queue::set_state_in(tx, &it.id, ItemState::Stale, Some(&why))
    })
}

impl Service<'_> {
    /// `auto` lands green items; `manual` parks them for `thrust merge approve`.
    pub fn set_merge_approval(&self, board_id: &str, value: &str) -> Result<()> {
        if !matches!(value, "auto" | "manual") {
            return crate::service::err(Code::Invalid, "merge approval must be auto or manual");
        }
        self.tx(|tx| {
            crate::service::must_board(tx, board_id)?;
            if value == "manual" && crate::service::unattended::load(tx, board_id)?.is_some() {
                return crate::service::err(
                    Code::Conflict,
                    "nobody approves the merges of an unattended board",
                );
            }
            tx.execute(
                "UPDATE boards SET merge_approval = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![value, tx.now(), board_id],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::is_wip_subject;

    #[test]
    fn wip_subjects() {
        for s in [
            "wip",
            "WIP",
            "wip: half the parser",
            "WIP: a attempt 1 (low memory)",
            "wip(gate): scope routing",
            "  Wip - halfway",
            "[WIP] parser",
            "wip!",
        ] {
            assert!(is_wip_subject(s), "{s}");
        }
        for s in [
            "wipe the cache",
            "feat(gate): wip is a word here",
            "fix: wiping",
            "wiper",
            "",
            "thrust: leftover edits for a",
        ] {
            assert!(!is_wip_subject(s), "{s}");
        }
    }
}

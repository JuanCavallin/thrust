//! Tasks: claims and leases, release, review, notes, evidence, retry/cancel/block, the
//! related-work guard on `task add`, and amend.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::edit::EditOp;
use thrust_core::plan::PlannedTask;
use thrust_core::related::{
    RelatedCommit, RelatedHit, RelatedQuery, RelatedTask, Strength, find_related,
};
use thrust_core::state::{BoardStatus, TaskStatus};
use thrust_git::{Git, worktree};
use thrust_store::{Conn, EventType, Tx, rusqlite};

use super::merge::{self, StartedWorktree};
use super::{
    Board, BoardError, BoardMode, Code, Result, Service, StatusOpts, Task, TaskPatch, err, held_by,
    list_boards, list_tasks, must_board, must_task,
};
use crate::clock;

/// The longest note `amend` may leave, in UTF-16 units like the TS `string.length`.
pub const NOTE_CAP: usize = 4000;

/// Where `task done` ran: the claimant's worktree (real casing), branch and HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub worktree: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The repository's main worktree (the first `git worktree list` entry): the person's own
    /// checkout, where a worktree-mode board never enqueues work. Also true when git could not
    /// tell (see `merge::is_main_worktree`).
    pub main: bool,
}

/// One task for `task add`; it goes through the `add` edit op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTask {
    pub key: String,
    pub title: String,
    pub acceptance: String,
    pub write_scope: Vec<String>,
    pub depends_on_keys: Vec<String>,
}

/// An `evidence` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub id: i64,
    pub task_id: String,
    pub session_id: Option<String>,
    pub kind: String,
    pub ok: bool,
    pub data: Value,
    pub at: String,
}

/// Why `task add` stopped. Printed outside any untrusted block, so it names only ids, status,
/// score and commands; the matched title is another session's text and is left out.
pub fn guard_message(hit: &RelatedHit, task: &Task) -> String {
    let id = &task.id;
    let score = hit.score;
    match task.status {
        TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Review => format!(
            "already {} as {id} (score {score}). If this is separate work, pass --related {id} --reason <why> to add it anyway.",
            task.status
        ),
        _ => format!(
            "similar to {id} ({}, score {score}). See it with `task related --text \"<your title>\"`; add details with `task amend {id} <text>`, claim it, or pass --related {id} --reason <why> to add anyway.",
            hit.status
        ),
    }
}

/// A lite task as matcher input; structured criteria ride along when the plan has them.
pub(crate) fn related_task(t: &Task) -> RelatedTask {
    RelatedTask {
        id: t.id.clone(),
        key: Some(t.key.clone()),
        title: t.title.clone(),
        acceptance: t.acceptance.clone(),
        write_scope: t.write_scope.clone(),
        status: t.status,
        criteria: t
            .plan
            .as_ref()
            .and_then(|p| p.criteria.as_ref())
            .map(|c| c.iter().map(|c| c.text.clone()).collect())
            .unwrap_or_default(),
    }
}

/// A JS-style slug of a title, `-2`, `-3` on collision.
pub fn unique_key(title: &str, taken: &[String]) -> String {
    // title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60)
    let mut slug = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut base: String = slug.trim_matches('-').chars().take(60).collect();
    if base.is_empty() {
        base = "task".into();
    }
    let mut key = base.clone();
    let mut n = 2;
    while taken.contains(&key) {
        key = format!("{base}-{n}");
        n += 1;
    }
    key
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

const NOTE_TRUNCATED: &str = "[older notes truncated]\n";

/// Keeps the newest text of `note` within [`NOTE_CAP`], behind a marker when it drops any.
fn cap_note(note: String) -> String {
    if utf16_len(&note) <= NOTE_CAP {
        return note;
    }
    let budget = NOTE_CAP - utf16_len(NOTE_TRUNCATED);
    let mut used = 0;
    let mut start = note.len();
    for (i, c) in note.char_indices().rev() {
        used += c.len_utf16();
        if used > budget {
            break;
        }
        start = i;
    }
    format!("{NOTE_TRUNCATED}{}", &note[start..])
}

impl<'s> Service<'s> {
    // ---- claims

    /// Claims `task_id`, or with none the first eligible task in board order. Eligible: ready,
    /// or running with an expired lease (a takeover, which stays running). A task whose scope
    /// overlaps a running task on another open board of the repo is refused (or skipped).
    /// Every claim takes a fresh claim token.
    pub fn claim(
        &self,
        board_id: &str,
        session: &str,
        task_id: Option<&str>,
        agent: Option<&str>,
    ) -> Result<Option<Task>> {
        self.tx(|tx| {
            let board = must_board(tx, board_id)?;
            // A pushed board runs on the server; a local claim would do the same work twice.
            if let Some(url) = board.managed_on() {
                return err(Code::Conflict, format!("board is managed on server {url}"));
            }
            if board.status != BoardStatus::Running {
                return err(
                    Code::Conflict,
                    format!("board is {}, not running", board.status),
                );
            }
            let now = Self::now(tx)?;
            let eligible = |t: &Task| {
                t.status == TaskStatus::Ready
                    || (t.status == TaskStatus::Running
                        && t.lease_expires_at
                            .as_deref()
                            .and_then(clock::parse_iso)
                            .is_some_and(|l| l < now))
            };
            let others = self.other_running(tx, &board)?;
            let holder = |t: &Task| {
                others
                    .iter()
                    .find(|o| o.id != t.id && self.scopes_overlap(&o.write_scope, &t.write_scope))
            };

            let task = match task_id {
                Some(id) => {
                    let t = super::get_task(tx, id)?
                        .filter(|t| t.board_id == board.id)
                        .ok_or_else(|| BoardError::new(Code::NotFound, format!("no task {id}")))?;
                    if !eligible(&t) {
                        return err(
                            Code::Conflict,
                            if t.status == TaskStatus::Running {
                                format!(
                                    "task is held by {}",
                                    t.claimed_by.as_deref().unwrap_or("null")
                                )
                            } else {
                                format!("task is {}", t.status)
                            },
                        );
                    }
                    if let Some(h) = holder(&t) {
                        return err(
                            Code::Conflict,
                            format!(
                                "scope overlaps running task {} on board {}",
                                h.id, h.board_id
                            ),
                        );
                    }
                    t
                }
                None => match list_tasks(tx, &board.id)?
                    .into_iter()
                    .find(|t| eligible(t) && holder(t).is_none())
                {
                    Some(t) => t,
                    None => return Ok(None),
                },
            };

            let previous = (task.status == TaskStatus::Running)
                .then(|| task.claimed_by.clone())
                .flatten();
            let claim = TaskPatch {
                claimed_by: Some(Some(session.to_owned())),
                agent_label: Some(agent.map(str::to_owned)),
                lease_expires_at: Some(Some(self.lease_from(now)?)),
                claim_token: Some(Some(tx.next_claim_token()?)),
                ..Default::default()
            };
            let next = if task.status == TaskStatus::Running {
                // A takeover of an expired lease: still running.
                Self::patch(tx, &task.id, claim)?
            } else {
                Self::set_status(
                    tx,
                    &task,
                    TaskStatus::Running,
                    StatusOpts {
                        session: Some(session),
                        patch: claim,
                        ..Default::default()
                    },
                )?
            };
            let mut data = json!({ "previous": previous });
            if let Some(a) = agent {
                data["agentLabel"] = Value::String(a.to_owned());
            }
            Self::event(
                tx,
                &board.id,
                EventType::TaskClaimed,
                data,
                Some(&task.id),
                Some(session),
            )?;
            Ok(Some(next))
        })
    }

    /// Refuses with CONFLICT, naming the task, when the `added` globs of `task`'s widened scope
    /// overlap the scope of another running task in the repo (any open board, this one too).
    /// The same overlap rule as a claim.
    pub(crate) fn widen_conflict(
        &self,
        c: &Conn,
        board: &Board,
        task: &Task,
        added: &[String],
    ) -> Result<()> {
        for b in list_boards(c, Some(&board.repo_root), true)? {
            for o in list_tasks(c, &b.id)?
                .into_iter()
                .filter(|o| o.status == TaskStatus::Running && o.id != task.id)
            {
                if self.scopes_overlap(&o.write_scope, added) {
                    return err(
                        Code::Conflict,
                        format!(
                            "cannot widen the scope of task {}: the added paths overlap running task {} on board {}",
                            task.id, o.id, o.board_id
                        ),
                    );
                }
            }
        }
        Ok(())
    }

    /// Running tasks on the other open boards of `board`'s repo.
    fn other_running(&self, c: &Conn, board: &Board) -> Result<Vec<Task>> {
        let mut out = Vec::new();
        for other in list_boards(c, Some(&board.repo_root), true)? {
            if other.id == board.id {
                continue;
            }
            out.extend(
                list_tasks(c, &other.id)?
                    .into_iter()
                    .filter(|t| t.status == TaskStatus::Running),
            );
        }
        Ok(out)
    }

    /// Extends the lease of every task the session holds; returns how many. Hooks call this a
    /// lot, so a session holding nothing is answered from a read, without the write lock.
    pub fn renew(&self, session: &str) -> Result<usize> {
        if self.read(|c| held_by(c, session, None))?.is_empty() {
            return Ok(0);
        }
        self.tx(|tx| {
            let lease = self.lease_from(Self::now(tx)?)?;
            // Re-read under the lock: a claim may have been taken over since the check.
            let tasks = held_by(tx, session, None)?;
            for t in &tasks {
                Self::patch(
                    tx,
                    &t.id,
                    TaskPatch {
                        lease_expires_at: Some(Some(lease.clone())),
                        ..Default::default()
                    },
                )?;
            }
            Ok(tasks.len())
        })
    }

    /// running -> queued -> ready, emitting `task.released`.
    pub fn release(&self, task_id: &str, session: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            if t.status != TaskStatus::Running || t.claimed_by.as_deref() != Some(session) {
                return err(Code::Conflict, "task is not held by this session");
            }
            Self::release_task(tx, &t, session)
        })
    }

    /// Releases every task the session holds on open boards; returns how many.
    pub fn release_session(&self, session: &str) -> Result<usize> {
        self.tx(|tx| {
            let tasks = held_by(tx, session, None)?;
            for t in &tasks {
                Self::release_task(tx, t, session)?;
            }
            Ok(tasks.len())
        })
    }

    fn release_task(tx: &Tx, t: &Task, session: &str) -> Result<Task> {
        let queued = Self::set_status(
            tx,
            t,
            TaskStatus::Queued,
            StatusOpts {
                session: Some(session),
                clear_claim: true,
                ..Default::default()
            },
        )?;
        let ready = Self::set_status(
            tx,
            &queued,
            TaskStatus::Ready,
            StatusOpts {
                session: Some(session),
                ..Default::default()
            },
        )?;
        Self::event(
            tx,
            &t.board_id,
            EventType::TaskReleased,
            json!({}),
            Some(&t.id),
            Some(session),
        )?;
        Ok(ready)
    }

    /// Claims a task on a worktree-mode board and gives it a worktree: `.thrust/worktrees/<key>`
    /// on branch `thrust/<boardShort>/<key>` from the target's tip. A task that already has a
    /// recorded worktree (a fix task, staged on the failed task's branch) gets that one back.
    /// `cwd` is any checkout of the board's repo. A failure after the claim releases it.
    pub fn start_task(
        &self,
        task_id: &str,
        session: &str,
        agent: Option<&str>,
        cwd: &Path,
    ) -> Result<(Task, StartedWorktree)> {
        let (task, board) = self.read(|c| {
            let t = must_task(c, task_id)?;
            let b = must_board(c, &t.board_id)?;
            Ok((t, b))
        })?;
        if board.mode != BoardMode::Worktree {
            return err(
                Code::Conflict,
                "task start needs a worktree-mode board (board create --mode worktree); use task claim",
            );
        }
        let target = board
            .target_ref
            .clone()
            .ok_or_else(|| BoardError::new(Code::Invalid, "the board has no target branch"))?;
        let git = Git::new(cwd);
        let base = merge::branch_sha(&git, &target)?.ok_or_else(|| {
            BoardError::new(
                Code::Conflict,
                format!("the target branch {target} does not exist"),
            )
        })?;
        // A second `task start` by the holder only prints the worktree again.
        let held =
            task.status == TaskStatus::Running && task.claimed_by.as_deref() == Some(session);
        let claimed = if held {
            task.clone()
        } else {
            self.claim(&board.id, session, Some(&task.id), agent)?
                .ok_or_else(|| BoardError::new(Code::Conflict, "task could not be claimed"))?
        };
        // Only while it is still checked out on the task's own branch: a pool slot released
        // since then may hold another task, or be detached, and the task leases a slot again.
        let recorded = task
            .review_worktree
            .as_deref()
            .zip(task.review_branch.as_deref())
            .filter(|(wt, branch)| on_branch(Path::new(wt), branch));
        let made = match recorded {
            Some((wt, branch)) => Ok(StartedWorktree {
                path: wt.into(),
                branch: branch.to_owned(),
                created: false,
            }),
            None => merge::make_task_worktree(
                &git,
                &task.key,
                &merge::task_branch(&board.id, &task.key),
                &base,
            ),
        };
        // A fresh claim starts from the target's current tip, whatever base the branch (or the
        // worktree it was released from) was first made at; the fork point is recorded for the
        // merge queue's revert check.
        if let Ok(w) = &made
            && !held
            && let Some(fork) = merge::start_from(&w.path, &base)
        {
            let _ = self.tx(|tx| {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    rusqlite::params![merge::base_key(&task.id), fork],
                )?;
                Ok(())
            });
        }
        match made {
            // Recorded now, not only at review: the gate judges a worker's writes against the
            // task's recorded worktree, and a worker whose cwd is the main checkout would
            // otherwise see every worktree file as a protected `.thrust/` path.
            Ok(w) if recorded.is_none() => {
                let path = w.path.to_string_lossy().into_owned();
                let branch = w.branch.clone();
                let claimed = self.tx(|tx| {
                    Self::patch(
                        tx,
                        &claimed.id,
                        TaskPatch {
                            review_worktree: Some(Some(path.clone())),
                            review_branch: Some(Some(branch.clone())),
                            ..Default::default()
                        },
                    )
                })?;
                Ok((claimed, w))
            }
            Ok(w) => Ok((claimed, w)),
            Err(e) => {
                // No worktree, no claim: leave the task ready for another try.
                if !held {
                    let _ = self.release(&task.id, session);
                }
                Err(e)
            }
        }
    }

    /// running -> review. `wt` is where the work lives, so verify runs on the work itself;
    /// without one the columns are cleared rather than left pointing at an earlier review.
    /// On a worktree-mode board the review also enqueues a merge item, in the same transaction,
    /// and is refused when the branch changes nothing against the target or the session's last
    /// recorded test run failed. A checkup's finding of copied code is the exception: with no
    /// change and a note by the session saying why, it is done and nothing is merged.
    pub fn mark_review(
        &self,
        task_id: &str,
        session: &str,
        wt: Option<&WorktreeInfo>,
    ) -> Result<Task> {
        // Git runs outside the write transaction; the answer is used only once the enqueue checks
        // (worktree, branch, not the target) have passed, so their messages come first.
        let (target, scope, key, own) = self.read(|c| {
            let t = must_task(c, task_id)?;
            let b = must_board(c, &t.board_id)?;
            let own = t
                .plan
                .as_ref()
                .map(super::scaffold::implemented_files)
                .unwrap_or_default();
            Ok((
                b.target_ref.filter(|_| b.mode == BoardMode::Worktree),
                t.write_scope,
                t.key,
                own,
            ))
        })?;
        // The scaffold's markers this task (or the task a fix stands in for) must clear first.
        let markers = match (target.as_deref(), wt) {
            (Some(_), Some(w)) if !w.main => {
                let dir = Path::new(&w.worktree);
                let root = super::scaffold::root_key(&key);
                let mut found = super::scaffold::markers(dir, &key, &own);
                if root != key
                    && let Ok(m) = &mut found
                {
                    match super::scaffold::markers(dir, root, &own) {
                        Ok(more) => m.extend(more),
                        Err(e) => found = Err(e),
                    }
                }
                Some(found)
            }
            _ => None,
        };
        // With contained runs on (ADR 0001, T2), what a worker changed outside its scope must
        // be gone before review: the same audit the Stop hook runs.
        let left = match (target.as_deref(), wt) {
            (Some(_), Some(w))
                if !w.main && crate::gate::tiers::contained_on(Path::new(&w.worktree)) =>
            {
                Some(crate::gate::tiers::remaining(
                    Path::new(&w.worktree),
                    &scope,
                    self.fold_case,
                ))
            }
            _ => None,
        };
        let changed = match (target.as_deref(), wt) {
            (Some(target), Some(w)) if !w.main => w
                .head
                .as_deref()
                .map(|head| has_changes(Path::new(&w.worktree), target, head)),
            _ => None,
        };
        // A branch whose tip is a WIP commit is not finished work: it is not offered to the queue.
        let wip = match (target.as_deref(), wt) {
            (Some(_), Some(w)) if !w.main => w
                .head
                .as_deref()
                .and_then(|head| merge::wip_tip(&Git::new(Path::new(&w.worktree)), head)),
            _ => None,
        };
        let resubmit = self.unchanged_fix_resubmit(task_id, target.as_deref(), wt)?;
        let copies = merge::checkup::is_copies(&key);
        let untouched = copies && matches!(changed, Some(Ok(false)));
        let done = self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            if t.status != TaskStatus::Running || t.claimed_by.as_deref() != Some(session) {
                return err(Code::Conflict, "task is not held by this session");
            }
            let board = must_board(tx, &t.board_id)?;
            if board.mode == BoardMode::Worktree {
                let target = board.target_ref.as_deref().ok_or_else(|| {
                    BoardError::new(Code::Invalid, "the board has no target branch")
                })?;
                match &left {
                    Some(Ok(paths)) if !paths.is_empty() => {
                        let more = paths.len().saturating_sub(20);
                        let mut shown = paths.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
                        if more > 0 {
                            shown.push_str(&format!(" and {more} more"));
                        }
                        return err(
                            Code::Conflict,
                            format!(
                                "task done refused: changes outside the writeScope remain in the worktree: {shown}. Revert them (restore a changed file from HEAD, delete a new one), or ask for each path with `thrust task scope-request {id} --path <path> --kind mechanical|additive|modifying|breaking --why <why>`",
                                id = t.id
                            ),
                        );
                    }
                    Some(Err(e)) => {
                        return err(
                            Code::Conflict,
                            format!("task done refused: could not audit the worktree: {e}"),
                        );
                    }
                    _ => {}
                }
                match &markers {
                    Some(Ok(m)) if !m.is_empty() => {
                        let more = m.len().saturating_sub(20);
                        let mut shown = m
                            .iter()
                            .take(20)
                            .map(super::scaffold::Marker::describe)
                            .collect::<Vec<_>>()
                            .join(", ");
                        if more > 0 {
                            shown.push_str(&format!(" and {more} more"));
                        }
                        return err(
                            Code::Conflict,
                            format!(
                                "task done refused: the scaffold's markers for task {key} remain: {shown}. Replace each stub's `todo!` or `panic` with the code, write each placeholder test and remove its `#[ignore]` or `t.Skip` line, and drop the `// thrust-scaffold` allow markers",
                                key = t.key
                            ),
                        );
                    }
                    Some(Err(e)) => {
                        return err(
                            Code::Conflict,
                            format!(
                                "task done refused: could not search the worktree for scaffold markers: {e}"
                            ),
                        );
                    }
                    _ => {}
                }
                if let Some(o) = merge::runner::fixes::running::owed(tx, &t.id)? {
                    return err(
                        Code::Conflict,
                        format!(
                            "task done refused: this fix also covers {}, whose branch is not merged in yet; commit your work, run `thrust task join {}`, resolve what it lists and commit, then run task done again",
                            o.key, t.id
                        ),
                    );
                }
                if untouched && merge::checkup::dismissed(tx, &t, session)? {
                    return Self::dismiss(tx, &t, session);
                }
                merge::queue::enqueue(tx, &t, wt, target)?;
                let short = target.strip_prefix("refs/heads/").unwrap_or(target);
                match changed {
                    Some(Ok(true)) => {}
                    Some(Ok(false)) => {
                        let or = if copies {
                            format!(
                                ", or say why no point needs a change with `thrust task note {} <why>` and run task done again",
                                t.id
                            )
                        } else {
                            String::new()
                        };
                        return err(
                            Code::Conflict,
                            format!(
                                "task done refused: the branch has no change against {short}; commit the task's work in its worktree first{or}"
                            ),
                        );
                    }
                    Some(Err(e)) => {
                        return err(
                            Code::Conflict,
                            format!(
                                "task done refused: could not compare the branch with {short}: {e}"
                            ),
                        );
                    }
                    // enqueue refuses every case where there is nothing to compare.
                    None => return err(Code::Conflict, "task done needs the worktree's HEAD"),
                }
                if let Some(sha) = &wip {
                    return err(
                        Code::Conflict,
                        format!(
                            "task done refused: the branch tip {sha} is a WIP commit, so the work looks unfinished; finish it and commit it with a real message (`git commit --amend -m <message>`), then run task done again"
                        ),
                    );
                }
                if resubmit {
                    return err(
                        Code::Conflict,
                        format!(
                            "task done refused: this fix changed nothing since the red merge gate and {short} has not moved, so the gate would fail the same way; commit a fix in the worktree, or run `thrust task block {} <reason>`, or propose the scope you need with `thrust task propose --update {} --scope <globs> --reason <why>`",
                            t.id, t.id
                        ),
                    );
                }
                if last_test_failed(tx, &t.id, session)? {
                    return err(
                        Code::Conflict,
                        "task done refused: this session's last test run failed; make the tests pass and run them again",
                    );
                }
            }
            Self::set_status(
                tx,
                &t,
                TaskStatus::Review,
                StatusOpts {
                    session: Some(session),
                    patch: TaskPatch {
                        review_worktree: Some(wt.map(|w| w.worktree.clone())),
                        review_branch: Some(wt.and_then(|w| w.branch.clone())),
                        review_head: Some(wt.and_then(|w| w.head.clone())),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        })?;
        // Opt-in (`publish.remote`): the branch and any leftovers go to the remote. A failed
        // push is noted on the task, never a failed `task done`.
        if let (Some(w), Some(target)) = (wt, target.as_deref())
            && done.status == TaskStatus::Review
        {
            super::publish::after_done(self, &done, w, Some(target), session);
        }
        Ok(done)
    }

    /// running -> review -> done for a finding its holder judged wrong: there is nothing to merge.
    fn dismiss(tx: &Tx, t: &Task, session: &str) -> Result<Task> {
        let review = Self::set_status(
            tx,
            t,
            TaskStatus::Review,
            StatusOpts {
                session: Some(session),
                ..Default::default()
            },
        )?;
        let done = Self::set_status(
            tx,
            &review,
            TaskStatus::Done,
            StatusOpts {
                session: Some(session),
                reason: Some("dismissed without a change; its note says why"),
                clear_claim: true,
                ..Default::default()
            },
        )?;
        Self::settle(tx, &t.board_id)?;
        Ok(done)
    }

    /// True when `task_id` is the fix of a red gate and `task done` would send the very same
    /// work to the very same target tip: HEAD is the head the red gate ran, nothing is
    /// uncommitted, and the target tip is already in the branch (so no rebase changes it).
    /// Anything git cannot answer counts as "not a resubmit": the gate then runs as before.
    fn unchanged_fix_resubmit(
        &self,
        task_id: &str,
        target: Option<&str>,
        wt: Option<&WorktreeInfo>,
    ) -> Result<bool> {
        let (Some(target), Some(w)) = (target, wt) else {
            return Ok(false);
        };
        let Some(head) = w.head.as_deref().filter(|_| !w.main) else {
            return Ok(false);
        };
        let Some(red) = self.read(|c| merge::queue::fix_parent(c, &must_task(c, task_id)?))? else {
            return Ok(false);
        };
        let gated_red = red
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with("gate_red"));
        if !gated_red || red.head_sha != head {
            return Ok(false);
        }
        let dir = Path::new(&w.worktree);
        if thrust_git::worktree::is_dirty(dir).unwrap_or(true) {
            return Ok(false);
        }
        let git = Git::new(dir);
        let Ok(Some(tip)) = merge::branch_sha(&git, target) else {
            return Ok(false);
        };
        Ok(thrust_git::worktree::is_ancestor(&git, &tip, head).unwrap_or(false))
    }

    // ---- notes and evidence

    /// Records a note. The first note on a task is stored as is; later ones are appended under a
    /// `[note by <session> <time>]` header so earlier text (a planner's amendment, a worker's
    /// ruling) survives. Past [`NOTE_CAP`] the oldest text is dropped behind a marker.
    pub fn note(&self, task_id: &str, session: &str, text: &str) -> Result<Task> {
        let text = thrust_core::mask::mask_secrets(text);
        let text = text.as_ref();
        self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            let note = match t.note.as_deref().filter(|n| !n.is_empty()) {
                Some(old) => {
                    let at = tx.now();
                    cap_note(format!("{old}\n[note by {session} {at}] {text}"))
                }
                None => text.to_owned(),
            };
            let next = Self::patch(
                tx,
                &t.id,
                TaskPatch {
                    note: Some(Some(note)),
                    ..Default::default()
                },
            )?;
            Self::event(
                tx,
                &t.board_id,
                EventType::TaskNote,
                json!({ "text": text }),
                Some(&t.id),
                Some(session),
            )?;
            Ok(next)
        })
    }

    /// Appends a dated line to a live task's note and tells its claimant, who may be mid-work.
    /// Finished work (done, cancelled, or review: lite `done` is review) is refused.
    pub fn amend(&self, task_id: &str, session: &str, text: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            if matches!(
                t.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Review
            ) {
                return err(
                    Code::Conflict,
                    format!(
                        "task {} is {}; add a new task with --related {} --reason <why>",
                        t.id, t.status, t.id
                    ),
                );
            }
            let at = tx.now();
            let line = format!("[amended by {session} {at}] {text}");
            let note = match t.note.as_deref().filter(|n| !n.is_empty()) {
                Some(n) => format!("{n}\n{line}"),
                None => line,
            };
            if utf16_len(&note) > NOTE_CAP {
                return err(
                    Code::Invalid,
                    format!("note would exceed {NOTE_CAP} characters"),
                );
            }
            let next = Self::patch(
                tx,
                &t.id,
                TaskPatch {
                    note: Some(Some(note)),
                    ..Default::default()
                },
            )?;
            Self::event(
                tx,
                &t.board_id,
                EventType::TaskAmended,
                json!({ "text": text }),
                Some(&t.id),
                Some(session),
            )?;
            if let Some(claimant) = t
                .claimed_by
                .as_deref()
                .filter(|c| t.status == TaskStatus::Running && !c.is_empty() && *c != session)
            {
                Self::insert_message(
                    tx,
                    &t.board_id,
                    session,
                    Some(claimant),
                    &format!("Task {} was amended: {text}", t.key),
                    &at,
                )?;
            }
            Ok(next)
        })
    }

    /// Records commit/test/... evidence. Verify evidence comes only from `verify`: facts come
    /// from the command's exit code, not from what an agent says.
    pub fn record_evidence(
        &self,
        task_id: &str,
        session: &str,
        kind: &str,
        ok: bool,
        data: Value,
    ) -> Result<i64> {
        if kind == "verify" {
            return err(
                Code::Invalid,
                "verify evidence is recorded by verify() only",
            );
        }
        self.tx(|tx| Self::write_evidence(tx, task_id, session, kind, ok, &data))
    }

    pub(crate) fn write_evidence(
        tx: &Tx,
        task_id: &str,
        session: &str,
        kind: &str,
        ok: bool,
        data: &Value,
    ) -> Result<i64> {
        let t = must_task(tx, task_id)?;
        tx.execute(
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![t.id, session, kind, ok as i64, data.to_string(), tx.now()],
        )?;
        let id = tx.last_insert_rowid();
        Self::event(
            tx,
            &t.board_id,
            EventType::Evidence,
            json!({ "kind": kind, "ok": ok, "evidenceId": id }),
            Some(&t.id),
            Some(session),
        )?;
        Ok(id)
    }

    /// A task's evidence, oldest first.
    pub fn list_evidence(&self, task_id: &str) -> Result<Vec<Evidence>> {
        self.read(|c| {
            let mut st = c.prepare_cached(
                "SELECT id, task_id, session_id, kind, ok, data_json, at FROM evidence
                 WHERE task_id = ?1 ORDER BY id",
            )?;
            let rows = st.query_map([task_id], evidence_from)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    // ---- task control

    /// failed, cancelled or blocked -> ready, or pending while its dependencies are not done or
    /// the board is not running (a retry never skips the readiness rule).
    pub fn retry(&self, task_id: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = must_task(tx, task_id)?;
            if !matches!(
                t.status,
                TaskStatus::Failed | TaskStatus::Cancelled | TaskStatus::Blocked
            ) {
                return err(Code::Conflict, format!("cannot retry a {} task", t.status));
            }
            let board = must_board(tx, &t.board_id)?;
            if !board.status.is_open() {
                return err(
                    Code::Conflict,
                    format!("board is {}; nothing can be retried", board.status),
                );
            }
            let ready = Self::set_status(
                tx,
                &t,
                TaskStatus::Ready,
                StatusOpts {
                    clear_claim: true,
                    ..Default::default()
                },
            )?;
            let done: Vec<String> = list_tasks(tx, &t.board_id)?
                .into_iter()
                .filter(|x| x.status == TaskStatus::Done)
                .map(|x| x.id)
                .collect();
            if board.status != BoardStatus::Running
                || !t.depends_on.iter().all(|d| done.contains(d))
            {
                return Self::set_status(tx, &ready, TaskStatus::Pending, StatusOpts::default());
            }
            Ok(ready)
        })
    }

    /// Cancels a task. When its worktree is a worktree-pool slot, a clean slot goes back to the
    /// pool (the branch is kept); a dirty one stays as it is and the task's note says so.
    pub fn cancel_task(&self, task_id: &str) -> Result<Task> {
        let t = self.cancel_status(task_id)?;
        let Some(wt) = t.review_worktree.as_deref().map(Path::new) else {
            return Ok(t);
        };
        let git = Git::new(wt);
        let Ok(main) = merge::main_worktree(&git) else {
            return Ok(t);
        };
        if !wt.is_dir() || !merge::pool::is_slot(&main, wt) {
            return Ok(t);
        }
        let msg = match worktree::is_dirty(wt) {
            Ok(false) => match merge::pool::release(&Git::new(&main), &main, wt, None) {
                Ok(()) => return Ok(t),
                Err(e) => format!("pool slot {} not released: {}", wt.display(), e.message),
            },
            Ok(true) => format!(
                "pool slot {} kept on cancel: it has uncommitted changes",
                wt.display()
            ),
            Err(e) => format!("pool slot {} kept on cancel: {e}", wt.display()),
        };
        self.note(&t.id, "thrust", &msg)
    }

    fn cancel_status(&self, task_id: &str) -> Result<Task> {
        self.tx(|tx| {
            let t = Self::set_status(
                tx,
                &must_task(tx, task_id)?,
                TaskStatus::Cancelled,
                StatusOpts {
                    clear_claim: true,
                    ..Default::default()
                },
            )?;
            Self::settle(tx, &t.board_id)?;
            Ok(t)
        })
    }

    pub fn block(&self, task_id: &str, reason: &str) -> Result<Task> {
        self.tx(|tx| {
            Self::set_status(
                tx,
                &must_task(tx, task_id)?,
                TaskStatus::Blocked,
                StatusOpts {
                    reason: Some(reason),
                    clear_claim: true,
                    ..Default::default()
                },
            )
        })
    }

    // ---- related work

    /// Tasks and commit evidence of one board that overlap a query. Read-only.
    pub fn related(&self, board_id: &str, q: &RelatedQuery) -> Result<Vec<RelatedHit>> {
        self.read(|c| Self::related_in(c, board_id, q))
    }

    pub(crate) fn related_in(
        c: &Conn,
        board_id: &str,
        q: &RelatedQuery,
    ) -> Result<Vec<RelatedHit>> {
        Self::related_in_with(c, board_id, q, Vec::new())
    }

    /// [`Self::related_in`] with `extra` matcher inputs (open proposals) next to the tasks.
    pub(crate) fn related_in_with(
        c: &Conn,
        board_id: &str,
        q: &RelatedQuery,
        extra: Vec<RelatedTask>,
    ) -> Result<Vec<RelatedHit>> {
        let mut st = c.prepare_cached(
            "SELECT e.task_id, e.data_json FROM evidence e JOIN tasks t ON t.id = e.task_id
             WHERE t.board_id = ?1 AND e.kind = 'commit' AND e.ok = 1 ORDER BY e.id DESC",
        )?;
        let rows = st.query_map([board_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut commits = Vec::new();
        for row in rows {
            let (task_id, data) = row?;
            let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let Some(sha) = data
                .get("sha")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let paths = data
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            commits.push(RelatedCommit {
                task_id,
                sha: sha.to_owned(),
                paths,
                symbols: Vec::new(),
            });
        }
        let mut tasks: Vec<RelatedTask> =
            list_tasks(c, board_id)?.iter().map(related_task).collect();
        tasks.extend(extra);
        Ok(find_related(q, &tasks, &commits))
    }

    /// Adds one task through the `add` edit op. A strong match with existing work stops it
    /// unless `related` names one of the strong matches and why; that is recorded on the task.
    pub fn add_task(
        &self,
        board_id: &str,
        input: &NewTask,
        session: Option<&str>,
        related: Option<(&str, &str)>,
    ) -> Result<Task> {
        self.tx(|tx| {
            let hits = Self::related_in(
                tx,
                board_id,
                &RelatedQuery {
                    text: Some(format!("{}\n{}", input.title, input.acceptance)),
                    paths: input.write_scope.clone(),
                    ..Default::default()
                },
            )?;
            let top_strong = hits.first().is_some_and(|h| h.strength == Strength::Strong);
            match related {
                None if top_strong => {
                    let top = &hits[0];
                    return err(Code::Conflict, guard_message(top, &must_task(tx, &top.task_id)?));
                }
                Some((rel, _)) => {
                    if must_task(tx, rel)?.board_id != board_id {
                        return err(Code::Invalid, format!("related task {rel} is not on this board"));
                    }
                    if top_strong {
                        let strong: Vec<&str> = hits
                            .iter()
                            .filter(|h| h.strength == Strength::Strong)
                            .map(|h| h.task_id.as_str())
                            .collect();
                        if !strong.contains(&rel) {
                            return err(
                                Code::Invalid,
                                format!(
                                    "--related {rel} is not one of the similar tasks ({}); name one of them",
                                    strong.join(", ")
                                ),
                            );
                        }
                    }
                }
                None => {}
            }
            let view = self.edit(
                board_id,
                &[EditOp::Add {
                    tasks: vec![PlannedTask {
                        key: input.key.clone(),
                        title: input.title.clone(),
                        acceptance: input.acceptance.clone(),
                        write_scope: input.write_scope.clone(),
                        depends_on_keys: input.depends_on_keys.clone(),
                        workflow_id: "default".into(),
                        criteria: None,
                        extra: Default::default(),
                    }],
                }],
            )?;
            let added = view
                .tasks
                .into_iter()
                .find(|t| t.key == input.key)
                .expect("the added task is on the board");
            if let Some((rel, reason)) = related {
                let score = hits.iter().find(|h| h.task_id == rel).map(|h| h.score);
                Self::event(
                    tx,
                    board_id,
                    EventType::TaskRelated,
                    json!({ "relatedTo": rel, "reason": reason, "score": score }),
                    Some(&added.id),
                    session,
                )?;
            }
            Ok(added)
        })
    }
}

/// True when the work at `dir` changes something against `target`: `head`'s diff from its merge
/// base with the target, or uncommitted edits (the merge drain commits those as leftovers).
fn has_changes(dir: &Path, target: &str, head: &str) -> std::result::Result<bool, String> {
    let full = if target.starts_with("refs/") {
        target.to_owned()
    } else {
        format!("refs/heads/{target}")
    };
    let range = format!("{full}...{head}");
    thrust_git::validate_rev(&range).map_err(|e| e.to_string())?;
    match Git::new(dir).run(&["diff", "--quiet", "--no-ext-diff", &range, "--"]) {
        Ok(_) => {}
        Err(thrust_git::GitError::Failed { code: Some(1), .. }) => return Ok(true),
        Err(e) => return Err(e.to_string()),
    }
    thrust_git::worktree::is_dirty(dir).map_err(|e| e.to_string())
}

/// True when `session`'s most recent test evidence on the task is a failure. No test evidence
/// at all is not a refusal: the merge gate runs the tests either way.
fn last_test_failed(tx: &Tx, task_id: &str, session: &str) -> Result<bool> {
    use rusqlite::OptionalExtension;
    let ok: Option<i64> = tx
        .query_row(
            "SELECT ok FROM evidence WHERE task_id = ?1 AND session_id = ?2 AND kind = 'test'
             ORDER BY id DESC LIMIT 1",
            rusqlite::params![task_id, session],
            |r| r.get(0),
        )
        .optional()?;
    Ok(ok == Some(0))
}

fn evidence_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Evidence> {
    let data: String = r.get(5)?;
    Ok(Evidence {
        id: r.get(0)?,
        task_id: r.get(1)?,
        session_id: r.get(2)?,
        kind: r.get(3)?,
        ok: r.get::<_, i64>(4)? == 1,
        data: serde_json::from_str(&data).unwrap_or_else(|_| json!({})),
        at: r.get(6)?,
    })
}

/// Whether `wt` is a directory checked out on `branch`.
fn on_branch(wt: &Path, branch: &str) -> bool {
    wt.is_dir()
        && Git::new(wt)
            .run(&["symbolic-ref", "-q", "--short", "HEAD"])
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == branch)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use jiff::Timestamp;
    use thrust_core::plan::{PlanFile, PlannedTask};
    use thrust_git::RepoId;
    use thrust_store::{OpenMode, Store};

    use super::*;
    use crate::service::BoardMode;

    #[test]
    fn expired_lease_takeover_bumps_token() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
        let t0: Timestamp = "2026-03-01T10:00:00.000Z".parse().unwrap();
        let ms = Arc::new(AtomicI64::new(t0.as_millisecond()));
        let m = ms.clone();
        store.set_clock(move || {
            clock::iso(Timestamp::from_millisecond(m.load(Ordering::SeqCst)).unwrap())
        });
        let set = |iso: &str| {
            let t: Timestamp = iso.parse().unwrap();
            ms.store(t.as_millisecond(), Ordering::SeqCst);
        };
        let svc = Service::new(&store, false);
        let repo = RepoId {
            key: "/r".into(),
            toplevel: "/r".into(),
            fold_case: false,
        };
        let plan = PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: vec![PlannedTask {
                key: "a".into(),
                title: "A".into(),
                acceptance: "a".into(),
                write_scope: vec!["src/a/**".into()],
                depends_on_keys: vec![],
                workflow_id: "default".into(),
                criteria: None,
                extra: Default::default(),
            }],
        };
        let id = svc
            .create_board(&repo, &plan, None, "p.json", BoardMode::Shared, None, None)
            .unwrap()
            .board
            .id;
        svc.start(&id).unwrap();
        let first = svc.claim(&id, "s1", None, None).unwrap().unwrap();
        assert_eq!(
            first.lease_expires_at.as_deref(),
            Some("2026-03-01T10:30:00.000Z")
        );
        assert_eq!(first.updated_at, "2026-03-01T10:00:00.000Z");

        // Exactly at the lease end it is still held; a millisecond later it can be taken over.
        set("2026-03-01T10:30:00.000Z");
        assert!(svc.claim(&id, "s2", None, None).unwrap().is_none());
        set("2026-03-01T10:30:00.001Z");
        let taken = svc.claim(&id, "s2", None, None).unwrap().unwrap();
        assert_eq!(taken.id, first.id);
        assert_eq!(taken.status, TaskStatus::Running);
        assert_eq!(taken.claimed_by.as_deref(), Some("s2"));
        assert_eq!(
            taken.lease_expires_at.as_deref(),
            Some("2026-03-01T11:00:00.001Z")
        );
        assert_eq!(taken.claim_token, Some(first.claim_token.unwrap() + 1));
        let (at, data): (String, String) = store
            .read(|c| {
                Ok(c.query_row(
                    "SELECT at, data_json FROM events WHERE type = 'task.claimed' ORDER BY seq DESC",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .unwrap();
        assert_eq!(at, "2026-03-01T10:30:00.001Z");
        assert_eq!(data, r#"{"previous":"s1"}"#);
    }
}

#[cfg(test)]
mod key_tests {
    use super::unique_key;

    #[test]
    fn unique_key_slugs_and_suffixes() {
        assert_eq!(unique_key("Extra work!", &[]), "extra-work");
        assert_eq!(
            unique_key("Extra work", &["extra-work".into()]),
            "extra-work-2"
        );
        assert_eq!(unique_key("!!!", &[]), "task");
        assert_eq!(unique_key("  --Ünïcode  ok--", &[]), "n-code-ok");
    }
}

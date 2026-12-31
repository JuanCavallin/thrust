//! An unattended run: one board that keeps going from a person's request until its goals are met
//! or its time ends, with nobody to ask.
//!
//! Only `thrust run --unattended` turns it on. No settings file and no worker session can, a
//! child board does not inherit it, and a board that publishes cannot have it.

mod apply;
mod ask;
pub mod calls;
pub(crate) mod facts;
pub mod findings;
pub mod goals;
pub mod holds;
pub mod import;
pub mod planner;
pub mod review;
pub mod reviewer;
pub mod stuck;
pub mod upkeep;

use std::path::Path;

use serde::{Deserialize, Serialize};
use thrust_core::plan::PlanFile;
use thrust_core::state::BoardStatus;
use thrust_git::{Git, RepoId, worktree};
use thrust_store::Conn;

use super::board::BoardRow;
use super::merge::{current_branch, git_err, main_worktree};
use super::settings::{RepoSettings, meta, save_defaults, set_meta};
use super::{Board, BoardError, BoardMode, Code, Result, Service, err, must_board};

pub(super) use upkeep::repairs;

/// The longest request: it goes whole into every planner and reviewer call.
pub const MAX_REQUEST: usize = 256 * 1024;

/// The most unfinished tasks at a time; past it only work that blocks a worker is added.
pub const MAX_UNFINISHED: usize = 60;

/// The longest title a board takes from its request, in characters.
const MAX_TITLE: usize = 200;

/// What an unattended board remembers between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unattended {
    /// What the person asked for, word for word.
    pub request: String,
    /// The session the run's own planner acts as.
    pub planner_session: String,
}

fn key(board: &str) -> String {
    format!("run.unattended:{board}")
}

/// The unattended state of `board`. A value that cannot be read is an error, never "ordinary
/// board": the caller would then publish or close it.
pub(crate) fn load(c: &Conn, board: &str) -> Result<Option<Unattended>> {
    let Some(text) = meta(c, &key(board))? else {
        return Ok(None);
    };
    match serde_json::from_str(&text) {
        Ok(u) => Ok(Some(u)),
        Err(e) => err(
            Code::Invalid,
            format!("the unattended state of board {board} is unreadable: {e}"),
        ),
    }
}

impl Service<'_> {
    /// The unattended state of `board`; `None` for an ordinary one.
    pub fn unattended(&self, board: &str) -> Result<Option<Unattended>> {
        self.read(|c| load(c, board))
    }

    /// Whether `board` must not send anything out. State that cannot be read counts as yes.
    pub(crate) fn keeps_local(&self, board: &str) -> bool {
        !matches!(self.unattended(board), Ok(None))
    }

    /// The board an unattended run without `--board` works on: the open one of `repo`, else a new
    /// worktree board without tasks that merges into the branch checked out in `cwd`.
    pub fn unattended_board(&self, repo: &RepoId, cwd: &Path, request: &str) -> Result<Board> {
        if let Some(b) = self.open_board(&repo.key)? {
            return Ok(b);
        }
        let main = main_worktree(&Git::new(cwd))?;
        let invalid = |e: String| BoardError::new(Code::Invalid, e);
        let settings = RepoSettings::read(&main).map_err(invalid)?;
        let defaults = settings.board_defaults(true).map_err(invalid)?;
        let Some(target) = current_branch(cwd) else {
            return err(
                Code::Invalid,
                "HEAD is detached here: check out the branch to merge into",
            );
        };
        let first = request.lines().map(str::trim).find(|l| !l.is_empty());
        let title: String = first.unwrap_or("Request").chars().take(MAX_TITLE).collect();
        let plan = PlanFile {
            request: None,
            verify: None,
            workspace: None,
            requirements: None,
            constraints: None,
            decisions: None,
            tasks: Vec::new(),
        };
        let id = self.tx(|tx| {
            let row = BoardRow {
                repo_key: &repo.key,
                title,
                verify: None,
                session: None,
                mode: BoardMode::Worktree,
                target: Some(&target),
                merge_approval: defaults.approval.unwrap_or("auto"),
                parent: None,
            };
            let id = self.insert_board(tx, &plan, &row)?;
            save_defaults(tx, &id, &defaults)?;
            self.start(&id)?;
            // A request or repository it refuses leaves no board behind.
            self.start_unattended(&id, request)?;
            Ok(id)
        })?;
        self.read(|c| must_board(c, &id))
    }

    /// Makes `board` unattended for `request`, or continues it when it already is for the same
    /// request. The caller has checked that a person asked for it.
    pub fn start_unattended(&self, board: &str, request: &str) -> Result<Unattended> {
        if request.trim().is_empty() {
            return err(Code::Invalid, "the request is empty");
        }
        if request.len() > MAX_REQUEST {
            return err(
                Code::Invalid,
                format!("the request is over {} KiB", MAX_REQUEST / 1024),
            );
        }
        let row = self.read(|c| must_board(c, board))?;
        if row.mode != BoardMode::Worktree {
            return err(Code::Invalid, "an unattended run needs a worktree board");
        }
        if self.nesting(board)?.parent_task_id.is_some() {
            return err(Code::Invalid, "a child board cannot run unattended");
        }
        // The board's root is the repository's `.git`; the settings lie in the main worktree.
        let Some(main) = super::unblock::main_worktree(&row.repo_root) else {
            return err(
                Code::Unavailable,
                "the board's main worktree cannot be found",
            );
        };
        if row.remote.is_some() || super::publish::remote_in(&main).is_some() {
            return err(
                Code::Forbidden,
                "an unattended run cannot publish: unset publish.remote, and use a board that \
                 was not pushed",
            );
        }
        if super::looprun::is_loop_board(self, board) {
            return err(
                Code::Invalid,
                "the improvement loop filed this board: start the request on a new one",
            );
        }
        if let Some(target) = row.target_ref.as_deref() {
            let at = worktree::checked_out_at(
                &Git::new(&main),
                target.trim_start_matches("refs/heads/"),
            )
            .map_err(git_err)?;
            if let Some(at) = at.filter(|w| worktree::is_dirty(w).unwrap_or(true)) {
                return err(
                    Code::Conflict,
                    format!(
                        "{} has uncommitted changes, so nothing could merge into {target}: \
                         commit them first",
                        at.display()
                    ),
                );
            }
        }
        if row.merge_approval == "manual" {
            return err(
                Code::Invalid,
                "an unattended run cannot wait for merge approval: use a board with approval auto",
            );
        }
        self.tx(|tx| {
            let row = must_board(tx, board)?;
            if matches!(row.status, BoardStatus::Done | BoardStatus::Cancelled) {
                return err(
                    Code::Conflict,
                    format!("board {board} is {}", row.status.as_str()),
                );
            }
            if let Some(old) = load(tx, board)? {
                if old.request == request {
                    return Ok(old);
                }
                return err(
                    Code::Conflict,
                    format!("board {board} already runs unattended for another request"),
                );
            }
            let state = Unattended {
                request: request.to_owned(),
                planner_session: uuid::Uuid::new_v4().to_string(),
            };
            let text = serde_json::to_string(&state).expect("plain strings serialize");
            set_meta(tx, &key(board), &text)?;
            Ok(state)
        })
    }
}

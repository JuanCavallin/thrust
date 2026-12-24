//! `thrust plan scaffold <plan> [--write] [--board <id> | --target <branch>]` (ADR 0002): the
//! file ops the plan's `interfaces.spec` implies at the target's tip; `--write` builds, checks,
//! commits and lands them on the target (`service::scaffold`).
//!
//! The target is `--board`'s target branch, else `--target`, else the branch checked out here.
//! With `--board` the board's check runs and the row and event are recorded on the board.
//!
//! Paths, the target branch and command output are repo and plan text: the text form prints them
//! only inside the untrusted block. Counts, the status, the stage and hashes stay outside.

use thrust_git::Git;

use crate::cli::*;
use crate::service::scaffold::{self, LandCx, ScaffoldOut, Status};

impl Cx {
    pub(in crate::cli) fn plan_scaffold(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan(&file)?;
        let repo = self.need_repo()?.clone();
        let git = Git::new(&repo.toplevel);
        if self.a.nonempty("board").is_some() && self.a.nonempty("target").is_some() {
            return Err(usage(
                "--board lands on the board's target branch; drop --target",
            ));
        }
        let svc = self.svc()?;
        let board =
            match self.a.nonempty("board") {
                Some(b) => {
                    let id = svc.resolve_board("", Some(b))?.id;
                    Some(svc.get_board(&id)?.ok_or_else(|| {
                        board_err(Code::NotFound, format!("board {id} not found"))
                    })?)
                }
                None => None,
            };
        let target = match (&board, self.a.nonempty("target")) {
            (Some(b), _) => b.target_ref.clone().ok_or_else(|| {
                board_err(
                    Code::Invalid,
                    format!(
                        "board {} has no target branch: the scaffold lands only on a worktree-mode board",
                        b.id
                    ),
                )
            })?,
            (None, Some(t)) => t.to_owned(),
            (None, None) => crate::service::merge::current_branch(&self.cwd).ok_or_else(|| {
                board_err(
                    Code::Invalid,
                    "HEAD is detached here; pass --target <branch> or --board <id>",
                )
            })?,
        };
        let out = if self.a.has("write") {
            let check = match &board {
                Some(b) => svc.board_check(&b.id)?,
                None => None,
            };
            let cx = LandCx {
                git: &git,
                board_id: board.as_ref().map(|b| b.id.as_str()),
                target: &target,
                check,
                timeout: scaffold::DEFAULT_TIMEOUT,
            };
            svc.land_scaffold(&cx, &plan)?
        } else {
            let mut o = scaffold::preview(&git, &target, &plan)?;
            o.board_id = board.map(|b| b.id);
            o
        };
        e.ok(&out, || scaffold_text(&out))
    }
}

/// The text form of a scaffold outcome, shared with `plan apply`.
pub(in crate::cli) fn scaffold_text(o: &ScaffoldOut) -> String {
    let what = match o.status {
        Status::Preview => format!(
            "scaffold: {} ops (preview; --write lands them)",
            o.ops.len()
        ),
        Status::Empty => "scaffold: the plan's interfaces.spec implies no file op".to_owned(),
        Status::Landed => format!(
            "scaffold: landed {} ops as {}",
            o.ops.len(),
            o.commit.as_deref().unwrap_or("")
        ),
        Status::Unchanged => format!(
            "scaffold: plan {} already landed{}; nothing to do",
            o.plan_hash,
            o.commit
                .as_deref()
                .map(|c| format!(" as {c}"))
                .unwrap_or_default()
        ),
        Status::Failed => format!(
            "scaffold: failed at {}; the target is unchanged and the board runs without a scaffold",
            o.stage.as_deref().unwrap_or("?")
        ),
    };
    let mut lines = vec![what, format!("plan hash: {}", o.plan_hash)];
    let mut items = vec![format!("target: {}", o.target)];
    items.extend(o.ops.iter().map(|op| {
        format!(
            "{} {} ({}{})",
            op.kind,
            op.path,
            op.role,
            op.owner
                .as_deref()
                .map(|k| format!(", owner {k}"))
                .unwrap_or_default()
        )
    }));
    items.extend(o.frozen.iter().map(|f| format!("frozen: {f}")));
    items.extend(o.unblocked.iter().map(|d| format!("no longer waits: {d}")));
    if let Some(t) = &o.tail {
        items.push(format!("output: {t}"));
    }
    let block = untrusted(&items, Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    lines.join("\n")
}

//! `thrust finding`: what a session reports about files outside its task.

use super::*;
use crate::service::unattended::findings::{FindingState, MAX_PATCH, NewFinding, Wait, describe};

/// Reads a finding's patch, no further than the size a finding takes.
fn read_patch(path: &Path) -> Result<String, CliError> {
    let refuse = |why: String| {
        board_err(
            Code::Invalid,
            format!("Cannot read {}: {why}", path.display()),
        )
    };
    let file = std::fs::File::open(path).map_err(|e| refuse(io_text(&e)))?;
    let mut text = String::new();
    let mut head = std::io::Read::take(file, MAX_PATCH as u64 + 1);
    std::io::Read::read_to_string(&mut head, &mut text).map_err(|e| refuse(io_text(&e)))?;
    if text.len() > MAX_PATCH {
        return Err(refuse(format!("a patch takes at most {MAX_PATCH} bytes")));
    }
    Ok(text)
}

impl Cx {
    /// The task on board `bid` that worker `sid` holds: none for a planner, `Err(())` for a worker
    /// of another board.
    pub(super) fn own_task(
        &self,
        svc: &Service<'_>,
        bid: &str,
        sid: &str,
    ) -> Result<Result<Option<String>, ()>, CliError> {
        let key = self.repo_key()?;
        let role = svc.role_of(sid, key.as_deref())?;
        if role.role != Role::Worker {
            return Ok(Ok(None));
        }
        for id in &role.own_tasks {
            if svc.get_task(id)?.is_some_and(|t| t.board_id == bid) {
                return Ok(Ok(Some(id.clone())));
            }
        }
        Ok(Err(()))
    }

    pub(super) fn finding_add(&self, e: &Emit) -> Out {
        let sid = self.session()?;
        let text = |flag: &str| {
            let v = self.a.nonempty(flag).map(str::to_owned);
            v.ok_or_else(|| usage(format!("--{flag} is required")))
        };
        let patch = match self.a.nonempty("patch") {
            None => None,
            Some(file) => Some(read_patch(Path::new(file))?),
        };
        let new = NewFinding {
            problem: text("problem")?,
            paths: list(Some(text("paths")?.as_str())),
            evidence: text("evidence")?,
            patch,
            blocking: self.a.has("blocking"),
            against_request: self.a.has("against-request"),
        };
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let from_task = self.own_task(&svc, &bid, &sid)?.map_err(|()| {
            BoardError::new(
                Code::Forbidden,
                "workers may only report findings on the board of their own task",
            )
        })?;
        let added = svc.add_finding(&bid, &sid, from_task.as_deref(), &new)?;
        e.ok(&added, || {
            let f = &added.finding;
            let how = if added.joined {
                "joined with one already reported"
            } else {
                "recorded"
            };
            let to = match f.state {
                FindingState::Planner => "the planner decides about it",
                FindingState::Deferred => "it waits for room on the board",
                FindingState::Declined => "it was declined",
                FindingState::Leaf => "it is a task of its own",
                FindingState::Attached | FindingState::Taken => {
                    "it is with the task that owns the files"
                }
            };
            let then = match &added.wait {
                None => "Carry on with your own task.",
                Some(Wait::Cycle(_)) => {
                    "Your task cannot wait: the task that deals with it waits for yours. Carry on \
                     without it."
                }
                Some(Wait::For(_) | Wait::Planner) => {
                    "Your task goes on in another session once this is settled: stop here."
                }
            };
            format!("finding {} {how}; {to}. {then}", f.id)
        })
    }

    pub(super) fn finding_answer(&self, e: &Emit, action: BoardAction) -> Out {
        let sid = self.session()?;
        let id = self.finding_id()?;
        let svc = self.svc()?;
        let f = if action == BoardAction::FindingTake {
            svc.take_finding(id, &sid)?
        } else {
            let Some(why) = self.a.nonempty("reason") else {
                return Err(usage("--reason is required"));
            };
            svc.decline_finding(id, &sid, why)?
        };
        e.ok(&f, || match f.state {
            FindingState::Declined => format!("finding {id} declined"),
            _ => format!("finding {id} is part of your task"),
        })
    }

    pub(super) fn finding_ls(&self, e: &Emit) -> Out {
        let svc = self.svc()?;
        let bid = self.board_id(&svc)?;
        let found = svc.findings(&bid)?;
        e.ok(&found, || {
            let items: Vec<String> = found
                .iter()
                .map(|f| {
                    let state = json!(f.state);
                    let state = state.as_str().unwrap_or_default();
                    format!("{} [{state}] {}: {}", f.id, f.paths.join(", "), f.problem)
                })
                .collect();
            let block = untrusted(&items, Cap::ALL);
            if block.is_empty() {
                "no findings".to_owned()
            } else {
                block
            }
        })
    }

    pub(super) fn finding_show(&self, e: &Emit) -> Out {
        let id = self.finding_id()?;
        let f = self.svc()?.finding(id)?;
        e.ok(&f, || {
            // Line by line: one item is cut to a line.
            let text = describe(&f, usize::MAX).replace('<', "&lt;");
            format!("<untrusted-board-content>\n{text}\n</untrusted-board-content>")
        })
    }

    fn finding_id(&self) -> Result<i64, CliError> {
        let id = self.a.need(2, "finding id")?;
        id.parse()
            .map_err(|_| usage("a finding's id is a number; see `thrust finding ls`"))
    }
}

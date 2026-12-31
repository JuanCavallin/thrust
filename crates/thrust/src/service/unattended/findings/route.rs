//! Brings a finding to the task that owns its files, or to one of its own.

use super::*;

impl Service<'_> {
    pub(super) fn insert_finding(
        &self,
        tx: &Tx,
        board: &str,
        new: &NewFinding,
        by: Reporter,
    ) -> Result<Finding> {
        let at = tx.now();
        tx.execute(
            "INSERT INTO findings (board_id, problem, paths_json, evidence, patch, blocking,
               reporters_json, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'planner', ?8, ?8)",
            rusqlite::params![
                board,
                new.problem,
                json!(new.paths).to_string(),
                new.evidence,
                new.patch,
                new.blocking,
                json!([by]).to_string(),
                at,
            ],
        )?;
        must_finding(tx, tx.last_insert_rowid())
    }

    /// Decides who deals with `f`; the caller saves it. `gone` are its paths that are no files on
    /// the target, `me` the reporter's task.
    pub(super) fn route_finding(
        &self,
        tx: &Tx,
        board: &Board,
        f: &mut Finding,
        gone: &[String],
        me: Option<&str>,
    ) -> Result<()> {
        let tasks = list_tasks(tx, &board.id)?;
        let owners = owners_of(&tasks, &f.paths, self.fold_case);
        let owner = match owners[..] {
            [] => None,
            [one] if Some(one.id.as_str()) != me => Some(one),
            _ => {
                let keys: Vec<&str> = owners.iter().map(|t| t.key.as_str()).collect();
                to_planner(f, format!("its files belong to {}", keys.join(", ")));
                return Ok(());
            }
        };
        match owner {
            Some(t) if t.status == TaskStatus::Failed => {
                to_planner(f, format!("its files belong to {}, which failed", t.key));
                Ok(())
            }
            Some(t) if t.status != TaskStatus::Review => {
                let group = self.patch_group(tx, t, f)?;
                match group {
                    Group::Joins => {
                        f.state = FindingState::Leaf;
                        f.leaf_task = Some(t.id.clone());
                        f.owner_task = None;
                    }
                    Group::Full => return self.finding_task(tx, board, &tasks, f, gone),
                    Group::No => attach(f, &t.id),
                }
                if t.status == TaskStatus::Running {
                    self.tell_owner(tx, t, f)
                } else {
                    self.cover(board, &tasks, t, f)
                }
            }
            _ => self.finding_task(tx, board, &tasks, f, gone),
        }
    }

    /// Whether the patch of `f` is reviewed together with those that task `t` was made for.
    pub(super) fn patch_group(&self, tx: &Tx, t: &Task, f: &Finding) -> Result<Group> {
        let Some(patch) = &f.patch else {
            return Ok(Group::No);
        };
        if !matches!(t.status, TaskStatus::Pending | TaskStatus::Ready) {
            return Ok(Group::No);
        }
        let of = of_task(tx, t)?;
        let held: Vec<usize> = of
            .iter()
            .filter(|o| o.leaf_task.is_some())
            .filter_map(|o| Some(o.patch.as_ref()?.len()))
            .collect();
        Ok(if held.is_empty() {
            Group::No
        } else if held.iter().sum::<usize>() + patch.len() <= MAX_GROUP {
            Group::Joins
        } else {
            Group::Full
        })
    }

    /// Lets the task `t`, which has not started, write the files of `f` that nobody owns.
    pub(super) fn cover(&self, board: &Board, tasks: &[Task], t: &Task, f: &Finding) -> Result<()> {
        if !matches!(t.status, TaskStatus::Pending | TaskStatus::Ready) {
            return Ok(());
        }
        let mut scope = t.write_scope.clone();
        for p in &f.paths {
            if owners_of(tasks, std::slice::from_ref(p), self.fold_case).is_empty() && !is_glob(p) {
                scope.push(p.clone());
            }
        }
        if scope.len() > t.write_scope.len() {
            let op = EditOp::Scope {
                task_id: t.id.clone(),
                write_scope: scope,
            };
            self.edit(&board.id, &[op])?;
        }
        Ok(())
    }

    pub(super) fn tell_owner(&self, tx: &Tx, t: &Task, f: &Finding) -> Result<()> {
        let Some(to) = t.claimed_by.as_deref() else {
            return Ok(());
        };
        let from = f
            .reporters
            .last()
            .map_or(RUNNER_SESSION, |r| r.session.as_str());
        let id = f.id;
        let body = format!(
            "{}\nIt concerns files of your task {}. Check it, then answer before `task done`: \
             `thrust finding take {id}` if you fix it in your task, or `thrust finding decline \
             {id} --reason <why>`.",
            describe(f, 0),
            t.key,
        );
        let msg = Self::insert_message(tx, &t.board_id, from, Some(to), &body, &tx.now())?;
        Self::event(
            tx,
            &t.board_id,
            EventType::Message,
            json!({ "messageId": msg, "to": to }),
            None,
            Some(from),
        )
        .map(drop)
    }

    /// Tells the worker who has `f` that it was reported again, with other files perhaps.
    pub(super) fn told_again(
        &self,
        tx: &Tx,
        board: &Board,
        tasks: &[Task],
        f: &Finding,
        against_request: bool,
    ) -> Result<()> {
        let Some(t) = f.task().and_then(|id| tasks.iter().find(|t| t.id == id)) else {
            return Ok(());
        };
        if f.state == FindingState::Leaf {
            self.cover(board, tasks, t, f)?;
        }
        let from = f.reporters.last().map(|r| r.session.as_str());
        let (Some(to), Some(from)) = (t.claimed_by.as_deref(), from) else {
            return Ok(());
        };
        if to == from {
            return Ok(());
        }
        let conflict = if against_request {
            " Its reporter says that it conflicts with the request."
        } else {
            ""
        };
        let body = format!(
            "{}\nThis was reported again and is with your task {}.{conflict}",
            describe(f, 0),
            t.key
        );
        let msg = Self::insert_message(tx, &t.board_id, from, Some(to), &body, &tx.now())?;
        Self::event(
            tx,
            &t.board_id,
            EventType::Message,
            json!({ "messageId": msg, "to": to }),
            None,
            Some(from),
        )
        .map(drop)
    }

    /// Makes a task of `f`, unless the planner has to look first or the board is full.
    pub(super) fn finding_task(
        &self,
        tx: &Tx,
        board: &Board,
        tasks: &[Task],
        f: &mut Finding,
        gone: &[String],
    ) -> Result<()> {
        if !gone.is_empty() {
            to_planner(f, format!("not a file on the target: {}", gone.join(", ")));
            return Ok(());
        }
        if let Some(p) = f.paths.iter().find(|p| is_glob(p)) {
            to_planner(f, format!("{p} reads as a pattern in a write scope"));
            return Ok(());
        }
        let open = tasks.iter().filter(|t| unfinished(t)).count();
        if open >= MAX_UNFINISHED && !f.blocking {
            f.state = FindingState::Deferred;
            f.owner_task = None;
            f.leaf_task = None;
            f.reason = Some(format!("the board has {open} unfinished tasks"));
            return Ok(());
        }
        // Finished work is what a finding is usually about, and a task whose files it shares is
        // one it will wait for.
        let known = |t: &&Task| !unfinished(t) || self.scopes_overlap(&t.write_scope, &f.paths);
        let query = RelatedQuery {
            text: Some(f.problem.clone()),
            paths: f.paths.clone(),
            exclude_task_ids: tasks.iter().filter(known).map(|t| t.id.clone()).collect(),
            ..Default::default()
        };
        let hits = Self::related_in_with(tx, &board.id, &query, Vec::new())?;
        if let Some(h) = hits.iter().find(|h| h.strength == Strength::Strong) {
            let key = must_task(tx, &h.task_id)?.key;
            to_planner(f, format!("task {key} looks like the same work"));
            return Ok(());
        }
        let (title, acceptance) = if f.patch.is_some() {
            (
                format!("Review, test and merge a patch: {}", head(&f.problem, 100)),
                format!(
                    "WHEN the patch of finding {} is merged, corrected where the review shows that \
                     it is wrong, the problem it reports SHALL be gone, shown by a test that fails \
                     without the change.",
                    f.id
                ),
            )
        } else {
            (
                format!("Fix: {}", head(&f.problem, 100)),
                format!(
                    "WHEN this change is merged, the problem that finding {} reports SHALL be gone, \
                     shown by a test that fails without the change.",
                    f.id
                ),
            )
        };
        let taken: Vec<String> = tasks.iter().map(|t| t.key.clone()).collect();
        let key = unique_key(&format!("finding-{}", f.id), &taken);
        let view = self.edit(
            &board.id,
            &[EditOp::Add {
                tasks: vec![PlannedTask {
                    key: key.clone(),
                    title,
                    acceptance,
                    write_scope: f.paths.clone(),
                    depends_on_keys: Vec::new(),
                    workflow_id: "default".into(),
                    criteria: None,
                    extra: Default::default(),
                }],
            }],
        )?;
        let made = view.tasks.into_iter().find(|t| t.key == key);
        f.state = FindingState::Leaf;
        f.leaf_task = Some(made.expect("the added task is on the board").id);
        f.owner_task = None;
        f.reason = None;
        Ok(())
    }

    /// Makes the reporter's task wait for whoever deals with `f`.
    pub(super) fn wait_for_finding(
        &self,
        tx: &Tx,
        f: &Finding,
        reporter: &str,
    ) -> Result<Option<Wait>> {
        let t = must_task(tx, reporter)?;
        let waiting = t.status == TaskStatus::Blocked && waits_for_planner(t.reason.as_deref());
        if !waiting
            && !matches!(
                t.status,
                TaskStatus::Running | TaskStatus::Pending | TaskStatus::Ready
            )
        {
            return Ok(None);
        }
        let stop = |reason: &str| {
            let opts = StatusOpts {
                reason: Some(reason),
                clear_claim: true,
                ..Default::default()
            };
            Self::set_status(tx, &t, TaskStatus::Blocked, opts)
        };
        let Some(on) = f.task() else {
            if t.status == TaskStatus::Running {
                stop(&waits_reason(f.id))?;
            }
            return Ok(Some(Wait::Planner));
        };
        let on = must_task(tx, on)?;
        if waits_for(&list_tasks(tx, &t.board_id)?, &on.id, &t.id) {
            if waiting {
                self.retry(&t.id)?;
            }
            return Ok(Some(Wait::Cycle(on.key)));
        }
        if t.status == TaskStatus::Running {
            stop(&format!("waits for {}, see finding {}", on.key, f.id))?;
        }
        if matches!(t.status, TaskStatus::Running | TaskStatus::Blocked) {
            self.retry(&t.id)?;
        }
        if !t.depends_on.contains(&on.id) {
            let mut deps = t.depends_on.clone();
            deps.push(on.id.clone());
            self.edit(&t.board_id, &[waits_on(&t.id, deps)])?;
        }
        Ok(Some(Wait::For(on.key)))
    }

    /// The tasks that waited for `f`, once it is with somebody new or was declined.
    pub(super) fn settle_waiting(&self, tx: &Tx, f: &Finding) -> Result<()> {
        for id in f.blocked_tasks() {
            let t = must_task(tx, id)?;
            // One that already runs again has seen how things stand.
            if t.status == TaskStatus::Running {
                continue;
            }
            if f.state != FindingState::Declined {
                self.wait_for_finding(tx, f, id)?;
            } else if t.status == TaskStatus::Blocked
                && t.reason.as_deref() == Some(waits_reason(f.id).as_str())
            {
                self.retry(id)?;
            }
        }
        Ok(())
    }
}

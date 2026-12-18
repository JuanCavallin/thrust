//! One board can have an independent pause for each executor. Decisions are
//! bound to a single window so a delayed answer cannot approve a later switch.
use super::{BoardView, Code, Executor, Result, Service, err, must_task};
use crate::clock::{Clock, iso};
use thrust_core::{
    edit::EditOp,
    executor::{OnLimit, UsagePause},
    state::TaskStatus,
};
use thrust_store::rusqlite::params;

impl Service<'_> {
    pub fn with_routing(mut self, provider: Option<Executor>, executor: Option<Executor>) -> Self {
        if let Some(p) = provider {
            self.provider = p;
        }
        self.executor = executor;
        self
    }

    pub fn edit_routing(&self, board: &str, id: &str, ops: &[EditOp]) -> Result<BoardView> {
        self.tx(|tx|{
            if let Some(executor)=self.executor {
                let t=must_task(tx,id)?;
                if t.board_id!=board || !matches!(t.status,TaskStatus::Ready|TaskStatus::Pending) {
                    return err(Code::Conflict,"only pending or ready tasks can change executor");
                }
                tx.execute("UPDATE tasks SET executor=?2, updated_at=?3,
                    plan_json=CASE WHEN plan_json IS NULL THEN NULL ELSE json_set(plan_json,'$.executor',?2) END WHERE id=?1",
                    params![id,executor.name(),tx.now()])?;
            }
            if ops.is_empty(){self.show(board)}else{self.edit(board,ops)}
        })
    }

    pub fn annotate_routing(&self, view: &mut BoardView, pauses: &[UsagePause]) -> Result<()> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT executor FROM run_sessions WHERE id=?1 AND task_id=?2 AND ended_at IS NULL",
            )?;
            use thrust_store::rusqlite::OptionalExtension;
            for task in &mut view.tasks {
                if let Some(sid) = &task.claimed_by {
                    task.running_with = stmt
                        .query_row([sid, &task.id], |r| super::executor_col(r, 0))
                        .optional()?;
                }
                if task.status == TaskStatus::Ready
                    && thrust_core::executor::route(task.executor, pauses).is_none()
                {
                    task.display_status = Some("paused_usage");
                }
            }
            Ok(())
        })
    }

    pub fn pauses(&self, board: &str) -> Result<Vec<UsagePause>> {
        self.read(|c| {
            let mut st = c.prepare(
                "SELECT id,provider,until_at,reason,decision,decided_by FROM usage_pauses
                WHERE board_id=?1 AND until_at>?2 ORDER BY id",
            )?;
            Ok(st
                .query_map(params![board, iso(Clock::now())], |r| {
                    Ok(UsagePause {
                        id: r.get(0)?,
                        provider: super::executor_col(r, 1)?,
                        until: r.get(2)?,
                        reason: r.get(3)?,
                        decision: r.get(4)?,
                        decided_by: r.get(5)?,
                    })
                })?
                .collect::<std::result::Result<_, _>>()?)
        })
    }

    /// Records that `provider` is paused until `until`. One pause per board, provider and
    /// window: a pause inside a live one only extends it, and returns `None` like an `until`
    /// already past. A new pause is settled by `policy`: `None` (no other CLI to switch to, or
    /// a login problem) records `unavailable`; `ask` leaves it `pending` for the person;
    /// `switch` and `wait` record their answer as the policy's. Returns the new id and decision.
    pub fn pause_provider(
        &self,
        board: &str,
        provider: Executor,
        until: &str,
        reason: &str,
        policy: Option<OnLimit>,
    ) -> Result<Option<(i64, &'static str)>> {
        self.tx(|tx| {
            let now = iso(Clock::now());
            if until <= now.as_str() {
                return Ok(None);
            }
            if tx.execute(
                "UPDATE usage_pauses SET until_at=max(until_at,?3),
                reason=CASE WHEN ?4='low_usage' THEN reason ELSE ?4 END
                WHERE board_id=?1 AND provider=?2 AND until_at>?5",
                params![board, provider.name(), until, reason, now],
            )? != 0
            {
                return Ok(None);
            }
            let (decision, by) = match policy.filter(|_| reason != "auth") {
                None => ("unavailable", None),
                Some(OnLimit::Ask) => ("pending", None),
                Some(OnLimit::Switch) => ("accepted", Some("policy")),
                Some(OnLimit::Wait) => ("declined", Some("policy")),
            };
            tx.execute(
                "INSERT INTO usage_pauses(board_id,provider,until_at,reason,decision,decided_by)
                VALUES(?1,?2,?3,?4,?5,?6)",
                params![board, provider.name(), until, reason, decision, by],
            )?;
            Ok(Some((tx.last_insert_rowid(), decision)))
        })
    }

    pub fn answer_handoff(&self, board: &str, id: i64, accept: bool) -> Result<()> {
        self.tx(|tx| {
            if tx.execute(
                "UPDATE usage_pauses SET decision=?3, decided_by='user' WHERE board_id=?1 AND id=?2
                AND decision='pending' AND until_at>?4",
                params![
                    board,
                    id,
                    if accept { "accepted" } else { "declined" },
                    iso(Clock::now())
                ],
            )? != 1
            {
                return err(
                    Code::Conflict,
                    "no pending handoff for this board and window",
                );
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thrust_store::{OpenMode, Store};

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(&dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
        crate::clock::install(&mut db);
        db.write(|tx| {
            tx.execute(
                "INSERT INTO boards (id, repo_root, title, status, created_at, updated_at)
                 VALUES ('b', '/r/.git', 't', 'running', 'x', 'x')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        (dir, db)
    }

    fn later(secs: i64) -> String {
        iso(Clock::now() + jiff::SignedDuration::from_secs(secs))
    }

    fn settled(p: &UsagePause) -> (Executor, &str, &str, Option<&str>) {
        (
            p.provider,
            p.reason.as_str(),
            p.decision.as_str(),
            p.decided_by.as_deref(),
        )
    }

    #[test]
    fn one_request_per_provider_window() {
        let (_d, db) = store();
        let svc = Service::new(&db, false);
        let ask = Some(OnLimit::Ask);
        let first = svc
            .pause_provider("b", Executor::Claude, &later(60), "low_usage", ask)
            .unwrap();
        assert_eq!(first.map(|f| f.1), Some("pending"), "the first pause asks");
        // The same window again, and its hard limit, extend it without a second question.
        let end = later(120);
        for reason in ["low_usage", "usage_limit"] {
            let again = svc
                .pause_provider("b", Executor::Claude, &end, reason, ask)
                .unwrap();
            assert_eq!(again, None);
        }
        let p = svc.pauses("b").unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].reason.as_str(), p[0].until.as_str()),
            ("usage_limit", end.as_str())
        );
        assert_eq!(p[0].decision, "pending");
        // A window already over is no pause.
        assert_eq!(
            svc.pause_provider("b", Executor::Codex, &later(-1), "usage_limit", ask)
                .unwrap(),
            None
        );
        assert_eq!(svc.pauses("b").unwrap().len(), 1);
    }

    #[test]
    fn auth_and_no_alternative_never_ask_or_switch() {
        let (_d, db) = store();
        let svc = Service::new(&db, false);
        let sw = Some(OnLimit::Switch);
        svc.pause_provider("b", Executor::Codex, &later(60), "auth", sw)
            .unwrap();
        svc.pause_provider("b", Executor::Claude, &later(60), "usage_limit", None)
            .unwrap();
        let p = svc.pauses("b").unwrap();
        assert_eq!(
            p.iter().map(settled).collect::<Vec<_>>(),
            [
                (Executor::Codex, "auth", "unavailable", None),
                (Executor::Claude, "usage_limit", "unavailable", None)
            ]
        );
        // Both limited: nothing routes, so the runner waits for a reset.
        for e in [Executor::Claude, Executor::Codex] {
            assert_eq!(thrust_core::executor::route(e, &p), None);
        }
    }

    #[test]
    fn a_standing_policy_answers_for_the_person() {
        let (_d, db) = store();
        let svc = Service::new(&db, false);
        let sw = svc
            .pause_provider(
                "b",
                Executor::Claude,
                &later(60),
                "usage_limit",
                Some(OnLimit::Switch),
            )
            .unwrap();
        assert_eq!(sw.map(|s| s.1), Some("accepted"));
        let p = svc.pauses("b").unwrap();
        assert_eq!(
            settled(&p[0]),
            (Executor::Claude, "usage_limit", "accepted", Some("policy"))
        );
        assert_eq!(
            thrust_core::executor::route(Executor::Claude, &p),
            Some(Executor::Codex)
        );
        // Nothing is left to answer.
        assert!(svc.answer_handoff("b", sw.unwrap().0, false).is_err());

        let w = svc
            .pause_provider(
                "b",
                Executor::Codex,
                &later(60),
                "low_usage",
                Some(OnLimit::Wait),
            )
            .unwrap();
        assert_eq!(w.map(|w| w.1), Some("declined"));
        let p = svc.pauses("b").unwrap();
        assert_eq!(
            settled(&p[1]),
            (Executor::Codex, "low_usage", "declined", Some("policy"))
        );
        // Codex is paused now too, so Claude's tasks no longer have anywhere to go.
        assert_eq!(thrust_core::executor::route(Executor::Claude, &p), None);
    }

    #[test]
    fn an_answer_applies_once_and_only_to_its_board_and_window() {
        let (_d, db) = store();
        let svc = Service::new(&db, false);
        let (id, _) = svc
            .pause_provider(
                "b",
                Executor::Codex,
                &later(60),
                "usage_limit",
                Some(OnLimit::Ask),
            )
            .unwrap()
            .unwrap();
        assert!(svc.answer_handoff("other", id, true).is_err());
        svc.answer_handoff("b", id, false).unwrap();
        assert!(
            svc.answer_handoff("b", id, true).is_err(),
            "already declined"
        );
        let p = svc.pauses("b").unwrap();
        assert_eq!(
            settled(&p[0]),
            (Executor::Codex, "usage_limit", "declined", Some("user"))
        );
        assert_eq!(thrust_core::executor::route(Executor::Codex, &p), None);
        assert_eq!(
            thrust_core::executor::route(Executor::Claude, &p),
            Some(Executor::Claude),
            "unrelated work continues"
        );
        // A window that has ended cannot be approved late.
        db.write(|tx| {
            tx.execute(
                "INSERT INTO usage_pauses (board_id, provider, until_at, reason, decision)
                 VALUES ('b', 'claude', ?1, 'usage_limit', 'pending')",
                [later(-5)],
            )?;
            Ok(())
        })
        .unwrap();
        let expired: i64 = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT max(id) FROM usage_pauses WHERE provider='claude'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert!(svc.answer_handoff("b", expired, true).is_err());
    }
}

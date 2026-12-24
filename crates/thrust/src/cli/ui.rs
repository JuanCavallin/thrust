//! `thrust ui`: the Claude Code board pane's local protocol.
//!
//! `snapshot` is a read-only superset of `board map --json` v1 (it never creates the DB, never
//! releases `--until` blocks and never advances a session's `msg inbox` cursor). The writes are
//! the pane's decision actions; each re-checks the board, the caller's role and, for merge and
//! retry actions, the task revision the person saw, so a stale pane cannot act twice.
use super::*;
use crate::service::reeval::regulate;
use crate::service::{self, BoardError, merge};
use thrust_store::{Conn, Tx, rusqlite::OptionalExtension};

/// Open questions a board keeps at once. They live in `meta`, apart from the message inbox, so
/// an agent reading its messages never clears something that waits for the person.
const MAX_QUESTIONS: usize = 24;
const MAX_BODY: usize = 4096;
/// Characters kept of free text in a snapshot row (notes, reasons, gate output).
const CLIP: usize = 400;

impl Cx {
    pub(super) fn ui(&self, cmd: &str) -> Out {
        let empty = || Ok((r#"{"v":1,"board":null}"#.to_owned(), 0));
        let read_only = matches!(cmd, "snapshot" | "activity" | "changes" | "session");
        let Some(repo) = self.repo_key()? else {
            return if cmd == "snapshot" {
                empty()
            } else {
                Err(usage("not in a repository"))
            };
        };
        let mut db = match Store::open(&db_path(), OpenMode::NoCreate) {
            Ok(db) => db,
            Err(StoreError::NotFound(_)) if cmd == "snapshot" => return empty(),
            Err(StoreError::NotFound(_)) if read_only => {
                return Err(BoardError::new(Code::NotFound, "No board database yet").into());
            }
            Err(e) => return Err(e.into()),
        };
        clock::install(&mut db);
        let svc = Service::new(&db, self.fold_case());
        let board = self.a.nonempty("board");
        if cmd == "snapshot" {
            let session = self.a.nonempty("session");
            let path = db_path();
            let path = path.to_string_lossy();
            let data = svc.read(|c| snapshot(&svc, c, &repo, board, session, &path))?;
            return Ok((json_line(&data), 0));
        }
        if cmd == "session" {
            let board = board.ok_or_else(|| usage("--board required"))?;
            let task = self
                .a
                .nonempty("task")
                .ok_or_else(|| usage("--task required"))?;
            let target = svc.read(|c| {
                let (_, t) = resolve(c, &repo, board, task)?;
                session_window::target(c, &t.id)
            })?;
            let command =
                session_window::open(&target).map_err(|e| BoardError::new(Code::Unavailable, e))?;
            let data = json!({"ok": true, "session": target.session, "command": command});
            return Ok((json_line(&data), 0));
        }
        if read_only {
            let board = board.ok_or_else(|| usage("--board required"))?;
            let task = self
                .a
                .nonempty("task")
                .ok_or_else(|| usage("--task required"))?;
            let data = if cmd == "activity" {
                svc.read(|c| activity(c, &repo, board, task))?
            } else {
                svc.read(|c| changes(c, &repo, board, task))?
            };
            return Ok((json_line(&data), 0));
        }
        let act = Act {
            svc: &svc,
            repo: &repo,
            sid: self.session()?,
            board: board.ok_or_else(|| usage("--board required"))?,
            key: self.a.nonempty("key").unwrap_or_default(),
            rev: self.a.nonempty("rev"),
            body: self.a.nonempty("body").unwrap_or_default().trim(),
            approval: self.a.nonempty("approval"),
            fix_limit: self.a.nonempty("fix-limit"),
            workers: self.a.nonempty("workers"),
            session_mem: self.a.nonempty("session-mem"),
            autonomy: self.a.nonempty("autonomy"),
        };
        svc.tx(|tx| act.run(tx, cmd))?;
        Ok((r#"{"ok":true}"#.into(), 0))
    }
}

/// One pane action and what it was given.
struct Act<'a> {
    svc: &'a Service<'a>,
    repo: &'a str,
    sid: String,
    board: &'a str,
    key: &'a str,
    rev: Option<&'a str>,
    body: &'a str,
    approval: Option<&'a str>,
    fix_limit: Option<&'a str>,
    workers: Option<&'a str>,
    session_mem: Option<&'a str>,
    autonomy: Option<&'a str>,
}

fn stale() -> BoardError {
    BoardError::new(Code::Conflict, "Board changed. Refresh and review again.")
}

impl Act<'_> {
    fn run(&self, tx: &Tx, cmd: &str) -> service::Result<()> {
        let b = self.svc.get_board(self.board)?.ok_or_else(stale)?;
        if b.repo_root != self.repo || !b.status.is_open() || b.managed_on().is_some() {
            return Err(stale());
        }
        // Any session may ask; every other action is the planner's.
        if cmd != "ask" {
            let role = self.svc.role_of(&self.sid, Some(self.repo))?;
            authorize(&role, BoardAction::BoardEdit, None)?;
        }
        let needs_body = matches!(cmd, "ask" | "answer" | "dismiss" | "reject");
        if self.body.len() > MAX_BODY || (needs_body && self.body.is_empty()) {
            return Err(BoardError::new(
                Code::Invalid,
                "Enter a message of 1–4096 bytes.",
            ));
        }
        match cmd {
            "ask" => self.ask(tx),
            "answer" => self.answer(tx),
            "accept" | "dismiss" => self.proposal(cmd == "accept"),
            "approve" | "reject" | "retry" => self.review(tx, cmd),
            "stop" => self.stop(tx),
            "set" => self.set(tx, &b),
            "resolve" => self.resolve(tx),
            _ => Err(BoardError::new(Code::Invalid, "Unknown UI command")),
        }
    }

    fn ask(&self, tx: &Tx) -> service::Result<()> {
        let mut qs = questions(tx, self.board)?;
        // Asking the same thing twice is one question.
        if qs
            .iter()
            .any(|q| q["from"] == self.sid && q["body"] == self.body)
        {
            return Ok(());
        }
        if qs.len() >= MAX_QUESTIONS {
            return Err(BoardError::new(Code::Conflict, "Too many open questions"));
        }
        qs.push(json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "from": self.sid,
            "body": self.body,
            "at": tx.now(),
        }));
        save(tx, self.board, qs)
    }

    /// Replies to the asker through the board's messages and closes the question.
    fn answer(&self, tx: &Tx) -> service::Result<()> {
        let mut qs = questions(tx, self.board)?;
        let pos = qs
            .iter()
            .position(|q| q["id"] == self.key)
            .ok_or_else(stale)?;
        let q = qs.remove(pos);
        let to = q["from"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(stale)?;
        let asked = q["body"].as_str().unwrap_or_default();
        let reply = format!("Reply to {asked}: {}", self.body);
        self.svc.send(self.board, &self.sid, Some(to), &reply)?;
        save(tx, self.board, qs)
    }

    fn proposal(&self, accept: bool) -> service::Result<()> {
        let open = self
            .svc
            .proposals(self.board, Some(ProposalStatus::Proposed))?;
        if !open.iter().any(|p| p.id == self.key) {
            return Err(stale());
        }
        self.not_the_loops(if accept { "accept" } else { "dismiss" })?;
        if accept {
            self.svc.accept_proposal(self.key, Some(&self.sid), None)?;
        } else {
            self.svc
                .dismiss_proposal(self.key, Some(&self.sid), Some(self.body))?;
        }
        Ok(())
    }

    /// Only a person at a terminal judges what the loop filed.
    fn not_the_loops(&self, cmd: &str) -> service::Result<()> {
        if service::looprun::filed_by_loop(self.svc, self.key) {
            return service::err(
                service::Code::Conflict,
                format!(
                    "the loop filed this; in a terminal run: thrust task {cmd} {}",
                    self.key
                ),
            );
        }
        Ok(())
    }

    /// `set`: the board's merge approval (worktree boards), fix-chain limit, live worker cap,
    /// per-session memory charge and autonomy.
    fn set(&self, tx: &Tx, b: &service::Board) -> service::Result<()> {
        let limit = self
            .fix_limit
            .map(|v| {
                v.parse::<u32>()
                    .ok()
                    .filter(|n| *n <= merge::runner::MAX_FIX_LIMIT)
                    .ok_or_else(|| BoardError::new(Code::Invalid, "--fix-limit takes 0 to 3"))
            })
            .transpose()?;
        let workers = self
            .workers
            .map(|v| crate::runner::cap::parse(v).map_err(|e| BoardError::new(Code::Invalid, e)))
            .transpose()?;
        let session_mem = self
            .session_mem
            .map(|v| {
                crate::runner::cap::parse_session_mem(v)
                    .map_err(|e| BoardError::new(Code::Invalid, format!("--session-mem: {e}")))
            })
            .transpose()?;
        let autonomy = self
            .autonomy
            .map(|v| regulate::parse_autonomy(v).map_err(|e| BoardError::new(Code::Invalid, e)))
            .transpose()?;
        if self.approval.is_none()
            && limit.is_none()
            && workers.is_none()
            && session_mem.is_none()
            && autonomy.is_none()
        {
            return Err(BoardError::new(
                Code::Invalid,
                "Give --approval, --fix-limit, --workers, --session-mem or --autonomy",
            ));
        }
        if self.approval.is_some() && b.mode != service::BoardMode::Worktree {
            return Err(BoardError::new(
                Code::Conflict,
                "Merge approval applies to worktree boards only",
            ));
        }
        if let Some(a) = self.approval {
            self.svc.set_merge_approval(self.board, a)?;
        }
        if let Some(n) = limit {
            tx.execute(
                "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
                [format!("ui.fix_limit:{}", self.board), n.to_string()],
            )?;
        }
        if let Some(w) = workers {
            crate::runner::cap::set(tx, self.board, w)?;
        }
        if let Some(m) = session_mem {
            crate::runner::cap::set_session_mem(tx, self.board, m)?;
        }
        if let Some(a) = autonomy {
            regulate::set_autonomy(tx, self.board, a)?;
        }
        Ok(())
    }

    /// `resolve`: takes a problem the person dealt with elsewhere out of the inbox. A question
    /// closes without a reply; a proposal is dismissed (the body, else "Resolved", is the
    /// reason); a task's problem (a failure, a block, a held merge) is hidden at the revision the
    /// person saw, so anything new on that task brings it back.
    fn resolve(&self, tx: &Tx) -> service::Result<()> {
        let mut qs = questions(tx, self.board)?;
        if let Some(pos) = qs.iter().position(|q| q["id"] == self.key) {
            qs.remove(pos);
            return save(tx, self.board, qs);
        }
        let open = self
            .svc
            .proposals(self.board, Some(ProposalStatus::Proposed))?;
        if open.iter().any(|p| p.id == self.key) {
            self.not_the_loops("dismiss")?;
            let why = if self.body.is_empty() {
                "Resolved"
            } else {
                self.body
            };
            self.svc
                .dismiss_proposal(self.key, Some(&self.sid), Some(why))?;
            return Ok(());
        }
        let t = self.svc.get_task(self.key)?.ok_or_else(stale)?;
        let m = merge::queue::latest_for_task(tx, self.key)?;
        let rev = revision(tx, &t, m.as_ref())?;
        if t.board_id != self.board || self.rev != Some(rev.as_str()) {
            return Err(stale());
        }
        let mut hidden = resolved(tx, self.board)?;
        // An entry whose task moved on hides nothing any more: drop it.
        let mut keep = serde_json::Map::new();
        for (id, seen) in hidden.iter() {
            let Some(other) = self.svc.get_task(id)? else {
                continue;
            };
            let m = merge::queue::latest_for_task(tx, id)?;
            if seen.as_str() == Some(revision(tx, &other, m.as_ref())?.as_str()) {
                keep.insert(id.clone(), seen.clone());
            }
        }
        hidden = keep;
        hidden.insert(t.id.clone(), Value::String(rev));
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
            [
                format!("ui.resolved:{}", self.board),
                Value::Object(hidden).to_string(),
            ],
        )?;
        Ok(())
    }

    /// `stop` ("Stop recovery"): cancels the task's pending, ready and running fix tasks and
    /// leaves its merge item held, against the revision the person saw.
    fn stop(&self, tx: &Tx) -> service::Result<()> {
        let t = self.svc.get_task(self.key)?.ok_or_else(stale)?;
        let m = merge::queue::latest_for_task(tx, self.key)?;
        if t.board_id != self.board || self.rev != Some(revision(tx, &t, m.as_ref())?.as_str()) {
            return Err(stale());
        }
        let prefix = format!("{}-fix-", chain_root(&t.key).0);
        let active: Vec<Task> = service::list_tasks(tx, self.board)?
            .into_iter()
            .filter(|x| {
                x.key
                    .strip_prefix(&prefix)
                    .is_some_and(|n| n.parse::<u32>().is_ok())
                    && matches!(x.status.as_str(), "pending" | "ready" | "running")
            })
            .collect();
        if active.is_empty() {
            return Err(BoardError::new(
                Code::Conflict,
                "No active fix chain to stop for this task.",
            ));
        }
        for f in &active {
            self.svc.cancel_task(&f.id)?;
        }
        if let Some(i) = m
            && i.state != merge::ItemState::Landed
        {
            merge::queue::set_state_in(
                tx,
                &i.id,
                merge::ItemState::Held,
                Some("recovery stopped"),
            )?;
        }
        Ok(())
    }

    /// Merge approval, rejection and task retry: only against the revision the person saw.
    fn review(&self, tx: &Tx, cmd: &str) -> service::Result<()> {
        let t = self.svc.get_task(self.key)?.ok_or_else(stale)?;
        let m = merge::queue::latest_for_task(tx, self.key)?;
        if t.board_id != self.board || self.rev != Some(revision(tx, &t, m.as_ref())?.as_str()) {
            return Err(stale());
        }
        if cmd == "retry" {
            // A linked fix is already recovering this task: a retry would duplicate the work.
            if fix_key(&t, m.as_ref()).is_some() {
                return Err(stale());
            }
            self.svc.retry(self.key)?;
            return Ok(());
        }
        let waiting = matches!(
            m.map(|i| i.state),
            Some(
                merge::ItemState::AwaitingApproval
                    | merge::ItemState::Held
                    | merge::ItemState::Stale
            )
        );
        if !waiting || t.status.as_str() != "review" {
            return Err(stale());
        }
        if service::looprun::is_loop_board(self.svc, &t.board_id) {
            return service::err(
                service::Code::Conflict,
                format!(
                    "the loop made this board; in a terminal run: thrust merge {cmd} {}",
                    self.key
                ),
            );
        }
        if cmd == "approve" {
            merge::approve(self.svc, self.key)?;
        } else {
            merge::reject(self.svc, self.key, self.body)?;
        }
        Ok(())
    }
}

fn questions(c: &Conn, bid: &str) -> service::Result<Vec<Value>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [format!("ui.questions:{bid}")],
            |r| r.get(0),
        )
        .optional()?;
    serde_json::from_str(raw.as_deref().unwrap_or("[]"))
        .map_err(|_| BoardError::new(Code::Invalid, "Invalid question record"))
}

/// Task problems the person resolved: task id to the revision they resolved it at.
fn resolved(c: &Conn, bid: &str) -> service::Result<serde_json::Map<String, Value>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [format!("ui.resolved:{bid}")],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default())
}

fn save(c: &Conn, bid: &str, qs: Vec<Value>) -> service::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)",
        [format!("ui.questions:{bid}"), Value::Array(qs).to_string()],
    )?;
    Ok(())
}

/// Changes whenever the task, its events or its latest merge item change.
fn revision(c: &Conn, t: &Task, m: Option<&merge::MergeItem>) -> service::Result<String> {
    Ok(rev_of(facts(c, t)?.seq, t, m))
}

fn rev_of(seq: i64, t: &Task, m: Option<&merge::MergeItem>) -> String {
    let item = m
        .map(|i| {
            format!(
                "{}:{}:{}:{}:{}",
                i.id,
                i.state,
                i.attempt,
                i.updated_at,
                i.gate_sha.as_deref().unwrap_or("")
            )
        })
        .unwrap_or_default();
    format!("{seq}:{}:{}:{item}", t.status.as_str(), t.updated_at)
}

/// What the event log and the run table say about one task, in one statement: the latest claim,
/// the native agent started for it since that claim, the last verify output, whether a headless
/// run holds it, and the task's latest event sequence. Identity comes only from claims and
/// `agent.started` events, never from names.
struct Facts {
    claimed_at: Option<String>,
    agent: Option<String>,
    evidence: Option<String>,
    headless: bool,
    seq: i64,
    /// The task's latest headless session, as [`run_sql`] builds it.
    run: Option<Value>,
}

/// The latest `run_sessions` row of the task bound to `?{p}`, with its newest step, as one JSON
/// object (the snapshot row's and `ui activity`'s `run`).
fn run_sql(p: u8) -> String {
    format!(
        "(SELECT json_object('session', s.id, 'started', s.started_at, 'ended', s.ended_at, \
           'tokens_in', s.tokens_in, 'tokens_out', s.tokens_out, 'cost', s.cost_usd, \
           'text', s.last_text, \
           'step', (SELECT json_object('at', x.at, 'tool', x.tool, 'summary', x.summary, \
                                       'result', x.result) \
                    FROM run_steps x WHERE x.session_id = s.id ORDER BY x.id DESC LIMIT 1)) \
         FROM run_sessions s WHERE s.task_id = ?{p} ORDER BY s.started_at DESC, s.rowid DESC LIMIT 1)"
    )
}

/// Parses [`run_sql`]'s output; the nested `step` came through as JSON text.
fn run_value(raw: Option<String>) -> Option<Value> {
    let mut v: Value = serde_json::from_str(&raw?).ok()?;
    if let Some(Value::String(s)) = v.get("step") {
        v["step"] = serde_json::from_str(s).unwrap_or(Value::Null);
    }
    Some(v)
}

fn facts(c: &Conn, t: &Task) -> service::Result<Facts> {
    const CLAIM: &str = "FROM events WHERE board_id=?1 AND task_id=?2 AND type='task.claimed'";
    let sql = format!(
        "SELECT (SELECT at {CLAIM} ORDER BY seq DESC LIMIT 1), \
         (SELECT json_extract(data_json,'$.agent_id') FROM events \
          WHERE board_id=?1 AND type='agent.started' AND session_id=?3 \
          AND json_extract(data_json,'$.taskId')=?2 \
          AND seq>coalesce((SELECT max(seq) {CLAIM}),0) \
          AND json_extract(data_json,'$.agent_id') IS NOT NULL ORDER BY seq DESC LIMIT 1), \
         (SELECT substr(json_extract(data_json,'$.output'),-480) FROM evidence \
          WHERE task_id=?2 AND kind='verify' ORDER BY id DESC LIMIT 1), \
         EXISTS(SELECT 1 FROM run_sessions WHERE id=?3 AND task_id=?2 AND ended_at IS NULL), \
         (SELECT coalesce(max(seq),0) FROM events WHERE board_id=?1 AND task_id=?2), \
         {}",
        run_sql(2)
    );
    let params = thrust_store::rusqlite::params![t.board_id, t.id, t.claimed_by];
    Ok(c.prepare_cached(&sql)?.query_row(params, |r| {
        Ok(Facts {
            claimed_at: r.get(0)?,
            agent: r.get(1)?,
            evidence: r.get(2)?,
            headless: r.get(3)?,
            seq: r.get(4)?,
            run: run_value(r.get(5)?),
        })
    })?)
}

/// The key of the linked fix task the merge runner made for a failed task, if any.
fn fix_key<'a>(t: &Task, m: Option<&'a merge::MergeItem>) -> Option<&'a str> {
    let item = m?;
    let failed_merge = matches!(
        item.state,
        merge::ItemState::Conflict | merge::ItemState::Red
    );
    if t.status.as_str() != "failed" || !failed_merge {
        return None;
    }
    item.reason
        .as_deref()?
        .split_once(" → ")
        .map(|(_, key)| key)
}

/// A task key split into its chain's root key and, for a fix task (`<root>-fix-<n>`), its n.
fn chain_root(key: &str) -> (&str, Option<u32>) {
    key.rsplit_once("-fix-")
        .and_then(|(root, n)| Some((root, n.parse::<u32>().ok()?)))
        .map_or((key, None), |(r, n)| (r, Some(n)))
}

/// The fix generation reached in the chain of the task `key`: the highest `<root>-fix-<n>` on
/// the board, 0 when it has none.
fn attempt_of(tasks: &[Task], key: &str) -> u32 {
    let root = chain_root(key).0;
    tasks
        .iter()
        .filter_map(|t| match chain_root(&t.key) {
            (r, Some(n)) if r == root => Some(n),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

fn clip(s: Option<&str>) -> String {
    s.unwrap_or_default().chars().take(CLIP).collect()
}

/// `(total, done, running, needs attention)` of one open board, for the switcher.
fn board_counts(c: &Conn, id: &str) -> service::Result<Value> {
    Ok(c.query_row(
        "SELECT count(*), coalesce(sum(status='done'),0), coalesce(sum(status='running'),0), \
         coalesce(sum(status IN ('failed','blocked')),0) FROM tasks WHERE board_id=?1",
        [id],
        |r| {
            Ok(json!({
                "total": r.get::<_, i64>(0)?,
                "done": r.get::<_, i64>(1)?,
                "running": r.get::<_, i64>(2)?,
                "attention": r.get::<_, i64>(3)?,
            }))
        },
    )?)
}

/// The pane's per-task facts beyond the map: owner and agent identity, timing, recovery and
/// merge state.
fn row(c: &Conn, t: &Task, until: Option<&String>, attempt: u32) -> service::Result<Value> {
    let m = merge::queue::latest_for_task(c, &t.id)?;
    let f = facts(c, t)?;
    let gate = m.as_ref().and_then(|x| x.reason.as_deref());
    Ok(json!({
        "id": t.id,
        "owner": t.claimed_by,
        "label": t.agent_label,
        "agent": f.agent,
        "headless": f.headless,
        "note": clip(t.note.as_deref()),
        "reason": clip(t.reason.as_deref()),
        "evidence": f.evidence,
        "until": until,
        "start": f.claimed_at,
        "updated": t.updated_at,
        "rev": rev_of(f.seq, t, m.as_ref()),
        "merge": m.as_ref().map(|i| i.state.as_str()),
        "gate": clip(gate),
        "fix": fix_key(t, m.as_ref()),
        "branch": t.review_branch,
        "scope": t.write_scope,
        "acceptance": t.acceptance,
        "run": f.run,
        "attempt": attempt,
    }))
}

fn snapshot(
    svc: &Service<'_>,
    c: &Conn,
    repo: &str,
    selected: Option<&str>,
    sid: Option<&str>,
    db: &str,
) -> service::Result<Value> {
    let boards = service::list_boards(c, Some(repo), true)?;
    let mut v = match selected {
        Some(id) if boards.iter().any(|b| b.id == id) => svc.show(id)?,
        _ => match svc.board_for_repo(repo)? {
            Some(v) => v,
            None => return Ok(json!({"v":1,"board":null})),
        },
    };
    let pauses = svc.pauses(&v.board.id)?;
    svc.annotate_routing(&mut v, &pauses)?;
    let b = &v.board;
    let tasks: Vec<_> = v
        .tasks
        .iter()
        .map(|t| MapTask {
            id: t.id.clone(),
            key: t.key.clone(),
            title: t.title.clone(),
            status: t.status,
            depends_on: t
                .depends_on
                .iter()
                .filter_map(|d| v.tasks.iter().position(|x| x.id == *d))
                .collect(),
        })
        .collect();
    let mut out = render_json(&layout(&tasks, &[]), &tasks, &b.id);
    out["usagePauses"] = json!(pauses);
    let props = svc.proposals(&b.id, Some(ProposalStatus::Proposed))?;
    out["proposals"] = json!({"open": props.len()});
    let conditions = svc.unblock_conditions(&b.id)?;
    let priors = svc.calibrate_priors(repo)?;
    let cost = priors.cost_model();
    let rows = v
        .tasks
        .iter()
        .map(|t| {
            let mut data = row(c, t, conditions.get(&t.id), attempt_of(&v.tasks, &t.key))?;
            let estimate = service::calibrate::task_estimate(&t.plan_or_fallback(), &priors);
            data["createdBy"] = json!(t.created_by);
            data["executor"] = json!(t.executor);
            data["usagePaused"] = json!(t.display_status == Some("paused_usage"));
            data["runningWith"] = json!(t.running_with);
            data["estimate"] = json!(estimate);
            data["estimate"]["tokens"] =
                json!(cost.spinup_tokens as f64 + estimate.est.mode * cost.tokens_per_min as f64);
            Ok(data)
        })
        .collect::<service::Result<Vec<_>>>()?;
    // Task problems resolved at the revision they still have; a later change shows them again.
    let hidden = resolved(c, &b.id)?;
    let resolved: Vec<&str> = rows
        .iter()
        .filter(|r| {
            r["id"]
                .as_str()
                .and_then(|id| hidden.get(id))
                .is_some_and(|seen| *seen == r["rev"])
        })
        .filter_map(|r| r["id"].as_str())
        .collect();
    let workers = crate::runner::cap::get(c, &b.id)?.map(|w| w.to_string());
    let session_mem = crate::runner::cap::get_session_mem(c, &b.id)?;
    let role = sid
        .map(|s| svc.role_of(s, Some(repo)))
        .transpose()?
        .map(|r| r.role);
    let boards = boards
        .iter()
        .map(|x| {
            Ok(json!({
                "id": x.id,
                "title": x.title,
                "state": x.status.as_str(),
                "counts": board_counts(c, &x.id)?,
            }))
        })
        .collect::<service::Result<Vec<_>>>()?;
    out["ui"] = json!({
        "version": 1,
        "title": b.title,
        "mode": b.mode,
        "approval": b.merge_approval,
        "fix_limit": merge::runner::fix_limit(c, &b.id),
        // The live worker cap a person set (`ui set --workers`); null: each run's `--workers`.
        "workers": workers,
        // The live per-session memory charge in bytes (`ui set --session-mem`); null: learned.
        "session_mem": session_mem,
        // `ui set --autonomy`: manual (the default) or bounded automatic edits.
        "autonomy": regulate::get_autonomy(c, &b.id)?,
        "resolved": resolved,
        "target": (b.mode == service::BoardMode::Worktree)
            .then_some(b.target_ref.as_deref())
            .flatten(),
        "managed": b.managed_on().is_some(),
        "role": role,
        "boards": boards,
        "rows": rows,
        "questions": questions(c, &b.id)?,
        // Running tasks told about a landing (design 2026-12-24, doc truth).
        "notices": svc.recent_notices(&b.id)?,
        "proposals": props,
        "paused": merge::paused_at(c, &b.id)?,
        "state": b.status.as_str(),
        // Whether a second window can open here (`ui viewer`, `ui session`).
        "windows": session_window::available(),
        // The database this read opened: the mod skips a re-read while it is unchanged.
        "db": db,
    });
    Ok(out)
}

/// The board and task a read-only command names, checked against the caller's repository. The
/// task is given by id, or by key within the board.
fn resolve(
    c: &Conn,
    repo: &str,
    board: &str,
    task: &str,
) -> service::Result<(service::Board, Task)> {
    let missing = || BoardError::new(Code::NotFound, "No such board or task");
    let b = service::get_board(c, board)?.ok_or_else(missing)?;
    if b.repo_root != repo {
        return Err(missing());
    }
    let t = match service::get_task(c, task)? {
        Some(t) if t.board_id == b.id => Some(t),
        _ => service::list_tasks(c, &b.id)?
            .into_iter()
            .find(|t| t.key == task),
    };
    Ok((b, t.ok_or_else(missing)?))
}

/// `ui activity`: the task's latest session and the tail of its steps, oldest first.
fn activity(c: &Conn, repo: &str, board: &str, task: &str) -> service::Result<Value> {
    let (_, t) = resolve(c, repo, board, task)?;
    let raw: Option<String> =
        c.query_row(&format!("SELECT {}", run_sql(1)), [&t.id], |r| r.get(0))?;
    let run = run_value(raw);
    let steps = match run.as_ref().and_then(|r| r["session"].as_str()) {
        Some(sid) => {
            let mut st = c.prepare_cached(
                "SELECT at, tool, summary, result FROM (SELECT id, at, tool, summary, result \
                 FROM run_steps WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2) ORDER BY id",
            )?;
            st.query_map(
                thrust_store::rusqlite::params![sid, service::activity::MAX_STEPS as i64],
                |r| {
                    Ok(json!({
                        "at": r.get::<_, String>(0)?,
                        "tool": r.get::<_, String>(1)?,
                        "summary": r.get::<_, String>(2)?,
                        "result": r.get::<_, Option<String>>(3)?,
                    }))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };
    Ok(json!({"v": 1, "task": task, "run": run, "steps": steps}))
}

/// Files listed by `ui changes`, at most.
const MAX_FILES: usize = 200;

/// `ui changes`: `git diff --numstat` of the task's worktree against the merge base with the
/// board's target, uncommitted work included.
fn changes(c: &Conn, repo: &str, board: &str, task: &str) -> service::Result<Value> {
    let (b, t) = resolve(c, repo, board, task)?;
    let empty =
        |why: &str| Ok(json!({"v": 1, "task": task, "base": null, "files": [], "note": why}));
    if b.mode != service::BoardMode::Worktree {
        return empty("Shared board: tasks have no worktree of their own.");
    }
    let Some(target) = b.target_ref.as_deref() else {
        return empty("The board has no target branch.");
    };
    let from_run: Option<String> = c
        .query_row(
            "SELECT worktree FROM run_sessions WHERE task_id = ?1 \
             ORDER BY started_at DESC, rowid DESC LIMIT 1",
            [&t.id],
            |r| r.get(0),
        )
        .optional()?;
    let wt = [from_run, t.review_worktree.clone()]
        .into_iter()
        .flatten()
        .map(std::path::PathBuf::from)
        .find(|p| p.is_dir());
    let Some(wt) = wt else {
        return empty("No worktree on disk for this task.");
    };
    let git_err = |e: thrust_git::GitError| BoardError::new(Code::Unavailable, e.to_string());
    thrust_git::validate_rev(target).map_err(git_err)?;
    let g = Git::new(&wt);
    let base = match g.run(&["merge-base", target, "HEAD"]) {
        Ok(o) => o.text().trim().to_owned(),
        Err(_) => return empty("No common history with the target branch."),
    };
    thrust_git::validate_rev(&base).map_err(git_err)?;
    let out = g
        .run(&["diff", "--numstat", "-z", "--no-renames", &base, "--"])
        .map_err(git_err)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let all: Vec<Value> = text
        .split('\0')
        .filter_map(|rec| {
            let mut p = rec.trim_start_matches('\n').splitn(3, '\t');
            let (a, r, path) = (p.next()?, p.next()?, p.next()?);
            Some(json!({
                "path": path,
                "added": a.parse::<u64>().ok(),
                "removed": r.parse::<u64>().ok(),
            }))
        })
        .collect();
    let note = if all.is_empty() {
        Some("No changes against the target branch.".to_owned())
    } else if all.len() > MAX_FILES {
        Some(format!("Showing {MAX_FILES} of {} files.", all.len()))
    } else {
        None
    };
    let files: Vec<Value> = all.into_iter().take(MAX_FILES).collect();
    Ok(json!({"v": 1, "task": task, "base": base, "files": files, "note": note}))
}

//! `thrust ui`: the Claude Code board pane's local protocol.
//!
//! `snapshot` is a read-only superset of `board map --json` v1 (it never creates the DB, never
//! releases `--until` blocks and never advances a session's `msg inbox` cursor). The writes are
//! the pane's decision actions; each re-checks the board, the caller's role and, for merge and
//! retry actions, the task revision the person saw, so a stale pane cannot act twice.
use super::*;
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
        let act = Act {
            svc: &svc,
            repo: &repo,
            sid: self.session()?,
            board: board.ok_or_else(|| usage("--board required"))?,
            key: self.a.nonempty("key").unwrap_or_default(),
            rev: self.a.nonempty("rev"),
            body: self.a.nonempty("body").unwrap_or_default().trim(),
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
        if accept {
            self.svc.accept_proposal(self.key, Some(&self.sid), None)?;
        } else {
            self.svc
                .dismiss_proposal(self.key, Some(&self.sid), Some(self.body))?;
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
         (SELECT coalesce(max(seq),0) FROM events WHERE board_id=?1 AND task_id=?2)"
    );
    let params = thrust_store::rusqlite::params![t.board_id, t.id, t.claimed_by];
    Ok(c.prepare_cached(&sql)?.query_row(params, |r| {
        Ok(Facts {
            claimed_at: r.get(0)?,
            agent: r.get(1)?,
            evidence: r.get(2)?,
            headless: r.get(3)?,
            seq: r.get(4)?,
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
fn row(c: &Conn, t: &Task, until: Option<&String>) -> service::Result<Value> {
    let m = merge::queue::latest_for_task(c, &t.id)?;
    let f = facts(c, t)?;
    let gate = m.as_ref().and_then(|x| x.reason.as_deref());
    let scope: Vec<String> = t
        .write_scope
        .iter()
        .take(6)
        .map(|s| clip(Some(s)))
        .collect();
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
        "scope": scope,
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
    let v = match selected {
        Some(id) if boards.iter().any(|b| b.id == id) => svc.show(id)?,
        _ => match svc.board_for_repo(repo)? {
            Some(v) => v,
            None => return Ok(json!({"v":1,"board":null})),
        },
    };
    let b = &v.board;
    let tasks: Vec<_> = v
        .tasks
        .iter()
        .map(|t| MapTask {
            id: t.id.clone(),
            key: t.key.clone(),
            title: t.title.chars().take(160).collect(),
            status: t.status,
            depends_on: t
                .depends_on
                .iter()
                .filter_map(|d| v.tasks.iter().position(|x| x.id == *d))
                .collect(),
        })
        .collect();
    let mut out = render_json(&layout(&tasks, &[]), &tasks, &b.id);
    let props = svc.proposals(&b.id, Some(ProposalStatus::Proposed))?;
    out["proposals"] = json!({"open": props.len()});
    let conditions = svc.unblock_conditions(&b.id)?;
    let rows = v
        .tasks
        .iter()
        .map(|t| row(c, t, conditions.get(&t.id)))
        .collect::<service::Result<Vec<_>>>()?;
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
        "managed": b.managed_on().is_some(),
        "role": role,
        "boards": boards,
        "rows": rows,
        "questions": questions(c, &b.id)?,
        "proposals": props,
        "paused": merge::paused_at(c, &b.id)?,
        "state": b.status.as_str(),
        "windows": cfg!(windows),
        // The database this read opened: the mod skips a re-read while it is unchanged.
        "db": db,
    });
    Ok(out)
}

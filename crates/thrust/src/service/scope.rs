//! Scope requests (`thrust task scope-request`, the `scope_request` MCP tool) and a sibling's
//! diff (`sibling_diff`): a worker asks to write a path outside its scope, routed by
//! `thrust_core::scoperoute`, and reads what the other tasks of its board have committed.
//!
//! A request is classified in code, never by a model: who owns the path (the tasks of the
//! repo's open boards whose scope matches it), what kind of change it is (the worker says) and
//! what kind of file it is (hot, a contract of the cached architecture map, a test or a file a
//! gate failure named linked to the task's sources, wiring, else normal). The level acts:
//!
//! - L1 and L2 widen the task's scope with the literal path and note it on the task. A widen that
//!   would overlap a running task (the claim rule) falls to L4.
//! - L3 amends the pending owner with a note, applied when it runs.
//! - L4 sends the planner an inbox message; the worker carries on.
//! - L5 raises a one-way decision and blocks the task on it.
//!
//! Every automatic edit (L1, L2, L3) is one `board.autoedit` event in the shape the bounded
//! autonomy writes, and L2 and L3 stay inside the re-evaluation envelope: past
//! `max_added_per_generation` of them in one generation, a request goes to the planner. A repeat
//! of a request that did not widen goes to the planner too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use thrust_core::edit::EditOp;
use thrust_core::planlint::is_test_path;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_core::scoperoute::{ChangeKind, FileClass, Level, Owner, route, test_linked};
use thrust_core::state::TaskStatus;
use thrust_core::treecaps::Envelope;
use thrust_store::{Conn, EventType, rusqlite};

use super::merge::classify::format_diff_files;
use super::reeval::regulate::get_autonomy;
use super::{
    Board, BoardError, Code, Result, Service, Task, err, list_boards, list_tasks, must_board,
    must_task,
};
use crate::gate::hot::is_hot;

/// Longest `--why`, in chars.
const MAX_WHY_CHARS: usize = 1000;
/// Most commit lines `sibling_diff` lists.
const MAX_SIBLING_COMMITS: usize = 50;
/// Most bytes of diff `sibling_diff` returns for one path.
const MAX_DIFF_BYTES: usize = 64 * 1024;
/// Module lists and registrations: the files a new module is wired through.
const WIRING: [&str; 7] = [
    "mod.rs",
    "lib.rs",
    "main.rs",
    "__init__.py",
    "index.ts",
    "index.js",
    "index.tsx",
];

fn short(l: Level) -> &'static str {
    match l {
        Level::L1Mechanical => "L1",
        Level::L2Granted => "L2",
        Level::L3Deferred => "L3",
        Level::L4Planner => "L4",
        Level::L5Decision => "L5",
    }
}

fn parse_kind(kind: &str) -> Result<ChangeKind> {
    serde_json::from_value(json!(kind.trim())).map_err(|_| {
        BoardError::new(
            Code::Invalid,
            format!("unknown kind {kind}: mechanical, additive, modifying or breaking"),
        )
    })
}

/// The main checkout of a repo whose root is stored as `<dir>/.git`.
pub(super) fn main_checkout(repo_root: &str) -> Option<PathBuf> {
    let mut root = repo_root.strip_suffix("/.git")?.to_owned();
    if root.is_empty() {
        return None;
    }
    if root.ends_with(':') {
        root.push('/');
    }
    Some(PathBuf::from(root))
}

pub(crate) fn scope_matches(globs: &[String], path: &str, fold: bool) -> bool {
    let (Ok(s), Ok(p)) = (Scope::parse(globs, fold), to_repo_path(path)) else {
        return false;
    };
    s.matches(&p)
}

/// The ids of the tasks among `tasks` that wait on `me`, directly or through others.
fn waiting_on(tasks: &[Task], me: &str) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut next = vec![me];
    while let Some(id) = next.pop() {
        for t in tasks {
            if t.depends_on.iter().any(|d| d == id) && found.insert(t.id.clone()) {
                next.push(&t.id);
            }
        }
    }
    found
}

/// Who holds `path`: a running task on any open board of the repo first, then an unfinished one
/// that does not wait on `me`, then one that does, then a landed one.
/// Leaving a file to a task that waits on `me` would leave each waiting on the other.
fn owner_of(c: &Conn, board: &Board, me: &Task, path: &str, fold: bool) -> Result<Owner> {
    let mut pending = None;
    let mut waiting = None;
    let mut landed = false;
    for b in list_boards(c, Some(&board.repo_root), true)? {
        let tasks = list_tasks(c, &b.id)?;
        let after = waiting_on(&tasks, &me.id);
        for t in tasks {
            if t.id == me.id || !scope_matches(&t.write_scope, path, fold) {
                continue;
            }
            match t.status {
                TaskStatus::Running => return Ok(Owner::Running(t.id)),
                TaskStatus::Done => landed = true,
                TaskStatus::Cancelled | TaskStatus::Failed => {}
                TaskStatus::Pending if after.contains(&t.id) => waiting = Some(t.id),
                _ if pending.is_none() => pending = Some(t.id),
                _ => {}
            }
        }
    }
    Ok(match (pending, waiting) {
        (Some(id), _) => Owner::Pending(id),
        (None, Some(id)) => Owner::Waiting(id),
        (None, None) if landed => Owner::Landed,
        (None, None) => Owner::Nobody,
    })
}

/// Whether the task's own text (a fix task carries the failing gate's tail) names `path`: a
/// `Diff in <path>` line of a format check, or the path itself.
fn named_by_failure(t: &Task, path: &str) -> bool {
    let text = format!("{}\n{}", t.acceptance, t.note.as_deref().unwrap_or(""));
    // Lines a scope request wrote name paths it asked for, not paths a failure named.
    let own = |l: &&str| !l.contains("scope-request") && !l.contains("scope request");
    format_diff_files(&text).iter().any(|f| {
        f.replace('\\', "/")
            .trim_start_matches("./")
            .ends_with(path)
    }) || text.lines().filter(own).any(|l| l.contains(path))
}

/// `(this generation, the board's reeval generation)` count of scope-request autoedits.
fn autoedits_this_generation(c: &Conn, board: &str) -> Result<(u32, u32)> {
    let generation: u32 = c.query_row(
        "SELECT reeval_generation FROM boards WHERE id = ?1",
        [board],
        |r| r.get(0),
    )?;
    let mut st = c.prepare_cached(
        "SELECT data_json FROM events WHERE board_id = ?1 AND type = ?2 ORDER BY seq",
    )?;
    let rows = st.query_map(
        rusqlite::params![board, EventType::BoardAutoedit.as_str()],
        |r| r.get::<_, String>(0),
    )?;
    let mut n = 0;
    for row in rows {
        let v: Value = serde_json::from_str(&row?).unwrap_or(Value::Null);
        let level = v["scopeRequest"]["level"].as_str();
        if v["generation"].as_u64() == Some(u64::from(generation))
            && matches!(level, Some("L2" | "L3"))
        {
            n += 1;
        }
    }
    Ok((n, generation))
}

/// Whether this task already asked for `path` (a request that did not widen its scope).
fn asked_before(c: &Conn, board: &str, task: &str, path: &str) -> Result<bool> {
    let mut st = c.prepare_cached(
        "SELECT data_json FROM events WHERE board_id = ?1 AND data_json LIKE '%\"scopeRequest\"%'",
    )?;
    let rows = st.query_map([board], |r| r.get::<_, String>(0))?;
    for row in rows {
        let v: Value = serde_json::from_str(&row?).unwrap_or(Value::Null);
        let r = &v["scopeRequest"];
        if r["task"] == task && r["path"] == path {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a request looked like when it was routed.
struct Routed {
    task: Task,
    board: Board,
    path: String,
    kind: ChangeKind,
    class: FileClass,
    owner: Owner,
    level: Level,
    why: String,
    /// Why the level is above the table's.
    raised: Option<&'static str>,
    generation: u32,
}

impl Routed {
    fn record(&self, level: Level) -> Value {
        json!({
            "task": self.task.id,
            "taskKey": self.task.key,
            "path": self.path,
            "kind": self.kind,
            "class": self.class,
            "owner": self.owner,
            "level": short(level),
        })
    }

    fn session(&self) -> String {
        self.task
            .claimed_by
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "worker".to_owned())
    }
}

/// Asks for `path` on `task_id`'s behalf: `kind` is `mechanical`, `additive`, `modifying` or
/// `breaking`, and `why` is the worker's reason. Returns where the request went.
pub fn scope_request(
    svc: &Service<'_>,
    task_id: &str,
    path: &str,
    kind: &str,
    why: &str,
) -> Result<Value> {
    let kind = parse_kind(kind)?;
    let why = why.trim();
    if why.is_empty() {
        return err(Code::Invalid, "a scope request needs a reason (--why)");
    }
    if why.chars().count() > MAX_WHY_CHARS {
        return err(
            Code::Invalid,
            format!("--why is longer than {MAX_WHY_CHARS} characters"),
        );
    }
    let path = to_repo_path(path)
        .map_err(|e| BoardError::new(Code::Invalid, format!("path {path}: {e}")))?
        .as_str()
        .to_owned();
    if path.contains(['*', '?', '[', '{']) {
        return err(
            Code::Invalid,
            format!("ask for one file, not a glob: {path}"),
        );
    }
    let fold = svc.fold_case;

    let (task, board, owner, dup, (count, generation)) = svc.read(|c| {
        let t = must_task(c, task_id)?;
        let b = must_board(c, &t.board_id)?;
        if !b.status.is_open() {
            return err(Code::Conflict, format!("board {} is {}", b.id, b.status));
        }
        if t.status != TaskStatus::Running {
            return err(
                Code::Conflict,
                format!(
                    "task {} is {}: only a running task asks for scope",
                    t.id, t.status
                ),
            );
        }
        let owner = owner_of(c, &b, &t, &path, fold)?;
        let dup = asked_before(c, &b.id, &t.id, &path)?;
        let counts = autoedits_this_generation(c, &b.id)?;
        Ok((t, b, owner, dup, counts))
    })?;

    if scope_matches(&task.write_scope, &path, fold) {
        return Ok(json!({
            "taskId": task.id,
            "path": path,
            "outcome": "inScope",
            "message": format!("{path} is already in the scope of task {}", task.key),
        }));
    }

    let contract = main_checkout(&board.repo_root)
        .and_then(|root| svc.arch_map_cached(&root).ok().flatten())
        .is_some_and(|m| m.contracts.iter().any(|c| c == &path));
    let linked = (is_test_path(&path) && test_linked(&path, &task.write_scope))
        || named_by_failure(&task, &path);
    let name = path.rsplit('/').next().unwrap_or(&path);
    let class = if is_hot(&path) {
        FileClass::Hot
    } else if contract {
        FileClass::Contract
    } else if linked {
        FileClass::Test
    } else if WIRING.contains(&name) {
        FileClass::Wiring
    } else {
        FileClass::Normal
    };
    let table = route(&owner, kind, class).map_err(|e| BoardError::new(Code::Invalid, e))?;
    let envelope = Envelope::default();
    let (level, raised) = match table {
        Level::L1Mechanical | Level::L2Granted | Level::L3Deferred if dup => {
            (Level::L4Planner, Some("asked before"))
        }
        Level::L2Granted | Level::L3Deferred if count >= envelope.max_added_per_generation => (
            Level::L4Planner,
            Some("the re-evaluation envelope's automatic edits for this generation are used up"),
        ),
        l => (l, None),
    };
    let r = Routed {
        task,
        board,
        path,
        kind,
        class,
        owner,
        level,
        why: why.to_owned(),
        raised,
        generation,
    };
    match level {
        Level::L1Mechanical | Level::L2Granted => widen(svc, r),
        Level::L3Deferred => defer(svc, r),
        Level::L4Planner => to_planner(svc, r),
        Level::L5Decision => decide(svc, r),
    }
}

fn autoedit(svc: &Service<'_>, r: &Routed, level: Level, task: &str, edit: Value) -> Result<()> {
    let envelope = Envelope::default();
    let session = r.session();
    svc.tx(|tx| {
        let autonomy = get_autonomy(tx, &r.board.id)?;
        Service::event(
            tx,
            &r.board.id,
            EventType::BoardAutoedit,
            json!({
                "generation": r.generation,
                "autonomy": autonomy,
                "edit": edit,
                "why": r.why,
                "limits": { "maxAddedPerGeneration": envelope.max_added_per_generation },
                "scopeRequest": r.record(level),
            }),
            Some(task),
            Some(&session),
        )?;
        Ok(())
    })
}

/// L1 and L2: the literal path joins the task's scope through the board edit path.
fn widen(svc: &Service<'_>, r: Routed) -> Result<Value> {
    let mut scope = r.task.write_scope.clone();
    scope.push(r.path.clone());
    let edited = svc.edit(
        &r.board.id,
        &[EditOp::Scope {
            task_id: r.task.id.clone(),
            write_scope: scope.clone(),
        }],
    );
    match edited {
        Ok(_) => {}
        Err(e) if e.code == Code::Conflict => {
            let r = Routed {
                level: Level::L4Planner,
                raised: Some("the widened scope would overlap a running task"),
                ..r
            };
            return to_planner(svc, r);
        }
        Err(e) => return Err(e),
    }
    let level = r.level;
    svc.note(
        &r.task.id,
        &r.session(),
        &format!(
            "scope-request {}: widened with {} ({}): {}",
            short(level),
            r.path,
            json!(r.kind).as_str().unwrap_or_default(),
            r.why
        ),
    )?;
    autoedit(
        svc,
        &r,
        level,
        &r.task.id,
        json!({ "kind": "widenScope", "task": r.task.id, "path": r.path }),
    )?;
    Ok(json!({
        "taskId": r.task.id,
        "path": r.path,
        "level": short(level),
        "owner": r.owner,
        "class": r.class,
        "outcome": "granted",
        "writeScope": scope,
        "message": format!("granted: {} is in the scope of task {} now", r.path, r.task.key),
    }))
}

/// L3: the pending owner carries the change; the worker leaves the path alone.
fn defer(svc: &Service<'_>, r: Routed) -> Result<Value> {
    let (Owner::Pending(owner) | Owner::Waiting(owner)) = &r.owner else {
        return to_planner(svc, r);
    };
    let owner = owner.clone();
    svc.amend(
        &owner,
        &r.session(),
        &format!(
            "scope request from task {}: {} change to {}: {}",
            r.task.key,
            json!(r.kind).as_str().unwrap_or_default(),
            r.path,
            r.why
        ),
    )?;
    autoedit(
        svc,
        &r,
        Level::L3Deferred,
        &owner,
        json!({ "kind": "amendPending", "task": owner, "from": r.task.id, "path": r.path }),
    )?;
    Ok(json!({
        "taskId": r.task.id,
        "path": r.path,
        "level": "L3",
        "owner": r.owner,
        "class": r.class,
        "outcome": "deferred",
        "deferredTo": owner,
        "message": format!(
            "deferred: pending task {owner} owns {} and will make the change; do not write it",
            r.path
        ),
    }))
}

/// L4: the planner's inbox (the board's creator, else everyone); the worker carries on.
fn to_planner(svc: &Service<'_>, r: Routed) -> Result<Value> {
    let session = r.session();
    let to = r.board.created_by_session.clone();
    let body = format!(
        "Scope request from task {} ({}): {} change to {} | owner: {} | {}{} | widen with: \
         thrust task update {} --scope <globs>",
        r.task.key,
        r.task.id,
        json!(r.kind).as_str().unwrap_or_default(),
        r.path,
        owner_text(&r.owner),
        r.why,
        r.raised
            .map(|w| format!(" | to the planner: {w}"))
            .unwrap_or_default(),
        r.task.id,
    );
    let record = r.record(Level::L4Planner);
    let id = svc.tx(|tx| {
        let at = tx.now();
        let id = Service::insert_message(tx, &r.board.id, &session, to.as_deref(), &body, &at)?;
        Service::event(
            tx,
            &r.board.id,
            EventType::Message,
            json!({ "messageId": id, "to": to, "scopeRequest": record }),
            Some(&r.task.id),
            Some(&session),
        )?;
        Ok(id)
    })?;
    Ok(json!({
        "taskId": r.task.id,
        "path": r.path,
        "level": "L4",
        "owner": r.owner,
        "class": r.class,
        "outcome": "planner",
        "messageId": id,
        "reason": r.raised,
        "message": format!(
            "sent to the planner: keep working on the rest of the task; {} is not in your scope yet",
            r.path
        ),
    }))
}

fn owner_text(o: &Owner) -> String {
    match o {
        Owner::Nobody => "none".to_owned(),
        Owner::Landed => "landed tasks".to_owned(),
        Owner::Pending(id) => format!("pending task {id}"),
        Owner::Waiting(id) => format!("task {id}, which waits on this one"),
        Owner::Running(id) => format!("running task {id}"),
    }
}

/// L5: a one-way decision for a person; the task waits on it.
fn decide(svc: &Service<'_>, r: Routed) -> Result<Value> {
    let session = r.session();
    let id = format!("d_{}", uuid::Uuid::new_v4());
    let question = format!(
        "Task {} asks to make a breaking change to {}: {}",
        r.task.key, r.path, r.why
    );
    let question: String = question.chars().take(500).collect();
    let options = vec![
        format!("allow: widen task {} with {}", r.task.key, r.path),
        "refuse: the task works around it".to_owned(),
    ];
    let record = r.record(Level::L5Decision);
    let to = r.board.created_by_session.clone();
    svc.tx(|tx| {
        let at = tx.now();
        tx.execute(
            "INSERT INTO decisions (id, board_id, task_id, question, options, default_choice, \
             verdict, one_way, status, answer, why, created_at, answered_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'ask', 1, 'open', NULL, NULL, ?6, NULL)",
            rusqlite::params![
                id,
                r.board.id,
                r.task.id,
                question,
                serde_json::to_string(&options).expect("strings serialize"),
                at,
            ],
        )?;
        Service::event(
            tx,
            &r.board.id,
            EventType::DecisionRaised,
            json!({
                "decisionId": id,
                "verdict": "ask",
                "oneWay": true,
                "asker": "scopeRequest",
                "blocked": true,
                "scopeRequest": record,
            }),
            Some(&r.task.id),
            Some(&session),
        )?;
        let body = format!(
            "Decision {id} on task {} (one-way, the task waits) needs an answer: {question} | \
             options: {} | answer with: thrust decision answer {id} <choice> [--why <text>]",
            r.task.key,
            options.join(", "),
        );
        Service::insert_message(tx, &r.board.id, &session, to.as_deref(), &body, &at)?;
        Ok(())
    })?;
    svc.block_until(
        &r.task.id,
        &format!("waiting on decision {id} (scope request for {})", r.path),
        &format!("decision:{id}"),
    )?;
    Ok(json!({
        "taskId": r.task.id,
        "path": r.path,
        "level": "L5",
        "owner": r.owner,
        "class": r.class,
        "outcome": "decision",
        "decisionId": id,
        "blocked": true,
        "message": format!("a breaking change needs a person: task {} waits on decision {id}", r.task.key),
    }))
}

/// One commit another task of the board recorded.
struct BoardCommit {
    task_id: String,
    key: String,
    sha: String,
    paths: Vec<String>,
}

fn board_commits(c: &Conn, board: &str, except: &str) -> Result<Vec<BoardCommit>> {
    let mut st = c.prepare_cached(
        "SELECT e.task_id, t.key, e.data_json FROM evidence e JOIN tasks t ON t.id = e.task_id
         WHERE t.board_id = ?1 AND e.kind = 'commit' AND e.ok = 1 AND t.id <> ?2
         ORDER BY e.id DESC",
    )?;
    let rows = st.query_map(rusqlite::params![board, except], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out: Vec<BoardCommit> = Vec::new();
    for row in rows {
        let (task_id, key, data) = row?;
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let Some(sha) = data["sha"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        if out.iter().any(|c| c.sha == sha) {
            continue;
        }
        let paths = data["paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        out.push(BoardCommit {
            task_id,
            key,
            sha: sha.to_owned(),
            paths,
        });
    }
    Ok(out)
}

fn git_diff(root: &Path, sha: &str, path: &str) -> Option<String> {
    thrust_git::validate_rev(sha).ok()?;
    let out = thrust_git::Git::new(root)
        .run(&[
            "show",
            "--no-color",
            "--no-ext-diff",
            "--format=commit %h %s",
            sha,
            "--",
            path,
        ])
        .ok()?;
    Some(out.text())
}

/// With no `path`, one line per commit another task of `task_id`'s board recorded that touches
/// the task's scope, newest first. With `path`, that file's diff in each board commit that
/// touched it (capped), so a worker sees what its siblings changed and nothing else.
pub fn sibling_diff(svc: &Service<'_>, task_id: &str, path: Option<&str>) -> Result<Value> {
    let fold = svc.fold_case;
    let path = match path {
        Some(p) => Some(
            to_repo_path(p)
                .map_err(|e| BoardError::new(Code::Invalid, format!("path {p}: {e}")))?
                .as_str()
                .to_owned(),
        ),
        None => None,
    };
    let (task, board, commits) = svc.read(|c| {
        let t = must_task(c, task_id)?;
        let b = must_board(c, &t.board_id)?;
        let commits = board_commits(c, &b.id, &t.id)?;
        Ok((t, b, commits))
    })?;
    let Some(path) = path else {
        let scope = Scope::parse(&task.write_scope, fold).ok();
        let touches = |p: &str| {
            scope
                .as_ref()
                .zip(to_repo_path(p).ok())
                .is_some_and(|(s, p)| s.matches(&p))
        };
        let lines: Vec<Value> = commits
            .iter()
            .filter_map(|c| {
                let hit: Vec<&String> = c.paths.iter().filter(|p| touches(p)).collect();
                (!hit.is_empty()).then(|| {
                    json!({
                        "sha": c.sha,
                        "taskId": c.task_id,
                        "taskKey": c.key,
                        "paths": hit,
                        "line": format!(
                            "{} {}: {}",
                            &c.sha[..c.sha.len().min(10)],
                            c.key,
                            hit.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    })
                })
            })
            .take(MAX_SIBLING_COMMITS)
            .collect();
        return Ok(json!({ "taskId": task.id, "commits": lines }));
    };
    let touching: Vec<&BoardCommit> = commits
        .iter()
        .filter(|c| c.paths.iter().any(|p| p == &path))
        .take(MAX_SIBLING_COMMITS)
        .collect();
    let root = main_checkout(&board.repo_root);
    let mut diff = String::new();
    let mut truncated = false;
    for c in &touching {
        let Some(text) = root.as_deref().and_then(|r| git_diff(r, &c.sha, &path)) else {
            continue;
        };
        if diff.len() + text.len() > MAX_DIFF_BYTES {
            truncated = true;
            break;
        }
        diff.push_str(&format!("# task {}\n{text}\n", c.key));
    }
    Ok(json!({
        "taskId": task.id,
        "path": path,
        "commits": touching.iter().map(|c| json!({ "sha": c.sha, "taskKey": c.key })).collect::<Vec<_>>(),
        "diff": diff,
        "truncated": truncated,
    }))
}

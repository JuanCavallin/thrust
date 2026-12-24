//! Board edit ops (`board edit`, `task add|update|rm`, replan): the lite op parser with its
//! legacy shapes, the editable and removable guards, `apply_edits` and the replan diff.
//! Ported from `board-core/src/editOps.ts` and the lite board's `editBoard`.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::plan::{
    Criterion, Issue, PlannedTask, Problem, check_array, check_criteria, check_plan, check_scope,
    check_str, check_str_array, parse_planned_task,
};
use crate::state::TaskStatus;

/// A board task as the edit logic sees it; the board service maps its rows to this.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskView {
    pub id: String,
    /// The plan key; `None` for a task that came from no plan (server boards).
    pub key: Option<String>,
    pub status: TaskStatus,
    pub title: String,
    pub acceptance: String,
    pub write_scope: Vec<String>,
    /// Task ids this task waits for.
    pub depends_on: Vec<String>,
    pub criteria: Option<Vec<Criterion>>,
    pub workflow_id: String,
    /// The plan's verbatim extra fields (see [`crate::plan::EXTRA_FIELDS`]).
    pub extra: Map<String, Value>,
}

/// The `update` op's fields. `criteria: Some(None)` clears them.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Option<Vec<Criterion>>>,
    /// Only a replan sets this and `extra`; the op parser never reads them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// Replaces the task's [`crate::plan::EXTRA_FIELDS`] as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
}

/// One lite edit op. `split`, `merge`, `reorder` and `pin` are server-only.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum EditOp {
    Add {
        tasks: Vec<PlannedTask>,
    },
    Scope {
        task_id: String,
        write_scope: Vec<String>,
    },
    Update(Update),
    Remove {
        task_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("{0}")]
    Invalid(String),
    /// An op or field only the server board supports.
    #[error("{0} is server-only; the lite board does not support it")]
    ServerOnly(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotFound(String),
    /// The edited plan fails the plan check; every problem is kept so callers can list them.
    #[error("{message}")]
    PlanInvalid {
        message: String,
        problems: Vec<Problem>,
    },
}

impl EditError {
    /// The TS `BoardError` code.
    pub fn code(&self) -> &'static str {
        match self {
            EditError::Invalid(_) | EditError::ServerOnly(_) | EditError::PlanInvalid { .. } => {
                "INVALID"
            }
            EditError::Conflict(_) => "CONFLICT",
            EditError::NotFound(_) => "NOT_FOUND",
        }
    }
}

/// What `apply_edits` asks the store to do, in order: current tasks first, adds last.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskChange {
    /// Store `plan` (title, acceptance, scope, criteria) for task `id`. `depends_on` is set
    /// when the edit changed its dependencies; `to_pending` when that left a ready task with
    /// unmet ones.
    Update {
        id: String,
        plan: PlannedTask,
        depends_on: Option<Vec<String>>,
        to_pending: bool,
    },
    Remove {
        id: String,
    },
    /// A new task; `depends_on_keys` are plan keys.
    Add {
        plan: PlannedTask,
    },
}

/// The fields an `update` op edits.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdatableTask {
    pub id: String,
    pub title: String,
    pub acceptance: String,
    pub criteria: Option<Vec<Criterion>>,
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotInPlan {
    pub id: String,
    pub key: Option<String>,
    pub status: TaskStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanDiff {
    pub ops: Vec<EditOp>,
    /// Started work the revised plan dropped: never removed by a replan.
    pub not_in_plan: Vec<NotInPlan>,
    /// Ids of tasks without a key, which a replan cannot match.
    pub unmatched: Vec<String>,
}

/// Only tasks in these states can be edited.
pub const EDITABLE_STATUSES: [TaskStatus; 2] = [TaskStatus::Pending, TaskStatus::Ready];

/// Ops that exist only on the server board.
pub const SERVER_ONLY_OPS: [&str; 4] = ["split", "merge", "reorder", "pin"];

pub fn assert_editable(
    id: &str,
    status: TaskStatus,
    allow_cancelled: bool,
) -> Result<(), EditError> {
    if EDITABLE_STATUSES.contains(&status) || (allow_cancelled && status == TaskStatus::Cancelled) {
        return Ok(());
    }
    Err(EditError::Conflict(format!(
        "Task {id} is {status}; only pending or ready tasks can be edited"
    )))
}

fn not_found(id: &str) -> EditError {
    EditError::NotFound(format!("Task {id} not found"))
}

/// Removed tasks must be editable (or cancelled), and no task that stays may still depend on
/// one once the batch's own dependency rewrites (`new_deps`) are applied.
pub fn assert_removable(
    tasks: &[TaskView],
    removed: &[String],
    new_deps: &HashMap<String, Vec<String>>,
) -> Result<(), EditError> {
    for id in removed {
        let t = tasks
            .iter()
            .find(|t| t.id == *id)
            .ok_or_else(|| not_found(id))?;
        assert_editable(&t.id, t.status, true)?;
    }
    for id in removed {
        let dependents: Vec<&str> = tasks
            .iter()
            .filter(|t| !removed.contains(&t.id))
            .filter(|t| new_deps.get(&t.id).unwrap_or(&t.depends_on).contains(id))
            .map(|t| t.id.as_str())
            .collect();
        if !dependents.is_empty() {
            return Err(EditError::Conflict(format!(
                "Task {id} is needed by {}; update their dependsOn in the same edit",
                dependents.join(", ")
            )));
        }
    }
    Ok(())
}

/// Apply an `update` op's fields. A changed acceptance drops the criteria (they were written
/// for the old text) unless the op sets them; `criteria: null` clears them.
pub fn apply_shared_update(
    task: &mut UpdatableTask,
    op: &Update,
    is_task: impl Fn(&str) -> bool,
) -> Result<(), EditError> {
    if let Some(title) = &op.title {
        task.title = title.clone();
    }
    if let Some(acceptance) = op.acceptance.as_ref().filter(|a| **a != task.acceptance) {
        task.acceptance = acceptance.clone();
        task.criteria = None;
    }
    if let Some(criteria) = &op.criteria {
        task.criteria = criteria.clone();
    }
    if let Some(deps) = &op.depends_on {
        if let Some(d) = deps.iter().find(|d| !is_task(d) || **d == task.id) {
            return Err(EditError::Invalid(format!("unknown dependency {d}")));
        }
        task.depends_on = dedupe(deps);
    }
    Ok(())
}

fn dedupe(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(v.len());
    for x in v {
        if !out.contains(x) {
            out.push(x.clone());
        }
    }
    out
}

const COUNT_ERROR: &str = "edit needs 1 to 50 ops";
/// `update` fields only the server board has.
const SERVER_ONLY_UPDATE_FIELDS: [&str; 3] = ["variants", "designRefs", "effort"];

/// Parse an ops JSON text (1 to 50 ops).
pub fn parse_edit_ops(json: &str) -> Result<Vec<EditOp>, EditError> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| EditError::Invalid(format!("cannot read the ops: {e}")))?;
    parse_edit_ops_value(&v)
}

/// Parse an ops array, normalising the legacy `{op:"add", task}` and `update.writeScope`.
pub fn parse_edit_ops_value(raw: &Value) -> Result<Vec<EditOp>, EditError> {
    let items = match raw.as_array() {
        Some(a) if (1..=50).contains(&a.len()) => a,
        _ => return Err(EditError::Invalid(COUNT_ERROR.into())),
    };
    let mut normalized: Vec<Map<String, Value>> = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let Some(o) = item.as_object() else {
            return Err(EditError::Invalid(format!(
                "op {} must be an object",
                i + 1
            )));
        };
        let name = o.get("op").and_then(Value::as_str);
        if let Some(n) = name.filter(|n| SERVER_ONLY_OPS.contains(n)) {
            return Err(EditError::ServerOnly(format!("op {n}")));
        }
        if name == Some("add") && !o.contains_key("tasks") && o.contains_key("task") {
            let mut rest = o.clone();
            let task = rest.remove("task").expect("checked above");
            rest.insert("tasks".into(), Value::Array(vec![task]));
            normalized.push(rest);
        } else if name == Some("update") {
            if let Some(f) = SERVER_ONLY_UPDATE_FIELDS
                .iter()
                .find(|f| o.contains_key(**f))
            {
                return Err(EditError::ServerOnly(format!("update.{f}")));
            }
            let mut rest = o.clone();
            match rest.remove("writeScope") {
                None => normalized.push(rest),
                Some(scope) => {
                    if rest.keys().any(|k| k != "op" && k != "taskId") {
                        normalized.push(rest);
                    }
                    let mut s = Map::new();
                    s.insert("op".into(), Value::from("scope"));
                    if let Some(id) = o.get("taskId") {
                        s.insert("taskId".into(), id.clone());
                    }
                    s.insert("writeScope".into(), scope);
                    normalized.push(s);
                }
            }
        } else {
            normalized.push(o.clone());
        }
    }
    if normalized.len() > 50 {
        return Err(EditError::Invalid(COUNT_ERROR.into()));
    }
    normalized
        .iter()
        .enumerate()
        .map(|(i, o)| {
            parse_op(o)
                .map_err(|issue| EditError::Invalid(format!("op {} is invalid: {issue}", i + 1)))
        })
        .collect()
}

/// One op against `boardEditOpSchema` (unknown keys are dropped, as zod's default object does).
fn parse_op(o: &Map<String, Value>) -> Result<EditOp, Issue> {
    let task_id = |min: usize| check_str("taskId", o.get("taskId"), min, usize::MAX);
    match o.get("op").and_then(Value::as_str) {
        Some("add") => {
            let tasks = check_array("tasks", o.get("tasks"), 1, 32)?
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    parse_planned_task(t).map_err(|e| Issue {
                        path: if e.path.is_empty() {
                            format!("tasks.{i}")
                        } else {
                            format!("tasks.{i}.{}", e.path)
                        },
                        message: e.message,
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok(EditOp::Add { tasks })
        }
        Some("scope") => Ok(EditOp::Scope {
            task_id: task_id(0)?,
            write_scope: check_str_array("writeScope", o.get("writeScope"), (1, 50), (1, 500))?,
        }),
        Some("update") => {
            let task_id = task_id(0)?;
            let title = match o.get("title") {
                None => None,
                t => Some(check_str("title", t, 1, 300)?),
            };
            let acceptance = match o.get("acceptance") {
                None => None,
                a => Some(check_str("acceptance", a, 0, 2000)?),
            };
            let depends_on = match o.get("dependsOn") {
                None => None,
                d => Some(check_str_array("dependsOn", d, (0, 50), (0, usize::MAX))?),
            };
            let criteria = match o.get("criteria") {
                None => None,
                Some(Value::Null) => Some(None),
                c => Some(Some(check_criteria("criteria", c)?)),
            };
            Ok(EditOp::Update(Update {
                workflow_id: None,
                extra: None,
                task_id,
                title,
                acceptance,
                depends_on,
                criteria,
            }))
        }
        Some("remove") => Ok(EditOp::Remove {
            task_id: task_id(1)?,
        }),
        _ => Err(Issue {
            path: "op".into(),
            message: "Invalid input".into(),
        }),
    }
}

/// True when `task` is running and `new` (a checked scope) keeps every old glob: the one scope
/// change a running task accepts. The live session's gate reads the scope on every call.
fn is_widening(task: &TaskView, new: &[String]) -> bool {
    task.status == TaskStatus::Running && task.write_scope.iter().all(|g| new.contains(g))
}

/// The globs `new` adds to a running task's scope, when the change only adds (see
/// [`apply_edits`]); `None` for any other task or a change that drops a glob.
pub fn scope_additions(task: &TaskView, new: &[String], fold_case: bool) -> Option<Vec<String>> {
    let (scope, _) = check_scope(new, fold_case).ok()?;
    is_widening(task, &scope).then(|| {
        scope
            .into_iter()
            .filter(|g| !task.write_scope.contains(g))
            .collect()
    })
}

fn assert_forward_slashes(scope: &[String]) -> Result<(), EditError> {
    match scope.iter().find(|g| g.contains('\\')) {
        Some(g) => Err(EditError::Invalid(format!("use forward slashes: {g}"))),
        None => Ok(()),
    }
}

/// Apply `ops` to a board's `tasks` as one batch: only pending or ready tasks are edited, a
/// removal must leave no dependents, and the whole edited plan is re-checked (schema, then
/// [`check_plan`]) so an edit never produces a plan `board push` would refuse.
pub fn apply_edits(
    tasks: &[TaskView],
    ops: &[EditOp],
    fold_case: bool,
) -> Result<Vec<TaskChange>, EditError> {
    let by_id = |id: &str| tasks.iter().find(|t| t.id == id);
    let must = |id: &str| by_id(id).ok_or_else(|| not_found(id));
    let key_of = |id: &str| -> String {
        by_id(id)
            .map(|t| t.key.clone().unwrap_or_else(|| t.id.clone()))
            .unwrap_or_else(|| id.to_owned())
    };

    // A working copy per edited task, plus its scope.
    let mut drafts: Vec<(UpdatableTask, Vec<String>)> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut deps_changed: Vec<String> = Vec::new();
    let mut added: Vec<PlannedTask> = Vec::new();
    let mut workflows: HashMap<String, String> = HashMap::new();
    let mut extras: HashMap<String, Map<String, Value>> = HashMap::new();
    fn draft_of<'d>(
        drafts: &'d mut Vec<(UpdatableTask, Vec<String>)>,
        t: &TaskView,
    ) -> &'d mut (UpdatableTask, Vec<String>) {
        let i = match drafts.iter().position(|(d, _)| d.id == t.id) {
            Some(i) => i,
            None => {
                drafts.push((
                    UpdatableTask {
                        id: t.id.clone(),
                        title: t.title.clone(),
                        acceptance: t.acceptance.clone(),
                        criteria: t.criteria.clone(),
                        depends_on: t.depends_on.clone(),
                    },
                    t.write_scope.clone(),
                ));
                drafts.len() - 1
            }
        };
        &mut drafts[i]
    }
    for op in ops {
        match op {
            EditOp::Add { tasks: new } => {
                for t in new {
                    assert_forward_slashes(&t.write_scope)?;
                    // A dependency may name an existing task by id; the plan speaks in keys.
                    let mut t = t.clone();
                    t.depends_on_keys = t.depends_on_keys.iter().map(|k| key_of(k)).collect();
                    added.push(t);
                }
            }
            EditOp::Remove { task_id } => {
                must(task_id)?;
                if !removed.contains(task_id) {
                    removed.push(task_id.clone());
                }
            }
            EditOp::Scope {
                task_id,
                write_scope,
            } => {
                let t = must(task_id)?;
                assert_forward_slashes(write_scope)?;
                let (scope, _) = check_scope(write_scope, fold_case).map_err(EditError::Invalid)?;
                // A running task may only gain paths: every old glob stays.
                if !is_widening(t, &scope) {
                    assert_editable(&t.id, t.status, false)?;
                }
                draft_of(&mut drafts, t).1 = scope;
            }
            EditOp::Update(u) => {
                let t = must(&u.task_id)?;
                assert_editable(&t.id, t.status, false)?;
                // `dependsOn` may name a task by plan key, as `add` does; the board stores ids.
                // An unknown name stays as written so the error names it.
                let mut u = u.clone();
                if let Some(deps) = &mut u.depends_on {
                    for d in deps.iter_mut() {
                        if by_id(d).is_none()
                            && let Some(k) = tasks.iter().find(|t| t.key.as_deref() == Some(d))
                        {
                            *d = k.id.clone();
                        }
                    }
                }
                apply_shared_update(&mut draft_of(&mut drafts, t).0, &u, |d| by_id(d).is_some())?;
                if let Some(w) = u.workflow_id {
                    workflows.insert(t.id.clone(), w);
                }
                if let Some(e) = u.extra {
                    extras.insert(t.id.clone(), e);
                }
                if u.depends_on.is_some() && !deps_changed.contains(&t.id) {
                    deps_changed.push(t.id.clone());
                }
            }
        }
    }

    let draft = |id: &str| drafts.iter().find(|(d, _)| d.id == id);
    let new_deps: HashMap<String, Vec<String>> = deps_changed
        .iter()
        .map(|id| {
            (
                id.clone(),
                draft(id)
                    .expect("a changed task has a draft")
                    .0
                    .depends_on
                    .clone(),
            )
        })
        .collect();
    if !removed.is_empty() {
        assert_removable(tasks, &removed, &new_deps)?;
    }

    let mut plan: Vec<PlannedTask> = Vec::new();
    for t in tasks.iter().filter(|t| !removed.contains(&t.id)) {
        let d = draft(&t.id);
        let deps = d.map(|(d, _)| &d.depends_on).unwrap_or(&t.depends_on);
        plan.push(PlannedTask {
            key: key_of(&t.id),
            title: d.map_or(&t.title, |(d, _)| &d.title).clone(),
            acceptance: d.map_or(&t.acceptance, |(d, _)| &d.acceptance).clone(),
            write_scope: d.map_or(&t.write_scope, |(_, s)| s).clone(),
            depends_on_keys: deps.iter().map(|id| key_of(id)).collect(),
            workflow_id: workflows.get(&t.id).unwrap_or(&t.workflow_id).clone(),
            criteria: d.map_or(&t.criteria, |(d, _)| &d.criteria).clone(),
            extra: extras.get(&t.id).unwrap_or(&t.extra).clone(),
        });
    }
    plan.extend(added.iter().cloned());
    for p in &plan {
        let v = serde_json::to_value(p).expect("a planned task serializes");
        if let Err(issue) = parse_planned_task(&v) {
            return Err(EditError::Invalid(format!(
                "task {} is invalid: {issue}",
                p.key
            )));
        }
    }
    if plan.is_empty() {
        return Err(EditError::Invalid("a board needs at least one task".into()));
    }
    let report = check_plan(&plan, fold_case);
    if !report.ok {
        let messages: Vec<&str> = report.problems.iter().map(|p| p.message.as_str()).collect();
        return Err(EditError::PlanInvalid {
            message: format!("invalid plan: {}", messages.join("; ")),
            problems: report.problems,
        });
    }

    let done: Vec<&str> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .map(|t| t.id.as_str())
        .collect();
    let mut changes = Vec::new();
    let mut plan_iter = plan.into_iter();
    for t in tasks {
        if removed.contains(&t.id) {
            changes.push(TaskChange::Remove { id: t.id.clone() });
            continue;
        }
        let p = plan_iter.next().expect("one plan entry per kept task");
        let Some((d, _)) = draft(&t.id) else { continue };
        let changed = deps_changed.contains(&t.id);
        changes.push(TaskChange::Update {
            id: t.id.clone(),
            plan: p,
            depends_on: changed.then(|| d.depends_on.clone()),
            // A ready task whose dependencies changed may have unmet ones now.
            to_pending: changed
                && t.status == TaskStatus::Ready
                && !d.depends_on.iter().all(|x| done.contains(&x.as_str())),
        });
    }
    changes.extend(plan_iter.map(|plan| TaskChange::Add { plan }));
    Ok(changes)
}

fn same_set(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

/// Field by field; none and empty are the same.
fn same_criteria(a: Option<&Vec<Criterion>>, b: Option<&Vec<Criterion>>) -> bool {
    let (x, y) = (
        a.map_or(&[][..], Vec::as_slice),
        b.map_or(&[][..], Vec::as_slice),
    );
    x.len() == y.len()
        && x.iter().zip(y).all(|(c, d)| {
            c.id == d.id
                && c.text == d.text
                && c.test == d.test
                && c.manual.unwrap_or(false) == d.manual.unwrap_or(false)
        })
}

/// A replan as edit ops, matched by key. Started work (anything but pending, ready or
/// cancelled) never gets an op: when the plan drops it, it is listed in `not_in_plan`. A
/// removal a remaining task still depends on is left out too, so the ops always pass
/// [`assert_removable`].
pub fn plan_diff(current: &[TaskView], revised: &[PlannedTask]) -> PlanDiff {
    let by_key = |k: &str| current.iter().rev().find(|t| t.key.as_deref() == Some(k));
    let is_id = |id: &str| current.iter().any(|t| t.id == id);

    let adds: Vec<PlannedTask> = revised
        .iter()
        .filter(|r| by_key(&r.key).is_none())
        .cloned()
        .collect();
    let mut edits = Vec::new();
    let mut new_deps: HashMap<String, Vec<String>> = HashMap::new();
    for r in revised {
        let Some(t) = by_key(&r.key) else { continue };
        if !EDITABLE_STATUSES.contains(&t.status) {
            continue;
        }
        // `dependsOn` takes ids: a key of a task added in this batch cannot be named.
        let mut deps: Vec<String> = Vec::new();
        for k in &r.depends_on_keys {
            let dep = match by_key(k) {
                Some(d) => Some(d.id.clone()),
                None => is_id(k).then(|| k.clone()),
            };
            if let Some(d) = dep.filter(|d| !deps.contains(d)) {
                deps.push(d);
            }
        }
        let mut u = Update {
            task_id: t.id.clone(),
            ..Default::default()
        };
        if r.title != t.title {
            u.title = Some(r.title.clone());
        }
        if r.acceptance != t.acceptance {
            u.acceptance = Some(r.acceptance.clone());
        }
        // The plan's criteria are the truth. A new acceptance alone would drop them, so resend.
        if !same_criteria(r.criteria.as_ref(), t.criteria.as_ref())
            || (u.acceptance.is_some() && r.criteria.is_some())
        {
            u.criteria = Some(r.criteria.clone());
        }
        if r.workflow_id != t.workflow_id {
            u.workflow_id = Some(r.workflow_id.clone());
        }
        if r.extra != t.extra {
            u.extra = Some(r.extra.clone());
        }
        if !same_set(&deps, &t.depends_on) {
            new_deps.insert(t.id.clone(), deps.clone());
            u.depends_on = Some(deps);
        }
        if u.title.is_some()
            || u.acceptance.is_some()
            || u.criteria.is_some()
            || u.depends_on.is_some()
            || u.workflow_id.is_some()
            || u.extra.is_some()
        {
            edits.push(EditOp::Update(u));
        }
        if !same_set(&r.write_scope, &t.write_scope) {
            edits.push(EditOp::Scope {
                task_id: t.id.clone(),
                write_scope: r.write_scope.clone(),
            });
        }
    }

    let unmatched: Vec<String> = current
        .iter()
        .filter(|t| t.key.is_none())
        .map(|t| t.id.clone())
        .collect();
    let gone: Vec<&TaskView> = current
        .iter()
        .filter(|t| {
            t.key
                .as_ref()
                .is_some_and(|k| !revised.iter().any(|r| r.key == *k))
        })
        .collect();
    let mut removed: Vec<&str> = gone
        .iter()
        .filter(|t| EDITABLE_STATUSES.contains(&t.status) || t.status == TaskStatus::Cancelled)
        .map(|t| t.id.as_str())
        .collect();
    // A removal a task that stays still needs is dropped; keeping it may keep another.
    let mut changed = true;
    while changed {
        changed = false;
        for t in current {
            if removed.contains(&t.id.as_str()) {
                continue;
            }
            for d in new_deps.get(&t.id).unwrap_or(&t.depends_on) {
                if let Some(i) = removed.iter().position(|r| r == d) {
                    removed.remove(i);
                    changed = true;
                }
            }
        }
    }

    let mut ops = Vec::new();
    if !adds.is_empty() {
        ops.push(EditOp::Add { tasks: adds });
    }
    ops.extend(edits);
    ops.extend(
        gone.iter()
            .filter(|t| removed.contains(&t.id.as_str()))
            .map(|t| EditOp::Remove {
                task_id: t.id.clone(),
            }),
    );
    PlanDiff {
        ops,
        not_in_plan: gone
            .iter()
            .filter(|t| !removed.contains(&t.id.as_str()))
            .map(|t| NotInPlan {
                id: t.id.clone(),
                key: t.key.clone(),
                status: t.status,
            })
            .collect(),
        unmatched,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(key: &str) -> PlannedTask {
        PlannedTask {
            key: key.into(),
            title: format!("T {key}"),
            acceptance: format!("A {key}"),
            write_scope: vec![format!("src/{key}/**")],
            depends_on_keys: vec![],
            workflow_id: "implement".into(),
            criteria: None,
            extra: Map::new(),
        }
    }

    fn cur(id: &str, key: Option<&str>, status: TaskStatus) -> TaskView {
        let k = key.unwrap_or(id);
        TaskView {
            id: id.into(),
            key: key.map(Into::into),
            status,
            title: format!("T {k}"),
            acceptance: format!("A {k}"),
            write_scope: vec![format!("src/{k}/**")],
            depends_on: vec![],
            criteria: None,
            workflow_id: "implement".into(),
            extra: Map::new(),
        }
    }

    fn deps(mut t: TaskView, d: &[&str]) -> TaskView {
        t.depends_on = d.iter().map(|s| s.to_string()).collect();
        t
    }

    fn c(id: &str) -> Vec<Criterion> {
        vec![Criterion {
            id: id.into(),
            text: format!("works {id}"),
            test: Some(format!("src/{id}.test.ts")),
            manual: None,
        }]
    }

    fn upd(task_id: &str) -> Update {
        Update {
            task_id: task_id.into(),
            ..Default::default()
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn ops(v: Value) -> Result<Vec<EditOp>, EditError> {
        parse_edit_ops_value(&v)
    }

    fn json_of(p: &PlannedTask) -> Value {
        serde_json::to_value(p).unwrap()
    }

    use TaskStatus::*;

    // ---- assertEditable ----

    fn editable_lists_pending_and_ready() {
        assert_eq!(EDITABLE_STATUSES, [Pending, Ready]);
    }

    fn editable_refuses_running_with_server_message() {
        let e = assert_editable("t", Running, false).unwrap_err();
        assert_eq!(e.code(), "CONFLICT");
        assert_eq!(
            e.to_string(),
            "Task t is running; only pending or ready tasks can be edited"
        );
    }

    fn editable_allows_cancelled_only_when_asked() {
        assert!(assert_editable("t", Cancelled, false).is_err());
        assert!(assert_editable("t", Cancelled, true).is_ok());
    }

    // ---- applySharedUpdate ----

    fn shared_task() -> UpdatableTask {
        UpdatableTask {
            id: "t1".into(),
            title: "T".into(),
            acceptance: "A".into(),
            criteria: Some(vec![Criterion {
                id: "c1".into(),
                text: "works".into(),
                test: None,
                manual: None,
            }]),
            depends_on: strings(&["t0"]),
        }
    }

    fn known(id: &str) -> bool {
        ["t0", "t1", "t2"].contains(&id)
    }

    fn update_changed_acceptance_drops_criteria() {
        let mut changed = shared_task();
        apply_shared_update(
            &mut changed,
            &Update {
                acceptance: Some("B".into()),
                ..upd("t1")
            },
            known,
        )
        .unwrap();
        assert_eq!(changed.criteria, None);
        assert_eq!(changed.acceptance, "B");
        let mut same = shared_task();
        let op = Update {
            acceptance: Some("A".into()),
            title: Some("U".into()),
            ..upd("t1")
        };
        apply_shared_update(&mut same, &op, known).unwrap();
        assert_eq!(same.criteria.as_ref().map(Vec::len), Some(1));
        assert_eq!(same.title, "U");
    }

    fn update_explicit_criteria_win_null_clears() {
        let next = vec![Criterion {
            id: "c2".into(),
            text: "new".into(),
            test: Some("src/b.test.ts".into()),
            manual: None,
        }];
        let mut both = shared_task();
        let op = Update {
            acceptance: Some("B".into()),
            criteria: Some(Some(next.clone())),
            ..upd("t1")
        };
        apply_shared_update(&mut both, &op, known).unwrap();
        assert_eq!(both.criteria, Some(next));
        let mut cleared = shared_task();
        apply_shared_update(
            &mut cleared,
            &Update {
                criteria: Some(None),
                ..upd("t1")
            },
            known,
        )
        .unwrap();
        assert_eq!(cleared.criteria, None);
    }

    fn update_dedupes_deps_refuses_unknown_or_self() {
        let mut t = shared_task();
        apply_shared_update(
            &mut t,
            &Update {
                depends_on: Some(strings(&["t2", "t0", "t2"])),
                ..upd("t1")
            },
            known,
        )
        .unwrap();
        assert_eq!(t.depends_on, ["t2", "t0"]);
        for d in ["t9", "t1"] {
            let e = apply_shared_update(
                &mut shared_task(),
                &Update {
                    depends_on: Some(strings(&[d])),
                    ..upd("t1")
                },
                known,
            )
            .unwrap_err();
            assert_eq!(e, EditError::Invalid(format!("unknown dependency {d}")));
        }
    }

    // ---- parseLiteEditOps ----

    fn parse_wraps_legacy_add_task() {
        let got = ops(json!([{"op": "add", "task": json_of(&p("a"))}])).unwrap();
        assert_eq!(
            got,
            [EditOp::Add {
                tasks: vec![p("a")]
            }]
        );
    }

    fn parse_turns_update_write_scope_into_scope_op() {
        let scope = EditOp::Scope {
            task_id: "t".into(),
            write_scope: strings(&["src/a.ts"]),
        };
        let got =
            ops(json!([{"op": "update", "taskId": "t", "writeScope": ["src/a.ts"]}])).unwrap();
        assert_eq!(got, std::slice::from_ref(&scope));
        let got =
            ops(json!([{"op": "update", "taskId": "t", "title": "x", "writeScope": ["src/a.ts"]}]))
                .unwrap();
        assert_eq!(
            got,
            [
                EditOp::Update(Update {
                    title: Some("x".into()),
                    ..upd("t")
                }),
                scope
            ]
        );
    }

    fn parse_refuses_server_only_ops_and_fields() {
        for op in SERVER_ONLY_OPS {
            let e = ops(json!([{"op": op, "taskId": "t"}])).unwrap_err();
            assert_eq!(e.code(), "INVALID");
            assert_eq!(
                e.to_string(),
                format!("op {op} is server-only; the lite board does not support it")
            );
        }
        for field in ["designRefs", "variants", "effort"] {
            let e = ops(json!([{"op": "update", "taskId": "t", field: 3}])).unwrap_err();
            assert_eq!(e.code(), "INVALID");
            assert!(e.to_string().contains(field), "{e}");
        }
    }

    fn parse_takes_1_to_50_ops() {
        assert!(ops(json!([])).is_err());
        assert!(ops(json!("x")).is_err());
        let many: Vec<Value> = (0..51)
            .map(|_| json!({"op": "remove", "taskId": "t"}))
            .collect();
        assert_eq!(
            ops(Value::Array(many)).unwrap_err().to_string(),
            "edit needs 1 to 50 ops"
        );
        let fifty: Vec<Value> = (0..50)
            .map(|_| json!({"op": "remove", "taskId": "t"}))
            .collect();
        assert_eq!(ops(Value::Array(fifty)).unwrap().len(), 50);
    }

    fn parse_matches_the_shared_schema() {
        let fixtures = [
            (
                json!({"op": "add", "tasks": [json_of(&p("a"))]}),
                EditOp::Add {
                    tasks: vec![p("a")],
                },
            ),
            (
                json!({"op": "scope", "taskId": "t", "writeScope": ["src/a.ts"]}),
                EditOp::Scope {
                    task_id: "t".into(),
                    write_scope: strings(&["src/a.ts"]),
                },
            ),
            (
                json!({"op": "update", "taskId": "t", "title": "x", "acceptance": "y", "dependsOn": ["u"]}),
                EditOp::Update(Update {
                    title: Some("x".into()),
                    acceptance: Some("y".into()),
                    depends_on: Some(strings(&["u"])),
                    ..upd("t")
                }),
            ),
            (
                json!({"op": "remove", "taskId": "t"}),
                EditOp::Remove {
                    task_id: "t".into(),
                },
            ),
        ];
        for (raw, want) in fixtures {
            let got = ops(json!([raw.clone()])).unwrap();
            assert_eq!(got, [want]);
            // And back: the op serializes to the shape it came from.
            assert_eq!(serde_json::to_value(&got[0]).unwrap(), raw);
        }
        let e = ops(json!([{"op": "add", "tasks": [{"key": "a"}]}])).unwrap_err();
        assert_eq!(
            e.to_string(),
            "op 1 is invalid: tasks.0.title Invalid input: expected string, received undefined"
        );
        let e = ops(json!([{"op": "remove", "taskId": "t"}, {"op": "nope"}])).unwrap_err();
        assert_eq!(e.to_string(), "op 2 is invalid: op Invalid input");
        assert_eq!(
            ops(json!([3])).unwrap_err().to_string(),
            "op 1 must be an object"
        );
    }

    // ---- assertRemovable ----

    fn removable_tasks() -> Vec<TaskView> {
        vec![
            cur("a", Some("a"), Pending),
            deps(cur("b", Some("b"), Pending), &["a"]),
        ]
    }

    fn removable_refuses_a_needed_task_naming_it() {
        let e =
            assert_removable(&removable_tasks(), &strings(&["a"]), &HashMap::new()).unwrap_err();
        assert_eq!(e.code(), "CONFLICT");
        assert_eq!(
            e.to_string(),
            "Task a is needed by b; update their dependsOn in the same edit"
        );
    }

    fn removable_passes_when_batch_drops_dep_or_removes_dependent() {
        let rewired = HashMap::from([("b".to_string(), vec![])]);
        assert!(assert_removable(&removable_tasks(), &strings(&["a"]), &rewired).is_ok());
        assert!(
            assert_removable(&removable_tasks(), &strings(&["a", "b"]), &HashMap::new()).is_ok()
        );
    }

    fn removable_refuses_started_allows_cancelled() {
        let e = assert_removable(
            &[cur("r", None, Running)],
            &strings(&["r"]),
            &HashMap::new(),
        )
        .unwrap_err();
        assert!(e.to_string().contains("only pending or ready"), "{e}");
        assert!(
            assert_removable(
                &[cur("c", None, Cancelled)],
                &strings(&["c"]),
                &HashMap::new()
            )
            .is_ok()
        );
    }

    fn removable_refuses_unknown_task() {
        let e = assert_removable(&[], &strings(&["z"]), &HashMap::new()).unwrap_err();
        assert_eq!(e.code(), "NOT_FOUND");
    }

    // ---- planDiff ----

    fn with_p(mut t: PlannedTask, f: impl FnOnce(&mut PlannedTask)) -> PlannedTask {
        f(&mut t);
        t
    }

    fn diff_adds_updates_rescopes_removes_by_key() {
        let d = plan_diff(
            &[
                cur("t1", Some("a"), Pending),
                cur("t2", Some("b"), Pending),
                cur("t3", Some("c"), Pending),
                cur("t4", Some("d"), Cancelled),
            ],
            &[
                with_p(p("a"), |t| t.title = "new".into()),
                with_p(p("b"), |t| t.write_scope = strings(&["src/z/**"])),
                p("e"),
            ],
        );
        assert_eq!(
            d.ops,
            [
                EditOp::Add {
                    tasks: vec![p("e")]
                },
                EditOp::Update(Update {
                    title: Some("new".into()),
                    ..upd("t1")
                }),
                EditOp::Scope {
                    task_id: "t2".into(),
                    write_scope: strings(&["src/z/**"])
                },
                EditOp::Remove {
                    task_id: "t3".into()
                },
                EditOp::Remove {
                    task_id: "t4".into()
                },
            ]
        );
        assert!(d.not_in_plan.is_empty());
        assert!(d.unmatched.is_empty());
    }

    fn diff_leaves_started_work_alone() {
        let d = plan_diff(
            &[
                cur("t1", Some("a"), Running),
                cur("t2", Some("b"), Done),
                cur("t3", None, Pending),
            ],
            &[with_p(p("a"), |t| t.title = "changed".into())],
        );
        assert!(d.ops.is_empty());
        assert_eq!(
            d.not_in_plan,
            [NotInPlan {
                id: "t2".into(),
                key: Some("b".into()),
                status: Done
            }]
        );
        assert_eq!(d.unmatched, ["t3"]);
    }

    fn diff_rewires_dependents() {
        let d = plan_diff(
            &[
                cur("t1", Some("a"), Pending),
                deps(cur("t2", Some("b"), Pending), &["t1"]),
            ],
            &[p("b")],
        );
        assert_eq!(
            d.ops,
            [
                EditOp::Update(Update {
                    depends_on: Some(vec![]),
                    ..upd("t2")
                }),
                EditOp::Remove {
                    task_id: "t1".into()
                },
            ]
        );
    }

    fn diff_keeps_a_removal_a_started_task_needs() {
        let d = plan_diff(
            &[
                cur("t1", Some("a"), Pending),
                deps(cur("t2", Some("b"), Running), &["t1"]),
            ],
            &[p("b")],
        );
        assert!(d.ops.is_empty());
        assert_eq!(
            d.not_in_plan,
            [NotInPlan {
                id: "t1".into(),
                key: Some("a".into()),
                status: Pending
            }]
        );
    }

    fn crit_task(id: &str, key: &str, criteria: Option<Vec<Criterion>>) -> TaskView {
        TaskView {
            criteria,
            ..cur(id, Some(key), Pending)
        }
    }

    fn diff_sends_revised_criteria_and_clears_dropped() {
        let d = plan_diff(
            &[
                crit_task("t1", "a", Some(c("1"))),
                crit_task("t2", "b", Some(c("1"))),
            ],
            &[with_p(p("a"), |t| t.criteria = Some(c("2"))), p("b")],
        );
        assert_eq!(
            d.ops,
            [
                EditOp::Update(Update {
                    criteria: Some(Some(c("2"))),
                    ..upd("t1")
                }),
                EditOp::Update(Update {
                    criteria: Some(None),
                    ..upd("t2")
                }),
            ]
        );
    }

    fn diff_resends_unchanged_criteria_with_new_acceptance() {
        let d = plan_diff(
            &[crit_task("t1", "a", Some(c("1")))],
            &[with_p(p("a"), |t| {
                t.acceptance = "reworded".into();
                t.criteria = Some(c("1"));
            })],
        );
        assert_eq!(
            d.ops,
            [EditOp::Update(Update {
                acceptance: Some("reworded".into()),
                criteria: Some(Some(c("1"))),
                ..upd("t1")
            })]
        );
    }

    fn diff_leaves_matching_criteria_alone() {
        let d = plan_diff(
            &[
                crit_task("t1", "a", Some(c("1"))),
                cur("t2", Some("b"), Pending),
            ],
            &[with_p(p("a"), |t| t.criteria = Some(c("1"))), p("b")],
        );
        assert!(d.ops.is_empty());
    }

    fn diff_emits_ops_that_pass_assert_removable() {
        let current = [
            cur("t1", Some("a"), Pending),
            deps(cur("t2", Some("b"), Pending), &["t1"]),
            deps(cur("t3", Some("c"), Running), &["t2"]),
        ];
        let d = plan_diff(&current, &[p("c")]);
        let mut removed = Vec::new();
        let mut new_deps = HashMap::new();
        for o in &d.ops {
            match o {
                EditOp::Remove { task_id } => removed.push(task_id.clone()),
                EditOp::Update(Update {
                    task_id,
                    depends_on: Some(d),
                    ..
                }) => {
                    new_deps.insert(task_id.clone(), d.clone());
                }
                _ => {}
            }
        }
        assert!(assert_removable(&current, &removed, &new_deps).is_ok());
    }

    #[test]
    fn edit_ops_table() {
        let cases: [(&str, fn()); 23] = [
            (
                "editable lists pending and ready",
                editable_lists_pending_and_ready,
            ),
            (
                "editable refuses running",
                editable_refuses_running_with_server_message,
            ),
            (
                "editable allows cancelled when asked",
                editable_allows_cancelled_only_when_asked,
            ),
            (
                "update: changed acceptance drops criteria",
                update_changed_acceptance_drops_criteria,
            ),
            (
                "update: explicit criteria win, null clears",
                update_explicit_criteria_win_null_clears,
            ),
            (
                "update: dedupes deps, refuses unknown or self",
                update_dedupes_deps_refuses_unknown_or_self,
            ),
            ("parse: legacy add task", parse_wraps_legacy_add_task),
            (
                "parse: update.writeScope",
                parse_turns_update_write_scope_into_scope_op,
            ),
            (
                "parse: server-only ops and fields",
                parse_refuses_server_only_ops_and_fields,
            ),
            ("parse: 1 to 50 ops", parse_takes_1_to_50_ops),
            ("parse: shared schema", parse_matches_the_shared_schema),
            (
                "removable: needed task",
                removable_refuses_a_needed_task_naming_it,
            ),
            (
                "removable: rewired or removed together",
                removable_passes_when_batch_drops_dep_or_removes_dependent,
            ),
            (
                "removable: started vs cancelled",
                removable_refuses_started_allows_cancelled,
            ),
            ("removable: unknown task", removable_refuses_unknown_task),
            (
                "diff: add update rescope remove",
                diff_adds_updates_rescopes_removes_by_key,
            ),
            ("diff: started work", diff_leaves_started_work_alone),
            ("diff: rewires dependents", diff_rewires_dependents),
            (
                "diff: keeps needed removal",
                diff_keeps_a_removal_a_started_task_needs,
            ),
            (
                "diff: revised and dropped criteria",
                diff_sends_revised_criteria_and_clears_dropped,
            ),
            (
                "diff: resends criteria with new acceptance",
                diff_resends_unchanged_criteria_with_new_acceptance,
            ),
            (
                "diff: matching criteria",
                diff_leaves_matching_criteria_alone,
            ),
            (
                "diff: ops pass assert_removable",
                diff_emits_ops_that_pass_assert_removable,
            ),
        ];
        for (name, case) in cases {
            eprintln!("case: {name}");
            case();
        }
    }

    // ---- apply_edits ----

    fn board() -> Vec<TaskView> {
        vec![
            TaskView {
                criteria: Some(c("1")),
                ..cur("t1", Some("a"), Pending)
            },
            deps(cur("t2", Some("b"), Ready), &["t1"]),
            cur("t3", Some("c"), Running),
        ]
    }

    fn update(task_id: &str, f: impl FnOnce(&mut Update)) -> EditOp {
        let mut u = upd(task_id);
        f(&mut u);
        EditOp::Update(u)
    }

    fn plan_of(changes: &[TaskChange], id: &str) -> PlannedTask {
        changes
            .iter()
            .find_map(|c| match c {
                TaskChange::Update { id: i, plan, .. } if i == id => Some(plan.clone()),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn acceptance_edit_drops_criteria() {
        let changes = apply_edits(
            &board(),
            &[update("t1", |u| u.acceptance = Some("new".into()))],
            false,
        )
        .unwrap();
        let plan = plan_of(&changes, "t1");
        assert_eq!(plan.acceptance, "new");
        assert_eq!(plan.criteria, None);
        // The same text keeps them; criteria set by the same op win.
        let same = apply_edits(
            &board(),
            &[update("t1", |u| u.acceptance = Some("A a".into()))],
            false,
        )
        .unwrap();
        assert_eq!(plan_of(&same, "t1").criteria, Some(c("1")));
        let both = apply_edits(
            &board(),
            &[update("t1", |u| {
                u.acceptance = Some("new".into());
                u.criteria = Some(Some(c("2")));
            })],
            false,
        )
        .unwrap();
        assert_eq!(plan_of(&both, "t1").criteria, Some(c("2")));
    }

    #[test]
    fn server_only_ops_rejected() {
        for op in SERVER_ONLY_OPS {
            let e = parse_edit_ops(&json!([{"op": op, "taskIds": ["a", "b"]}]).to_string())
                .unwrap_err();
            assert_eq!(e, EditError::ServerOnly(format!("op {op}")));
        }
        for field in ["variants", "designRefs", "effort"] {
            let e =
                parse_edit_ops(&json!([{"op": "update", "taskId": "t", field: null}]).to_string())
                    .unwrap_err();
            assert_eq!(e, EditError::ServerOnly(format!("update.{field}")));
            assert_eq!(
                e.to_string(),
                format!("update.{field} is server-only; the lite board does not support it")
            );
        }
    }

    #[test]
    fn apply_add_update_remove() {
        let mut add = p("d");
        add.depends_on_keys = strings(&["t1"]); // an existing task by id
        let changes = apply_edits(
            &board(),
            &[
                EditOp::Add { tasks: vec![add] },
                update("t2", |u| u.title = Some("B2".into())),
                EditOp::Scope {
                    task_id: "t1".into(),
                    write_scope: strings(&["./src/a/x.ts", "src/a/x.ts"]),
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(changes.len(), 3);
        assert_eq!(plan_of(&changes, "t1").write_scope, ["src/a/x.ts"]);
        let b = plan_of(&changes, "t2");
        assert_eq!(
            (b.title.as_str(), b.depends_on_keys.clone()),
            ("B2", strings(&["a"]))
        );
        match &changes[2] {
            TaskChange::Add { plan } => assert_eq!(plan.depends_on_keys, ["a"]),
            other => panic!("{other:?}"),
        }
        // Remove the dependent and its dependency together.
        let changes = apply_edits(
            &board(),
            &[
                EditOp::Remove {
                    task_id: "t2".into(),
                },
                EditOp::Remove {
                    task_id: "t1".into(),
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            changes,
            [
                TaskChange::Remove { id: "t1".into() },
                TaskChange::Remove { id: "t2".into() }
            ]
        );
    }

    #[test]
    fn apply_refusals() {
        let run = |o: EditOp| apply_edits(&board(), &[o], false).unwrap_err();
        let e = run(update("t3", |u| u.title = Some("x".into())));
        assert_eq!(
            e.to_string(),
            "Task t3 is running; only pending or ready tasks can be edited"
        );
        assert_eq!(
            run(EditOp::Remove {
                task_id: "zz".into()
            }),
            EditError::NotFound("Task zz not found".into())
        );
        assert_eq!(run(update("zz", |_| {})).code(), "NOT_FOUND");
        let e = run(EditOp::Scope {
            task_id: "t1".into(),
            write_scope: strings(&["src\\a.ts"]),
        });
        assert_eq!(
            e,
            EditError::Invalid("use forward slashes: src\\a.ts".into())
        );
        let e = run(EditOp::Scope {
            task_id: "t1".into(),
            write_scope: strings(&["../x"]),
        });
        assert_eq!(
            e,
            EditError::Invalid("write scope must be non-empty repo-relative paths".into())
        );
        let e = run(EditOp::Remove {
            task_id: "t1".into(),
        });
        assert_eq!(
            e.to_string(),
            "Task t1 is needed by t2; update their dependsOn in the same edit"
        );
        // An edit never produces a plan `board push` would refuse.
        let e = run(update("t1", |u| u.title = Some("x".repeat(250))));
        assert_eq!(
            e.to_string(),
            "task a is invalid: title Too big: expected string to have <=200 characters"
        );
        // The whole plan is re-checked: a cycle through an update is refused with its problems.
        let e = run(update("t1", |u| u.depends_on = Some(strings(&["t2"]))));
        match e {
            EditError::PlanInvalid { message, problems } => {
                assert_eq!(message, "invalid plan: dependency cycle: a -> b -> a");
                assert_eq!(problems.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        let mut dup = p("a");
        dup.write_scope = strings(&["src/q/**"]);
        assert!(matches!(
            run(EditOp::Add { tasks: vec![dup] }),
            EditError::PlanInvalid { .. }
        ));
    }

    #[test]
    fn apply_dep_change_sends_ready_task_back_to_pending() {
        let mut tasks = board();
        tasks.push(cur("t4", Some("e"), Done));
        let changes = apply_edits(
            &tasks,
            &[update("t2", |u| u.depends_on = Some(strings(&["t4"])))],
            false,
        )
        .unwrap();
        assert_eq!(
            changes,
            [TaskChange::Update {
                id: "t2".into(),
                plan: plan_of(&changes, "t2"),
                depends_on: Some(strings(&["t4"])),
                to_pending: false,
            }]
        );
        let changes = apply_edits(
            &tasks,
            &[update("t2", |u| {
                u.depends_on = Some(strings(&["t4", "t1"]))
            })],
            false,
        )
        .unwrap();
        assert!(matches!(
            &changes[0],
            TaskChange::Update {
                to_pending: true,
                ..
            }
        ));
    }

    #[test]
    fn apply_keeps_extra_fields() {
        let mut tasks = board();
        tasks[0].extra.insert("tier".into(), json!("cheap"));
        let changes = apply_edits(
            &tasks,
            &[update("t1", |u| u.title = Some("x".into()))],
            false,
        )
        .unwrap();
        assert_eq!(
            plan_of(&changes, "t1").extra.get("tier"),
            Some(&json!("cheap"))
        );
    }
}

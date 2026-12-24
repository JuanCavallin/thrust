//! The plan file (`thrust plan check`, `board create --tasks`), its schema and the plan check:
//! duplicate keys, titles, dependencies, scopes, cycles, unordered scope conflicts and waves.
//!
//! Ported from `board-core` `planFile.ts`, `planCheck.ts`, `plannedTasks.ts` and the
//! `plannedTaskSchema` in `shared/operator.ts`. Schema messages copy zod 4's wording, so a plan
//! refused by the Node plugin is refused here with the same text.

use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::scope::{Scope, overlaps, split_repo, to_repo_path};

/// Task fields the plan carries verbatim for `board push` (checked, never interpreted here,
/// except by the [`PlannedTask`] helpers that read the planner's fields).
pub const EXTRA_FIELDS: [&str; 14] = [
    "tier",
    "effort",
    "skills",
    "designRefs",
    "agent",
    "subagents",
    "treatment",
    "covers",
    "interfaces",
    "estimate",
    "expand",
    "executor",
    "requirements",
    "constraints",
];

/// One acceptance criterion of a planned task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Criterion {
    pub id: String,
    pub text: String,
    /// The test that proves it; `null` for a manual check.
    pub test: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual: Option<bool>,
}

/// A planned task, as the plan file and the `add` edit op carry it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedTask {
    pub key: String,
    pub title: String,
    pub acceptance: String,
    pub write_scope: Vec<String>,
    pub depends_on_keys: Vec<String>,
    pub workflow_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Vec<Criterion>>,
    /// [`EXTRA_FIELDS`] present on the input, verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What an interface entry declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpecKind {
    Fn,
    Type,
    Trait,
    CliCommand,
    HttpRoute,
}

/// What a consumer needs of a produced interface: that it compiles, or that it behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Needs {
    Compile,
    Behavior,
}

/// A field of a `type` interface entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct SpecField {
    pub name: String,
    pub ty: String,
}

/// One structured interface entry (`interfaces.spec`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct InterfaceSpec {
    pub kind: SpecKind,
    pub name: String,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub sig: Option<String>,
    #[serde(default)]
    pub fields: Vec<SpecField>,
    #[serde(default)]
    pub implementer: Option<String>,
}

impl PlannedTask {
    /// The requirement ids the task covers (`covers`); empty when absent.
    pub fn covers(&self) -> Vec<String> {
        str_list(self.extra.get("covers"))
    }

    /// The text of the requirements the task covers, as [`PlanFile::tasks_with_rules`] put it
    /// on the task.
    pub fn requirements(&self) -> Vec<Requirement> {
        self.extra
            .get("requirements")
            .and_then(|r| check_requirements("", r).ok())
            .unwrap_or_default()
    }

    /// The plan's rules for every task, as [`PlanFile::tasks_with_rules`] put them on the task.
    pub fn constraints(&self) -> Vec<String> {
        str_list(self.extra.get("constraints"))
    }

    /// The task's three-point estimate in minutes (`estimate`), when it has one.
    pub fn estimate(&self) -> Option<crate::sim::Estimate> {
        serde_json::from_value(self.extra.get("estimate")?.clone()).ok()
    }

    /// The exact signatures the task consumes and produces (`interfaces`): `(consumes, produces)`.
    pub fn interfaces(&self) -> (Vec<String>, Vec<String>) {
        let i = self.extra.get("interfaces");
        (
            str_list(i.and_then(|i| i.get("consumes"))),
            str_list(i.and_then(|i| i.get("produces"))),
        )
    }

    /// The structured interface entries (`interfaces.spec`); entries that do not parse are
    /// skipped (plan check refuses them first).
    pub fn interface_spec(&self) -> Vec<InterfaceSpec> {
        self.extra
            .get("interfaces")
            .and_then(|i| i.get("spec"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What each consumed signature needs of its producer (`interfaces.needs`); a consume
    /// without an entry needs `Compile`.
    pub fn consume_needs(&self) -> Vec<(String, Needs)> {
        let map = self
            .extra
            .get("interfaces")
            .and_then(|i| i.get("needs"))
            .and_then(Value::as_object);
        self.interfaces()
            .0
            .into_iter()
            .map(|c| {
                let n = map
                    .and_then(|m| m.get(&c))
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or(Needs::Compile);
                (c, n)
            })
            .collect()
    }

    /// Whether the task is a deferred node (`expand.mode == "deferred"`): it starts with a
    /// sub-plan.
    pub fn deferred(&self) -> bool {
        self.extra
            .get("expand")
            .and_then(|e| e.get("mode"))
            .and_then(Value::as_str)
            == Some("deferred")
    }
}

/// The strings of a JSON string array; anything else reads as empty.
fn str_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A requirement the plan must meet (`requirements`), ideally in EARS form; tasks name the ids
/// they meet in `covers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Requirement {
    pub id: String,
    pub text: String,
}

/// An open choice the plan records with its default (`decisions`); see `crate::clarify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanDecision {
    pub id: String,
    pub question: String,
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// Repo paths the choice touches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub touches: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reversible: Option<bool>,
    /// Task keys that wait on the choice.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify: Option<Vec<String>>,
    /// `{"name", "repos": {name: path}}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Value>,
    pub tasks: Vec<PlannedTask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requirements: Option<Vec<Requirement>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraints: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decisions: Option<Vec<PlanDecision>>,
}

impl PlanFile {
    /// The tasks as a board stores them. A board keeps tasks, not the plan file, so each task
    /// takes the text of the requirements it covers and the plan's constraints (without the
    /// `review:` entries, which are for the reviewer): its worker sees nothing else of the plan.
    /// Rules a task already carries are kept.
    pub fn tasks_with_rules(&self) -> Vec<PlannedTask> {
        let constraints: Vec<&String> = self
            .constraints
            .iter()
            .flatten()
            .filter(|c| !c.starts_with("review:"))
            .collect();
        self.tasks
            .iter()
            .map(|t| {
                let mut t = t.clone();
                let covers = t.covers();
                let covered: Vec<&Requirement> = self
                    .requirements
                    .iter()
                    .flatten()
                    .filter(|r| covers.contains(&r.id))
                    .collect();
                if !covered.is_empty() && !t.extra.contains_key("requirements") {
                    t.extra
                        .insert("requirements".into(), serde_json::json!(covered));
                }
                if !constraints.is_empty() && !t.extra.contains_key("constraints") {
                    t.extra
                        .insert("constraints".into(), serde_json::json!(constraints));
                }
                t
            })
            .collect()
    }
}

/// A schema issue: the dotted path to the field and zod's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{} {}", self.path, self.message)
        }
    }
}

/// Why a plan file was refused. [`PlanError::message_for`] gives the TS text with its label.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("cannot read the plan: {0}")]
    Json(String),
    #[error("must hold 1 to 32 tasks (an array, or {{\"request\", \"tasks\"}}).")]
    TaskCount,
    /// `index` is 1-based.
    #[error("task {index} is invalid: {issue}")]
    Task { index: usize, issue: Issue },
    #[error("\"verify\" must be an array of commands.")]
    Verify,
    #[error("\"check\" must be a non-empty argv array of strings.")]
    Check,
    #[error("\"workspace\" must be {{\"name\", \"repos\": {{name: path}}}}.")]
    Workspace,
    #[error("\"requirements\" is invalid: {0}")]
    Requirements(Issue),
    #[error("\"constraints\" is invalid: {0}")]
    Constraints(Issue),
    #[error("\"decisions\" is invalid: {0}")]
    Decisions(Issue),
}

impl PlanError {
    /// The message the Node plugin prints for a plan file named `label` (after `INVALID: `).
    pub fn message_for(&self, label: &str) -> String {
        match self {
            PlanError::Json(why) => format!("Cannot read {label}: {why}"),
            other => format!("{label}: {other}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProblemCode {
    DuplicateKey,
    UnknownDep,
    Cycle,
    BadScope,
    MissingTitle,
    ScopeConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: ProblemCode,
    pub message: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanReport {
    /// True when the only problems are scope conflicts (they make order arbitrary, nothing more).
    pub ok: bool,
    pub problems: Vec<Problem>,
    /// `None` on a cycle; serialized as `[]` like the TS check.
    #[serde(serialize_with = "waves_or_empty")]
    pub waves: Option<Vec<Vec<String>>>,
}

fn waves_or_empty<S: Serializer>(w: &Option<Vec<Vec<String>>>, s: S) -> Result<S::Ok, S::Error> {
    match w {
        Some(w) => w.serialize(s),
        None => Vec::<Vec<String>>::new().serialize(s),
    }
}

/// Parse plan file text: a task array or `{request, verify, check, workspace, tasks}`.
pub fn parse_plan_file(json: &str) -> Result<PlanFile, PlanError> {
    parse_plan_file_with(json, 1)
}

/// The plan's optional `check`: a fast argv the merge gate runs before `verify`, stored on the
/// board (`boards.check_json`). It is not a [`PlanFile`] field, so plans built in code keep their
/// shape; `parse_plan_file` refuses a malformed one, and this reads it from the same text.
/// `None` for a task array, a missing or `null` `check`.
pub fn parse_plan_check(json: &str) -> Result<Option<Vec<String>>, PlanError> {
    let v: Value = serde_json::from_str(json).map_err(|e| PlanError::Json(e.to_string()))?;
    check_argv(v.get("check"))
}

/// The plan's optional `title`, the board's title before `request` (a request is often the
/// whole ask, cut to length). Like `check`, not a [`PlanFile`] field, so plans built in code keep
/// their shape; read from the same text. `None` for a task array, a missing, non-string or blank
/// `title`.
pub fn parse_plan_title(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let t = v.get("title")?.as_str()?.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// `check`: absent or `null`, else a non-empty array of non-empty strings.
fn check_argv(v: Option<&Value>) -> Result<Option<Vec<String>>, PlanError> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let argv = v
        .as_array()
        .filter(|a| !a.is_empty())
        .and_then(|a| {
            a.iter()
                .map(|c| c.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or(PlanError::Check)?;
    Ok(Some(argv))
}

/// `parse_plan_file` for `plan repair`: a missing or empty `workflowId` parses as empty (repair
/// defaults it); every other rule is the same.
pub fn parse_plan_file_lenient(json: &str) -> Result<PlanFile, PlanError> {
    parse_plan_file_with(json, 0)
}

fn parse_plan_file_with(json: &str, min_workflow: usize) -> Result<PlanFile, PlanError> {
    let v: Value = serde_json::from_str(json).map_err(|e| PlanError::Json(e.to_string()))?;
    let obj = match &v {
        Value::Array(_) => None,
        Value::Object(o) => Some(o),
        _ => return Err(PlanError::TaskCount),
    };
    let raw = match obj {
        None => v.as_array(),
        Some(o) => o.get("tasks").and_then(Value::as_array),
    };
    let raw = match raw {
        Some(r) if (1..=32).contains(&r.len()) => r,
        _ => return Err(PlanError::TaskCount),
    };
    let tasks = raw
        .iter()
        .enumerate()
        .map(|(i, t)| {
            parse_planned_task_with(t, min_workflow).map_err(|issue| PlanError::Task {
                index: i + 1,
                issue,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        tasks,
        requirements: None,
        constraints: None,
        decisions: None,
    };
    let Some(o) = obj else { return Ok(out) };
    if let Some(Value::String(r)) = o.get("request") {
        let r = r.trim();
        if !r.is_empty() {
            out.request = Some(r.to_owned());
        }
    }
    if let Some(verify) = o.get("verify") {
        let cmds = verify
            .as_array()
            .and_then(|a| {
                a.iter()
                    .map(|c| c.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or(PlanError::Verify)?;
        out.verify = Some(cmds);
    }
    check_argv(o.get("check"))?;
    if let Some(ws) = o.get("workspace") {
        let name = ws.get("name").and_then(Value::as_str);
        let repos = ws.get("repos").and_then(Value::as_object);
        match (name, repos) {
            (Some(name), Some(repos)) if repos.values().all(Value::is_string) => {
                out.workspace = Some(serde_json::json!({ "name": name, "repos": repos }));
            }
            _ => return Err(PlanError::Workspace),
        }
    }
    if let Some(r) = o.get("requirements") {
        out.requirements = Some(check_requirements("", r).map_err(PlanError::Requirements)?);
    }
    if let Some(c) = o.get("constraints") {
        let c = check_str_array("", Some(c), (0, 50), (1, 500)).map_err(PlanError::Constraints)?;
        out.constraints = Some(c);
    }
    if let Some(d) = o.get("decisions") {
        out.decisions = Some(check_decisions(d).map_err(PlanError::Decisions)?);
    }
    Ok(out)
}

/// `requirements`: `[{"id", "text"}]`; unknown keys are dropped.
fn check_requirements(path: &str, v: &Value) -> Result<Vec<Requirement>, Issue> {
    check_array(path, Some(v), 0, 100)?
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let path = join(path, &i.to_string());
            let o = check_object(&path, Some(r))?;
            Ok(Requirement {
                id: check_str(&join(&path, "id"), o.get("id"), 1, 40)?,
                text: check_str(&join(&path, "text"), o.get("text"), 1, 2000)?,
            })
        })
        .collect()
}

/// `decisions`: `[{"id", "question", "options", "default"?, "touches"?, "reversible"?,
/// "blocks"?}]`; unknown keys are dropped, `null` reads as absent.
fn check_decisions(v: &Value) -> Result<Vec<PlanDecision>, Issue> {
    check_array("", Some(v), 0, 50)?
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let path = i.to_string();
            let o = check_object(&path, Some(d))?;
            let field = |k: &str| o.get(k).filter(|x| !x.is_null());
            let default = match field("default") {
                None => None,
                x => Some(check_str(&join(&path, "default"), x, 1, 500)?),
            };
            let reversible = match field("reversible") {
                None => None,
                Some(Value::Bool(b)) => Some(*b),
                x => return Err(expected(&join(&path, "reversible"), "boolean", x)),
            };
            let list = |k: &str| match field(k) {
                None => Ok(Vec::new()),
                x => check_str_array(&join(&path, k), x, (0, 50), (1, 500)),
            };
            Ok(PlanDecision {
                id: check_str(&join(&path, "id"), o.get("id"), 1, 40)?,
                question: check_str(&join(&path, "question"), o.get("question"), 1, 2000)?,
                options: check_str_array(
                    &join(&path, "options"),
                    o.get("options"),
                    (1, 20),
                    (1, 500),
                )?,
                default,
                touches: list("touches")?,
                reversible,
                blocks: list("blocks")?,
            })
        })
        .collect()
}

// ---- zod-compatible checks -------------------------------------------------------------------

/// zod's name for a JSON value's type (`undefined` for a missing field).
fn type_name(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn issue(path: &str, message: String) -> Issue {
    Issue {
        path: path.to_owned(),
        message,
    }
}

fn expected(path: &str, what: &str, got: Option<&Value>) -> Issue {
    issue(
        path,
        format!(
            "Invalid input: expected {what}, received {}",
            type_name(got)
        ),
    )
}

/// A string of `min..=max` UTF-16 code units (JS string length).
pub(crate) fn check_str(
    path: &str,
    v: Option<&Value>,
    min: usize,
    max: usize,
) -> Result<String, Issue> {
    let Some(Value::String(s)) = v else {
        return Err(expected(path, "string", v));
    };
    let n = s.encode_utf16().count();
    if n < min {
        return Err(issue(
            path,
            format!("Too small: expected string to have >={min} characters"),
        ));
    }
    if n > max {
        return Err(issue(
            path,
            format!("Too big: expected string to have <={max} characters"),
        ));
    }
    Ok(s.clone())
}

/// An array of `min..=max` items; returns the items.
pub(crate) fn check_array<'v>(
    path: &str,
    v: Option<&'v Value>,
    min: usize,
    max: usize,
) -> Result<&'v [Value], Issue> {
    let Some(Value::Array(a)) = v else {
        return Err(expected(path, "array", v));
    };
    if a.len() < min {
        return Err(issue(
            path,
            format!("Too small: expected array to have >={min} items"),
        ));
    }
    if a.len() > max {
        return Err(issue(
            path,
            format!("Too big: expected array to have <={max} items"),
        ));
    }
    Ok(a)
}

pub(crate) fn check_str_array(
    path: &str,
    v: Option<&Value>,
    (min, max): (usize, usize),
    (item_min, item_max): (usize, usize),
) -> Result<Vec<String>, Issue> {
    check_array(path, v, min, max)?
        .iter()
        .enumerate()
        .map(|(i, x)| check_str(&join(path, &i.to_string()), Some(x), item_min, item_max))
        .collect()
}

fn check_enum(path: &str, v: Option<&Value>, options: &[&str]) -> Result<(), Issue> {
    match v {
        Some(Value::String(s)) if options.contains(&s.as_str()) => Ok(()),
        _ => {
            let list: Vec<String> = options.iter().map(|o| format!("\"{o}\"")).collect();
            Err(issue(
                path,
                format!("Invalid option: expected one of {}", list.join("|")),
            ))
        }
    }
}

fn check_object<'v>(path: &str, v: Option<&'v Value>) -> Result<&'v Map<String, Value>, Issue> {
    match v {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(expected(path, "object", v)),
    }
}

/// `acceptanceCriterionSchema`: unknown keys are dropped, `test` is required but nullable.
pub(crate) fn check_criterion(path: &str, v: &Value) -> Result<Criterion, Issue> {
    let o = check_object(path, Some(v))?;
    let id = check_str(&join(path, "id"), o.get("id"), 1, 40)?;
    let text = check_str(&join(path, "text"), o.get("text"), 1, 500)?;
    let test = match o.get("test") {
        Some(Value::Null) => None,
        t => Some(check_str(&join(path, "test"), t, 1, 300)?),
    };
    let manual = match o.get("manual") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        m => return Err(expected(&join(path, "manual"), "boolean", m)),
    };
    Ok(Criterion {
        id,
        text,
        test,
        manual,
    })
}

pub(crate) fn check_criteria(path: &str, v: Option<&Value>) -> Result<Vec<Criterion>, Issue> {
    check_array(path, v, 0, 12)?
        .iter()
        .enumerate()
        .map(|(i, c)| check_criterion(&join(path, &i.to_string()), c))
        .collect()
}

fn check_extra(name: &str, v: &Value, lenient: bool) -> Result<(), Issue> {
    let some = Some(v);
    match name {
        "tier" => check_enum(name, some, &["local", "cheap", "standard", "frontier"]),
        "effort" => check_enum(name, some, &["low", "medium", "high", "xhigh", "max"]),
        "skills" => check_str_array(name, some, (0, 20), (0, usize::MAX)).map(drop),
        "agent" => check_str(name, some, 0, 64).map(drop),
        "executor" => check_enum(name, some, &["claude", "codex"]),
        "subagents" => check_str_array(name, some, (0, 4), (0, usize::MAX)).map(drop),
        "designRefs" => {
            for (i, r) in check_array(name, some, 0, 20)?.iter().enumerate() {
                check_object(&join(name, &i.to_string()), Some(r))?;
            }
            Ok(())
        }
        "treatment" => {
            let o = check_object(name, some)?;
            check_str(&join(name, "factor"), o.get("factor"), 1, usize::MAX)?;
            check_str(&join(name, "arm"), o.get("arm"), 1, usize::MAX)?;
            match o.get("seed") {
                Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Ok(()),
                Some(Value::Number(_)) => Err(issue(
                    &join(name, "seed"),
                    "Invalid input: expected int, received number".into(),
                )),
                s => Err(expected(&join(name, "seed"), "number", s)),
            }
        }
        "covers" => check_str_array(name, some, (0, 50), (1, 40)).map(drop),
        "requirements" => check_requirements(name, v).map(drop),
        "constraints" => check_str_array(name, some, (0, 50), (1, 500)).map(drop),
        "interfaces" => {
            let o = check_object(name, some)?;
            only_keys(name, o, &["consumes", "produces", "spec", "needs"])?;
            for k in ["consumes", "produces"] {
                if let Some(x) = o.get(k) {
                    check_str_array(&join(name, k), Some(x), (0, 50), (1, 2000))?;
                }
            }
            if let Some(x) = o.get("needs") {
                if lenient && x.as_array().is_some_and(Vec::is_empty) {
                    // Lenient parse for `plan repair`: `normalize_interfaces` coerces `[]` -> `{}`.
                } else {
                    let p = join(name, "needs");
                    for (k, v) in check_object(&p, Some(x))? {
                        if !matches!(v.as_str(), Some("compile" | "behavior")) {
                            return Err(issue(
                                &join(&p, k),
                                "Invalid option: expected one of \"compile\"|\"behavior\"".into(),
                            ));
                        }
                    }
                }
            }
            if let Some(x) = o.get("spec") {
                check_spec(&join(name, "spec"), x)?;
            }
            Ok(())
        }
        "estimate" => {
            let o = check_object(name, some)?;
            only_keys(name, o, &["low", "mode", "high"])?;
            let mut n = [0.0; 3];
            for (i, k) in ["low", "mode", "high"].into_iter().enumerate() {
                n[i] = match o.get(k) {
                    Some(Value::Number(x)) => x.as_f64().unwrap_or(-1.0),
                    x => return Err(expected(&join(name, k), "number", x)),
                };
            }
            if n[0] < 0.0 || n[0] > n[1] || n[1] > n[2] {
                return Err(issue(
                    name,
                    "Invalid input: expected 0 <= low <= mode <= high (minutes)".into(),
                ));
            }
            Ok(())
        }
        "expand" => {
            let o = check_object(name, some)?;
            only_keys(name, o, &["mode", "reason"])?;
            check_enum(&join(name, "mode"), o.get("mode"), &["deferred"])?;
            check_str(&join(name, "reason"), o.get("reason"), 1, 500).map(drop)
        }
        _ => unreachable!("not an extra field: {name}"),
    }
}

/// zod's strict-object refusal of keys outside `known`.
/// `interfaces.spec`: up to 50 entries `{kind, name, at?, sig?, fields?, implementer?}`.
fn check_spec(path: &str, v: &Value) -> Result<(), Issue> {
    let Value::Array(items) = v else {
        return Err(expected(path, "array", Some(v)));
    };
    if items.len() > 50 {
        return Err(issue(
            path,
            "Too big: expected array to have <=50 items".into(),
        ));
    }
    for (i, item) in items.iter().enumerate() {
        let p = join(path, &i.to_string());
        let o = check_object(&p, Some(item))?;
        only_keys(
            &p,
            o,
            &["kind", "name", "at", "sig", "fields", "implementer"],
        )?;
        match o.get("kind").and_then(Value::as_str) {
            Some("fn" | "type" | "trait" | "cliCommand" | "httpRoute") => {}
            Some(_) => {
                return Err(issue(
                    &join(&p, "kind"),
                    "Invalid option: expected one of \"fn\"|\"type\"|\"trait\"|\"cliCommand\"|\"httpRoute\""
                        .into(),
                ));
            }
            None => return Err(expected(&join(&p, "kind"), "string", o.get("kind"))),
        }
        check_str(&join(&p, "name"), o.get("name"), 1, 500)?;
        for k in ["at", "sig", "implementer"] {
            if let Some(x) = o.get(k) {
                check_str(&join(&p, k), Some(x), 1, 2000)?;
            }
        }
        if let Some(f) = o.get("fields") {
            let fp = join(&p, "fields");
            let Value::Array(fs) = f else {
                return Err(expected(&fp, "array", Some(f)));
            };
            for (j, field) in fs.iter().enumerate() {
                let q = join(&fp, &j.to_string());
                let fo = check_object(&q, Some(field))?;
                only_keys(&q, fo, &["name", "ty"])?;
                check_str(&join(&q, "name"), fo.get("name"), 1, 500)?;
                check_str(&join(&q, "ty"), fo.get("ty"), 1, 2000)?;
            }
        }
    }
    Ok(())
}

fn only_keys(path: &str, o: &Map<String, Value>, known: &[&str]) -> Result<(), Issue> {
    let unknown: Vec<String> = o
        .keys()
        .filter(|k| !known.contains(&k.as_str()))
        .map(|k| format!("\"{k}\""))
        .collect();
    match unknown.len() {
        0 => Ok(()),
        1 => Err(issue(path, format!("Unrecognized key: {}", unknown[0]))),
        _ => Err(issue(
            path,
            format!("Unrecognized keys: {}", unknown.join(", ")),
        )),
    }
}

/// Validate one planned task given as JSON, reporting the first issue as zod would: fields in
/// schema order, then unknown keys.
pub fn parse_planned_task(v: &Value) -> Result<PlannedTask, Issue> {
    parse_planned_task_with(v, 1)
}

fn parse_planned_task_with(v: &Value, min_workflow: usize) -> Result<PlannedTask, Issue> {
    let o = check_object("", Some(v))?;
    let key = check_str("key", o.get("key"), 1, 150)?;
    let title = check_str("title", o.get("title"), 1, 200)?;
    let acceptance = check_str("acceptance", o.get("acceptance"), 1, 2000)?;
    let write_scope = check_str_array("writeScope", o.get("writeScope"), (1, 50), (1, 500))?;
    let depends_on_keys =
        check_str_array("dependsOnKeys", o.get("dependsOnKeys"), (0, 32), (1, 150))?;
    let workflow_id = match o.get("workflowId") {
        None if min_workflow == 0 => String::new(),
        v => check_str("workflowId", v, min_workflow, 64)?,
    };
    let mut extra = Map::new();
    let mut criteria = None;
    // Schema order: tier, effort, skills, criteria, designRefs, agent, subagents, treatment;
    // then the planner's fields, which the TS schema lacks.
    for name in [
        "tier",
        "effort",
        "skills",
        "criteria",
        "designRefs",
        "agent",
        "subagents",
        "treatment",
        "covers",
        "interfaces",
        "estimate",
        "expand",
        "executor",
        "requirements",
        "constraints",
    ] {
        let Some(x) = o.get(name) else { continue };
        if name == "criteria" {
            criteria = Some(check_criteria(name, Some(x))?);
        } else {
            check_extra(name, x, min_workflow == 0)?;
            extra.insert(name.to_owned(), x.clone());
        }
    }
    let known = [
        "key",
        "title",
        "acceptance",
        "writeScope",
        "dependsOnKeys",
        "workflowId",
        "criteria",
    ];
    let unknown: Vec<String> = o
        .keys()
        .filter(|k| !known.contains(&k.as_str()) && !EXTRA_FIELDS.contains(&k.as_str()))
        .map(|k| format!("\"{k}\""))
        .collect();
    match unknown.len() {
        0 => {}
        1 => return Err(issue("", format!("Unrecognized key: {}", unknown[0]))),
        _ => {
            return Err(issue(
                "",
                format!("Unrecognized keys: {}", unknown.join(", ")),
            ));
        }
    }
    Ok(PlannedTask {
        key,
        title,
        acceptance,
        write_scope,
        depends_on_keys,
        workflow_id,
        criteria,
        extra,
    })
}

// ---- plan check ------------------------------------------------------------------------------

/// The message TS gives every refused write scope.
pub const BAD_SCOPE_MESSAGE: &str = "write scope must be non-empty repo-relative paths";

/// A write scope: `\` normalised to `/`, repo-relative, deduplicated, valid globs.
pub fn check_scope(paths: &[String], fold_case: bool) -> Result<(Vec<String>, Scope), String> {
    if paths.is_empty() {
        return Err(BAD_SCOPE_MESSAGE.into());
    }
    let mut out: Vec<String> = Vec::with_capacity(paths.len());
    for p in paths {
        let raw = p.replace('\\', "/");
        let norm = to_repo_path(&raw).map_err(|_| BAD_SCOPE_MESSAGE.to_owned())?;
        let norm = keep_anchored(&raw, norm.as_str());
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    let scope = Scope::parse(&out, fold_case).map_err(|_| BAD_SCOPE_MESSAGE.to_owned())?;
    Ok((out, scope))
}

/// The stored form of one scope entry. A glob with a slash is anchored (`./pyproject.toml`,
/// `docs/`), but its normal form may have none, and a slash-less glob read back is a
/// basename anywhere (spec §9.2). Such an entry keeps a `./` so it stays anchored.
fn keep_anchored(raw: &str, norm: &str) -> String {
    let (repo, rest) = split_repo(norm);
    if !split_repo(raw).1.contains('/') || rest.contains('/') {
        return norm.to_owned();
    }
    match repo {
        Some(r) => format!("{r}:./{rest}"),
        None => format!("./{rest}"),
    }
}

struct Node<'a> {
    key: &'a str,
    deps: &'a [String],
    scope: Scope,
}

/// The `checkPlanned` rules for one task (its batch is `all_keys`); returns its scope.
fn check_one(
    t: &PlannedTask,
    all_keys: &[&str],
    fold_case: bool,
) -> Result<Scope, (ProblemCode, String)> {
    if t.key.is_empty() {
        // TS reports an empty key as a generic INVALID, which the plan check calls BAD_SCOPE.
        return Err((ProblemCode::BadScope, "duplicate task key ".into()));
    }
    if t.title.trim().is_empty() {
        return Err((
            ProblemCode::MissingTitle,
            format!("task {} needs a title", t.key),
        ));
    }
    for k in &t.depends_on_keys {
        if *k == t.key || !all_keys.contains(&k.as_str()) {
            return Err((
                ProblemCode::UnknownDep,
                format!("unknown dependency {k} of {}", t.key),
            ));
        }
    }
    // A read-only audit leases nothing, so it never conflicts.
    if (t.workflow_id == "audit" || t.workflow_id == "audit_plan") && t.write_scope.is_empty() {
        return Ok(Scope::parse::<&str>(&[], fold_case).expect("an empty scope parses"));
    }
    check_scope(&t.write_scope, fold_case)
        .map(|(_, scope)| scope)
        .map_err(|m| (ProblemCode::BadScope, m))
}

/// The first dependency cycle as `[a, b, ..., a]`. Edges to keys outside `nodes` are ignored.
fn find_cycle(nodes: &[Node<'_>]) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Visiting,
        Done,
    }
    fn visit(
        i: usize,
        nodes: &[Node<'_>],
        marks: &mut [Mark],
        stack: &mut Vec<usize>,
    ) -> Option<Vec<String>> {
        match marks[i] {
            Mark::Done => return None,
            Mark::Visiting => {
                let from = stack
                    .iter()
                    .position(|&s| s == i)
                    .expect("a visiting node is on the stack");
                let mut cycle: Vec<String> = stack[from..]
                    .iter()
                    .map(|&s| nodes[s].key.to_owned())
                    .collect();
                cycle.push(nodes[i].key.to_owned());
                return Some(cycle);
            }
            Mark::New => {}
        }
        marks[i] = Mark::Visiting;
        stack.push(i);
        let deps = nodes[i]
            .deps
            .iter()
            .filter_map(|d| nodes.iter().position(|n| n.key == d));
        for j in deps {
            if let Some(c) = visit(j, nodes, marks, stack) {
                return Some(c);
            }
        }
        stack.pop();
        marks[i] = Mark::Done;
        None
    }
    let mut marks = vec![Mark::New; nodes.len()];
    let mut stack = Vec::new();
    (0..nodes.len()).find_map(|i| visit(i, nodes, &mut marks, &mut stack))
}

/// Keys reachable from node `i` through dependencies, excluding itself.
fn ancestors<'a>(i: usize, nodes: &[Node<'a>]) -> Vec<&'a str> {
    let mut seen: Vec<&str> = Vec::new();
    let mut stack: Vec<&str> = nodes[i].deps.iter().map(String::as_str).collect();
    while let Some(k) = stack.pop() {
        if seen.contains(&k) {
            continue;
        }
        seen.push(k);
        if let Some(n) = nodes.iter().find(|n| n.key == k) {
            stack.extend(n.deps.iter().map(String::as_str));
        }
    }
    seen
}

/// One task for [`plan_waves`]. `scope: None` is a scope that did not parse: it counts as
/// overlapping everything (overlap may give false positives, never false negatives).
#[derive(Debug, Clone, Copy)]
pub struct WaveNode<'a> {
    /// The name the waves list (a plan key).
    pub id: &'a str,
    /// Ids this node waits for; ids that are not nodes are ignored.
    pub deps: &'a [String],
    pub scope: Option<&'a Scope>,
}

/// Greedy in input order (TS `planWaves`): a node joins the current wave when its known
/// dependencies are placed and it overlaps nobody already in the wave. On a cycle the nodes
/// left unplaced are dropped rather than looping.
pub fn plan_waves(nodes: &[WaveNode<'_>]) -> Vec<Vec<String>> {
    let overlap = |a: &WaveNode<'_>, b: &WaveNode<'_>| match (a.scope, b.scope) {
        (Some(x), Some(y)) => overlaps(x, y),
        _ => true,
    };
    let mut placed: Vec<&str> = Vec::new();
    let mut remaining: Vec<usize> = (0..nodes.len()).collect();
    let mut waves = Vec::new();
    while !remaining.is_empty() {
        let mut wave: Vec<usize> = Vec::new();
        for &i in &remaining {
            let n = &nodes[i];
            let ready = n
                .deps
                .iter()
                .all(|d| placed.contains(&d.as_str()) || !nodes.iter().any(|m| m.id == d));
            if ready && !wave.iter().any(|&w| overlap(&nodes[w], n)) {
                wave.push(i);
            }
        }
        // Unreachable without a cycle, but an empty wave would loop forever.
        if wave.is_empty() {
            break;
        }
        remaining.retain(|i| !wave.contains(i));
        placed.extend(wave.iter().map(|&i| nodes[i].id));
        waves.push(wave.iter().map(|&i| nodes[i].id.to_owned()).collect());
    }
    waves
}

/// Dry-run validation of a plan: the checks `board create` runs plus cycles, unordered scope
/// conflicts and waves. Every task's problem is reported, not just the first task's.
pub fn check_plan(tasks: &[PlannedTask], fold_case: bool) -> PlanReport {
    let mut problems = Vec::new();
    let all_keys: Vec<&str> = tasks.iter().map(|t| t.key.as_str()).collect();
    let mut seen: Vec<&str> = Vec::new();
    let mut nodes: Vec<Node<'_>> = Vec::new();
    for t in tasks {
        if seen.contains(&t.key.as_str()) {
            problems.push(Problem {
                code: ProblemCode::DuplicateKey,
                message: format!("duplicate task key {}", t.key),
                keys: vec![t.key.clone()],
            });
            continue;
        }
        seen.push(&t.key);
        match check_one(t, &all_keys, fold_case) {
            Ok(scope) => nodes.push(Node {
                key: &t.key,
                deps: &t.depends_on_keys,
                scope,
            }),
            Err((code, message)) => problems.push(Problem {
                code,
                message,
                keys: vec![t.key.clone()],
            }),
        }
    }

    // Graph checks run over the tasks that passed; edges to dropped keys are ignored.
    let cycle = find_cycle(&nodes);
    if let Some(c) = &cycle {
        let mut keys: Vec<String> = Vec::new();
        for k in c {
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        problems.push(Problem {
            code: ProblemCode::Cycle,
            message: format!("dependency cycle: {}", c.join(" -> ")),
            keys,
        });
    }
    for i in 0..nodes.len() {
        for j in i + 1..nodes.len() {
            if !overlaps(&nodes[i].scope, &nodes[j].scope)
                || ancestors(i, &nodes).contains(&nodes[j].key)
                || ancestors(j, &nodes).contains(&nodes[i].key)
            {
                continue;
            }
            let (a, b) = (nodes[i].key, nodes[j].key);
            problems.push(Problem {
                code: ProblemCode::ScopeConflict,
                message: format!(
                    "\"{a}\" and \"{b}\" have overlapping write scopes and no dependency path: add a dependency or split their scopes"
                ),
                keys: vec![a.to_owned(), b.to_owned()],
            });
        }
    }
    PlanReport {
        ok: problems
            .iter()
            .all(|p| p.code == ProblemCode::ScopeConflict),
        problems,
        waves: if cycle.is_some() {
            None
        } else {
            let wave_nodes: Vec<WaveNode<'_>> = nodes
                .iter()
                .map(|n| WaveNode {
                    id: n.key,
                    deps: n.deps,
                    scope: Some(&n.scope),
                })
                .collect();
            Some(plan_waves(&wave_nodes))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stored_scope_keeps_anchoring() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        let (stored, _) = check_scope(
            &s(&[
                "./pyproject.toml",
                "docs/",
                "api:./Cargo.toml",
                "./src/a.ts",
                "*.md",
            ]),
            false,
        )
        .unwrap();
        assert_eq!(
            stored,
            s(&[
                "./pyproject.toml",
                "./docs",
                "api:./Cargo.toml",
                "src/a.ts",
                "*.md"
            ])
        );
        // The stored form is what the gate and the conflict check parse later.
        let root = Scope::parse(&stored[..1], false).unwrap();
        let core = Scope::parse(&["packages/dsl-core/**"], false).unwrap();
        assert!(
            !overlaps(&root, &core),
            "a root ./ file is not a basename anywhere"
        );
        assert!(overlaps(
            &Scope::parse(&["pyproject.toml"], false).unwrap(),
            &core
        ));
    }

    fn base() -> Value {
        json!({
            "key": "a", "title": "A", "acceptance": "done",
            "writeScope": ["src/a.ts"], "dependsOnKeys": [], "workflowId": "implement"
        })
    }

    fn with(field: &str, v: Value) -> Value {
        let mut t = base();
        t[field] = v;
        t
    }

    fn task(key: &str, scope: &[&str], deps: &[&str]) -> PlannedTask {
        PlannedTask {
            key: key.into(),
            title: format!("Task {key}"),
            acceptance: "it works".into(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on_keys: deps.iter().map(|s| s.to_string()).collect(),
            workflow_id: "w1".into(),
            criteria: None,
            extra: Map::new(),
        }
    }

    fn s(n: usize) -> String {
        "a".repeat(n)
    }

    fn strs(n: usize) -> Value {
        Value::Array((0..n).map(|i| json!(format!("k{i}"))).collect())
    }

    fn crit(id: usize, text: usize, test: usize) -> Value {
        json!({"id": s(id), "text": s(text), "test": s(test)})
    }

    fn crits(n: usize) -> Value {
        Value::Array((0..n).map(|_| crit(1, 1, 1)).collect())
    }

    /// The first issue for one task, or None when it parses.
    fn issue(t: Value) -> Option<String> {
        parse_planned_task(&t).err().map(|i| i.to_string())
    }

    #[test]
    fn limits_table() {
        let too_big_s =
            |p: &str, n: usize| format!("{p} Too big: expected string to have <={n} characters");
        let too_small_s =
            |p: &str| format!("{p} Too small: expected string to have >=1 characters");
        let too_big_a =
            |p: &str, n: usize| format!("{p} Too big: expected array to have <={n} items");
        let cases: Vec<(&str, Value, Option<String>)> = vec![
            ("key 150", with("key", json!(s(150))), None),
            ("key 151", with("key", json!(s(151))), Some(too_big_s("key", 150))),
            ("key 0", with("key", json!("")), Some(too_small_s("key"))),
            ("title 200", with("title", json!(s(200))), None),
            ("title 201", with("title", json!(s(201))), Some(too_big_s("title", 200))),
            ("title 0", with("title", json!("")), Some(too_small_s("title"))),
            ("acceptance 2000", with("acceptance", json!(s(2000))), None),
            ("acceptance 2001", with("acceptance", json!(s(2001))), Some(too_big_s("acceptance", 2000))),
            ("acceptance 0", with("acceptance", json!("")), Some(too_small_s("acceptance"))),
            ("writeScope 50", with("writeScope", strs(50)), None),
            ("writeScope 51", with("writeScope", strs(51)), Some(too_big_a("writeScope", 50))),
            (
                "writeScope 0",
                with("writeScope", json!([])),
                Some("writeScope Too small: expected array to have >=1 items".into()),
            ),
            ("writeScope item 500", with("writeScope", json!([s(500)])), None),
            ("writeScope item 501", with("writeScope", json!([s(501)])), Some(too_big_s("writeScope.0", 500))),
            ("writeScope item 0", with("writeScope", json!(["a", ""])), Some(too_small_s("writeScope.1"))),
            ("dependsOnKeys 32", with("dependsOnKeys", strs(32)), None),
            ("dependsOnKeys 33", with("dependsOnKeys", strs(33)), Some(too_big_a("dependsOnKeys", 32))),
            ("dependsOnKeys item 150", with("dependsOnKeys", json!([s(150)])), None),
            ("dependsOnKeys item 151", with("dependsOnKeys", json!([s(151)])), Some(too_big_s("dependsOnKeys.0", 150))),
            ("workflowId 64", with("workflowId", json!(s(64))), None),
            ("workflowId 65", with("workflowId", json!(s(65))), Some(too_big_s("workflowId", 64))),
            ("workflowId 0", with("workflowId", json!("")), Some(too_small_s("workflowId"))),
            ("criteria 12", with("criteria", crits(12)), None),
            ("criteria 13", with("criteria", crits(13)), Some(too_big_a("criteria", 12))),
            ("criteria id 40", with("criteria", json!([crit(40, 1, 1)])), None),
            ("criteria id 41", with("criteria", json!([crit(41, 1, 1)])), Some(too_big_s("criteria.0.id", 40))),
            ("criteria text 500", with("criteria", json!([crit(1, 500, 1)])), None),
            ("criteria text 501", with("criteria", json!([crit(1, 501, 1)])), Some(too_big_s("criteria.0.text", 500))),
            ("criteria test 300", with("criteria", json!([crit(1, 1, 300)])), None),
            ("criteria test 301", with("criteria", json!([crit(1, 1, 301)])), Some(too_big_s("criteria.0.test", 300))),
            ("criteria test null", with("criteria", json!([{"id": "c", "text": "t", "test": null}])), None),
            (
                "missing acceptance",
                {
                    let mut t = base();
                    t.as_object_mut().unwrap().remove("acceptance");
                    t
                },
                Some("acceptance Invalid input: expected string, received undefined".into()),
            ),
            ("wrong type", with("title", json!(3)), Some("title Invalid input: expected string, received number".into())),
            ("unknown field", with("bogus", json!(1)), Some("Unrecognized key: \"bogus\"".into())),
            (
                "bad tier",
                with("tier", json!("huge")),
                Some("tier Invalid option: expected one of \"local\"|\"cheap\"|\"standard\"|\"frontier\"".into()),
            ),
        ];
        for (name, t, want) in cases {
            assert_eq!(issue(t), want, "case {name}");
        }
        // UTF-16 length, as JS counts: 100 astral chars are 200 code units.
        assert_eq!(issue(with("title", json!("\u{1F600}".repeat(100)))), None);
        assert!(
            issue(with(
                "title",
                json!(format!("{}a", "\u{1F600}".repeat(100)))
            ))
            .is_some()
        );

        let plan = |n: usize| {
            let tasks: Vec<Value> = (0..n)
                .map(|i| with("key", json!(format!("t{i}"))))
                .collect();
            serde_json::to_string(&tasks).unwrap()
        };
        assert_eq!(parse_plan_file(&plan(32)).unwrap().tasks.len(), 32);
        assert_eq!(parse_plan_file(&plan(33)), Err(PlanError::TaskCount));
        assert_eq!(parse_plan_file(&plan(0)), Err(PlanError::TaskCount));
    }

    fn codes(r: &PlanReport) -> Vec<ProblemCode> {
        r.problems.iter().map(|p| p.code).collect()
    }

    #[test]
    fn codes_table() {
        use ProblemCode::*;
        let mut blank = task("a", &["src/a/**"], &[]);
        blank.title = "  ".into();
        let cases: Vec<(&str, Vec<PlannedTask>, Vec<ProblemCode>, &str)> = vec![
            (
                "duplicate",
                vec![task("a", &["src/a/**"], &[]), task("a", &["src/b/**"], &[])],
                vec![DuplicateKey],
                "duplicate task key a",
            ),
            (
                "missing title",
                vec![blank],
                vec![MissingTitle],
                "task a needs a title",
            ),
            (
                "unknown dep",
                vec![task("a", &["src/a/**"], &["ghost"])],
                vec![UnknownDep],
                "unknown dependency ghost of a",
            ),
            (
                "self dep",
                vec![task("a", &["src/a/**"], &["a"])],
                vec![UnknownDep],
                "unknown dependency a of a",
            ),
            (
                "bad scope",
                vec![task("b", &["../escape"], &[])],
                vec![BadScope],
                "write scope must be non-empty repo-relative paths",
            ),
            (
                "bad glob",
                vec![task("b", &["src/{a"], &[])],
                vec![BadScope],
                "write scope must be non-empty repo-relative paths",
            ),
            (
                "cycle",
                vec![
                    task("a", &["src/a/**"], &["b"]),
                    task("b", &["src/b/**"], &["a"]),
                ],
                vec![Cycle],
                "dependency cycle: a -> b -> a",
            ),
            (
                "scope conflict",
                vec![
                    task("a", &["src/a/**"], &[]),
                    task("b", &["src/a/x.ts"], &[]),
                ],
                vec![ScopeConflict],
                "\"a\" and \"b\" have overlapping write scopes and no dependency path: add a dependency or split their scopes",
            ),
        ];
        for (name, tasks, want, msg) in cases {
            let r = check_plan(&tasks, false);
            assert_eq!(codes(&r), want, "case {name}");
            assert_eq!(r.problems[0].message, msg, "case {name}");
            assert_eq!(r.ok, want == [ScopeConflict], "case {name}");
        }
        // An audit leases nothing: an empty scope is fine for it, not for others.
        let mut audit = task("a", &[], &[]);
        audit.workflow_id = "audit".into();
        assert!(check_plan(&[audit], false).problems.is_empty());
        assert_eq!(
            codes(&check_plan(&[task("a", &[], &[])], false)),
            [BadScope]
        );
    }

    #[test]
    fn cycle_message_format() {
        let r = check_plan(
            &[
                task("a", &["src/a/**"], &["b"]),
                task("b", &["src/b/**"], &["c"]),
                task("c", &["src/c/**"], &["a"]),
            ],
            false,
        );
        assert_eq!(r.problems.len(), 1);
        assert_eq!(r.problems[0].message, "dependency cycle: a -> b -> c -> a");
        assert_eq!(r.problems[0].keys, ["a", "b", "c"]);
        assert_eq!(r.waves, None);
        assert!(!r.ok);
        assert_eq!(serde_json::to_value(&r).unwrap()["waves"], json!([]));
    }

    #[test]
    fn ok_with_only_scope_conflicts() {
        let r = check_plan(
            &[task("a", &["src/a/**"], &[]), task("b", &["src/a/**"], &[])],
            false,
        );
        assert_eq!(codes(&r), [ProblemCode::ScopeConflict]);
        assert_eq!(r.problems[0].keys, ["a", "b"]);
        assert!(r.ok);
        // A dependency path orders them, so the conflict goes away.
        let r = check_plan(
            &[
                task("a", &["src/a/**"], &[]),
                task("b", &["src/a/**"], &["a"]),
            ],
            false,
        );
        assert!(r.problems.is_empty());
        assert_eq!(r.waves, Some(vec![vec!["a".into()], vec!["b".into()]]));
        // Any other problem makes it not ok.
        let r = check_plan(
            &[
                task("a", &["src/a/**"], &[]),
                task("b", &["src/a/**"], &[]),
                task("c", &["src/c"], &["x"]),
            ],
            false,
        );
        assert!(!r.ok);
    }

    #[test]
    fn waves_greedy_input_order() {
        let w = |tasks: &[PlannedTask]| check_plan(tasks, false).waves.unwrap();
        assert_eq!(
            w(&[
                task("a", &["src/a/**"], &[]),
                task("b", &["src/b/**"], &[]),
                task("c", &["src/c/**"], &["a"])
            ]),
            [vec!["a", "b"], vec!["c"]]
        );
        // Conflicting tasks never share a wave; the earlier one in input order goes first.
        assert_eq!(
            w(&[
                task("b", &["src/x.ts"], &[]),
                task("a", &["src/x.ts"], &[]),
                task("c", &["src/c.ts"], &[])
            ]),
            [vec!["b", "c"], vec!["a"]]
        );
        // Backslashes and case: normalised before the graph sees them.
        assert_eq!(
            w(&[
                task("a", &["src\\a\\**"], &[]),
                task("b", &["src/a/b.ts"], &[])
            ])
            .len(),
            2
        );
        let folded = check_plan(
            &[task("a", &["SRC/a.ts"], &[]), task("b", &["src/a.ts"], &[])],
            true,
        );
        assert_eq!(folded.waves.unwrap().len(), 2);
        let exact = check_plan(
            &[task("a", &["SRC/a.ts"], &[]), task("b", &["src/a.ts"], &[])],
            false,
        );
        assert_eq!(exact.waves.unwrap().len(), 1);
        // A dropped task's edges are ignored; the rest still get waves.
        let r = check_plan(
            &[
                task("a", &["src/a"], &["ghost"]),
                task("b", &["src/b"], &["a"]),
            ],
            false,
        );
        assert_eq!(r.waves.unwrap(), [vec!["b"]]);
    }

    #[test]
    fn extra_fields_round_trip() {
        let mut t = base();
        let o = t.as_object_mut().unwrap();
        o.insert("tier".into(), json!("cheap"));
        o.insert("effort".into(), json!("high"));
        o.insert("skills".into(), json!(["tdd"]));
        o.insert(
            "designRefs".into(),
            json!([{"designId": "d", "versionId": "v", "kind": "node", "elementId": "e", "label": "L", "routes": [], "files": []}]),
        );
        o.insert("agent".into(), json!("impl"));
        o.insert("subagents".into(), json!(["a", "b"]));
        o.insert(
            "treatment".into(),
            json!({"factor": "f", "arm": "x", "seed": 7}),
        );
        o.insert(
            "criteria".into(),
            json!([{"id": "c1", "text": "works", "test": null, "manual": true}]),
        );
        let p = parse_planned_task(&t).unwrap();
        assert_eq!(p.extra.len(), 7);
        assert_eq!(serde_json::to_value(&p).unwrap(), t);
        let file = parse_plan_file(&serde_json::to_string(&json!({"tasks": [t.clone()]})).unwrap())
            .unwrap();
        assert_eq!(serde_json::to_value(&file.tasks[0]).unwrap(), t);
    }

    fn planner_task() -> Value {
        let mut t = base();
        let o = t.as_object_mut().unwrap();
        o.insert("covers".into(), json!(["R1", "R2"]));
        o.insert(
            "interfaces".into(),
            json!({"consumes": ["fn a() -> u32"], "produces": ["pub struct B"]}),
        );
        o.insert(
            "estimate".into(),
            json!({"low": 10, "mode": 20.5, "high": 60}),
        );
        o.insert(
            "expand".into(),
            json!({"mode": "deferred", "reason": "too big to plan now"}),
        );
        t
    }

    #[test]
    fn tasks_carry_the_rules_their_plan_gives_them() {
        let mut bare = base();
        bare["key"] = json!("bare");
        bare["writeScope"] = json!(["bare.rs"]);
        let text = json!({
            "tasks": [planner_task(), bare],
            "requirements": [
                {"id": "R1", "text": "Split only after a lower-case letter."},
                {"id": "R9", "text": "Nobody covers this."},
            ],
            "constraints": ["No new crates.", "review: check the error paths"],
        })
        .to_string();
        let mut file = parse_plan_file(&text).unwrap();
        file.tasks = file.tasks_with_rules();
        let rule = Requirement {
            id: "R1".into(),
            text: "Split only after a lower-case letter.".into(),
        };
        // R2 has no text in the plan; `review:` entries are for the reviewer.
        assert_eq!(file.tasks[0].requirements(), std::slice::from_ref(&rule));
        assert_eq!(file.tasks[0].constraints(), ["No new crates."]);
        assert!(file.tasks[1].requirements().is_empty());
        assert_eq!(file.tasks[1].constraints(), ["No new crates."]);
        // It still parses, and rules a task already carries are kept.
        let again = serde_json::to_string(&file).unwrap();
        let mut again = parse_plan_file(&again).unwrap();
        assert_eq!(again.tasks, file.tasks);
        again.requirements.as_mut().unwrap()[0].text = "Another plan's R1.".into();
        assert_eq!(again.tasks_with_rules()[0].requirements(), [rule]);
    }

    #[test]
    fn planner_fields_parse_and_round_trip() {
        let t = planner_task();
        let p = parse_planned_task(&t).unwrap();
        assert_eq!(p.extra.len(), 4);
        assert_eq!(serde_json::to_value(&p).unwrap(), t);
        assert_eq!(p.covers(), ["R1", "R2"]);
        assert_eq!(
            p.interfaces(),
            (
                vec!["fn a() -> u32".to_owned()],
                vec!["pub struct B".to_owned()]
            )
        );
        assert_eq!(
            p.estimate(),
            Some(crate::sim::Estimate {
                low: 10.0,
                mode: 20.5,
                high: 60.0
            })
        );
        assert!(p.deferred());

        let file = json!({
            "request": "r",
            "tasks": [t],
            "requirements": [{"id": "R1", "text": "WHEN x THE SYSTEM SHALL y"}],
            "constraints": ["no new crates"],
            "decisions": [{"id": "D1", "question": "which?", "options": ["a", "b"],
                           "default": "a", "touches": ["crates/x/src/api.rs"],
                           "reversible": false, "blocks": ["k"]}]
        });
        let parsed = parse_plan_file(&file.to_string()).unwrap();
        assert_eq!(
            parsed.requirements.as_deref(),
            Some(
                &[Requirement {
                    id: "R1".into(),
                    text: "WHEN x THE SYSTEM SHALL y".into()
                }][..]
            )
        );
        assert_eq!(
            parsed.constraints.as_deref(),
            Some(&["no new crates".to_owned()][..])
        );
        let d = &parsed.decisions.as_ref().unwrap()[0];
        assert_eq!(d.default.as_deref(), Some("a"));
        assert_eq!(d.reversible, Some(false));
        assert_eq!(d.blocks, ["k"]);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), file);
        // A decision with only the required fields serializes without the optional ones.
        let min = json!({"tasks": [base()], "decisions": [{"id": "D2", "question": "q",
                         "options": ["x"], "default": null}]});
        let parsed = parse_plan_file(&min.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["decisions"],
            json!([{"id": "D2", "question": "q", "options": ["x"]}])
        );
    }

    #[test]
    fn old_plans_are_unchanged() {
        let t = base();
        let p = parse_planned_task(&t).unwrap();
        assert!(p.covers().is_empty());
        assert_eq!(p.estimate(), None);
        assert_eq!(p.interfaces(), (vec![], vec![]));
        assert!(!p.deferred());
        let file = json!({"request": "r", "verify": ["cargo test"], "tasks": [t]});
        let parsed = parse_plan_file(&file.to_string()).unwrap();
        assert_eq!(parsed.requirements, None);
        assert_eq!(parsed.constraints, None);
        assert_eq!(parsed.decisions, None);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), file);
        let bare = json!([base()]);
        let parsed = parse_plan_file(&bare.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            json!({"tasks": [base()]})
        );
    }

    #[test]
    fn missing_workflow_id_repairs_to_default_and_stays_refused_strictly() {
        let mut t = base();
        t.as_object_mut().unwrap().remove("workflowId");
        let text = json!([t]).to_string();
        assert_eq!(
            parse_plan_file(&text).unwrap_err().to_string(),
            "task 1 is invalid: workflowId Invalid input: expected string, received undefined"
        );
        let mut plan = parse_plan_file_lenient(&text).unwrap();
        crate::repair::repair(&mut plan, false);
        assert_eq!(plan.tasks[0].workflow_id, "default");
        // Only an absent field is defaulted; a wrong type is still refused.
        let null = json!([with("workflowId", Value::Null)]).to_string();
        assert!(parse_plan_file_lenient(&null).is_err());
    }

    #[test]
    fn planner_fields_are_checked() {
        let bad = |field: &str, v: Value| issue(with(field, v)).unwrap();
        assert_eq!(
            bad("covers", json!("R1")),
            "covers Invalid input: expected array, received string"
        );
        assert_eq!(
            bad("interfaces", json!({"consume": []})),
            "interfaces Unrecognized key: \"consume\""
        );
        assert_eq!(
            bad("interfaces", json!({"produces": [1]})),
            "interfaces.produces.0 Invalid input: expected string, received number"
        );
        assert_eq!(
            bad("estimate", json!({"low": 1, "mode": "2", "high": 3})),
            "estimate.mode Invalid input: expected number, received string"
        );
        assert_eq!(
            bad("estimate", json!({"low": 5, "mode": 2, "high": 3})),
            "estimate Invalid input: expected 0 <= low <= mode <= high (minutes)"
        );
        assert_eq!(
            bad("expand", json!({"mode": "now", "reason": "r"})),
            "expand.mode Invalid option: expected one of \"deferred\""
        );
        let file = |extra: Value| {
            let mut f = json!({"tasks": [base()]});
            f.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse_plan_file(&f.to_string()).map_err(|e| e.to_string())
        };
        assert_eq!(
            file(json!({"requirements": [{"id": "R1"}]})).unwrap_err(),
            "\"requirements\" is invalid: 0.text Invalid input: expected string, received undefined"
        );
        assert_eq!(
            file(json!({"constraints": "none"})).unwrap_err(),
            "\"constraints\" is invalid: Invalid input: expected array, received string"
        );
        assert_eq!(
            file(json!({"decisions": [{"id": "D1", "question": "q", "options": []}]})).unwrap_err(),
            "\"decisions\" is invalid: 0.options Too small: expected array to have >=1 items"
        );
        assert_eq!(
            file(
                json!({"decisions": [{"id": "D1", "question": "q", "options": ["a"],
                         "reversible": "no"}]})
            )
            .unwrap_err(),
            "\"decisions\" is invalid: 0.reversible Invalid input: expected boolean, received string"
        );
    }
}

#[cfg(test)]
mod wave_tests {
    use super::*;

    #[test]
    fn plan_waves_unparsed_scope_overlaps_everything() {
        let a = Scope::parse(&["src/a/**"], false).unwrap();
        let b = Scope::parse(&["src/b/**"], false).unwrap();
        let none: [String; 0] = [];
        let deps_a = ["a".to_string(), "t_gone".to_string()];
        let nodes = [
            WaveNode {
                id: "a",
                deps: &none,
                scope: Some(&a),
            },
            WaveNode {
                id: "b",
                deps: &none,
                scope: Some(&b),
            },
            WaveNode {
                id: "c",
                deps: &deps_a,
                scope: Some(&b),
            },
            WaveNode {
                id: "x",
                deps: &none,
                scope: None,
            },
        ];
        assert_eq!(
            plan_waves(&nodes),
            vec![vec!["a", "b"], vec!["c"], vec!["x"]]
                .into_iter()
                .map(|w| w.into_iter().map(String::from).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        );
    }
}

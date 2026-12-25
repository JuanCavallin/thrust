//! Which two waiting tasks of a running board become one (`merge.foldReady`): both are ready, their
//! write scopes are mostly the same files, and one session can still do the work of both. Run
//! apart, such a pair ends in a merge conflict and a third task that resolves it.

use serde_json::Value;

use crate::edit::TaskView;
use crate::plan::PlannedTask;
use crate::repair::{MAX_DEPS, absorb};
use crate::state::TaskStatus;

/// The most a folded task may hold.
pub const MAX_CRITERIA: usize = 4;
pub const MAX_SCOPE: usize = 8;
/// The most likely minutes of the two tasks' estimates together.
pub const MAX_MINUTES: f64 = 40.0;
/// Folds of one board, ever.
pub const PER_BOARD: usize = 5;

/// Lists that two tasks may disagree on: the folded task gets both.
const JOINED_LISTS: [&str; 4] = ["skills", "designRefs", "requirements", "constraints"];
/// Fields [`absorb`] combines.
const ABSORBED: [&str; 3] = ["covers", "interfaces", "estimate"];

/// `folded` goes into `into` (both task ids).
#[derive(Debug, Clone, PartialEq)]
pub struct Fold {
    pub into: String,
    pub folded: String,
    /// What `into` becomes. Its `depends_on_keys` holds task ids.
    pub plan: PlannedTask,
}

/// The first pair, in board order, that can be folded. `open` says whether nobody has worked on a
/// task and nothing else (a fix, a checkup, an earlier fold) ties it to its present form.
pub fn pick(tasks: &[TaskView], fold_case: bool, open: impl Fn(&TaskView) -> bool) -> Option<Fold> {
    let ready: Vec<&TaskView> = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Ready && !t.extra.contains_key("expand") && open(t))
        .collect();
    ready.iter().enumerate().find_map(|(i, a)| {
        ready[i + 1..]
            .iter()
            .filter(|b| mostly_shared(&a.write_scope, &b.write_scope, fold_case))
            .filter(|b| movable(tasks, &b.id))
            .find_map(|b| {
                Some(Fold {
                    into: a.id.clone(),
                    folded: b.id.clone(),
                    plan: together(a, b)?,
                })
            })
    })
}

/// More than half of the entries of both scopes are the same.
fn mostly_shared(a: &[String], b: &[String], fold_case: bool) -> bool {
    let norm = |v: &[String]| -> std::collections::BTreeSet<String> {
        v.iter()
            .map(|g| {
                if fold_case {
                    g.to_lowercase()
                } else {
                    g.clone()
                }
            })
            .collect()
    };
    let (a, b) = (norm(a), norm(b));
    a.intersection(&b).count() * 2 > a.union(&b).count()
}

/// Every task that waits for `id` can still be told to wait for another one.
fn movable(tasks: &[TaskView], id: &str) -> bool {
    tasks
        .iter()
        .filter(|t| t.depends_on.iter().any(|d| d == id))
        .all(|t| t.status == TaskStatus::Pending)
}

fn planned(t: &TaskView) -> PlannedTask {
    PlannedTask {
        key: t.key.clone().unwrap_or_else(|| t.id.clone()),
        title: t.title.clone(),
        acceptance: t.acceptance.clone(),
        write_scope: t.write_scope.clone(),
        depends_on_keys: t.depends_on.clone(),
        workflow_id: t.workflow_id.clone(),
        criteria: t.criteria.clone(),
        extra: t.extra.clone(),
    }
}

/// `a` with the work of `b`, unless they need different workers or are too much for one.
fn together(a: &TaskView, b: &TaskView) -> Option<PlannedTask> {
    let (mut p, mut other) = (planned(a), planned(b));
    // Criteria replace the acceptance text for whoever reads them: both have them, or neither.
    if p.workflow_id != other.workflow_id || p.criteria.is_some() != other.criteria.is_some() {
        return None;
    }
    let minutes = |t: &PlannedTask| t.estimate().map_or(0.0, |e| e.mode);
    if minutes(&p) + minutes(&other) > MAX_MINUTES {
        return None;
    }
    let keys: std::collections::BTreeSet<&String> = a.extra.keys().chain(b.extra.keys()).collect();
    for k in keys {
        let (x, y) = (a.extra.get(k), b.extra.get(k));
        if ABSORBED.contains(&k.as_str()) || x == y {
            continue;
        }
        let list = |v: Option<&Value>| match v {
            None => Some(Vec::new()),
            Some(Value::Array(l)) => Some(l.clone()),
            Some(_) => None,
        };
        if !JOINED_LISTS.contains(&k.as_str()) {
            return None;
        }
        let mut all = list(x)?;
        for v in list(y)? {
            if !all.contains(&v) {
                all.push(v);
            }
        }
        p.extra.insert(k.clone(), Value::Array(all));
    }
    p.title = format!("{}; {}", p.title, other.title);
    if !other.acceptance.is_empty() {
        other.acceptance = format!("\n\nAlso, from {}: {}", other.key, other.acceptance);
    }
    absorb(&mut p, &other);
    // What the folded task was to implement is now this task's.
    let spec = p
        .extra
        .get_mut("interfaces")
        .and_then(|i| i.get_mut("spec"));
    for e in spec.and_then(Value::as_array_mut).into_iter().flatten() {
        if e.get("implementer").and_then(Value::as_str) == Some(&other.key) {
            e["implementer"] = Value::from(p.key.clone());
        }
    }
    let fits = p.criteria.as_ref().map_or(0, Vec::len) <= MAX_CRITERIA
        && p.write_scope.len() <= MAX_SCOPE
        && p.depends_on_keys.len() <= MAX_DEPS;
    fits.then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Criterion;
    use serde_json::json;

    fn task(id: &str, scope: &[&str], extra: Value) -> TaskView {
        TaskView {
            id: id.into(),
            key: Some(format!("k{id}")),
            status: TaskStatus::Ready,
            title: format!("Title {id}"),
            acceptance: format!("does {id}"),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on: Vec::new(),
            criteria: Some(vec![Criterion {
                id: "c1".into(),
                text: format!("does {id}"),
                test: None,
                manual: None,
            }]),
            workflow_id: "default".into(),
            extra: extra.as_object().unwrap().clone(),
        }
    }

    fn est(mode: u32) -> Value {
        json!({"estimate": {"low": 1, "mode": mode, "high": 90}, "tier": "standard"})
    }

    fn any(tasks: &[TaskView]) -> Option<Fold> {
        pick(tasks, false, |_| true)
    }

    #[test]
    fn two_ready_tasks_of_one_scope_become_one() {
        let mut a = task("a", &["src/sql/**"], est(16));
        let mut b = task("b", &["src/sql/**"], est(16));
        a.depends_on = vec!["x".into()];
        b.depends_on = vec!["x".into(), "y".into()];
        a.extra.insert("requirements".into(), json!(["R1"]));
        b.extra.insert("requirements".into(), json!(["R1", "R2"]));
        b.extra.insert(
            "interfaces".into(),
            json!({"produces": ["f()"], "spec": [{"sig": "f()", "implementer": "kb"}]}),
        );
        let f = any(&[a, b]).unwrap();
        assert_eq!((f.into.as_str(), f.folded.as_str()), ("a", "b"));
        assert_eq!(f.plan.key, "ka");
        assert_eq!(f.plan.title, "Title a; Title b");
        assert!(f.plan.acceptance.starts_with("does a"));
        assert!(f.plan.acceptance.contains("Also, from kb: does b"));
        assert_eq!(f.plan.write_scope, ["src/sql/**"]);
        assert_eq!(f.plan.depends_on_keys, ["x", "y"]);
        let ids: Vec<_> = f
            .plan
            .criteria
            .as_ref()
            .unwrap()
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["c1", "kb-c1"]);
        assert_eq!(f.plan.estimate().unwrap().mode, 32.0);
        assert_eq!(f.plan.extra["requirements"], json!(["R1", "R2"]));
        assert_eq!(f.plan.extra["interfaces"]["spec"][0]["implementer"], "ka");
    }

    #[test]
    fn a_pair_that_differs_in_files_size_or_worker_stays_apart() {
        let a = || task("a", &["src/sql/**"], est(16));
        assert!(any(&[a(), task("b", &["src/js/**"], est(16))]).is_none());
        // Half shared is not most.
        assert!(any(&[a(), task("b", &["src/sql/**", "src/js/**"], est(16))]).is_none());
        assert!(any(&[a(), task("b", &["src/sql/**"], est(25))]).is_none());
        let mut b = task("b", &["src/sql/**"], est(16));
        b.extra.insert("tier".into(), json!("frontier"));
        assert!(any(&[a(), b]).is_none());
        let mut b = task("b", &["src/sql/**"], est(16));
        b.criteria = None;
        assert!(any(&[a(), b]).is_none());
        let mut b = task("b", &["src/sql/**"], est(16));
        let c = b.criteria.clone().unwrap()[0].clone();
        b.criteria = Some(vec![c; MAX_CRITERIA]);
        assert!(any(&[a(), b]).is_none());
    }

    #[test]
    fn only_ready_open_tasks_are_folded_and_only_when_followers_can_move() {
        let a = || task("a", &["src/sql/**"], est(16));
        let b = || task("b", &["src/sql/**"], est(16));
        assert!(pick(&[a(), b()], false, |t| t.id != "b").is_none());
        let mut running = b();
        running.status = TaskStatus::Running;
        assert!(any(&[a(), running]).is_none());
        let mut deferred = b();
        deferred
            .extra
            .insert("expand".into(), json!({"mode": "deferred"}));
        assert!(any(&[a(), deferred]).is_none());
        let mut after = task("c", &["src/c/**"], est(1));
        after.depends_on = vec!["b".into()];
        after.status = TaskStatus::Pending;
        assert!(any(&[a(), b(), after.clone()]).is_some());
        after.status = TaskStatus::Failed;
        assert!(any(&[a(), b(), after]).is_none());
    }
}

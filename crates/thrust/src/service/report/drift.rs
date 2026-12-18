//! Integration drift in `board report`: tasks whose own checks were green before the merge gate
//! and whose gate on the joined tree (the task's branch rebased on the target) went red. A red
//! of a task with no green own check is that task's own failure; a red the target already has
//! (base red) is not the task's join at all, so those are told apart. `docs/measurement.md`
//! defines each number.
//!
//! Sources, all in the store already: gate `verify` evidence (`gate: true`, run 1 or 2, with the
//! tested `sha`), the gate's flaky `merge` evidence, the `base` rows of `gate_steps`, and the
//! task's own checks: `test` evidence, `task verify` evidence (not `gate`) and the headless
//! Stop-hook check (`observed` events, a pass or a block). Fix tasks are left out: they are the
//! consequence of a red, and their own reds show in `reds`.

use serde::Serialize;
use serde_json::Value;
use thrust_core::scope::Scope;
use thrust_store::Conn;

use super::{RedClass, Result, Task, classify, fix_key, ms, r2};

/// `observed` event `action` of a Stop-hook check that blocked the stop (it failed) and of one
/// that passed (`hooks::stopcheck`).
const STOP_FAIL: &str = crate::hooks::stopcheck::STOP_CHECK_ACTION;
const STOP_PASS: &str = crate::hooks::stopcheck::STOP_CHECK_PASS_ACTION;

/// Tasks green on their own and red at the gate, by class of the red.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Drift {
    /// Tasks (fix tasks left out) with a gate verify run.
    pub gated: usize,
    /// Of those, tasks whose last own check before the gate was green.
    pub own_green: usize,
    /// Of those, tasks whose gate went red on the joined tree.
    pub drifted: usize,
    /// Own-green tasks whose only red gates were red on the target as well: not drift.
    pub base_red: usize,
    /// `drifted / gated`; `None` without gated tasks.
    pub rate: Option<f64>,
    /// The drifted tasks by the class of their red.
    pub by_class: ClassCounts,
    /// In board order.
    pub list: Vec<DriftTask>,
}

/// Counts per [`RedClass`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassCounts {
    pub semantic: usize,
    pub infra: usize,
    pub format: usize,
    pub outside_scope: usize,
    pub own_test: usize,
    pub unknown: usize,
}

impl ClassCounts {
    fn add(&mut self, class: RedClass) {
        match class {
            RedClass::Semantic => self.semantic += 1,
            RedClass::Infra => self.infra += 1,
            RedClass::Format => self.format += 1,
            RedClass::OutsideScope => self.outside_scope += 1,
            RedClass::OwnTest => self.own_test += 1,
            RedClass::Unknown => self.unknown += 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftTask {
    pub task_id: String,
    pub key: String,
    /// When its first real red gate run was recorded.
    pub at: String,
    pub class: RedClass,
    /// The own check that was green last before the gate: `test`, `verify` or `stop-check`.
    pub own_check: String,
}

/// One gate verify run (run 1 or 2).
struct GateRun {
    task_id: String,
    at: i64,
    at_text: String,
    ok: bool,
    sha: Option<String>,
    output: Option<String>,
}

/// A gate that went green on a rerun of the same `sha`.
struct Flaky {
    task_id: String,
    sha: Option<String>,
}

/// A task's own check: when it ran, whether it was green and which kind it was.
struct OwnCheck {
    task_id: String,
    at: i64,
    ok: bool,
    kind: &'static str,
}

struct BaseStep {
    task_id: String,
    at: i64,
    ok: bool,
}

/// What the board's store says about its gates and its tasks' own checks.
#[derive(Default)]
pub(super) struct DriftInputs {
    gates: Vec<GateRun>,
    flaky: Vec<Flaky>,
    own: Vec<OwnCheck>,
    base: Vec<BaseStep>,
}

pub(super) fn load(c: &Conn, board_id: &str) -> Result<DriftInputs> {
    let mut inp = DriftInputs::default();
    let mut st = c.prepare(
        "SELECT e.task_id, e.kind, e.ok, e.data_json, e.at FROM evidence e
         JOIN tasks t ON t.id = e.task_id
         WHERE t.board_id = ?1 AND e.kind IN ('test', 'verify', 'merge') ORDER BY e.id",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (task_id, kind, ok, data, at_text) = row?;
        let Some(at) = ms(&at_text) else { continue };
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let sha = data.get("sha").and_then(Value::as_str).map(str::to_owned);
        let gate = data.get("gate").and_then(Value::as_bool) == Some(true);
        match kind.as_str() {
            "test" => inp.own.push(OwnCheck {
                task_id,
                at,
                ok,
                kind: "test",
            }),
            "verify" if !gate => inp.own.push(OwnCheck {
                task_id,
                at,
                ok,
                kind: "verify",
            }),
            // Run 3 is the base check of the target, not a run of the task.
            "verify" if data.get("run").and_then(Value::as_u64) != Some(3) => {
                let output = data
                    .get("output")
                    .and_then(Value::as_str)
                    .filter(|o| !o.trim().is_empty())
                    .map(str::to_owned);
                inp.gates.push(GateRun {
                    task_id,
                    at,
                    at_text,
                    ok,
                    sha,
                    output,
                });
            }
            "merge" if data.get("flaky").and_then(Value::as_bool) == Some(true) => {
                inp.flaky.push(Flaky { task_id, sha });
            }
            _ => {}
        }
    }

    let mut st = c.prepare(
        "SELECT task_id, at, json_extract(data_json, '$.action') FROM events
         WHERE board_id = ?1 AND type = 'observed' AND task_id IS NOT NULL
           AND json_extract(data_json, '$.action') IN (?2, ?3) ORDER BY seq",
    )?;
    let rows = st.query_map([board_id, STOP_FAIL, STOP_PASS], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (task_id, at, action) = row?;
        let Some(at) = ms(&at) else { continue };
        inp.own.push(OwnCheck {
            task_id,
            at,
            ok: action == STOP_PASS,
            kind: "stop-check",
        });
    }
    // Evidence and events interleave in time; the sort is stable, so a tie keeps load order.
    inp.own.sort_by_key(|o| o.at);

    let mut st = c.prepare(
        "SELECT m.task_id, g.at, g.ok FROM gate_steps g JOIN merge_items m ON m.id = g.item_id
         WHERE m.board_id = ?1 AND g.step = 'base' ORDER BY g.id",
    )?;
    let rows = st.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? != 0,
        ))
    })?;
    for row in rows {
        let (task_id, at, ok) = row?;
        if let Some(at) = ms(&at) {
            inp.base.push(BaseStep { task_id, at, ok });
        }
    }
    Ok(inp)
}

/// The drift of `tasks`, plus each task's own verdict: `Some(drifted)` for a gated task, `None`
/// for a fix task or one that never reached the gate's verify.
pub(super) fn drift(tasks: &[Task], inp: &DriftInputs, fold: bool) -> (Drift, Vec<Option<bool>>) {
    let mut d = Drift::default();
    let mut per_task = Vec::with_capacity(tasks.len());
    for t in tasks {
        let runs: Vec<&GateRun> = inp.gates.iter().filter(|g| g.task_id == t.id).collect();
        let Some(first) = runs.first().filter(|_| !fix_key(&t.key)) else {
            per_task.push(None);
            continue;
        };
        d.gated += 1;
        let last_own = inp
            .own
            .iter()
            .rfind(|o| o.task_id == t.id && o.at <= first.at)
            .filter(|o| o.ok);
        let Some(own) = last_own else {
            per_task.push(Some(false));
            continue;
        };
        d.own_green += 1;

        // A red run is a red gate unless the same tree went green on a rerun (flaky), or the
        // target is red as well (the next base check after the run says so).
        let mut base_red = false;
        let mut real: Option<&GateRun> = None;
        for r in runs.iter().filter(|g| !g.ok) {
            let recovered = runs.iter().any(|g| g.ok && g.sha == r.sha)
                || inp
                    .flaky
                    .iter()
                    .any(|f| f.task_id == t.id && f.sha == r.sha);
            if recovered {
                continue;
            }
            let on_base = inp
                .base
                .iter()
                .find(|b| b.task_id == t.id && b.at >= r.at)
                .is_some_and(|b| !b.ok);
            base_red |= on_base;
            if !on_base && real.is_none() {
                real = Some(r);
            }
        }
        let Some(first_red) = real else {
            d.base_red += usize::from(base_red);
            per_task.push(Some(false));
            continue;
        };

        // The class comes from the run that decided the gate: the last red run of that tree.
        let deciding = runs
            .iter()
            .rfind(|g| !g.ok && g.sha == first_red.sha)
            .unwrap_or(&first_red);
        let scope = Scope::parse(&t.write_scope, fold).ok();
        let class = classify(deciding.output.as_deref(), scope.as_ref());
        d.drifted += 1;
        d.by_class.add(class);
        d.list.push(DriftTask {
            task_id: t.id.clone(),
            key: t.key.clone(),
            at: first_red.at_text.clone(),
            class,
            own_check: own.kind.to_owned(),
        });
        per_task.push(Some(true));
    }
    d.rate = (d.gated > 0).then(|| r2(d.drifted as f64 / d.gated as f64));
    (d, per_task)
}

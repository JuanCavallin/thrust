//! Replay of a board's recorded events under a different policy. Pure.
//!
//! The input is the board's stored events plus one [`TASK_EVENT`] per task (written by the
//! caller from the task rows: its key, dependency ids, which of those edges are compile-only,
//! and its planned estimate). From `task.status` events each task gets:
//!
//! - work: minutes spent in `running`, summed over every stint;
//! - gate: its merge-gate service time, read off the recorded serial queue as
//!   `done − max(review, previous done)` so the recorded queue wait is not counted twice;
//! - its outcome: landed (`done`), failed (`failed`), or neither.
//!
//! Tasks that never ran are left out, and so are edges to them. The replay is a discrete-event
//! list schedule: `workers` identical workers take ready tasks by upward rank (longest remaining
//! chain of work + gate), ties in task order; a finished task enters the merge gate, and its
//! dependents become ready when it has merged. The gate is serial (as recorded), batched (a free
//! gate takes every waiting merge at once for the longest of their times) or tiered (merges at
//! or under the median gate time pass a fast lane of their own; the rest share the main lane).
//!
//! The recorded makespan runs from the first `running` to the last `done` or `failed`; the
//! recorded worker count, when the policy keeps it, is the most tasks ever running at once.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The synthetic event kind that describes one task to the replay.
pub const TASK_EVENT: &str = "replay.task";
/// The event kind of a plan-time forecast (`data.p50`, `data.p80` in minutes).
pub const FORECAST_EVENT: &str = "plan.forecast";

/// One recorded board event: its type name, when, the task it concerns and its data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardEvent {
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub data: serde_json::Value,
}

/// Which dependency edges a replay ignores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DropEdges {
    #[default]
    None,
    /// Edges whose every consumed signature only needs to compile.
    CompileOnly,
    All,
}

/// How the merge gate admits finished tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GateMode {
    #[default]
    Serial,
    Batch,
    Tiered,
}

/// The policy a replay runs the events under.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayPolicy {
    /// Worker cap; 0 keeps the recorded one.
    pub workers: u32,
    /// Fix attempts allowed per task; 0 keeps every recorded fix task (`<key>-fix-<n>`).
    pub fix_limit: u32,
    #[serde(default)]
    pub drop_edges: DropEdges,
    #[serde(default)]
    pub gate: GateMode,
}

/// The plan-time forecast recorded on the board.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedForecast {
    pub p50_min: f64,
    pub p80_min: f64,
}

/// What a replay found.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayReport {
    pub events: usize,
    pub landed: usize,
    pub failed: usize,
    pub makespan_min: f64,
    /// Tasks the replay scheduled.
    #[serde(default)]
    pub tasks: usize,
    #[serde(default)]
    pub workers: u32,
    #[serde(default)]
    pub edges: usize,
    #[serde(default)]
    pub dropped_edges: usize,
    /// First `running` to last `done` or `failed`, as recorded; 0 when nothing ran.
    #[serde(default)]
    pub recorded_makespan_min: f64,
    #[serde(default)]
    pub recorded_workers: u32,
    #[serde(default)]
    pub forecast: Option<RecordedForecast>,
    /// The longest chain by work + gate over the kept edges, as task keys.
    #[serde(default)]
    pub critical_path: Vec<String>,
    #[serde(default)]
    pub critical_path_min: f64,
    /// Minutes finished tasks waited for the merge gate, summed.
    #[serde(default)]
    pub queue_wait_min: f64,
    /// Minutes ready tasks waited for a worker, summed.
    #[serde(default)]
    pub ready_wait_min: f64,
    /// Worker-minutes with no task, up to the makespan.
    #[serde(default)]
    pub idle_worker_min: f64,
}

/// One task as recorded.
#[derive(Clone, Debug, Default)]
struct Rec {
    id: String,
    key: String,
    deps: Vec<String>,
    compile_only: BTreeSet<String>,
    work: f64,
    gate: f64,
    ran: bool,
    landed: bool,
    failed: bool,
}

/// Milliseconds since the epoch of `YYYY-MM-DDTHH:MM:SS[.fff]Z`; `None` for anything else.
fn epoch_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || !s.ends_with('Z') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let frac = &s[19..s.len() - 1];
    let ms = match frac.strip_prefix('.') {
        Some(f) if !f.is_empty() && f.bytes().all(|c| c.is_ascii_digit()) => {
            let f = format!("{f:0<3}");
            f[..3].parse::<i64>().ok()?
        }
        None if frac.is_empty() => 0,
        _ => return None,
    };
    // Days from civil (Howard Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((((days * 24 + h) * 60 + mi) * 60 + sec) * 1000 + ms)
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The fix attempt number of a `<key>-fix-<n>` key.
fn fix_attempt(key: &str) -> Option<u32> {
    let (_, n) = key.rsplit_once("-fix-")?;
    n.parse().ok()
}

/// What the events record: tasks in order, the recorded makespan and worker peak, the forecast.
struct Recorded {
    tasks: Vec<Rec>,
    makespan: f64,
    workers: u32,
    forecast: Option<RecordedForecast>,
}

fn read(events: &[BoardEvent]) -> Recorded {
    let mut tasks: Vec<Rec> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    let mut forecast = None;
    for e in events {
        if e.kind == TASK_EVENT {
            let Some(id) = e.task_id.clone() else {
                continue;
            };
            if index.contains_key(&id) {
                continue;
            }
            let key = e
                .data
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            index.insert(id.clone(), tasks.len());
            tasks.push(Rec {
                id,
                key,
                deps: strs(e.data.get("deps")),
                compile_only: strs(e.data.get("compileOnly")).into_iter().collect(),
                ..Rec::default()
            });
        } else if e.kind == FORECAST_EVENT {
            let f = |k: &str| e.data.get(k).and_then(Value::as_f64);
            if let (Some(p50), Some(p80)) = (f("p50"), f("p80")) {
                forecast = Some(RecordedForecast {
                    p50_min: p50,
                    p80_min: p80,
                });
            }
        }
    }

    // Status changes in time order, ties in seq order.
    let mut changes: Vec<(i64, i64, usize, String)> = events
        .iter()
        .filter(|e| e.kind == "task.status")
        .filter_map(|e| {
            let i = *index.get(e.task_id.as_deref()?)?;
            let at = epoch_ms(&e.at)?;
            let to = e.data.get("to").and_then(Value::as_str)?.to_owned();
            Some((at, e.seq, i, to))
        })
        .collect();
    changes.sort_by_key(|c| (c.0, c.1));

    let mut running_since: Vec<Option<i64>> = vec![None; tasks.len()];
    let mut review_since: Vec<Option<i64>> = vec![None; tasks.len()];
    let (mut first, mut last) = (None::<i64>, None::<i64>);
    let mut last_done: Option<i64> = None;
    let (mut now_running, mut peak) = (0u32, 0u32);
    for (at, _, i, to) in &changes {
        let (at, i) = (*at, *i);
        if let Some(s) = running_since[i].take() {
            tasks[i].work += (at - s) as f64 / 60_000.0;
            now_running = now_running.saturating_sub(1);
        }
        let review = review_since[i].take();
        match to.as_str() {
            "running" => {
                running_since[i] = Some(at);
                tasks[i].ran = true;
                first = Some(first.map_or(at, |f| f.min(at)));
                now_running += 1;
                peak = peak.max(now_running);
            }
            "review" => review_since[i] = Some(at),
            "done" | "failed" => {
                if to == "done" {
                    tasks[i].landed = true;
                    tasks[i].failed = false;
                    if let Some(r) = review {
                        let start = last_done.map_or(r, |d| d.max(r));
                        tasks[i].gate += (at - start).max(0) as f64 / 60_000.0;
                    }
                    last_done = Some(at);
                } else {
                    tasks[i].failed = true;
                }
                if tasks[i].ran {
                    last = Some(last.map_or(at, |l| l.max(at)));
                }
            }
            _ => {}
        }
    }
    let makespan = match (first, last) {
        (Some(f), Some(l)) if l > f => (l - f) as f64 / 60_000.0,
        _ => 0.0,
    };
    Recorded {
        tasks,
        makespan,
        workers: peak,
        forecast,
    }
}

/// A finite non-negative number, else 0.
fn nonneg(x: f64) -> f64 {
    if x.is_finite() && x > 0.0 { x } else { 0.0 }
}

/// The scheduled graph: tasks, kept edges as indices and a topological order.
struct Graph {
    keys: Vec<String>,
    work: Vec<f64>,
    gate: Vec<f64>,
    deps: Vec<Vec<usize>>,
    order: Vec<usize>,
    edges: usize,
    dropped: usize,
}

fn graph(tasks: &[Rec], policy: &ReplayPolicy) -> Graph {
    let kept: Vec<&Rec> = tasks
        .iter()
        .filter(|t| t.ran)
        .filter(|t| {
            policy.fix_limit == 0 || fix_attempt(&t.key).is_none_or(|n| n <= policy.fix_limit)
        })
        .collect();
    let pos: BTreeMap<&str, usize> = kept
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.as_str(), i))
        .collect();
    let (mut edges, mut dropped) = (0, 0);
    let mut deps = Vec::with_capacity(kept.len());
    for t in &kept {
        let mut d = Vec::new();
        for dep in &t.deps {
            let Some(&j) = pos.get(dep.as_str()) else {
                continue;
            };
            let drop = match policy.drop_edges {
                DropEdges::None => false,
                DropEdges::CompileOnly => t.compile_only.contains(dep),
                DropEdges::All => true,
            };
            if drop {
                dropped += 1;
            } else if !d.contains(&j) {
                edges += 1;
                d.push(j);
            }
        }
        deps.push(d);
    }
    // Kahn's order; a cycle (impossible on a stored board) leaves its tasks out of the order and
    // they are appended with their edges ignored.
    let n = kept.len();
    let mut indeg: Vec<usize> = deps.iter().map(Vec::len).collect();
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, d) in deps.iter().enumerate() {
        for &j in d {
            users[j].push(i);
        }
    }
    let mut order = Vec::with_capacity(n);
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    while let Some(i) = ready.pop_first() {
        order.push(i);
        for &u in &users[i] {
            indeg[u] -= 1;
            if indeg[u] == 0 {
                ready.insert(u);
            }
        }
    }
    if order.len() < n {
        for (i, d) in deps.iter_mut().enumerate() {
            if !order.contains(&i) {
                d.clear();
                order.push(i);
            }
        }
    }
    Graph {
        keys: kept.iter().map(|t| t.key.clone()).collect(),
        work: kept.iter().map(|t| nonneg(t.work)).collect(),
        gate: kept.iter().map(|t| nonneg(t.gate)).collect(),
        deps,
        order,
        edges,
        dropped,
    }
}

impl Graph {
    /// The longest chain by work + gate ending at each task, and the overall chain.
    fn critical(&self) -> (Vec<String>, f64) {
        let n = self.keys.len();
        let mut len = vec![0.0f64; n];
        let mut prev: Vec<Option<usize>> = vec![None; n];
        for &i in &self.order {
            let mut best = 0.0;
            for &j in &self.deps[i] {
                if len[j] > best {
                    best = len[j];
                    prev[i] = Some(j);
                }
            }
            len[i] = best + self.work[i] + self.gate[i];
        }
        let Some(end) = (0..n).max_by(|&a, &b| len[a].total_cmp(&len[b]).then(b.cmp(&a))) else {
            return (Vec::new(), 0.0);
        };
        let mut path = vec![self.keys[end].clone()];
        let mut at = end;
        while let Some(p) = prev[at] {
            path.push(self.keys[p].clone());
            at = p;
        }
        path.reverse();
        (path, len[end])
    }

    /// Upward rank: work + gate of the task and the longest chain of its dependents.
    fn ranks(&self) -> Vec<f64> {
        let n = self.keys.len();
        let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, d) in self.deps.iter().enumerate() {
            for &j in d {
                users[j].push(i);
            }
        }
        let mut rank = vec![0.0f64; n];
        for &i in self.order.iter().rev() {
            let tail = users[i].iter().map(|&u| rank[u]).fold(0.0, f64::max);
            rank[i] = self.work[i] + self.gate[i] + tail;
        }
        rank
    }
}

/// What one simulated run measured.
struct Run {
    makespan: f64,
    queue_wait: f64,
    ready_wait: f64,
    busy: f64,
}

const EPS: f64 = 1e-9;

fn simulate(g: &Graph, workers: u32, mode: GateMode) -> Run {
    let n = g.keys.len();
    let workers = workers.max(1) as usize;
    let rank = g.ranks();
    // Tiered: the fast lane takes merges at or under the median gate time.
    let fast_limit = {
        let mut t = g.gate.clone();
        t.sort_by(f64::total_cmp);
        t.get(t.len().saturating_sub(1) / 2).copied().unwrap_or(0.0)
    };
    let lanes = if mode == GateMode::Tiered { 2 } else { 1 };
    let lane_of = |i: usize| usize::from(mode == GateMode::Tiered && g.gate[i] > fast_limit);

    let mut missing: Vec<usize> = g.deps.iter().map(Vec::len).collect();
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, d) in g.deps.iter().enumerate() {
        for &j in d {
            users[j].push(i);
        }
    }
    let mut ready_at: Vec<f64> = vec![0.0; n];
    let mut ready: Vec<usize> = (0..n).filter(|&i| missing[i] == 0).collect();
    let mut worker_free: Vec<f64> = vec![0.0; workers];
    // (end time, task) of running work.
    let mut running: Vec<(f64, usize)> = Vec::new();
    // Per lane: the waiting merges (task, since) and when the lane is next free.
    let mut waiting: Vec<Vec<(usize, f64)>> = vec![Vec::new(); lanes];
    let mut lane_free: Vec<f64> = vec![0.0; lanes];
    // (merge end, tasks) in flight per lane.
    let mut merging: Vec<Option<(f64, Vec<usize>)>> = vec![None; lanes];
    let (mut now, mut makespan, mut queue_wait, mut ready_wait, mut busy) =
        (0.0f64, 0.0f64, 0.0, 0.0, 0.0);
    let mut merged = 0;

    while merged < n {
        // Start work on free workers, highest rank first.
        ready.sort_by(|&a, &b| rank[b].total_cmp(&rank[a]).then(a.cmp(&b)));
        while !ready.is_empty() {
            let Some(w) = (0..workers).find(|&w| worker_free[w] <= now + EPS) else {
                break;
            };
            let i = ready.remove(0);
            ready_wait += now - ready_at[i];
            worker_free[w] = now + g.work[i];
            busy += g.work[i];
            running.push((now + g.work[i], i));
        }
        // Start merges on free lanes.
        for l in 0..lanes {
            if merging[l].is_some() || waiting[l].is_empty() || lane_free[l] > now + EPS {
                continue;
            }
            let batch: Vec<(usize, f64)> = match mode {
                GateMode::Batch => std::mem::take(&mut waiting[l]),
                _ => vec![waiting[l].remove(0)],
            };
            let dur = batch.iter().map(|&(i, _)| g.gate[i]).fold(0.0, f64::max);
            for &(_, since) in &batch {
                queue_wait += now - since;
            }
            lane_free[l] = now + dur;
            merging[l] = Some((now + dur, batch.into_iter().map(|(i, _)| i).collect()));
        }
        // The next event: a work end or a merge end.
        let next_work = running.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
        let next_merge = merging
            .iter()
            .flatten()
            .map(|m| m.0)
            .fold(f64::INFINITY, f64::min);
        let next = next_work.min(next_merge);
        if !next.is_finite() {
            break; // nothing can move: only on a malformed graph
        }
        now = next.max(now);
        // Finished work goes to the gate, in finish order then task order.
        let mut done: Vec<usize> = Vec::new();
        running.retain(|&(end, i)| {
            if end <= now + EPS {
                done.push(i);
                false
            } else {
                true
            }
        });
        done.sort_unstable();
        for i in done {
            waiting[lane_of(i)].push((i, now));
        }
        // Finished merges release their dependents.
        for slot in merging.iter_mut() {
            if slot.as_ref().is_some_and(|m| m.0 <= now + EPS) {
                let (_, tasks) = slot.take().expect("checked");
                for i in tasks {
                    merged += 1;
                    makespan = makespan.max(now);
                    for &u in &users[i] {
                        missing[u] -= 1;
                        if missing[u] == 0 {
                            ready_at[u] = now;
                            ready.push(u);
                        }
                    }
                }
            }
        }
    }
    Run {
        makespan,
        queue_wait,
        ready_wait,
        busy,
    }
}

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Replays `events` under `policy`.
pub fn replay(events: &[BoardEvent], policy: &ReplayPolicy) -> ReplayReport {
    let rec = read(events);
    let g = graph(&rec.tasks, policy);
    let workers = if policy.workers > 0 {
        policy.workers
    } else {
        rec.workers.max(1)
    };
    let run = simulate(&g, workers, policy.gate);
    let (critical_path, cp) = g.critical();
    ReplayReport {
        events: events.iter().filter(|e| e.kind != TASK_EVENT).count(),
        landed: rec.tasks.iter().filter(|t| t.landed).count(),
        failed: rec.tasks.iter().filter(|t| t.failed).count(),
        makespan_min: round(run.makespan),
        tasks: g.keys.len(),
        workers,
        edges: g.edges,
        dropped_edges: g.dropped,
        recorded_makespan_min: round(rec.makespan),
        recorded_workers: rec.workers,
        forecast: rec.forecast,
        critical_path,
        critical_path_min: round(cp),
        queue_wait_min: round(run.queue_wait),
        ready_wait_min: round(run.ready_wait),
        idle_worker_min: round((f64::from(workers) * run.makespan - run.busy).max(0.0)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn at(min: f64) -> String {
        let ms = (min * 60_000.0) as i64;
        let (s, ms) = (ms / 1000, ms % 1000);
        format!(
            "2026-01-01T{:02}:{:02}:{:02}.{ms:03}Z",
            s / 3600,
            s / 60 % 60,
            s % 60
        )
    }

    struct B(Vec<BoardEvent>);

    impl B {
        fn push(&mut self, kind: &str, task: Option<&str>, min: f64, data: Value) {
            let seq = self.0.len() as i64 + 1;
            self.0.push(BoardEvent {
                seq,
                at: at(min),
                kind: kind.into(),
                task_id: task.map(str::to_owned),
                data,
            });
        }
        fn task(&mut self, id: &str, deps: &[&str], compile: &[&str]) {
            self.push(
                TASK_EVENT,
                Some(id),
                0.0,
                json!({"key": id, "deps": deps, "compileOnly": compile}),
            );
        }
        fn status(&mut self, id: &str, min: f64, to: &str) {
            self.push("task.status", Some(id), min, json!({"to": to}));
        }
        /// running at `s`, review at `r`, done at `d`.
        fn ran(&mut self, id: &str, s: f64, r: f64, d: f64) {
            self.status(id, s, "running");
            self.status(id, r, "review");
            self.status(id, d, "done");
        }
    }

    /// a, b in parallel; c after both (compile-only on b). Two workers, serial gate.
    fn chain() -> B {
        let mut b = B(Vec::new());
        b.task("a", &[], &[]);
        b.task("b", &[], &[]);
        b.task("c", &["a", "b"], &["b"]);
        b.ran("a", 0.0, 10.0, 12.0);
        b.ran("b", 0.0, 20.0, 22.0);
        b.ran("c", 22.0, 30.0, 32.0);
        b
    }

    #[test]
    fn epoch_parses_iso() {
        assert_eq!(epoch_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(epoch_ms("1970-01-02T00:00:00Z"), Some(86_400_000));
        assert_eq!(
            epoch_ms("2026-01-01T00:00:00.000Z"),
            Some(1_767_225_600_000)
        );
        assert_eq!(epoch_ms("nope"), None);
    }

    #[test]
    fn recorded_policy_reproduces_makespan() {
        let r = replay(&chain().0, &ReplayPolicy::default());
        assert_eq!(r.recorded_makespan_min, 32.0);
        assert_eq!(r.recorded_workers, 2);
        assert_eq!(r.makespan_min, 32.0);
        assert_eq!(r.landed, 3);
        assert_eq!(r.critical_path, vec!["b", "c"]);
        assert_eq!(r.critical_path_min, 32.0);
    }

    #[test]
    fn dropping_compile_edges_shortens_the_run() {
        let p = ReplayPolicy {
            drop_edges: DropEdges::CompileOnly,
            ..Default::default()
        };
        let r = replay(&chain().0, &p);
        assert_eq!(r.dropped_edges, 1);
        // c starts after a merges (12) on a's freed worker; b holds the other until 20.
        assert!(r.makespan_min < 32.0, "{r:?}");
    }

    #[test]
    fn one_worker_serializes_and_waits() {
        let p = ReplayPolicy {
            workers: 1,
            ..Default::default()
        };
        let r = replay(&chain().0, &p);
        assert_eq!(r.workers, 1);
        assert!(r.makespan_min > 32.0);
        assert!(r.ready_wait_min > 0.0);
    }

    #[test]
    fn batch_gate_merges_together() {
        let mut b = B(Vec::new());
        b.task("a", &[], &[]);
        b.task("b", &[], &[]);
        b.ran("a", 0.0, 10.0, 15.0);
        b.ran("b", 0.0, 10.0, 22.0);
        let serial = replay(&b.0, &ReplayPolicy::default());
        assert_eq!(serial.makespan_min, 22.0);
        assert_eq!(serial.queue_wait_min, 5.0);
        let batch = replay(
            &b.0,
            &ReplayPolicy {
                gate: GateMode::Batch,
                ..Default::default()
            },
        );
        assert_eq!(batch.makespan_min, 17.0);
        let tiered = replay(
            &b.0,
            &ReplayPolicy {
                gate: GateMode::Tiered,
                ..Default::default()
            },
        );
        assert_eq!(tiered.makespan_min, 17.0);
    }

    #[test]
    fn idle_minutes_and_forecast() {
        let mut b = chain();
        b.push(FORECAST_EVENT, None, 0.0, json!({"p50": 40.0, "p80": 55.0}));
        let r = replay(&b.0, &ReplayPolicy::default());
        assert_eq!(
            r.forecast,
            Some(RecordedForecast {
                p50_min: 40.0,
                p80_min: 55.0
            })
        );
        // 2 workers x 32 min - (10 + 20 + 8) busy.
        assert_eq!(r.idle_worker_min, 26.0);
    }

    #[test]
    fn fix_limit_and_unrun_tasks() {
        let mut b = B(Vec::new());
        b.task("a", &[], &[]);
        b.task("a-fix-1", &[], &[]);
        b.task("a-fix-2", &[], &[]);
        b.task("never", &["a"], &[]);
        b.ran("a", 0.0, 5.0, 5.0);
        b.ran("a-fix-1", 0.0, 5.0, 5.0);
        b.ran("a-fix-2", 0.0, 5.0, 5.0);
        let p = ReplayPolicy {
            fix_limit: 1,
            ..Default::default()
        };
        assert_eq!(replay(&b.0, &p).tasks, 2);
        assert_eq!(replay(&b.0, &ReplayPolicy::default()).tasks, 3);
    }

    #[test]
    fn empty_board() {
        let r = replay(&[], &ReplayPolicy::default());
        assert_eq!(r.makespan_min, 0.0);
        assert!(r.critical_path.is_empty());
    }
}

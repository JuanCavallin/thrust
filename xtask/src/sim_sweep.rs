//! Tier 2: Mock-worker discrete-event simulation sweep (`cargo xtask sim sweep`).
//!
//! Feeds Tier 1 history plans (`eval/history/*/plan.json` + `task.json`) into a list-scheduled
//! mock executor with a serial merge queue, sweeping `max_files_per_task` and `concurrency_cap`
//! (`workers`) under token/latency cost, a context-rot failure curve, and collision penalties from
//! ground-truth diffs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};
use serde_json::{Value, json};

const USAGE: &str = "usage: cargo xtask sim sweep [--history <dir>] [--workers 1,2,4,8] [--max-files 2,5,15] [--merge-gate-min 3.0] [--merge-batch 1] [--spinup-tokens 20000] [--json]";

const SPINUP_MIN: f64 = 0.5;
const DEFAULT_SPINUP_TOKENS: f64 = 20_000.0;
const TOKENS_PER_MIN: f64 = 6_000.0;
const DEFAULT_MERGE_GATE_MIN: f64 = 3.0;
const REWORK_FRAC: f64 = 0.5;

#[derive(Debug, Clone, Copy)]
struct SimParams {
    spinup_tokens: f64,
    merge_gate_min: f64,
    /// The most tasks one gate lands together; 0 and 1 both mean serial.
    merge_batch: usize,
}

impl Default for SimParams {
    fn default() -> Self {
        Self {
            spinup_tokens: DEFAULT_SPINUP_TOKENS,
            merge_gate_min: DEFAULT_MERGE_GATE_MIN,
            merge_batch: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SweepPoint {
    pub max_files_per_task: usize,
    pub concurrency_cap: u32,
    pub tasks: usize,
    pub mean_makespan_min: f64,
    pub single_baseline_min: f64,
    pub effective_speedup: f64,
    pub token_ratio: f64,
    pub orchestration_overhead: f64,
    pub mean_collision_prob: f64,
}

impl SweepPoint {
    fn to_json(&self) -> Value {
        json!({
            "maxFilesPerTask": self.max_files_per_task,
            "concurrencyCap": self.concurrency_cap,
            "tasks": self.tasks,
            "meanMakespanMin": self.mean_makespan_min,
            "singleBaselineMin": self.single_baseline_min,
            "effectiveSpeedup": self.effective_speedup,
            "tokenRatio": self.token_ratio,
            "orchestrationOverhead": self.orchestration_overhead,
            "meanCollisionProb": self.mean_collision_prob,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SweepReport {
    pub history_tasks: usize,
    pub points: Vec<SweepPoint>,
    pub inflection_point: Option<SweepPoint>,
}

struct PlanTask {
    key: String,
    deps: Vec<String>,
    scope: Vec<String>,
    mode_min: f64,
}

struct HistoryPlan {
    _id: String,
    tasks: Vec<PlanTask>,
    changed_files: BTreeSet<String>,
}

#[derive(Clone, Copy)]
struct RotCurve {
    knee_tokens: u64,
    per_10k: f64,
    cap: f64,
}

impl RotCurve {
    fn p_fail(self, ctx: u64) -> f64 {
        if ctx <= self.knee_tokens {
            return 0.0;
        }
        let past = (ctx - self.knee_tokens) as f64 / 10_000.0;
        (self.per_10k * past).min(self.cap).max(0.0)
    }
}

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("sweep") => sweep(root, &args[1..]),
        _ => bail!("{USAGE}"),
    }
}

fn sweep(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let mut history_dir = root.join("eval").join("history");
    let mut workers = vec![1u32, 2, 4, 8];
    let mut max_files = vec![2usize, 5, 15];
    let mut params = SimParams::default();
    let mut json_out = false;

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--history" => {
                let v = it.next().context("--history needs a path")?;
                history_dir = PathBuf::from(v);
            }
            "--workers" => {
                let v = it
                    .next()
                    .context("--workers needs a comma-separated list")?;
                workers = parse_list(v)?;
            }
            "--max-files" => {
                let v = it
                    .next()
                    .context("--max-files needs a comma-separated list")?;
                max_files = parse_list(v)?;
            }
            "--merge-gate-min" => {
                let v = it.next().context("--merge-gate-min needs a number")?;
                params.merge_gate_min = v.trim().parse().context("bad --merge-gate-min")?;
            }
            "--merge-batch" => {
                let v = it.next().context("--merge-batch needs a number")?;
                params.merge_batch = v.trim().parse().context("bad --merge-batch")?;
            }
            "--spinup-tokens" => {
                let v = it.next().context("--spinup-tokens needs a number")?;
                params.spinup_tokens = v.trim().parse().context("bad --spinup-tokens")?;
            }
            "--json" => json_out = true,
            _ => bail!("unknown flag `{arg}`\n{USAGE}"),
        }
    }

    let plans = load_history(root, &history_dir)?;
    if plans.is_empty() {
        bail!("no history plans found in {}", history_dir.display());
    }

    let rot = RotCurve {
        knee_tokens: 80_000,
        per_10k: 0.05,
        cap: 0.5,
    };
    let report = run_sweep(&plans, &max_files, &workers, rot, params);

    if json_out {
        let out = json!({
            "historyTasks": report.history_tasks,
            "points": report.points.iter().map(SweepPoint::to_json).collect::<Vec<_>>(),
            "inflectionPoint": report.inflection_point.as_ref().map(SweepPoint::to_json),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "sim sweep over {} history plans (knee={} tok, spinup={} min / {} tok, gate={} min, batch={}):",
            report.history_tasks,
            rot.knee_tokens,
            SPINUP_MIN,
            params.spinup_tokens,
            params.merge_gate_min,
            params.merge_batch.max(1)
        );
        println!(
            "{:<10} {:<8} {:<7} {:<11} {:<9} {:<9} {:<11} {:<10}",
            "maxFiles",
            "workers",
            "tasks",
            "makespan_m",
            "speedup",
            "tok_ratio",
            "orch_tax",
            "coll_prob"
        );
        for p in &report.points {
            println!(
                "{:<10} {:<8} {:<7} {:<11.2} {:<8.2}x {:<8.2}x {:<10.1}% {:<10.3}",
                p.max_files_per_task,
                p.concurrency_cap,
                p.tasks,
                p.mean_makespan_min,
                p.effective_speedup,
                p.token_ratio,
                p.orchestration_overhead * 100.0,
                p.mean_collision_prob
            );
        }
        if let Some(best) = &report.inflection_point {
            println!(
                "inflection point: maxFiles={}, workers={} (speedup {:.2}x, tok_ratio {:.2}x, orch_tax {:.1}%)",
                best.max_files_per_task,
                best.concurrency_cap,
                best.effective_speedup,
                best.token_ratio,
                best.orchestration_overhead * 100.0
            );
        }
    }
    Ok(())
}

fn parse_list<T: std::str::FromStr>(s: &str) -> anyhow::Result<Vec<T>>
where
    T::Err: std::fmt::Display,
{
    let mut out = Vec::new();
    for part in s.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = trimmed
            .parse::<T>()
            .map_err(|e| anyhow::anyhow!("bad number `{trimmed}`: {e}"))?;
        out.push(val);
    }
    if out.is_empty() {
        bail!("empty list `{s}`");
    }
    Ok(out)
}

fn load_history(root: &Path, history_dir: &Path) -> anyhow::Result<Vec<HistoryPlan>> {
    let mut entries: Vec<_> = std::fs::read_dir(history_dir)
        .with_context(|| format!("reading {}", history_dir.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .collect();
    entries.sort_by_key(|e| e.file_name());

    let mut out = Vec::new();
    for e in entries {
        let dir = e.path();
        let id = e.file_name().to_string_lossy().into_owned();
        let plan_v: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("plan.json"))
                .with_context(|| format!("{id}: plan.json"))?,
        )?;
        let tasks = plan_v["tasks"]
            .as_array()
            .with_context(|| format!("{id}: missing tasks array"))?
            .iter()
            .map(|t| PlanTask {
                key: t["key"].as_str().unwrap_or_default().to_owned(),
                deps: t["dependsOnKeys"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                scope: t["writeScope"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                mode_min: t["estimate"]["mode"].as_f64().unwrap_or(20.0),
            })
            .collect();

        let task_val: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("task.json"))?)?;
        let base = task_val["base"].as_str().unwrap_or_default();
        let merge = task_val["merge"].as_str().unwrap_or_default();
        let diff = Command::new("git")
            .args(["diff", "--name-only", "--no-renames", base, merge])
            .current_dir(root)
            .output()?;
        let changed_files = if diff.status.success() {
            String::from_utf8_lossy(&diff.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            BTreeSet::new()
        };
        out.push(HistoryPlan {
            _id: id,
            tasks,
            changed_files,
        });
    }
    Ok(out)
}

fn run_sweep(
    plans: &[HistoryPlan],
    max_files_grid: &[usize],
    workers_grid: &[u32],
    rot: RotCurve,
    params: SimParams,
) -> SweepReport {
    let mut points = Vec::new();
    for &mf in max_files_grid {
        for &w in workers_grid {
            points.push(eval_point(plans, mf.max(1), w.max(1), rot, params));
        }
    }
    let inflection_point = points
        .iter()
        .filter(|p| p.effective_speedup >= 1.5 && p.token_ratio <= 1.5)
        .max_by(|a, b| a.effective_speedup.total_cmp(&b.effective_speedup))
        .cloned()
        .or_else(|| {
            points
                .iter()
                .filter(|p| p.effective_speedup >= 1.5 && p.orchestration_overhead < 0.35)
                .max_by(|a, b| a.effective_speedup.total_cmp(&b.effective_speedup))
                .cloned()
        })
        .or_else(|| {
            points
                .iter()
                .max_by(|a, b| a.effective_speedup.total_cmp(&b.effective_speedup))
                .cloned()
        });
    SweepReport {
        history_tasks: plans.len(),
        points,
        inflection_point,
    }
}

struct SimNode {
    key: String,
    deps: Vec<String>,
    dur_min: f64,
}

/// List-schedules `nodes` on `workers` with one merge gate at a time (`merge_gate_min` each). A
/// task that ends before the last gate starts joins it, up to `merge_batch` tasks.
fn schedule_makespan(nodes: &[SimNode], workers: u32, params: SimParams) -> f64 {
    let mut worker_free = vec![0.0_f64; workers.max(1) as usize];
    let mut merged_at: BTreeMap<String, f64> = BTreeMap::new();
    let mut merge_free = 0.0_f64;
    // The last gate's start and how many tasks it lands.
    let mut gate = (0.0_f64, 0usize);
    let mut remaining: Vec<&SimNode> = nodes.iter().collect();

    while !remaining.is_empty() {
        let mut progressed = false;
        let mut next_rem = Vec::new();
        for n in remaining {
            if n.deps.iter().all(|d| merged_at.contains_key(d)) {
                let dep_ready = n
                    .deps
                    .iter()
                    .filter_map(|d| merged_at.get(d).copied())
                    .fold(0.0_f64, f64::max);
                let (wi, &w_free) = worker_free
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .unwrap();
                let start = w_free.max(dep_ready);
                let end = start + SPINUP_MIN + n.dur_min;
                worker_free[wi] = end;
                if gate.1 > 0 && gate.1 < params.merge_batch && end <= gate.0 {
                    gate.1 += 1;
                } else {
                    gate = (end.max(merge_free), 1);
                    merge_free = gate.0 + params.merge_gate_min;
                }
                merged_at.insert(n.key.clone(), merge_free);
                progressed = true;
            } else {
                next_rem.push(n);
            }
        }
        if !progressed {
            break;
        }
        remaining = next_rem;
    }
    merge_free
}

fn eval_point(
    plans: &[HistoryPlan],
    max_files: usize,
    workers: u32,
    rot: RotCurve,
    params: SimParams,
) -> SweepPoint {
    let mut total_makespan = 0.0;
    let mut total_single = 0.0;
    let mut total_single_tokens = 0.0;
    let mut total_tasks = 0usize;
    let mut total_work_tokens = 0.0;
    let mut total_orch_tokens = 0.0;
    let mut coll_sum = 0.0;
    let mut coll_n = 0usize;

    for hp in plans {
        let base_nodes: Vec<SimNode> = hp
            .tasks
            .iter()
            .map(|t| {
                let files = t.scope.len().max(hp.changed_files.len()).max(1);
                let ctx = 25_000 + (files as u64) * 12_000;
                let dur = t.mode_min * (1.0 + rot.p_fail(ctx) * REWORK_FRAC);
                total_single_tokens += dur * TOKENS_PER_MIN + params.spinup_tokens;
                SimNode {
                    key: t.key.clone(),
                    deps: t.deps.clone(),
                    dur_min: dur,
                }
            })
            .collect();
        total_single += schedule_makespan(&base_nodes, 1, params);

        let mut sim_nodes = Vec::new();
        for t in &hp.tasks {
            let scope_n = t.scope.len().max(hp.changed_files.len()).max(1);
            let splits = scope_n.div_ceil(max_files).max(1);
            let files_per_split = scope_n.div_ceil(splits);
            let ctx = 25_000 + (files_per_split as u64) * 12_000;
            let p_rot = rot.p_fail(ctx);
            let coll_p = if workers > 1 && splits > 1 {
                ((splits - 1) as f64 / (hp.changed_files.len().max(1) as f64)).min(0.5)
            } else {
                0.0
            };
            for s in 0..splits {
                let key = if splits == 1 {
                    t.key.clone()
                } else {
                    format!("{}-s{s}", t.key)
                };
                let sub_mode = (t.mode_min / splits as f64).max(2.0);
                let dur = sub_mode * (1.0 + p_rot * REWORK_FRAC + coll_p * REWORK_FRAC);
                total_work_tokens += sub_mode * TOKENS_PER_MIN;
                total_orch_tokens += params.spinup_tokens + 4_000.0;
                coll_sum += coll_p;
                coll_n += 1;
                sim_nodes.push(SimNode {
                    key,
                    deps: t.deps.clone(),
                    dur_min: dur,
                });
            }
        }
        total_tasks += sim_nodes.len();
        total_makespan += schedule_makespan(&sim_nodes, workers, params);
    }

    let n = plans.len() as f64;
    let mean_makespan_min = total_makespan / n;
    let single_baseline_min = total_single / n;
    let effective_speedup = if mean_makespan_min > 0.0 {
        single_baseline_min / mean_makespan_min
    } else {
        1.0
    };
    let total_tok = total_work_tokens + total_orch_tokens;
    let token_ratio = if total_single_tokens > 0.0 {
        total_tok / total_single_tokens
    } else {
        1.0
    };
    let orchestration_overhead = if total_tok > 0.0 {
        total_orch_tokens / total_tok
    } else {
        0.0
    };

    SweepPoint {
        max_files_per_task: max_files,
        concurrency_cap: workers,
        tasks: total_tasks,
        mean_makespan_min,
        single_baseline_min,
        effective_speedup,
        token_ratio,
        orchestration_overhead,
        mean_collision_prob: if coll_n > 0 {
            coll_sum / coll_n as f64
        } else {
            0.0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_shares_one_gate() {
        let nodes: Vec<SimNode> = (0..4)
            .map(|i| SimNode {
                key: format!("t{i}"),
                deps: vec![],
                dur_min: 10.0,
            })
            .collect();
        let span = |merge_batch| {
            let params = SimParams {
                merge_gate_min: 5.0,
                merge_batch,
                ..SimParams::default()
            };
            schedule_makespan(&nodes, 4, params)
        };
        // All four end at 10.5 (with the spin-up).
        assert_eq!([span(0), span(1)], [30.5, 30.5]);
        assert_eq!([span(3), span(4)], [20.5, 15.5]);
    }

    #[test]
    fn sweep_computes_speedup_and_inflection() {
        let hp = HistoryPlan {
            _id: "t".into(),
            tasks: vec![PlanTask {
                key: "core".into(),
                deps: vec![],
                scope: vec!["a.rs".into(), "b.rs".into(), "c.rs".into(), "d.rs".into()],
                mode_min: 40.0,
            }],
            changed_files: ["a.rs", "b.rs", "c.rs", "d.rs"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        };
        let rot = RotCurve {
            knee_tokens: 60_000,
            per_10k: 0.05,
            cap: 0.5,
        };
        let rep = run_sweep(&[hp], &[2, 5], &[1, 4], rot, SimParams::default());
        assert_eq!(rep.points.len(), 4);
        assert!(rep.inflection_point.is_some());
    }

    #[test]
    fn sweep_hits_3x_speedup_under_1_5x_tokens_on_parallel_board_with_fast_gate() {
        let tasks = (0..6)
            .map(|i| PlanTask {
                key: format!("m{i}"),
                deps: vec![],
                scope: vec![format!("src/m{i}.rs")],
                mode_min: 15.0,
            })
            .collect();
        let hp = HistoryPlan {
            _id: "parallel-6".into(),
            tasks,
            changed_files: (0..6).map(|i| format!("src/m{i}.rs")).collect(),
        };
        let rot = RotCurve {
            knee_tokens: 80_000,
            per_10k: 0.05,
            cap: 0.5,
        };
        let params = SimParams {
            spinup_tokens: 10_000.0,
            merge_gate_min: 0.5,
            ..SimParams::default()
        };
        let rep = run_sweep(&[hp], &[5], &[6], rot, params);
        let p = &rep.points[0];
        assert!(
            p.effective_speedup >= 3.0,
            "speedup={}",
            p.effective_speedup
        );
        assert!(p.token_ratio < 1.5, "token_ratio={}", p.token_ratio);
    }
}

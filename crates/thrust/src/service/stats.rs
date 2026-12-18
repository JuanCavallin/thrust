//! `thrust stats export`: the repo's task outcomes as anonymized JSON, to compare or pool
//! with other repos. Never uses the network; the CLI writes it to stdout or a file.
//!
//! Nothing a person wrote leaves: no titles, acceptance, notes, keys or ids. Board and task ids
//! and scope paths are hashed (FNV-1a, salted with the repo key, so a common path such as
//! `src/main.rs` cannot be looked up without knowing where the repo lives). The export splits
//! `repoSpecific` (per-task rows and hashed hot paths, which only mean something for this repo)
//! from `general` (rates by tier and by task shape, which carry over to other repos).

use std::collections::BTreeMap;

use serde::Serialize;
use thrust_core::outcome::{Outcome, hash_hex};
use thrust_core::router::Shape;

use super::calibrate::{ShapeCalibration, TokenCalibration};
use super::{Result, Service};

/// The export format; bump it when a field changes meaning.
pub const EXPORT_VERSION: u32 = 1;
/// Hot paths listed in `repoSpecific`.
pub const MAX_HOT_PATHS: usize = 20;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsExport {
    pub version: u32,
    pub thrust_version: &'static str,
    pub generated_at: String,
    /// The repo key, hashed; `None` for an export of every repo.
    pub repo: Option<String>,
    pub repo_specific: RepoSpecific,
    pub general: General,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSpecific {
    pub outcomes: Vec<TaskRow>,
    /// Hashed scope paths by how often a task over them went red or needed a fix task.
    pub hot_paths: Vec<HotPath>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRow {
    pub board: String,
    pub task: String,
    pub outcome: Outcome,
    pub attempts: u32,
    pub first_try: bool,
    pub fix_task: bool,
    pub fix_tasks: u32,
    pub sessions: u32,
    pub wasted_turns: u32,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub tier: Option<String>,
    pub effort: Option<String>,
    pub model: Option<String>,
    pub criteria: usize,
    pub shape: String,
    /// Hashed scope entries, sorted.
    pub scope: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotPath {
    pub path: String,
    pub tasks: usize,
    pub bad: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rate {
    pub tasks: usize,
    pub first_try: usize,
    pub first_try_rate: Option<f64>,
}

impl Rate {
    fn add(&mut self, ok: bool) {
        self.tasks += 1;
        self.first_try += usize::from(ok);
        self.first_try_rate = Some(r3(self.first_try as f64 / self.tasks as f64));
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct General {
    pub tasks: usize,
    pub landed: usize,
    pub failed: usize,
    /// Non-fix tasks that landed on the first gate attempt without a fix task.
    pub first_try: Rate,
    /// Fix tasks over all tasks.
    pub fix_task_share: Option<f64>,
    pub by_tier: BTreeMap<String, Rate>,
    pub by_shape: BTreeMap<String, Rate>,
    /// Token, context, startup and estimate calibration per shape (enough samples only).
    pub calibration: Vec<ShapeCalibration>,
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// `value` hashed with `salt`: 16 hex digits.
fn salted(salt: &str, value: &str) -> String {
    hash_hex(format!("{salt}\n{value}").as_bytes())
}

fn norm(p: &str) -> String {
    let p = p.trim().replace('\\', "/");
    p.strip_prefix("./").unwrap_or(&p).to_owned()
}

impl Service<'_> {
    /// The export of `repo`'s boards (every board when `None`).
    pub fn stats_export(&self, repo: Option<&str>) -> Result<StatsExport> {
        let salt = repo.unwrap_or("");
        let mut rows = Vec::new();
        let mut hot: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for b in self.list(repo)? {
            let tasks: BTreeMap<String, super::Task> = self
                .show(&b.id)?
                .tasks
                .into_iter()
                .map(|t| (t.id.clone(), t))
                .collect();
            let board_salt = format!("{salt}\n{}", b.repo_root);
            for e in self.outcome_ledger(&b.id)? {
                let r = &e.record;
                let l = &e.ledger;
                let Some(t) = tasks.get(&r.task_id) else {
                    continue;
                };
                let criteria = t
                    .plan
                    .as_ref()
                    .and_then(|p| p.criteria.as_ref())
                    .map_or(0, Vec::len);
                let planned = |k: &str| {
                    let v = t.plan.as_ref()?.extra.get(k)?.as_str()?;
                    Some(v.to_owned())
                };
                let fix_task = r.fix_of.is_some();
                let first_try = r.outcome == Outcome::Landed && r.attempts <= 1 && l.fix_tasks == 0;
                let mut scope: Vec<String> = t
                    .write_scope
                    .iter()
                    .map(|p| salted(&board_salt, &norm(p)))
                    .collect();
                scope.sort();
                scope.dedup();
                if !fix_task {
                    for p in &scope {
                        let h = hot.entry(p.clone()).or_default();
                        h.0 += 1;
                        h.1 += usize::from(!first_try);
                    }
                }
                rows.push(TaskRow {
                    board: salted(&board_salt, &b.id),
                    task: salted(&board_salt, &r.task_id),
                    outcome: r.outcome,
                    attempts: r.attempts,
                    first_try,
                    fix_task,
                    fix_tasks: l.fix_tasks,
                    sessions: l.sessions,
                    wasted_turns: l.wasted_turns,
                    tokens_in: r.tokens_in,
                    tokens_out: r.tokens_out,
                    tier: planned("tier").or_else(|| l.config.tier.clone()),
                    effort: planned("effort").or_else(|| l.config.effort.clone()),
                    model: l.config.model.clone(),
                    criteria,
                    shape: Shape::of(&t.write_scope, criteria).key(),
                    scope,
                });
            }
        }

        let mut general = General {
            tasks: rows.len(),
            landed: rows.iter().filter(|r| r.outcome == Outcome::Landed).count(),
            failed: rows.iter().filter(|r| r.outcome == Outcome::Failed).count(),
            first_try: Rate::default(),
            fix_task_share: (!rows.is_empty())
                .then(|| r3(rows.iter().filter(|r| r.fix_task).count() as f64 / rows.len() as f64)),
            by_tier: BTreeMap::new(),
            by_shape: BTreeMap::new(),
            calibration: Vec::new(),
        };
        for r in rows.iter().filter(|r| !r.fix_task) {
            general.first_try.add(r.first_try);
            let tier = r.tier.clone().unwrap_or_else(|| "unset".to_owned());
            general.by_tier.entry(tier).or_default().add(r.first_try);
            general
                .by_shape
                .entry(r.shape.clone())
                .or_default()
                .add(r.first_try);
        }
        general.calibration = match repo {
            Some(k) => self.token_calibration(k)?,
            None => TokenCalibration::default(),
        }
        .shapes
        .into_values()
        .collect();

        let mut hot_paths: Vec<HotPath> = hot
            .into_iter()
            .filter(|(_, (_, bad))| *bad > 0)
            .map(|(path, (tasks, bad))| HotPath { path, tasks, bad })
            .collect();
        hot_paths.sort_by(|a, b| b.bad.cmp(&a.bad).then_with(|| a.path.cmp(&b.path)));
        hot_paths.truncate(MAX_HOT_PATHS);

        Ok(StatsExport {
            version: EXPORT_VERSION,
            thrust_version: env!("CARGO_PKG_VERSION"),
            generated_at: crate::clock::iso(crate::clock::Clock::now()),
            repo: repo.map(|k| hash_hex(k.as_bytes())),
            repo_specific: RepoSpecific {
                outcomes: rows,
                hot_paths,
            },
            general,
        })
    }
}

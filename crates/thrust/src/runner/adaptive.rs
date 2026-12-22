//! Forecasts the remaining board before admitting more sessions.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use serde::Serialize;
use thrust_core::sim::estimate;
use thrust_core::sim::{CostModel, LiveWork, SimTask, remaining_minutes};
use thrust_core::state::TaskStatus;

use super::Runner;
use super::admit::DEFAULT_TASK_MINUTES;
use crate::clock::{self, Clock};
use crate::service::merge::queue;
use crate::service::{BoardMode, calibrate};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Shadow,
    On,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Shadow => "shadow",
            Self::On => "on",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "shadow" => Some(Self::Shadow),
            "on" => Some(Self::On),
            _ => None,
        }
    }
}

/// A recommendation and the comparison against admitting every available slot.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub available_cap: usize,
    pub suggested_cap: usize,
    pub active: usize,
    pub queued_merges: usize,
    pub gate_running: bool,
    pub baseline_minutes: f64,
    pub predicted_minutes: f64,
    pub projected_run_tokens: u64,
    pub over_token_budget: bool,
    pub applied: bool,
}

#[derive(Default)]
pub(super) struct State {
    checked: Option<Instant>,
    ready: Vec<String>,
    active: usize,
    allowed: usize,
    decision: Option<Decision>,
}

fn choose_cap(
    maximum: usize,
    minimum_gain: f64,
    over_budget: bool,
    forecast: impl Fn(usize) -> Option<f64>,
) -> Option<(usize, f64, f64)> {
    let baseline = forecast(maximum)?;
    if maximum == 1 {
        return Some((1, baseline, baseline));
    }
    let smallest = forecast(1)?;
    if over_budget {
        return Some((1, smallest, baseline));
    }
    // Include the actual admission ceiling even when it exceeds the usual forecast range.
    let candidates = (2..=maximum
        .min(calibrate::MAX_WORKERS as usize)
        .min(maximum - 1))
        .filter_map(|cap| Some((cap, forecast(cap)?)));
    let scores: Vec<_> = [(1, smallest)]
        .into_iter()
        .chain(candidates)
        .chain([(maximum, baseline)])
        .collect();
    let fastest = scores
        .iter()
        .map(|(_, time)| *time)
        .fold(baseline, f64::min);
    let tolerance = fastest * minimum_gain;
    scores
        .into_iter()
        .find(|(_, time)| *time <= fastest + tolerance)
        .map(|(cap, time)| (cap, time, baseline))
}

impl Runner<'_> {
    fn route_forecast(&self, ready: &[String], allowed: usize) -> Option<Decision> {
        let active = self.active.len();
        let available_cap = active + allowed;
        let token_budget = self.opts.route_token_budget;
        let (view, items, used) = self.svc.read(|c| {
            let view = self.svc.view(c, &self.board_id)?;
            let mut items = queue::list_in(c, Some(&self.board_id), Some(queue::ItemState::Running))?;
            items.extend(queue::list_in(c, Some(&self.board_id), Some(queue::ItemState::Queued))?);
            let used = c.query_row(
                    "SELECT COALESCE(SUM(tokens_in + tokens_out), 0) FROM run_sessions WHERE run_id=?1",
                    [&self.run_id], |row| row.get::<_, i64>(0),
                )?;
            Ok((view, items, used))
        }).ok()?;
        let mut cost = self.priors.cost_model();
        self.route_tuning.apply_cost(&mut cost);
        if view.board.mode == BoardMode::Shared {
            cost.merge_gate_min = 0.0;
        }

        let gate = cost.merge_gate_min;
        let now = Clock::now();
        let mut queued = Vec::new();
        let mut gating = Vec::new();
        let mut gate_remaining: f64 = 0.0;
        for item in items {
            let Some(task) = view.tasks.iter().find(|t| t.id == item.task_id) else {
                continue;
            };
            if task.status != TaskStatus::Review || task.claim_token != Some(item.claim_token) {
                continue;
            }
            match item.state {
                queue::ItemState::Queued => queued.push(item.task_id),
                queue::ItemState::Running => {
                    let elapsed = item
                        .started_at
                        .as_deref()
                        .and_then(clock::parse_iso)
                        .map_or(0.0, |start| now.duration_since(start).as_secs_f64() / 60.0);
                    gate_remaining = gate_remaining.max(remaining(gate, elapsed));
                    gating.push(item.task_id);
                }
                _ => {}
            }
        }

        let mut excluded: HashSet<_> = view
            .tasks
            .iter()
            .filter(|t| match t.status {
                TaskStatus::Pending => false,
                TaskStatus::Ready => {
                    !ready.contains(&t.id) && !self.active.iter().any(|s| s.task_id == t.id)
                }
                TaskStatus::Running | TaskStatus::Queued => {
                    !self.active.iter().any(|s| s.task_id == t.id)
                }
                TaskStatus::Review => !queued.contains(&t.id) && !gating.contains(&t.id),
                _ => true,
            })
            .map(|t| t.id.as_str())
            .collect();
        let done: HashSet<_> = view
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Done)
            .map(|t| t.id.as_str())
            .collect();
        // Work waiting on a hold, a paused provider or a failed prerequisite is not
        // schedulable within this forecast. Propagate that through its dependents.
        loop {
            let blocked: Vec<_> = view
                .tasks
                .iter()
                .filter(|t| {
                    !excluded.contains(t.id.as_str())
                        && t.depends_on
                            .iter()
                            .any(|d| excluded.contains(d.as_str()) && !done.contains(d.as_str()))
                })
                .map(|t| t.id.as_str())
                .collect();
            if blocked.is_empty() {
                break;
            }
            excluded.extend(blocked);
        }

        let mut running = BTreeMap::new();
        let mut projected = u64::try_from(used).unwrap_or(0);
        let tasks: Vec<_> = view
            .tasks
            .iter()
            .filter(|t| !excluded.contains(t.id.as_str()))
            .map(|t| {
                let est = t.plan.as_ref().map_or(
                    thrust_core::sim::Estimate {
                        low: DEFAULT_TASK_MINUTES,
                        mode: DEFAULT_TASK_MINUTES,
                        high: DEFAULT_TASK_MINUTES,
                    },
                    |plan| {
                        let prior = estimate::estimate(&calibrate::task_facts(plan), &self.priors);
                        plan.estimate().map_or(prior, |est| {
                            estimate::blend(&est, &prior, self.priors.blend_weight())
                        })
                    },
                );
                if !queued.contains(&t.id) && !gating.contains(&t.id) {
                    if let Some(s) = self.active.iter().find(|s| s.task_id == t.id) {
                        let elapsed = s.budget.wall(Instant::now()).as_secs_f64() / 60.0;
                        let left = remaining(est.mode, elapsed);
                        running.insert(t.id.clone(), left);
                        projected = projected.saturating_add(work_tokens(left, &cost));
                    } else {
                        projected = projected
                            .saturating_add(cost.spinup_tokens)
                            .saturating_add(work_tokens(est.mode, &cost));
                    }
                }
                SimTask {
                    key: t.id.clone(),
                    deps: t
                        .depends_on
                        .iter()
                        .filter(|d| !done.contains(d.as_str()))
                        .cloned()
                        .collect(),
                    est,
                    conflict_p: 0.0,
                }
            })
            .collect();
        let live = LiveWork {
            running: &running,
            queued: &queued,
            gating: &gating,
            gate_remaining,
            merge_batch: if view.board.merge_approval == "auto" {
                self.route_merge_batch
            } else {
                1
            },
        };
        let over_token_budget = token_budget.is_some_and(|max| projected > max);
        let (suggested_cap, predicted_minutes, baseline_minutes) = choose_cap(
            available_cap,
            self.route_tuning.thresholds.min_gain,
            over_token_budget,
            |cap| remaining_minutes(&tasks, &live, u32::try_from(cap).ok()?, &cost).ok(),
        )?;
        Some(Decision {
            available_cap,
            suggested_cap,
            active,
            queued_merges: queued.len(),
            gate_running: !gating.is_empty(),
            baseline_minutes,
            predicted_minutes,
            projected_run_tokens: projected,
            over_token_budget,
            applied: self.opts.adaptive_route == Mode::On,
        })
    }

    pub(super) fn adaptive_claims(
        &mut self,
        ready: &[String],
        allowed: usize,
        log: &mut dyn FnMut(&str),
    ) -> usize {
        if self.opts.adaptive_route == Mode::Off {
            return allowed;
        }
        let active = self.active.len();
        let snapshot = &self.adaptive;
        if snapshot.active != active
            || snapshot.allowed != allowed
            || snapshot.ready != ready
            || snapshot
                .checked
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            let next = self.route_forecast(ready, allowed);
            if let Some(d) = &next {
                let changed = snapshot.checked.is_none()
                    || snapshot.ready != ready
                    || snapshot.decision.as_ref().is_none_or(|last| {
                        last.available_cap != d.available_cap
                            || last.suggested_cap != d.suggested_cap
                            || last.active != d.active
                            || last.queued_merges != d.queued_merges
                            || last.gate_running != d.gate_running
                            || last.over_token_budget != d.over_token_budget
                    });
                if changed {
                    log(&format!(
                        "adaptive route {}: {} of {} sessions, {:.1} vs {:.1} min, ~{} run tokens projected{}",
                        if d.applied { "on" } else { "shadow" },
                        d.suggested_cap,
                        d.available_cap,
                        d.predicted_minutes,
                        d.baseline_minutes,
                        d.projected_run_tokens,
                        if d.over_token_budget {
                            " (over token target)"
                        } else {
                            ""
                        }
                    ));
                    let _ = self.svc.tx(|tx| {
                        tx.append_event(
                            &self.board_id,
                            thrust_store::EventType::RouteAdmission,
                            None,
                            None,
                            serde_json::json!({ "runId": self.run_id, "decision": d }),
                        )?;
                        Ok(())
                    });
                    self.report.route_decisions.push(d.clone());
                }
            }
            self.adaptive = State {
                checked: Some(Instant::now()),
                ready: ready.to_vec(),
                active,
                allowed,
                decision: next,
            };
        }
        match &self.adaptive.decision {
            Some(d) if d.applied => allowed.min(d.suggested_cap.saturating_sub(active)),
            _ => allowed,
        }
    }
}

fn work_tokens(minutes: f64, cost: &CostModel) -> u64 {
    (minutes * cost.tokens_per_min as f64) as u64
}

fn remaining(estimate: f64, elapsed: f64) -> f64 {
    // Running past the estimate does not make completion imminent.
    (estimate - elapsed).max(estimate / 4.0)
}

#[cfg(test)]
mod tests {
    use super::choose_cap;

    #[test]
    fn chooses_a_smaller_cap_when_extra_sessions_buy_little_time() {
        let forecast = |cap| Some([0.0, 32.0, 21.0, 20.0][cap]);
        assert_eq!(choose_cap(3, 0.15, false, forecast), Some((2, 21.0, 20.0)));
        assert_eq!(choose_cap(3, 0.15, true, forecast), Some((1, 32.0, 20.0)));
    }
}

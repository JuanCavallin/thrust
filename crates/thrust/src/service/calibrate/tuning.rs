//! The tuning registry on disk and in the store (docs/tuning.md): `.thrust/tuning.json` in the
//! repo, frozen manifests recomputed from the board events and outcomes, and `tune.changed`
//! events. The rules are `thrust_core::tuning`'s.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::outcome::hash_hex;
use thrust_core::sim::rot::RotCurve;
use thrust_core::sim::{CostModel, RouteThresholds};
use thrust_core::tuning::{
    EvidenceFile, FrozenRef, Manifest, PairedStats, Param, Registry, accepts, check_promotion,
    knee_model, promoted, reverted,
};
use thrust_store::{Conn, EventType, rusqlite};

use crate::service::backtest::{POLICY_FILE, read_policy};
use crate::service::{BoardError, Code, Result, Service};

/// The registry file, relative to the repo root.
pub const TUNING_FILE: &str = ".thrust/tuning.json";

fn invalid(msg: String) -> BoardError {
    BoardError::new(Code::Invalid, msg)
}

/// The repo's registry: the v1 parameters with the file's values laid over them (absent file:
/// the defaults; a file that does not parse is an error, so a typo never silently resets a
/// value). `lint.block` shows `.thrust/lint-policy.json`.
pub fn load(root: &Path) -> Result<Registry> {
    let path = root.join(TUNING_FILE);
    let stored = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str::<Registry>(&t)
            .map_err(|e| invalid(format!("bad {}: {e}", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry::default(),
        Err(e) => return Err(invalid(format!("cannot read {}: {e}", path.display()))),
    };
    let mut r = Registry::overlay(&stored);
    if root.join(POLICY_FILE).exists()
        && let Some(p) = r.params.get_mut("lint.block")
    {
        p.value = json!(read_policy(root)?.block);
        p.source = thrust_core::tuning::Source::Measured;
        p.active = true;
    }
    Ok(r)
}

/// Writes the registry (without `lint.block`, whose file is the lint policy).
pub fn save(root: &Path, r: &Registry) -> Result<()> {
    let mut r = r.clone();
    r.params.remove("lint.block");
    let path = root.join(TUNING_FILE);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| invalid(format!("cannot create {}: {e}", dir.display())))?;
    }
    let text = serde_json::to_string_pretty(&r).unwrap_or_default() + "\n";
    std::fs::write(&path, text)
        .map_err(|e| invalid(format!("cannot write {}: {e}", path.display())))
}

/// The value consumers get for `name`: the default unless the parameter is active. `None` for
/// an unknown name or an unreadable registry (consumers then keep their own default).
pub fn effective(root: &Path, name: &str) -> Option<Value> {
    let r = load(root).ok()?;
    Some(r.param(name)?.effective().clone())
}

/// The per-model knees in force in `root`'s registry (`restart.knee_tokens.<model>`, active ones
/// only); empty for an unreadable registry, so every model keeps the global knee.
pub fn knees_by_model(root: &Path) -> BTreeMap<String, u64> {
    load(root).map(|r| r.knees_by_model()).unwrap_or_default()
}

/// What `plan route` takes from the tuning registry and the repo's recorded sessions besides the
/// priors. The default changes nothing: today's thresholds, the history-calibrated cost model
/// and no failure curve.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteTuning {
    /// The `route.*` parameters.
    pub thresholds: RouteThresholds,
    /// `cost.spinup_tokens`, replacing the calibrated spin-up tokens.
    pub spinup_tokens: Option<u64>,
    /// `cost.merge_gate_min`, replacing the calibrated merge gate.
    pub merge_gate_min: Option<f64>,
    /// The context failure curve of the repo's recorded sessions.
    pub rot: Option<RotCurve>,
    /// Predicted peak context tokens by plan key, for the curve.
    pub ctx_tokens: BTreeMap<String, u64>,
    /// The active registry parameters applied, by name.
    pub tuned: BTreeMap<String, Value>,
}

impl RouteTuning {
    /// The `route.*` and `cost.*` parameters of `root`'s registry that are active. A parameter
    /// that is not active (promoted on too few pairs, or never) leaves today's value. An
    /// unreadable registry or a value its consumer does not take changes nothing (`tune ls`
    /// reports the file).
    pub fn from_registry(root: &Path) -> RouteTuning {
        let mut t = RouteTuning::default();
        let Ok(r) = load(root) else {
            return t;
        };
        let mut tuned = BTreeMap::new();
        let mut take = |name: &str| {
            let p = r.params.get(name)?;
            if !(p.active && accepts(name, &p.value)) {
                return None;
            }
            tuned.insert(name.to_owned(), p.value.clone());
            Some(p.value.clone())
        };
        if let Some(x) = take("route.cp_share_single").and_then(|v| v.as_f64()) {
            t.thresholds.cp_share_single = x;
        }
        if let Some(x) = take("route.min_gain").and_then(|v| v.as_f64()) {
            t.thresholds.min_gain = x;
        }
        if let Some(x) = take("route.coupling_single").and_then(|v| u32::try_from(v.as_u64()?).ok())
        {
            t.thresholds.coupling_single = x;
        }
        t.spinup_tokens = take("cost.spinup_tokens").and_then(|v| v.as_u64());
        t.merge_gate_min = take("cost.merge_gate_min").and_then(|v| v.as_f64());
        t.tuned = tuned;
        t
    }

    /// `cost` with the active `cost.*` parameters laid over it.
    pub fn apply_cost(&self, cost: &mut CostModel) {
        if let Some(n) = self.spinup_tokens {
            cost.spinup_tokens = n;
        }
        if let Some(m) = self.merge_gate_min {
            cost.merge_gate_min = m;
        }
    }
}

/// The registry's part of the config fingerprint: `None` while no parameter is active, so a
/// repo that never tuned keeps its fingerprints.
pub fn config_part(root: &Path) -> Option<String> {
    let r = load(root).ok()?;
    r.any_active().then(|| r.fingerprint())
}

/// A hash of what the boards' outcomes rest on: their events through each frozen sequence and
/// the task outcomes recorded by then.
fn outcome_source_hash(c: &Conn, boards: &[FrozenRef]) -> Result<String> {
    let mut lines = Vec::new();
    for b in boards {
        let mut st = c.prepare_cached(
            "SELECT seq, type, COALESCE(task_id, ''), data_json, at FROM events
              WHERE board_id = ?1 AND seq <= ?2 ORDER BY seq",
        )?;
        let rows = st.query_map(rusqlite::params![b.board_id, b.through_seq], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut cutoff = String::new();
        let mut seen = 0i64;
        for row in rows {
            let (seq, ty, task, data, at) = row?;
            lines.push(format!("e|{}|{seq}|{ty}|{task}|{data}", b.board_id));
            cutoff = at;
            seen = seq;
        }
        if seen < b.through_seq {
            return Err(invalid(format!(
                "board {} has no event {} (its last is {seen})",
                b.board_id, b.through_seq
            )));
        }
        let mut st = c.prepare_cached(
            "SELECT task_id, outcome, attempts, at FROM task_outcomes
              WHERE board_id = ?1 AND at <= ?2 ORDER BY task_id",
        )?;
        let rows = st.query_map(rusqlite::params![b.board_id, cutoff], |r| {
            Ok(format!(
                "o|{}|{}|{}|{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?
            ))
        })?;
        for row in rows {
            lines.push(row?);
        }
    }
    Ok(hash_hex(lines.join("\n").as_bytes()))
}

/// Puts `name` back at its default in `root`'s registry file: `(before, after, fingerprint
/// before, fingerprint after)`. A read-only parameter is refused.
pub fn revert_param(root: &Path, name: &str) -> Result<(Param, Param, String, String)> {
    let mut registry = load(root)?;
    let Some(param) = registry.param(name) else {
        return Err(BoardError::new(
            Code::NotFound,
            format!("no tuning parameter {name}"),
        ));
    };
    if param.read_only {
        return Err(invalid(format!(
            "{name} is read-only here{}",
            if name == "lint.block" {
                " (edit .thrust/lint-policy.json or run plan backtest --write-policy)"
            } else {
                ""
            }
        )));
    }
    let before = registry.fingerprint();
    let next = reverted(&param);
    if knee_model(name).is_some() {
        // A per-model knee at its default is not stored at all.
        registry.params.remove(name);
    } else {
        registry.params.insert(name.to_owned(), next.clone());
    }
    let after = registry.fingerprint();
    save(root, &registry)?;
    Ok((param, next, before, after))
}

/// What a promotion did.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Promotion {
    pub param: Param,
    pub stats: PairedStats,
    pub fingerprint_before: String,
    pub fingerprint_after: String,
}

impl Service<'_> {
    /// The manifest of `boards` frozen at `through` (`None`: each board's last event now),
    /// under `root`'s registry as it is now.
    pub fn tuning_manifest(
        &self,
        root: &Path,
        boards: &[(String, Option<i64>)],
    ) -> Result<Manifest> {
        let registry = load(root)?;
        self.read(|c| {
            let mut frozen = Vec::new();
            for (id, through) in boards {
                let seq = match through {
                    Some(s) => *s,
                    None => c.query_row(
                        "SELECT COALESCE(MAX(seq), 0) FROM events WHERE board_id = ?1",
                        [id],
                        |r| r.get(0),
                    )?,
                };
                frozen.push(FrozenRef {
                    board_id: id.clone(),
                    through_seq: seq,
                });
            }
            let outcome_source_hash = outcome_source_hash(c, &frozen)?;
            Ok(Manifest {
                boards: frozen,
                config_fingerprint: registry.fingerprint(),
                outcome_source_hash,
            })
        })
    }

    /// Promotes `name` on `ev` when `check_promotion` allows it: writes the registry and
    /// records a `tune.changed` event on the manifest's first board.
    pub fn tune_promote(&self, root: &Path, name: &str, ev: &EvidenceFile) -> Result<Promotion> {
        let mut registry = load(root)?;
        let Some(param) = registry.param(name) else {
            return Err(BoardError::new(
                Code::NotFound,
                format!("no tuning parameter {name}"),
            ));
        };
        let boards: Vec<(String, Option<i64>)> = ev
            .manifest
            .boards
            .iter()
            .map(|b| (b.board_id.clone(), Some(b.through_seq)))
            .collect();
        if boards.is_empty() {
            return Err(invalid("the evidence manifest names no board".into()));
        }
        let current = self.tuning_manifest(root, &boards)?;
        let stats = check_promotion(&param, ev, &current)
            .map_err(|r| invalid(format!("cannot promote {name}: {r}")))?;
        let before = registry.fingerprint();
        let next = promoted(&param, ev, &stats);
        registry.params.insert(name.to_owned(), next.clone());
        let after = registry.fingerprint();
        save(root, &registry)?;
        self.tune_event(&boards[0].0, &param, &next, &before, &after)?;
        Ok(Promotion {
            param: next,
            stats,
            fingerprint_before: before,
            fingerprint_after: after,
        })
    }

    /// Puts `name` back at its default ([`revert_param`]); the `tune.changed` event goes on
    /// `board` when one is given.
    pub fn tune_revert(&self, root: &Path, name: &str, board: Option<&str>) -> Result<Param> {
        let (from, next, before, after) = revert_param(root, name)?;
        if let Some(b) = board {
            self.tune_event(b, &from, &next, &before, &after)?;
        }
        Ok(next)
    }

    fn tune_event(
        &self,
        board: &str,
        from: &Param,
        to: &Param,
        before: &str,
        after: &str,
    ) -> Result<()> {
        self.tx(|tx| {
            Self::event(
                tx,
                board,
                EventType::TuneChanged,
                json!({
                    "param": to.name,
                    "from": from.effective(),
                    "to": to.effective(),
                    "source": to.source,
                    "active": to.active,
                    "evidence": to.evidence,
                    "fingerprintBefore": before,
                    "fingerprintAfter": after,
                }),
                None,
                None,
            )
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thrust_core::tuning::{Evidence, Source, registry_v1};

    fn write_registry(root: &Path, set: &[(&str, Value, bool)]) {
        let mut r = registry_v1();
        for (name, value, active) in set {
            let p = r.params[*name].clone();
            r.params.insert(
                (*name).to_owned(),
                Param {
                    value: value.clone(),
                    source: Source::Measured,
                    evidence: Some(Evidence {
                        kind: "paired".into(),
                        n: p.min_samples,
                        interval: (0.1, 0.2),
                        manifest_hash: "h".into(),
                    }),
                    active: *active,
                    ..p
                },
            );
        }
        save(root, &r).unwrap();
    }

    #[test]
    fn nothing_active_is_todays_route() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(RouteTuning::from_registry(d.path()), RouteTuning::default());
        // Promoted but not active, or active with a value the route cannot take: ignored.
        write_registry(
            d.path(),
            &[
                ("route.min_gain", json!(0.4), false),
                ("route.coupling_single", json!(0), true),
                ("cost.merge_gate_min", json!("slow"), true),
            ],
        );
        assert_eq!(RouteTuning::from_registry(d.path()), RouteTuning::default());
        // An unreadable registry changes nothing either.
        std::fs::write(d.path().join(TUNING_FILE), "{ not json").unwrap();
        assert_eq!(RouteTuning::from_registry(d.path()), RouteTuning::default());
    }

    #[test]
    fn active_parameters_replace_the_defaults_and_the_calibrated_cost() {
        let d = tempfile::tempdir().unwrap();
        write_registry(
            d.path(),
            &[
                ("route.cp_share_single", json!(0.5), true),
                ("route.min_gain", json!(0.3), true),
                ("route.coupling_single", json!(40), true),
                ("cost.spinup_tokens", json!(9_000), true),
                ("cost.merge_gate_min", json!(1.5), true),
            ],
        );
        let t = RouteTuning::from_registry(d.path());
        assert_eq!(
            (
                t.thresholds.cp_share_single,
                t.thresholds.min_gain,
                t.thresholds.coupling_single
            ),
            (0.5, 0.3, 40)
        );
        assert_eq!(t.tuned.len(), 5);
        // The history-calibrated spin-up minutes stay; the two cost parameters replace theirs.
        let mut cost = CostModel {
            spinup_min: 2.0,
            merge_gate_min: 0.04,
            ..CostModel::default()
        };
        t.apply_cost(&mut cost);
        assert_eq!(
            (cost.spinup_min, cost.spinup_tokens, cost.merge_gate_min),
            (2.0, 9_000, 1.5)
        );
        let mut same = CostModel::default();
        RouteTuning::default().apply_cost(&mut same);
        assert_eq!(same, CostModel::default());
    }
}

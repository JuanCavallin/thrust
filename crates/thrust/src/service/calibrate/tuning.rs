//! The tuning registry on disk and in the store (docs/tuning.md): `.thrust/tuning.json` in the
//! repo, frozen manifests recomputed from the board events and outcomes, and `tune.changed`
//! events. The rules are `thrust_core::tuning`'s.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use thrust_core::evlog::{EntryKind, Prediction, Subject};
use thrust_core::failures::clip;
use thrust_core::outcome::hash_hex;
use thrust_core::sim::rot::RotCurve;
use thrust_core::sim::{CostModel, RouteThresholds};
use thrust_core::tuning::{
    EvidenceFile, FrozenRef, Manifest, PairedStats, Param, Registry, accepts, check_promotion_try,
    knee_model, promoted, reverted,
};
use thrust_store::rusqlite::OptionalExtension;
use thrust_store::{Conn, EventType, rusqlite};

use crate::service::backtest::{POLICY_FILE, read_policy};
use crate::service::{BoardError, Code, Result, Service, log};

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

/// How a log entry names the eval run a promotion used, and the parameter it changed.
pub const EVAL_REF: &str = "eval-run:";
pub const TUNED_REF: &str = "tuned:";

/// The evidence of one recorded eval run, and which try of the parameter it was.
struct Recorded {
    run: String,
    nth: u32,
    evidence: EvidenceFile,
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
        self.promote_try(root, name, ev, 1)
    }

    fn promote_try(
        &self,
        root: &Path,
        name: &str,
        ev: &EvidenceFile,
        nth: u32,
    ) -> Result<Promotion> {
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
        let stats = check_promotion_try(&param, ev, &current, nth)
            .map_err(|r| invalid(format!("cannot promote {name}: {r}")))?;
        let before = registry.fingerprint();
        let next = promoted(&param, ev, &stats);
        registry.params.insert(name.to_owned(), next.clone());
        let after = registry.fingerprint();
        save(root, &registry)?;
        self.tune_event(&boards[0].0, &param, &next, &before, &after, false)?;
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
            self.tune_event(b, &from, &next, &before, &after, true)?;
        }
        Ok(next)
    }

    /// Undoes the last recorded change of `name`: back to the value it replaced, or to the
    /// default when that is not known. The event goes on the same board.
    pub fn tune_undo(&self, root: &Path, repo_root: &str, name: &str) -> Result<Param> {
        let last: Option<(String, String)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT e.board_id, e.data_json FROM events e JOIN boards b ON b.id = e.board_id
                 WHERE b.repo_root = ?1 AND e.type = 'tune.changed'
                   AND json_extract(e.data_json, '$.param') = ?2
                 ORDER BY e.at DESC, e.seq DESC LIMIT 1",
                [repo_root, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let board = last.as_ref().map(|(b, _)| b.as_str());
        let previous = last
            .as_ref()
            .and_then(|(_, d)| serde_json::from_str::<Value>(d).ok())
            .filter(|d| d["reverted"] != true)
            .and_then(|d| serde_json::from_value::<Param>(d["previous"].clone()).ok())
            .filter(|p| p.name == name && !p.read_only && p.evidence.is_some())
            .filter(|p| accepts(name, &p.value));
        let Some(previous) = previous else {
            return self.tune_revert(root, name, board);
        };
        let mut registry = load(root)?;
        let Some(from) = registry.param(name) else {
            return Err(BoardError::new(
                Code::NotFound,
                format!("no tuning parameter {name}"),
            ));
        };
        let before = registry.fingerprint();
        registry.params.insert(name.to_owned(), previous.clone());
        let after = registry.fingerprint();
        save(root, &registry)?;
        if let Some(b) = board {
            self.tune_event(b, &from, &previous, &before, &after, true)?;
        }
        Ok(previous)
    }

    /// The parameters of `repo_root` whose last recorded eval run may be promoted now.
    pub fn tune_ready(&self, root: &Path, repo_root: &str) -> Result<Vec<String>> {
        let names: Vec<String> = self.read(|c| {
            let mut q = c.prepare(
                "SELECT DISTINCT param FROM eval_runs WHERE repo_root = ?1
                   AND run_key NOT IN (SELECT run_key FROM study_runs
                       WHERE repo_root = ?1 AND commit_sha <> '')
                 ORDER BY param",
            )?;
            let v = q
                .query_map([repo_root], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(v)
        })?;
        let registry = load(root)?;
        let mut ready = Vec::new();
        for name in names {
            let (Some(param), Ok(r)) =
                (registry.param(&name), self.recorded(root, repo_root, &name))
            else {
                continue;
            };
            if check_promotion_try(&param, &r.evidence, &r.evidence.manifest, r.nth).is_ok() {
                ready.push(name);
            }
        }
        Ok(ready)
    }

    /// The evidence for `name` from its last full eval run. Every earlier run of the parameter
    /// counts as a try, whatever came of it, but for a code variant's: its scores came from other code. A screened fixture is not evidence for the
    /// candidate it screened, and a run is used once and only against the config it ran under.
    fn recorded(&self, root: &Path, repo_root: &str, name: &str) -> Result<Recorded> {
        let config = load(root)?.fingerprint();
        type Row = (String, String, f64, u32);
        let (run, value, nth, ran_under, board, rows) = self.read(|c| {
            let last: Option<(String, String)> = c
                .query_row(
                    "SELECT run_key, candidate_json FROM eval_runs
                     WHERE repo_root = ?1 AND param = ?2 AND screen = 0
                       AND run_key NOT IN (SELECT run_key FROM study_runs
                       WHERE repo_root = ?1 AND commit_sha <> '')
                     ORDER BY id DESC LIMIT 1",
                    [repo_root, name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((run, value)) = last else {
                return Err(invalid(format!("no eval run of {name} is recorded")));
            };
            let nth: u32 = c.query_row(
                "SELECT count(*) FROM (SELECT DISTINCT run_key, candidate_json FROM eval_runs
                 WHERE repo_root = ?1 AND param = ?2 AND screen = 0
                   AND run_key NOT IN (SELECT run_key FROM study_runs
                       WHERE repo_root = ?1 AND commit_sha <> ''))",
                [repo_root, name],
                |r| r.get(0),
            )?;
            let ran_under: Option<String> = c
                .query_row(
                    "SELECT config FROM study_runs WHERE repo_root = ?1 AND run_key = ?2",
                    [repo_root, run.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            let board: Option<String> = c
                .query_row(
                    "SELECT id FROM boards WHERE repo_root = ?1 AND parent_task_id IS NULL
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                    [repo_root],
                    |r| r.get(0),
                )
                .optional()?;
            let mut q = c.prepare(
                "SELECT fixture, arm, score, landed FROM eval_runs e
                 WHERE repo_root = ?1 AND param = ?2 AND run_key = ?3 AND candidate_json = ?4
                   AND screen = 0
                   AND NOT EXISTS (SELECT 1 FROM eval_runs s WHERE s.repo_root = e.repo_root
                     AND s.param = e.param AND s.candidate_json = e.candidate_json
                     AND s.fixture = e.fixture AND s.screen <> 0)
                 ORDER BY fixture, arm",
            )?;
            let rows: Vec<Row> = q
                .query_map([repo_root, name, run.as_str(), value.as_str()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            Ok((run, value, nth, ran_under, board, rows))
        })?;
        if ran_under.as_deref() != Some(config.as_str()) {
            return Err(invalid(format!(
                "eval run {run} of {name} ran under another config; its baseline is not the \
                 value in use now"
            )));
        }
        let tag = format!("{EVAL_REF}{run}");
        if log::list(self, repo_root, None, usize::MAX)?
            .iter()
            .any(|e| e.evidence.contains(&tag))
        {
            return Err(invalid(format!("eval run {run} was already used")));
        }
        let Some(board) = board else {
            return Err(invalid("no board to record the change on".into()));
        };
        let mut pairs = Vec::new();
        let (mut landed_baseline, mut landed_candidate) = (0, 0);
        // `baseline` sorts before `candidate`; a fixture with one arm is no pair.
        for w in rows.windows(2) {
            let [(f0, a0, s0, l0), (f1, a1, s1, l1)] = w else {
                continue;
            };
            if f0 == f1 && a0 == "baseline" && a1 == "candidate" {
                pairs.push((*s0, *s1));
                landed_baseline += l0;
                landed_candidate += l1;
            }
        }
        let manifest = self.tuning_manifest(root, &[(board, None)])?;
        Ok(Recorded {
            run,
            nth,
            evidence: EvidenceFile {
                value: serde_json::from_str(&value)
                    .map_err(|e| invalid(format!("eval run value: {e}")))?,
                kind: "recorded".into(),
                pairs,
                landed_baseline,
                landed_candidate,
                manifest_hash: manifest.hash(),
                manifest,
            },
        })
    }

    /// Promotes `name` on its last recorded eval run. The prediction is logged first, naming the
    /// run, so a crash in between can lose the promotion but never repeat it.
    pub fn tune_promote_recorded(
        &self,
        root: &Path,
        repo_root: &str,
        name: &str,
        by: &str,
        prediction: Prediction,
    ) -> Result<Promotion> {
        let r = self.recorded(root, repo_root, name)?;
        let registry = load(root)?;
        let Some(param) = registry.param(name) else {
            return Err(BoardError::new(
                Code::NotFound,
                format!("no tuning parameter {name}"),
            ));
        };
        check_promotion_try(&param, &r.evidence, &r.evidence.manifest, r.nth)
            .map_err(|e| invalid(format!("cannot promote {name}: {e}")))?;
        let entry = log::record(
            self,
            repo_root,
            &log::NewEntry {
                // The registry is this repository's own file.
                subject: Subject::Repo,
                kind: EntryKind::Tune,
                choice: clip(
                    &format!("Set {name} to {}", r.evidence.value),
                    log::MAX_CHOICE_CHARS,
                ),
                rejected: vec![clip(
                    &format!("keep {}", param.effective()),
                    log::MAX_REF_CHARS,
                )],
                evidence: vec![format!("{EVAL_REF}{}", r.run), format!("{TUNED_REF}{name}")],
                board_id: None,
                task_id: None,
                prediction: Some(prediction),
                by: by.to_owned(),
            },
        )?;
        match self.promote_try(root, name, &r.evidence, r.nth) {
            Ok(p) => Ok(p),
            Err(e) => {
                log::settle(self, &entry, None, None)?;
                Err(e)
            }
        }
    }

    fn tune_event(
        &self,
        board: &str,
        from: &Param,
        to: &Param,
        before: &str,
        after: &str,
        reverted: bool,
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
                    "previous": from,
                    "reverted": reverted,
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

//! `thrust tune ls | show <param> | promote <param> --evidence <file> | revert <param>
//! [--board <id>] | manifest [--board <a,b>] | propose <knob> <from> <to> --evidence <results>
//! [--board <id>] | regressions`: the tuning registry in `.thrust/tuning.json`
//! (docs/tuning.md). `ls` and `show` never open the board DB. `promote` refuses evidence that
//! the registry's rules reject; `revert` puts a parameter back at its default. Parameter names
//! and values are the registry's own words and print as they are.

use crate::cli::*;
use crate::service::calibrate::tuning::{Promotion, TUNING_FILE, load, revert_param};
use crate::service::looprun::promotion_prediction;
use crate::service::tune::{Results, live_regressions, run_results};
use thrust_core::tune::Candidate;
use thrust_core::tuning::{EvidenceFile, Param};

fn param_line(p: &Param) -> String {
    let flags = [
        (p.active, "active"),
        (!p.active, "inactive"),
        (p.read_only, "read-only"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, s)| s)
    .collect::<Vec<_>>()
    .join(", ");
    let n = p.evidence.as_ref().map_or(0, |e| e.n);
    format!(
        "{}: {} (default {}, value {}, {:?}, n={n}/{}; {flags})",
        p.name,
        p.effective(),
        p.default,
        p.value,
        p.source,
        p.min_samples
    )
}

fn promotion_line(p: &Promotion) -> String {
    format!(
        "promoted {}; mean paired gain {:.4}, interval [{:.4}, {:.4}], p {}\n  config fingerprint {} -> {}",
        param_line(&p.param),
        p.stats.mean,
        p.stats.interval.0,
        p.stats.interval.1,
        p.stats
            .p_value
            .map_or("-".to_owned(), |v| format!("{v:.4}")),
        p.fingerprint_before,
        p.fingerprint_after
    )
}

impl Cx {
    pub(in crate::cli) fn tune(&self, e: &Emit, cmd: &str) -> Out {
        let root = self.need_repo()?.toplevel.clone();
        match cmd {
            "ls" => {
                let r = load(&root)?;
                let params: Vec<&Param> = r.params.values().collect();
                e.ok(&json!({ "file": TUNING_FILE, "params": params }), || {
                    params
                        .iter()
                        .map(|p| param_line(p))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            "show" => {
                let name = self.a.need(2, "parameter")?;
                let r = load(&root)?;
                let p = r.param(name).ok_or_else(|| {
                    board_err(Code::NotFound, format!("no tuning parameter {name}"))
                })?;
                e.ok(&p, || {
                    let mut s = format!("{}\n  {}", param_line(&p), p.about);
                    if let Some(ev) = &p.evidence {
                        s.push_str(&format!(
                            "\n  evidence: {} n={} interval [{:.4}, {:.4}] manifest {}",
                            ev.kind, ev.n, ev.interval.0, ev.interval.1, ev.manifest_hash
                        ));
                    }
                    s
                })
            }
            "promote" => {
                let name = self.a.need(2, "parameter")?.to_owned();
                if self.a.has("recorded") {
                    let key = self.need_repo()?.key.clone();
                    let p = self.svc()?.tune_promote_recorded(
                        &root,
                        &key,
                        &name,
                        "user",
                        promotion_prediction(),
                    )?;
                    return e.ok(&p, || promotion_line(&p));
                }
                let file = self
                    .a
                    .nonempty("evidence")
                    .ok_or_else(|| usage("tune promote needs --evidence <file> or --recorded"))?;
                let path = resolve(&self.cwd, file);
                let text = std::fs::read_to_string(&path).map_err(|err| {
                    board_err(
                        Code::Invalid,
                        format!("cannot read {}: {err}", path.display()),
                    )
                })?;
                let ev: EvidenceFile = serde_json::from_str(&text).map_err(|err| {
                    board_err(Code::Invalid, format!("bad {}: {err}", path.display()))
                })?;
                if !db_path().exists() {
                    return Err(board_err(
                        Code::NotFound,
                        "no board database: the manifest cannot be checked",
                    ));
                }
                let p = self.svc()?.tune_promote(&root, &name, &ev)?;
                e.ok(&p, || promotion_line(&p))
            }
            "revert" => {
                let name = self.a.need(2, "parameter")?.to_owned();
                let board = if db_path().exists() {
                    let svc = self.svc()?;
                    self.board_id(&svc).ok()
                } else {
                    None
                };
                let p = if db_path().exists() {
                    self.svc()?.tune_revert(&root, &name, board.as_deref())?
                } else {
                    // No DB: nothing to record the change on, and the DB is not created.
                    revert_param(&root, &name)?.1
                };
                e.ok(&p, || format!("reverted {}", param_line(&p)))
            }
            "manifest" => {
                if !db_path().exists() {
                    return Err(board_err(Code::NotFound, "no board database"));
                }
                let svc = self.svc()?;
                let mut boards: Vec<(String, Option<i64>)> = list(self.a.value("board"))
                    .into_iter()
                    .map(|b| (b, None))
                    .collect();
                if boards.is_empty() {
                    boards.push((self.board_id(&svc)?, None));
                }
                let m = svc.tuning_manifest(&root, &boards)?;
                let out = json!({ "manifest": m, "manifestHash": m.hash() });
                e.ok(&out, || {
                    serde_json::to_string_pretty(&out).unwrap_or_default()
                })
            }
            "propose" => self.tune_propose(e, &root),
            "regressions" => {
                if !db_path().exists() {
                    return e.ok(&json!({ "changes": [] }), || {
                        "no accepted changes".to_owned()
                    });
                }
                let key = self.need_repo()?.key.clone();
                let r = live_regressions(&self.svc()?, &key)?;
                e.ok(&json!({ "changes": r }), || {
                    if r.is_empty() {
                        return "no accepted changes".to_owned();
                    }
                    r.iter()
                        .map(|x| {
                            format!(
                                "{} at {}: landed {:.0}% of {} before, {:.0}% of {} after{}",
                                x.param,
                                x.at,
                                x.before.1 * 100.0,
                                x.before.0,
                                x.after.1 * 100.0,
                                x.after.0,
                                if x.regressed { "  REGRESSION" } else { "" }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            _ => Err(usage(format!("unknown command: tune {cmd}"))),
        }
    }
}

impl Cx {
    /// `tune propose <knob> <from> <to> --evidence <results> [--board <id>]`: the loop over a
    /// replay results file; an accepted candidate is filed as a task proposal on the board.
    fn tune_propose(&self, e: &Emit, root: &std::path::Path) -> Out {
        let knob = self.a.need(2, "knob")?.to_owned();
        let num = |i: usize, what: &str| -> Result<f64, CliError> {
            self.a
                .need(i, what)?
                .trim()
                .parse::<f64>()
                .map_err(|_| usage(format!("{what} must be a number")))
        };
        let c = Candidate {
            knob,
            target: None,
            from: num(3, "from value")?,
            to: num(4, "to value")?,
        };
        let file = self
            .a
            .nonempty("evidence")
            .ok_or_else(|| usage("tune propose needs --evidence <replay results>"))?;
        let path = resolve(&self.cwd, file);
        let text = std::fs::read_to_string(&path).map_err(|err| {
            board_err(
                Code::Invalid,
                format!("cannot read {}: {err}", path.display()),
            )
        })?;
        let results: Results = serde_json::from_str(&text)
            .map_err(|err| board_err(Code::Invalid, format!("bad {}: {err}", path.display())))?;
        let report = run_results(root, &c, &results)?;
        let proposal = if report.accepted && db_path().exists() {
            let svc = self.svc()?;
            let board = self.board_id(&svc)?;
            svc.tune_file(&board, &report)?
        } else {
            None
        };
        let out = json!({ "report": report, "proposal": proposal.as_ref().map(|p| &p.id) });
        e.ok(&out, || {
            if let Some(why) = &report.rejected {
                return format!("rejected before scoring: {why}");
            }
            let mut s = match &report.outcome {
                Some(o) => {
                    let held = o.held_out.as_ref().map_or("not run (behind on the tuning part)".to_owned(), |h| {
                        format!(
                            "n={} mean {:.4} interval [{:.4}, {:.4}]",
                            h.stats.n, h.stats.mean, h.stats.interval.0, h.stats.interval.1
                        )
                    });
                    format!(
                        "{} {} -> {}: tuning part {} tasks in {} stages, mean gain {:.4}; held-out {held}",
                        o.candidate.knob,
                        o.candidate.from,
                        o.candidate.to,
                        o.staged.used,
                        o.staged.stages,
                        o.staged.mean_gain
                    )
                }
                None => String::new(),
            };
            if !report.protected_changed.is_empty() {
                s.push_str(&format!(
                    "\nprotected test files changed during the replay: {}",
                    report.protected_changed.join(", ")
                ));
            }
            s.push_str(match (&proposal, report.accepted) {
                (Some(_), _) => "\naccepted: filed as a task proposal (not applied)",
                (None, true) => "\naccepted, but no board DB to file the proposal on",
                (None, false) => "\nnot accepted: no proposal",
            });
            s
        })
    }
}

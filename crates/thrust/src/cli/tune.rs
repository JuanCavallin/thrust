//! `thrust tune ls | show <param> | promote <param> --evidence <file> | revert <param>
//! [--board <id>] | manifest [--board <a,b>]`: the tuning registry in `.thrust/tuning.json`
//! (docs/tuning.md). `ls` and `show` never open the board DB. `promote` refuses evidence that
//! the registry's rules reject; `revert` puts a parameter back at its default. Parameter names
//! and values are the registry's own words and print as they are.

use crate::cli::*;
use crate::service::calibrate::tuning::{TUNING_FILE, load, revert_param};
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
                let p = r.params.get(name).ok_or_else(|| {
                    board_err(Code::NotFound, format!("no tuning parameter {name}"))
                })?;
                e.ok(p, || {
                    let mut s = format!("{}\n  {}", param_line(p), p.about);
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
                let file = self
                    .a
                    .nonempty("evidence")
                    .ok_or_else(|| usage("tune promote needs --evidence <file>"))?;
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
                e.ok(&p, || {
                    format!(
                        "promoted {}; mean paired gain {:.4}, interval [{:.4}, {:.4}], p {}\n  config fingerprint {} -> {}",
                        param_line(&p.param),
                        p.stats.mean,
                        p.stats.interval.0,
                        p.stats.interval.1,
                        p.stats.p_value.map_or("-".to_owned(), |v| format!("{v:.4}")),
                        p.fingerprint_before,
                        p.fingerprint_after
                    )
                })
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
            _ => Err(usage(format!("unknown command: tune {cmd}"))),
        }
    }
}

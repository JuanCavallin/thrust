//! `thrust gate review [--since <dur>]` (the calls the tiered gate judged, for a person to
//! confirm or overrule) and `thrust gate rules [rm <id>]` (the learned rules of this repo).
//! `gate refusals` lives in `cli/mod.rs`.
//!
//! Review groups by command shape ([`crate::gate::rules::shape`]): the contained runs (T2) of
//! this repo with their clean runs and strikes, and the shell calls the gate refused (T3, from
//! the refusal record). Shapes seen in the most sessions come first: they are the candidates
//! worth a rule. Shapes and commands are a worker's text, shown only inside the untrusted block.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use thrust_core::scope::Scope;
use thrust_store::rusqlite;

use crate::cli::output::{Cap, untrusted};
use crate::cli::*;
use crate::gate::rules;
use crate::gate::shell::Dialect;
use crate::hooks::refusals;

/// The T2 runs of one shape.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunGroup {
    shape: String,
    runs: i64,
    clean: i64,
    strikes: i64,
    tasks: i64,
    sessions: i64,
    last_at: String,
    /// The rule kept under this shape: `allow`, `deny`, or `revoked`.
    rule: Option<String>,
    rule_id: Option<i64>,
    /// No rule yet, no strike, and a shape a rule could allow.
    candidate: bool,
}

/// The T3 refusals of one shape.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DenyGroup {
    shape: String,
    count: usize,
    sessions: usize,
    headless: usize,
    example: String,
    last_at: String,
}

/// One row of `gate_rules`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RuleRow {
    id: i64,
    shape: String,
    verdict: String,
    source: String,
    clean_runs: i64,
    tasks: i64,
    strikes: i64,
    provenance: serde_json::Value,
    created_at: String,
    revoked_at: Option<String>,
}

fn store_err(e: impl std::fmt::Display) -> CliError {
    board_err(Code::Unavailable, e.to_string())
}

impl Cx {
    pub(super) fn gate(&self, e: &Emit, cmd: &str) -> Out {
        match cmd {
            "review" => {
                let window = self.a.nonempty("since").unwrap_or("7d");
                let Some(dur) = refusals::parse_since(window) else {
                    return Err(usage(format!("--since {window}: use 30m, 12h or 7d")));
                };
                self.gate_review(e, window, dur)
            }
            "rules" => match self.a.pos.get(2).map(String::as_str) {
                None => self.gate_rules(e),
                Some("rm") => {
                    let id = self.a.need(3, "rule id")?;
                    let Ok(id) = id.parse::<i64>() else {
                        return Err(usage(format!("rule id {id} is not a number")));
                    };
                    self.gate_rules_rm(e, id)
                }
                Some(other) => Err(usage(format!("unknown command: gate rules {other}"))),
            },
            _ => Err(usage(format!("unknown command: gate {cmd}"))),
        }
    }

    fn gate_review(&self, e: &Emit, window: &str, dur: std::time::Duration) -> Out {
        let repo = self.need_repo()?.clone();
        let cutoff = jiff::SignedDuration::try_from(dur)
            .ok()
            .and_then(|d| crate::clock::Clock::now().checked_sub(d).ok());
        let since = cutoff
            .map(crate::clock::iso)
            .unwrap_or_else(|| "0000".to_owned());
        let svc = self.svc()?;
        let (mut runs, ruled) = svc
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT shape, COUNT(*), COALESCE(SUM(outcome = 'clean'), 0),
                            COALESCE(SUM(outcome = 'strike'), 0), COUNT(DISTINCT task_id),
                            COUNT(DISTINCT session_id), MAX(at)
                       FROM gate_runs WHERE repo_key = ?1 AND tier = 'T2' AND at >= ?2
                      GROUP BY shape",
                )?;
                let runs = st
                    .query_map([repo.key.as_str(), since.as_str()], |r| {
                        Ok(RunGroup {
                            shape: r.get(0)?,
                            runs: r.get(1)?,
                            clean: r.get(2)?,
                            strikes: r.get(3)?,
                            tasks: r.get(4)?,
                            sessions: r.get(5)?,
                            last_at: r.get(6)?,
                            rule: None,
                            rule_id: None,
                            candidate: false,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut st = c.prepare(
                    "SELECT shape, id, verdict, revoked_at IS NOT NULL FROM gate_rules
                      WHERE repo_key = ?1",
                )?;
                let ruled = st
                    .query_map([repo.key.as_str()], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            (
                                r.get::<_, i64>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, bool>(3)?,
                            ),
                        ))
                    })?
                    .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
                Ok((runs, ruled))
            })
            .map_err(CliError::Board)?;
        for g in &mut runs {
            if let Some((id, verdict, revoked)) = ruled.get(&g.shape) {
                g.rule_id = Some(*id);
                g.rule = Some(if *revoked {
                    "revoked".to_owned()
                } else {
                    verdict.clone()
                });
            }
            g.candidate = g.rule.is_none() && g.strikes == 0 && rules::promotable(&g.shape);
        }
        // Repeat count across sessions first (the shapes worth a rule), then volume.
        runs.sort_by(|a, b| {
            (b.sessions, b.runs, &b.last_at).cmp(&(a.sessions, a.runs, &a.last_at))
        });

        // T3: the shell calls the gate refused, shaped as if no path were in scope.
        let empty = Scope::parse::<&str>(&[], repo.fold_case).map_err(store_err)?;
        let mut denies: BTreeMap<String, (DenyGroup, BTreeSet<String>)> = BTreeMap::new();
        for r in refusals::read(&db_path()) {
            if !matches!(r.kind, refusals::Kind::Denied | refusals::Kind::Unsure)
                || !matches!(r.tool.as_str(), "Bash" | "PowerShell")
                || cutoff.is_some_and(|c| crate::clock::parse_iso(&r.at).is_none_or(|t| t < c))
            {
                continue;
            }
            let d = if r.tool == "PowerShell" {
                Dialect::PowerShell
            } else {
                Dialect::Bash
            };
            let shape = rules::shape_of_command(&r.input, d, &empty, &repo.toplevel)
                .unwrap_or_else(|_| format!("<unshaped> {}", r.program()));
            let (g, sessions) = denies.entry(shape.clone()).or_insert_with(|| {
                (
                    DenyGroup {
                        shape,
                        count: 0,
                        sessions: 0,
                        headless: 0,
                        example: String::new(),
                        last_at: String::new(),
                    },
                    BTreeSet::new(),
                )
            });
            g.count += 1;
            g.headless += usize::from(r.headless);
            sessions.insert(r.session.clone());
            g.sessions = sessions.len();
            if r.at >= g.last_at {
                g.last_at.clone_from(&r.at);
                g.example.clone_from(&r.input);
            }
        }
        let mut denies: Vec<DenyGroup> = denies.into_values().map(|(g, _)| g).collect();
        denies.sort_by(|a, b| {
            (b.sessions, b.count, &b.last_at).cmp(&(a.sessions, a.count, &a.last_at))
        });

        let strikes: i64 = runs.iter().map(|g| g.strikes).sum();
        let total: i64 = runs.iter().map(|g| g.runs).sum();
        let refused: usize = denies.iter().map(|g| g.count).sum();
        let value = serde_json::json!({
            "since": window,
            "repo": repo.key,
            "runs": total,
            "strikes": strikes,
            "refused": refused,
            "contained": runs,
            "denied": denies,
        });
        e.ok(&value, || {
            let mut out = vec![format!(
                "gate review, last {window}: {total} contained runs ({strikes} strikes) in {} shapes; {refused} refused shell calls in {} shapes",
                runs.len(),
                denies.len()
            )];
            let items: Vec<String> = runs
                .iter()
                .map(|g| {
                    let rule = match (&g.rule, g.rule_id) {
                        (Some(r), Some(id)) => format!("; rule {id} {r}"),
                        _ if g.candidate => "; candidate".to_owned(),
                        _ => String::new(),
                    };
                    format!(
                        "{} -- {} runs ({} clean, {} strikes), {} tasks, {} sessions{rule}",
                        g.shape, g.runs, g.clean, g.strikes, g.tasks, g.sessions
                    )
                })
                .collect();
            if !items.is_empty() {
                out.push("contained (T2), by shape:".to_owned());
                out.push(untrusted(&items, Cap::ALL));
            }
            let items: Vec<String> = denies
                .iter()
                .map(|g| {
                    format!(
                        "{} -- {} refused ({} headless), {} sessions -- e.g. {}",
                        g.shape, g.count, g.headless, g.sessions, g.example
                    )
                })
                .collect();
            if !items.is_empty() {
                out.push("refused (T3), by shape:".to_owned());
                out.push(untrusted(
                    &items,
                    Cap {
                        item: 600,
                        max_items: 50,
                    },
                ));
            }
            out.join("\n")
        })
    }

    fn gate_rules(&self, e: &Emit) -> Out {
        let repo = self.need_repo()?.key.clone();
        let svc = self.svc()?;
        let rows = svc
            .read(|c| {
                let mut st = c.prepare(
                    "SELECT id, shape, verdict, source, clean_runs, tasks, strikes,
                            provenance_json, created_at, revoked_at
                       FROM gate_rules WHERE repo_key = ?1 ORDER BY id",
                )?;
                let rows = st
                    .query_map([repo.as_str()], |r| {
                        Ok(RuleRow {
                            id: r.get(0)?,
                            shape: r.get(1)?,
                            verdict: r.get(2)?,
                            source: r.get(3)?,
                            clean_runs: r.get(4)?,
                            tasks: r.get(5)?,
                            strikes: r.get(6)?,
                            provenance: serde_json::from_str(&r.get::<_, String>(7)?)
                                .unwrap_or(serde_json::Value::Null),
                            created_at: r.get(8)?,
                            revoked_at: r.get(9)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .map_err(CliError::Board)?;
        let active = rows.iter().filter(|r| r.revoked_at.is_none()).count();
        let value = serde_json::json!({ "repo": repo, "active": active, "rules": rows });
        e.ok(&value, || {
            let head = format!(
                "gate rules: {active} active, {} revoked",
                rows.len() - active
            );
            let items: Vec<String> = rows
                .iter()
                .map(|r| {
                    let state = match &r.revoked_at {
                        Some(at) => format!("revoked {at}"),
                        None => r.verdict.clone(),
                    };
                    format!(
                        "{} {state} -- {} -- {} clean, {} tasks, {} strikes, {} since {}",
                        r.id, r.shape, r.clean_runs, r.tasks, r.strikes, r.source, r.created_at
                    )
                })
                .collect();
            let body = untrusted(&items, Cap::ALL);
            if body.is_empty() {
                head
            } else {
                format!("{head}\n{body}")
            }
        })
    }

    fn gate_rules_rm(&self, e: &Emit, id: i64) -> Out {
        let repo = self.need_repo()?.key.clone();
        let svc = self.svc()?;
        let changed = svc
            .tx(|tx| {
                let at = tx.now();
                Ok(tx.execute(
                    "UPDATE gate_rules SET revoked_at = ?1
                      WHERE id = ?2 AND repo_key = ?3 AND revoked_at IS NULL",
                    rusqlite::params![at, id, repo],
                )?)
            })
            .map_err(CliError::Board)?;
        if changed == 0 {
            return Err(board_err(
                Code::NotFound,
                format!("no active gate rule {id} in this repository"),
            ));
        }
        e.ok(&serde_json::json!({ "id": id, "revoked": true }), || {
            format!("gate rule {id} revoked: its shape goes back to the contained run (T2)")
        })
    }
}

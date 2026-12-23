//! `thrust log ls [--subject repo|thrust] [--limit <n>] | show <id> | export`: the evidence
//! log. Read only: entries are written and settled by thrust itself, and without a DB nothing
//! is created.
//!
//! Choices, options and lessons may quote plans and tool output, so the text output shows them
//! only inside `<untrusted-board-content>`. `export` prints Markdown for a person to keep and
//! escapes `<` the same way.

use thrust_core::evlog::Subject;

use crate::cli::*;
use crate::service::log::{self, Entry};

const LS_CHARS: usize = 400;
const LS_ITEMS: usize = 50;

impl Cx {
    pub(in crate::cli) fn log(&self, e: &Emit) -> Out {
        let action = self.a.pos.get(1).map_or("ls", String::as_str);
        let entries = |limit: usize| -> std::result::Result<Vec<Entry>, CliError> {
            let subject = match self.a.nonempty("subject") {
                None => None,
                Some(s) => {
                    Some(Subject::parse(s).ok_or_else(|| usage("--subject is repo or thrust"))?)
                }
            };
            if !db_path().exists() {
                return Ok(Vec::new());
            }
            let repo = self
                .repo_key()?
                .ok_or_else(|| usage("run this in a repository"))?;
            Ok(log::list(&self.svc()?, &repo, subject, limit)?)
        };
        match action {
            "ls" => {
                let limit = match self.a.nonempty("limit") {
                    None => LS_ITEMS,
                    Some(n) => n
                        .parse::<usize>()
                        .ok()
                        .filter(|n| (1..=1000).contains(n))
                        .ok_or_else(|| usage("--limit is 1-1000"))?,
                };
                let all = entries(limit)?;
                e.ok(&json!({ "entries": all }), || ls_text(&all, limit))
            }
            "show" => {
                let id = self.a.need(2, "id")?.to_owned();
                let found = if db_path().exists() {
                    log::get(&self.svc()?, &id)?
                } else {
                    None
                };
                let found = found.ok_or_else(|| usage(format!("no log entry {id}")))?;
                e.ok(&json!({ "entry": found }), || {
                    untrusted(
                        &[markdown(&found)],
                        Cap {
                            max_items: 1,
                            item: 8_000,
                        },
                    )
                })
            }
            "export" => {
                let mut all = entries(usize::MAX)?;
                all.reverse();
                let text = format!(
                    "# Evidence log\n\n{}",
                    all.iter().map(markdown).collect::<Vec<_>>().join("\n")
                )
                .replace('<', "&lt;");
                e.ok(&json!({ "markdown": text }), || text.clone())
            }
            other => Err(usage(format!("unknown log command {other}"))),
        }
    }
}

/// `at_most 0 by landings:10`, then the outcome.
fn prediction(e: &Entry) -> Option<String> {
    let p = e.prediction()?;
    let mut s = format!(
        "{} {} {} by {}",
        p.metric,
        p.direction.as_str(),
        p.threshold,
        p.check
    );
    if let Some(v) = e.verdict {
        s.push_str(&format!(
            ": {} ({})",
            v.as_str(),
            e.result
                .map_or("not measured".to_owned(), |r| r.to_string())
        ));
    }
    Some(s)
}

fn ls_text(all: &[Entry], limit: usize) -> String {
    if all.is_empty() {
        return "no log entries".to_owned();
    }
    let items: Vec<String> = all
        .iter()
        .map(|e| {
            let mut s = format!(
                "{} {} {}/{}: {}",
                e.id,
                e.created_at.get(..10).unwrap_or(&e.created_at),
                e.subject.as_str(),
                e.kind.as_str(),
                e.choice
            );
            if let Some(p) = prediction(e) {
                s.push_str(&format!(" | expects {p}"));
            }
            if let Some(l) = &e.lesson {
                s.push_str(&format!(" | lesson: {l}"));
            }
            s
        })
        .collect();
    format!(
        "{} log entries\n{}",
        all.len(),
        untrusted(
            &items,
            Cap {
                max_items: limit,
                item: LS_CHARS
            }
        )
    )
}

fn markdown(e: &Entry) -> String {
    let mut s = format!(
        "## {} {} {}\n\n{}\n\n- id: {}\n- by: {}\n",
        e.created_at.get(..10).unwrap_or(&e.created_at),
        e.subject.as_str(),
        e.kind.as_str(),
        e.choice,
        e.id,
        e.created_by
    );
    let mut line = |k: &str, v: Option<String>| {
        if let Some(v) = v {
            s.push_str(&format!("- {k}: {v}\n"));
        }
    };
    line("board", e.board_id.clone());
    line("task", e.task_id.clone());
    for r in &e.rejected {
        line("rejected", Some(r.clone()));
    }
    for r in &e.evidence {
        line("evidence", Some(r.clone()));
    }
    line("prediction", prediction(e));
    line("lesson", e.lesson.clone());
    s
}

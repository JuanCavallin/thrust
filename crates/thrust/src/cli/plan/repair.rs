//! `thrust plan repair`: mechanical fixes (spec 4), then the repaired plan's `check_plan` result;
//! `--write` rewrites the file.
//!
//! Exit 0 when the repaired plan passes `plan check`, else 1. `--write` rewrites the file only
//! when there was a fix (`--allow-overlap` leaves tasks that write the same files unordered), as pretty JSON in the object form (`{"request", ..., "tasks"}`) with LF
//! endings. Fixes and problems name task keys from the file, so the text form prints them only
//! inside the untrusted block.

use crate::cli::*;
use crate::service::calibrate::repair_out;

impl Cx {
    pub(in crate::cli) fn plan_repair(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let label = file.display().to_string();
        let text = std::fs::read_to_string(&file).map_err(|e| {
            board_err(
                Code::Invalid,
                format!("Cannot read {label}: {}", io_text(&e)),
            )
        })?;
        let fold_case = self.fold_case();
        let mechanical = thrust_core::plan::parse_plan_file_lenient(&text)
            .map(|plan| repair_out(plan, fold_case, self.a.has("allow-overlap")));
        let candidate = if !mechanical.as_ref().is_ok_and(|r| r.check.ok)
            && std::env::var_os("THRUST_PLANNER_SIDECAR").is_some()
        {
            super::sidecar::draft(
                &format!(
                    "Repair this thrust plan. Preserve its request, verification commands and scopes wherever possible.\n\n{text}"
                ),
                fold_case,
            )
        } else {
            None
        };
        let mut r = if let Some(plan) = &candidate {
            let checked = thrust_core::plan::parse_plan_file(&plan.to_string())
                .expect("checked sidecar draft");
            crate::service::calibrate::RepairOut {
                check: thrust_core::plan::check_plan(&checked.tasks, fold_case),
                plan: checked,
                fixes: vec![thrust_core::repair::Fix {
                    key: None,
                    what: "received a valid sidecar draft".to_owned(),
                }],
                written: false,
            }
        } else {
            mechanical.map_err(|e| board_err(Code::Invalid, e.message_for(&label)))?
        };
        if self.a.has("write") && !r.fixes.is_empty() {
            let mut text = match &candidate {
                Some(draft) => serde_json::to_string_pretty(draft),
                None => serde_json::to_string_pretty(&r.plan),
            }
            .expect("a plan serializes");
            text.push('\n');
            std::fs::write(&file, text).map_err(|err| {
                board_err(
                    Code::Unavailable,
                    format!("cannot write {}: {}", file.display(), io_text(&err)),
                )
            })?;
            r.written = true;
        }
        let code = if r.check.ok { 0 } else { 1 };
        e.with(
            &r,
            || {
                let n = r.plan.tasks.len();
                let mut lines = vec![match r.fixes.len() {
                    0 => "plan repair: nothing to fix".to_owned(),
                    1 => "plan repair: 1 fix".to_owned(),
                    k => format!("plan repair: {k} fixes"),
                }];
                lines.push(if r.check.ok {
                    let waves = r.check.waves.as_ref().map_or(0, Vec::len);
                    format!("repaired plan ok: {n} tasks in {waves} waves")
                } else {
                    format!("repaired plan invalid: {} problems", r.check.problems.len())
                });
                if r.written {
                    lines.push(format!("wrote {}", file.display()));
                }
                let mut items: Vec<String> = r
                    .fixes
                    .iter()
                    .map(|f| match &f.key {
                        Some(k) => format!("fix {k}: {}", f.what),
                        None => format!("fix: {}", f.what),
                    })
                    .collect();
                items.extend(
                    r.check
                        .problems
                        .iter()
                        .map(|p| format!("{}: {}", problem_code(p), p.message)),
                );
                if !items.is_empty() {
                    lines.push(untrusted(&items, output::Cap::ALL));
                }
                lines.join("\n")
            },
            code,
        )
    }
}

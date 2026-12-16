//! `thrust plan repair`: mechanical fixes (spec 4), then the repaired plan's `check_plan` result;
//! `--write` rewrites the file.
//!
//! Exit 0 when the repaired plan passes `plan check`, else 1. `--write` rewrites the file only
//! when there was a fix, as pretty JSON in the object form (`{"request", ..., "tasks"}`) with LF
//! endings. Fixes and problems name task keys from the file, so the text form prints them only
//! inside the untrusted block.

use crate::cli::*;
use crate::service::calibrate::repair_out;

/// `load_plan`, except an empty `workflowId` parses so repair can default it. `plan check`
/// keeps refusing it.
fn load_plan_for_repair(path: &std::path::Path) -> Result<thrust_core::plan::PlanFile, CliError> {
    let label = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| {
        board_err(
            Code::Invalid,
            format!("Cannot read {label}: {}", io_text(&e)),
        )
    })?;
    thrust_core::plan::parse_plan_file_lenient(&text)
        .map_err(|e| board_err(Code::Invalid, e.message_for(&label)))
}

impl Cx {
    pub(in crate::cli) fn plan_repair(&self, e: &Emit) -> Out {
        let file = resolve(&self.cwd, self.a.need(2, "plan file")?);
        let plan = load_plan_for_repair(&file)?;
        let mut r = repair_out(plan, self.fold_case());
        if self.a.has("write") && !r.fixes.is_empty() {
            let mut text = serde_json::to_string_pretty(&r.plan).expect("a plan serializes");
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

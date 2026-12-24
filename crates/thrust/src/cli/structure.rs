//! `thrust structure check [--base <rev>] [--all] [--json]`: judges the working tree against
//! `.thrust/structure.json`. It reads only and never opens the board DB.
//!
//! JSON: `{ "v": 1, "mode", "base", "ok", "findings" }`. A finding's `actual` and `base` are
//! line counts for size rules, but violation counts for `COMMENT_TOO_LONG` and
//! `FORBIDDEN_IMPORT`.

use thrust_core::structure::{Finding, Level, STRUCTURE_FILE};

use crate::cli::*;
use crate::service::structure;

impl Cx {
    pub(in crate::cli) fn structure_check(&self, e: &Emit) -> Out {
        let all = self.a.has("all");
        let base = self.a.value("base");
        if all && base.is_some() {
            return Err(usage("--all takes no --base"));
        }
        let root = &self.need_repo()?.toplevel;
        let guide = structure::load(root).map_err(|msg| {
            // The message quotes keys of the file.
            let msg = if e.json {
                msg
            } else {
                untrusted(&[msg], Cap::ALL)
            };
            board_err(Code::Invalid, msg)
        })?;
        let Some(guide) = guide else {
            let value = json!({
                "v": 1, "mode": null, "base": null, "ok": true, "findings": [],
            });
            return e.ok(&value, || format!("no {STRUCTURE_FILE}: nothing to check"));
        };
        let git = Git::new(root);
        let (base, findings) = if all {
            (None, structure::survey_worktree(&git, &guide)?)
        } else {
            let base = structure::base_of(&git, base)?;
            let head = structure::head_with_changes(&git)?;
            let findings = structure::check_revs(&git, &guide, &base, &head)?;
            (Some(base), findings)
        };
        let ok = all || findings.iter().all(|f| f.level != Level::Fail);
        let value = json!({
            "v": 1, "mode": guide.mode, "base": base, "ok": ok, "findings": findings,
        });
        e.with(
            &value,
            || findings_text(&findings, base.as_deref()),
            i32::from(!ok),
        )
    }
}

fn findings_text(findings: &[Finding], base: Option<&str>) -> String {
    let against = base.map_or(String::new(), |b| {
        format!(" against {}", b.get(..12).unwrap_or(b))
    });
    if findings.is_empty() {
        let new = if base.is_some() { "new " } else { "" };
        return format!("structure: no {new}violations{against}");
    }
    let items: Vec<String> = findings
        .iter()
        .map(|f| {
            let level = match f.level {
                Level::Fail => "fail",
                Level::Warn => "warn",
            };
            format!("{level} {}: {}", f.rule.as_str(), f.message)
        })
        .collect();
    format!(
        "structure: {} findings{against}\n{}",
        findings.len(),
        untrusted(&items, Cap::ALL)
    )
}

//! `thrust task scope-request <id> --path <path> --kind <kind> --why <text>` and
//! `thrust task sibling-diff <id> [--path <path>]`: a worker asks to write a path outside its
//! scope, and reads what the task that owns a path has changed. The work is
//! [`crate::service::scope`]'s.

use crate::cli::*;
use crate::service::scope;

/// The change kinds a scope request names (`thrust_core::scoperoute::ChangeKind`).
const KINDS: [&str; 4] = ["mechanical", "additive", "modifying", "breaking"];

fn shown(v: &Value) -> String {
    untrusted(&[v.to_string()], Cap::ALL)
}

impl Cx {
    pub(super) fn task_scope_request(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "task id")?.to_owned();
        let path = self
            .a
            .nonempty("path")
            .ok_or_else(|| usage("--path <path> is required"))?;
        let kind = self
            .a
            .nonempty("kind")
            .ok_or_else(|| usage("--kind mechanical|additive|modifying|breaking is required"))?;
        if !KINDS.contains(&kind) {
            return Err(usage(format!(
                "unknown --kind {kind}: mechanical, additive, modifying or breaking"
            )));
        }
        let why = self
            .a
            .nonempty("why")
            .ok_or_else(|| usage("--why <text> is required"))?;
        let v = scope::scope_request(&self.svc()?, &id, path, kind, why)?;
        e.ok(&v, || shown(&v))
    }

    pub(super) fn task_sibling_diff(&self, e: &Emit) -> Out {
        let id = self.a.need(2, "task id")?.to_owned();
        let v = scope::sibling_diff(&self.svc()?, &id, self.a.nonempty("path"))?;
        e.ok(&v, || shown(&v))
    }
}

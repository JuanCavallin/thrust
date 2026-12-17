//! `thrust check test|build|lint [--task <id>] [--filter <text>]` and
//! `thrust check output <handle> [--failure <n>] [--page <n>]`: a worker runs one of the repo's
//! commands (`.thrust/commands.json`) and pages through its output. The work is
//! [`crate::service::check`]'s.

use crate::cli::*;
use crate::service::check;

/// The kinds `thrust check` runs.
const KINDS: [&str; 3] = ["test", "build", "lint"];

/// A JSON result as human output: the service's strings can quote the repo and other sessions.
fn shown(v: &Value) -> String {
    untrusted(&[v.to_string()], Cap::ALL)
}

/// A positive count flag (`--failure 2`); `None` when absent.
fn count(a: &Args, flag: &str) -> Result<Option<usize>, CliError> {
    match a.nonempty(flag) {
        None => Ok(None),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Ok(Some(n)),
            _ => Err(usage(format!("--{flag} must be a positive integer"))),
        },
    }
}

impl Cx {
    /// The task a check runs for: `--task`, else the one task the session holds.
    fn check_task(&self, svc: &Service<'_>) -> Result<String, CliError> {
        if let Some(id) = self.a.nonempty("task") {
            return Ok(id.to_owned());
        }
        let sid = self
            .a
            .nonempty("session")
            .ok_or_else(|| usage("--task <id> is required"))?;
        let key = self.repo_key()?;
        let role = svc.role_of(sid, key.as_deref())?;
        match role.own_tasks.as_slice() {
            [one] => Ok(one.clone()),
            _ => Err(usage(
                "--task <id> is required: this session holds no task, or several",
            )),
        }
    }

    pub(super) fn check(&self, e: &Emit) -> Out {
        let kind = self.a.need(1, "check kind (test, build or lint)")?;
        if !KINDS.contains(&kind) {
            return Err(usage(format!(
                "unknown check kind {kind}: test, build or lint"
            )));
        }
        let svc = self.svc()?;
        let task = self.check_task(&svc)?;
        let v = check::run_check(&svc, &task, kind, self.a.nonempty("filter"))?;
        e.ok(&v, || shown(&v))
    }

    pub(super) fn check_output(&self, e: &Emit) -> Out {
        let handle = self.a.need(2, "check output handle")?.to_owned();
        let failure = count(&self.a, "failure")?;
        let page = count(&self.a, "page")?;
        let v = check::check_output(&self.svc()?, &handle, failure, page)?;
        e.ok(&v, || shown(&v))
    }
}

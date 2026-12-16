//! `thrust plan subplan`: the holder of a deferred task submits its children; the sub-plan gate
//! decides, and a pass creates the child board and blocks the parent until it settles (spec 6).
//!
//! Exit 0 when accepted or degraded (the task goes on either way), 1 when rejected with one more
//! submission allowed.

use thrust_core::subplan::SubplanIssue;

use crate::cli::*;
use crate::service::nest::SubplanOutcome;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SubplanOut<'a> {
    outcome: &'static str,
    task_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    board: Option<NestedView<'a>>,
    issues: &'a [SubplanIssue],
}

/// `  <CODE>` per issue, then the messages (they quote plan keys and globs) in one block.
fn issue_lines(issues: &[SubplanIssue]) -> Vec<String> {
    let mut lines: Vec<String> = issues
        .iter()
        .map(|i| {
            let code = serde_json::to_value(i.code)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            format!("  {code}")
        })
        .collect();
    let messages: Vec<String> = issues.iter().map(|i| i.message.clone()).collect();
    lines.push(untrusted(&messages, Cap::ALL));
    lines
}

impl Cx {
    /// `plan subplan <taskId> <file>`.
    pub(in crate::cli) fn plan_subplan(&self, e: &Emit) -> Out {
        let task_id = self.a.need(2, "task id")?.to_owned();
        let file = resolve(&self.cwd, self.a.need(3, "plan file")?);
        let sid = self.session()?;
        let repo = self.need_repo()?.clone();
        let plan = load_plan(&file)?;
        let svc = self.svc()?;
        let outcome = svc.submit_subplan(&repo, &sid, &task_id, &plan)?;
        let none: &[SubplanIssue] = &[];
        match &outcome {
            SubplanOutcome::Accepted { board } => {
                let nest = svc.nesting(&board.board.id)?;
                let value = SubplanOut {
                    outcome: "accepted",
                    task_id: &task_id,
                    board: Some(NestedView::new(board, &nest)),
                    issues: none,
                };
                e.ok(&value, || {
                    format!(
                        "sub-plan accepted: task {task_id} is blocked until board:{}\n{}",
                        board.board.id,
                        nested_summary(board, &nest)
                    )
                })
            }
            SubplanOutcome::Rejected { issues } => {
                let value = SubplanOut {
                    outcome: "rejected",
                    task_id: &task_id,
                    board: None,
                    issues,
                };
                e.with(
                    &value,
                    || {
                        let mut out =
                            vec!["sub-plan rejected (one more submission is allowed):".to_owned()];
                        out.extend(issue_lines(issues));
                        out.join("\n")
                    },
                    1,
                )
            }
            SubplanOutcome::Degraded { issues } => {
                let value = SubplanOut {
                    outcome: "degraded",
                    task_id: &task_id,
                    board: None,
                    issues,
                };
                e.ok(&value, || {
                    let mut out = vec![format!(
                        "sub-plan rejected again: expansion degraded; task {task_id} proceeds as \
                         one task"
                    )];
                    out.extend(issue_lines(issues));
                    out.join("\n")
                })
            }
        }
    }
}

//! `thrust plan reeval`: builds the board snapshot, runs the re-evaluation policy and prints its
//! actions; `--apply` (planner) records and applies them (spec 6).
//!
//! `--trigger` is `landed:<task>`, `red:<task>`, `blocked:<task>`, `stalled:<task>:<minutes>` or
//! `proposalAccepted:<task>`; without one only the deferred tasks are re-scanned.

use thrust_core::reeval::{Action, Trigger};

use crate::cli::*;

fn parse_trigger(s: &str) -> Result<Trigger, CliError> {
    let bad = || {
        usage(format!(
            "bad --trigger {s}: want landed:<task>, red:<task>, blocked:<task>, \
             stalled:<task>:<minutes> or proposalAccepted:<task>"
        ))
    };
    let (kind, rest) = s.split_once(':').ok_or_else(bad)?;
    if rest.is_empty() {
        return Err(bad());
    }
    let task = rest.to_owned();
    Ok(match kind {
        "landed" => Trigger::Landed { task },
        "red" => Trigger::Red { task },
        "blocked" => Trigger::Blocked { task },
        "proposalAccepted" => Trigger::ProposalAccepted { task },
        "stalled" => {
            let (task, minutes) = rest.rsplit_once(':').ok_or_else(bad)?;
            let minutes: u32 = minutes.parse().map_err(|_| bad())?;
            if task.is_empty() {
                return Err(bad());
            }
            Trigger::Stalled {
                task: task.to_owned(),
                minutes,
            }
        }
        _ => return Err(bad()),
    })
}

fn action_line(a: &Action) -> String {
    match a {
        Action::Expand { task } => format!("  expand    {task}: sub-plan first"),
        Action::Resplit { task, reason } => format!("  resplit   {task}: {reason}"),
        Action::Degrade { task, reason } => format!("  degrade   {task}: {reason}"),
        Action::Escalate { task, reason } => format!("  escalate  {task}: {reason}"),
    }
}

impl Cx {
    /// `plan reeval [--board <id>] [--trigger <kind>:<task>] [--apply --session <id>]`.
    pub(in crate::cli) fn plan_reeval(&self, e: &Emit) -> Out {
        let trigger = self.a.nonempty("trigger").map(parse_trigger).transpose()?;
        let apply = self.a.has("apply");
        // The role gate only runs for a caller that names itself.
        let session = if apply {
            Some(
                self.a
                    .nonempty("session")
                    .ok_or_else(|| usage("--apply needs --session <id> (the board's planner)"))?,
            )
        } else {
            self.a.nonempty("session")
        };
        let svc = self.svc()?;
        let board = self.board_id(&svc)?;
        let r = svc.reeval_board(&board, trigger.as_ref(), apply, session)?;
        e.ok(&r, || {
            let verb = if r.applied { "applied" } else { "would apply" };
            let mut out = vec![format!(
                "re-evaluation of board {} (generation {}): {verb} {} action(s)",
                r.board_id,
                r.generation,
                r.actions.len()
            )];
            out.extend(r.actions.iter().map(action_line));
            out.join("\n")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_trigger_kinds() {
        assert_eq!(
            parse_trigger("red:t1").unwrap(),
            Trigger::Red { task: "t1".into() }
        );
        assert_eq!(
            parse_trigger("stalled:t1:91").unwrap(),
            Trigger::Stalled {
                task: "t1".into(),
                minutes: 91
            }
        );
        assert_eq!(
            parse_trigger("proposalAccepted:t").unwrap(),
            Trigger::ProposalAccepted { task: "t".into() }
        );
        for bad in [
            "red",
            "red:",
            "nope:t",
            "stalled:t",
            "stalled::5",
            "stalled:t:x",
        ] {
            assert!(parse_trigger(bad).is_err(), "{bad}");
        }
    }
}

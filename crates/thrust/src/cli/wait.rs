//! `thrust board wait [--since <cursor>] [--timeout 30m]`: polls the board's events after the
//! cursor (default: the newest event when the wait starts) until one qualifies or nothing can
//! move on its own, then prints the changes and `cursor: <seq>`. Exit 0 done, 1 a task failed,
//! 3 needs a person, 4 the timeout passed (`--timeout 0` reads once). Reads only: it never moves
//! a task.

use std::time::{Duration, Instant};

use crate::cli::*;
use crate::hooks::refusals::parse_since;
use crate::service::WaitState;
use crate::service::wait::WaitOutcome;

/// The wait when no `--timeout` is given.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Between two reads of the board.
const POLL: Duration = Duration::from_secs(1);

fn head_line(w: &WaitState) -> String {
    let (id, status) = (&w.board_id, w.status.as_str());
    let what = match w.outcome {
        Some(WaitOutcome::Done) => "done".to_owned(),
        Some(WaitOutcome::Failure) => "a task failed".to_owned(),
        Some(WaitOutcome::NeedsPerson) => "needs a person".to_owned(),
        Some(WaitOutcome::Timeout) | None => {
            format!("still moving after the timeout: {}", w.moving.join(", "))
        }
    };
    format!("board {id} ({status}): {what}")
}

/// The changes (ids, keys and statuses), the titles in an untrusted block, and the cursor.
fn wait_text(w: &WaitState) -> String {
    let mut lines = vec![head_line(w), output::counts_line(&w.counts)];
    if w.changes.is_empty() {
        lines.push("no changes".to_owned());
    } else if w.omitted > 0 {
        lines.push(format!("changes ({} older left out):", w.omitted));
    } else {
        lines.push("changes:".to_owned());
    }
    let mut titles: Vec<String> = Vec::new();
    let mut titled: Vec<&str> = Vec::new();
    for ch in &w.changes {
        let mut l = format!("  {} {}", ch.seq, ch.kind);
        if let Some(id) = &ch.task_id {
            l.push_str(&format!(" {id}"));
            if let Some(key) = &ch.key {
                l.push_str(&format!(" ({})", output::clean(key, 200)));
            }
        }
        if let Some(s) = &ch.status {
            l.push_str(&format!(" -> {}", output::clean(s, 40)));
        }
        let tag = match ch.outcome {
            Some(WaitOutcome::Done) => "  [done]",
            Some(WaitOutcome::Failure) => "  [failure]",
            Some(WaitOutcome::NeedsPerson) => "  [needs a person]",
            Some(WaitOutcome::Timeout) | None => "",
        };
        l.push_str(tag);
        lines.push(l);
        if let (Some(id), Some(title)) = (&ch.task_id, &ch.title)
            && !titled.contains(&id.as_str())
        {
            titled.push(id);
            titles.push(format!("{id}: {title}"));
        }
    }
    let block = output::untrusted(&titles, Cap::ALL);
    if !block.is_empty() {
        lines.push(block);
    }
    for id in &w.handoffs {
        lines.push(format!(
            "usage handoff {id} waits for the user: thrust handoff answer {id} accept|decline --board {}",
            w.board_id
        ));
    }
    lines.push(format!("cursor: {}", w.cursor));
    lines.join("\n")
}

impl Cx {
    pub(super) fn board_wait(&self, e: &Emit) -> Out {
        let timeout = match self.a.value("timeout") {
            None => Some(DEFAULT_TIMEOUT),
            // One read, no waiting: the current state and the cursor to wait from.
            Some(t) if t.trim() == "0" => Some(Duration::ZERO),
            Some(t) => parse_since(t),
        };
        let Some(timeout) = timeout else {
            return Err(usage("--timeout takes 30m, 12h, seconds or 0"));
        };
        let cursor = match self.a.value("since") {
            None => None,
            Some(c) => match c.trim().parse::<i64>() {
                Ok(n) if n >= 0 => Some(n),
                _ => return Err(usage("--since takes a cursor: an event seq, 0 or more")),
            },
        };
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let cursor = match cursor {
            Some(c) => c,
            None => svc.wait_head(&id)?,
        };
        let deadline = Instant::now() + timeout;
        loop {
            let mut w = svc.wait_state(&id, cursor)?;
            let now = Instant::now();
            if w.outcome.is_none() && now >= deadline {
                w.outcome = Some(WaitOutcome::Timeout);
            }
            if let Some(o) = w.outcome {
                return e.with(&w, || wait_text(&w), o.exit_code());
            }
            std::thread::sleep(POLL.min(deadline - now));
        }
    }
}

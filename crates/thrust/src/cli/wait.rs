//! `thrust board wait [--timeout 30m]`: polls the board until it settles (exit 0) or the timeout
//! passes (exit 1). Reads only: it never moves a task.

use std::time::{Duration, Instant};

use crate::cli::*;
use crate::hooks::refusals::parse_since;
use crate::service::WaitState;

/// The wait when no `--timeout` is given.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Between two reads of the board.
const POLL: Duration = Duration::from_secs(2);

fn wait_text(w: &WaitState) -> String {
    let (id, status) = (&w.board_id, w.status.as_str());
    let head = if w.settled {
        format!("board {id} settled ({status})")
    } else {
        let moving = w.moving.join(", ");
        format!("board {id} still moving after the timeout: {moving}")
    };
    format!("{head}\n{}", output::counts_line(&w.counts))
}

impl Cx {
    pub(super) fn board_wait(&self, e: &Emit) -> Out {
        let timeout = match self.a.value("timeout") {
            None => Some(DEFAULT_TIMEOUT),
            Some(t) => parse_since(t),
        };
        let Some(timeout) = timeout else {
            return Err(usage("--timeout takes 30m, 12h or seconds"));
        };
        let svc = self.svc()?;
        let id = self.board_id(&svc)?;
        let deadline = Instant::now() + timeout;
        loop {
            let w = svc.wait_state(&id)?;
            let now = Instant::now();
            if w.settled || now >= deadline {
                let code = if w.settled { 0 } else { 1 };
                return e.with(&w, || wait_text(&w), code);
            }
            std::thread::sleep(POLL.min(deadline - now));
        }
    }
}

//! `thrust gate review [--since <dur>]` (the calls the tiered gate judged, for a person to
//! confirm or overrule) and `thrust gate rules [rm <id>]` (the learned rules of this repo).
//! `gate refusals` lives in `cli/mod.rs`.
//!
//! Contract: the commands parse and dispatch here; their work is a stub until the gate-review
//! and rules tasks fill it in.

use crate::cli::*;

fn not_yet(what: &str) -> CliError {
    board_err(Code::Unavailable, format!("{what} is not implemented yet"))
}

impl Cx {
    pub(super) fn gate(&self, _e: &Emit, cmd: &str) -> Out {
        match cmd {
            "review" => {
                if let Some(since) = self.a.nonempty("since")
                    && crate::hooks::refusals::parse_since(since).is_none()
                {
                    return Err(usage(format!("--since {since}: use 30m, 12h or 7d")));
                }
                Err(not_yet("gate review"))
            }
            "rules" => match self.a.pos.get(2).map(String::as_str) {
                None => Err(not_yet("gate rules")),
                Some("rm") => {
                    let id = self.a.need(3, "rule id")?;
                    if id.parse::<i64>().is_err() {
                        return Err(usage(format!("rule id {id} is not a number")));
                    }
                    Err(not_yet("gate rules rm"))
                }
                Some(other) => Err(usage(format!("unknown command: gate rules {other}"))),
            },
            _ => Err(usage(format!("unknown command: gate {cmd}"))),
        }
    }
}

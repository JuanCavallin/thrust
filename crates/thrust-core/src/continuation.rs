//! What to do when a worker stops: resume its session, fork it, or start fresh with a handoff.
//! Pure.
//!
//! Accuracy comes first, tokens second ([`choose_continuation`]):
//! 1. the session is stuck, hit the same red twice, or its context reached the learned knee:
//!    restart in place, fresh with a handoff (a long or looping transcript is what hurts);
//! 2. the transcript cannot be trusted or reused (resume already failed, the worktree was
//!    recreated, the context was compacted): fresh with a handoff;
//! 3. the prompt cache is cold (no turn for over [`COLD_CACHE_MINUTES`]) or the model changed:
//!    resuming rewrites the whole cache anyway, so fresh with a handoff;
//! 4. otherwise resume the warm session; an interrupted one is forked, so a transcript cut
//!    mid-call stays as it was.
//!
//! The reason codes ([`reason`]) are stable: the restart policy wraps this function and the
//! outcome records keep them.

/// Minutes without a turn after which the prompt cache is taken as cold.
pub const COLD_CACHE_MINUTES: u64 = 60;

/// Why a session stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StopCause {
    /// Its time ran out.
    Timeout,
    /// Its turns ran out.
    MaxTurns,
    /// The runner went away under it (recovery on the next start).
    Interrupted,
    /// The runner wound it down (a context knee, a wind-down).
    WoundDown,
    /// It ended on its own without landing its task.
    #[default]
    Ended,
}

/// The facts about a stop. Unknown numbers are `None`: they never trigger a rule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopFacts {
    pub cause: StopCause,
    /// The next session would run on another model than the stopped one.
    pub model_changed: bool,
    /// Minutes since the stopped session's last turn.
    pub minutes_since_last_turn: Option<u64>,
    /// The session's context size at the stop (input plus cache read plus cache creation of
    /// its last turn).
    pub context_tokens: Option<u64>,
    /// The learned context knee, when one is set (task restart-policy).
    pub knee_tokens: Option<u64>,
    /// The same test went red in two sessions in a row.
    pub same_red_twice: bool,
    /// The session stopped making progress.
    pub stuck: bool,
    /// The transcript was compacted.
    pub compacted: bool,
    /// The worktree was recreated since the session ran: its transcript describes files that
    /// are gone.
    pub worktree_recreated: bool,
    /// An earlier resume of this session failed.
    pub resume_failed: bool,
}

/// How to go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Continuation {
    /// `--resume` the stopped session.
    Resume,
    /// `--resume --fork-session`: its transcript under a new session id.
    Fork,
    /// A new session that gets the last checkpoint's handoff.
    Fresh,
}

impl Continuation {
    pub fn as_str(self) -> &'static str {
        match self {
            Continuation::Resume => "resume",
            Continuation::Fork => "fork",
            Continuation::Fresh => "fresh",
        }
    }
}

/// The stable reason codes of [`choose_continuation`].
pub mod reason {
    pub const STUCK: &str = "stuck";
    pub const SAME_RED_TWICE: &str = "same_red_twice";
    pub const CONTEXT_KNEE: &str = "context_knee";
    pub const RESUME_FAILED: &str = "resume_failed";
    pub const WORKTREE_RECREATED: &str = "worktree_recreated";
    pub const COMPACTED: &str = "compacted";
    pub const COLD_CONTEXT_OVER: &str = "cold_context_over";
    pub const MODEL_CHANGED: &str = "model_changed";
    pub const FORK_INTERRUPTED: &str = "fork_interrupted";
    pub const RESUME_WARM: &str = "resume_warm";

    /// Every code, in decision order.
    pub const ALL: [&str; 10] = [
        STUCK,
        SAME_RED_TWICE,
        CONTEXT_KNEE,
        RESUME_FAILED,
        WORKTREE_RECREATED,
        COMPACTED,
        COLD_CONTEXT_OVER,
        MODEL_CHANGED,
        FORK_INTERRUPTED,
        RESUME_WARM,
    ];
}

/// Whether the context reached the knee. Both must be known.
pub fn at_knee(facts: &StopFacts) -> bool {
    matches!((facts.context_tokens, facts.knee_tokens), (Some(c), Some(k)) if c >= k)
}

/// Picks how to continue after a stop, and why (one of [`reason`]).
pub fn choose_continuation(facts: &StopFacts) -> (Continuation, &'static str) {
    use Continuation::{Fork, Fresh, Resume};
    // 1. Accuracy: a looping or overlong transcript is what the next session must not inherit.
    if facts.stuck {
        return (Fresh, reason::STUCK);
    }
    if facts.same_red_twice {
        return (Fresh, reason::SAME_RED_TWICE);
    }
    if at_knee(facts) {
        return (Fresh, reason::CONTEXT_KNEE);
    }
    // 2. A transcript that cannot be resumed or no longer matches the worktree.
    if facts.resume_failed {
        return (Fresh, reason::RESUME_FAILED);
    }
    if facts.worktree_recreated {
        return (Fresh, reason::WORKTREE_RECREATED);
    }
    if facts.compacted {
        return (Fresh, reason::COMPACTED);
    }
    // 3. Tokens: a cold cache or another model rewrites the whole transcript anyway.
    if facts
        .minutes_since_last_turn
        .is_some_and(|m| m > COLD_CACHE_MINUTES)
    {
        return (Fresh, reason::COLD_CONTEXT_OVER);
    }
    if facts.model_changed {
        return (Fresh, reason::MODEL_CHANGED);
    }
    // 4. Warm: keep the transcript.
    if facts.cause == StopCause::Interrupted {
        return (Fork, reason::FORK_INTERRUPTED);
    }
    (Resume, reason::RESUME_WARM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warm() -> StopFacts {
        StopFacts {
            cause: StopCause::Timeout,
            minutes_since_last_turn: Some(2),
            context_tokens: Some(40_000),
            ..StopFacts::default()
        }
    }

    #[test]
    fn a_warm_stop_resumes() {
        assert_eq!(
            choose_continuation(&warm()),
            (Continuation::Resume, reason::RESUME_WARM)
        );
    }

    #[test]
    fn an_interrupted_warm_stop_forks() {
        let f = StopFacts {
            cause: StopCause::Interrupted,
            ..warm()
        };
        assert_eq!(
            choose_continuation(&f),
            (Continuation::Fork, reason::FORK_INTERRUPTED)
        );
    }

    #[test]
    fn accuracy_signals_outrank_a_warm_cache() {
        for (f, why) in [
            (
                StopFacts {
                    stuck: true,
                    same_red_twice: true,
                    ..warm()
                },
                reason::STUCK,
            ),
            (
                StopFacts {
                    same_red_twice: true,
                    compacted: true,
                    ..warm()
                },
                reason::SAME_RED_TWICE,
            ),
            (
                StopFacts {
                    knee_tokens: Some(40_000),
                    model_changed: true,
                    ..warm()
                },
                reason::CONTEXT_KNEE,
            ),
        ] {
            assert_eq!(choose_continuation(&f), (Continuation::Fresh, why));
        }
    }

    #[test]
    fn no_knee_never_restarts_for_context() {
        let f = StopFacts {
            context_tokens: Some(900_000),
            knee_tokens: None,
            ..warm()
        };
        assert_eq!(choose_continuation(&f).1, reason::RESUME_WARM);
        let under = StopFacts {
            knee_tokens: Some(40_001),
            ..warm()
        };
        assert_eq!(choose_continuation(&under).1, reason::RESUME_WARM);
    }

    #[test]
    fn cold_cache_and_model_change_start_fresh() {
        let cold = StopFacts {
            minutes_since_last_turn: Some(COLD_CACHE_MINUTES + 1),
            ..warm()
        };
        assert_eq!(
            choose_continuation(&cold),
            (Continuation::Fresh, reason::COLD_CONTEXT_OVER)
        );
        let edge = StopFacts {
            minutes_since_last_turn: Some(COLD_CACHE_MINUTES),
            ..warm()
        };
        assert_eq!(choose_continuation(&edge).1, reason::RESUME_WARM);
        let model = StopFacts {
            model_changed: true,
            ..warm()
        };
        assert_eq!(choose_continuation(&model).1, reason::MODEL_CHANGED);
    }

    #[test]
    fn untrusted_transcripts_start_fresh() {
        for (f, why) in [
            (
                StopFacts {
                    resume_failed: true,
                    ..warm()
                },
                reason::RESUME_FAILED,
            ),
            (
                StopFacts {
                    worktree_recreated: true,
                    ..warm()
                },
                reason::WORKTREE_RECREATED,
            ),
            (
                StopFacts {
                    compacted: true,
                    ..warm()
                },
                reason::COMPACTED,
            ),
        ] {
            assert_eq!(choose_continuation(&f), (Continuation::Fresh, why));
        }
    }

    #[test]
    fn every_returned_reason_is_listed() {
        let flags = 1u32 << 8;
        for bits in 0..flags {
            let b = |i: u32| bits & (1 << i) != 0;
            let f = StopFacts {
                cause: if b(0) {
                    StopCause::Interrupted
                } else {
                    StopCause::Timeout
                },
                stuck: b(1),
                same_red_twice: b(2),
                knee_tokens: b(3).then_some(1),
                context_tokens: Some(10),
                resume_failed: b(4),
                worktree_recreated: b(5),
                compacted: b(6),
                model_changed: b(7),
                minutes_since_last_turn: Some(0),
            };
            assert!(reason::ALL.contains(&choose_continuation(&f).1));
        }
    }
}

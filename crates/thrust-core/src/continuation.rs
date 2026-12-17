//! What to do when a worker stops: resume it, retry fresh, or hand off. Pure.
//!
//! Contract: the types are final; [`choose_continuation`] is a stub until the continuation task
//! fills it in.

/// The facts about a stop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopFacts {
    pub turns: u32,
    pub turn_cap: u32,
    pub tokens: u64,
    pub token_cap: u64,
    pub tests_pass: bool,
    pub made_progress: bool,
}

/// How to go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Continuation {
    Resume,
    Fresh,
    HandOff,
    Stop,
}

/// Picks how to continue after a stop, and why.
pub fn choose_continuation(_facts: &StopFacts) -> (Continuation, &'static str) {
    (Continuation::Stop, "continuation::choose is a stub")
}

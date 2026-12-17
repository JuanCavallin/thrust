//! The stall counter: a score that rises on a step without progress and falls on one with
//! progress. At [`STALL_REPLAN_AT`] it asks for a re-evaluation, once per stall: it asks again
//! only after progress has brought the score back to zero.

/// The score at which a re-evaluation is asked for.
pub const STALL_REPLAN_AT: i32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StallState {
    pub score: i32,
    pub asked: bool,
}

/// One step. No progress raises the score by 1 (it stays at [`STALL_REPLAN_AT`] once there);
/// progress lowers it by 1, not below 0. Returns the new state and whether to ask for a
/// re-evaluation now: true only on the step that first reaches the threshold.
pub fn stall_step(s: StallState, progressed: bool) -> (StallState, bool) {
    let score = if progressed {
        (s.score - 1).max(0)
    } else {
        (s.score + 1).min(STALL_REPLAN_AT)
    };
    let ask = score >= STALL_REPLAN_AT && !s.asked;
    let asked = if score <= 0 { false } else { s.asked || ask };
    (StallState { score, asked }, ask)
}

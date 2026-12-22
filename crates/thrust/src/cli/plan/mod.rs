//! `thrust plan lint|repair|route|prompt|apply|reeval|subplan` (spec 2026-12-15 planner,
//! sections 4, 6 and 7), and `backtest` and `score`, which measure plans. `plan check` stays in
//! `cli/mod.rs`. One file per command, each owned by one planner task, so parallel work never
//! shares a file.

mod apply;
mod backtest;
mod lint;
mod prompt;
mod reeval;
mod repair;
mod reward;
mod route;
mod scaffold;
mod score;
mod sidecar;
mod subplan;

//! The headless runner (`tide run`, spec §10.4): reading the `claude` stream and its plan-limit
//! messages. The run loop, spawning and recovery land with the merge queue.

pub mod claude;
pub mod limits;
mod pattern;

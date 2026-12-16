//! The planner's MCP tools (spec 2026-12-15 planner, section 7): `map_arch`, `plan_prompt`,
//! `plan_lint`, `plan_repair`, `plan_route`, `plan_apply`, `plan_reeval`, `plan_subplan`,
//! `decision_raise`, `decision_answer` and `decision_ls`, declared in `tools.rs`. Each takes a
//! plan as a JSON value where the CLI takes a file, runs the same service and core functions as
//! the CLI under the same role rules, and returns the CLI's `--json` shape. This module also
//! decides which of them need a session.
//!
//! Contract stub: filled by task `mcp-plan`.

use std::path::Path;

use serde_json::{Map, Value};

use super::tools;

/// One `tools/call` of a plan tool (`tools::is_plan_tool(name)`), for the server at `cwd` with
/// `session` from `THRUST_SESSION`. Returns the call's result; a failed command is a result with
/// `isError`, as for the other tools.
pub fn call(cwd: &Path, session: Option<&str>, name: &str, args: &Map<String, Value>) -> Value {
    let _ = (cwd, session, args);
    tools::error_result(&format!("NOT_IMPLEMENTED: {name} (task mcp-plan)"), &[])
}

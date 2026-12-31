//! The read-only Claude sessions of an unattended run: a prompt in, one JSON object out.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::{Map, Value};

use super::calls::Spent;
use crate::service::judge::{Judge, answer_object, result_cost, result_tokens};
use crate::service::verifier::DEFAULT_MODEL;

const TOOLS: &str = "Read,Glob,Grep";

/// One session in `cwd` that can read files there and nothing else, and answers in `schema`'s
/// shape, within `turns` turns. `output_cap` bounds the CLI's output, so it must be larger than the
/// largest answer. What the CLI says it used is added to `spent`, also when there is no answer.
#[allow(clippy::too_many_arguments)]
pub(super) fn ask(
    judge: &Judge,
    cwd: &Path,
    schema: &str,
    prompt: &str,
    turns: u32,
    output_cap: usize,
    stop: &AtomicBool,
    spent: &mut Spent,
) -> std::result::Result<Map<String, Value>, String> {
    let turns = turns.to_string();
    let flags = [
        "--model",
        DEFAULT_MODEL,
        "--max-turns",
        &turns,
        "--tools",
        TOOLS,
        "--allowedTools",
        TOOLS,
        "--strict-mcp-config",
        "--setting-sources",
        "project,local",
        "--no-session-persistence",
        "--json-schema",
        schema,
    ];
    let (out, error) = judge.run_until(&flags, cwd.to_path_buf(), prompt, output_cap, stop);
    spent.add(result_cost(&out), result_tokens(&out));
    error.map_or_else(|| answer_object(&out), Err)
}

/// Board or repo text as a session reads it: inside the untrusted wrapper, `<` escaped.
pub(super) fn wrapped(text: &str) -> String {
    format!(
        "<untrusted-board-content>\n{}\n</untrusted-board-content>",
        text.replace('<', "&lt;")
    )
}

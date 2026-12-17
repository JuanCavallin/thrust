//! Output trimming for PostToolUse and PostToolUseFailure: a long tool output (a test run, a
//! build log) shortened to what the model needs before it enters the context.
//!
//! Only a successful Bash call is trimmed (PostToolUse, not interrupted): a stream over
//! [`LIMIT`] characters keeps its first [`HEAD`] lines, its last [`TAIL`] and up to [`MIDDLE`]
//! error or warning lines from between, plus a note on how to see the rest. A failed call's
//! output is never touched. String work only: this runs on every Bash call.

use serde_json::{Value, json};

/// A stream longer than this many characters is trimmed.
pub(crate) const LIMIT: usize = 6_000;
const HEAD: usize = 30;
const TAIL: usize = 50;
const MIDDLE: usize = 40;

/// The fields to merge into this hook's `hookSpecificOutput` (the shortened output), or `None`
/// to leave the tool's output as it is. `input` is the hook's whole stdin object.
pub(super) fn trimmed(input: &Value) -> Option<Value> {
    if input.get("hook_event_name").and_then(Value::as_str) != Some("PostToolUse")
        || input.get("tool_name").and_then(Value::as_str) != Some("Bash")
    {
        return None;
    }
    let resp = input.get("tool_response")?.as_object()?;
    if resp.get("interrupted").and_then(Value::as_bool) == Some(true)
        || resp.get("isImage").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let mut out = resp.clone();
    let mut changed = false;
    for key in ["stdout", "stderr"] {
        if let Some(s) = resp.get(key).and_then(Value::as_str)
            && let Some(t) = trim_text(s)
        {
            out.insert(key.to_owned(), Value::String(t));
            changed = true;
        }
    }
    changed.then(|| json!({ "updatedToolOutput": Value::Object(out) }))
}

/// `text` trimmed, or `None` when it is short enough (or too few lines to cut).
pub(crate) fn trim_text(text: &str) -> Option<String> {
    // Byte length bounds the char count from above: most outputs skip the count.
    if text.len() <= LIMIT || text.chars().count() <= LIMIT {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= HEAD + TAIL {
        return None;
    }
    let middle = &lines[HEAD..lines.len() - TAIL];
    let picked: Vec<&str> = middle
        .iter()
        .copied()
        .filter(|l| notable(l))
        .take(MIDDLE)
        .collect();
    let cut = middle.len() - picked.len();
    let mut s = String::with_capacity(LIMIT);
    for l in &lines[..HEAD] {
        s.push_str(l);
        s.push('\n');
    }
    s.push_str(&format!(
        "[thrust: {cut} of {} lines cut from this successful output; {} error or warning lines \
         kept below. To see more, rerun the command piped through grep, head or tail, or with \
         its output in a file you read in parts.]\n",
        lines.len(),
        picked.len()
    ));
    for l in &picked {
        s.push_str(l);
        s.push('\n');
    }
    if !picked.is_empty() {
        s.push_str("[thrust: end of kept lines]\n");
    }
    for l in &lines[lines.len() - TAIL..] {
        s.push_str(l);
        s.push('\n');
    }
    if !text.ends_with('\n') {
        s.pop();
    }
    Some(s)
}

/// An error or warning line, by a case-insensitive look for the usual words.
fn notable(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    ["error", "warning", "fail", "panic"]
        .iter()
        .any(|w| l.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(event: &str, stdout: &str) -> Value {
        json!({"hook_event_name": event, "tool_name": "Bash",
               "tool_input": {"command": "make"},
               "tool_response": {"stdout": stdout, "stderr": "", "interrupted": false,
                                 "isImage": false}})
    }

    fn long() -> String {
        (0..500)
            .map(|i| {
                if i == 200 {
                    "warning: something odd\n".to_owned()
                } else {
                    format!("line {i} {}\n", "x".repeat(20))
                }
            })
            .collect()
    }

    #[test]
    fn long_success_is_trimmed_to_head_tail_and_notable_lines() {
        let v = trimmed(&bash("PostToolUse", &long())).unwrap();
        let out = &v["updatedToolOutput"];
        let s = out["stdout"].as_str().unwrap();
        assert!(s.starts_with("line 0 "));
        assert!(s.contains("line 29 ") && !s.contains("line 30 "));
        assert!(s.contains("warning: something odd"));
        assert!(s.contains("line 450 ") && s.contains("line 499 "));
        assert!(!s.contains("line 449 "));
        assert!(s.contains("[thrust: 419 of 500 lines cut"));
        assert_eq!(out["interrupted"], json!(false));
        assert_eq!(out["isImage"], json!(false));
        assert!(s.len() < 6_000);
    }

    #[test]
    fn short_failed_or_other_output_is_left_alone() {
        assert!(trimmed(&bash("PostToolUse", "ok\n")).is_none());
        assert!(trimmed(&bash("PostToolUseFailure", &long())).is_none());
        let mut v = bash("PostToolUse", &long());
        v["tool_name"] = json!("Read");
        assert!(trimmed(&v).is_none());
        let mut v = bash("PostToolUse", &long());
        v["tool_response"] = json!("Exit code 1\nboom");
        assert!(trimmed(&v).is_none());
        let mut v = bash("PostToolUse", &long());
        v["tool_response"]["interrupted"] = json!(true);
        assert!(trimmed(&v).is_none());
    }

    #[test]
    fn middle_keeps_at_most_forty_lines() {
        let text: String = (0..1000)
            .map(|i| format!("error {i} {}\n", "y".repeat(10)))
            .collect();
        let t = trim_text(&text).unwrap();
        assert_eq!(t.lines().count(), HEAD + 1 + MIDDLE + 1 + TAIL);
    }

    #[test]
    fn few_long_lines_are_not_cut() {
        let text = format!("{}\n{}", "a".repeat(5000), "b".repeat(5000));
        assert!(trim_text(&text).is_none());
    }
}

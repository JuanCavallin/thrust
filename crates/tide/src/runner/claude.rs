//! Reading `claude -p --output-format stream-json --verbose`: one JSON event per stdout line.
//! Ported from the TS `claudeStreamParser` (claudeCli.ts) and `Tail` (spawn.ts).
//!
//! [`parse_line`] turns one line into a [`StreamEvent`]; [`StreamEvent::abort`] says when the
//! session must be killed at once (an `apiKeySource` other than `none` would bill an API key).
//! Lines that are not JSON are the CLI's own output (and stderr): [`Stream`] keeps the last
//! [`TAIL_LINES`] of them, each capped at [`LINE_CAP`] chars, for failure details and for
//! plan-limit text the CLI prints outside the stream.

use std::collections::VecDeque;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

use super::limits::{self, PlanLimit};

/// Lines of non-JSON output kept per session.
pub const TAIL_LINES: usize = 60;
/// Chars kept of one tail line; longer lines end in `…`.
pub const LINE_CAP: usize = 2000;
/// Chars kept of a failed result's text.
pub const DETAIL_CAP: usize = 500;
/// Chars kept of a failed tool's output.
pub const TOOL_ERROR_TEXT_MAX: usize = 2000;

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// `system/init`: the first line of a session.
    Init {
        session_id: Option<String>,
        model: Option<String>,
        api_key_source: Option<String>,
    },
    /// An assistant message's text and tool calls, in order.
    Assistant(Vec<Block>),
    /// Tool results the CLI fed back (a `user` message).
    ToolResults(Vec<ToolResult>),
    /// A rejected `rate_limit_event`.
    PlanLimit(PlanLimit),
    /// The final `result` line.
    Result {
        session_id: Option<String>,
        num_turns: u64,
        text: String,
        outcome: Outcome,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(String),
    ToolUse {
        id: Option<String>,
        name: String,
        input: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub id: Option<String>,
    pub is_error: bool,
    /// From a failed Bash result's leading `Exit code N`; a denial has none.
    pub exit_code: Option<i64>,
    pub error_text: Option<String>,
}

/// How a `result` line ended the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    PlanLimit(PlanLimit),
    Failed { code: FailCode, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailCode {
    /// `result` subtype `error_max_turns`: the turn cap ran out.
    MaxTurns,
    CliError,
}

impl FailCode {
    pub fn as_str(self) -> &'static str {
        match self {
            FailCode::MaxTurns => "MAX_TURNS",
            FailCode::CliError => "CLI_ERROR",
        }
    }
}

/// Why a session must be killed now, before its next line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Abort {
    pub code: &'static str,
    pub detail: String,
}

/// The abort code for a session that would bill an API key.
pub const API_KEY_BILLING: &str = "API_KEY_BILLING";

impl StreamEvent {
    /// `Some` when the session must be killed: its init reports an `apiKeySource` other than
    /// `none`, so it would bill an API key instead of the user's plan. An init without the
    /// field (older CLIs) passes, as in TS; `strip_billing_env` is the first line of defence.
    pub fn abort(&self) -> Option<Abort> {
        match self {
            StreamEvent::Init {
                api_key_source: Some(source),
                ..
            } if source != "none" => Some(Abort {
                code: API_KEY_BILLING,
                detail: format!(
                    "claude would bill an API key (apiKeySource={source}); subscription runs must use the user's login"
                ),
            }),
            _ => None,
        }
    }
}

/// Parses one stdout line at the current time. `None` for non-JSON lines and for events the
/// runner does not use; [`Stream`] keeps the former in its tail.
pub fn parse_line(line: &str) -> Option<StreamEvent> {
    parse_line_at(line, crate::clock::Clock::now(), &TimeZone::system())
}

/// [`parse_line`] with an explicit clock, for plan-limit reset times in result text.
pub fn parse_line_at(line: &str, now: Timestamp, tz: &TimeZone) -> Option<StreamEvent> {
    event(&json_line(line)?, now, tz)
}

/// The line as a JSON object, or `None` for the CLI's own (non-JSON) output.
fn json_line(line: &str) -> Option<Value> {
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(Value::is_object)
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn event(ev: &Value, now: Timestamp, tz: &TimeZone) -> Option<StreamEvent> {
    if let Some(limit) = limits::detect_event(ev) {
        return Some(StreamEvent::PlanLimit(limit));
    }
    let ty = ev.get("type").and_then(Value::as_str)?;
    let subtype = ev.get("subtype").and_then(Value::as_str);
    match (ty, subtype) {
        ("system", Some("init")) => Some(StreamEvent::Init {
            session_id: str_of(ev, "session_id"),
            model: str_of(ev, "model"),
            api_key_source: str_of(ev, "apiKeySource"),
        }),
        ("assistant", _) => Some(StreamEvent::Assistant(
            content(ev)
                .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                    Some("text") => str_of(b, "text").map(Block::Text),
                    Some("tool_use") => Some(Block::ToolUse {
                        id: str_of(b, "id"),
                        name: str_of(b, "name")?,
                        input: b.get("input").cloned().unwrap_or(Value::Null),
                    }),
                    _ => None,
                })
                .collect(),
        )),
        ("user", _) => Some(StreamEvent::ToolResults(
            content(ev)
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                .map(tool_result)
                .collect(),
        )),
        ("result", _) => Some(result(ev, subtype, now, tz)),
        _ => None,
    }
}

fn content(ev: &Value) -> impl Iterator<Item = &Value> {
    ev.pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn tool_result(b: &Value) -> ToolResult {
    let id = str_of(b, "tool_use_id");
    if b.get("is_error").and_then(Value::as_bool) != Some(true) {
        return ToolResult {
            id,
            is_error: false,
            exit_code: None,
            error_text: None,
        };
    }
    let text = match b.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    // Claude's Bash tool starts a failed result with `Exit code N`; a denial has no such line.
    let exit_code = text.strip_prefix("Exit code ").and_then(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let boundary = rest[digits.len()..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary { digits.parse().ok() } else { None }
    });
    ToolResult {
        id,
        is_error: true,
        exit_code,
        error_text: (!text.is_empty()).then(|| cap(&text, TOOL_ERROR_TEXT_MAX)),
    }
}

fn result(ev: &Value, subtype: Option<&str>, now: Timestamp, tz: &TimeZone) -> StreamEvent {
    let text = str_of(ev, "result").unwrap_or_default();
    let is_error = ev.get("is_error").and_then(Value::as_bool) == Some(true)
        || subtype.is_some_and(|s| s != "success");
    let outcome = if !is_error {
        Outcome::Done
    } else if let Some(limit) = matches!(subtype, None | Some("success"))
        .then(|| limits::detect_at(&text, now, tz))
        .flatten()
    {
        // The CLI reports API-level errors (limits among them) as an error result with subtype
        // "success"; other error subtypes carry the agent's own text.
        Outcome::PlanLimit(limit)
    } else {
        let code = if subtype == Some("error_max_turns") {
            FailCode::MaxTurns
        } else {
            FailCode::CliError
        };
        let detail = if text.is_empty() {
            subtype.unwrap_or("error").to_owned()
        } else {
            text.clone()
        };
        Outcome::Failed {
            code,
            detail: detail.chars().take(DETAIL_CAP).collect(),
        }
    };
    StreamEvent::Result {
        session_id: str_of(ev, "session_id"),
        num_turns: ev.get("num_turns").and_then(Value::as_u64).unwrap_or(0),
        text,
        outcome,
    }
}

/// At most `max` chars; a longer string is cut and ends in `…`.
fn cap(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// The last [`TAIL_LINES`] lines, each capped at [`LINE_CAP`] chars.
#[derive(Debug, Default, Clone)]
pub struct Tail {
    lines: VecDeque<String>,
}

impl Tail {
    pub fn push(&mut self, line: &str) {
        if self.lines.len() == TAIL_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(cap(line, LINE_CAP));
    }

    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// One session's stdout and stderr: events out, the CLI's own output into the tail.
#[derive(Debug, Default, Clone)]
pub struct Stream {
    pub tail: Tail,
}

impl Stream {
    pub fn stdout_line(&mut self, line: &str) -> Option<StreamEvent> {
        self.stdout_line_at(line, crate::clock::Clock::now(), &TimeZone::system())
    }

    pub fn stdout_line_at(
        &mut self,
        line: &str,
        now: Timestamp,
        tz: &TimeZone,
    ) -> Option<StreamEvent> {
        match json_line(line) {
            Some(v) => event(&v, now, tz),
            None => {
                self.tail.push(line);
                None
            }
        }
    }

    pub fn stderr_line(&mut self, line: &str) {
        self.tail.push(&format!("[stderr] {line}"));
    }

    /// A plan limit in what the CLI printed itself (never the JSON stream, whose tool output
    /// may mention "usage limit reached"). Consult it only when the session did not succeed.
    pub fn tail_plan_limit(&self, now: Timestamp, tz: &TimeZone) -> Option<PlanLimit> {
        limits::detect_at(&self.tail.text(), now, tz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::limits::LimitScope;
    use serde_json::json;

    fn now() -> Timestamp {
        "2026-11-05T12:00:00Z".parse().unwrap()
    }

    fn parse(v: Value) -> Option<StreamEvent> {
        parse_line_at(&v.to_string(), now(), &TimeZone::UTC)
    }

    fn init(source: Option<&str>) -> StreamEvent {
        let mut v = json!({"type": "system", "subtype": "init", "session_id": "s1",
            "model": "claude-x", "cwd": "/w"});
        if let Some(s) = source {
            v["apiKeySource"] = json!(s);
        }
        parse(v).unwrap()
    }

    fn outcome(v: Value) -> Outcome {
        match parse(v) {
            Some(StreamEvent::Result { outcome, .. }) => outcome,
            other => panic!("not a result: {other:?}"),
        }
    }

    #[test]
    fn init_with_an_api_key_source_aborts_the_session() {
        let ok = init(Some("none"));
        assert_eq!(
            ok,
            StreamEvent::Init {
                session_id: Some("s1".into()),
                model: Some("claude-x".into()),
                api_key_source: Some("none".into()),
            }
        );
        assert_eq!(ok.abort(), None);
        for source in ["ANTHROPIC_API_KEY", "apiKeyHelper", "/login managed key"] {
            let a = init(Some(source)).abort().expect(source);
            assert_eq!(a.code, API_KEY_BILLING);
            assert!(a.detail.contains(source), "{}", a.detail);
        }
        assert_eq!(init(None).abort(), None, "older CLIs omit the field");
        assert_eq!(StreamEvent::Assistant(vec![]).abort(), None);
    }

    #[test]
    fn result_subtypes_map_to_outcomes() {
        let r = parse(
            json!({"type": "result", "subtype": "success", "is_error": false,
            "num_turns": 3, "session_id": "s1", "result": "all done"}),
        );
        assert_eq!(
            r,
            Some(StreamEvent::Result {
                session_id: Some("s1".into()),
                num_turns: 3,
                text: "all done".into(),
                outcome: Outcome::Done,
            })
        );
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
                "num_turns": 30})
            ),
            Outcome::Failed {
                code: FailCode::MaxTurns,
                detail: "error_max_turns".into()
            }
        );
        // Other error subtypes carry the agent's own text, never read as a limit.
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "error_during_execution",
                "result": "usage limit reached"})
            ),
            Outcome::Failed {
                code: FailCode::CliError,
                detail: "usage limit reached".into()
            }
        );
        let long = "x".repeat(900);
        match outcome(
            json!({"type": "result", "subtype": "success", "is_error": true,
            "result": long}),
        ) {
            Outcome::Failed {
                code: FailCode::CliError,
                detail,
            } => {
                assert_eq!(detail.len(), DETAIL_CAP)
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn an_error_result_with_limit_text_is_a_plan_limit() {
        match outcome(
            json!({"type": "result", "subtype": "success", "is_error": true,
            "result": "Claude AI usage limit reached|1793000000"}),
        ) {
            Outcome::PlanLimit(l) => {
                assert_eq!(
                    l.reset_at,
                    Some(Timestamp::from_second(1_793_000_000).unwrap())
                );
                assert_eq!(l.scope, LimitScope::Provider);
            }
            o => panic!("{o:?}"),
        }
        // A successful result that merely mentions a limit is done.
        assert_eq!(
            outcome(
                json!({"type": "result", "subtype": "success", "is_error": false,
                "result": "documented the usage limit reached message"})
            ),
            Outcome::Done
        );
    }

    #[test]
    fn assistant_blocks_and_tool_results() {
        let ev = parse(
            json!({"type": "assistant", "message": {"id": "m1", "content": [
                {"type": "text", "text": "editing"},
                {"type": "tool_use", "id": "t1", "name": "Edit", "input": {"file_path": "a.rs"}},
                {"type": "thinking", "thinking": "hm"},
            ]}}),
        );
        assert_eq!(
            ev,
            Some(StreamEvent::Assistant(vec![
                Block::Text("editing".into()),
                Block::ToolUse {
                    id: Some("t1".into()),
                    name: "Edit".into(),
                    input: json!({"file_path": "a.rs"}),
                },
            ]))
        );
        let ev = parse(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "is_error": false, "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t2", "is_error": true,
             "content": [{"type": "text", "text": "Exit code 2\nboom"}]},
            {"type": "tool_result", "tool_use_id": "t3", "is_error": true,
             "content": "denied: outside the task's writeScope"},
        ]}}));
        assert_eq!(
            ev,
            Some(StreamEvent::ToolResults(vec![
                ToolResult {
                    id: Some("t1".into()),
                    is_error: false,
                    exit_code: None,
                    error_text: None
                },
                ToolResult {
                    id: Some("t2".into()),
                    is_error: true,
                    exit_code: Some(2),
                    error_text: Some("Exit code 2\nboom".into()),
                },
                ToolResult {
                    id: Some("t3".into()),
                    is_error: true,
                    exit_code: None,
                    error_text: Some("denied: outside the task's writeScope".into()),
                },
            ]))
        );
    }

    #[test]
    fn rate_limit_events_and_ignored_lines() {
        match parse(json!({"type": "rate_limit_event",
            "rate_limit_info": {"status": "rejected", "resetsAt": 1_793_000_000}}))
        {
            Some(StreamEvent::PlanLimit(l)) => {
                assert_eq!(
                    l.reset_at,
                    Some(Timestamp::from_second(1_793_000_000).unwrap())
                )
            }
            o => panic!("{o:?}"),
        }
        for v in [
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}}),
            json!({"type": "system", "subtype": "compact_boundary"}),
            json!({"type": "stream_event"}),
            json!([1, 2]),
        ] {
            assert_eq!(parse(v.clone()), None, "{v}");
        }
        assert_eq!(parse_line_at("not json", now(), &TimeZone::UTC), None);
        assert_eq!(parse_line_at("{broken", now(), &TimeZone::UTC), None);
    }

    #[test]
    fn non_json_lines_go_to_a_capped_ring_buffer() {
        let mut s = Stream::default();
        assert_eq!(
            s.stdout_line(&json!({"type": "assistant", "message": {}}).to_string()),
            Some(StreamEvent::Assistant(vec![]))
        );
        assert_eq!(
            s.stdout_line("Claude AI usage limit reached|1793000000"),
            None
        );
        assert_eq!(s.stdout_line("{not json either"), None);
        s.stderr_line("warning: something");
        assert_eq!(
            s.tail.lines().collect::<Vec<_>>(),
            [
                "Claude AI usage limit reached|1793000000",
                "{not json either",
                "[stderr] warning: something"
            ],
            "JSON events never enter the tail"
        );
        let l = s.tail_plan_limit(now(), &TimeZone::UTC).unwrap();
        assert_eq!(
            l.reset_at,
            Some(Timestamp::from_second(1_793_000_000).unwrap())
        );

        let mut t = Tail::default();
        for i in 0..100 {
            t.push(&format!("line {i}"));
        }
        let lines: Vec<_> = t.lines().collect();
        assert_eq!(lines.len(), TAIL_LINES);
        assert_eq!(lines[0], "line 40");
        assert_eq!(lines[59], "line 99");
        t.push(&"é".repeat(2500));
        let last = t.lines().last().unwrap();
        assert_eq!(last.chars().count(), LINE_CAP + 1);
        assert!(last.ends_with("é…"));
        t.push(&"a".repeat(LINE_CAP));
        assert_eq!(
            t.lines().last().unwrap().len(),
            LINE_CAP,
            "a line at the cap is kept whole"
        );
    }
}

//! Maps Claude Code primitives (Agent/Task, SendMessage, TaskCreate/TaskUpdate, subagent and
//! native task events) to board actions, so any plugin built on them is tracked. A port of
//! board-lite's `adapter.ts`: unknown shapes give no action, and a bind that cannot succeed is
//! reported, never fatal.

use serde_json::{Map, Value, json};
use thrust_core::state::TaskStatus;
use thrust_store::EventType;

use crate::cli::output::slice_utf16;
use crate::service::{BoardError, Code, Service, TaskPatch};

const INPUT_CAP: usize = 1000;
const LABEL_CAP: usize = 100;
const OBSERVED_TOOLS: [&str; 3] = ["SendMessage", "TaskCreate", "TaskUpdate"];

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    BindAgent {
        task_id: String,
        agent_label: String,
    },
    Observe {
        ev: EventType,
        data: Value,
    },
}

/// A non-empty string field.
pub fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `JSON.stringify(v).slice(0, 1000)` of the raw JSON text, so keys keep the sender's order
/// (serde_json's map would sort them).
fn capped(raw: &str) -> String {
    slice_utf16(&compact(raw), INPUT_CAP).to_owned()
}

/// Raw JSON with the whitespace outside strings removed.
pub fn compact(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let (mut in_str, mut esc) = (false, false);
    for c in raw.chars() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if !c.is_ascii_whitespace() {
            out.push(c);
        }
    }
    out
}

/// The end (exclusive) of the JSON value starting at byte `i` of `s`.
fn skip_value(s: &[u8], mut i: usize) -> Option<usize> {
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    let start = i;
    while i < s.len() {
        let c = s[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
        } else {
            match c {
                b'"' => in_str = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    if depth == 0 {
                        return Some(i);
                    }
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                b',' if depth == 0 => return Some(i),
                _ => {}
            }
        }
        i += 1;
    }
    (i > start).then_some(i)
}

/// The raw text of top-level member `key` of the JSON object `raw`.
pub fn raw_member<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    raw_members(raw)?
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

/// Every top-level member of the JSON object `raw`, in order, with its raw value text.
pub fn raw_members(raw: &str) -> Option<Vec<(String, &str)>> {
    let b = raw.as_bytes();
    let mut i = raw.find('{')? + 1;
    let mut out = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i < b.len() && b[i] == b'}' {
            return Some(out);
        }
        if i >= b.len() || b[i] != b'"' {
            return None;
        }
        let kend = skip_value(b, i)?;
        let k: String = serde_json::from_str(&raw[i..kend]).ok()?;
        i = kend;
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b':') {
            i += 1;
        }
        let vend = skip_value(b, i)?;
        out.push((k, raw[i..vend].trim()));
        i = vend;
    }
}

/// Every element of the JSON array `raw`, as raw text.
pub fn raw_elements(raw: &str) -> Option<Vec<&str>> {
    let b = raw.as_bytes();
    let mut i = raw.find('[')? + 1;
    let mut out = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        if b[i] == b']' {
            return Some(out);
        }
        let end = skip_value(b, i)?;
        out.push(raw[i..end].trim());
        i = end;
    }
}

/// The task id in a `[thrust-task:<id>]` tag: up to `]` or whitespace, at least one character.
pub fn task_tag(prompt: &str) -> Option<&str> {
    let mut rest = prompt;
    while let Some(i) = rest.find("[thrust-task:") {
        let after = &rest[i + "[thrust-task:".len()..];
        let end = after
            .find(|c: char| c == ']' || c.is_whitespace())
            .unwrap_or(after.len());
        if end > 0 && after[end..].starts_with(']') {
            return Some(&after[..end]);
        }
        rest = after;
    }
    None
}

/// The globs of the first well-formed `[thrust-scope:<glob>,<glob>...]` in an Agent prompt: the
/// part of its task's write scope that subagent may write. No whitespace inside the tag; at most
/// [`SUB_SCOPE_MAX`] globs.
pub fn scope_tag(prompt: &str) -> Option<Vec<String>> {
    let mut rest = prompt;
    while let Some(i) = rest.find("[thrust-scope:") {
        let after = &rest[i + "[thrust-scope:".len()..];
        let end = after
            .find(|c: char| c == ']' || c.is_whitespace())
            .unwrap_or(after.len());
        if end > 0 && after[end..].starts_with(']') {
            let globs: Vec<String> = after[..end]
                .split(',')
                .filter(|g| !g.is_empty())
                .map(str::to_owned)
                .collect();
            if !globs.is_empty() && globs.len() <= SUB_SCOPE_MAX {
                return Some(globs);
            }
        }
        rest = after;
    }
    None
}

/// The most globs a `[thrust-scope:...]` tag may carry.
pub const SUB_SCOPE_MAX: usize = 20;

/// `raw` is the stdin text `input` was parsed from.
pub fn map_hook_event(event: &str, input: &Value, raw: &str) -> Vec<Action> {
    let tool = str_field(input, "tool_name");
    let empty = Value::Object(Map::new());
    let tool_input = input
        .get("tool_input")
        .filter(|v| v.is_object())
        .unwrap_or(&empty);
    let is_agent = matches!(tool, Some("Agent" | "Task"));
    match event {
        "PreToolUse" => {
            if !is_agent {
                return Vec::new();
            }
            let label = slice_utf16(
                str_field(tool_input, "description")
                    .or_else(|| str_field(tool_input, "subagent_type"))
                    .unwrap_or("subagent"),
                LABEL_CAP,
            )
            .to_owned();
            let prompt = str_field(tool_input, "prompt");
            let task_id = prompt.and_then(task_tag);
            let mut data = json!({ "agentLabel": label });
            if let Some(t) = task_id {
                data["taskId"] = json!(t);
                // A sub-scope narrows a task: without a task tag it means nothing.
                if let Some(globs) = prompt.and_then(scope_tag) {
                    data["subScope"] = json!(globs);
                }
            }
            let started = Action::Observe {
                ev: EventType::AgentStarted,
                data,
            };
            match task_id {
                Some(t) => vec![
                    Action::BindAgent {
                        task_id: t.to_owned(),
                        agent_label: label,
                    },
                    started,
                ],
                None => vec![started],
            }
        }
        "PostToolUse" => {
            if is_agent {
                return vec![Action::Observe {
                    ev: EventType::AgentStopped,
                    data: json!({ "tool_name": tool }),
                }];
            }
            match tool {
                Some(t) if OBSERVED_TOOLS.contains(&t) => vec![Action::Observe {
                    ev: EventType::Observed,
                    data: json!({
                        "tool_name": t,
                        "input": capped(match raw_member(raw, "tool_input") {
                            Some(r) if tool_input_is_object(input) => r,
                            _ => "{}",
                        }),
                    }),
                }],
                _ => Vec::new(),
            }
        }
        "SubagentStart" | "SubagentStop" => {
            let mut data = Map::new();
            for k in ["agent_id", "agent_type"] {
                if let Some(v) = str_field(input, k) {
                    data.insert(k.into(), json!(v));
                }
            }
            vec![Action::Observe {
                ev: if event == "SubagentStart" {
                    EventType::AgentStarted
                } else {
                    EventType::AgentStopped
                },
                data: Value::Object(data),
            }]
        }
        "TaskCreated" | "TaskCompleted" => vec![Action::Observe {
            ev: EventType::Observed,
            data: json!({ "event": event, "input": capped(raw) }),
        }],
        _ => Vec::new(),
    }
}

/// Applies actions on `board_id`. A bind that cannot succeed goes to `on_problem` and changes
/// nothing: the adapter must never break the session that triggered it.
pub fn apply_actions(
    svc: &Service<'_>,
    board_id: &str,
    session: &str,
    actions: Vec<Action>,
    on_problem: &mut dyn FnMut(&BoardError),
) -> crate::service::Result<()> {
    for a in actions {
        match a {
            Action::Observe { ev, data } => {
                svc.tx(|tx| Service::event(tx, board_id, ev, data, None, Some(session)))?;
            }
            Action::BindAgent {
                task_id,
                agent_label,
            } => {
                if let Err(e) = bind(svc, board_id, session, &task_id, &agent_label) {
                    on_problem(&e);
                }
            }
        }
    }
    Ok(())
}

fn bind(
    svc: &Service<'_>,
    board_id: &str,
    session: &str,
    task_id: &str,
    label: &str,
) -> crate::service::Result<()> {
    let t = svc
        .get_task(task_id)?
        .filter(|t| t.board_id == board_id)
        .ok_or_else(|| {
            BoardError::new(Code::NotFound, format!("no task {task_id} on this board"))
        })?;
    if t.status == TaskStatus::Running && t.claimed_by.as_deref() == Some(session) {
        svc.tx(|tx| {
            Service::patch(
                tx,
                &t.id,
                TaskPatch {
                    agent_label: Some(Some(label.to_owned())),
                    ..Default::default()
                },
            )?;
            Service::event(
                tx,
                board_id,
                EventType::Observed,
                json!({ "action": "bind-agent", "agentLabel": label }),
                Some(&t.id),
                Some(session),
            )
        })?;
        Ok(())
    } else if t.status == TaskStatus::Ready {
        svc.claim(board_id, session, Some(&t.id), Some(label))?;
        Ok(())
    } else {
        Err(BoardError::new(
            Code::Conflict,
            format!("cannot bind {}: task is {}", t.id, t.status),
        ))
    }
}

fn tool_input_is_object(input: &Value) -> bool {
    input.get("tool_input").is_some_and(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_tag_reads_the_first_well_formed_tag() {
        assert_eq!(
            scope_tag("do [thrust-scope:web/**,api/x.rs] now"),
            Some(vec!["web/**".to_owned(), "api/x.rs".to_owned()])
        );
        assert_eq!(
            scope_tag("[thrust-scope:] [thrust-scope:a/**]"),
            Some(vec!["a/**".to_owned()])
        );
        assert_eq!(scope_tag("[thrust-scope:a b]"), None);
        assert_eq!(scope_tag("[thrust-scope:a"), None);
        assert_eq!(scope_tag("no tag"), None);
        let many = (0..=SUB_SCOPE_MAX)
            .map(|i| format!("d{i}/**"))
            .collect::<Vec<_>>();
        assert_eq!(
            scope_tag(&format!("[thrust-scope:{}]", many.join(","))),
            None
        );
    }

    #[test]
    fn agent_call_records_a_sub_scope_only_with_a_task() {
        let input = json!({ "tool_name": "Agent", "tool_input": {
            "prompt": "x [thrust-task:t_1] [thrust-scope:src/web/**]" } });
        let a = map_hook_event("PreToolUse", &input, &input.to_string());
        let Some(Action::Observe { data, .. }) = a.last() else {
            panic!("{a:?}")
        };
        assert_eq!(data["subScope"], json!(["src/web/**"]));
        let input = json!({ "tool_name": "Agent", "tool_input": {
            "prompt": "x [thrust-scope:src/web/**]" } });
        let a = map_hook_event("PreToolUse", &input, &input.to_string());
        let Some(Action::Observe { data, .. }) = a.last() else {
            panic!("{a:?}")
        };
        assert!(data.get("subScope").is_none());
    }

    #[test]
    fn raw_members_keep_order() {
        let raw =
            r#" { "a" : [1, {"x":"}"}], "tool_input": {"to": "x", "message": "h i\"" }, "z":2}"#;
        assert_eq!(
            compact(raw_member(raw, "tool_input").unwrap()),
            r#"{"to":"x","message":"h i\""}"#
        );
        assert_eq!(raw_member(raw, "z"), Some("2"));
        assert_eq!(raw_member(raw, "q"), None);
    }

    #[test]
    fn tag_parsing() {
        assert_eq!(task_tag("do [thrust-task:x_1] now"), Some("x_1"));
        assert_eq!(task_tag("[thrust-task:] [thrust-task:b]"), Some("b"));
        assert_eq!(task_tag("[thrust-task:a b]"), None);
        assert_eq!(task_tag("none"), None);
    }
}

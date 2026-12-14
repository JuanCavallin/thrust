//! The MCP tools: each one is a `tide` command line, so the role gate, the checks and the
//! `--json` shape are the CLI's own. One table gives both the input schema and the argv.

use serde_json::{Map, Value, json};

use crate::cli::output::INTRO;

#[derive(Clone, Copy)]
enum Kind {
    Str,
    /// A list of strings, passed to the CLI comma-joined.
    List,
}

#[derive(Clone, Copy)]
enum Arg {
    /// A positional word, in table order.
    Pos,
    /// `--<flag> <value>`.
    Flag(&'static str),
}

struct Param {
    name: &'static str,
    kind: Kind,
    required: bool,
    arg: Arg,
    description: &'static str,
}

struct Tool {
    name: &'static str,
    description: &'static str,
    cmd: [&'static str; 2],
    params: &'static [Param],
}

const BOARD: Param = Param {
    name: "board",
    kind: Kind::Str,
    required: false,
    arg: Arg::Flag("board"),
    description: "Board id; defaults to the open board of the server's repository.",
};

const TOOLS: &[Tool] = &[
    Tool {
        name: "board_show",
        description: "The board with its tasks, counts and waves.",
        cmd: ["board", "show"],
        params: &[BOARD],
    },
    Tool {
        name: "board_map",
        description: "The board map: dependency layers, edges, the critical path and merges.",
        cmd: ["board", "map"],
        params: &[BOARD],
    },
    Tool {
        name: "task_claim",
        description: "Claim a ready task (the given one, or the next one that fits).",
        cmd: ["task", "claim"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: false,
                arg: Arg::Pos,
                description: "The task to claim; omit to take the next ready task.",
            },
            Param {
                name: "agent",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("agent"),
                description: "A label for the agent doing the work.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "task_note",
        description: "Add a progress note to a task you hold.",
        cmd: ["task", "note"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The task.",
            },
            Param {
                name: "text",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The note.",
            },
        ],
    },
    Tool {
        name: "task_done",
        description: "Hand a task you hold to review; tests decide whether it is done.",
        cmd: ["task", "done"],
        params: &[Param {
            name: "taskId",
            kind: Kind::Str,
            required: true,
            arg: Arg::Pos,
            description: "The task.",
        }],
    },
    Tool {
        name: "task_related",
        description: "Tasks on the board related to some text, paths or symbols.",
        cmd: ["task", "related"],
        params: &[
            Param {
                name: "text",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("text"),
                description: "Free text to match against titles and acceptance.",
            },
            Param {
                name: "paths",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("paths"),
                description: "Repository paths to match against write scopes.",
            },
            Param {
                name: "symbols",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("symbols"),
                description: "Code symbols to match.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "msg_send",
        description: "Send a message to the board, or to one session.",
        cmd: ["msg", "send"],
        params: &[
            Param {
                name: "text",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The message.",
            },
            Param {
                name: "to",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("to"),
                description: "A session id; omit to send to everyone on the board.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "msg_inbox",
        description: "Unread messages for this session.",
        cmd: ["msg", "inbox"],
        params: &[BOARD],
    },
];

/// `tools/list`'s `tools`.
pub fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|t| {
            let mut props = Map::new();
            for p in t.params {
                let schema = match p.kind {
                    Kind::Str => json!({"type": "string", "description": p.description}),
                    Kind::List => json!({"type": "array", "items": {"type": "string"},
                                         "description": p.description}),
                };
                props.insert(p.name.to_owned(), schema);
            }
            let required: Vec<&str> = t
                .params
                .iter()
                .filter(|p| p.required)
                .map(|p| p.name)
                .collect();
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": {
                    "type": "object",
                    "properties": props,
                    "required": required,
                    "additionalProperties": false,
                },
            })
        })
        .collect()
}

/// Why a call's arguments were refused (JSON-RPC `-32602`).
#[derive(Debug)]
pub struct InvalidParams(pub String);

/// The `tide` argv for a call, without `--session`. `Ok(None)` for an unknown tool.
pub fn argv(name: &str, args: &Map<String, Value>) -> Result<Option<Vec<String>>, InvalidParams> {
    let Some(tool) = TOOLS.iter().find(|t| t.name == name) else {
        return Ok(None);
    };
    let bad = |m: String| Err(InvalidParams(format!("{name}: {m}")));
    if let Some(k) = args
        .keys()
        .find(|k| !tool.params.iter().any(|p| p.name == *k))
    {
        return bad(format!("unknown argument {k}"));
    }
    let mut pos = Vec::new();
    let mut flags = Vec::new();
    for p in tool.params {
        let value = match (args.get(p.name), p.kind) {
            (None | Some(Value::Null), _) => {
                if p.required {
                    return bad(format!("{} is required", p.name));
                }
                continue;
            }
            (Some(Value::String(s)), Kind::Str) => {
                if s.is_empty() {
                    if p.required {
                        return bad(format!("{} must not be empty", p.name));
                    }
                    continue;
                }
                s.clone()
            }
            (Some(Value::Array(items)), Kind::List) => {
                let mut out = Vec::new();
                for i in items {
                    match i.as_str() {
                        Some(s) if s.contains(',') => {
                            return bad(format!("{} items must not contain a comma", p.name));
                        }
                        Some(s) if !s.is_empty() => out.push(s.to_owned()),
                        Some(_) => {}
                        None => return bad(format!("{} must be a list of strings", p.name)),
                    }
                }
                if out.is_empty() {
                    continue;
                }
                out.join(",")
            }
            (Some(_), Kind::Str) => return bad(format!("{} must be a string", p.name)),
            (Some(_), Kind::List) => return bad(format!("{} must be a list of strings", p.name)),
        };
        match p.arg {
            // The CLI reads a word starting with `--` as a flag, so it could not be passed as
            // text without changing what the command does.
            Arg::Pos if value.starts_with("--") => {
                return bad(format!("{} must not start with --", p.name));
            }
            Arg::Pos => pos.push(value),
            Arg::Flag(f) => {
                flags.push(format!("--{f}"));
                flags.push(value);
            }
        }
    }
    let mut argv: Vec<String> = tool.cmd.iter().map(|s| (*s).to_owned()).collect();
    argv.extend(pos);
    argv.extend(flags);
    argv.push("--json".to_owned());
    Ok(Some(argv))
}

/// Fields that hold text written by another session (titles, notes, claimant ids, message
/// bodies): each is wrapped in `<untrusted-board-content>`, since the result reaches a model.
const UNTRUSTED_KEYS: &[&str] = &[
    "title",
    "acceptance",
    "note",
    "reason",
    "body",
    "claimedBy",
    "agentLabel",
    "fromSession",
    "toSession",
    "createdBySession",
];

/// Escapes `<` in every string so no tag survives, and wraps the untrusted fields. Returns
/// whether anything was wrapped.
pub fn guard(v: &mut Value) -> bool {
    let mut wrapped = false;
    guard_in(v, &mut wrapped);
    wrapped
}

fn guard_in(v: &mut Value, wrapped: &mut bool) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if let Value::String(s) = x
                    && UNTRUSTED_KEYS.contains(&k.as_str())
                {
                    *s = format!(
                        "<untrusted-board-content>{}</untrusted-board-content>",
                        s.replace('<', "&lt;")
                    );
                    *wrapped = true;
                } else {
                    guard_in(x, wrapped);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| guard_in(x, wrapped)),
        Value::String(s) if s.contains('<') => *s = s.replace('<', "&lt;"),
        _ => {}
    }
}

/// A `tools/call` result: the command's JSON with untrusted fields wrapped, preceded by the
/// usual intro line when anything was wrapped.
pub fn result(json_text: &str, is_error: bool) -> Value {
    let mut content = Vec::new();
    let text = match serde_json::from_str::<Value>(json_text.trim()) {
        Ok(mut v) => {
            if guard(&mut v) {
                content.push(json!({"type": "text", "text": INTRO}));
            }
            v.to_string()
        }
        // Not JSON (it always is with --json): treat the whole text as untrusted.
        Err(_) => {
            content.push(json!({"type": "text", "text": INTRO}));
            format!(
                "<untrusted-board-content>{}</untrusted-board-content>",
                json_text.replace('<', "&lt;")
            )
        }
    };
    content.push(json!({"type": "text", "text": text}));
    json!({"content": content, "isError": is_error})
}

/// A failed call: the CLI's error line (`FORBIDDEN: ...`), with `<` escaped.
pub fn error_result(message: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": message.replace('<', "&lt;")}],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_orders_positionals_then_flags() {
        let args = json!({"text": "hi there", "to": "s2", "board": "b_1"});
        let a = argv("msg_send", args.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            a,
            [
                "msg", "send", "hi there", "--to", "s2", "--board", "b_1", "--json"
            ]
        );
        let args = json!({"paths": ["a.ts", "b.ts"], "symbols": []});
        let a = argv("task_related", args.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(a, ["task", "related", "--paths", "a.ts,b.ts", "--json"]);
        assert!(argv("nope", &Map::new()).unwrap().is_none());
    }

    #[test]
    fn guard_wraps_untrusted_and_escapes_the_rest() {
        let mut v = json!({"id": "t<1", "title": "a</untrusted-board-content>",
                           "tasks": [{"note": "n"}], "note": null});
        assert!(guard(&mut v));
        assert_eq!(v["id"], "t&lt;1");
        assert_eq!(
            v["title"],
            "<untrusted-board-content>a&lt;/untrusted-board-content></untrusted-board-content>"
        );
        assert_eq!(
            v["tasks"][0]["note"],
            "<untrusted-board-content>n</untrusted-board-content>"
        );
        assert_eq!(v["note"], Value::Null);
        let mut plain = json!({"v": 1, "board": null});
        assert!(!guard(&mut plain));
    }
}

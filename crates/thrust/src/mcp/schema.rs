//! MCP contracts for tools that return structured data. CLI serializers remain the source of
//! the payloads. These schemas describe the fields callers use to read or chain those results.

use serde_json::{Value, json};

pub const STRUCTURED: &[&str] = &[
    "board_map",
    "board_context",
    "board_wait",
    "task_show",
    "task_claim",
    "run_check",
    "check_output",
    "plan_lint",
    "plan_repair",
    "plan_route",
    "plan_apply",
];

fn array(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

fn object(required: &[&str], properties: Value) -> Value {
    json!({"type": "object", "required": required, "properties": properties})
}

pub fn plan() -> Value {
    let string = json!({"type": "string"});
    let strings = array(string.clone());
    let task = object(
        &[
            "key",
            "title",
            "acceptance",
            "writeScope",
            "dependsOnKeys",
            "workflowId",
        ],
        json!({
            "key": string, "title": string, "acceptance": string,
            "writeScope": strings, "dependsOnKeys": strings, "workflowId": string,
            "criteria": array(object(&["id", "text", "test"], json!({
                "id": string, "text": string, "test": {"type": ["string", "null"]},
                "manual": {"type": "boolean"}
            }))),
            "covers": strings, "interfaces": {"type": "object"},
            "estimate": object(&["low", "mode", "high"], json!({
                "low": {"type": "number"}, "mode": {"type": "number"}, "high": {"type": "number"}
            })),
            "tier": string, "executor": string
        }),
    );
    let tasks = json!({"type": "array", "minItems": 1, "maxItems": 32, "items": task});
    json!({"type": ["array", "object"], "anyOf": [
        tasks,
        object(&["tasks"], json!({
            "tasks": tasks, "title": string, "request": string, "verify": strings,
            "check": strings, "requirements": array(object(&["id", "text"], json!({
                "id": string, "text": string
            }))),
            "constraints": strings, "decisions": array(json!({"type": "object"})),
            "workspace": {"type": "object"}
        }))
    ]})
}

pub fn output(name: &str) -> Value {
    let s = json!({"type": "string"});
    let opt_s = json!({"type": ["string", "null"]});
    let i = json!({"type": "integer"});
    let b = json!({"type": "boolean"});
    let obj = json!({"type": "object"});
    let strings = array(s.clone());
    let objects = array(obj.clone());
    let diagnostic = object(
        &["code", "message"],
        json!({
            "code": s, "message": s, "keys": strings, "path": s,
            "severity": {"enum": ["error", "warn"]}
        }),
    );
    let task = object(
        &[
            "id",
            "boardId",
            "key",
            "title",
            "status",
            "acceptance",
            "writeScope",
            "dependsOn",
        ],
        json!({
            "id": s, "boardId": s, "key": s, "title": s, "status": s, "acceptance": s,
            "writeScope": strings, "dependsOn": strings, "claimedBy": opt_s,
            "plan": {"type": ["object", "null"]}, "verify": {"type": ["array", "null"], "items": s},
            "boardMode": {"enum": ["shared", "worktree"]}, "reviewWorktree": opt_s
        }),
    );
    let success = match name {
        "board_map" => object(
            &[
                "v", "board", "counts", "layers", "edges", "critical", "merge",
            ],
            json!({
                "v": {"const": 1}, "board": s, "counts": {"type": "object", "additionalProperties": i},
                "layers": array(array(object(&["id", "key", "title", "status"],
                    json!({"id": s, "key": s, "title": s, "status": s})))),
                "edges": array(json!({"type": "array", "minItems": 2, "maxItems": 2, "items": s})),
                "critical": strings, "merge": array(object(&["key", "state"], json!({"key": s, "state": s})))
            }),
        ),
        "board_context" => object(
            &["repoKey", "session", "boards", "held", "allowedModes"],
            json!({
                "repoKey": opt_s, "session": object(&["id", "role", "boundTaskId"], json!({
                    "id": s, "role": {"enum": ["planner", "worker"]}, "boundTaskId": opt_s
                })), "boards": array(object(&["id", "title", "status", "counts"], json!({
                    "id": s, "title": s, "status": s, "counts": obj, "depth": i, "parentTaskId": opt_s
                }))), "held": strings, "allowedModes": strings
            }),
        ),
        "board_wait" => object(
            &[
                "boardId", "status", "settled", "counts", "moving", "cursor", "outcome", "changes",
                "omitted",
            ],
            json!({
                "boardId": s, "status": s, "settled": b, "counts": obj, "moving": strings,
                "cursor": i, "outcome": {"enum": ["done", "failure", "needs_person", "timeout"]},
                "changes": array(object(&["seq", "at", "kind"], json!({
                    "seq": i, "at": s, "kind": s, "taskId": s, "key": s, "title": s, "status": s,
                    "outcome": {"enum": ["done", "failure", "needs_person", "timeout"]}
                }))),
                "omitted": i, "handoffs": array(i)
            }),
        ),
        "task_show" | "task_claim" => task,
        "run_check" => object(
            &[
                "kind",
                "task",
                "exit",
                "ok",
                "timedOut",
                "truncated",
                "handle",
                "digest",
            ],
            json!({
                "kind": {"enum": ["test", "build", "lint"]}, "task": s, "argv": strings,
                "exit": i, "ok": b, "timedOut": b, "truncated": b, "handle": s,
                "digest": object(&["passed", "failed", "ignored", "failing", "text"], json!({
                    "passed": i, "failed": i, "ignored": i, "failing": strings, "text": s
                }))
            }),
        ),
        "check_output" => json!({"type": "object", "oneOf": [
            object(&["handle", "page", "pages", "text"], json!({"handle": s, "page": i, "pages": i, "text": s})),
            object(&["handle", "failure", "failures", "test", "text"],
                json!({"handle": s, "failure": i, "failures": i, "test": s, "text": s}))
        ]}),
        "plan_lint" => object(
            &["ok", "errors", "warnings", "lints"],
            json!({
                "ok": b, "errors": i, "warnings": i, "arch_map": b, "lints": array(diagnostic.clone())
            }),
        ),
        "plan_repair" => object(
            &["fixes", "check", "written", "plan"],
            json!({
                "fixes": array(object(&["key", "what"], json!({"key": opt_s, "what": s}))),
                "check": object(&["ok", "problems", "waves"], json!({
                    "ok": b, "problems": array(diagnostic.clone()), "waves": array(strings.clone())
                })), "written": b, "plan": plan()
            }),
        ),
        "plan_route" => object(
            &["route", "single", "boards", "critical_path", "estimates"],
            json!({
                "route": object(&["kind"], json!({
                    "kind": {"enum": ["single", "board", "skeleton"]}, "workers": i, "deferred": strings
                })), "single": obj, "boards": objects, "critical_path": strings, "estimates": obj
            }),
        ),
        "plan_apply" => object(
            &["target", "route", "applied"],
            json!({
                "target": {"enum": ["add", "replan", "child", "new"]},
                "route": {"enum": ["single", "board", "skeleton"]},
                "applied": b, "boardId": s, "parentTaskId": s, "file": s, "tasks": strings,
                "replanned": strings, "edges": obj, "diff": strings, "commands": strings,
                "argv": array(strings.clone())
            }),
        ),
        _ => unreachable!("structured tool {name} requires an output schema"),
    };
    let error = object(
        &["error"],
        json!({
            "error": object(&["code", "message"], json!({
            "code": s, "message": s, "details": strings, "problems": array(diagnostic),
            "taskKey": s, "path": s
            }))
        }),
    );
    json!({"type": "object", "oneOf": [success, error]})
}

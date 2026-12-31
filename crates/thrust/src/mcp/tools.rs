//! The MCP tools: each one is a `thrust` command line, so the role gate, the checks and the
//! `--json` shape are the CLI's own. One table gives both the input schema and the argv.

use serde_json::{Map, Value, json};

use crate::cli::CliError;
use crate::cli::output::{Cap, INTRO, untrusted};

use super::schema;

mod guard;
pub(super) use guard::{cli_error, command_result, guard_command, refusal, structured};
pub use guard::{error_result, guard, result};

#[derive(Clone, Copy)]
enum Kind {
    Str,
    /// A list of strings: one comma-joined value for an [`Arg::Flag`], one flag per item for an
    /// [`Arg::Each`].
    List,
    /// An integer, passed as its decimal text.
    Int,
    /// A switch: `true` passes the bare flag, `false` nothing.
    Bool,
    /// A plan as a JSON value (a task array or a plan object). No argv form: the plan tools
    /// (`super::plan`) take it.
    Json,
}

#[derive(Clone, Copy)]
enum Arg {
    /// A positional word, in table order.
    Pos,
    /// `--<flag> <value>`. A list is one comma-joined value, for a flag the CLI splits on commas.
    Flag(&'static str),
    /// `--<flag> <item>` once per item of a list, for a flag the CLI reads once per item
    /// (`Args::values`, as `decision raise --option a --option b`). Items may hold commas.
    Each(&'static str),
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
    /// The command words before the arguments (`["task", "note"]`, `["check"]`).
    cmd: &'static [&'static str],
    params: &'static [Param],
}

const BOARD: Param = Param {
    name: "board",
    kind: Kind::Str,
    required: false,
    arg: Arg::Flag("board"),
    description: "Board id; defaults to the open board of the server's repository.",
};

const EXECUTOR: Param = Param {
    name: "executor",
    kind: Kind::Str,
    required: false,
    arg: Arg::Flag("executor"),
    description: "claude or codex. Defaults to the creating CLI on add.",
};
const TOOLS: &[Tool] = &[
    Tool {
        name: "task_add",
        description: "Add a task to the shared board.",
        cmd: &["task", "add"],
        params: &[
            Param {
                name: "title",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("title"),
                description: "Task title.",
            },
            Param {
                name: "acceptance",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("acceptance"),
                description: "Acceptance criteria.",
            },
            Param {
                name: "scope",
                kind: Kind::List,
                required: true,
                arg: Arg::Flag("scope"),
                description: "Write scope globs.",
            },
            Param {
                name: "key",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("key"),
                description: "Stable task key.",
            },
            Param {
                name: "after",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("after"),
                description: "Dependency keys.",
            },
            EXECUTOR,
            BOARD,
        ],
    },
    Tool {
        name: "task_update",
        description: "Edit a task or change its assigned executor.",
        cmd: &["task", "update"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "Task id.",
            },
            Param {
                name: "title",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("title"),
                description: "New title.",
            },
            Param {
                name: "acceptance",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("acceptance"),
                description: "Acceptance criteria.",
            },
            Param {
                name: "scope",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("scope"),
                description: "Write scope globs.",
            },
            EXECUTOR,
            BOARD,
        ],
    },
    Tool {
        name: "board_show",
        description: "The board with its tasks, counts and waves.",
        cmd: &["board", "show"],
        params: &[BOARD],
    },
    Tool {
        name: "board_map",
        description: "The board map: dependency layers, edges, the critical path and merges.",
        cmd: &["board", "map"],
        params: &[BOARD],
    },
    Tool {
        name: "board_context",
        description: "The current session's role, held tasks, open boards and allowed modes.",
        cmd: &["board", "context"],
        params: &[],
    },
    Tool {
        name: "board_report",
        description: "What landed and failed on the board, with gate attempts and spend.",
        cmd: &["board", "report"],
        params: &[BOARD],
    },
    Tool {
        name: "board_wait",
        description: "Wait for a board change or a settled board. Returns an outcome and cursor. Read-only.",
        cmd: &["board", "wait"],
        params: &[
            Param {
                name: "timeout",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("timeout"),
                description: "How long to wait: 30m, 12h or seconds; 0 reads once; defaults to 30m.",
            },
            Param {
                name: "since",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("since"),
                description: "Cursor returned by the previous wait, or 0 to read from the beginning.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "task_show",
        description: "Inspect a task's status, dependencies, acceptance, write scope and board verification.",
        cmd: &["task", "show"],
        params: &[Param {
            name: "taskId",
            kind: Kind::Str,
            required: true,
            arg: Arg::Pos,
            description: "Task id.",
        }],
    },
    Tool {
        name: "task_claim",
        description: "Claim a ready task (the given one, or the next one that fits).",
        cmd: &["task", "claim"],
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
        cmd: &["task", "note"],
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
        cmd: &["task", "done"],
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
        cmd: &["task", "related"],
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
        name: "task_propose",
        description: "Propose a new task, or a change to an existing one, for the planner to accept.",
        cmd: &["task", "propose"],
        params: &[
            Param {
                name: "title",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("title"),
                description: "Title of the new task, or the new title.",
            },
            Param {
                name: "acceptance",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("acceptance"),
                description: "What makes the task done.",
            },
            Param {
                name: "scope",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("scope"),
                description: "Write scope paths or globs.",
            },
            Param {
                name: "after",
                kind: Kind::List,
                required: false,
                arg: Arg::Flag("after"),
                description: "Keys of tasks this one depends on (new tasks only).",
            },
            Param {
                name: "update",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("update"),
                description: "Propose a change to this task instead of a new one.",
            },
            Param {
                name: "reason",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("reason"),
                description: "Why the planner should do this.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "task_proposals",
        description: "List task proposals (default: the open ones).",
        cmd: &["task", "proposals"],
        params: &[
            Param {
                name: "status",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("status"),
                description: "proposed, accepted, dismissed, duplicate or all.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "task_accept",
        description: "Accept a proposal (planner only).",
        cmd: &["task", "accept"],
        params: &[
            Param {
                name: "id",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The proposal id.",
            },
            Param {
                name: "related",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("related"),
                description: "A strongly matching task, to add past a duplicate guard.",
            },
            Param {
                name: "reason",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("reason"),
                description: "Why, when passing related.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "task_dismiss",
        description: "Dismiss a proposal (planner only).",
        cmd: &["task", "dismiss"],
        params: &[
            Param {
                name: "id",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The proposal id.",
            },
            Param {
                name: "reason",
                kind: Kind::Str,
                required: false,
                arg: Arg::Pos,
                description: "Why it is dismissed.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "memory_propose",
        description: "Record something about the repo that a later task would need, cited to the files it is about. It stays quarantined until the task lands, or without a task until the files it cites do. Never include secrets.",
        cmd: &["memory", "propose"],
        params: &[
            Param {
                name: "task",
                kind: Kind::Str,
                required: false,
                arg: Arg::Pos,
                description: "The task you hold, if any.",
            },
            Param {
                name: "kind",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("kind"),
                description: "fact, convention, interface or gotcha.",
            },
            Param {
                name: "title",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("title"),
                description: "A short title (120 characters at most).",
            },
            Param {
                name: "body",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("body"),
                description: "The detail (1024 bytes at most).",
            },
            Param {
                name: "paths",
                kind: Kind::List,
                required: true,
                arg: Arg::Flag("paths"),
                description: "Repository files it is about; plain file paths, no globs or directories.",
            },
        ],
    },
    Tool {
        name: "memory_ls",
        description: "The repository's memory items, newest first.",
        cmd: &["memory", "ls"],
        params: &[
            Param {
                name: "status",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("status"),
                description: "quarantined, active, stale or rejected.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "memory_show",
        description: "One memory item.",
        cmd: &["memory", "show"],
        params: &[Param {
            name: "id",
            kind: Kind::Str,
            required: true,
            arg: Arg::Pos,
            description: "The memory item id.",
        }],
    },
    Tool {
        name: "finding_add",
        description: "Report a problem in files outside your task. It goes to whoever owns them.",
        cmd: &["finding", "add"],
        params: &[
            Param {
                name: "problem",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("problem"),
                description: "What is wrong, in a sentence.",
            },
            Param {
                name: "paths",
                kind: Kind::List,
                required: true,
                arg: Arg::Flag("paths"),
                description: "The files it concerns.",
            },
            Param {
                name: "evidence",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("evidence"),
                description: "How you know.",
            },
            Param {
                name: "patch",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("patch"),
                description: "A fix, as the text of a `git diff`.",
            },
            Param {
                name: "blocking",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("blocking"),
                description: "Your task cannot go on without it. Commit first: your session ends here.",
            },
            Param {
                name: "against-request",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("against-request"),
                description: "It conflicts with what was asked for.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "finding_take",
        description: "Fix a finding as part of your task.",
        cmd: &["finding", "take"],
        params: &[Param {
            name: "id",
            kind: Kind::Int,
            required: true,
            arg: Arg::Pos,
            description: "The finding's number.",
        }],
    },
    Tool {
        name: "finding_decline",
        description: "Say why a finding sent to your task needs no change.",
        cmd: &["finding", "decline"],
        params: &[
            Param {
                name: "id",
                kind: Kind::Int,
                required: true,
                arg: Arg::Pos,
                description: "The finding's number.",
            },
            Param {
                name: "reason",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("reason"),
                description: "Why.",
            },
        ],
    },
    Tool {
        name: "msg_send",
        description: "Send a message to the board, or to one session.",
        cmd: &["msg", "send"],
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
        cmd: &["msg", "inbox"],
        params: &[BOARD],
    },
    Tool {
        name: "run_check",
        description: "Run the repo's test, build or lint command in your task's worktree; returns a digest and a handle to the full output.",
        cmd: &["check"],
        params: &[
            Param {
                name: "kind",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "test, build or lint.",
            },
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("task"),
                description: "The task you hold.",
            },
            Param {
                name: "filter",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("filter"),
                description: "Narrow the run (a test name or path), as the command takes it.",
            },
        ],
    },
    Tool {
        name: "check_output",
        description: "More of a check's output by its handle: one failure, or one page.",
        cmd: &["check", "output"],
        params: &[
            Param {
                name: "handle",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The handle run_check returned.",
            },
            Param {
                name: "failure",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("failure"),
                description: "The failure to show, from 1.",
            },
            Param {
                name: "page",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("page"),
                description: "The page of the full output, from 1.",
            },
        ],
    },
    Tool {
        name: "scope_request",
        description: "Ask to write a path outside your task's write scope; code decides whether it is granted, deferred or goes to the planner.",
        cmd: &["task", "scope-request"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The task you hold.",
            },
            Param {
                name: "path",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("path"),
                description: "The repository path to write.",
            },
            Param {
                name: "kind",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("kind"),
                description: "mechanical, additive, modifying or breaking.",
            },
            Param {
                name: "why",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("why"),
                description: "Why the task needs it.",
            },
        ],
    },
    Tool {
        name: "sibling_diff",
        description: "What the tasks working next to yours have changed so far, optionally for one path.",
        cmd: &["task", "sibling-diff"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The task you hold.",
            },
            Param {
                name: "path",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("path"),
                description: "Only this repository path.",
            },
        ],
    },
];

const PLAN: Param = Param {
    name: "plan",
    kind: Kind::Json,
    required: true,
    arg: Arg::Pos,
    description: "The plan as JSON: a task array or {\"request\", \"tasks\", ...} (docs/plan-format.md).",
};

/// The planner's tools (spec 2026-12-15 planner, section 7), served by `super::plan`: each takes
/// a plan as a JSON value where the CLI takes a file, and returns the CLI's `--json` shape.
const PLAN_TOOLS: &[Tool] = &[
    Tool {
        name: "map_arch",
        description: "The repository's architecture map: modules by rank, contracts, hotspots, coupling and tests per source.",
        cmd: &["map", "arch"],
        params: &[
            Param {
                name: "budget",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("budget"),
                description: "Characters of the markdown rendering.",
            },
            Param {
                name: "refresh",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("refresh"),
                description: "Rebuild instead of reading the cache.",
            },
            Param {
                name: "write",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("write"),
                description: "Also write .thrust/architecture.md.",
            },
        ],
    },
    Tool {
        name: "plan_prompt",
        description: "The planning brief to fill in: format rules, required sections, triage, the architecture map, board state and intake questions.",
        cmd: &["plan", "prompt"],
        params: &[
            Param {
                name: "request",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("request"),
                description: "What the person asked for.",
            },
            Param {
                name: "budget",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("budget"),
                description: "Characters of the architecture map in the brief.",
            },
            Param {
                name: "noIntake",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("no-intake"),
                description: "Leave out the intake questions.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "plan_lint",
        description: "Lint a plan: criteria with tests, contracts first, hot files, coupled scopes, budget, coverage, interfaces, task size.",
        cmd: &["plan", "lint"],
        params: &[PLAN],
    },
    Tool {
        name: "plan_repair",
        description: "Mechanical fixes for a plan (keys, dependencies, scope paths, conflict order) and the repaired plan's check.",
        cmd: &["plan", "repair"],
        params: &[PLAN],
    },
    Tool {
        name: "plan_route",
        description: "Simulate a plan: one agent or a board and how many workers, P50/P80, the critical path and optimizer suggestions.",
        cmd: &["plan", "route"],
        params: &[
            PLAN,
            Param {
                name: "workersMax",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("workers-max"),
                description: "Most workers to consider (default 4).",
            },
            Param {
                name: "runs",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("runs"),
                description: "Monte Carlo runs.",
            },
            Param {
                name: "seed",
                kind: Kind::Int,
                required: false,
                arg: Arg::Flag("seed"),
                description: "Random seed, for a repeatable forecast.",
            },
        ],
    },
    Tool {
        name: "plan_apply",
        description: "Where a plan goes (add to a board, replan, child board or new board) and, with yes, do it.",
        cmd: &["plan", "apply"],
        params: &[
            PLAN,
            Param {
                name: "yes",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("yes"),
                description: "Run the commands instead of only listing them.",
            },
            Param {
                name: "keepTasks",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("keep-tasks"),
                description: "Keep the task graph when the forecast favors a single session.",
            },
            BOARD,
        ],
    },
    Tool {
        name: "plan_reeval",
        description: "Re-evaluate the board after an event: expand, re-split, degrade or escalate; apply is the planner's.",
        cmd: &["plan", "reeval"],
        params: &[
            Param {
                name: "trigger",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("trigger"),
                description: "landed:<task>, red:<task>, blocked:<task>, stalled:<task>:<minutes> or proposalAccepted:<task>.",
            },
            Param {
                name: "apply",
                kind: Kind::Bool,
                required: false,
                arg: Arg::Flag("apply"),
                description: "Record and apply the actions (planner only).",
            },
            BOARD,
        ],
    },
    Tool {
        name: "plan_subplan",
        description: "Submit the sub-plan of a deferred task you hold; it becomes a child board when it passes the gate.",
        cmd: &["plan", "subplan"],
        params: &[
            Param {
                name: "taskId",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The deferred task.",
            },
            PLAN,
        ],
    },
    Tool {
        name: "decision_raise",
        description: "Raise an open choice on a task: code decides whether to ask, flag or proceed with the default.",
        cmd: &["decision", "raise"],
        params: &[
            Param {
                name: "task",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("task"),
                description: "The task the choice belongs to.",
            },
            Param {
                name: "question",
                kind: Kind::Str,
                required: true,
                arg: Arg::Flag("question"),
                description: "The choice, as a question.",
            },
            Param {
                name: "options",
                kind: Kind::List,
                required: true,
                arg: Arg::Each("option"),
                description: "The options.",
            },
            Param {
                name: "default",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("default"),
                description: "The option to proceed with unless someone decides otherwise.",
            },
            Param {
                name: "touches",
                kind: Kind::List,
                required: false,
                arg: Arg::Each("touch"),
                description: "Repository paths the choice affects.",
            },
            Param {
                name: "reversible",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("reversible"),
                description: "yes or no: whether the choice is cheap to undo later.",
            },
        ],
    },
    Tool {
        name: "decision_answer",
        description: "Answer a flagged decision (planner only); the task it blocks is released.",
        cmd: &["decision", "answer"],
        params: &[
            Param {
                name: "id",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The decision.",
            },
            Param {
                name: "choice",
                kind: Kind::Str,
                required: true,
                arg: Arg::Pos,
                description: "The chosen option.",
            },
            Param {
                name: "why",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("why"),
                description: "The reason, recorded with the answer.",
            },
        ],
    },
    Tool {
        name: "decision_ls",
        description: "The board's decisions.",
        cmd: &["decision", "ls"],
        params: &[
            Param {
                name: "status",
                kind: Kind::Str,
                required: false,
                arg: Arg::Flag("status"),
                description: "open (default), answered or all.",
            },
            BOARD,
        ],
    },
];

/// Whether `name` is one of the planner's tools, which `super::plan` serves.
pub fn is_plan_tool(name: &str) -> bool {
    PLAN_TOOLS.iter().any(|t| t.name == name)
}

/// `tools/list`'s `tools`.
pub fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .chain(PLAN_TOOLS)
        .map(|t| {
            let mut definition = json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": tool_input(t),
            });
            if schema::STRUCTURED.contains(&t.name) {
                definition["outputSchema"] = schema::output(t.name);
            }
            definition
        })
        .collect()
}

pub(super) fn input_schema(name: &str) -> Option<Value> {
    TOOLS
        .iter()
        .chain(PLAN_TOOLS)
        .find(|tool| tool.name == name)
        .map(tool_input)
}

fn tool_input(tool: &Tool) -> Value {
    let mut properties = Map::new();
    for param in tool.params {
        let mut value = match param.kind {
            Kind::Str => json!({"type": "string"}),
            Kind::List => json!({"type": "array", "items": {"type": "string"}}),
            Kind::Int => json!({"type": "integer"}),
            Kind::Bool => json!({"type": "boolean"}),
            Kind::Json => schema::plan(),
        };
        match (tool.name, param.name) {
            ("run_check", "kind") => value["enum"] = json!(["test", "build", "lint"]),
            ("check_output", "page" | "failure") => value["minimum"] = json!(1),
            ("board_wait", "since") => value["minimum"] = json!(0),
            _ => {}
        }
        value["description"] = json!(param.description);
        properties.insert(param.name.to_owned(), value);
    }
    let required: Vec<_> = tool
        .params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name)
        .collect();
    let mut input = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    if tool.name == "check_output" {
        input["not"] = json!({"required": ["page", "failure"]});
    }
    input
}

/// Why a call's arguments were refused (JSON-RPC `-32602`).
#[derive(Debug)]
pub struct InvalidParams(pub String);

/// The `thrust` argv for a call, without `--session`. `Ok(None)` for an unknown tool. A plan tool
/// has one too, unless it takes a plan (a JSON argument has no argv form).
pub fn argv(name: &str, args: &Map<String, Value>) -> Result<Option<Vec<String>>, InvalidParams> {
    let Some(tool) = TOOLS.iter().chain(PLAN_TOOLS).find(|t| t.name == name) else {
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
                        Some("") => {}
                        Some(s) => out.push(s.to_owned()),
                        None => return bad(format!("{} must be a list of strings", p.name)),
                    }
                }
                if let Arg::Each(f) = p.arg {
                    for item in out {
                        flags.extend([format!("--{f}"), item]);
                    }
                    continue;
                }
                // The CLI splits the joined value on commas, so an item with one would become two.
                if out.iter().any(|s| s.contains(',')) {
                    return bad(format!("{} items must not contain a comma", p.name));
                }
                if out.is_empty() {
                    continue;
                }
                out.join(",")
            }
            (Some(Value::Number(n)), Kind::Int) if n.is_i64() || n.is_u64() => n.to_string(),
            (Some(Value::Bool(b)), Kind::Bool) => {
                if let (true, Arg::Flag(f) | Arg::Each(f)) = (*b, p.arg) {
                    flags.push(format!("--{f}"));
                }
                continue;
            }
            (Some(_), Kind::Str) => return bad(format!("{} must be a string", p.name)),
            (Some(_), Kind::List) => return bad(format!("{} must be a list of strings", p.name)),
            (Some(_), Kind::Int) => return bad(format!("{} must be an integer", p.name)),
            (Some(_), Kind::Bool) => return bad(format!("{} must be a boolean", p.name)),
            (Some(_), Kind::Json) => {
                return bad(format!("{} has no command-line form", p.name));
            }
        };
        match p.arg {
            // The CLI reads a word starting with `--` as a flag, so it could not be passed as
            // text without changing what the command does.
            Arg::Pos if value.starts_with("--") => {
                return bad(format!("{} must not start with --", p.name));
            }
            Arg::Pos => pos.push(value),
            Arg::Flag(f) | Arg::Each(f) => {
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
    fn check_and_scope_tools_build_their_command_lines() {
        let a = |name: &str, args: Value| argv(name, args.as_object().unwrap()).unwrap().unwrap();
        assert_eq!(
            a(
                "run_check",
                json!({"kind": "test", "taskId": "t_1", "filter": "x"})
            ),
            ["check", "test", "--task", "t_1", "--filter", "x", "--json"]
        );
        assert_eq!(
            a("check_output", json!({"handle": "h1", "failure": 2})),
            ["check", "output", "h1", "--failure", "2", "--json"]
        );
        assert_eq!(
            a(
                "scope_request",
                json!({"taskId": "t_1", "path": "a.rs", "kind": "additive", "why": "w"})
            ),
            [
                "task",
                "scope-request",
                "t_1",
                "--path",
                "a.rs",
                "--kind",
                "additive",
                "--why",
                "w",
                "--json"
            ]
        );
        assert_eq!(
            a("sibling_diff", json!({"taskId": "t_1"})),
            ["task", "sibling-diff", "t_1", "--json"]
        );
    }

    #[test]
    fn repeatable_flags_take_one_flag_per_item() {
        let args = json!({"task": "t_1", "question": "q", "options": ["a", "b, c", ""],
                          "touches": ["x.rs"]});
        let a = argv("decision_raise", args.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(
            a,
            [
                "decision",
                "raise",
                "--task",
                "t_1",
                "--question",
                "q",
                "--option",
                "a",
                "--option",
                "b, c",
                "--touch",
                "x.rs",
                "--json"
            ]
        );
        // A comma list keeps refusing an item the CLI's split would cut in two.
        let args = json!({"paths": ["a,b.ts"]});
        assert!(argv("task_related", args.as_object().unwrap()).is_err());
    }

    #[test]
    fn plan_tools_are_listed_with_typed_params() {
        let tools = list();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for t in PLAN_TOOLS {
            assert!(is_plan_tool(t.name));
            assert!(names.contains(&t.name), "{}", t.name);
        }
        assert!(!is_plan_tool("board_show"));
        let route = tools.iter().find(|t| t["name"] == "plan_route").unwrap();
        let props = &route["inputSchema"]["properties"];
        assert_eq!(props["plan"]["type"], json!(["array", "object"]));
        assert_eq!(props["runs"]["type"], "integer");
        assert_eq!(route["inputSchema"]["required"], json!(["plan"]));
        let args = json!({"budget": 500, "refresh": true, "write": false});
        let a = argv("map_arch", args.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(a, ["map", "arch", "--budget", "500", "--refresh", "--json"]);
        let args = json!({"plan": []});
        assert!(argv("plan_lint", args.as_object().unwrap()).is_err());
        let args = json!({"budget": "5"});
        assert!(argv("map_arch", args.as_object().unwrap()).is_err());
    }

    #[test]
    fn guard_wraps_all_but_trusted_and_escapes_everything() {
        let mut v = json!({"id": "t<1", "title": "a</untrusted-board-content>",
                           "tasks": [{"note": "n", "status": "ready", "writeScope": ["s"]}],
                           "note": null, "dependsOn": ["t_2"], "x<y": 1});
        assert!(guard(&mut v));
        assert_eq!(v["id"], "t&lt;1");
        assert_eq!(
            v["title"],
            "<untrusted-board-content>a&lt;/untrusted-board-content></untrusted-board-content>"
        );
        let w = |s: &str| format!("<untrusted-board-content>{s}</untrusted-board-content>");
        assert_eq!(v["tasks"][0]["note"], w("n"));
        assert_eq!(v["tasks"][0]["writeScope"][0], w("s"));
        assert_eq!(v["tasks"][0]["status"], "ready");
        assert_eq!(v["dependsOn"][0], "t_2");
        assert_eq!(v["note"], Value::Null);
        assert_eq!(v["x&lt;y"], 1);
        let mut plain = json!({"v": 1, "board": null});
        assert!(!guard(&mut plain));
    }
}

//! The command registry: the one table of what the CLI accepts. Each [`Cmd`] is one usage entry,
//! and `thrust help`, `thrust help <group>`, the usage printed with a usage error and the flags
//! [`Args`](super::args::Args) accepts all come from it.
//!
//! To add a command or a flag:
//! 1. Add one [`Cmd`] to [`COMMANDS`], at the place its usage should print (or extend the entry
//!    of the command it belongs with). `usage` is the entry's text after the two-space indent,
//!    one string per line; a continuation line carries its own indent. Declare the flags the
//!    entry names that no entry declares yet: `values` take the next word, `bools` stand alone,
//!    `own` are parsed by the command itself (`run`, `help`). The flag grammar is global, so a
//!    flag declared in one entry is accepted after every command.
//! 2. If the command goes through the role gate, add its `group.cmd` line to `actions!` in
//!    `service/roles.rs` (with what a worker may do with it) and an arm in `Cx::dispatch`.
//!
//! The tests here fail when the pieces drift: a flag named in a usage line but declared nowhere
//! (it would be refused as unknown), a declared flag its entry never names, or a command in the
//! table that is neither a board action nor an ungated command, or the other way round.

/// One usage entry: a command, or a few that share a line.
pub(super) struct Cmd {
    /// The entry's lines, without the two-space indent.
    pub usage: &'static [&'static str],
    /// Flags that take the next word as their value, declared here for the first time.
    pub values: &'static [&'static str],
    /// Flags without a value, declared here for the first time.
    pub bools: &'static [&'static str],
    /// Flags the entry names that its command parses itself, so `Args` does not accept them.
    /// Only the tests read it: it says why a flag in the usage is not in the parser's sets.
    #[cfg_attr(not(test), allow(dead_code))]
    pub own: &'static [&'static str],
}

impl Cmd {
    const NONE: Cmd = Cmd {
        usage: &[],
        values: &[],
        bools: &[],
        own: &[],
    };

    /// The command group: the first word of the entry (`task`, `board`, ...).
    fn group(&self) -> &'static str {
        self.usage
            .first()
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or("")
    }

    fn push_lines(&self, out: &mut String) {
        for line in self.usage {
            out.push_str("\n  ");
            out.push_str(line);
        }
    }
}

/// The first line of the usage, which also declares the flags every command takes.
const HEADER: Cmd = Cmd {
    usage: &["usage: thrust <command> [--json] [--session <id>] [--board <id>]"],
    values: &["session", "board"],
    bools: &["json"],
    ..Cmd::NONE
};

/// The last lines of the usage.
const FOOTER: &str = "Given --session, a session that holds a task on a board another session created is a worker and\nmay only act on its own task; editing and replanning are the planner's.";

/// The usage text of every command: the header, each entry, the footer.
pub(super) fn usage() -> String {
    let mut out = String::from(HEADER.usage[0]);
    for c in COMMANDS {
        c.push_lines(&mut out);
    }
    out.push('\n');
    out.push_str(FOOTER);
    out
}

/// The header and the entries of one command group, or `None` for no group or one with no entry.
pub(super) fn group_usage(group: &str) -> Option<String> {
    let mut entries = COMMANDS.iter().filter(|c| c.group() == group).peekable();
    entries.peek()?;
    let mut out = String::from(HEADER.usage[0]);
    for c in entries {
        c.push_lines(&mut out);
    }
    Some(out)
}

/// Whether `--name` takes the next word as its value.
pub(super) fn is_value_flag(name: &str) -> bool {
    std::iter::once(&HEADER)
        .chain(COMMANDS)
        .any(|c| c.values.contains(&name))
}

/// Whether `--name` stands alone.
pub(super) fn is_bool_flag(name: &str) -> bool {
    std::iter::once(&HEADER)
        .chain(COMMANDS)
        .any(|c| c.bools.contains(&name))
}

/// The commands, in the order their usage prints.
const COMMANDS: &[Cmd] = &[
    Cmd {
        usage: &["plan check <file>"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan lint <file> [--write] | repair <file> [--write] [--allow-overlap] | route <file> [--workers-max N] [--runs N] [--seed N]",
        ],
        values: &["workers-max", "runs", "seed"],
        bools: &["write", "allow-overlap"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan prompt [<draft>] [--request <t>] [--board <id>] [--budget N] [--no-intake] [--allow-overlap]",
        ],
        values: &["request", "budget"],
        bools: &["no-intake", "allow-overlap"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan apply <file> [--yes] [--keep-tasks] [--parent <taskId> | --board <id>]",
            "           [--mode shared|worktree] [--target <branch>] [--approval auto|manual]  (a new board)",
            "           [--override <CODE,...>]  (accept the blocking preflight findings it names)",
        ],
        values: &["parent", "mode", "target", "approval", "override"],
        bools: &["yes", "keep-tasks"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan reeval [--board <id>] [--trigger landed:<task>|red:<task>|...] [--apply]",
            "            (--apply needs --session: the board's planner)",
        ],
        values: &["trigger"],
        bools: &["apply"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["plan subplan <taskId> <file>"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan backtest [--threshold 0.8] [--write-policy]   (score every lint on stored boards)",
        ],
        values: &["threshold"],
        bools: &["write-policy"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan score --plan <plan.json> --diff-files <file|->   (a plan's scopes against the files a landing changed)",
            "    | --reward [--facts <facts.json>] [--mode <mode>] [--batch <in.jsonl|->] --json",
            "    | --export-facts --json",
        ],
        values: &["plan", "diff-files", "facts", "mode", "batch"],
        bools: &["reward", "export-facts"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["map arch [--write] [--budget N] [--refresh]"],
        bools: &["refresh"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "decision raise --task <id> --question <q> --option <a> [--option <b>...] [--default <a>]",
            "               [--touch <path>...] [--reversible yes|no]",
        ],
        values: &[
            "task",
            "question",
            "option",
            "default",
            "touch",
            "reversible",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["decision answer <id> <choice> [--why <t>] | ls [--status open|answered|all]"],
        values: &["why", "status"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board create <file> [--title <t>] [--mode shared|worktree] [--target <branch>]",
            "             [--approval auto|manual]",
        ],
        values: &["title"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board create <file> --parent <taskId> [--title <t>]  (child board; inherits mode and target)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board start | pause | resume | cancel | show | list [--all] | edit <ops.json>"],
        bools: &["all"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board start [--override <CODE,...>]  (preflight first: a blocking finding refuses the start)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board map [--json] [--width <n>] [--ascii]"],
        values: &["width"],
        bools: &["ascii"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board replan <planFile> [--dry-run]"],
        bools: &["dry-run"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board push [--api <url>] [--plan-only]"],
        values: &["api"],
        bools: &["plan-only"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board context [--json]"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["board intent --mode <m> (--explicit | --inferred)"],
        bools: &["explicit", "inferred"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board report [--compare <board>] [--json]  (what landed and failed, what-ifs, reds; --compare: paired CI)",
        ],
        values: &["compare"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board wait [--timeout 30m]        (until no task can move on its own; exit 0 done, 1 failure, 3 needs a person, 4 timeout)",
        ],
        values: &["timeout"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "handoff list | answer <id> accept|decline [--board <id>]  (usage handoffs; people only)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task add [--provider claude|codex] [--executor claude|codex] --title <t> --acceptance <a>",
            "         --scope <a,b> [--after <k1,k2>] [--key <k>]",
            "         [--related <id> --reason <why>]  (needed to add past a strong match)",
        ],
        values: &[
            "provider",
            "executor",
            "acceptance",
            "scope",
            "after",
            "key",
            "related",
            "reason",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task amend <id> <text>"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task update <id> [--executor claude|codex] [--title <t>] [--acceptance <a>] [--scope <a,b>] | rm <id>",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task related [--text <t>] [--paths a,b] [--symbols a,b]"],
        values: &["text", "paths", "symbols"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task propose --title <t> --acceptance <a> --scope <a,b> [--after <k1,k2>] --reason <why>",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task propose --update <taskId> [--title <t>] [--acceptance <a>] [--scope <a,b>] --reason <why>",
        ],
        values: &["update"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task proposals [--status proposed|accepted|dismissed|duplicate|all]"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task accept <proposalId> [--related <taskId> --reason <why>]"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task dismiss <proposalId> [<reason> | --reason <why>]"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task show <id>"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task claim [<taskId>] [--agent <label>] | release <id> | note <id> <text> | done <id>",
        ],
        values: &["agent"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task start <id> [--agent <label>]  (worktree mode: claims it and prints its worktree)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task verify <id> [--cwd <dir>] [--timeout <ms>] | retry <id> | cancel <id>"],
        values: &["cwd"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task block <id> <reason> [--until needs:<prog>,mem:<size>,file:<path>,after:<time|30m>]",
        ],
        values: &["until"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task scope-request <id> --path <path> --kind mechanical|additive|modifying|breaking --why <t>",
            "                   (ask to write a path outside the task's scope)",
        ],
        values: &["path", "kind"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["task join <id>   (merge the other conflicting branch a running fix was given)"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "task sibling-diff <id> [--path <path>]   (what the task owning a path has changed so far)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "check test|build|lint [--task <id>] [--filter <text>]   (the repo's command in the worktree)",
        ],
        values: &["filter"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["check output <handle> [--failure <n>] [--page <n>]   (more of a check's output)"],
        values: &["failure", "page"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "memory propose [<taskId>] --kind fact|convention|interface|gotcha --title <t> --body <b>",
            "               --paths <a,b>",
        ],
        values: &["body"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "memory ls [--status <s>] [--board <id>] [--judge] | show <id> | reject <id> [<reason>] | restore <id>",
        ],
        bools: &["judge"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "memory approve <id>   (only you, at a terminal: a finding proposed without a task)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "finding add --problem <t> --paths <a,b> --evidence <t> [--patch <file>] [--blocking] [--against-request] | take <id> | decline <id> --reason <why> | ls | show <id>",
        ],
        values: &["problem", "paths", "evidence", "patch", "reason"],
        bools: &["blocking", "against-request"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["msg send [--to <sessionId>] <text> | inbox"],
        values: &["to"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "merge run [--board <id>] [--once] [--force | --merged] | check --board <id> (--related <json> | --full) | status [--json] | approve <taskId> | reject <taskId> <reason>",
        ],
        values: &["related"],
        bools: &["once", "force", "merged", "full"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "run --board <id> [--workers N|auto|auto:N|unlimited] [--reserve <size>] [--session-mem <size>]",
            "    [--adaptive-route off|shadow|on] [--route-token-budget <tokens>]",
            "    [--turn-cap N] [--timeout 30m] [--mode default|overnight|thrifty|turbo] [--on-usage-limit ask|switch|wait]",
            "    [--unattended --request <file> [--minutes N] [--at-least N]]",
            "    [--json]   (headless Claude Code and Codex sessions; a mode presets workers and",
            "                continuation, flags and settings win; docs/operations.md)",
        ],
        own: &[
            "reserve",
            "turn-cap",
            "on-usage-limit",
            "adaptive-route",
            "route-token-budget",
            "unattended",
            "minutes",
            "at-least",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui watch [--board <id>] [--page sessions|map|inbox|options] [--once]",
            "               (the live board in a terminal; split a pane beside Codex CLI)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui snapshot [--board <id>]        (the Claude Code pane's read model; never creates the DB)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui ask --board <id> --body <question>   (a question for the person; any session)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui answer --board <id> --key <questionId> --body <reply> | accept|dismiss --key <proposalId>",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui approve|reject|retry --board <id> --key <taskId> --rev <revision> [--body <reason>]",
        ],
        values: &["rev"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui stop --board <id> --key <taskId> --rev <revision>   (end a task's fix chain; its merge stays held)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui set --board <id> [--approval auto|manual] [--fix-limit 0..3]",
            "       [--workers N|auto|auto:N|unlimited|run] [--session-mem <size>|learn]",
            "       [--autonomy manual|bounded]",
            "       (planner only; both change a running run: its worker cap and the memory it charges",
            "        each session, below the real peak to overlap sessions; bounded autonomy lets the",
            "        runner order tasks whose scopes overlap, see docs/autonomy.md)",
        ],
        values: &["fix-limit", "workers", "session-mem", "autonomy"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui resolve --board <id> --key <questionId|proposalId|taskId> [--rev <revision>] [--body <why>]",
            "           (takes a resolved problem out of the inbox; a task's comes back when it changes)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui activity --board <id> --task <taskId>   (a task's session: spend, last words, tool steps)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui changes --board <id> --task <taskId>    (files changed in the task's worktree; read-only)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "ui session --board <id> --task <taskId>    (a window on a fork of the task's headless session)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["db check [--json]                 (exit 1 on errors)"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["gate refusals [--since 7d] [--json]   (what the scope gate refused, grouped)"],
        values: &["since"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "gate review [--since <dur>] [--json]  (calls the tiered gate judged, to confirm or overrule)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["gate rules [rm <id>] [--json]         (the gate rules this repo learned)"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan scaffold <file> [--write] [--board <id> | --target <branch>]",
            "            (the interfaces.spec stubs; --write checks and lands them on the target)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "board replay [<boardId>] [--policy workers=N,drop=compile|all,gate=batch|tiered] [--json]",
            "             (the board's recorded run replayed in sim, recorded policy beside the variant)",
        ],
        values: &["policy"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "stats export [--out <file>]       (anonymized outcomes as JSON: no titles, paths hashed; no network)",
        ],
        values: &["out"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "tune ls | show <param> | revert <param> [--board <id>]   (the tuning registry, .thrust/tuning.json)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "tune promote <param> --evidence <file>   (refused without 6+ pairs, an interval above zero,",
            "                                          no landed loss and a matching manifest)",
            "       or with --recorded instead of a file: on its last eval run in the ledger, where",
            "                                          each earlier candidate widens the interval",
        ],
        values: &["evidence"],
        bools: &["recorded"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "tune manifest [--board <a,b>]     (the frozen manifest an evidence file must carry)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "tune propose <knob> <from> <to> --evidence <results> [--board <id>]",
            "             (staged replay and a held-out split; a winner is filed as a proposal, never applied)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "tune regressions [--json]         (accepted changes after which tasks land less often)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "failures ls [--json]              (known failures: repeated signatures and what resolved them)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "log ls [--subject repo|thrust] [--limit <n>] | show <id> | export   (what was chosen, what it was",
            "       expected to do, and what it did; export prints Markdown)",
        ],
        values: &["subject", "limit"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "explore start <goal> | ls | show [<id>] | stop [<id>]   (try several ideas for one approved goal",
            "        side by side and keep the one that scores best; `help loop` explains goals)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "loop [--once] [--interval <minutes>]   (learn from what landed and failed, and act on it)",
            "  loop status | stop | resume          (use against limits; `help loop` explains the modes)",
            "  loop import <board.sqlite>           (learn from the failures of a finished study run)",
            "  loop allow [--tokens-per-day <n>] [--gpu-hours <n>] [--study-jobs <n>] [--boards-per-day <n>]",
            "             [--max-failures <n>] [--verify <command>] [--study <names>] [--ssh-host <host>] [--off]",
            "             [--push <remote>/<branch>] [--goal <names>] [--todo <heading>] [--code-variants]",
        ],
        values: &[
            "interval",
            "tokens-per-day",
            "gpu-hours",
            "study-jobs",
            "boards-per-day",
            "max-failures",
            "verify",
            "study",
            "ssh-host",
            "push",
            "goal",
            "todo",
        ],
        bools: &["once", "off", "code-variants"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "study ls | show <name>            (experiments in .thrust/studies.json and their runs)",
            "    | close <run-key>              (you: ends an open run without its result)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "plan recall <text> [--kind <k>] [--json]   (similar past tasks as record-only cards)",
        ],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "structure check [--base <rev>] [--all] [--json]   (.thrust/structure.json; exit 1 on a",
            "                new violation in block mode, never with --all; on an invalid file always)",
        ],
        values: &["base"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["doctor [--json]"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "setup [--json] [--write] [--force] [--skills] [--no-intake]   (never opens the DB; no network)",
            "      [--mode shared|worktree] [--approval auto|manual] [--workers auto|auto:N|N|unlimited]  (intake)",
        ],
        bools: &["force", "skills"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["skill lint <path>...              (exit 1 on any problem)"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &["mcp                              (MCP over stdio; session from THRUST_SESSION)"],
        ..Cmd::NONE
    },
    Cmd {
        usage: &[
            "help [<command>]                  (also <command> --help or -h; never opens the DB)",
        ],
        own: &["help"],
        ..Cmd::NONE
    },
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::service::BoardAction;

    /// Commands the role gate never sees: `Cx::dispatch` handles them before it parses a
    /// [`BoardAction`], or they never reach it (`run`, `mcp`, `help`). A new command group of
    /// that kind goes here; a single such command in a gated group goes in [`UNGATED`].
    const UNGATED_GROUPS: &[&str] = &[
        "ui", "gate", "tune", "setup", "skill", "db", "doctor", "stats", "failures", "log", "loop",
        "explore", "study", "run", "mcp", "help", "handoff",
    ];
    const UNGATED: &[&str] = &[
        "board.map",
        "board.replay",
        "plan.recall",
        "plan.score",
        "structure.check",
    ];

    fn every_entry() -> impl Iterator<Item = &'static Cmd> {
        std::iter::once(&HEADER).chain(COMMANDS)
    }

    fn declared(c: &Cmd) -> impl Iterator<Item = &'static str> {
        c.values.iter().chain(c.bools).chain(c.own).copied()
    }

    /// The `--flag` names in `text`.
    fn flags_in(text: &str) -> BTreeSet<&str> {
        let mut found = BTreeSet::new();
        for (at, _) in text.match_indices("--") {
            let rest = &text[at + 2..];
            let len = rest
                .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
                .unwrap_or(rest.len());
            let name = rest[..len].trim_end_matches('-');
            if name.starts_with(|c: char| c.is_ascii_lowercase()) {
                found.insert(name);
            }
        }
        found
    }

    /// The commands an entry documents, spelled as the role gate names them (`group.cmd`; a
    /// command with no subcommand is `group.`).
    fn command_names(c: &Cmd) -> Vec<String> {
        let group = c.group();
        let mut names = Vec::new();
        // Commands that share a line are separated by ` | `; later segments name only the
        // subcommand. A segment that starts with a flag or a bracket (`[--parent <t> | --board
        // <id>]`) names none.
        for (i, segment) in c.usage[0].split(" | ").enumerate() {
            let mut words = segment.split_whitespace();
            let word = if i == 0 { words.nth(1) } else { words.next() };
            let Some(word) = word.filter(|w| w.starts_with(|c: char| c.is_ascii_lowercase()))
            else {
                if i == 0 {
                    names.push(format!("{group}."));
                }
                continue;
            };
            // `check test|build|lint` and `ui approve|reject|retry` list alternatives.
            for cmd in word.split('|') {
                names.push(match (group, cmd) {
                    ("check", "output") => "task.check_output".to_owned(),
                    ("check", _) => "task.check".to_owned(),
                    _ => format!("{group}.{}", cmd.replace('-', "_")),
                });
            }
        }
        names
    }

    #[test]
    fn the_usage_is_the_header_the_entries_and_the_footer() {
        let text = usage();
        assert!(text.starts_with("usage: thrust <command> "), "{text}");
        assert!(text.ends_with(FOOTER), "{text}");
        assert!(!text.contains('\r'));
        let lines: Vec<&str> = text.lines().collect();
        let body = &lines[1..lines.len() - FOOTER.lines().count()];
        let first_words: Vec<&str> = body
            .iter()
            .filter_map(|l| l.strip_prefix("  "))
            .filter(|l| !l.starts_with(' '))
            .map(|l| l.split_whitespace().next().unwrap_or(""))
            .collect();
        assert_eq!(
            first_words.len(),
            COMMANDS.len(),
            "an entry starts at a non-indented line"
        );
        assert!(body.iter().all(|l| l.starts_with("  ")), "{body:?}");
        for c in COMMANDS {
            assert!(!c.group().is_empty(), "{:?}", c.usage);
            assert!(
                c.usage[1..].iter().all(|l| l.starts_with(' ')),
                "{:?}",
                c.usage
            );
        }
        assert_eq!(group_usage(""), None);
        assert_eq!(group_usage("nope"), None);
    }

    #[test]
    fn every_flag_a_usage_line_names_is_declared_and_every_declaration_is_named() {
        let known: BTreeSet<&str> = every_entry().flat_map(declared).collect();
        for c in every_entry() {
            let text = c.usage.join("\n");
            let named = flags_in(&text);
            for f in &named {
                assert!(
                    known.contains(f),
                    "--{f} is named in `{}` but declared by no entry: add it to `values`, \
                     `bools` or `own` of that entry",
                    c.usage[0]
                );
            }
            for f in declared(c) {
                assert!(
                    named.contains(f),
                    "`{}` declares --{f} but never names it",
                    c.usage[0]
                );
            }
        }
        // One kind per flag, so the parser and the usage agree on whether it takes a value.
        for f in known {
            let own = every_entry().any(|c| c.own.contains(&f));
            let kinds = [is_value_flag(f), is_bool_flag(f), own];
            assert_eq!(kinds.iter().filter(|k| **k).count(), 1, "--{f}: {kinds:?}");
        }
    }

    #[test]
    fn the_registry_and_the_board_actions_agree() {
        let names: BTreeSet<String> = COMMANDS.iter().flat_map(command_names).collect();
        for name in &names {
            let group = name.split('.').next().unwrap_or("");
            if UNGATED_GROUPS.contains(&group) || UNGATED.contains(&name.as_str()) {
                continue;
            }
            assert!(
                name.parse::<BoardAction>().is_ok(),
                "`{name}` is in the registry but is no BoardAction (add it to `actions!` in \
                 service/roles.rs, or to the ungated lists in this test if dispatch handles it \
                 before the role gate)"
            );
        }
        for action in BoardAction::ALL {
            assert!(
                names.contains(action.as_str()),
                "{} is a BoardAction with no registry entry (`cli/registry.rs`)",
                action.as_str()
            );
        }
        // A listed ungated command is real: it does not parse as an action.
        for name in UNGATED {
            assert!(names.contains(*name), "{name} is no longer in the registry");
            assert!(
                name.parse::<BoardAction>().is_err(),
                "{name} is a BoardAction"
            );
        }
    }
}

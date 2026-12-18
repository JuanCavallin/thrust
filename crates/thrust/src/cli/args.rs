//! The board-lite argv grammar, kept exactly: flags may appear anywhere, a value flag takes the
//! next word whatever it looks like (`--title --json` sets the title to `--json`), a repeated
//! flag keeps its last value (all of them through [`Args::values`]), and every other word is a
//! positional (`-x` included). The golden scenarios pin this grammar, which clap's
//! (subcommand-scoped flags, `--` as a terminator, single-dash short flags, duplicate-flag
//! errors) cannot reproduce.

use std::collections::HashMap;

/// Flags that take a value. The first block is board-lite's; the rest are `thrust` additions.
const VALUE_FLAGS: &[&str] = &[
    "to",
    "session",
    "board",
    "title",
    "agent",
    "cwd",
    "timeout",
    "api",
    "acceptance",
    "scope",
    "after",
    "key",
    "mode",
    "text",
    "paths",
    "symbols",
    "related",
    "reason",
    // thrust
    "target",
    "width",
    "approval",
    "update",
    "kind",
    "body",
    "status",
    "since",
    "until",
    "rev",
    "task",
    "fix-limit",
    // the planner (spec 2026-12-15)
    "budget",
    "workers-max",
    "runs",
    "seed",
    "request",
    "trigger",
    "parent",
    "question",
    "option",
    "default",
    "touch",
    "reversible",
    "why",
    // setup (an intake answer; `run` parses its own)
    "workers",
    "session-mem",
    // ui set: the board's autonomy (docs/autonomy.md)
    "autonomy",
    // checks and scope requests (schema v11)
    "filter",
    "failure",
    "page",
    "path",
    // board replay
    "policy",
    // board report
    "compare",
    // plan backtest
    "threshold",
    // plan score
    "plan",
    "diff-files",
    // stats export
    "out",
    // plan apply and board start: blocking preflight codes to accept
    "override",
    // tune promote
    "evidence",
];

const BOOL_FLAGS: &[&str] = &[
    "json",
    "all",
    "plan-only",
    "dry-run",
    "explicit",
    "inferred",
    // thrust
    "ascii",
    "once",
    // the planner
    "write",
    "refresh",
    "no-intake",
    "yes",
    "apply",
    // setup
    "force",
    "skills",
    // plan backtest
    "write-policy",
    // memory ls: the shadow judge's scores
    "judge",
];

/// A usage error: printed with the usage text, exit 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl UsageError {
    pub fn new(msg: impl Into<String>) -> UsageError {
        UsageError(msg.into())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    pub pos: Vec<String>,
    values: HashMap<String, String>,
    /// Every value of every value flag, in argv order (`--option a --option b`).
    all: Vec<(String, String)>,
    bools: Vec<String>,
}

impl Args {
    pub fn parse(argv: &[String]) -> Result<Args, UsageError> {
        let mut a = Args::default();
        let mut it = argv.iter();
        while let Some(w) = it.next() {
            let Some(name) = w.strip_prefix("--") else {
                a.pos.push(w.clone());
                continue;
            };
            if BOOL_FLAGS.contains(&name) {
                if !a.bools.iter().any(|b| b == name) {
                    a.bools.push(name.to_owned());
                }
            } else if VALUE_FLAGS.contains(&name) {
                let v = it
                    .next()
                    .ok_or_else(|| UsageError::new(format!("--{name} needs a value")))?;
                a.values.insert(name.to_owned(), v.clone());
                a.all.push((name.to_owned(), v.clone()));
            } else {
                return Err(UsageError::new(format!("unknown flag --{name}")));
            }
        }
        Ok(a)
    }

    /// The flag's value, even an empty one.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Every value given for a repeatable flag, in order; empty when absent.
    pub fn values(&self, name: &str) -> Vec<&str> {
        self.all
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// The flag's value when it is non-empty (TS treats `''` as absent in these places).
    pub fn nonempty(&self, name: &str) -> Option<&str> {
        self.value(name).filter(|v| !v.is_empty())
    }

    pub fn has(&self, name: &str) -> bool {
        self.bools.iter().any(|b| b == name) || self.values.contains_key(name)
    }

    /// Positional `i`, or `missing <what>` (an empty word counts as missing).
    pub fn need(&self, i: usize, what: &str) -> Result<&str, UsageError> {
        self.pos
            .get(i)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| UsageError::new(format!("missing {what}")))
    }

    /// Positionals from `i` on, joined by spaces.
    pub fn rest(&self, i: usize) -> String {
        self.pos.get(i..).map(|r| r.join(" ")).unwrap_or_default()
    }
}

/// Whether the command line asks for usage, and about which command group (`""` for all):
/// `help [<group>]`, `--help` anywhere it is not a value flag's value, or `-h` as one of the
/// first three positionals (later ones are free text, e.g. `task note <id> -h`). Unknown flags
/// are skipped, not refused: `run` has its own flags, and `x --bogus --help` still wants help.
pub fn help_topic(argv: &[String]) -> Option<String> {
    if argv.first().is_some_and(|w| w == "help") {
        return Some(argv.get(1).cloned().unwrap_or_default());
    }
    let mut pos: Vec<&str> = Vec::new();
    let mut help = false;
    let mut it = argv.iter();
    while let Some(w) = it.next() {
        if w == "--help" || (w == "-h" && pos.len() < 3) {
            help = true;
        } else if let Some(name) = w.strip_prefix("--") {
            if VALUE_FLAGS.contains(&name) {
                it.next();
            }
        } else {
            pos.push(w);
        }
    }
    help.then(|| pos.first().map(|s| (*s).to_owned()).unwrap_or_default())
}

/// `a, b,,c` -> `["a", "b", "c"]`.
pub fn list(v: Option<&str>) -> Vec<String> {
    v.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Args, UsageError> {
        Args::parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn flags_anywhere_and_value_takes_next_word() {
        let a = p(&["--json", "board", "create", "--title", "--json", "x.json"]).unwrap();
        assert_eq!(a.pos, ["board", "create", "x.json"]);
        assert_eq!(a.value("title"), Some("--json"));
        assert!(a.has("json"));
    }

    #[test]
    fn single_dash_is_positional_and_last_value_wins() {
        let a = p(&["task", "note", "t1", "-5", "--to", "a", "--to", "b"]).unwrap();
        assert_eq!(a.rest(3), "-5");
        assert_eq!(a.value("to"), Some("b"));
        assert_eq!(a.values("to"), ["a", "b"]);
        assert!(a.values("option").is_empty());
    }

    #[test]
    fn planner_flags_parse() {
        let a = p(&[
            "decision",
            "raise",
            "--option",
            "a",
            "--option",
            "b",
            "--touch",
            "x.rs",
            "--yes",
            "--no-intake",
        ])
        .unwrap();
        assert_eq!(a.values("option"), ["a", "b"]);
        assert_eq!(a.values("touch"), ["x.rs"]);
        assert!(a.has("yes") && a.has("no-intake"));
    }

    #[test]
    fn setup_flags_parse() {
        let a = p(&[
            "setup",
            "--json",
            "--write",
            "--force",
            "--skills",
            "--no-intake",
            "--workers",
            "auto:3",
        ])
        .unwrap();
        assert_eq!(a.pos, ["setup"]);
        assert!(
            ["json", "write", "force", "skills", "no-intake"]
                .iter()
                .all(|f| a.has(f))
        );
        assert_eq!(a.value("workers"), Some("auto:3"));
        let h = |a: &[&str]| help_topic(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(h(&["setup", "--help"]).as_deref(), Some("setup"));
        assert_eq!(h(&["skill", "lint", "-h"]).as_deref(), Some("skill"));
    }

    #[test]
    fn check_and_scope_flags_parse() {
        let a = p(&[
            "check",
            "output",
            "h1",
            "--failure",
            "2",
            "--page",
            "3",
            "--filter",
            "a::b",
        ])
        .unwrap();
        assert_eq!(a.pos, ["check", "output", "h1"]);
        assert_eq!(
            (a.value("failure"), a.value("page"), a.value("filter")),
            (Some("2"), Some("3"), Some("a::b"))
        );
        let a = p(&["task", "scope-request", "t1", "--path", "src/x.rs"]).unwrap();
        assert_eq!(a.value("path"), Some("src/x.rs"));
    }

    #[test]
    fn errors_match_board_lite() {
        assert_eq!(p(&["--bogus"]).unwrap_err().0, "unknown flag --bogus");
        assert_eq!(p(&["x", "--title"]).unwrap_err().0, "--title needs a value");
        assert_eq!(p(&["--"]).unwrap_err().0, "unknown flag --");
    }

    #[test]
    fn help_topic_finds_usage_requests() {
        let h = |a: &[&str]| help_topic(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(h(&["--help"]).as_deref(), Some(""));
        assert_eq!(h(&["-h"]).as_deref(), Some(""));
        assert_eq!(h(&["help"]).as_deref(), Some(""));
        assert_eq!(h(&["help", "plan"]).as_deref(), Some("plan"));
        assert_eq!(h(&["plan", "prompt", "--help"]).as_deref(), Some("plan"));
        assert_eq!(
            h(&["--json", "plan", "apply", "-h"]).as_deref(),
            Some("plan")
        );
        assert_eq!(
            h(&["run", "--workers", "2", "--help"]).as_deref(),
            Some("run")
        );
        // A value flag's value and free text are not requests.
        assert_eq!(h(&["task", "note", "t1", "-h"]), None);
        assert_eq!(h(&["task", "add", "--title", "--help"]), None);
        assert_eq!(h(&["board", "show"]), None);
    }

    #[test]
    fn usage_names_every_flag() {
        for f in VALUE_FLAGS.iter().chain(BOOL_FLAGS) {
            assert!(
                crate::cli::USAGE.contains(&format!("--{f}")),
                "USAGE does not mention --{f}"
            );
        }
    }

    #[test]
    fn list_trims_and_drops_empties() {
        assert_eq!(list(Some(" a, b,,c ")), ["a", "b", "c"]);
        assert!(list(Some(",")).is_empty());
        assert!(list(None).is_empty());
    }
}

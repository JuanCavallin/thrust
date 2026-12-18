//! The record of scope-gate refusals: every call the PreToolUse gate denied, or could not decide
//! (headless denies those too), and every command shape it learned to allow or pinned to deny
//! (`gate_rules`), appended as one JSON line to `gate-refusals.jsonl` next to the DB. `thrust gate refusals` groups them, so the read-only and runner tables grow from what
//! workers were actually refused instead of from memory.
//!
//! Recording never fails the hook and never opens the DB. The file is local, beside the DB and
//! `board-hook.log`; command text is cut to [`INPUT_CAP`], and it can still hold whatever a
//! worker typed, so it is shown only inside `<untrusted-board-content>`.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::output::slice_utf16;

/// UTF-16 units of the command or path kept per refusal.
pub const INPUT_CAP: usize = 400;
const REASON_CAP: usize = 400;
/// Past this size the file moves to `gate-refusals.1.jsonl` (replacing the older one).
const ROTATE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// The gate decided deny (outside scope, off the safe list).
    Denied,
    /// The gate could not tell (an unknown shell command): denied headless, Claude Code's own
    /// permission flow interactive.
    Unsure,
    /// A command shape the gate learned to allow from clean contained runs (`gate_rules`).
    Promoted,
    /// A command shape the gate pinned to deny after strikes (`gate_rules`).
    Pinned,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Denied => "denied",
            Kind::Unsure => "unsure",
            Kind::Promoted => "promoted",
            Kind::Pinned => "pinned",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub at: String,
    pub session: String,
    pub kind: Kind,
    pub headless: bool,
    pub tool: String,
    /// The command (Bash, PowerShell) or the target path (edit tools), cut to [`INPUT_CAP`].
    pub input: String,
    pub reason: String,
    /// Keys of the tasks the session held.
    #[serde(default)]
    pub tasks: Vec<String>,
}

impl Refusal {
    /// A refusal stamped now.
    pub fn new(
        session: &str,
        kind: Kind,
        headless: bool,
        tool: &str,
        tool_input: &Value,
        reason: &str,
        tasks: Vec<String>,
    ) -> Refusal {
        let input = ["command", "file_path", "notebook_path", "path"]
            .iter()
            .find_map(|k| tool_input.get(*k).and_then(Value::as_str))
            .unwrap_or_default();
        Refusal {
            at: crate::clock::iso(crate::clock::Clock::now()),
            session: session.to_owned(),
            kind,
            headless,
            tool: tool.to_owned(),
            input: slice_utf16(input, INPUT_CAP).to_owned(),
            reason: slice_utf16(reason, REASON_CAP).to_owned(),
            tasks,
        }
    }

    /// What the refusal is about: a shell command's program (after any `VAR=value` words), or
    /// the tool name for anything else.
    pub fn program(&self) -> String {
        if !matches!(self.tool.as_str(), "Bash" | "PowerShell") {
            return self.tool.clone();
        }
        self.input
            .split_whitespace()
            .find(|w| !is_assignment(w))
            .unwrap_or_default()
            .to_owned()
    }
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

pub fn path(db: &Path) -> PathBuf {
    db.parent()
        .unwrap_or(Path::new("."))
        .join("gate-refusals.jsonl")
}

fn rotated(db: &Path) -> PathBuf {
    db.parent()
        .unwrap_or(Path::new("."))
        .join("gate-refusals.1.jsonl")
}

/// Appends `r`. Never fails: a refusal still refuses when it cannot be recorded. One short
/// line per `write`, so concurrent hooks appending to the file do not interleave.
pub fn record(db: &Path, r: &Refusal) {
    let file = path(db);
    let Ok(mut line) = serde_json::to_string(r) else {
        return;
    };
    line.push('\n');
    let _ = (|| -> std::io::Result<()> {
        if let Some(d) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(d)?;
        }
        if std::fs::metadata(&file).is_ok_and(|m| m.len() > ROTATE_BYTES) {
            let _ = std::fs::rename(&file, rotated(db));
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)?
            .write_all(line.as_bytes())
    })();
}

/// Every readable refusal, oldest first (the rotated file, then the current one). Lines that do
/// not parse are skipped.
pub fn read(db: &Path) -> Vec<Refusal> {
    let mut out = Vec::new();
    for f in [rotated(db), path(db)] {
        let Ok(file) = std::fs::File::open(&f) else {
            continue;
        };
        out.extend(
            std::io::BufReader::new(file)
                .lines()
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str::<Refusal>(&l).ok()),
        );
    }
    out
}

/// Refusals with the same kind, program and reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub count: usize,
    pub headless: usize,
    pub kind: Kind,
    pub program: String,
    pub reason: String,
    /// The most recent refusal's input.
    pub example: String,
    pub last_at: String,
}

/// Groups the refusals at or after `since` (all when `None`), most frequent first.
pub fn group(refusals: &[Refusal], since: Option<Timestamp>) -> Vec<Group> {
    let mut groups: BTreeMap<(Kind, String, String), Group> = BTreeMap::new();
    for r in refusals {
        if let Some(since) = since
            && crate::clock::parse_iso(&r.at).is_none_or(|t| t < since)
        {
            continue;
        }
        let program = r.program();
        let g = groups
            .entry((r.kind, program.clone(), r.reason.clone()))
            .or_insert_with(|| Group {
                count: 0,
                headless: 0,
                kind: r.kind,
                program,
                reason: r.reason.clone(),
                example: String::new(),
                last_at: String::new(),
            });
        g.count += 1;
        g.headless += usize::from(r.headless);
        if r.at >= g.last_at {
            g.last_at.clone_from(&r.at);
            g.example.clone_from(&r.input);
        }
    }
    let mut out: Vec<Group> = groups.into_values().collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_at.cmp(&a.last_at)));
    out
}

/// `30m`, `12h`, `7d`, or bare seconds.
pub fn parse_since(s: &str) -> Option<std::time::Duration> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let secs = match unit {
        "" | "s" => n,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        "d" => n.checked_mul(86_400)?,
        _ => return None,
    };
    (secs > 0).then(|| std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(at: &str, kind: Kind, headless: bool, tool: &str, input: Value, reason: &str) -> Refusal {
        let mut r = Refusal::new("s1", kind, headless, tool, &input, reason, vec![]);
        r.at = at.to_owned();
        r
    }

    #[test]
    fn program_skips_assignments_and_names_edit_tools() {
        let cmd = |c: &str| r("t", Kind::Unsure, true, "Bash", json!({"command": c}), "x");
        assert_eq!(cmd("cd src && ls").program(), "cd");
        assert_eq!(cmd("FOO=1 BAR_2=x cargo test").program(), "cargo");
        assert_eq!(cmd("a=b").program(), "");
        assert_eq!(cmd("x=1=2 grep -r y").program(), "grep");
        let edit = r(
            "t",
            Kind::Denied,
            false,
            "Edit",
            json!({"file_path": "/r/src/b.rs"}),
            "outside scope",
        );
        assert_eq!(edit.program(), "Edit");
        assert_eq!(edit.input, "/r/src/b.rs");
    }

    #[test]
    fn input_and_reason_are_capped() {
        let long = "x".repeat(INPUT_CAP * 2);
        let e = r(
            "t",
            Kind::Unsure,
            true,
            "Bash",
            json!({"command": long}),
            &long,
        );
        assert_eq!(e.input.len(), INPUT_CAP);
        assert_eq!(e.reason.len(), REASON_CAP);
    }

    #[test]
    fn record_read_and_group() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        assert!(read(&db).is_empty());
        let bash = |c: &str| json!({"command": c});
        for e in [
            r(
                "2026-12-01T00:00:00.000Z",
                Kind::Unsure,
                true,
                "Bash",
                bash("cd a && ls"),
                "directory change",
            ),
            r(
                "2026-12-10T00:00:00.000Z",
                Kind::Unsure,
                true,
                "Bash",
                bash("cd b && ls"),
                "directory change",
            ),
            r(
                "2026-12-11T00:00:00.000Z",
                Kind::Unsure,
                false,
                "Bash",
                bash("cd c && ls"),
                "directory change",
            ),
            r(
                "2026-12-12T00:00:00.000Z",
                Kind::Denied,
                true,
                "Edit",
                json!({"file_path": "/x"}),
                "outside scope",
            ),
        ] {
            record(&db, &e);
        }
        // A torn or foreign line is skipped, not fatal.
        std::fs::OpenOptions::new()
            .append(true)
            .open(path(&db))
            .unwrap()
            .write_all(b"{not json\n")
            .unwrap();
        let all = read(&db);
        assert_eq!(all.len(), 4);

        let g = group(&all, None);
        assert_eq!(g.len(), 2);
        assert_eq!((g[0].count, g[0].headless), (3, 2));
        assert_eq!(g[0].program, "cd");
        assert_eq!(g[0].example, "cd c && ls", "the latest example");
        assert_eq!(g[1].program, "Edit");

        let since = crate::clock::parse_iso("2026-12-10T00:00:00.000Z");
        let g = group(&all, since);
        assert_eq!(g[0].count, 2, "older refusals are left out");
    }

    #[test]
    fn rotation_keeps_the_previous_file_readable() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        let old = r(
            "2026-12-01T00:00:00.000Z",
            Kind::Unsure,
            true,
            "Bash",
            json!({"command": "old"}),
            "r",
        );
        let mut big = serde_json::to_string(&old).unwrap();
        big.push('\n');
        let n = usize::try_from(ROTATE_BYTES).unwrap() / big.len() + 1;
        std::fs::write(path(&db), big.repeat(n)).unwrap();
        let new = r(
            "2026-12-02T00:00:00.000Z",
            Kind::Unsure,
            true,
            "Bash",
            json!({"command": "new"}),
            "r",
        );
        record(&db, &new);
        assert!(rotated(&db).is_file());
        let all = read(&db);
        assert_eq!(all.len(), n + 1);
        assert_eq!(all.last().unwrap().input, "new");
    }

    #[test]
    fn since_parses_units() {
        assert_eq!(parse_since("7d").unwrap().as_secs(), 7 * 86_400);
        assert_eq!(parse_since("12h").unwrap().as_secs(), 12 * 3600);
        assert_eq!(parse_since("90").unwrap().as_secs(), 90);
        assert!(parse_since("0d").is_none());
        assert!(parse_since("7w").is_none());
        assert!(parse_since("").is_none());
    }
}

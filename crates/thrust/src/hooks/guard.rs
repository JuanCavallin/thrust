//! Headless guards on a worker's tool calls. Neither ever blocks a call by itself.
//!
//! - Stuck guard: per session, the same Bash command failing [`STUCK_BASH`] times, or the same
//!   file edited [`STUCK_EDIT`] times, adds one context line that suggests `task block --until`.
//!   Counts live in a small JSON file per session in `hook-guard/` next to the DB, written by
//!   PostToolUse and PostToolUseFailure only (never on the PreToolUse path), and removed at
//!   SessionEnd.
//! - Denial escalation: when [`DENY_ESCALATE`] of the session's last [`DENY_WINDOW`] calls were
//!   denied, the deny text says [`ESCALATED`]. Denials come from the refusal record (read here,
//!   written only by the gate); completed calls from the guard file.
//!
//! The note names no command or path: the counts key on them, the text does not repeat them.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::adapter::str_field;
use super::refusals::{self, Refusal};
use crate::cli::output::{collapse, slice_utf16};

/// Failures of one Bash command that add the stuck note.
pub const STUCK_BASH: u32 = 3;
/// Edits of one file that add the stuck note.
pub const STUCK_EDIT: u32 = 6;
/// Calls the denial count looks back over.
pub const DENY_WINDOW: usize = 8;
/// Denials in the window that escalate the deny text.
pub const DENY_ESCALATE: usize = 3;
/// What an escalated deny says.
pub const ESCALATED: &str = "these stay denied; propose instead";
/// Bytes read from the end of the refusal record.
const REFUSAL_TAIL: u64 = 64 * 1024;
/// Distinct commands or files counted per session; further ones are not counted.
const MAX_KEYS: usize = 200;
const KEY_CAP: usize = 400;
const DIR: &str = "hook-guard";

/// One session's counts.
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    /// When the session's last [`DENY_WINDOW`] completed calls finished (ISO, oldest first).
    #[serde(default)]
    calls: Vec<String>,
    #[serde(default)]
    bash: BTreeMap<String, u32>,
    #[serde(default)]
    edits: BTreeMap<String, u32>,
}

fn file(db: &Path, session: &str) -> Option<PathBuf> {
    let name: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(80)
        .collect();
    if name.is_empty() {
        return None;
    }
    Some(
        db.parent()
            .unwrap_or(Path::new("."))
            .join(DIR)
            .join(format!("{name}.json")),
    )
}

fn load(path: &Path) -> State {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save(path: &Path, s: &State) {
    let Ok(text) = serde_json::to_string(s) else {
        return;
    };
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(path, text);
}

/// Bumps `key` in `map`; the new count, or `None` when the map is full and `key` is new.
fn bump(map: &mut BTreeMap<String, u32>, key: String) -> Option<u32> {
    if map.len() >= MAX_KEYS && !map.contains_key(&key) {
        return None;
    }
    let n = map.entry(key).or_insert(0);
    *n = n.saturating_add(1);
    Some(*n)
}

/// Records a finished tool call of `session` (PostToolUse or PostToolUseFailure) and returns the
/// stuck note when this call reaches a threshold. Never fails; the DB must already exist.
pub fn after_tool(
    db: &Path,
    session: &str,
    event: &str,
    input: &Value,
    cli: &str,
) -> Option<String> {
    let path = file(db, session)?;
    let mut s = load(&path);
    s.calls.push(crate::clock::iso(crate::clock::Clock::now()));
    let extra = s.calls.len().saturating_sub(DENY_WINDOW);
    s.calls.drain(..extra);
    let tool = str_field(input, "tool_name").unwrap_or_default();
    let tool_input = input.get("tool_input");
    let mut note = None;
    match (event, tool) {
        ("PostToolUseFailure", "Bash" | "PowerShell") => {
            if let Some(cmd) = tool_input.and_then(|t| str_field(t, "command")) {
                let key = slice_utf16(&collapse(cmd), KEY_CAP).to_owned();
                if !key.is_empty() && bump(&mut s.bash, key) == Some(STUCK_BASH) {
                    note = Some(stuck_note(
                        &format!("the same command has failed {STUCK_BASH} times"),
                        cli,
                        session,
                    ));
                }
            }
        }
        ("PostToolUse", "Edit" | "Write" | "MultiEdit" | "NotebookEdit") => {
            if let Some(p) = tool_input
                .and_then(|t| str_field(t, "file_path").or_else(|| str_field(t, "notebook_path")))
            {
                let key = slice_utf16(&p.replace('\\', "/"), KEY_CAP).to_owned();
                if !key.is_empty() && bump(&mut s.edits, key) == Some(STUCK_EDIT) {
                    note = Some(stuck_note(
                        &format!("you have edited the same file {STUCK_EDIT} times"),
                        cli,
                        session,
                    ));
                }
            }
        }
        _ => {}
    }
    save(&path, &s);
    note
}

/// The one-line stuck note. Ours only: no command or path text.
pub fn stuck_note(what: &str, cli: &str, session: &str) -> String {
    format!(
        "Thrust guard: {what} in this session. Change approach instead of repeating it; if the task \
         needs something you cannot provide, run `{cli} task block <id> <reason> --until \
         needs:<prog>|mem:<size>|file:<path>|after:30m --session {session}` and stop."
    )
}

/// Forgets `session`'s counts (SessionEnd).
pub fn forget(db: &Path, session: &str) {
    if let Some(p) = file(db, session) {
        let _ = std::fs::remove_file(p);
    }
}

/// The session's headless refusals among the last [`REFUSAL_TAIL`] bytes of the refusal record.
fn recent_refusals(db: &Path, session: &str) -> Vec<Refusal> {
    let Ok(mut f) = std::fs::File::open(refusals::path(db)) else {
        return Vec::new();
    };
    let len = f.metadata().map_or(0, |m| m.len());
    let from = len.saturating_sub(REFUSAL_TAIL);
    if f.seek(SeekFrom::Start(from)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if from > 0 {
        // A cut line.
        lines.next();
    }
    lines
        .filter_map(|l| serde_json::from_str::<Refusal>(l).ok())
        .filter(|r| r.session == session && r.headless)
        .collect()
}

/// Denials among `session`'s last [`DENY_WINDOW`] calls: its refusals and its completed calls,
/// by time. On equal times a denial counts as the later call.
pub fn recent_denials(db: &Path, session: &str) -> usize {
    let mut calls: Vec<(String, bool)> = recent_refusals(db, session)
        .into_iter()
        .map(|r| (r.at, true))
        .collect();
    if let Some(p) = file(db, session) {
        calls.extend(load(&p).calls.into_iter().map(|at| (at, false)));
    }
    calls.sort();
    calls
        .iter()
        .rev()
        .take(DENY_WINDOW)
        .filter(|(_, denied)| *denied)
        .count()
}

/// The deny text for `why`: escalated when [`DENY_ESCALATE`] of the last [`DENY_WINDOW`] calls
/// (this one included, already in the refusal record) were denied.
pub fn deny_text(db: &Path, session: &str, why: &str, cli: &str) -> String {
    let n = recent_denials(db, session);
    if n < DENY_ESCALATE {
        return why.to_owned();
    }
    format!(
        "thrust gate: {n} of your last {DENY_WINDOW} calls were denied, and {ESCALATED}. Do not \
         retry them or look for another way around the gate: propose the work with the task_propose \
         tool or `{cli} task propose`, then carry on within your task. This call: {why}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash_fail(cmd: &str) -> Value {
        json!({"tool_name": "Bash", "tool_input": {"command": cmd}})
    }

    #[test]
    fn stuck_note_once_at_each_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        let f = |e: &str, v: &Value| after_tool(&db, "s1", e, v, "thrust");
        assert!(f("PostToolUseFailure", &bash_fail("cargo test")).is_none());
        assert!(f("PostToolUseFailure", &bash_fail("cargo  test")).is_none());
        // Another session counts apart.
        assert!(
            after_tool(
                &db,
                "s2",
                "PostToolUseFailure",
                &bash_fail("cargo test"),
                "t"
            )
            .is_none()
        );
        let n = f("PostToolUseFailure", &bash_fail("cargo test")).unwrap();
        assert!(n.contains("task block") && n.contains("--until"), "{n}");
        assert!(!n.contains("cargo test"), "{n}");
        assert!(f("PostToolUseFailure", &bash_fail("cargo test")).is_none());
        // A passing run is not a failure.
        assert!(f("PostToolUse", &bash_fail("ls")).is_none());
        let edit = json!({"tool_name": "Edit", "tool_input": {"file_path": "C:\\r\\a.rs"}});
        for _ in 1..STUCK_EDIT {
            assert!(f("PostToolUse", &edit).is_none());
        }
        assert!(
            f("PostToolUse", &edit)
                .unwrap()
                .contains("edited the same file 6 times")
        );
        forget(&db, "s1");
        assert!(!file(&db, "s1").unwrap().exists());
    }

    #[test]
    fn denials_count_over_the_last_calls() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("board.sqlite");
        let deny = |at: &str| {
            let mut r = Refusal::new(
                "s1",
                refusals::Kind::Denied,
                true,
                "Edit",
                &json!({"file_path": "x"}),
                "outside",
                vec![],
            );
            r.at = at.to_owned();
            refusals::record(&db, &r);
        };
        deny("2026-12-01T00:00:01.000Z");
        deny("2026-12-01T00:00:02.000Z");
        assert_eq!(recent_denials(&db, "s1"), 2);
        assert_eq!(deny_text(&db, "s1", "why", "thrust"), "why");
        deny("2026-12-01T00:00:03.000Z");
        assert_eq!(recent_denials(&db, "s2"), 0);
        let t = deny_text(&db, "s1", "why", "thrust");
        assert!(
            t.contains(ESCALATED) && t.ends_with("This call: why"),
            "{t}"
        );
        // Six completed calls after them push two out of the window.
        let p = file(&db, "s1").unwrap();
        save(
            &p,
            &State {
                calls: (0..6)
                    .map(|i| format!("2026-12-01T00:00:1{i}.000Z"))
                    .collect(),
                ..State::default()
            },
        );
        assert_eq!(recent_denials(&db, "s1"), 2);
    }
}

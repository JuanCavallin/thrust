//! What no agent may do, whoever it works for: give the loop its grant or change the files that
//! hold it. Checked before the scope gate and without the DB, for every session.
//!
//! A second line only. `thrust loop allow` itself asks for a terminal and a typed word; this
//! stops the plain attempts early and says why.

use std::path::Path;

use serde_json::Value;

use crate::service::grant::GRANT_FILE;

/// The person's commands: `(group, verb)`.
const COMMANDS: &[(&str, &str)] = &[
    ("loop", "allow"),
    ("loop", "resume"),
    ("study", "close"),
    ("memory", "approve"),
    ("explore", "start"),
];
/// SQL that changes the ledgers.
const SQL: &[&str] = &[
    "insert ", "update ", "delete ", "replace ", "drop ", "alter ",
];

/// Why the call is refused. `home` is the folder that holds the grant.
pub fn refused(tool: &str, input: &Value, cwd: &Path, home: &Path) -> Option<String> {
    let field = |k: &str| input.get(k).and_then(Value::as_str);
    match tool {
        "Edit" | "Write" | "MultiEdit" => file(field("file_path")?, cwd, home),
        "NotebookEdit" => file(field("notebook_path")?, cwd, home),
        "Bash" | "PowerShell" => command(field("command")?),
        _ => None,
    }
}

fn file(path: &str, cwd: &Path, home: &Path) -> Option<String> {
    let at = plain(&cwd.join(path).to_string_lossy());
    let home = plain(&home.to_string_lossy());
    let inside = at.strip_prefix(&home).is_some_and(|r| r.starts_with('/'));
    inside.then(|| {
        "thrust gate: thrust's own folder holds what the user allowed; only they change it".into()
    })
}

/// Forward slashes, no `.` or `..`, lower case: enough to compare on every platform.
fn plain(path: &str) -> String {
    let path = path.replace('\\', "/").to_lowercase();
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "." => {}
            ".." => {
                parts.pop();
            }
            p if p.is_empty() && !parts.is_empty() => {}
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn command(cmd: &str) -> Option<String> {
    let low = cmd.to_lowercase().replace('\\', "/");
    // Nothing below can match without one of these words.
    if !low.contains("thrust") {
        return None;
    }
    let words: Vec<&str> = low
        .split(|c: char| c.is_whitespace() || "\"'`;&|(),[]".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let is_thrust = |w: &str| {
        let name = w.rsplit('/').next().unwrap_or(w);
        name == "thrust" || name == "thrust.exe"
    };
    for (i, w) in words.iter().enumerate() {
        if !is_thrust(w) {
            continue;
        }
        // Flags may stand before the group; a later command's words are not this one's.
        let mut rest = words[i + 1..].iter().filter(|w| !w.starts_with('-'));
        let (group, verb) = (rest.next(), rest.next());
        if let (Some(group), Some(verb)) = (group, verb)
            && COMMANDS.contains(&(group, verb))
        {
            return Some(format!(
                "thrust gate: only the user runs `thrust {group} {verb}`, in a terminal of their own"
            ));
        }
    }
    let own = ".thrust/";
    if low.contains(&format!("{own}{GRANT_FILE}")) || low.contains(".thrust/loop/") {
        return Some(
            "thrust gate: that file holds what the user allowed; only they change it".into(),
        );
    }
    if low.contains(".thrust/board.sqlite") && SQL.iter().any(|s| low.contains(s)) {
        return Some("thrust gate: the board DB is changed only through thrust commands".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sh(cmd: &str) -> bool {
        refused(
            "Bash",
            &json!({ "command": cmd }),
            Path::new("/r"),
            Path::new("/h/.thrust"),
        )
        .is_some()
    }

    #[test]
    fn the_grant_is_the_users() {
        for cmd in [
            "thrust loop allow --off",
            "cd x && \"C:\\bin\\thrust.exe\" loop resume",
            "thrust --json loop allow",
            "thrust memory approve m_1",
            "thrust explore start gate",
            "echo '{}' > ~/.thrust/autonomy.json",
            "cp a $HOME/.thrust/loop/bin/1/thrust",
            "sqlite3 ~/.thrust/board.sqlite 'UPDATE loop_state SET stopped = NULL'",
        ] {
            assert!(sh(cmd), "{cmd}");
        }
    }

    #[test]
    fn ordinary_work_passes() {
        for cmd in [
            "thrust loop status",
            "thrust loop stop",
            "thrust explore show",
            "thrust explore stop e_1",
            "thrust loop --once",
            "thrust task done t_1",
            "cat .thrust/settings.json",
            "sqlite3 ~/.thrust/board.sqlite 'select * from tasks'",
            "grep -rn autonomy.json crates",
            "cargo test",
        ] {
            assert!(!sh(cmd), "{cmd}");
        }
    }

    #[test]
    fn a_write_into_the_home_folder_is_refused_however_it_is_spelled() {
        let deny = |p: &str| {
            refused(
                "Write",
                &json!({ "file_path": p }),
                Path::new("/r/x"),
                Path::new("/h/.thrust"),
            )
            .is_some()
        };
        assert!(deny("/h/.thrust/autonomy.json"));
        assert!(deny("/h/y/../.thrust/loop/builds.json"));
        assert!(deny("../../h/.thrust/a"));
        assert!(!deny("/h/.thrusty/a"));
        assert!(!deny("/r/x/.thrust/settings.json"));
        assert!(!deny("src/a.rs"));
    }
}

//! Learned gate rules (`gate_rules`, schema v11): a command's shape, the key a rule is kept
//! under, and its verdict for a repo.
//!
//! [`shape`] abstracts a command: the program and its flags stay, a path becomes `<in-scope>`
//! (inside the task's writeScope), `<scratch>` (under a scratch directory) or `<path>`
//! (anything else), and every other free value `<v>`; the first plain word (a subcommand such
//! as `test` in `cargo test`) stays as written.
//!
//! Every contained run (T2) is recorded in `gate_runs` under its shape; [`observe`] then turns
//! the shape's history into a rule, with no person in the loop: [`MIN_CLEAN`] clean runs over
//! [`MIN_TASKS`] tasks and no strike promote it to `allow`, [`PIN_STRIKES`] strikes pin it to
//! `deny`. A rule a person revoked (`thrust gate rules rm`) is left alone. T1
//! ([`super::tiers::learned`]) reads the active rules of the repo: a learned `allow` skips the
//! prompt, not the audit, and only headless; interactive sessions honour it only when a person
//! pinned it ([`is_pinned`]).

use std::path::Path;

use serde::Serialize;
use serde_json::json;
use thrust_core::scope::{Scope, to_repo_path};
use thrust_store::rusqlite::{self, Connection, OptionalExtension};

use super::shell::{self, Dialect};
use super::tiers;

/// A path inside the task's writeScope.
pub const IN_SCOPE: &str = "<in-scope>";
/// A path under a scratch directory ([`tiers::SCRATCH_DIRS`]).
pub const SCRATCH: &str = "<scratch>";
/// Any other path: outside the scope, outside the worktree, or one the gate cannot place.
pub const PATH: &str = "<path>";
/// A free value (a package name, a test filter, a message).
pub const VALUE: &str = "<v>";

/// Clean runs a shape needs before it is promoted to `allow`.
pub const MIN_CLEAN: i64 = 5;
/// Distinct tasks those clean runs must come from.
pub const MIN_TASKS: i64 = 2;
/// Strikes that pin a shape to `deny`.
pub const PIN_STRIKES: i64 = 2;

/// The shape of `argv` for a task with `scope` in the worktree at `root`: the program and its
/// flags with paths and free values abstracted, so one rule covers the same command on other
/// files in scope. Relative paths are read from `root`. Never touches the filesystem.
pub fn shape(argv: &[String], scope: &Scope, root: &Path) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    let mut words = argv.iter().map(String::as_str).peekable();
    // `NAME=value` words before the program.
    while let Some(w) = words.peek() {
        match assignment(w) {
            Some((name, value)) => {
                out.push(format!("{name}={}", class(value, scope, root)));
                words.next();
            }
            None => break,
        }
    }
    let prog = words.next().ok_or("no program")?;
    if prog.is_empty() {
        return Err("an empty program".into());
    }
    out.push(program(prog));
    let mut sub = true;
    let mut operands_only = false;
    for w in words {
        let tok = if operands_only {
            class(w, scope, root)
        } else if w == "--" {
            operands_only = true;
            sub = false;
            w.to_owned()
        } else if w.len() > 1 && w.starts_with('-') {
            flag(w, scope, root)
        } else if sub && subcommand(w) {
            sub = false;
            w.to_owned()
        } else {
            sub = false;
            class(w, scope, root)
        };
        // `rustfmt a.rs b.rs` and `rustfmt a.rs` share a shape.
        if tok.starts_with('<') && out.last() == Some(&tok) {
            continue;
        }
        out.push(tok);
    }
    Ok(out.join(" "))
}

/// The shape of a whole shell command: one simple command, its output redirections as
/// `> <class>`. `Err` for anything else (several commands, a substitution, a variable).
pub fn shape_of_command(
    cmd: &str,
    dialect: Dialect,
    scope: &Scope,
    root: &Path,
) -> Result<String, String> {
    let mut cmds = shell::simple_commands(cmd, dialect).ok_or("not plain commands")?;
    if cmds.len() != 1 {
        return Err("not one simple command".into());
    }
    let c = cmds.remove(0);
    let mut s = shape(&c.words, scope, root)?;
    for r in &c.redirects {
        s.push_str(" > ");
        s.push_str(&class(r, scope, root));
    }
    Ok(s)
}

/// Whether a shape may become an `allow` rule: it names no path outside the scope and scratch,
/// and its program is installed, not a file in the worktree (which a worker could rewrite).
pub fn promotable(shape: &str) -> bool {
    let mut words = shape.split(' ');
    let prog = loop {
        match words.next() {
            Some(w) if assignment(w).is_some() => continue,
            Some(w) => break w,
            None => return false,
        }
    };
    !shape.starts_with('<')
        && !prog.contains('/')
        && !shape.split(' ').any(|w| w == PATH || w.ends_with(PATH))
}

fn assignment(w: &str) -> Option<(&str, &str)> {
    let (name, value) = w.split_once('=')?;
    (!name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some((name, value))
}

/// A program as a shape keeps it: an installed one by its name (lowercased, without an
/// executable suffix), a file by its path with `/` separators.
fn program(w: &str) -> String {
    if w.contains(['/', '\\']) {
        let p = w.replace('\\', "/");
        return p.strip_prefix("./").map(str::to_owned).unwrap_or(p);
    }
    let base = w.to_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(b) = base.strip_suffix(ext) {
            return b.to_owned();
        }
    }
    base
}

/// A word that reads as a subcommand: a short identifier, not a path.
fn subcommand(w: &str) -> bool {
    w.len() <= 32
        && w.starts_with(|c: char| c.is_ascii_alphabetic())
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
}

/// A flag: kept, with a value after `=` (or a path glued to a short flag) abstracted.
fn flag(w: &str, scope: &Scope, root: &Path) -> String {
    if let Some((name, value)) = w.split_once('=') {
        return format!("{name}={}", class(value, scope, root));
    }
    // `-otarget/a`, `-I./inc`: a one-letter flag with a path glued on.
    if !w.starts_with("--")
        && let (Some(head), Some(rest)) = (w.get(..2), w.get(2..))
        && !rest.is_empty()
        && pathlike(rest)
    {
        return format!("{head}{}", class(rest, scope, root));
    }
    w.to_owned()
}

/// Whether a word looks like a path: a separator, a leading `.` or `~`, a drive, or a file
/// name with an extension (`a.rs`; `1.2.3` is a value).
fn pathlike(w: &str) -> bool {
    let b = w.as_bytes();
    if w.contains(['/', '\\'])
        || w.starts_with(['.', '~'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
    {
        return true;
    }
    match w.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=6).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

/// A free word as a shape keeps it: a path by where it lies, anything else as [`VALUE`].
fn class(w: &str, scope: &Scope, root: &Path) -> String {
    if !pathlike(w) {
        return VALUE.to_owned();
    }
    let p = w.replace('\\', "/");
    let b = p.as_bytes();
    let absolute =
        p.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':');
    let rel = if absolute {
        let base = super::contain::strip_verbatim(root.to_path_buf())
            .display()
            .to_string()
            .replace('\\', "/");
        let base = base.trim_end_matches('/');
        let fold = scope.fold_case() || cfg!(windows);
        let head = p.get(..base.len());
        let same = head.is_some_and(|h| {
            if fold {
                h.eq_ignore_ascii_case(base)
            } else {
                h == base
            }
        });
        match p.get(base.len()..) {
            Some(rest) if same && !base.is_empty() && rest.starts_with('/') => {
                rest.trim_start_matches('/').to_owned()
            }
            _ => return PATH.to_owned(),
        }
    } else if p.starts_with('~') {
        return PATH.to_owned();
    } else {
        p
    };
    let Ok(rp) = to_repo_path(&rel) else {
        return PATH.to_owned();
    };
    let r = rp.as_str();
    if tiers::is_scratch(r) || tiers::is_scratch(&format!("{r}/x")) {
        return SCRATCH.to_owned();
    }
    // A directory counts when what it holds is in scope (`src` under `src/**`).
    let inside = scope.matches(&rp)
        || to_repo_path(&format!("{r}/thrust-gate-probe")).is_ok_and(|c| scope.matches(&c));
    if inside {
        IN_SCOPE.to_owned()
    } else {
        PATH.to_owned()
    }
}

/// An active rule of a repo, as T1 reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: i64,
    pub shape: String,
    /// `allow` or `deny`.
    pub verdict: String,
    /// A person set it ([`is_pinned`]); else it was learned from contained runs.
    pub pinned: bool,
}

/// Whether a rule's `source` says a person pinned it: only [`observe`] writes rules today
/// (`auto`), so a pinned rule is one made by hand with a source naming it. The board report
/// reads the same word.
pub fn is_pinned(source: &str) -> bool {
    source.to_ascii_lowercase().contains("pin")
}

/// The active (not revoked) rules of `repo`: one read on the `(repo_key, shape)` index.
pub fn active(c: &Connection, repo: &str) -> rusqlite::Result<Vec<Rule>> {
    let mut st = c.prepare_cached(
        "SELECT id, shape, verdict, source FROM gate_rules
          WHERE repo_key = ?1 AND revoked_at IS NULL",
    )?;
    st.query_map([repo], |r| {
        Ok(Rule {
            id: r.get(0)?,
            shape: r.get(1)?,
            verdict: r.get(2)?,
            pinned: is_pinned(&r.get::<_, String>(3)?),
        })
    })?
    .collect()
}

/// A rule [`observe`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub id: i64,
    pub shape: String,
    pub verdict: &'static str,
    pub clean: i64,
    pub tasks: i64,
    pub strikes: i64,
}

impl Made {
    /// One line for the refusal record and the hook log.
    pub fn line(&self) -> String {
        match self.verdict {
            "allow" => format!(
                "learned rule {}: allow (promoted after {} clean contained runs across {} tasks, no strike)",
                self.id, self.clean, self.tasks
            ),
            _ => format!(
                "learned rule {}: deny (pinned after {} strikes: contained runs that wrote outside the writeScope)",
                self.id, self.strikes
            ),
        }
    }
}

/// After a T2 run of `shape` in `repo` was recorded: promotes the shape to `allow` or pins it
/// to `deny` when its runs say so (see the module docs), inside the caller's transaction.
/// `None` when nothing changed: the shape already has a rule (active or revoked), or the runs
/// do not settle it yet.
pub fn observe(
    c: &Connection,
    repo: &str,
    shape: &str,
    at: &str,
) -> rusqlite::Result<Option<Made>> {
    if shape.starts_with('<') {
        return Ok(None);
    }
    let ruled: Option<i64> = c
        .query_row(
            "SELECT id FROM gate_rules WHERE repo_key = ?1 AND shape = ?2",
            [repo, shape],
            |r| r.get(0),
        )
        .optional()?;
    if ruled.is_some() {
        return Ok(None);
    }
    let (clean, strikes, tasks, sessions, first, last): (i64, i64, i64, i64, String, String) = c
        .query_row(
            "SELECT COALESCE(SUM(outcome = 'clean'), 0), COALESCE(SUM(outcome = 'strike'), 0),
                    COUNT(DISTINCT CASE WHEN outcome = 'clean' THEN task_id END),
                    COUNT(DISTINCT session_id), COALESCE(MIN(at), ''), COALESCE(MAX(at), '')
               FROM gate_runs WHERE repo_key = ?1 AND shape = ?2 AND tier = 'T2'",
            [repo, shape],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;
    let verdict = if strikes >= PIN_STRIKES {
        "deny"
    } else if strikes == 0 && clean >= MIN_CLEAN && tasks >= MIN_TASKS && promotable(shape) {
        "allow"
    } else {
        return Ok(None);
    };
    let run_ids: Vec<i64> = {
        let mut st = c.prepare(
            "SELECT id FROM gate_runs WHERE repo_key = ?1 AND shape = ?2 AND tier = 'T2'
              ORDER BY id DESC LIMIT 20",
        )?;
        st.query_map([repo, shape], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let task_ids: Vec<String> = {
        let mut st = c.prepare(
            "SELECT DISTINCT task_id FROM gate_runs WHERE repo_key = ?1 AND shape = ?2
               AND tier = 'T2' ORDER BY task_id LIMIT 20",
        )?;
        st.query_map([repo, shape], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let provenance = json!({
        "by": "auto",
        "why": if verdict == "allow" {
            format!("{clean} clean T2 runs across {tasks} tasks, 0 strikes (needs {MIN_CLEAN} across {MIN_TASKS})")
        } else {
            format!("{strikes} strikes (pins at {PIN_STRIKES})")
        },
        "runs": run_ids,
        "tasks": task_ids,
        "sessions": sessions,
        "firstAt": first,
        "lastAt": last,
    });
    c.execute(
        "INSERT INTO gate_rules (repo_key, shape, verdict, source, clean_runs, tasks, strikes,
                                 provenance_json, created_at)
         VALUES (?1, ?2, ?3, 'auto', ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            repo,
            shape,
            verdict,
            clean,
            tasks,
            strikes,
            provenance.to_string(),
            at
        ],
    )?;
    Ok(Some(Made {
        id: c.last_insert_rowid(),
        shape: shape.to_owned(),
        verdict,
        clean,
        tasks,
        strikes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(cmd: &str) -> String {
        let scope = Scope::parse(&["src/**", "crates/x/**"], false).unwrap();
        let argv: Vec<String> = cmd.split(' ').map(str::to_owned).collect();
        shape(&argv, &scope, Path::new("/repo")).unwrap()
    }

    #[test]
    fn shapes_keep_program_subcommand_and_flags() {
        assert_eq!(
            sh("cargo test -p thrust-board --test gate"),
            "cargo test -p <v> --test <v>"
        );
        assert_eq!(
            sh("cargo.exe fmt --all -- --check"),
            "cargo fmt --all -- <v>"
        );
        assert_eq!(sh("rustfmt src/a.rs src/b/c.rs"), "rustfmt <in-scope>");
        assert_eq!(sh("rustfmt /repo/src/a.rs"), "rustfmt <in-scope>");
        assert_eq!(sh("rustfmt README.md"), "rustfmt <path>");
        assert_eq!(sh("rustfmt ../other/a.rs"), "rustfmt <path>");
        assert_eq!(sh("rustfmt /elsewhere/src/a.rs"), "rustfmt <path>");
        assert_eq!(sh("make build target/out.o"), "make build <scratch>");
        assert_eq!(
            sh("gen --out=src/x.txt -otarget/a"),
            "gen --out=<in-scope> -o<scratch>"
        );
        assert_eq!(sh("RUST_LOG=debug cargo run"), "RUST_LOG=<v> cargo run");
        assert_eq!(sh("./tools/gen.sh src/a"), "tools/gen.sh <in-scope>");
        assert_eq!(sh("tool 1.2.3"), "tool <v>");
    }

    #[test]
    fn promotable_needs_no_outside_path_and_an_installed_program() {
        assert!(promotable("cargo test -p <v>"));
        assert!(promotable("rustfmt <in-scope>"));
        assert!(promotable("RUST_LOG=<v> cargo run"));
        assert!(!promotable("rustfmt <path>"));
        assert!(!promotable("gen --out=<path>"));
        assert!(!promotable("tools/gen.sh <in-scope>"));
        assert!(!promotable("<programs> cargo | grep"));
    }

    #[test]
    fn whole_command_shape_names_redirects() {
        let scope = Scope::parse(&["src/**"], false).unwrap();
        let root = Path::new("/repo");
        let s = |c: &str| shape_of_command(c, Dialect::Bash, &scope, root);
        assert_eq!(
            s("gen src/a > target/log").unwrap(),
            "gen <in-scope> > <scratch>"
        );
        assert!(s("cargo test && rm -rf x").is_err());
    }
}

//! `thrust doctor`: is this machine ready. It reports the binary version, git, the `claude` CLI
//! and its version (never its login), billing variables by name only, the board DB, which
//! board plugins Claude Code has enabled, mod support and Windows long paths.
//!
//! Exit 1 on an error (git missing or too old, a DB this binary cannot use); warnings exit 0.
//! The DB is opened read-only and never created or migrated.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use thrust_store::SCHEMA_VERSION;
use thrust_store::rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};

use super::{Emit, Out};
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// `git worktree` and `rebase` behaviour the merge queue relies on (plan: git >= 2.31).
const GIT_MIN: (u64, u64, u64) = (2, 31, 0);
/// The Claude Code release the `thrust-board-ui` mod was built and validated against (its
/// types are "Written by Claude Code 2.1.346", Task 16).
const MODS_MIN: (u64, u64, u64) = (2, 1, 346);
/// The Node plugin's id in `enabledPlugins`.
const NODE_PLUGIN: &str = "thrust-board@thrust-local";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub ok: bool,
    pub version: &'static str,
    pub git: Tool,
    pub claude: Tool,
    pub mods: Mods,
    /// Names only, never values.
    pub billing_env: Vec<&'static str>,
    pub db: Db,
    pub plugins: Plugins,
    pub long_paths: LongPaths,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<String>,
    pub ok: bool,
}

#[derive(Debug, Serialize)]
pub struct Mods {
    pub supported: bool,
    pub min: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Db {
    pub path: String,
    pub exists: bool,
    pub version: Option<i64>,
    pub binary_version: i64,
    /// Another connection holds the write lock right now.
    pub write_locked: Option<bool>,
    /// Merge items in `running`, with their runner's pid: the queue's lock holders.
    pub runners: Vec<Runner>,
    /// `merge.lock` next to the DB: held while a `thrust merge run` drains the queue.
    pub merge_lock: MergeLockInfo,
}

#[derive(Debug, Serialize)]
pub struct MergeLockInfo {
    pub path: String,
    pub held: bool,
    pub holder: Option<crate::service::merge::lock::Holder>,
}

#[derive(Debug, Serialize)]
pub struct Runner {
    pub item: String,
    pub pid: Option<i64>,
    pub alive: bool,
}

#[derive(Debug, Serialize)]
pub struct Plugins {
    /// The settings files read, in precedence order.
    pub settings: Vec<String>,
    /// The Node `thrust-board@thrust-local` plugin.
    pub node: bool,
    /// This repo's `thrust-board` plugin.
    pub rust: bool,
    /// The `thrust-board-ui` mod.
    pub ui: bool,
}

#[derive(Debug, Serialize)]
pub struct LongPaths {
    /// `LongPathsEnabled` on Windows; `null` elsewhere or when it cannot be read.
    pub enabled: Option<bool>,
}

pub(super) fn cmd(e: &Emit, cwd: &Path, db: &Path) -> Out {
    let r = diagnose(cwd, db);
    let code = i32::from(!r.ok);
    e.with(&r, || r.text(), code)
}

pub fn diagnose(cwd: &Path, db: &Path) -> Report {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    let git = probe_git(cwd);
    if !git.found {
        errors.push("git not found on PATH".to_owned());
    } else if !git.ok {
        errors.push(format!(
            "git {} is older than {}; upgrade git",
            git.version.as_deref().unwrap_or("(unknown)"),
            show(GIT_MIN)
        ));
    }

    let claude = probe_claude(cwd);
    if !claude.found {
        warnings.push(
            "claude CLI not found (set THRUST_CLAUDE_BIN or put it on PATH); hooks need Claude Code"
                .to_owned(),
        );
    }
    let mods = Mods {
        supported: claude
            .version
            .as_deref()
            .and_then(parse_version)
            .is_some_and(|v| v >= MODS_MIN),
        min: show(MODS_MIN),
    };
    if claude.found && !mods.supported {
        warnings.push(format!(
            "Claude Code older than {} cannot run the thrust-board-ui mod; /board falls back to the prompt hook",
            mods.min
        ));
    }

    let billing_env: Vec<&'static str> = crate::proc::billing_env_vars()
        .iter()
        .copied()
        .filter(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
        .collect();
    if !billing_env.is_empty() {
        warnings.push(format!(
            "billing variables set: {} (thrust strips them from every agent it spawns)",
            billing_env.join(", ")
        ));
    }

    let db = probe_db(db, &mut errors, &mut warnings);

    let plugins = probe_plugins(cwd, &mut warnings);
    if plugins.node && plugins.rust {
        warnings.push(format!(
            "both the Node plugin ({NODE_PLUGIN}) and this thrust-board plugin are enabled; their hooks run twice. Remove the Node one: claude plugin uninstall {NODE_PLUGIN}"
        ));
    } else if plugins.node && db.version.is_some_and(|v| v > 3) {
        warnings.push(format!(
            "the Node plugin ({NODE_PLUGIN}) is enabled but the board DB is v{} and it refuses it; install this plugin and run: claude plugin uninstall {NODE_PLUGIN}",
            db.version.unwrap_or_default()
        ));
    }

    let long_paths = probe_long_paths(cwd);
    if long_paths.enabled == Some(false) {
        warnings.push(
            "Windows long paths are off; deep worktree paths can fail (set LongPathsEnabled=1)"
                .to_owned(),
        );
    }

    Report {
        ok: errors.is_empty(),
        version: env!("CARGO_PKG_VERSION"),
        git,
        claude,
        mods,
        billing_env,
        db,
        plugins,
        long_paths,
        errors,
        warnings,
    }
}

impl Report {
    fn text(&self) -> String {
        let tool = |t: &Tool| match (&t.version, t.found) {
            (Some(v), _) => v.clone(),
            (None, true) => "found, version unknown".to_owned(),
            (None, false) => "not found".to_owned(),
        };
        let yes = |b: bool| if b { "yes" } else { "no" };
        let mut lines = vec![
            format!("thrust {}", self.version),
            format!("git: {} (needs >= {})", tool(&self.git), show(GIT_MIN)),
            format!("claude: {}", tool(&self.claude)),
            format!(
                "mods: {} (needs Claude Code >= {})",
                if self.mods.supported {
                    "supported"
                } else {
                    "not supported"
                },
                self.mods.min
            ),
            format!(
                "billing env: {}",
                if self.billing_env.is_empty() {
                    "none".to_owned()
                } else {
                    self.billing_env.join(", ")
                }
            ),
            format!(
                "db: {} ({})",
                self.db.path,
                match (self.db.exists, self.db.version) {
                    (false, _) => "not created yet".to_owned(),
                    (true, Some(v)) => format!("schema v{v}, binary v{}", self.db.binary_version),
                    (true, None) => "unreadable".to_owned(),
                }
            ),
        ];
        if self.db.write_locked == Some(true) {
            lines.push("db lock: another process holds the write lock".to_owned());
        }
        if self.db.merge_lock.held {
            lines.push(format!(
                "merge run: in progress ({}), lock {}",
                self.db.merge_lock.holder.as_ref().map_or_else(
                    || "holder unknown".to_owned(),
                    |h| format!("pid {} since {}", h.pid, h.started_at)
                ),
                self.db.merge_lock.path
            ));
        }
        for r in &self.db.runners {
            lines.push(format!(
                "merge runner: item {} pid {} ({})",
                super::output::clean(&r.item, 80),
                r.pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "none".into()),
                if r.alive { "alive" } else { "dead" }
            ));
        }
        lines.push(format!(
            "plugins: node {NODE_PLUGIN} {}, thrust-board {}, thrust-board-ui {}",
            yes(self.plugins.node),
            yes(self.plugins.rust),
            yes(self.plugins.ui)
        ));
        if let Some(on) = self.long_paths.enabled {
            lines.push(format!("windows long paths: {}", yes(on)));
        }
        for e in &self.errors {
            lines.push(format!("error: {e}"));
        }
        for w in &self.warnings {
            lines.push(format!("warning: {w}"));
        }
        lines.join("\n")
    }
}

fn show(v: (u64, u64, u64)) -> String {
    if v.2 == 0 {
        format!("{}.{}", v.0, v.1)
    } else {
        format!("{}.{}.{}", v.0, v.1, v.2)
    }
}

/// The first `major.minor[.patch]` in `s` (`git version 2.47.1.windows.2`,
/// `2.1.346 (Claude Code)`).
pub fn parse_version(s: &str) -> Option<(u64, u64, u64)> {
    for word in s.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        let mut parts = word.split('.').filter(|p| !p.is_empty());
        let (Some(a), Some(b)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a.parse(), b.parse()) else {
            continue;
        };
        let c = parts.next().and_then(|c| c.parse().ok()).unwrap_or(0);
        return Some((a, b, c));
    }
    None
}

/// Runs `argv` with no shell, the billing variables stripped, and a short timeout.
fn probe(cwd: &Path, argv: Vec<OsString>) -> Option<String> {
    let r = run_bounded(RunSpec {
        argv,
        cwd: cwd.to_path_buf(),
        env: EnvPolicy::StripBilling,
        stdin: None,
        timeout: PROBE_TIMEOUT,
        output_cap: 4096,
    });
    (r.exit == 0).then_some(r.output_tail)
}

fn probe_git(cwd: &Path) -> Tool {
    let out = probe(cwd, vec!["git".into(), "--version".into()]);
    let version = out.as_deref().and_then(parse_version);
    Tool {
        found: out.is_some(),
        path: None,
        version: version.map(show_full),
        min: Some(show(GIT_MIN)),
        ok: version.is_some_and(|v| v >= GIT_MIN),
    }
}

fn show_full(v: (u64, u64, u64)) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// `THRUST_CLAUDE_BIN` when set, else `claude` on PATH. Only `--version` is run: nothing here
/// reads, prints or checks the CLI's login.
fn probe_claude(cwd: &Path) -> Tool {
    let path: Option<PathBuf> =
        match std::env::var_os("THRUST_CLAUDE_BIN").filter(|v| !v.is_empty()) {
            Some(p) => Some(PathBuf::from(p)).filter(|p| p.is_file()),
            None => {
                crate::proc::resolve_binary("claude", &std::env::var_os("PATH").unwrap_or_default())
            }
        };
    let Some(path) = path else {
        return Tool {
            found: false,
            path: None,
            version: None,
            min: None,
            ok: false,
        };
    };
    let out = probe(cwd, vec![path.clone().into(), "--version".into()]);
    let version = out.as_deref().and_then(parse_version).map(show_full);
    Tool {
        found: true,
        path: Some(path.display().to_string()),
        ok: version.is_some(),
        version,
        min: None,
    }
}

fn probe_db(path: &Path, errors: &mut Vec<String>, warnings: &mut Vec<String>) -> Db {
    let mut db = Db {
        path: path.display().to_string(),
        exists: path.is_file(),
        version: None,
        binary_version: SCHEMA_VERSION,
        write_locked: None,
        runners: Vec::new(),
        merge_lock: {
            use crate::service::merge::lock;
            let held = lock::is_held(path).unwrap_or(false);
            MergeLockInfo {
                path: lock::lock_path(path).display().to_string(),
                held,
                holder: held.then(|| lock::read_holder(path)).flatten(),
            }
        },
    };
    if !db.exists {
        return db;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = match Connection::open_with_flags(path, flags) {
        Ok(c) => c,
        Err(e) => {
            errors.push(format!("cannot open the board DB: {e}"));
            return db;
        }
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let version: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten();
    db.version = version.and_then(|v| v.parse().ok());
    match db.version {
        None => errors.push("the board DB has no schema version; run thrust db check".to_owned()),
        Some(v) if v > SCHEMA_VERSION => errors.push(format!(
            "the board DB is v{v}, newer than this binary (v{SCHEMA_VERSION}); upgrade thrust"
        )),
        Some(v) if v < SCHEMA_VERSION => warnings.push(format!(
            "the board DB is v{v}; the next thrust command that writes migrates it to v{SCHEMA_VERSION}"
        )),
        Some(_) => {}
    }
    db.write_locked = write_locked(path);
    let has_items: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'merge_items')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if has_items {
        let rows = conn
            .prepare("SELECT id, runner_pid FROM merge_items WHERE state = 'running' ORDER BY id")
            .and_then(|mut st| {
                st.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()
            })
            .unwrap_or_default();
        db.runners = rows
            .into_iter()
            .map(|(item, pid)| Runner {
                alive: pid
                    .and_then(|p| u32::try_from(p).ok())
                    .is_some_and(crate::proc::pid_alive),
                item,
                pid,
            })
            .collect();
        if db.runners.iter().any(|r| !r.alive) {
            warnings.push(
                "a merge item is running with no live runner; thrust db check lists it".to_owned(),
            );
        }
    }
    db
}

/// Whether another connection holds the write lock: `BEGIN IMMEDIATE` with no wait, then
/// rolled back, so nothing is written. The connection is READ_WRITE (a lock needs it) but
/// without CREATE, and no store is opened, so the file is never created or migrated. `None`
/// when the probe cannot run, e.g. on a read-only filesystem or a file we may not write.
fn write_locked(path: &Path) -> Option<bool> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).ok()?;
    conn.busy_timeout(Duration::ZERO).ok()?;
    match conn.execute_batch("BEGIN IMMEDIATE") {
        Ok(()) => {
            let _ = conn.execute_batch("ROLLBACK");
            Some(false)
        }
        Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Some(true),
        Err(_) => None,
    }
}

/// Claude Code's config dir: `THRUST_CLAUDE_HOME` (tests), else `CLAUDE_CONFIG_DIR`, else
/// `~/.claude`.
fn claude_home() -> PathBuf {
    for k in ["THRUST_CLAUDE_HOME", "CLAUDE_CONFIG_DIR"] {
        if let Some(v) = std::env::var_os(k).filter(|v| !v.is_empty()) {
            return PathBuf::from(v);
        }
    }
    super::home_dir().join(".claude")
}

/// `enabledPlugins` from the user, project and local settings, later files winning.
fn probe_plugins(cwd: &Path, warnings: &mut Vec<String>) -> Plugins {
    let files = [
        claude_home().join("settings.json"),
        cwd.join(".claude").join("settings.json"),
        cwd.join(".claude").join("settings.local.json"),
    ];
    let mut enabled: Vec<(String, bool)> = Vec::new();
    let mut read = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        read.push(f.display().to_string());
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            warnings.push(format!("cannot parse {}", f.display()));
            continue;
        };
        let Some(map) = v.get("enabledPlugins").and_then(Value::as_object) else {
            continue;
        };
        for (k, on) in map {
            enabled.retain(|(e, _)| e != k);
            enabled.push((k.clone(), on.as_bool().unwrap_or(false)));
        }
    }
    let on = |pred: &dyn Fn(&str) -> bool| enabled.iter().any(|(k, v)| *v && pred(k));
    Plugins {
        settings: read,
        node: on(&|k| k == NODE_PLUGIN),
        rust: on(&|k| k.starts_with("thrust-board@") && k != NODE_PLUGIN),
        ui: on(&|k| k.starts_with("thrust-board-ui@")),
    }
}

#[cfg(windows)]
fn probe_long_paths(cwd: &Path) -> LongPaths {
    let out = probe(
        cwd,
        [
            "reg",
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\FileSystem",
            "/v",
            "LongPathsEnabled",
        ]
        .iter()
        .map(OsString::from)
        .collect(),
    );
    let enabled = out.and_then(|o| {
        o.lines()
            .find(|l| l.contains("LongPathsEnabled"))
            .and_then(|l| l.split_whitespace().last())
            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
            .map(|v| v == 1)
    });
    LongPaths { enabled }
}

#[cfg(not(windows))]
fn probe_long_paths(_cwd: &Path) -> LongPaths {
    LongPaths { enabled: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_from_tool_output() {
        assert_eq!(
            parse_version("git version 2.47.1.windows.2\n"),
            Some((2, 47, 1))
        );
        assert_eq!(parse_version("git version 2.31\n"), Some((2, 31, 0)));
        assert_eq!(parse_version("2.1.346 (Claude Code)"), Some((2, 1, 346)));
        assert_eq!(parse_version("no digits"), None);
        assert!(parse_version("2.1.345").unwrap() < MODS_MIN);
        assert!(parse_version("2.2.0").unwrap() >= MODS_MIN);
        assert!(parse_version("2.30.9").unwrap() < GIT_MIN);
    }
}

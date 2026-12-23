//! `thrust doctor`: is this machine ready. It reports the binary version, git, the `claude` CLI
//! and Codex CLI, including subscription status only, billing variables by name only, the board DB, which
//! board plugins Claude Code has enabled, mod support and Windows long paths.
//!
//! It reports the free disk on the build volume and warns under `THRUST_MIN_FREE_DISK_GB`
//! (default 10 GiB): the runner starts no session or merge gate there, and a full disk fails
//! links and leaves hung compilers behind.
//!
//! When `CARGO_TARGET_DIR` is set it reads the uplifted dep-info files (`<target>/debug/*.d`,
//! `<target>/release/*.d`: cargo writes the absolute source paths there) and warns when they point
//! into another checkout of the same repo. Cargo hashes workspace path packages relative to the
//! workspace, so two checkouts building into one target dir swap artifacts and a build sees the
//! other tree's modules. Best-effort: a dir nothing was built into yet raises nothing.
//!
//! On Windows it also says whether `.thrust/worktrees`, the cargo target dir and `CARGO_HOME`
//! sit on a Dev Drive and whether Defender's performance mode is on. Those are recommendations
//! only (`recommendations`): they never fail the doctor. A volume `fsutil devdrv query` will not
//! answer for without admin rights is reported as unknown, or as not a Dev Drive when it is not
//! ReFS (every Dev Drive is).
//!
//! Exit 1 on an error (git missing or too old, a DB this binary cannot use); warnings exit 0.
//! The DB is opened read-only and never created or migrated.

use std::collections::HashMap;
#[cfg(windows)]
use std::ffi::OsString;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use thrust_git::RepoId;
use thrust_store::SCHEMA_VERSION;
use thrust_store::rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};

use super::{Emit, Out};
use crate::service::settings::{Effective, RepoSettings, autonomy_name};
use crate::service::setup::{claude_bin, probe};
use crate::service::{grant, looprun, unblock};

/// `git worktree` and `rebase` behaviour the merge queue relies on (plan: git >= 2.31).
const GIT_MIN: (u64, u64, u64) = (2, 31, 0);
/// The Claude Code release the `thrust-board-ui` mod was built and validated against (its
/// types are "Written by Claude Code 2.1.346", Task 16).
const MODS_MIN: (u64, u64, u64) = (2, 1, 346);
/// The Node plugin's id in `enabledPlugins`.
const NODE_PLUGIN: &str = "thrust-board@thrust-local";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub ok: bool,
    pub version: &'static str,
    pub git: Tool,
    pub claude: Tool,
    pub codex: Tool,
    pub claude_connected: bool,
    pub codex_connected: bool,
    pub mods: Mods,
    /// Names only, never values.
    pub billing_env: Vec<&'static str>,
    pub db: Db,
    pub plugins: Plugins,
    pub long_paths: LongPaths,
    pub dev_drive: DevDrive,
    pub disk: Disk,
    pub target_dir: TargetDir,
    /// What this repo's settings come to here, and where each value comes from.
    pub settings: Vec<Effective>,
    /// Performance advice; never an error or a warning.
    pub recommendations: Vec<String>,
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

/// Free disk on the volume builds write to (`CARGO_TARGET_DIR`, else the checkout).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub path: String,
    /// `null` when the volume cannot be read.
    pub free_bytes: Option<u64>,
    /// The threshold: `THRUST_MIN_FREE_DISK_GB`, default 10 GiB; `0` turns it off.
    pub min_bytes: u64,
    /// Free space is known and under the threshold.
    pub low: bool,
}

/// `CARGO_TARGET_DIR` and the other checkouts of this repo whose builds it holds.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetDir {
    /// `CARGO_TARGET_DIR` as set; `null` when it is not.
    pub path: Option<String>,
    /// Other checkouts of this repo that dep-info files in the dir point into.
    pub shared_with: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevDrive {
    /// Dev Drives are enabled on this machine; `null` off Windows or when unknown.
    pub enabled: Option<bool>,
    /// Defender's performance mode (asynchronous scans on Dev Drives); `null` when unknown.
    pub defender_performance_mode: Option<bool>,
    pub paths: Vec<DevDrivePath>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevDrivePath {
    /// `worktrees`, `target` or `cargoHome`.
    pub what: &'static str,
    pub path: String,
    /// The volume's file system (`NTFS`, `ReFS`).
    pub filesystem: Option<String>,
    /// `null` when it cannot be told without admin rights.
    pub dev_drive: Option<bool>,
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
            "claude CLI not found (set THRUST_CLAUDE_BIN or put it on PATH); Claude workers are unavailable"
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

    let dev_drive = probe_dev_drive(cwd);
    let recommendations = dev_drive_advice(&dev_drive);

    let disk = probe_disk(cwd);
    if disk.low {
        warnings.push(format!(
            "low disk: {} free on the volume of {}, under the {} threshold ({}); the runner starts no session or merge gate until space is back, and a full disk fails links (LNK1180, LNK1318)",
            disk.free_bytes.map_or_else(String::new, crate::proc::disk_human),
            disk.path,
            crate::proc::disk_human(disk.min_bytes),
            crate::proc::MIN_FREE_DISK_ENV
        ));
    }

    let settings = probe_settings(cwd, &mut warnings);
    let target_dir = probe_target_dir(cwd);
    if !target_dir.shared_with.is_empty() {
        warnings.push(format!(
            "CARGO_TARGET_DIR ({}) holds builds of another checkout of this repo ({}); cargo can reuse artifacts built from the wrong tree and swap modules between checkouts. Give each checkout its own target dir",
            super::output::clean(target_dir.path.as_deref().unwrap_or_default(), 200),
            target_dir
                .shared_with
                .iter()
                .map(|p| super::output::clean(p, 200))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Report {
        ok: errors.is_empty(),
        version: env!("CARGO_PKG_VERSION"),
        git,
        claude,
        codex: probe_cli(cwd, crate::runner::providers::codex_bin()),
        claude_connected: crate::runner::providers::connected(
            thrust_core::executor::Executor::Claude,
            cwd,
        ),
        codex_connected: crate::runner::providers::connected(
            thrust_core::executor::Executor::Codex,
            cwd,
        ),
        mods,
        billing_env,
        db,
        plugins,
        long_paths,
        dev_drive,
        disk,
        target_dir,
        settings,
        recommendations,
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
            format!("codex: {}", tool(&self.codex)),
            format!(
                "Subscription login detected: claude={} codex={}",
                self.claude_connected, self.codex_connected
            ),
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
        let tri = |b: Option<bool>| match b {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        };
        if self.dev_drive.enabled.is_some() || !self.dev_drive.paths.is_empty() {
            lines.push(format!(
                "dev drive: enabled {}, defender performance mode {}",
                tri(self.dev_drive.enabled),
                tri(self.dev_drive.defender_performance_mode)
            ));
            for p in &self.dev_drive.paths {
                lines.push(format!(
                    "  {} {}: {} ({})",
                    p.what,
                    super::output::clean(&p.path, 200),
                    match p.dev_drive {
                        Some(true) => "on a Dev Drive",
                        Some(false) => "not on a Dev Drive",
                        None => "Dev Drive unknown (fsutil devdrv query needs admin)",
                    },
                    p.filesystem.as_deref().unwrap_or("file system unknown")
                ));
            }
        }
        for s in &self.settings {
            lines.push(format!("setting {}: {} ({})", s.name, s.value, s.source));
        }
        lines.push(match self.disk.free_bytes {
            Some(free) => format!(
                "disk: {} free on the volume of {} (holds the runner under {})",
                crate::proc::disk_human(free),
                super::output::clean(&self.disk.path, 200),
                crate::proc::disk_human(self.disk.min_bytes)
            ),
            None => format!(
                "disk: free space unknown for {}",
                super::output::clean(&self.disk.path, 200)
            ),
        });
        if let Some(p) = &self.target_dir.path {
            lines.push(format!(
                "cargo target dir: {}{}",
                super::output::clean(p, 200),
                if self.target_dir.shared_with.is_empty() {
                    ""
                } else {
                    " (shared with another checkout)"
                }
            ));
        }
        for r in &self.recommendations {
            lines.push(format!("recommend: {r}"));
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
    probe_cli(cwd, claude_bin())
}

fn probe_cli(cwd: &Path, path: Option<PathBuf>) -> Tool {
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

/// The effective settings of the repo at `cwd` (the built-in values outside one); a file or a
/// value thrust cannot use is a warning, as `board create` and `thrust run` refuse it.
fn probe_settings(cwd: &Path, warnings: &mut Vec<String>) -> Vec<Effective> {
    let settings = RepoSettings::of_repo(cwd).unwrap_or_else(|e| {
        warnings.push(e);
        RepoSettings::default()
    });
    let (mut rows, problems) = settings.effective(|k| std::env::var(k).ok());
    warnings.extend(problems);
    if let Ok(Some(repo)) = thrust_git::repo_key(cwd) {
        rows.extend(probe_loop(&repo, warnings));
    }
    rows
}

/// What `thrust loop` may do here, from the grant only a person can write.
fn probe_loop(repo: &RepoId, warnings: &mut Vec<String>) -> Vec<Effective> {
    let root = unblock::main_worktree(&repo.key).unwrap_or_else(|| repo.toplevel.clone());
    let dir = grant::default_dir();
    let g = grant::load(&dir, &repo.key).unwrap_or_else(|e| {
        warnings.push(e);
        None
    });
    let from = if g.is_some() {
        dir.join(grant::GRANT_FILE).display().to_string()
    } else {
        "default".to_owned()
    };
    let (mode, missing) = looprun::mode(&root, g.as_ref());
    let l = g.map(|g| g.limits).unwrap_or_default();
    let show = |v: Option<String>| v.unwrap_or_else(|| "not set".to_owned());
    if !missing.is_empty() {
        warnings.push(format!(
            "the loop's grant is incomplete ({}), so it only files proposals",
            missing.join(", ")
        ));
    }
    [
        ("loop.mode", autonomy_name(mode).to_owned()),
        (
            "loop.tokensPerDay",
            show(l.tokens_per_day.map(|v| v.to_string())),
        ),
        (
            "loop.gpuHoursPerWeek",
            show(l.gpu_hours_per_week.map(|v| v.to_string())),
        ),
        ("loop.studyJobs", show(l.study_jobs.map(|v| v.to_string()))),
        (
            "loop.boardsPerDay",
            show(l.boards_per_day.map(|v| v.to_string())),
        ),
        (
            "loop.maxFailures",
            show(l.max_failures.map(|v| v.to_string())),
        ),
    ]
    .into_iter()
    .map(|(name, value)| Effective {
        name: name.to_owned(),
        value,
        source: from.clone(),
    })
    .collect()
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

/// `fsutil devdrv query` (no volume, no admin needed): (Dev Drives enabled, the antivirus
/// filter attached to them).
pub fn parse_devdrv_global(out: &str) -> (Option<bool>, Option<bool>) {
    let l = out.to_ascii_lowercase();
    let enabled = if l.contains("developer volumes are enabled") {
        Some(true)
    } else if l.contains("developer volumes are disabled") || l.contains("not enabled") {
        Some(false)
    } else {
        None
    };
    let filter = if l.contains("not protected by antivirus") {
        Some(false)
    } else if l.contains("protected by antivirus") {
        Some(true)
    } else {
        None
    };
    (enabled, filter)
}

/// `fsutil devdrv query X:`: whether the volume is a Dev Drive.
pub fn parse_devdrv_volume(out: &str) -> Option<bool> {
    let l = out.to_ascii_lowercase();
    if l.contains("not a developer volume") || l.contains("not a dev drive") {
        Some(false)
    } else if l.contains("developer volume") || l.contains("dev drive") {
        Some(true)
    } else {
        None
    }
}

/// `(Get-MpPreference).PerformanceModeStatus`: 0 (or `Enabled`) is on, 1 (`Disabled`) off.
pub fn parse_performance_mode(out: &str) -> Option<bool> {
    match out.trim().to_ascii_lowercase().as_str() {
        "0" | "enabled" => Some(true),
        "1" | "disabled" => Some(false),
        _ => None,
    }
}

fn dev_drive_advice(d: &DevDrive) -> Vec<String> {
    let mut out = Vec::new();
    let off: Vec<&str> = d
        .paths
        .iter()
        .filter(|p| p.dev_drive == Some(false))
        .map(|p| p.what)
        .collect();
    if !off.is_empty() {
        out.push(format!(
            "put {} on a Dev Drive (ReFS, Defender in performance mode): builds and worktree checkouts run faster; see docs/operations.md",
            off.join(", ")
        ));
    }
    if d.enabled == Some(true) && d.defender_performance_mode == Some(false) {
        out.push(
            "turn on Defender performance mode for Dev Drives (Set-MpPreference -PerformanceModeStatus Enabled, as admin)"
                .to_owned(),
        );
    }
    out
}

/// The nearest existing ancestor of `p` (itself when it exists).
#[cfg(windows)]
fn existing(p: &Path) -> Option<PathBuf> {
    p.ancestors().find(|a| a.exists()).map(Path::to_path_buf)
}

/// Free disk on the build volume of the repo around `cwd`.
fn probe_disk(cwd: &Path) -> Disk {
    let root = thrust_git::repo_key(cwd)
        .ok()
        .flatten()
        .map_or_else(|| cwd.to_path_buf(), |r| r.toplevel);
    let path = crate::proc::build_volume(&root);
    let free_bytes = crate::proc::free_bytes(&path);
    let min_bytes = crate::proc::min_free_bytes();
    Disk {
        low: min_bytes > 0 && free_bytes.is_some_and(|f| f < min_bytes),
        path: path.display().to_string(),
        free_bytes,
        min_bytes,
    }
}

/// Dep-info files read per profile dir, and the bytes read from each. Cargo uplifts a handful
/// (`thrust.d`, `libthrust_board.d`), a few KB each.
const DEP_INFO_FILES: usize = 16;
const DEP_INFO_BYTES: u64 = 1 << 20;

/// The other checkouts of this repo whose sources the uplifted dep-info files under `target`
/// name. Cheap and best-effort: a missing dir, an unreadable file or a path outside any
/// checkout of this repo is skipped.
fn probe_target_dir(cwd: &Path) -> TargetDir {
    let Some(set) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) else {
        return TargetDir {
            path: None,
            shared_with: Vec::new(),
        };
    };
    let dir = cwd.join(set);
    let shared_with = thrust_git::repo_key(cwd)
        .ok()
        .flatten()
        .map(|repo| other_checkouts(&dir, &repo))
        .unwrap_or_default();
    TargetDir {
        path: Some(dir.display().to_string()),
        shared_with,
    }
}

fn other_checkouts(target: &Path, repo: &RepoId) -> Vec<String> {
    let norm = |p: &Path| thrust_git::normalize_repo_path(&p.to_string_lossy(), cfg!(windows));
    let full = |p: &Path| norm(&thrust_git::long_path(p.to_path_buf()));
    let (target_n, own) = (norm(target), full(&repo.toplevel));
    let mut by_dir: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for profile in ["debug", "release"] {
        let files = std::fs::read_dir(target.join(profile))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "d"))
            .take(DEP_INFO_FILES);
        for file in files {
            let mut text = Vec::new();
            let read = std::fs::File::open(&file)
                .and_then(|f| f.take(DEP_INFO_BYTES).read_to_end(&mut text));
            if read.is_err() {
                continue;
            }
            for path in dep_info_paths(&String::from_utf8_lossy(&text)) {
                let path = clean_path(&path);
                let Some(parent) = path.parent() else {
                    continue;
                };
                // The target's own outputs are not sources, and one answer serves a directory.
                if norm(&path).starts_with(&target_n) {
                    continue;
                }
                let root = by_dir
                    .entry(parent.to_path_buf())
                    .or_insert_with(|| checkout_of(&path, &repo.key))
                    .clone();
                if let Some(root) = root {
                    let n = full(&root);
                    if n != own && !found.iter().any(|(f, _)| *f == n) {
                        found.push((n, root));
                    }
                }
            }
        }
    }
    found
        .into_iter()
        .map(|(_, p)| p.display().to_string())
        .collect()
}

/// The absolute paths in a dep-info file (`target: dep dep ...`, then one `dep:` line per
/// dep). Whitespace separates them and a backslash before a space is part of the name, as in
/// `C:\Users\me\My\ Repo\src\lib.rs`. Targets and `dep:` lines lose their trailing colon;
/// relative paths cannot be placed and are dropped.
fn dep_info_paths(text: &str) -> Vec<PathBuf> {
    fn push(tok: &mut String, out: &mut Vec<PathBuf>) {
        let t = tok.strip_suffix(':').unwrap_or(tok);
        let p = Path::new(t);
        if p.is_absolute() {
            out.push(p.to_path_buf());
        }
        tok.clear();
    }
    let mut out = Vec::new();
    let mut tok = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&' ') => {
                tok.push(' ');
                chars.next();
            }
            c if c.is_whitespace() => push(&mut tok, &mut out),
            c => tok.push(c),
        }
    }
    push(&mut tok, &mut out);
    out
}

/// `p` with `.` and `..` resolved lexically (dep-info keeps `cli\../../docs/x.md` from an
/// `include_str!`).
fn clean_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// The root of the checkout that holds `file`, when the nearest `.git` above it belongs to the
/// repo whose normalized git common dir is `key` (a main checkout's `.git` dir, or a linked
/// worktree's `.git` file, `gitdir: <common>/worktrees/<name>`). No git process is spawned.
fn checkout_of(file: &Path, key: &str) -> Option<PathBuf> {
    for a in file.ancestors().skip(1) {
        let dot = a.join(".git");
        let common = if dot.is_dir() {
            dot
        } else if let Ok(text) = std::fs::read_to_string(&dot) {
            let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
            a.join(gitdir).parent()?.parent()?.to_path_buf()
        } else {
            continue;
        };
        let common = thrust_git::long_path(common);
        let n = thrust_git::normalize_repo_path(&common.to_string_lossy(), cfg!(windows));
        return (n == key).then(|| a.to_path_buf());
    }
    None
}

/// The paths doctor checks: the repo's `.thrust/worktrees`, the cargo target dir
/// (`CARGO_TARGET_DIR`, else `<repo>/target`) and `CARGO_HOME` (else `~/.cargo`).
#[cfg(windows)]
fn dev_drive_paths(cwd: &Path) -> Vec<(&'static str, PathBuf)> {
    let root = thrust_git::repo_key(cwd)
        .ok()
        .flatten()
        .map_or_else(|| cwd.to_path_buf(), |r| r.toplevel);
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let home = env("USERPROFILE").or_else(|| env("HOME"));
    let mut out = vec![
        ("worktrees", root.join(".thrust").join("worktrees")),
        (
            "target",
            env("CARGO_TARGET_DIR").unwrap_or_else(|| root.join("target")),
        ),
    ];
    if let Some(h) = env("CARGO_HOME").or_else(|| home.map(|h| h.join(".cargo"))) {
        out.push(("cargoHome", h));
    }
    out
}

#[cfg(windows)]
fn probe_dev_drive(cwd: &Path) -> DevDrive {
    let args = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
    let (enabled, _) = probe(cwd, args(&["fsutil", "devdrv", "query"]))
        .map_or((None, None), |o| parse_devdrv_global(&o));
    let defender_performance_mode = probe(
        cwd,
        args(&[
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-MpPreference).PerformanceModeStatus",
        ]),
    )
    .and_then(|o| parse_performance_mode(&o));
    let mut paths = Vec::new();
    for (what, p) in dev_drive_paths(cwd) {
        let (volume, filesystem) = existing(&p).map_or((None, None), |e| volume_info(&e));
        let mut dev = volume.as_ref().and_then(|v| {
            let mut a = args(&["fsutil", "devdrv", "query"]);
            a.push(OsString::from(v.trim_end_matches('\\')));
            probe(cwd, a).and_then(|o| parse_devdrv_volume(&o))
        });
        if dev.is_none() && filesystem.as_deref().is_some_and(|f| f != "ReFS") {
            dev = Some(false);
        }
        paths.push(DevDrivePath {
            what,
            path: p.display().to_string(),
            filesystem,
            dev_drive: dev,
        });
    }
    DevDrive {
        enabled,
        defender_performance_mode,
        paths,
    }
}

/// The volume root (`D:\`) and its file system name.
#[cfg(windows)]
fn volume_info(p: &Path) -> (Option<String>, Option<String>) {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = [0u16; 512];
    // SAFETY: `wide` is NUL-terminated and `root` is a writable buffer of the length passed.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return (None, None);
    }
    let len = root.iter().position(|c| *c == 0).unwrap_or(root.len());
    let volume = OsString::from_wide(&root[..len])
        .to_string_lossy()
        .into_owned();
    let mut fs = [0u16; 64];
    // SAFETY: `root` is NUL-terminated; the optional outputs are null and `fs` is writable for
    // the length passed.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    let filesystem = (ok != 0).then(|| {
        let n = fs.iter().position(|c| *c == 0).unwrap_or(fs.len());
        String::from_utf16_lossy(&fs[..n])
    });
    (Some(volume), filesystem)
}

#[cfg(not(windows))]
fn probe_dev_drive(_cwd: &Path) -> DevDrive {
    DevDrive::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_drive_outputs_parse() {
        let g = "Developer volumes are enabled.\r\n\r\nDeveloper volumes are protected by antivirus filter.\r\n";
        assert_eq!(parse_devdrv_global(g), (Some(true), Some(true)));
        assert_eq!(
            parse_devdrv_global("Error 5: Access is denied."),
            (None, None)
        );
        assert_eq!(
            parse_devdrv_volume("This is a trusted developer volume."),
            Some(true)
        );
        assert_eq!(
            parse_devdrv_volume("This is not a developer volume."),
            Some(false)
        );
        assert_eq!(parse_devdrv_volume("Error 5: Access is denied."), None);
        assert_eq!(parse_performance_mode("0\r\n"), Some(true));
        assert_eq!(parse_performance_mode("Disabled"), Some(false));
        assert_eq!(parse_performance_mode(""), None);
    }

    #[test]
    fn dev_drive_advice_is_only_for_known_misses() {
        let path = |what, dev| DevDrivePath {
            what,
            path: "p".into(),
            filesystem: None,
            dev_drive: dev,
        };
        let d = DevDrive {
            enabled: Some(true),
            defender_performance_mode: Some(false),
            paths: vec![path("worktrees", Some(false)), path("target", None)],
        };
        let a = dev_drive_advice(&d);
        assert_eq!(a.len(), 2, "{a:?}");
        assert!(a[0].starts_with("put worktrees on a Dev Drive"), "{a:?}");
        assert!(dev_drive_advice(&DevDrive::default()).is_empty());
    }

    #[test]
    fn dep_info_keeps_escaped_spaces_and_drops_relative_paths() {
        let root = if cfg!(windows) {
            r"C:\My\ Repo"
        } else {
            "/my\\ repo"
        };
        let sep = std::path::MAIN_SEPARATOR;
        let text = format!(
            "{root}{sep}target{sep}debug{sep}x.exe: {root}{sep}src{sep}lib.rs crates{sep}rel.rs\r\n\
             {root}{sep}src{sep}lib.rs:\r\n"
        );
        let paths = dep_info_paths(&text);
        let own = if cfg!(windows) {
            r"C:\My Repo"
        } else {
            "/my repo"
        };
        assert_eq!(
            paths,
            vec![
                Path::new(own).join("target").join("debug").join("x.exe"),
                Path::new(own).join("src").join("lib.rs"),
                Path::new(own).join("src").join("lib.rs"),
            ],
            "{text}"
        );
    }

    #[test]
    fn checkouts_are_told_from_other_repos_by_their_git_common_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        let wt = tmp.path().join("wt");
        let other = tmp.path().join("other");
        for d in [&main, &wt, &other] {
            std::fs::create_dir_all(d.join("src")).unwrap();
        }
        std::fs::create_dir_all(main.join(".git").join("worktrees").join("wt")).unwrap();
        std::fs::create_dir_all(other.join(".git")).unwrap();
        let common = main.join(".git");
        std::fs::write(
            wt.join(".git"),
            format!(
                "gitdir: {}\n",
                common.join("worktrees").join("wt").display()
            ),
        )
        .unwrap();
        let full = thrust_git::long_path(common);
        let key = thrust_git::normalize_repo_path(&full.to_string_lossy(), cfg!(windows));
        assert_eq!(
            checkout_of(&main.join("src").join("a.rs"), &key),
            Some(main.clone())
        );
        assert_eq!(
            checkout_of(&wt.join("src").join("a.rs"), &key),
            Some(wt.clone())
        );
        assert_eq!(checkout_of(&other.join("src").join("a.rs"), &key), None);
        assert_eq!(
            checkout_of(&tmp.path().join("nowhere").join("a.rs"), &key),
            None
        );
    }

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

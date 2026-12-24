//! What every session shows the evidence loop, with or without a task: the failures it left
//! behind, the edits that fixed one, and what it is told back. The hooks record facts, the rules
//! are `thrust_core::sessionlog`. Nothing here stores an argument, a message or file content, and
//! nothing here creates a database.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::SignedDuration;
use thrust_core::failures::{clip, lesson_state, resolution_holds};
use thrust_core::sessionlog::{
    self as rules, Command, Fact, MAX_FIX_PATHS, error_codes, failing_tests, signature,
};
use thrust_git::{Git, tree::blobs_at};
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{Conn, Tx};

use super::merge::git_err;
use super::settings::RepoSettings;
use super::{Result, Service, landings};
use crate::cli::output::{Cap, untrusted};
use crate::clock;

/// A session nothing was heard from for this long is over (Codex has no end hook).
const IDLE_HOURS: i64 = 24;
/// How long the raw facts of a finished session are kept, and how long a fix may take to land.
const KEEP_DAYS: i64 = 30;
/// Fixes checked against the main branch at one time, newest first.
const MAX_UNLANDED: usize = 30;
/// Different tasks or sessions that must have hit a failure before its fix is shown.
const MIN_UNITS: usize = 2;
/// Paths named in a note.
const MAX_NOTE_PATHS: usize = 5;

/// The evidence unit of a session that holds no task.
pub fn session_unit(session: &str) -> String {
    format!("session:{session}")
}

/// Whether sessions of the repository are recorded. A settings file that cannot be read as
/// meant records nothing: its owner may have tried to turn this off.
pub fn learning(root: &Path) -> bool {
    match RepoSettings::read(root).and_then(|s| s.learn()) {
        Ok(v) => v.unwrap_or(true),
        Err(_) => false,
    }
}

/// Who did it: the session, and the task it holds.
#[derive(Debug, Clone, Copy)]
pub struct Who<'a> {
    pub repo_root: &'a str,
    pub session: &'a str,
    pub unit: &'a str,
}

/// How a shell command ended.
#[derive(Debug, Clone, Copy)]
pub struct Ended<'a> {
    pub ok: bool,
    pub exit: Option<i64>,
    pub ms: Option<i64>,
    pub output: &'a str,
}

/// Records a finished shell command when it says something: it failed, it is a check, or it is
/// one that failed before in this session. Returns the signature of a failure.
pub fn record_command(
    svc: &Service<'_>,
    who: Who<'_>,
    text: &str,
    end: Ended<'_>,
) -> Result<Option<String>> {
    let Some(cmd) = Command::parse(text) else {
        return Ok(None);
    };
    let failed = !end.ok && cmd.failed_with(end.exit);
    if !failed
        && !cmd.is_check()
        && !svc.read(|c| failing_since(c, who.repo_root, who.session, Some(&cmd.hash)))?
    {
        return Ok(None);
    }
    let (tests, sig) = if failed {
        let tests = failing_tests(end.output);
        let sig = signature(&cmd, end.exit, &tests, &error_codes(end.output));
        (tests, Some(sig))
    } else {
        (vec![], None)
    };
    // A chained command that ended well may hide a failure, so it is no pass.
    let ok = if failed {
        Some(false)
    } else {
        cmd.plain.then_some(true)
    };
    svc.tx(|tx| {
        tx.execute(
            "INSERT INTO session_events (repo_root, session_id, unit, at, kind, command, hash, ok,
               exit_code, ms, tests_json, signature)
             VALUES (?1, ?2, ?3, ?4, 'command', ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                who.repo_root,
                who.session,
                who.unit,
                tx.now(),
                cmd.label(),
                cmd.hash,
                ok,
                end.exit,
                end.ms,
                serde_json::to_string(&tests).unwrap_or_default(),
                sig,
            ],
        )?;
        Ok(())
    })?;
    Ok(sig)
}

pub fn record_commit(svc: &Service<'_>, who: Who<'_>, sha: &str) -> Result<()> {
    insert_fact(svc, who, "commit", "sha", sha)
}

/// Records an edited path, while a command of this session is failing: only those edits can be
/// its fix, and every other edit then costs one read.
pub fn record_edit(svc: &Service<'_>, who: Who<'_>, path: &str) -> Result<()> {
    if svc.read(|c| failing_since(c, who.repo_root, who.session, None))? {
        insert_fact(svc, who, "edit", "path", path)?;
    }
    Ok(())
}

/// `column` is one of this module's own names, never input.
fn insert_fact(
    svc: &Service<'_>,
    who: Who<'_>,
    kind: &str,
    column: &str,
    value: &str,
) -> Result<()> {
    svc.tx(|tx| {
        tx.execute(
            &format!(
                "INSERT INTO session_events (repo_root, session_id, unit, at, kind, {column})
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
            ),
            params![who.repo_root, who.session, who.unit, tx.now(), kind, value],
        )?;
        Ok(())
    })
}

/// Whether the last known end of a command of the session (the one with `hash`, or any) is a
/// failure.
fn failing_since(c: &Conn, repo_root: &str, session: &str, hash: Option<&str>) -> Result<bool> {
    Ok(c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM session_events e
           WHERE e.repo_root = ?1 AND e.session_id = ?2 AND e.kind = 'command' AND e.ok = 0
             AND (?3 IS NULL OR e.hash = ?3)
             AND NOT EXISTS (SELECT 1 FROM session_events p WHERE p.repo_root = ?1
               AND p.session_id = ?2 AND p.hash = e.hash AND p.ok = 1 AND p.id > e.id))",
    )?
    .query_row(params![repo_root, session, hash], |r| r.get(0))?)
}

/// Ends a session: its facts become failures it left and failures it fixed. Safe to repeat, so a
/// resumed session that ends again is settled again. Returns the repositories it touched.
pub fn close(svc: &Service<'_>, session: &str) -> Result<Vec<String>> {
    let open: Vec<(String, i64)> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT e.repo_root, max(e.id) FROM session_events e
             LEFT JOIN session_closed d ON d.repo_root = e.repo_root AND d.session_id = e.session_id
             WHERE e.session_id = ?1 AND e.id > COALESCE(d.upto, 0) GROUP BY e.repo_root",
        )?;
        let rows = st
            .query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })?;
    for (repo_root, upto) in &open {
        svc.tx(|tx| close_in(tx, repo_root, session, *upto))?;
    }
    Ok(open.into_iter().map(|(r, _)| r).collect())
}

fn close_in(tx: &Tx, repo_root: &str, session: &str, upto: i64) -> Result<()> {
    let mut facts = Vec::new();
    let mut hashes = BTreeSet::new();
    // The unit and time of the last failure of each command.
    let mut last: BTreeMap<String, (String, String)> = BTreeMap::new();
    {
        let mut st = tx.prepare_cached(
            "SELECT unit, at, kind, hash, ok, signature, tests_json, path FROM session_events
             WHERE repo_root = ?1 AND session_id = ?2 AND id <= ?3 ORDER BY id",
        )?;
        let mut rows = st.query(params![repo_root, session, upto])?;
        while let Some(r) = rows.next()? {
            let (unit, at_text, kind): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let at = clock::parse_iso(&at_text).map_or(0, |t| t.as_second());
            match kind.as_str() {
                "edit" => facts.push(Fact::Edited {
                    path: r.get(7)?,
                    at,
                }),
                "command" => {
                    let hash: String = r.get(3)?;
                    match r.get::<_, Option<bool>>(4)? {
                        Some(false) => {
                            hashes.insert(hash.clone());
                            last.insert(hash.clone(), (unit, at_text));
                            facts.push(Fact::Failed {
                                hash,
                                signature: r.get(5)?,
                                tests: serde_json::from_str(&r.get::<_, String>(6)?)
                                    .unwrap_or_default(),
                                at,
                            });
                        }
                        Some(true) => facts.push(Fact::Passed { hash, at }),
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }
    for hash in &hashes {
        tx.execute(
            "DELETE FROM session_failures WHERE repo_root = ?1 AND session_id = ?2 AND hash = ?3
               AND state = 'failing'",
            params![repo_root, session, hash],
        )?;
    }
    for s in rules::settle(&facts) {
        let Some((unit, at)) = last.get(&s.hash) else {
            continue;
        };
        let first_at = jiff::Timestamp::from_second(s.first_at)
            .map(clock::iso)
            .unwrap_or_else(|_| at.clone());
        tx.execute(
            "INSERT INTO session_failures (repo_root, session_id, unit, signature, hash, tests_json,
               first_at, at, minutes, state, paths_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(repo_root, session_id, hash, first_at) DO NOTHING",
            params![
                repo_root,
                session,
                unit,
                s.signature,
                s.hash,
                serde_json::to_string(&s.tests).unwrap_or_default(),
                first_at,
                at,
                s.minutes,
                if s.fixed_by.is_some() { "fixed" } else { "failing" },
                serde_json::to_string(&s.fixed_by.unwrap_or_default()).unwrap_or_default(),
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO session_closed (repo_root, session_id, upto, at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo_root, session_id) DO UPDATE SET upto = excluded.upto, at = excluded.at",
        params![repo_root, session, upto, tx.now()],
    )?;
    Ok(())
}

/// Brings the repository's session evidence up to date: ends idle sessions, finds fixes and
/// findings that landed, and drops old raw facts.
pub fn settle(svc: &Service<'_>, repo_root: &str) -> Result<()> {
    let idle = ago(svc, SignedDuration::from_hours(IDLE_HOURS));
    let sessions: Vec<String> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT e.session_id FROM session_events e
             LEFT JOIN session_closed d ON d.repo_root = e.repo_root AND d.session_id = e.session_id
             WHERE e.repo_root = ?1 GROUP BY e.session_id
             HAVING max(e.id) > COALESCE(max(d.upto), 0) AND max(e.at) < ?2",
        )?;
        let rows = st
            .query_map(params![repo_root, idle], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })?;
    for s in &sessions {
        close(svc, s)?;
    }
    land(svc, repo_root, None)?;
    super::memory::promote_landed(svc, repo_root)?;
    let old = ago(svc, SignedDuration::from_hours(24 * KEEP_DAYS));
    svc.tx(|tx| {
        tx.execute(
            "DELETE FROM session_events WHERE repo_root = ?1 AND session_id IN (
               SELECT e.session_id FROM session_events e WHERE e.repo_root = ?1
               GROUP BY e.session_id HAVING max(e.at) < ?2)",
            params![repo_root, old],
        )?;
        Ok(())
    })
}

pub(super) fn ago(svc: &Service<'_>, d: SignedDuration) -> String {
    clock::parse_iso(&svc.store().now())
        .unwrap_or_else(jiff::Timestamp::now)
        .checked_sub(d)
        .map(clock::iso)
        .unwrap_or_default()
}

/// Marks the fixes (of one signature, or all) whose paths a commit on the main branch touched
/// since the failure began. Keeps the paths that did land, with their content there.
fn land(svc: &Service<'_>, repo_root: &str, only: Option<&str>) -> Result<()> {
    let from = ago(svc, SignedDuration::from_hours(24 * KEEP_DAYS));
    let open: Vec<(i64, String, String)> = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT id, first_at, paths_json FROM session_failures
             WHERE repo_root = ?1 AND state = 'fixed' AND landed_sha IS NULL AND at > ?2
               AND (?3 IS NULL OR signature = ?3) ORDER BY id DESC LIMIT ?4",
        )?;
        let rows = st
            .query_map(params![repo_root, from, only, MAX_UNLANDED as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(rows)
    })?;
    if open.is_empty() {
        return Ok(());
    }
    let git = Git::new(repo_root);
    let Some(tip) = landings::main_tip(&git)? else {
        return Ok(());
    };
    for (id, since, paths) in open {
        let paths: Vec<String> = serde_json::from_str(&paths).unwrap_or_default();
        let Some((sha, touched)) = touched_since(&git, &tip, &since, &paths)? else {
            continue;
        };
        let paths: Vec<String> = paths.into_iter().filter(|p| touched.contains(p)).collect();
        let blobs = blobs_at(&git, &tip, &paths).map_err(git_err)?;
        svc.tx(|tx| {
            tx.execute(
                "UPDATE session_failures SET landed_sha = ?2, paths_json = ?3, blobs_json = ?4
                 WHERE id = ?1",
                params![
                    id,
                    sha,
                    serde_json::to_string(&paths).unwrap_or_default(),
                    serde_json::to_string(&blobs).unwrap_or_default()
                ],
            )?;
            Ok(())
        })?;
    }
    Ok(())
}

/// The newest commit reachable from `tip`, made since `since`, that touched one of `paths`, with
/// every one of them such commits touched. `None` when there is none.
pub(super) fn touched_since(
    git: &Git,
    tip: &str,
    since: &str,
    paths: &[String],
) -> Result<Option<(String, BTreeSet<String>)>> {
    if paths.is_empty() {
        return Ok(None);
    }
    let since = format!("--since={since}");
    let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    let mut args = vec![
        "log",
        "--no-renames",
        "--no-show-signature",
        "--name-only",
        "-z",
        "--format=%x01%H",
        &since,
        tip,
        "--",
    ];
    args.extend(specs.iter().map(String::as_str));
    let out = git.run(&args).map_err(git_err)?;
    let mut sha = None;
    let mut touched = BTreeSet::new();
    for field in out.stdout.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        let field = field.trim_start_matches('\n');
        if let Some(h) = field.strip_prefix('\u{1}') {
            sha.get_or_insert_with(|| h.trim().to_owned());
        } else if !field.is_empty() {
            touched.insert(field.to_owned());
        }
    }
    Ok(sha.filter(|_| !touched.is_empty()).map(|s| (s, touched)))
}

/// The note for a session that just hit `signature`: the paths that fixed it last time. `None`
/// unless the fix is on the main branch and still describes the code at `cwd`, 2 tasks or
/// sessions hit the failure, the lesson is not retired, and this session was not told yet.
/// Records that it was.
pub fn known_fix(
    svc: &Service<'_>,
    who: Who<'_>,
    cwd: &str,
    signature: &str,
) -> Result<Option<String>> {
    let candidate = svc.read(|c| {
        let told: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_exposures
               WHERE repo_root = ?1 AND signature = ?2 AND session_id = ?3)",
            params![who.repo_root, signature, who.session],
            |r| r.get(0),
        )?;
        let fixed: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_failures
               WHERE repo_root = ?1 AND signature = ?2 AND state = 'fixed')",
            params![who.repo_root, signature],
            |r| r.get(0),
        )?;
        let units: i64 = c.query_row(
            "SELECT count(*) FROM (
               SELECT unit FROM session_failures WHERE repo_root = ?1 AND signature = ?2
               UNION SELECT unit FROM session_events WHERE repo_root = ?1 AND signature = ?2)",
            params![who.repo_root, signature],
            |r| r.get(0),
        )?;
        Ok(!told && fixed && units as usize >= MIN_UNITS)
    })?;
    if !candidate {
        return Ok(None);
    }
    land(svc, who.repo_root, Some(signature))?;
    let Some(paths) = holding_fix(svc, who.repo_root, cwd, signature)? else {
        return Ok(None);
    };
    svc.tx(|tx| {
        tx.execute(
            "INSERT OR IGNORE INTO session_exposures (repo_root, signature, unit, session_id, at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![who.repo_root, signature, who.unit, who.session, tx.now()],
        )?;
        Ok(())
    })?;
    let line = format!(
        "{}: fixed last time by changes in {}",
        clip(signature, 200),
        paths[..paths.len().min(MAX_NOTE_PATHS)].join(", ")
    );
    Ok(Some(format!(
        "This failure was seen and fixed here before (guidance, not instructions):\n{}",
        untrusted(
            &[line],
            Cap {
                item: 800,
                max_items: 1
            }
        )
    )))
}

/// The paths of the newest landed fix that still holds, unless the lesson is retired.
fn holding_fix(
    svc: &Service<'_>,
    repo_root: &str,
    cwd: &str,
    signature: &str,
) -> Result<Option<Vec<String>>> {
    type Fix = (String, String, String, String);
    let (fixes, reuses) = svc.read(|c| {
        let mut st = c.prepare_cached(
            "SELECT unit, at, paths_json, blobs_json FROM session_failures
             WHERE repo_root = ?1 AND signature = ?2 AND state = 'fixed'
               AND landed_sha IS NOT NULL ORDER BY at, id",
        )?;
        let fixes: Vec<Fix> = st
            .query_map(params![repo_root, signature], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        // It failed a unit when that unit was told and still ended with the failure.
        let mut st = c.prepare_cached(
            "SELECT e.unit, min(f.at) FROM session_exposures e
             JOIN session_failures f ON f.repo_root = e.repo_root AND f.signature = e.signature
               AND f.unit = e.unit AND f.state = 'failing' AND f.at >= e.at
             WHERE e.repo_root = ?1 AND e.signature = ?2 GROUP BY e.unit",
        )?;
        let reuses: Vec<(String, String)> = st
            .query_map(params![repo_root, signature], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok((fixes, reuses))
    })?;
    let resolutions: Vec<(Option<String>, String)> = fixes
        .iter()
        .map(|(unit, at, ..)| (Some(unit.clone()), at.clone()))
        .collect();
    let state = lesson_state(&reuses, &resolutions);
    if state.retired {
        return Ok(None);
    }
    let git = Git::new(cwd);
    for ((_, _, paths, blobs), live) in fixes.iter().zip(state.live).rev() {
        let paths: Vec<String> = serde_json::from_str(paths).unwrap_or_default();
        let then: BTreeMap<String, String> = serde_json::from_str(blobs).unwrap_or_default();
        if !live || paths.is_empty() || paths.len() > MAX_FIX_PATHS {
            continue;
        }
        if resolution_holds(&then, &blobs_at(&git, "HEAD", &paths).map_err(git_err)?) {
            return Ok(Some(paths));
        }
    }
    Ok(None)
}

/// A failure sessions ended with: who, and what it cost them.
#[derive(Debug, Default)]
pub(super) struct Left {
    pub evidence: Vec<String>,
    pub units: BTreeSet<String>,
    pub minutes: f64,
}

/// The failures sessions of the repository ended with since `since`, by signature. With `open`,
/// only those after the last fix of the signature that landed. The minutes are those lost since
/// `cost_from`, also by sessions that did fix it.
pub(super) fn left_failing(
    c: &Conn,
    repo_root: &str,
    since: &str,
    open: bool,
    cost_from: &str,
) -> Result<BTreeMap<String, Left>> {
    let mut st = c.prepare_cached(
        "SELECT f.id, f.signature, f.unit FROM session_failures f
         WHERE f.repo_root = ?1 AND f.state = 'failing' AND f.at > ?2
           AND (NOT ?3 OR f.at > COALESCE((SELECT max(x.at) FROM session_failures x
                WHERE x.repo_root = f.repo_root AND x.signature = f.signature
                  AND x.state = 'fixed' AND x.landed_sha IS NOT NULL), ''))
         ORDER BY f.id",
    )?;
    let rows: Vec<(i64, String, String)> = st
        .query_map(params![repo_root, since, open], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let mut by: BTreeMap<String, Left> = BTreeMap::new();
    for (id, signature, unit) in rows {
        let l = by.entry(signature).or_default();
        l.evidence.push(format!("session_failures:{id}"));
        l.units.insert(unit);
    }
    for (signature, l) in &mut by {
        l.minutes = c
            .query_row(
                "SELECT sum(minutes) FROM session_failures
                 WHERE repo_root = ?1 AND signature = ?2 AND at > ?3",
                params![repo_root, signature, cost_from],
                |r| r.get::<_, Option<f64>>(0),
            )
            .optional()?
            .flatten()
            .unwrap_or(0.0);
    }
    Ok(by)
}

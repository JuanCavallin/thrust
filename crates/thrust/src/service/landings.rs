//! Landings (schema v20): one row per first-parent commit of the repo's main branch, whether a
//! board landed it or someone committed it directly.
//!
//! [`capture`] reads `git log --first-parent` past a cursor kept in `meta`. The first capture
//! fills in history as `backfill`; later commits are `board` when they are (or merge) what a
//! merge item landed, else `direct`. It also marks which landing reverted or soon fixed which.
//! Commit text is only ever matched here, never shown.
//!
//! Every step can run again on the same commits, so a capture that stopped halfway, or two at
//! once, end in the same rows: the cursor moves last.

use std::collections::{BTreeSet, HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use thrust_git::{Git, GitError};
use thrust_store::rusqlite::{OptionalExtension, params};
use thrust_store::{Conn, Tx};

use super::merge::git_err;
use super::{Result, Service};
use crate::clock;

/// The `meta` key prefix of a repo's cursor: the main branch's tip at the last capture.
const CURSOR_KEY: &str = "landings.cursor:";
/// First-parent commits the first capture reads.
const BACKFILL_COMMITS: &str = "-n1000";
/// Paths kept per landing.
const MAX_PATHS: usize = 500;
/// A `fix:` commit this soon after a landing that shares a path with it counts as its fix.
const FIX_WINDOW: SignedDuration = SignedDuration::from_hours(48);
/// NUL-separated fields after a lone `\x01`. No commit text can hold a NUL, so none can forge a
/// header.
const FORMAT: &str = "--format=%x00%x01%x00%H%x00%P%x00%ct%x00%s%x00%b%x00";

struct Commit {
    sha: String,
    parents: Vec<String>,
    at: Timestamp,
    subject: String,
    /// The commits its message says it reverts.
    reverts: Vec<String>,
    paths: Vec<String>,
}

/// [`capture`], then the failure ledger's ingest: what a finished merge item changes. An error
/// is logged and never reaches the merge.
pub(crate) fn after_item(svc: &Service<'_>, repo_root: &str) {
    let log = |what: &str, e: super::BoardError| {
        crate::hooks::log_error(svc.store().path(), what, &e.to_string());
    };
    if let Err(e) = capture(svc, repo_root) {
        log("landings", e);
    }
    if let Err(e) = super::failures::ingest(svc, repo_root) {
        log("failures", e);
    }
}

/// Records the main branch's new first-parent commits. Returns how many rows it added; none for
/// a repo without a main branch.
pub fn capture(svc: &Service<'_>, repo_root: &str) -> Result<usize> {
    let git = Git::new(repo_root);
    let Some(tip) = main_tip(&git)? else {
        return Ok(0);
    };
    let key = format!("{CURSOR_KEY}{repo_root}");
    let cursor: Option<String> = svc.read(|c| {
        Ok(
            c.query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?,
        )
    })?;
    // Where the last capture's history and this one part: the cursor itself, unless the branch
    // was rewritten. `None` (no common commit, or git has dropped the old one) starts over.
    let since = match &cursor {
        Some(c) if *c == tip => Some(tip.clone()),
        Some(c) => match git.run(&["merge-base", c, &tip]) {
            Ok(o) => Some(o.text().trim().to_owned()),
            Err(GitError::Failed { .. }) => None,
            Err(e) => return Err(git_err(e)),
        },
        None => None,
    };
    let commits = if since.as_ref() == Some(&tip) {
        Vec::new()
    } else {
        first_parent_commits(&git, since.as_deref(), &tip)?
    };
    let gone = match (&cursor, &since) {
        (Some(c), Some(s)) if c != s => first_parent_shas(&git, s, c)?,
        _ => Vec::new(),
    };
    let members = members(&git, since.as_deref(), &tip, &commits)?;
    let added = svc.tx(|tx| {
        for sha in &gone {
            tx.execute(
                "DELETE FROM landings WHERE repo_root = ?1 AND sha = ?2",
                [repo_root, sha],
            )?;
        }
        if cursor.is_some() && since.is_none() {
            tx.execute("DELETE FROM landings WHERE repo_root = ?1", [repo_root])?;
        }
        let added = insert(tx, repo_root, &commits, &members, since.is_none())?;
        if cursor.is_some() && cursor != since {
            forget_gone(tx, repo_root)?;
        }
        Ok(added)
    })?;
    attribute(svc, &git, repo_root)?;
    if cursor.as_ref() != Some(&tip) {
        svc.tx(|tx| {
            for c in &commits {
                let inner = members.get(&c.sha).map_or(&[][..], |m| m);
                link_reverts(tx, repo_root, c, inner)?;
                link_fix(tx, repo_root, c)?;
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [&key, &tip],
            )?;
            Ok(())
        })?;
    }
    Ok(added)
}

/// After history was rewritten: takes back the marks and resolutions that name a landing no
/// longer there, so another commit can take its place.
fn forget_gone(tx: &Tx, repo_root: &str) -> Result<()> {
    for col in ["reverted_by", "fixed_by"] {
        tx.execute(
            &format!(
                "UPDATE landings SET {col} = NULL WHERE repo_root = ?1 AND {col} IS NOT NULL
                   AND {col} NOT IN (SELECT sha FROM landings WHERE repo_root = ?1)"
            ),
            [repo_root],
        )?;
    }
    tx.execute(
        "DELETE FROM failure_resolutions WHERE repo_root = ?1 AND landing_sha IS NOT NULL
           AND landing_sha NOT IN (SELECT sha FROM landings WHERE repo_root = ?1)",
        [repo_root],
    )?;
    Ok(())
}

/// Whether a commit subject says it is a fix (`fix: ...`, `fix(scope)!: ...`).
pub(crate) fn is_fix(subject: &str) -> bool {
    let Some((kind, _)) = subject.split_once(':') else {
        return false;
    };
    let kind = kind.trim_end_matches('!');
    kind == "fix" || (kind.starts_with("fix(") && kind.ends_with(')'))
}

/// The tip of the local main branch: the one `origin/HEAD` names, else `main`, else `master`.
pub(crate) fn main_tip(git: &Git) -> Result<Option<String>> {
    Ok(main_ref(git)?.map(|(_, sha)| sha))
}

/// The local main branch (its full ref) and its tip.
pub(crate) fn main_ref(git: &Git) -> Result<Option<(String, String)>> {
    let named = match git.run(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]) {
        Ok(o) => o
            .text()
            .trim()
            .strip_prefix("refs/remotes/origin/")
            .map(|b| format!("refs/heads/{b}")),
        Err(GitError::Failed { .. }) => None,
        Err(e) => return Err(git_err(e)),
    };
    let names = ["refs/heads/main".to_owned(), "refs/heads/master".to_owned()];
    for name in named.into_iter().chain(names) {
        match git.run(&["rev-parse", "-q", "--verify", &format!("{name}^{{commit}}")]) {
            Ok(o) => return Ok(Some((name, o.text().trim().to_owned()))),
            Err(GitError::Failed { .. }) => {}
            Err(e) => return Err(git_err(e)),
        }
    }
    Ok(None)
}

/// The files on the tip of the main branch; `None` when git cannot say.
pub(crate) fn files_on_main(repo_root: &str) -> Option<BTreeSet<String>> {
    let git = Git::new(repo_root);
    let tip = main_tip(&git).ok()??;
    let out = git
        .run(&["ls-tree", "-r", "-z", "--full-tree", "--name-only", &tip])
        .ok()?;
    Some(
        out.stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect(),
    )
}

/// The first-parent commits of `tip` past `since` with the paths each changed, oldest first.
fn first_parent_commits(git: &Git, since: Option<&str>, tip: &str) -> Result<Vec<Commit>> {
    let range = since.map_or_else(|| tip.to_owned(), |s| format!("{s}..{tip}"));
    let mut args = vec![
        "log",
        "--first-parent",
        "-m",
        "--no-renames",
        "--no-show-signature",
        "--name-only",
        "-z",
        FORMAT,
    ];
    if since.is_none() {
        args.push(BACKFILL_COMMITS);
    }
    args.extend([range.as_str(), "--"]);
    let mut out = parse(&git.run(&args).map_err(git_err)?.stdout);
    out.reverse();
    Ok(out)
}

fn first_parent_shas(git: &Git, since: &str, tip: &str) -> Result<Vec<String>> {
    let range = format!("{since}..{tip}");
    let out = git
        .run(&["rev-list", "--first-parent", &range, "--"])
        .map_err(git_err)?;
    Ok(out.text().lines().map(str::to_owned).collect())
}

/// The commits of a `git log` in [`FORMAT`], in its order.
fn parse(out: &[u8]) -> Vec<Commit> {
    let mut fields = out.split(|b| *b == 0).map(String::from_utf8_lossy);
    let mut commits: Vec<Commit> = Vec::new();
    while let Some(f) = fields.next() {
        let f = f.trim_start_matches('\n');
        if f != "\u{1}" {
            if let Some(c) = commits.last_mut()
                && !f.is_empty()
                && c.paths.len() < MAX_PATHS
            {
                c.paths.push(f.to_owned());
            }
            continue;
        }
        let mut next = || fields.next().unwrap_or_default().into_owned();
        let (sha, parents, at, subject, body) = (next(), next(), next(), next(), next());
        commits.push(Commit {
            sha,
            parents: parents.split_whitespace().map(str::to_owned).collect(),
            at: at
                .trim()
                .parse()
                .ok()
                .and_then(|s| Timestamp::from_second(s).ok())
                .unwrap_or_default(),
            subject,
            reverts: reverted(&body),
            paths: Vec::new(),
        });
    }
    commits
}

/// The full hashes git's own `This reverts commit <sha>` lines name.
fn reverted(body: &str) -> Vec<String> {
    body.lines()
        .filter_map(|l| l.trim().strip_prefix("This reverts commit "))
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_hexdigit)
                .collect::<String>()
        })
        .filter(|sha| sha.len() >= 40)
        .collect()
}

/// The commits each merge among `commits` brought in, by the merge's sha. A commit belongs to
/// the oldest merge that reaches it.
fn members(
    git: &Git,
    since: Option<&str>,
    tip: &str,
    commits: &[Commit],
) -> Result<HashMap<String, Vec<Commit>>> {
    let mut out = HashMap::new();
    if commits.iter().all(|c| c.parents.len() < 2) {
        return Ok(out);
    }
    // Not further back than the commits asked about.
    let floor = since.or_else(|| {
        commits
            .first()
            .and_then(|c| c.parents.first())
            .map(String::as_str)
    });
    let range = floor.map_or_else(|| tip.to_owned(), |s| format!("{s}..{tip}"));
    let log = git
        .run(&["log", "--no-show-signature", "-z", FORMAT, &range, "--"])
        .map_err(git_err)?;
    let mut graph: HashMap<String, Commit> = parse(&log.stdout)
        .into_iter()
        .map(|c| (c.sha.clone(), c))
        .collect();
    for c in commits {
        graph.remove(&c.sha);
    }
    for c in commits.iter().filter(|c| c.parents.len() > 1) {
        let mut todo: Vec<String> = c.parents[1..].to_vec();
        let mut found = Vec::new();
        while let Some(sha) = todo.pop() {
            if let Some(m) = graph.remove(&sha) {
                todo.extend(m.parents.iter().cloned());
                found.push(m);
            }
        }
        out.insert(c.sha.clone(), found);
    }
    Ok(out)
}

/// Adds the rows. A merge commit that brought in what merge items landed is a board landing,
/// with its task when there was only one.
fn insert(
    tx: &Tx,
    repo_root: &str,
    commits: &[Commit],
    members: &HashMap<String, Vec<Commit>>,
    backfill: bool,
) -> Result<usize> {
    let mut gates: HashMap<String, (String, String)> = HashMap::new();
    if !members.is_empty() {
        let mut st = tx.prepare(
            "SELECT m.gate_sha, m.task_id, m.board_id FROM merge_items m
             JOIN boards b ON b.id = m.board_id
             WHERE b.repo_root = ?1 AND m.state = 'landed' AND m.gate_sha IS NOT NULL",
        )?;
        let rows = st.query_map([repo_root], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        for row in rows {
            let (sha, item) = row?;
            gates.insert(sha, item);
        }
    }
    let now = tx.now();
    let mut n = 0;
    for c in commits {
        let landed: HashSet<&(String, String)> = members
            .get(&c.sha)
            .into_iter()
            .flatten()
            .filter_map(|m| gates.get(&m.sha))
            .collect();
        let boards: HashSet<&String> = landed.iter().map(|(_, b)| b).collect();
        let task = landed.iter().next().filter(|_| landed.len() == 1);
        let board = boards.iter().next().filter(|_| boards.len() == 1);
        let source = match (backfill, landed.is_empty()) {
            (true, _) => "backfill",
            (false, false) => "board",
            (false, true) => "direct",
        };
        n += tx.execute(
            "INSERT OR IGNORE INTO landings
               (repo_root, sha, landed_at, subject, paths_json, task_id, board_id, source,
                recorded_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                repo_root,
                c.sha,
                clock::iso(c.at),
                c.subject,
                serde_json::to_string(&c.paths).unwrap_or_else(|_| "[]".into()),
                task.map(|(t, _)| t),
                board,
                source,
                now,
            ],
        )?;
    }
    Ok(n)
}

/// Names the task of each landing that is the commit a merge item landed, and of the item's
/// earlier commits. Looks at every landing without a task, so one captured before its item was
/// marked landed is put right.
fn attribute(svc: &Service<'_>, git: &Git, repo_root: &str) -> Result<()> {
    let items: Vec<(String, String, String, Option<String>)> = svc.read(|c| {
        let mut st = c.prepare(
            "SELECT m.gate_sha, m.task_id, m.board_id, m.base_sha
             FROM landings l JOIN merge_items m ON m.gate_sha = l.sha
             JOIN boards b ON b.id = m.board_id AND b.repo_root = l.repo_root
             WHERE l.repo_root = ?1 AND l.task_id IS NULL AND m.state = 'landed'
             ORDER BY m.rowid",
        )?;
        let out = st
            .query_map([repo_root], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(out)
    })?;
    let mut found: Vec<(Vec<String>, String, String)> = Vec::new();
    for (gate, task, board, base) in items {
        // An item from before v20 has no base; git may have dropped an old one.
        let shas = base
            .and_then(|b| first_parent_shas(git, &b, &gate).ok())
            .unwrap_or_else(|| vec![gate]);
        found.push((shas, task, board));
    }
    if found.is_empty() {
        return Ok(());
    }
    svc.tx(|tx| {
        for (shas, task, board) in &found {
            for sha in shas {
                tx.execute(
                    "UPDATE landings SET task_id = ?3, board_id = ?4,
                       source = CASE source WHEN 'direct' THEN 'board' ELSE source END
                     WHERE repo_root = ?1 AND sha = ?2 AND task_id IS NULL",
                    [repo_root, sha, task, board],
                )?;
            }
        }
        Ok(())
    })
}

/// Marks the landings `c` (or a commit it merged) reverts. When one of those was itself a
/// revert, what it had reverted is back.
fn link_reverts(tx: &Tx, repo_root: &str, c: &Commit, members: &[Commit]) -> Result<()> {
    for sha in std::iter::once(c)
        .chain(members)
        .flat_map(|m| &m.reverts)
        .filter(|sha| **sha != c.sha)
    {
        let marked = tx.execute(
            "UPDATE landings SET reverted_by = ?3 WHERE repo_root = ?1 AND sha = ?2",
            [repo_root, sha, &c.sha],
        )?;
        if marked > 0 {
            tx.execute(
                "UPDATE landings SET reverted_by = NULL WHERE repo_root = ?1 AND reverted_by = ?2",
                [repo_root, sha],
            )?;
        }
    }
    Ok(())
}

/// When `c` is a fix, marks the most recent earlier landing in [`FIX_WINDOW`] that changed one
/// of the same files. Another commit of the same task is the same landing, not an earlier one.
fn link_fix(tx: &Tx, repo_root: &str, c: &Commit) -> Result<()> {
    if !is_fix(&c.subject) {
        return Ok(());
    }
    let mine: HashSet<&str> = c
        .paths
        .iter()
        .map(String::as_str)
        .filter(|p| tells(p))
        .collect();
    let Ok(from) = c.at.checked_sub(FIX_WINDOW) else {
        return Ok(());
    };
    for (sha, paths) in earlier(tx, repo_root, &c.sha, &clock::iso(from), &clock::iso(c.at))? {
        if paths.iter().any(|p| mine.contains(p.as_str())) {
            tx.execute(
                "UPDATE landings SET fixed_by = ?3
                 WHERE repo_root = ?1 AND sha = ?2 AND fixed_by IS NULL",
                [repo_root, &sha, &c.sha],
            )?;
            break;
        }
    }
    Ok(())
}

/// The landings before `sha` since `from`, newest first, with their paths. Rows are inserted
/// oldest first, so rowid orders the commits of one second.
fn earlier(
    c: &Conn,
    repo_root: &str,
    sha: &str,
    from: &str,
    to: &str,
) -> Result<Vec<(String, Vec<String>)>> {
    let mut st = c.prepare_cached(
        "SELECT l.sha, l.paths_json FROM landings l
         JOIN landings f ON f.repo_root = l.repo_root AND f.sha = ?2
         WHERE l.repo_root = ?1 AND l.landed_at BETWEEN ?3 AND ?4 AND l.rowid < f.rowid
           AND (l.task_id IS NULL OR l.task_id IS NOT f.task_id)
         ORDER BY l.rowid DESC",
    )?;
    let out = st
        .query_map([repo_root, sha, from, to], |r| {
            let paths: String = r.get(1)?;
            Ok((r.get(0)?, serde_json::from_str(&paths).unwrap_or_default()))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(out)
}

/// Whether sharing this path says two commits are about the same thing: not documentation and
/// not a lock file, which unrelated commits share.
fn tells(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let name = p.rsplit('/').next().unwrap_or(&p);
    !(p.starts_with("docs/")
        || name.ends_with(".md")
        || name.ends_with(".lock")
        || matches!(name, "package-lock.json" | "pnpm-lock.yaml" | "go.sum"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_subjects() {
        for s in ["fix: a", "fix(run): a", "fix!: a", "fix(run)!: a"] {
            assert!(is_fix(s), "{s}");
        }
        for s in [
            "fixture: a",
            "feat: fix: a",
            "fix a",
            "prefix: a",
            "fix(a b: c",
        ] {
            assert!(!is_fix(s), "{s}");
        }
    }

    #[test]
    fn only_a_full_hash_in_gits_own_words_is_a_revert() {
        let sha = "a".repeat(40);
        assert_eq!(
            reverted(&format!("why\n\nThis reverts commit {sha}, reversing\n")),
            std::slice::from_ref(&sha)
        );
        assert!(reverted("This reverts commit abc123.").is_empty());
        assert!(reverted(&format!("see: This reverts commit {sha}")).is_empty());
    }
}

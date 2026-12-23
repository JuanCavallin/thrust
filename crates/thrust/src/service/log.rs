//! The evidence log (`log_entries`): what was chosen, what it was expected to do, and what it
//! did. Entries are append-only; [`settle`] adds the outcome once, and only code calls it, so
//! an agent never grades its own prediction. `decisions` of the repository's boards are listed
//! beside them and stay in their own table.
//!
//! An entry about thrust itself made in another repository keeps classes, counts and timings
//! only: no text, path, board or task id leaves that repository's own rows.

use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use thrust_core::evlog::{
    self, Check, Direction, EntryKind, MAX_LESSON_CHARS, Prediction, Subject, Verdict,
};
use thrust_core::failures::clip;
use thrust_core::outcome::hash_hex;
use thrust_store::rusqlite;

use super::memory::{MAX_BODY_BYTES, MAX_TITLE_CHARS};
use super::{Code, Result, Service, err};

/// Longest choice, and longest rejected option or evidence reference, in characters.
pub const MAX_CHOICE_CHARS: usize = 500;
pub const MAX_REF_CHARS: usize = 200;
/// Most rejected options, and most evidence references, of one entry.
pub const MAX_REFS: usize = 20;

#[derive(Debug, Clone)]
pub struct NewEntry {
    pub subject: Subject,
    pub kind: EntryKind,
    pub choice: String,
    pub rejected: Vec<String>,
    pub evidence: Vec<String>,
    pub board_id: Option<String>,
    pub task_id: Option<String>,
    pub prediction: Option<Prediction>,
    pub by: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub subject: Subject,
    pub kind: EntryKind,
    pub choice: String,
    pub rejected: Vec<String>,
    pub evidence: Vec<String>,
    pub board_id: Option<String>,
    pub task_id: Option<String>,
    pub metric: Option<String>,
    pub direction: Option<Direction>,
    pub threshold: Option<f64>,
    pub check: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub result: Option<f64>,
    pub verdict: Option<Verdict>,
    pub lesson: Option<String>,
    pub settled_at: Option<String>,
}

impl Entry {
    pub fn prediction(&self) -> Option<Prediction> {
        Some(Prediction {
            metric: self.metric.clone()?,
            direction: self.direction?,
            threshold: self.threshold?,
            check: Check::parse(self.check.as_deref()?)?,
        })
    }
}

/// Whether `repo_root` is a checkout of thrust itself.
pub fn is_thrust_checkout(repo_root: &str) -> bool {
    // A board's key is the git common directory, one level below the main checkout.
    let root = repo_root.strip_suffix("/.git").unwrap_or(repo_root);
    std::fs::read_to_string(std::path::Path::new(root).join("crates/thrust/Cargo.toml"))
        .is_ok_and(|t| t.lines().any(|l| l.trim() == "name = \"thrust-board\""))
}

/// Records an entry and returns its id. Longer text is refused, not cut: a reason that lost
/// its end says something else.
pub fn record(svc: &Service<'_>, repo_root: &str, e: &NewEntry) -> Result<String> {
    if e.choice.trim().is_empty() || e.choice.chars().count() > MAX_CHOICE_CHARS {
        return err(
            Code::Invalid,
            format!("a choice is 1-{MAX_CHOICE_CHARS} characters"),
        );
    }
    for list in [&e.rejected, &e.evidence] {
        if list.len() > MAX_REFS || list.iter().any(|r| r.chars().count() > MAX_REF_CHARS) {
            return err(
                Code::Invalid,
                format!(
                    "at most {MAX_REFS} rejected options or references of {MAX_REF_CHARS} characters"
                ),
            );
        }
    }
    if let Some(p) = &e.prediction
        && (p.metric.trim().is_empty() || !p.threshold.is_finite())
    {
        return err(Code::Invalid, "a prediction needs a metric and a number");
    }
    let away = e.subject == Subject::Thrust && !is_thrust_checkout(repo_root);
    if away
        && !(evlog::is_class(&e.choice)
            && e.rejected.iter().all(|r| evlog::is_class(r))
            && e.evidence.iter().all(|r| evlog::is_count(r))
            && e.prediction
                .as_ref()
                .is_none_or(|p| evlog::is_class(&p.metric)))
    {
        return err(
            Code::Invalid,
            "an entry about thrust made in another repository holds classes and counts only",
        );
    }
    let root = if away {
        format!("other:{}", &hash_hex(repo_root.as_bytes())[..8])
    } else {
        repo_root.to_owned()
    };
    let id = format!("l_{}", uuid::Uuid::new_v4().simple());
    let p = e.prediction.as_ref();
    svc.tx(|tx| {
        tx.execute(
            "INSERT INTO log_entries (id, repo_root, subject, kind, choice, rejected_json,
               evidence_json, board_id, task_id, metric, direction, threshold, check_at,
               created_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                id,
                root,
                e.subject.as_str(),
                e.kind.as_str(),
                e.choice,
                serde_json::json!(e.rejected).to_string(),
                serde_json::json!(e.evidence).to_string(),
                e.board_id.as_ref().filter(|_| !away),
                e.task_id.as_ref().filter(|_| !away),
                p.map(|p| &p.metric),
                p.map(|p| p.direction.as_str()),
                p.map(|p| p.threshold),
                p.map(|p| p.check.to_string()),
                e.by,
                tx.now(),
            ],
        )?;
        Ok(())
    })?;
    Ok(id)
}

/// Settles an entry with what was measured (`None`: it could not be). A second call for the
/// same entry changes nothing and returns `None`, so a restart may repeat it. The lesson of an
/// entry that names a task becomes an `outcome` memory item of the repository.
pub fn settle(
    svc: &Service<'_>,
    id: &str,
    result: Option<f64>,
    lesson: Option<&str>,
) -> Result<Option<Verdict>> {
    let Some(e) = get(svc, id)? else {
        return err(Code::NotFound, format!("no log entry {id}"));
    };
    let Some(p) = e.prediction() else {
        return err(Code::Invalid, format!("log entry {id} predicts nothing"));
    };
    let verdict = evlog::settle(&p, result);
    let lesson = lesson
        .map(|l| clip(l.trim(), MAX_LESSON_CHARS))
        .filter(|l| !l.is_empty());
    svc.tx(|tx| {
        let now = tx.now();
        let n = tx.execute(
            "UPDATE log_entries SET result = ?2, verdict = ?3, lesson = ?4, settled_at = ?5
             WHERE id = ?1 AND settled_at IS NULL",
            params![id, result, verdict.as_str(), lesson, now],
        )?;
        if n == 0 {
            return Ok(None);
        }
        if let (Some(l), Some(board), Some(task)) = (&lesson, &e.board_id, &e.task_id) {
            tx.execute(
                "INSERT OR IGNORE INTO memory_items
                   (id, repo_root, origin_board_id, origin_task_id, kind, title, body, status,
                    proposed_by, promoted_at, created_at, updated_at, source)
                 SELECT ?1, repo_root, ?2, ?3, 'gotcha', ?4, ?5, 'active', 'thrust', ?6, ?6, ?6,
                    'outcome' FROM log_entries WHERE id = ?7",
                params![
                    format!("m_{id}"),
                    board,
                    task,
                    clip(&format!("Outcome: {l}"), MAX_TITLE_CHARS),
                    clip(&format!("{l} (log {id})"), MAX_BODY_BYTES / 4),
                    now,
                    id
                ],
            )?;
        }
        Ok(Some(verdict))
    })
}

const COLUMNS: &str = "id, subject, kind, choice, rejected_json, evidence_json, board_id, task_id,
    metric, direction, threshold, check_at, created_by, created_at, result, verdict, lesson,
    settled_at";

fn entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let list = |i: usize| -> rusqlite::Result<Vec<String>> {
        Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_default())
    };
    let text = |i: usize| r.get::<_, Option<String>>(i);
    Ok(Entry {
        id: r.get(0)?,
        subject: Subject::parse(&r.get::<_, String>(1)?).unwrap_or(Subject::Repo),
        kind: EntryKind::parse(&r.get::<_, String>(2)?).unwrap_or(EntryKind::Decision),
        choice: r.get(3)?,
        rejected: list(4)?,
        evidence: list(5)?,
        board_id: r.get(6)?,
        task_id: r.get(7)?,
        metric: r.get(8)?,
        direction: text(9)?.as_deref().and_then(Direction::parse),
        threshold: r.get(10)?,
        check: r.get(11)?,
        created_by: r.get(12)?,
        created_at: r.get(13)?,
        result: r.get(14)?,
        verdict: text(15)?.as_deref().and_then(Verdict::parse),
        lesson: r.get(16)?,
        settled_at: r.get(17)?,
    })
}

pub fn get(svc: &Service<'_>, id: &str) -> Result<Option<Entry>> {
    svc.read(|c| {
        if let Some(e) = c
            .query_row(
                &format!("SELECT {COLUMNS} FROM log_entries WHERE id = ?1"),
                [id],
                entry,
            )
            .optional()?
        {
            return Ok(Some(e));
        }
        Ok(
            c.query_row(&format!("{DECISIONS} WHERE d.id = ?1"), [id], decision)
                .optional()?,
        )
    })
}

const DECISIONS: &str = "SELECT d.id, d.question, d.options, d.default_choice, d.answer, d.why,
    d.board_id, d.task_id, d.created_at FROM decisions d JOIN boards b ON b.id = d.board_id";

/// A `decisions` row as an entry: chosen is the answer, else the default it runs on.
fn decision(r: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let question: String = r.get(1)?;
    let options: Vec<String> = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default();
    let chosen = r
        .get::<_, Option<String>>(4)?
        .or(r.get::<_, Option<String>>(3)?);
    let choice = match &chosen {
        Some(c) => format!("{question} -> {c}"),
        None => format!("{question} (open)"),
    };
    Ok(Entry {
        id: r.get(0)?,
        subject: Subject::Repo,
        kind: EntryKind::Decision,
        choice,
        rejected: options
            .into_iter()
            .filter(|o| Some(o) != chosen.as_ref())
            .collect(),
        evidence: r.get::<_, Option<String>>(5)?.into_iter().collect(),
        board_id: r.get(6)?,
        task_id: r.get(7)?,
        metric: None,
        direction: None,
        threshold: None,
        check: None,
        created_by: "decision".into(),
        created_at: r.get(8)?,
        result: None,
        verdict: None,
        lesson: None,
        settled_at: None,
    })
}

/// The repository's entries and decisions, newest first. In thrust's own checkout, also what
/// other repositories recorded about thrust.
pub fn list(
    svc: &Service<'_>,
    repo_root: &str,
    subject: Option<Subject>,
    limit: usize,
) -> Result<Vec<Entry>> {
    let own = is_thrust_checkout(repo_root);
    let n = i64::try_from(limit).unwrap_or(i64::MAX);
    svc.read(|c| {
        let mut out: Vec<Entry> = c
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM log_entries
                 WHERE (repo_root = ?1 OR (?2 AND repo_root LIKE 'other:%'))
                   AND (?3 IS NULL OR subject = ?3) ORDER BY created_at DESC, id LIMIT ?4"
            ))?
            .query_map(
                params![repo_root, own, subject.map(Subject::as_str), n],
                entry,
            )?
            .collect::<std::result::Result<_, _>>()?;
        if subject != Some(Subject::Thrust) {
            let rows: Vec<Entry> = c
                .prepare_cached(&format!(
                    "{DECISIONS} WHERE b.repo_root = ?1 ORDER BY d.created_at DESC, d.id LIMIT ?2"
                ))?
                .query_map(params![repo_root, n], decision)?
                .collect::<std::result::Result<_, _>>()?;
            out.extend(rows);
            out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
            out.truncate(limit);
        }
        Ok(out)
    })
}

/// The repository's entries whose prediction has not been settled, oldest first.
pub fn unsettled(svc: &Service<'_>, repo_root: &str) -> Result<Vec<Entry>> {
    svc.read(|c| {
        Ok(c.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM log_entries
             WHERE repo_root = ?1 AND settled_at IS NULL AND metric IS NOT NULL
             ORDER BY created_at, id"
        ))?
        .query_map([repo_root], entry)?
        .collect::<std::result::Result<_, _>>()?)
    })
}

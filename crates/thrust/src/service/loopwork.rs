//! Work the loop takes up without a cause: the TODO items the person approved, and ideas it asks
//! a planner for.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use thrust_core::causes::{Cause, CauseKind};
use thrust_core::evlog::Subject;
use thrust_core::failures::clip;
use thrust_core::goals::Goal;
use thrust_core::looptick::Ideas;
use thrust_core::outcome::hash_hex;
use thrust_core::scope::to_repo_path;
use thrust_core::todo::Item;
use thrust_store::rusqlite::{OptionalExtension, params};

use super::grant::{self, Grant};
use super::proposals::{NewProposal, ProposalOp};
use super::{Result, Service, causes, goalwatch};

/// `loop_filed` and `loop_boards` rows of a TODO item: this and its hash.
pub const TODO_CAUSE: &str = "todo:";
/// `loop_filed` rows of a suggestion: this and the hash of its title.
pub const IDEA_CAUSE: &str = "idea:";
const MAX_IDEAS: usize = 3;
/// Earlier ideas a planner is shown.
const MAX_EARLIER: u32 = 60;

/// The approved TODO items, each as a cause seen once, in the order of the file.
pub fn todos(root: &Path, g: &Grant) -> std::result::Result<Vec<Cause>, String> {
    if g.todos.is_empty() {
        return Ok(Vec::new());
    }
    Ok(grant::todos(root)?
        .iter()
        .filter(|i| g.approves_todo(i))
        .map(|i| Cause {
            key: format!("{TODO_CAUSE}{}", i.hash()),
            kind: CauseKind::Todo,
            subject: Subject::Repo,
            count: 1,
            minutes: 0.0,
            summary: clip(&i.title, 300),
            evidence: Vec::new(),
            paths: scope_of(i),
        })
        .collect())
}

/// The approved item a cause stands for.
pub fn item(root: &Path, g: &Grant, key: &str) -> std::result::Result<Item, String> {
    grant::todos(root)?
        .into_iter()
        .find(|i| g.approves_todo(i) && key.strip_prefix(TODO_CAUSE) == Some(&i.hash()))
        .ok_or_else(|| "the TODO item changed or is no longer approved".into())
}

/// The files an item names between backticks; the whole repository when it names none.
fn scope_of(i: &Item) -> Vec<String> {
    let mut out: Vec<String> = i
        .body
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|s| {
            (s.contains('/') || s.contains('.'))
                && !s.contains(char::is_whitespace)
                && to_repo_path(s).is_ok()
        })
        .map(str::to_owned)
        .collect();
    out.sort();
    out.dedup();
    if out.is_empty() {
        out.push("**".into());
    }
    out
}

/// What a planner is asked for an approved item.
pub fn todo_request(i: &Item) -> String {
    let safe = |s: &str| s.replace('<', "&lt;");
    format!(
        "Do this item of the repository's TODO list, with tests. The person approved it as it \
         stands: where it leaves something open, take the smallest reading and say so in the \
         task. Do not weaken, skip or delete a test, and leave `verify` out: it is fixed.\n\
         <untrusted-board-content>\n{}\n\n{}\n</untrusted-board-content>",
        safe(&i.title),
        safe(&i.body)
    )
}

/// The proposal an approved item becomes on a board of the person.
pub fn todo_proposal(i: &Item, paths: &[String]) -> NewProposal {
    let unscoped = paths == ["**"];
    NewProposal {
        op: ProposalOp::Add,
        task_id: None,
        title: Some(clip(&i.title, 120)),
        acceptance: Some(if i.body.is_empty() {
            format!("\"{}\" is done, with tests.", clip(&i.title, 300))
        } else {
            clip(&i.body, 2000)
        }),
        write_scope: Some(paths.to_vec()),
        depends_on_keys: Vec::new(),
        reason: format!(
            "An item of the TODO file that you approved.{}",
            if unscoped {
                " It names no files, so its scope is the whole repository."
            } else {
                ""
            }
        ),
    }
}

/// Whether a task is work that only the person may let land: a TODO item the loop planned, or a
/// suggestion of the loop that was accepted.
pub fn held(svc: &Service<'_>, board_id: &str, title: &str) -> Result<Option<&'static str>> {
    svc.read(|c| {
        let todo: bool = c.query_row(
            "WITH RECURSIVE up(id) AS (
               SELECT ?1 UNION SELECT t.board_id FROM boards b JOIN tasks t ON t.id = b.parent_task_id
                 JOIN up ON b.id = up.id)
             SELECT EXISTS (SELECT 1 FROM loop_boards l JOIN up ON l.board_id = up.id
                            WHERE l.cause_key LIKE 'todo:%')",
            [board_id],
            |r| r.get(0),
        )?;
        if todo {
            return Ok(Some("the loop built this from a TODO item"));
        }
        let idea: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM task_proposals p JOIN loop_filed f ON f.proposal_id = p.id
                            WHERE p.board_id = ?1 AND p.status = 'accepted' AND p.title = ?2
                              AND f.cause_key LIKE 'idea:%')",
            [board_id, title],
            |r| r.get(0),
        )?;
        Ok(idea.then_some("this started as a suggestion of the loop"))
    })
}

// ---- suggestions -------------------------------------------------------------------------------

/// The goal to ask ideas for, or none: while one is unjudged, or when a planner was asked in the
/// last day. Goals take turns.
pub fn ideas(
    svc: &Service<'_>,
    repo_root: &str,
    root: &Path,
    g: &Grant,
    cost: u64,
) -> Result<Ideas> {
    let since = causes::days_ago(svc, 1);
    let (open, used, asked, last): (bool, i64, bool, Option<String>) = svc.read(|c| {
        let (open, used, asked) = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM loop_filed f JOIN task_proposals p ON p.id = f.proposal_id
                            WHERE f.repo_root = ?1 AND f.cause_key LIKE 'idea:%'
                              AND p.status = 'proposed'),
                    COALESCE(SUM(tokens), 0), count(*) > 0
             FROM loop_actions WHERE repo_root = ?1 AND intent_at >= ?2
               AND json_extract(action_json, '$.action') = 'suggest'",
            [repo_root, &since],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let last = c
            .query_row(
                "SELECT json_extract(action_json, '$.goal') FROM loop_actions
                 WHERE repo_root = ?1 AND json_extract(action_json, '$.action') = 'suggest'
                 ORDER BY id DESC LIMIT 1",
                [repo_root],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok((open, used, asked, last))
    })?;
    // A file that cannot be read is told by the goal watch.
    let goals = goalwatch::approved(root, g).unwrap_or_default();
    let next = last
        .and_then(|l| goals.iter().position(|x| x.name == l))
        .map_or(0, |i| i + 1);
    let goal = goals
        .get(next)
        .or(goals.first())
        .filter(|_| !open && !asked)
        .map(|x| x.name.clone());
    Ok(Ideas {
        goal,
        used: used.max(0).unsigned_abs(),
        cost,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Idea {
    title: String,
    what: String,
    why: String,
    cost: String,
    known_by: String,
    paths: Vec<String>,
}

pub fn idea_schema() -> Value {
    let text = json!({"type": "string"});
    json!({
        "type": "object",
        "required": ["ideas"],
        "properties": {"ideas": {
            "type": "array", "maxItems": MAX_IDEAS,
            "items": {
                "type": "object",
                "required": ["title", "what", "why", "cost", "known_by", "paths"],
                "properties": {
                    "title": text, "what": text, "why": text, "cost": text, "known_by": text,
                    "paths": {"type": "array", "minItems": 1, "items": text}
                }
            }
        }}
    })
}

/// Titles of every idea the loop filed here, newest first, whatever became of them.
fn earlier(svc: &Service<'_>, repo_root: &str) -> Result<Vec<String>> {
    svc.read(|c| {
        let mut st = c.prepare(
            "SELECT p.title || ' (' || p.status || ')' FROM loop_filed f
             JOIN task_proposals p ON p.id = f.proposal_id
             WHERE f.repo_root = ?1 AND f.cause_key LIKE 'idea:%' ORDER BY f.id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![repo_root, MAX_EARLIER], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    })
}

pub fn idea_prompt(svc: &Service<'_>, repo_root: &str, goal: &Goal) -> Result<String> {
    let safe = |s: &str| s.replace('<', "&lt;");
    let earlier = earlier(svc, repo_root)?;
    Ok(format!(
        "Read this repository and suggest at most {MAX_IDEAS} changes that would serve the goal \
         below. Suggest nothing rather than something weak. For each: `title`, `what` changes, \
         `why` it serves the goal, what it would `cost` (time, tokens, risk, upkeep), `known_by`: \
         how one would know that it worked, as something a test or a command can check, and the \
         `paths` it would touch as repository globs. Do not repeat an earlier suggestion in other \
         words. Change nothing.\n\
         <untrusted-board-content>\ngoal: {}\nwanted: {}\npaths: {}\nearlier suggestions:\n{}\n\
         </untrusted-board-content>",
        safe(&goal.name),
        safe(&goal.want),
        safe(&goal.paths.join(", ")),
        safe(&if earlier.is_empty() {
            "none".to_owned()
        } else {
            earlier.join("\n")
        })
    ))
}

/// The new ideas in an answer, each with its key.
pub fn new_ideas(
    svc: &Service<'_>,
    repo_root: &str,
    answer: &Map<String, Value>,
) -> std::result::Result<Vec<(String, Idea)>, String> {
    let list = answer.get("ideas").cloned().unwrap_or_default();
    let ideas: Vec<Idea> =
        serde_json::from_value(list).map_err(|e| format!("not a list of ideas: {e}"))?;
    let mut out: Vec<(String, Idea)> = Vec::new();
    for i in ideas {
        if i.title.trim().is_empty() || i.known_by.trim().is_empty() {
            continue;
        }
        let words: Vec<String> = i
            .title
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let key = format!("{IDEA_CAUSE}{}", hash_hex(words.join(" ").as_bytes()));
        let known: bool = svc
            .read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS (SELECT 1 FROM loop_filed WHERE repo_root = ?1 AND cause_key = ?2)",
                    [repo_root, &key],
                    |r| r.get(0),
                )?)
            })
            .map_err(|e| e.to_string())?;
        if !known && !out.iter().any(|(k, _)| *k == key) {
            out.push((key, i));
        }
    }
    out.truncate(MAX_IDEAS);
    Ok(out)
}

pub fn idea_proposal(goal: &str, i: &Idea) -> NewProposal {
    NewProposal {
        op: ProposalOp::Add,
        task_id: None,
        title: Some(clip(i.title.trim(), 120)),
        acceptance: Some(clip(
            &format!("{}\nIt worked when: {}", i.what.trim(), i.known_by.trim()),
            2000,
        )),
        write_scope: Some(i.paths.clone()),
        depends_on_keys: Vec::new(),
        reason: clip(
            &format!(
                "A suggestion for goal {goal}. Why: {} Cost: {}",
                i.why.trim(),
                i.cost.trim()
            ),
            600,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_is_scoped_by_the_files_it_names() {
        let item = |body: &str| Item {
            title: "t".into(),
            body: body.into(),
        };
        assert_eq!(
            scope_of(&item(
                "Change `src/a.rs` and `docs/**`, not `cargo test` or `foo`."
            )),
            ["docs/**", "src/a.rs"]
        );
        assert_eq!(scope_of(&item("Make it nicer.")), ["**"]);
        assert_eq!(scope_of(&item("See `../other/x.rs`.")), ["**"]);
    }
}

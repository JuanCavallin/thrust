//! Every session feeds the evidence loop (`service::sessionlog`), with or without a task: the
//! commands that failed, the checks that ran, the edits made while something failed, and the
//! commits. Every error here is logged and loses only the record.

use std::path::Path;

use serde_json::Value;

use super::{Cx, Hook, R, be, classify_command, evidence::Kind, git_out, open_store, str_field};
use crate::gate;
use crate::service::sessionlog::{self as log, Ended, Who};
use crate::service::{Service, learned::relative, memory};

/// What a hook payload says about how a shell call ended.
#[derive(Debug, PartialEq)]
struct End {
    ok: bool,
    exit: Option<i64>,
    output: String,
}

/// `None` when it was interrupted, runs in the background, or the payload does not tell.
fn ended(event: &str, input: &Value) -> Option<End> {
    let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let failure = |text: &str| End {
        ok: false,
        exit: exit_code(text),
        output: text.to_owned(),
    };
    if event == "PostToolUseFailure" {
        if flag(input, "is_interrupt") {
            return None;
        }
        let text = str_field(input, "error")?;
        // Without a status the command never ran: refused by a person or a hook, or timed out.
        return exit_code(text).map(|_| failure(text));
    }
    let r = input.get("tool_response")?;
    if let Some(text) = r.as_str() {
        return exit_code(text).map(|c| End {
            ok: c == 0,
            ..failure(text)
        });
    }
    if flag(r, "interrupted") || r.get("backgroundTaskId").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let part = |k: &str| r.get(k).and_then(Value::as_str);
    let exit = ["exit_code", "exitCode"]
        .iter()
        .find_map(|k| r.get(*k).and_then(Value::as_i64));
    if exit.is_none() && part("stdout").is_none() {
        return None;
    }
    let exit = exit.unwrap_or(0);
    Some(End {
        ok: exit == 0,
        exit: Some(exit),
        output: [part("stdout"), part("stderr"), part("output")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n"),
    })
}

/// The status in a text that starts with `Exit code N`.
fn exit_code(text: &str) -> Option<i64> {
    text.trim_start()
        .strip_prefix("Exit code ")?
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .next()?
        .parse()
        .ok()
}

impl Hook<'_> {
    /// Records a finished shell call. Returns the note for a failure whose fix is known.
    pub(super) fn learn_command(&self, cx: &Cx<'_>) -> Option<String> {
        self.command(cx).unwrap_or_else(|e| {
            self.log(&format!("sessionlog: {e}"));
            None
        })
    }

    fn command(&self, cx: &Cx<'_>) -> R<Option<String>> {
        if !matches!(
            str_field(cx.input, "tool_name"),
            Some("Bash" | "PowerShell")
        ) {
            return Ok(None);
        }
        let Some(command) = cx
            .input
            .get("tool_input")
            .and_then(|t| str_field(t, "command"))
        else {
            return Ok(None);
        };
        let Some(end) = ended(self.event, cx.input) else {
            return Ok(None);
        };
        if !log::learning(cx.toplevel) {
            return Ok(None);
        }
        let unit = unit(cx.svc, cx.session, cx.key)?;
        let who = Who {
            repo_root: cx.key,
            session: cx.session,
            unit: &unit,
        };
        if end.ok
            && classify_command(command) == Some(Kind::Commit)
            && let Some(sha) = git_out(cx.cwd, &["rev-parse", "HEAD"])
        {
            log::record_commit(cx.svc, who, sha.trim()).map_err(be)?;
        }
        let signature = log::record_command(
            cx.svc,
            who,
            command,
            Ended {
                ok: end.ok,
                exit: end.exit,
                ms: cx.input.get("duration_ms").and_then(Value::as_i64),
                output: &end.output,
            },
        )
        .map_err(be)?;
        match signature {
            Some(s) => log::known_fix(cx.svc, who, cx.cwd, &s).map_err(be),
            None => Ok(None),
        }
    }

    /// Records an edited path, if a command of this session is failing. No git process, and no
    /// write otherwise: this runs after every edit.
    pub(super) fn learn_edit(&self, session: &str, cwd: Option<&str>, input: &Value) {
        if let Err(e) = self.edit(session, cwd, input) {
            self.log(&format!("sessionlog: {e}"));
        }
    }

    fn edit(&self, session: &str, cwd: Option<&str>, input: &Value) -> R<()> {
        let path = input
            .get("tool_input")
            .and_then(|t| str_field(t, "file_path"));
        let (Some(cwd), Some(path)) = (cwd, path) else {
            return Ok(());
        };
        let Some((tree, fold)) = gate::discover(Path::new(cwd)) else {
            return Ok(());
        };
        let full = Path::new(cwd).join(path);
        let Some(path) = relative(&full.to_string_lossy(), &tree.toplevel.to_string_lossy()) else {
            return Ok(());
        };
        let Some(store) = open_store(&self.env.db)? else {
            return Ok(());
        };
        if !log::learning(&tree.toplevel) {
            return Ok(());
        }
        let svc = Service::new(&store, fold);
        let unit = unit(&svc, session, &tree.key)?;
        let who = Who {
            repo_root: &tree.key,
            session,
            unit: &unit,
        };
        log::record_edit(&svc, who, &path).map_err(be)
    }

    /// Settles what the session leaves behind.
    pub(super) fn learn_end(&self, svc: &Service<'_>, session: &str) {
        let done = log::close(svc, session)
            .and_then(|repos| repos.iter().try_for_each(|r| log::settle(svc, r)));
        if let Err(e) = done {
            self.log(&format!("sessionlog: {e}"));
        }
    }

    /// The lessons a starting session is shown, or `""`.
    pub(super) fn start_lessons(&self, cx: &Cx<'_>) -> String {
        if !log::learning(cx.toplevel) {
            return String::new();
        }
        let git = thrust_git::Git::new(cx.cwd);
        memory::for_session(cx.svc, &git, cx.key, &log::session_unit(cx.session)).unwrap_or_else(
            |e| {
                self.log(&format!("lessons: {e}"));
                String::new()
            },
        )
    }
}

/// The task the session holds, or the session itself.
fn unit(svc: &Service<'_>, session: &str, key: &str) -> R<String> {
    let held = svc
        .read(|c| crate::service::held_by(c, session, Some(key)))
        .map_err(be)?;
    Ok(held
        .into_iter()
        .next()
        .map_or_else(|| log::session_unit(session), |t| t.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_payload_that_does_not_tell_records_nothing() {
        let post = |r: Value| ended("PostToolUse", &json!({ "tool_response": r }));
        let ok = post(json!({"stdout": "fine", "stderr": "", "interrupted": false})).unwrap();
        assert!(ok.ok && ok.exit == Some(0));
        assert!(!post(json!("Exit code 101\nboom")).unwrap().ok);
        assert_eq!(post(json!("boom")), None);
        assert_eq!(post(json!({"stdout": "", "interrupted": true})), None);
        assert_eq!(post(json!({"stdout": "", "backgroundTaskId": "b1"})), None);
        assert_eq!(ended("PostToolUse", &json!({})), None);
    }

    #[test]
    fn a_refused_or_interrupted_call_is_no_failure() {
        let fail = |v: Value| ended("PostToolUseFailure", &v);
        let e = fail(json!({"error": "Exit code 2\nerror[E0308]"})).unwrap();
        assert!(!e.ok && e.exit == Some(2));
        assert_eq!(fail(json!({"error": "The user doesn't want to"})), None);
        assert_eq!(
            fail(json!({"error": "Exit code 1", "is_interrupt": true})),
            None
        );
    }
}

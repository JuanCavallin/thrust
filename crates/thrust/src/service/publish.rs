//! Opt-in publishing of a task's work to a remote, so it is easy to view.
//!
//! With `publish.remote` set in the main worktree's `.thrust/settings.json` (a remote name, URL
//! or path), `task done` pushes the task branch (and any uncommitted leftovers as a WIP commit),
//! and every checkpoint is pushed as `refs/heads/thrust-wip/<boardShort>/<key>`. Unset, nothing
//! touches the network. Only `thrust/` and `thrust-wip/` refs are ever pushed, never the
//! board's target branch ([`thrust_git::push`]). A push is bounded ([`PUSH_TIMEOUT`]), never
//! prompts, gets no billing key, and its failure never fails `task done` or the runner: it is
//! logged and noted on the task. A board of an unattended run never publishes, whatever the
//! file says: a session could have turned it on.

use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use thrust_git::Git;
use thrust_git::push::{PushRef, push_args, wip_ref};

use super::merge::{board_short, main_worktree};
use super::{Service, Task, WorktreeInfo};
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// The longest one push may take.
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
/// Output kept from a failed push.
const OUTPUT_CAP: usize = 4 * 1024;

/// `publish.remote` from `<main worktree>/.thrust/settings.json`, or `None` (publishing off)
/// when the file, the key or the main worktree is missing.
// Read here as a plain JSON lookup; it can move into the `Settings` struct later.
pub fn remote(git: &Git) -> Option<String> {
    let main = main_worktree(git).ok()?;
    remote_in(&main)
}

/// `publish.remote` (nested `{"publish": {"remote": ..}}` or a flat `"publish.remote"` key) from
/// `root`'s settings file.
pub fn remote_in(root: &Path) -> Option<String> {
    let text = crate::service::settings::read_text(root)?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.pointer("/publish/remote")
        .or_else(|| v.get("publish.remote"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Force-pushes `refs` to `remote`, from the main worktree (so a relative path in the setting
/// means the same as in the settings file). The error is for a log or a note.
pub fn push(git: &Git, remote: &str, refs: &[PushRef], target: Option<&str>) -> Result<(), String> {
    let args = push_args(git, remote, refs, target).map_err(|e| format!("push refused: {e}"))?;
    let cwd = main_worktree(git)
        .ok()
        .unwrap_or_else(|| git.cwd().to_path_buf());
    let mut argv = vec![OsString::from("git")];
    argv.extend(args.into_iter().map(OsString::from));
    let set = [("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect();
    let res = run_bounded(RunSpec {
        argv,
        cwd,
        env: EnvPolicy::StripBilling.with_overrides(set, Vec::new()),
        stdin: None,
        timeout: PUSH_TIMEOUT,
        output_cap: OUTPUT_CAP,
    });
    if res.exit == 0 {
        return Ok(());
    }
    let tail = res.output_tail.trim();
    if res.timed_out {
        Err(format!(
            "git push to {remote} timed out after {}s: {tail}",
            PUSH_TIMEOUT.as_secs()
        ))
    } else {
        Err(format!("git push to {remote} exited {}: {tail}", res.exit))
    }
}

/// After `task done`: pushes the task branch and, when the worktree still holds uncommitted
/// work, a WIP commit of it as the task's `thrust-wip/` ref. Best effort.
pub fn after_done(
    svc: &Service<'_>,
    task: &Task,
    wt: &WorktreeInfo,
    target: Option<&str>,
    session: &str,
) {
    if wt.main || svc.keeps_local(&task.board_id) {
        return;
    }
    let git = Git::new(&wt.worktree);
    let Some(remote) = remote(&git) else {
        return;
    };
    let mut refs = Vec::new();
    if let (Some(branch), Some(head)) = (&wt.branch, &wt.head) {
        refs.push(PushRef {
            src: head.clone(),
            dst: format!("refs/heads/{branch}"),
        });
    }
    let message = format!("WIP: {} leftovers at task done", task.key);
    match thrust_git::snapshot::snapshot(&git, &message) {
        Ok(Some(s)) => refs.push(PushRef {
            src: s.sha,
            dst: wip_ref(&board_short(&task.board_id), &task.key),
        }),
        Ok(None) => {}
        Err(e) => report(
            svc,
            task,
            session,
            &format!("could not save leftovers: {e}"),
        ),
    }
    if refs.is_empty() {
        return;
    }
    if let Err(e) = push(&git, &remote, &refs, target) {
        report(svc, task, session, &e);
    }
}

/// Pushes checkpoint `sha` of `task` as its `thrust-wip/` ref when publishing is on. Best
/// effort.
pub fn checkpoint(svc: &Service<'_>, task: &Task, git: &Git, sha: &str, session: &str) {
    if svc.keeps_local(&task.board_id) {
        return;
    }
    let Some(remote) = remote(git) else {
        return;
    };
    let target = svc
        .get_board(&task.board_id)
        .ok()
        .flatten()
        .and_then(|b| b.target_ref);
    let refs = [PushRef {
        src: sha.to_owned(),
        dst: wip_ref(&board_short(&task.board_id), &task.key),
    }];
    if let Err(e) = push(git, &remote, &refs, target.as_deref()) {
        report(svc, task, session, &e);
    }
}

/// Logs a publish failure and notes it on the task.
fn report(svc: &Service<'_>, task: &Task, session: &str, msg: &str) {
    let msg = format!("publish: {msg}");
    crate::hooks::log_error(svc.store().path(), "publish", &msg);
    let _ = svc.note(&task.id, session, &msg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::setup::SETTINGS_FILE;

    #[test]
    fn the_remote_is_read_from_the_settings_file() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(remote_in(d.path()), None, "no file");
        std::fs::create_dir_all(d.path().join(".thrust")).unwrap();
        let write = |s: &str| std::fs::write(d.path().join(SETTINGS_FILE), s).unwrap();
        write("{\"mode\":\"worktree\"}");
        assert_eq!(remote_in(d.path()), None, "no key");
        write("{\"publish\":{\"remote\":\" origin \"}}");
        assert_eq!(remote_in(d.path()).as_deref(), Some("origin"));
        write("{\"publish.remote\":\"../bare\"}");
        assert_eq!(remote_in(d.path()).as_deref(), Some("../bare"));
        write("{\"publish\":{\"remote\":\"\"}}");
        assert_eq!(remote_in(d.path()), None, "empty is off");
        write("not json");
        assert_eq!(remote_in(d.path()), None);
    }
}

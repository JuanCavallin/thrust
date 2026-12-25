//! The integration branch: the one remote branch the person let thrust push landed work to.
//!
//! The permission is part of the person's grant (`service::grant`), so no repository file can
//! give it. After a merge queue landing on the main branch, [`after_landing`] pushes that commit
//! there. It is its own path, apart from `publish.remote`: never forced, no hooks, one branch
//! ref, never the remote's default branch. A push that fails changes nothing about the landing;
//! `thrust loop status` names it and the next landing tries again.

use std::ffi::OsString;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thrust_core::outcome::hash_hex;
use thrust_git::Git;
use thrust_store::rusqlite::{OptionalExtension, params};

use super::grant;
use super::landings::main_tip;
use super::publish::PUSH_TIMEOUT;
use super::{Result, Service};
use crate::proc::{EnvPolicy, RunSpec, run_bounded};

/// Output kept of one git command.
const OUTPUT_CAP: usize = 16 * 1024;

/// Where landed work goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushTarget {
    pub remote: String,
    pub branch: String,
    /// Hash of the remote's push address when the person allowed it: another address under the
    /// same name is not what they allowed. The address itself may hold a password.
    pub address: String,
}

impl PushTarget {
    pub fn name(&self) -> String {
        format!("{}/{}", self.remote, self.branch)
    }
}

/// Why `branch` may never be pushed to, given the remote's default branch.
pub fn refused(branch: &str, default: Option<&str>) -> Option<String> {
    let is = |b: &str| b.eq_ignore_ascii_case(branch);
    if is("main") || is("master") {
        Some(format!("{branch} is a main branch"))
    } else if default.is_some_and(is) {
        Some(format!("{branch} is the remote's default branch"))
    } else {
        None
    }
}

/// Splits `<remote>/<branch>` by the remotes that exist; a remote's name may hold a slash.
fn split<'a>(text: &'a str, remotes: &[String]) -> Option<(&'a str, &'a str)> {
    remotes
        .iter()
        .filter_map(|r| Some((r.len(), text.strip_prefix(r.as_str())?.strip_prefix('/')?)))
        .max_by_key(|(n, _)| *n)
        .map(|(n, branch)| (&text[..n], branch))
        .filter(|(r, b)| !r.starts_with('-') && !b.is_empty())
}

/// Checks what the person typed after `--push` against the repository and the remote.
pub fn target(root: &Path, text: &str) -> std::result::Result<PushTarget, String> {
    let git = Git::new(root);
    let remotes: Vec<String> = git
        .run(&["remote"])
        .map_err(|e| e.to_string())?
        .text()
        .lines()
        .map(|l| l.trim().to_owned())
        .collect();
    let (remote, branch) = split(text, &remotes)
        .ok_or_else(|| format!("--push takes <remote>/<branch>; no remote matches {text}"))?;
    if branch.starts_with("refs/") || branch.starts_with('-') {
        return Err("--push takes a plain branch name".into());
    }
    git.run(&["check-ref-format", &format!("refs/heads/{branch}")])
        .map_err(|_| format!("{branch} is not a branch name"))?;
    let urls = push_urls(&git, remote)?;
    not_a_main_branch(root, &urls, branch)?;
    Ok(PushTarget {
        remote: remote.to_owned(),
        branch: branch.to_owned(),
        address: address(&urls),
    })
}

/// Every address a push to `remote` goes to, one per line. They can differ from where it fetches.
fn push_urls(git: &Git, remote: &str) -> std::result::Result<String, String> {
    let urls = git
        .run(&["remote", "get-url", "--push", "--all", remote])
        .map_err(|_| format!("no remote {remote}"))?;
    Ok(urls.text().trim().to_owned())
}

fn address(urls: &str) -> String {
    hash_hex(urls.as_bytes())
}

/// Refuses `branch` when it is a main branch anywhere a push would reach.
fn not_a_main_branch(root: &Path, urls: &str, branch: &str) -> std::result::Result<(), String> {
    for url in urls.lines() {
        if let Some(why) = refused(branch, default_branch(root, url.trim())?.as_deref()) {
            return Err(why);
        }
    }
    Ok(())
}

/// The branch the `HEAD` at `url` names, asked of the remote itself. `None`: an empty remote.
fn default_branch(root: &Path, url: &str) -> std::result::Result<Option<String>, String> {
    let out = network(root, &["ls-remote", "--symref", "--", url, "HEAD"])?;
    Ok(out.lines().find_map(|l| {
        let name = l.strip_prefix("ref: refs/heads/")?;
        Some(name.split('\t').next()?.to_owned())
    }))
}

/// One git command that talks to a remote: bounded, no prompt, no billing key.
fn network(root: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let set = [("GIT_TERMINAL_PROMPT", "0"), ("GCM_INTERACTIVE", "never")]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let res = run_bounded(RunSpec {
        argv: std::iter::once("git")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect(),
        cwd: root.to_path_buf(),
        env: EnvPolicy::StripBilling.with_overrides(set.to_vec(), Vec::new()),
        stdin: None,
        timeout: PUSH_TIMEOUT,
        output_cap: OUTPUT_CAP,
    });
    if res.timed_out {
        Err(format!(
            "git {} timed out after {}s",
            args[0],
            PUSH_TIMEOUT.as_secs()
        ))
    } else if res.exit != 0 {
        let tail = res.output_tail.trim();
        Err(format!("git {} exited {}: {tail}", args[0], res.exit))
    } else {
        Ok(res.output_tail)
    }
}

/// Pushes `sha` to the allowed branch as a fast-forward.
fn push(root: &Path, to: &PushTarget, sha: &str) -> std::result::Result<(), String> {
    let urls = push_urls(&Git::new(root), &to.remote)?;
    if address(&urls) != to.address {
        return Err(format!(
            "the address of {} changed since you allowed it; allow it again",
            to.remote
        ));
    }
    not_a_main_branch(root, &urls, &to.branch)?;
    network(
        root,
        &[
            "push",
            "--no-verify",
            "--no-force",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &to.remote,
            &format!("{sha}:refs/heads/{}", to.branch),
        ],
    )
    .map(drop)
}

/// After the merge queue landed `sha`: pushes it when the person allowed a branch and it is on
/// the main branch. Best effort; the outcome is kept for `loop status`.
pub fn after_landing(svc: &Service<'_>, home: &Path, repo_root: &str, sha: &str) {
    let log = |msg: String| crate::hooks::log_error(svc.store().path(), "integration", &msg);
    let to = match grant::load(home, repo_root) {
        Ok(g) => match g.and_then(|g| g.push) {
            Some(t) => t,
            None => return,
        },
        Err(e) => return log(e),
    };
    let git = Git::new(repo_root);
    // A board may target another branch; only the main branch was allowed out.
    let on_main = main_tip(&git)
        .ok()
        .flatten()
        .is_some_and(|tip| thrust_git::worktree::is_ancestor(&git, sha, &tip).unwrap_or(false));
    if !on_main {
        return;
    }
    let error = push(Path::new(repo_root), &to, sha).err();
    if let Some(e) = &error {
        log(format!("push to {}: {e}", to.name()));
    }
    let kept = svc.tx(|tx| {
        tx.execute(
            "INSERT INTO loop_push(repo_root, target, sha, error, at) VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(repo_root) DO UPDATE SET target = excluded.target, sha = excluded.sha, \
               error = excluded.error, at = excluded.at",
            params![repo_root, to.name(), sha, error, tx.now()],
        )?;
        Ok(())
    });
    if let Err(e) = kept {
        log(e.to_string());
    }
}

/// The last push of this repository, `null` when there was none.
pub fn last(svc: &Service<'_>, repo_root: &str) -> Result<Value> {
    svc.read(|c| {
        Ok(c.query_row(
            "SELECT target, sha, error, at FROM loop_push WHERE repo_root = ?1",
            [repo_root],
            |r| {
                Ok(json!({
                    "target": r.get::<_, String>(0)?, "sha": r.get::<_, String>(1)?,
                    "error": r.get::<_, Option<String>>(2)?, "at": r.get::<_, String>(3)?,
                }))
            },
        )
        .optional()?
        .unwrap_or(Value::Null))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_branches_are_refused_in_any_case() {
        for b in ["main", "Main", "master", "MASTER"] {
            assert!(refused(b, None).is_some(), "{b}");
        }
        assert!(refused("trunk", Some("trunk")).is_some());
        assert!(refused("Trunk", Some("trunk")).is_some());
        assert_eq!(refused("agents", Some("trunk")), None);
    }

    #[test]
    fn the_longest_remote_name_wins() {
        let remotes = ["origin".to_owned(), "origin/eu".to_owned()];
        assert_eq!(split("origin/work", &remotes), Some(("origin", "work")));
        assert_eq!(split("origin/eu/a/b", &remotes), Some(("origin/eu", "a/b")));
        assert_eq!(split("other/work", &remotes), None);
        assert_eq!(split("origin/", &remotes), None);
        assert_eq!(split("origin", &remotes), None);
    }
}

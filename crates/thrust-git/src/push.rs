//! The arguments of a push of thrust's own refs. Only `refs/heads/thrust/...` (task branches)
//! and `refs/heads/thrust-wip/...` (checkpoints) may be pushed, never a board's target branch,
//! always forced (thrust owns those refs and rewrites them), with no hook run.
//!
//! The push itself runs elsewhere (bounded, with a cleaned environment and no prompt); this
//! module only builds and checks what it is told to push.

use crate::{Git, GitError, validate_rev};

/// Prefixes a pushed destination must have.
pub const PUSHABLE: [&str; 2] = ["refs/heads/thrust/", "refs/heads/thrust-wip/"];

/// One ref to push: `src` (a sha or local ref) to `dst` (a full `refs/heads/...` name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRef {
    pub src: String,
    pub dst: String,
}

/// Where a task's checkpoint shows on a remote: `refs/heads/thrust-wip/<boardShort>/<key>`.
pub fn wip_ref(board_short: &str, key: &str) -> String {
    format!("refs/heads/thrust-wip/{board_short}/{key}")
}

/// `git` arguments (after the program) that force-push `refs` to `remote` without running any
/// hook. Refused: an empty remote or one that looks like an option, a destination outside
/// [`PUSHABLE`], and the board's `target` branch (`main` or `refs/heads/main`).
pub fn push_args(
    git: &Git,
    remote: &str,
    refs: &[PushRef],
    target: Option<&str>,
) -> Result<Vec<String>, GitError> {
    let remote_ok = !remote.trim().is_empty()
        && !remote.starts_with('-')
        && !remote.chars().any(|c| c == '\0' || c == '\n' || c == '\r');
    if !remote_ok {
        return Err(GitError::InvalidRev(remote.to_owned()));
    }
    if refs.is_empty() {
        return Err(GitError::InvalidRev("nothing to push".to_owned()));
    }
    let target = target.map(|t| {
        if t.starts_with("refs/") {
            t.to_owned()
        } else {
            format!("refs/heads/{t}")
        }
    });
    let mut specs = Vec::with_capacity(refs.len());
    for r in refs {
        validate_rev(&r.src)?;
        validate_rev(&r.dst)?;
        let pushable = PUSHABLE
            .iter()
            .any(|p| r.dst.starts_with(p) && r.dst.len() > p.len());
        if !pushable || target.as_deref() == Some(r.dst.as_str()) || r.dst.contains(':') {
            return Err(GitError::InvalidRev(r.dst.clone()));
        }
        specs.push(format!("+{}:{}", r.src, r.dst));
    }
    // `Git` runs every call with `core.hooksPath` set to an empty directory of its own; asking
    // git for the value gives that directory, so the push runs no hook either (`--no-verify`
    // alone skips only pre-push).
    let hooks = git.run(&["config", "--get", "core.hooksPath"])?.text();
    let mut args = vec![
        "-c".to_owned(),
        format!("core.hooksPath={hooks}"),
        "push".to_owned(),
        "--no-verify".to_owned(),
        "--porcelain".to_owned(),
        "--".to_owned(),
        remote.to_owned(),
    ];
    args.extend(specs);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git() -> (tempfile::TempDir, Git) {
        let d = tempfile::tempdir().unwrap();
        let git = Git::new(d.path());
        git.run(&["init", "-q"]).unwrap();
        (d, git)
    }

    fn r(src: &str, dst: &str) -> PushRef {
        PushRef {
            src: src.into(),
            dst: dst.into(),
        }
    }

    #[test]
    fn builds_a_forced_hookless_push() {
        let (_d, g) = git();
        let args = push_args(
            &g,
            "origin",
            &[
                r("abc", "refs/heads/thrust/b1/k"),
                r("def", &wip_ref("b1", "k")),
            ],
            Some("main"),
        )
        .unwrap();
        assert!(args[1].starts_with("core.hooksPath="), "{args:?}");
        assert!(args[1].len() > "core.hooksPath=".len(), "{args:?}");
        assert_eq!(
            &args[2..],
            [
                "push",
                "--no-verify",
                "--porcelain",
                "--",
                "origin",
                "+abc:refs/heads/thrust/b1/k",
                "+def:refs/heads/thrust-wip/b1/k"
            ]
        );
    }

    #[test]
    fn refuses_other_refs_the_target_and_option_remotes() {
        let (_d, g) = git();
        let ok = [r("abc", "refs/heads/thrust/b/k")];
        assert!(push_args(&g, "-x", &ok, None).is_err());
        assert!(push_args(&g, "", &ok, None).is_err());
        assert!(push_args(&g, "o", &[], None).is_err());
        for dst in [
            "refs/heads/main",
            "refs/heads/thrust/",
            "refs/tags/thrust/x",
            "refs/heads/thrust-wipe/x",
            "refs/heads/thrust/x:y",
        ] {
            assert!(push_args(&g, "o", &[r("abc", dst)], None).is_err(), "{dst}");
        }
        assert!(push_args(&g, "o", &[r("-f", "refs/heads/thrust/x")], None).is_err());
        assert!(
            push_args(&g, "o", &ok, Some("thrust/b/k")).is_err(),
            "never the target"
        );
    }
}

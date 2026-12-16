//! `thrust setup`: report the repo's stack, verify command, Claude assets, tool versions and
//! architecture summary with plugin recommendations (`--json` writes nothing); `--write` writes
//! `.thrust/settings.json` and `.thrust/architecture.md` (`--force` over edited files,
//! `--skills` also the generated skills). Never opens or creates the board DB; no network.
//!
//! Contract stub: the arguments parse here; the command is filled by task `setup-cli`.

use thrust_core::setup::{Approval, IntakeAnswers, Mode};

use crate::cli::*;

/// `thrust setup`'s parsed command line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::cli) struct SetupArgs {
    pub json: bool,
    pub write: bool,
    pub force: bool,
    pub skills: bool,
    /// Leave the intake questions out of the report (workers, headless runs).
    pub no_intake: bool,
    pub answers: IntakeAnswers,
}

impl SetupArgs {
    pub(in crate::cli) fn parse(a: &Args) -> Result<SetupArgs, CliError> {
        if a.pos.len() > 1 {
            return Err(usage(format!(
                "setup takes no arguments: {}",
                a.pos[1..].join(" ")
            )));
        }
        let write = a.has("write");
        for f in ["force", "skills"] {
            if a.has(f) && !write {
                return Err(usage(format!("--{f} needs --write")));
            }
        }
        let mode = match a.value("mode") {
            None => None,
            Some("shared") => Some(Mode::Shared),
            Some("worktree") => Some(Mode::Worktree),
            Some(m) => return Err(usage(format!("--mode is shared or worktree, not {m}"))),
        };
        let approval = match a.value("approval") {
            None => None,
            Some("auto") => Some(Approval::Auto),
            Some("manual") => Some(Approval::Manual),
            Some(v) => return Err(usage(format!("--approval is auto or manual, not {v}"))),
        };
        let workers = match a.value("workers") {
            None => None,
            Some(w) if workers_ok(w) => Some(w.to_owned()),
            Some(w) => {
                return Err(usage(format!(
                    "--workers is auto, auto:N or N (N > 0), not {w}"
                )));
            }
        };
        Ok(SetupArgs {
            json: a.has("json"),
            write,
            force: a.has("force"),
            skills: a.has("skills"),
            no_intake: a.has("no-intake"),
            answers: IntakeAnswers {
                mode,
                approval,
                workers,
            },
        })
    }
}

/// `auto`, `auto:N` or `N` with N a positive integer.
fn workers_ok(w: &str) -> bool {
    let positive = |n: &str| n.parse::<u32>().is_ok_and(|n| n > 0);
    w == "auto" || w.strip_prefix("auto:").is_some_and(positive) || positive(w)
}

impl Cx {
    pub(in crate::cli) fn setup(&self, e: &Emit) -> Out {
        let args = SetupArgs::parse(&self.a)?;
        let _ = (e, args);
        Err(usage("NOT_IMPLEMENTED: setup (task setup-cli)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn parse(a: &[&str]) -> Result<SetupArgs, CliError> {
        SetupArgs::parse(&Args::parse(&argv(a)).map_err(CliError::from)?)
    }

    fn usage_text(r: Result<(String, i32), CliError>) -> String {
        match r {
            Err(CliError::Usage(m)) => m,
            other => panic!("expected a usage error, got {other:?}"),
        }
    }

    /// The board DB the test must not create: a fresh scratch path, checked after.
    fn no_db_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("thrust-setup-stub-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn setup_json_stub_parses_and_answers_not_implemented() {
        let dir = no_db_dir();
        let m = usage_text(exec(&dir, &argv(&["setup", "--json"])));
        assert!(m.starts_with("NOT_IMPLEMENTED: setup"), "{m}");
        let m = usage_text(exec(
            &dir,
            &argv(&[
                "setup",
                "--write",
                "--force",
                "--skills",
                "--no-intake",
                "--session",
                "s1",
            ]),
        ));
        assert!(m.starts_with("NOT_IMPLEMENTED: setup"), "{m}");
        // Nothing written in the repo directory.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_stub_args_parse() {
        let s = parse(&[
            "setup",
            "--json",
            "--write",
            "--force",
            "--skills",
            "--no-intake",
            "--mode",
            "shared",
            "--approval",
            "manual",
            "--workers",
            "auto:2",
        ])
        .unwrap();
        assert!(s.json && s.write && s.force && s.skills && s.no_intake);
        assert_eq!(
            s.answers,
            IntakeAnswers {
                mode: Some(Mode::Shared),
                approval: Some(Approval::Manual),
                workers: Some("auto:2".into()),
            }
        );
        assert_eq!(parse(&["setup"]).unwrap(), SetupArgs::default());
    }

    #[test]
    fn setup_stub_refuses_bad_args() {
        for (a, want) in [
            (&["setup", "--force"][..], "--force needs --write"),
            (&["setup", "--skills"], "--skills needs --write"),
            (&["setup", "now"], "setup takes no arguments: now"),
            (
                &["setup", "--mode", "x"],
                "--mode is shared or worktree, not x",
            ),
            (
                &["setup", "--approval", "x"],
                "--approval is auto or manual, not x",
            ),
            (
                &["setup", "--workers", "0"],
                "--workers is auto, auto:N or N (N > 0), not 0",
            ),
            (
                &["setup", "--workers", "auto:"],
                "--workers is auto, auto:N or N (N > 0), not auto:",
            ),
        ] {
            match parse(a) {
                Err(CliError::Usage(m)) => assert_eq!(m, want),
                other => panic!("{a:?}: {other:?}"),
            }
        }
    }
}

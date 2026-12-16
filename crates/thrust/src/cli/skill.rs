//! `thrust skill lint <path>...`: lint skill files (frontmatter, size limit, repo text only
//! inside the untrusted block); exit 1 on any problem. Never opens the board DB.
//!
//! Contract stub: the arguments parse here; the command is filled by task `skill-lint`.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn skill(&self, e: &Emit, cmd: &str) -> Out {
        match cmd {
            "lint" => self.skill_lint(e),
            "" => Err(usage("missing skill command: lint")),
            other => Err(usage(format!("unknown command: skill {other}"))),
        }
    }

    fn skill_lint(&self, e: &Emit) -> Out {
        let paths = skill_lint_paths(&self.a)?;
        let _ = (e, paths);
        Err(usage("NOT_IMPLEMENTED: skill lint (task skill-lint)"))
    }
}

/// The files to lint: every positional after `skill lint`, at least one.
pub(in crate::cli) fn skill_lint_paths(a: &Args) -> Result<Vec<String>, CliError> {
    let paths = a.pos.get(2..).unwrap_or_default().to_vec();
    if paths.is_empty() {
        return Err(usage("missing skill path"));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn usage_text(a: &[&str]) -> String {
        match exec(&std::env::temp_dir(), &argv(a)) {
            Err(CliError::Usage(m)) => m,
            other => panic!("expected a usage error, got {other:?}"),
        }
    }

    #[test]
    fn skill_lint_stub_parses_and_answers_not_implemented() {
        let a = Args::parse(&argv(&["skill", "lint", "a/SKILL.md", "b/SKILL.md"])).unwrap();
        assert_eq!(skill_lint_paths(&a).unwrap(), ["a/SKILL.md", "b/SKILL.md"]);
        assert!(
            usage_text(&["skill", "lint", "x/SKILL.md", "--json"])
                .starts_with("NOT_IMPLEMENTED: skill lint")
        );
        assert_eq!(usage_text(&["skill", "lint"]), "missing skill path");
        assert_eq!(usage_text(&["skill"]), "missing skill command: lint");
        assert_eq!(usage_text(&["skill", "fix"]), "unknown command: skill fix");
    }
}

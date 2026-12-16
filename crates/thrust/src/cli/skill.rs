//! `thrust skill lint <path>...`: lint skill files (frontmatter, size limit, repo text only
//! inside the untrusted block); exit 1 on any problem. Never opens the board DB.
//!
//! Each problem prints as `<path>:<line>: <CODE>: <message>`, the path as given (relative to
//! the working directory). A file that cannot be read, is over [`READ_CAP`] or is not UTF-8 is
//! an `UNREADABLE` problem at line 0. `--json` prints `{"pass", "problems": [{path, line, code,
//! message}]}`.

use std::io::Read;

use thrust_core::setup::lint_skill;

use crate::cli::*;

/// The most bytes read from one skill file; the lint's own size cap is far below this.
const READ_CAP: u64 = 1024 * 1024;

#[derive(Serialize)]
struct Problem {
    path: String,
    line: usize,
    code: String,
    message: String,
}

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
        let mut problems = Vec::new();
        for path in &paths {
            let unreadable = |message: String| Problem {
                path: path.clone(),
                line: 0,
                code: "UNREADABLE".to_owned(),
                message,
            };
            match read_skill(&self.cwd.join(path)) {
                Ok(text) => problems.extend(lint_skill(&text).into_iter().map(|p| {
                    Problem {
                        path: path.clone(),
                        line: p.line,
                        code: serde_json::to_value(p.code)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .unwrap_or_default(),
                        message: p.message,
                    }
                })),
                Err(m) => problems.push(unreadable(m)),
            }
        }
        let pass = problems.is_empty();
        let value = json!({"pass": pass, "problems": problems});
        let n = paths.len();
        e.with(
            &value,
            || {
                if pass {
                    format!("{n} skill file{} pass", if n == 1 { "" } else { "s" })
                } else {
                    problems
                        .iter()
                        .map(|p| format!("{}:{}: {}: {}", p.path, p.line, p.code, p.message))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            },
            if pass { 0 } else { 1 },
        )
    }
}

/// Reads at most [`READ_CAP`] bytes of a skill file as UTF-8.
fn read_skill(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("cannot read: {e}"))?;
    let mut bytes = Vec::new();
    file.take(READ_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read: {e}"))?;
    if bytes.len() as u64 > READ_CAP {
        return Err(format!("over {READ_CAP} bytes, not read"));
    }
    String::from_utf8(bytes).map_err(|e| {
        format!(
            "not UTF-8 (first bad byte at offset {})",
            e.utf8_error().valid_up_to()
        )
    })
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
    fn skill_lint_parses_its_paths() {
        let a = Args::parse(&argv(&["skill", "lint", "a/SKILL.md", "b/SKILL.md"])).unwrap();
        assert_eq!(skill_lint_paths(&a).unwrap(), ["a/SKILL.md", "b/SKILL.md"]);
        assert_eq!(usage_text(&["skill", "lint"]), "missing skill path");
        assert_eq!(usage_text(&["skill"]), "missing skill command: lint");
        assert_eq!(usage_text(&["skill", "fix"]), "unknown command: skill fix");
    }

    #[test]
    fn unreadable_files_are_problems_not_panics() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bad.md"), b"---\xff\n").unwrap();
        let out = exec(
            dir.path(),
            &argv(&["skill", "lint", "bad.md", "missing.md"]),
        )
        .unwrap();
        assert_eq!(out.1, 1);
        let lines: Vec<&str> = out.0.lines().collect();
        assert_eq!(lines.len(), 2, "{}", out.0);
        assert!(
            lines[0].starts_with("bad.md:0: UNREADABLE: not UTF-8"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("missing.md:0: UNREADABLE: cannot read"),
            "{}",
            lines[1]
        );
    }
}

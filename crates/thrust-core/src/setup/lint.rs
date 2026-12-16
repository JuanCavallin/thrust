//! Skill-file lint: frontmatter, size limit and untrusted quoting (task `skill-lint`).

use super::{SkillCode, SkillProblem};

/// Lint a skill file's text; empty when it passes.
/// Stub: filled by `skill-lint`; fails every skill.
pub fn lint_skill(text: &str) -> Vec<SkillProblem> {
    let _ = text;
    vec![SkillProblem {
        line: 0,
        code: SkillCode::NotImplemented,
        message: "NOT_IMPLEMENTED: lint_skill (task skill-lint)".to_owned(),
    }]
}

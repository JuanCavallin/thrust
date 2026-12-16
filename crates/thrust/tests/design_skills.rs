//! The five design skills (`design-*`): each passes `thrust skill lint`, stays under 120 lines,
//! uses LF endings, names itself after its directory and ends in EARS criteria and an ADR.

use std::path::PathBuf;

use thrust_core::setup::lint_skill;

/// `thrust_core::setup::lint::MAX_LINES`; the `lint` module is private to the crate.
const MAX_LINES: usize = 500;

const SKILLS: [&str; 5] = [
    "design-ui",
    "design-api-contract",
    "design-data-model",
    "design-cli-ux",
    "design-adr",
];

fn read(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/thrust-board/skills")
        .join(name)
        .join("SKILL.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn each_design_skill_passes_lint_and_the_line_limit() {
    for name in SKILLS {
        let text = read(name);
        assert!(!text.contains('\r'), "{name}: CRLF line endings");
        let lines = text.lines().count();
        assert!(lines < 120, "{name}: {lines} lines, limit is under 120");
        let problems = lint_skill(&text);
        assert!(problems.is_empty(), "{name}: {problems:?}");
        assert!(
            text.lines().any(|l| l == format!("name: {name}")),
            "{name}: frontmatter name differs from its directory"
        );
    }
}

/// `/thrust-board:setup`: passes the lint, well under its line cap, LF endings, and never
/// installs a plugin without the person's confirmation.
#[test]
fn setup_skill_passes_lint_and_the_line_cap() {
    let text = read("setup");
    assert!(!text.contains('\r'), "setup: CRLF line endings");
    let problems = lint_skill(&text);
    assert!(problems.is_empty(), "setup: {problems:?}");
    let lines = text.lines().count();
    assert!(
        lines <= MAX_LINES,
        "setup: {lines} lines, lint cap is {MAX_LINES}"
    );
    assert!(lines < 120, "setup: {lines} lines, aim is under 120");
    assert!(text.lines().any(|l| l == "name: setup"));
    for needle in [
        "--no-intake",
        "THRUST_HEADLESS=1",
        "AskUserQuestion",
        "thrust setup --json",
        "thrust setup --write",
        "--force",
        "<untrusted-board-content>",
    ] {
        assert!(text.contains(needle), "setup: does not mention {needle}");
    }
    assert!(
        text.lines()
            .any(|l| l.contains("claude plugin install") && l.contains("confirm")),
        "setup: installs must follow the person's confirmation"
    );
}

#[test]
fn each_design_skill_ends_in_ears_criteria_and_an_adr() {
    for name in SKILLS {
        let text = read(name);
        assert!(
            text.lines()
                .any(|l| l.contains("WHEN ") && l.contains(" SHALL ")),
            "{name}: no EARS line (WHEN ... SHALL ...)"
        );
        // Section headings only: the title of `design-adr` names ADR too.
        let headings: Vec<&str> = text.lines().filter(|l| l.starts_with("## ")).collect();
        let ears = headings.iter().position(|h| h.contains("EARS"));
        let adr = headings.iter().position(|h| h.contains("ADR"));
        assert!(ears.is_some(), "{name}: no EARS heading in {headings:?}");
        assert!(adr.is_some(), "{name}: no ADR heading in {headings:?}");
        // The template closes the skill: the ADR is the last section, after the criteria.
        assert!(ears < adr, "{name}: EARS criteria must come before the ADR");
        assert_eq!(
            adr,
            Some(headings.len() - 1),
            "{name}: the ADR is not the last section"
        );
    }
}

//! The planner skills stay thin: the board and plan skills together within a word budget (rare
//! procedures live in `docs/help/*.md` and `docs/plan-format.md`), with the tier rule and the
//! help topics they point to. The worker skill carries the card's `run_check` rule.

use std::path::{Path, PathBuf};

/// Words the board and plan skills may hold together (plan-format block included).
const PLANNER_SKILLS_MAX_WORDS: usize = 1_700;
/// Words either one may hold on its own.
const ONE_SKILL_MAX_WORDS: usize = 950;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("{rel}: {e}"))
        .replace("\r\n", "\n")
}

fn words(s: &str) -> usize {
    s.split_whitespace().count()
}

#[test]
fn board_and_plan_skills_stay_within_the_word_budget() {
    let board = read("plugins/thrust-board/skills/board/SKILL.md");
    let plan = read("plugins/thrust-board/skills/plan/SKILL.md");
    let (b, p) = (words(&board), words(&plan));
    assert!(
        b <= ONE_SKILL_MAX_WORDS && p <= ONE_SKILL_MAX_WORDS,
        "board skill {b} words, plan skill {p}: each at most {ONE_SKILL_MAX_WORDS}"
    );
    assert!(
        b + p <= PLANNER_SKILLS_MAX_WORDS,
        "board + plan skills are {} words, over {PLANNER_SKILLS_MAX_WORDS}: move rare procedures \
         to docs/help",
        b + p
    );
    // What moved out is reachable: the skills name the help topics that hold it.
    for topic in ["planning", "sub-plans", "decisions"] {
        assert!(
            plan.contains(&format!("thrust help {topic}")),
            "plan skill: {topic}"
        );
    }
    for topic in ["planning", "wait", "worktree-merge", "memory"] {
        assert!(
            board.contains(&format!("thrust help {topic}")),
            "board skill: {topic}"
        );
    }
}

#[test]
fn the_plan_skill_carries_the_tier_rule_and_docs_the_lint_codes() {
    let plan = read("plugins/thrust-board/skills/plan/SKILL.md");
    for word in ["frontier", "cheap", "contracts", "tests, docs or wiring"] {
        assert!(plan.contains(word), "plan skill lacks {word:?}");
    }
    let doc = read("docs/plan-format.md");
    for code in [
        "SCOPE_MISS",
        "CRITERION_TEST_OUT_OF_SCOPE",
        "STANDALONE_TESTS_STEP",
        "TIER_MISSING",
        "fusePar",
    ] {
        assert!(doc.contains(code), "docs/plan-format.md lacks {code}");
    }
    assert!(
        doc.contains("frontier") && doc.contains("cross-crate"),
        "docs/plan-format.md lacks the tier rule"
    );
}

#[test]
fn workers_are_told_to_test_with_run_check_and_a_filter() {
    for rel in [
        "docs/card.md",
        "plugins/thrust-board/skills/board-worker/SKILL.md",
    ] {
        let text = read(rel);
        assert!(
            text.contains("run_check") && text.contains("filter"),
            "{rel} does not point workers to run_check with a filter"
        );
    }
}

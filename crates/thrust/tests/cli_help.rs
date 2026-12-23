//! `thrust help <topic>` and the session card: `docs/card.md` and `docs/help/*.md` are the single
//! source, every topic prints without opening the DB, the card stays within its budget and
//! carries the worker's output and testing rules, and the board-worker skill stays thin.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TOPICS: &[&str] = &[
    "planning",
    "worktree-merge",
    "decisions",
    "sub-plans",
    "memory",
    "wait",
    "report",
    "loop",
];
/// 400 tokens at 4 chars each.
const CARD_MAX_CHARS: usize = 1600;
const WORKER_SKILL_MAX_WORDS: usize = 350;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel))
        .unwrap_or_else(|e| panic!("{rel}: {e}"))
        .replace("\r\n", "\n")
}

fn thrust(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(dir)
        .env("THRUST_BOARD_DB", dir.join("board.sqlite"))
        .env("HOME", dir)
        .env("USERPROFILE", dir)
        .output()
        .unwrap()
}

fn help(dir: &Path, topic: &str) -> String {
    let o = thrust(dir, &["help", topic]);
    assert!(o.status.success(), "help {topic}: {o:?}");
    String::from_utf8(o.stdout).unwrap().replace("\r\n", "\n")
}

/// `docs/card.md` as sessions see it: without its comment lines.
fn card_source() -> String {
    read("docs/card.md")
        .lines()
        .filter(|l| !l.trim_start().starts_with("<!--"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn every_topic_prints_its_doc_without_opening_the_db() {
    let d = tempfile::tempdir().unwrap();
    for topic in TOPICS {
        let doc = read(&format!("docs/help/{topic}.md"));
        let out = help(d.path(), topic);
        assert!(out.contains(doc.trim_end()), "help {topic}:\n{out}");
    }
    // Every docs/help file is a topic, and `thrust help` lists them all.
    let mut files: Vec<String> = std::fs::read_dir(root().join("docs/help"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    files.sort();
    let mut topics: Vec<String> = TOPICS.iter().map(|t| t.to_string()).collect();
    topics.sort();
    assert_eq!(files, topics);
    let all = help(d.path(), "");
    assert!(all.starts_with("usage: thrust "), "{all}");
    for topic in TOPICS {
        assert!(all.contains(topic), "`thrust help` does not list {topic}");
    }
    assert!(
        !d.path().join("board.sqlite").exists(),
        "help created the DB"
    );
}

#[test]
fn the_card_is_the_doc_within_its_budget_with_the_worker_rules() {
    let d = tempfile::tempdir().unwrap();
    let card = help(d.path(), "card");
    assert_eq!(card.trim_end(), card_source().trim_end());
    let chars = card.trim_end().chars().count();
    assert!(
        chars <= CARD_MAX_CHARS,
        "card is {chars} chars, over {CARD_MAX_CHARS}"
    );
    let worker = &card[card.find("Worker:").expect("the card has a worker part")..];
    assert!(worker.contains("targeted tests"), "{worker}");
    assert!(worker.contains("Final message"), "{worker}");
    for topic in TOPICS {
        assert!(card.contains(topic), "the card does not name {topic}");
    }
}

#[test]
fn the_worker_skill_is_thin_and_points_to_help_topics() {
    let skill = read("plugins/thrust-board/skills/board-worker/SKILL.md");
    let words = skill.split_whitespace().count();
    assert!(
        words < WORKER_SKILL_MAX_WORDS,
        "board-worker skill is {words} words, not under {WORKER_SKILL_MAX_WORDS}"
    );
    assert!(skill.contains("thrust help <topic>"), "{skill}");
    for topic in ["worktree-merge", "decisions", "sub-plans", "memory"] {
        assert!(
            skill.contains(topic),
            "board-worker skill does not name {topic}"
        );
    }
    // It carries the card's worker part verbatim (`cargo xtask sync-skills`).
    let card = read("docs/card.md");
    let part = |s: &str| {
        let a = s.find("<!-- worker:begin -->").unwrap();
        let b = s.find("<!-- worker:end -->").unwrap();
        s[a..b].to_owned()
    };
    assert_eq!(part(&skill), part(&card));
}

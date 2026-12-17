//! `thrust help [<command>|<topic>]` (also `<command> --help` or `-h`): usage text and the help
//! topics, printed before anything opens the DB, so a usage request never creates or migrates it.
//! The topics' single source is `docs/help/<topic>.md`; `card` is the session card
//! (`docs/card.md`, see [`crate::hooks::context::card`]).

use crate::cli::USAGE;
use crate::hooks::context::card;

/// The help topics in the order `thrust help` lists them, each with its `docs/help` text.
pub const TOPICS: &[(&str, &str)] = &[
    (
        "planning",
        include_str!("../../../../docs/help/planning.md"),
    ),
    (
        "worktree-merge",
        include_str!("../../../../docs/help/worktree-merge.md"),
    ),
    (
        "decisions",
        include_str!("../../../../docs/help/decisions.md"),
    ),
    (
        "sub-plans",
        include_str!("../../../../docs/help/sub-plans.md"),
    ),
    ("memory", include_str!("../../../../docs/help/memory.md")),
    ("wait", include_str!("../../../../docs/help/wait.md")),
    ("report", include_str!("../../../../docs/help/report.md")),
];

/// The help text for `topic`: the session card, a help topic (after the usage entries of the
/// command group of the same name, if any), a command group's usage entries, or for `""` and
/// anything unknown the whole usage and the list of topics.
pub fn text(topic: &str) -> String {
    if topic == "card" {
        return card();
    }
    let doc = TOPICS
        .iter()
        .find(|(name, _)| *name == topic)
        .map(|(_, doc)| doc.lines().collect::<Vec<_>>().join("\n"));
    match (usage_group(topic), doc) {
        (Some(usage), Some(doc)) => format!("{usage}\n\n{doc}"),
        (None, Some(doc)) => doc,
        (Some(usage), None) => usage,
        (None, None) => {
            let names: Vec<&str> = TOPICS.iter().map(|(name, _)| *name).collect();
            format!(
                "{USAGE}\nHelp topics: `thrust help <topic>` for card, {}.",
                names.join(", ")
            )
        }
    }
}

/// The usage header and the [`USAGE`] entries for `topic`, with their continuation lines;
/// `None` for no topic or one with no entry.
fn usage_group(topic: &str) -> Option<String> {
    let mut lines = USAGE.lines();
    let mut out: Vec<&str> = lines.next().into_iter().collect();
    let mut keep = false;
    let mut found = false;
    for line in lines {
        if line.starts_with("   ") {
            // A continuation of the entry above.
        } else if let Some(entry) = line.strip_prefix("  ") {
            keep = entry.split_whitespace().next() == Some(topic);
            found |= keep;
        } else {
            keep = false;
        }
        if keep {
            out.push(line);
        }
    }
    (!topic.is_empty() && found).then(|| out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_topic_keeps_its_entries_and_the_header() {
        let board = text("board");
        assert!(board.starts_with("usage: thrust "), "{board}");
        assert!(board.contains("board report"), "{board}");
        assert!(board.contains("board wait"), "{board}");
        assert!(!board.contains("task claim"), "{board}");
        let all = text("");
        assert!(all.starts_with(USAGE), "{all}");
        assert!(all.ends_with("memory, wait, report."), "{all}");
        assert_eq!(text("nope"), all);
    }

    #[test]
    fn help_topics_print_their_doc() {
        for (name, doc) in TOPICS {
            let out = text(name);
            assert!(!doc.trim().is_empty(), "docs/help/{name}.md is empty");
            assert!(out.contains(doc.lines().next().unwrap()), "{name}: {out}");
            assert!(!out.contains('\r'), "{name}");
        }
        // `memory` is also a command group: its usage entries come first.
        let memory = text("memory");
        assert!(memory.starts_with("usage: thrust "), "{memory}");
        assert!(memory.contains("memory propose") && memory.contains("Repo memory"));
        assert_eq!(text("card"), card());
    }
}

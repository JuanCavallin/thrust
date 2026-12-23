//! `thrust help [<command>|<topic>]` (also `<command> --help` or `-h`): usage text and the help
//! topics, printed before anything opens the DB, so a usage request never creates or migrates it.
//! The topics' single source is `docs/help/<topic>.md`; `card` is the session card
//! (`docs/card.md`, see [`crate::hooks::context::card`]).

use crate::cli::registry::{group_usage, usage};
use crate::hooks::context::card;

/// The help topics in the order `thrust help` lists them, each with its `docs/help` text.
pub const TOPICS: &[(&str, &str)] = &[
    ("loop", include_str!("../../../../docs/help/loop.md")),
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
    match (group_usage(topic), doc) {
        (Some(usage), Some(doc)) => format!("{usage}\n\n{doc}"),
        (None, Some(doc)) => doc,
        (Some(usage), None) => usage,
        (None, None) => {
            let names: Vec<&str> = TOPICS.iter().map(|(name, _)| *name).collect();
            format!(
                "{}\nHelp topics: `thrust help <topic>` for card, {}.",
                usage(),
                names.join(", ")
            )
        }
    }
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
        assert!(all.starts_with(&usage()), "{all}");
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

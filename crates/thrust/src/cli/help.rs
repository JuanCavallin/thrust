//! `thrust help [<command>]` (also `<command> --help` or `-h`): usage text, printed before
//! anything opens the DB, so a usage request never creates or migrates it.

use crate::cli::USAGE;

/// The help text for `topic` (a command group such as `plan`; `""` for all).
pub fn text(topic: &str) -> String {
    usage_for(topic)
}

/// The usage header and the [`USAGE`] entries for `topic`, with their continuation lines; the
/// whole text for no topic or one with no entry.
fn usage_for(topic: &str) -> String {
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
    if topic.is_empty() || !found {
        USAGE.to_owned()
    } else {
        out.join("\n")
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
        assert_eq!(text(""), USAGE);
        assert_eq!(text("nope"), USAGE);
    }
}

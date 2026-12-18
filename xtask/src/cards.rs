//! `cargo xtask cards [--check]`: regenerates every copy of the session card from its one
//! source, `docs/card.md`. The copies are
//! - the worker part, in the board-worker skill (the block `sync-skills` also copies), and
//! - the card inside the golden files of `tests/golden/expected-rust/`, which record the
//!   SessionStart and prompt context a hook prints.
//!
//! Without `--check` it rewrites what differs and lists it; with `--check` it changes nothing and
//! fails when any copy is stale (`cargo xtask ci` runs that). A golden file is edited as text, so
//! nothing but the card changes: the card sits between two lines of the hook's context that are
//! not part of it, found as they are written in a golden file (a hook's JSON line inside the
//! golden's JSON string, so every newline there is `\\n`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::sync_skills;

const CARD: &str = "docs/card.md";
const GOLDENS: &str = "tests/golden/expected-rust";
/// The context line before the card (`hooks/context.rs`, a board that is not managed on a server).
const BEFORE: &str = "Board CLI: <cli> <command>. Add `--session ";
/// A newline in a golden file: the hook's `\n` escaped again by the golden's own JSON string.
const NEWLINE: &str = "\\\\n";
/// The start of the context line after the card.
const AFTER: &str = "\\\\nBoard state (";

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => bail!("usage: cargo xtask cards [--check]"),
    };
    let mut stale = sync_skills::sync_card(root, check).map_err(anyhow::Error::msg)?;
    stale.extend(sync_goldens(root, check)?);
    // Paths relative to the workspace, with one kind of separator.
    let names: Vec<String> = stale
        .iter()
        .map(|p| {
            let rel = p.strip_prefix(root).unwrap_or(p);
            rel.display().to_string().replace('\\', "/")
        })
        .collect();
    if check && !names.is_empty() {
        bail!(
            "a copy of the session card differs from {CARD} in: {}; run `cargo xtask cards`",
            names.join(", ")
        );
    }
    for name in &names {
        println!("updated {name}");
    }
    Ok(())
}

/// The card as sessions see it: `docs/card.md` without its comment lines (`hooks::context::card`).
fn card(root: &Path) -> Result<String> {
    let path = root.join(CARD);
    let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    Ok(text
        .lines()
        .filter(|l| !l.trim_start().starts_with("<!--"))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `s` escaped as the inside of a JSON string.
fn escape(s: &str) -> Result<String> {
    let quoted = serde_json::to_string(s)?;
    Ok(quoted[1..quoted.len() - 1].to_owned())
}

/// Brings the card in every golden file in line with `docs/card.md`, or with `check` only
/// reports. Returns the files that differed.
fn sync_goldens(root: &Path, check: bool) -> Result<Vec<PathBuf>> {
    // In a golden file: the card, escaped for the hook's JSON line and again for the golden's.
    let want = escape(&escape(&card(root)?)?)?;
    let dir = root.join(GOLDENS);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| dir.display().to_string())?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    files.retain(|p| p.extension().is_some_and(|x| x == "json"));
    files.sort();
    let (mut stale, mut cards) = (Vec::new(), 0);
    for path in files {
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let (new, n) = replace_cards(&text, &want).with_context(|| path.display().to_string())?;
        cards += n;
        if new != text {
            if !check {
                std::fs::write(&path, new).with_context(|| path.display().to_string())?;
            }
            stale.push(path);
        }
    }
    if cards == 0 {
        bail!(
            "no golden file in {GOLDENS} embeds the card: has the SessionStart context changed? \
             update BEFORE and AFTER in xtask/src/cards.rs"
        );
    }
    Ok(stale)
}

/// `text` with every card in it replaced by `want`, and how many there were.
fn replace_cards(text: &str, want: &str) -> Result<(String, usize)> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut n = 0;
    while let Some(at) = rest.find(BEFORE) {
        let from = at + BEFORE.len();
        let start = rest[from..]
            .find(NEWLINE)
            .map(|i| from + i + NEWLINE.len())
            .context("the board CLI line has no end")?;
        let end = rest[start..]
            .find(AFTER)
            .map(|i| start + i)
            .context("no board state line after the card")?;
        out.push_str(&rest[..start]);
        out.push_str(want);
        rest = &rest[end..];
        n += 1;
    }
    out.push_str(rest);
    Ok((out, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A golden stdout as the harness writes it: a hook line holding the context.
    fn golden(card: &str) -> String {
        format!(
            "[{{\"stdout\": \"{{\\\"ctx\\\":\\\"Board CLI: <cli> <command>. Add `--session s1` \
             to every task command.\\\\n{card}\\\\nBoard state (you are planner)\\\"}}\"}}]"
        )
    }

    #[test]
    fn escape_matches_the_two_json_layers_of_a_golden() {
        let card = "Rule \"x\" and a \\ and\nnext line";
        let once = escape(card).unwrap();
        assert_eq!(once, "Rule \\\"x\\\" and a \\\\ and\\nnext line");
        // The same text through the golden's own string: what `replace_cards` writes.
        let twice = escape(&once).unwrap();
        assert_eq!(
            twice,
            "Rule \\\\\\\"x\\\\\\\" and a \\\\\\\\ and\\\\nnext line"
        );
        let doc = golden(&twice);
        let parsed: serde_json::Value = serde_json::from_str(&doc).unwrap();
        let hook: serde_json::Value =
            serde_json::from_str(parsed[0]["stdout"].as_str().unwrap()).unwrap();
        assert!(hook["ctx"].as_str().unwrap().contains(card));
    }

    #[test]
    fn replaces_only_the_card_in_each_context() {
        let want = "new card\\\\nsecond line";
        let one = golden("old card");
        let two = format!("{one}{}", golden("older\\\\nmultiline card"));
        let (out, n) = replace_cards(&two, want).unwrap();
        assert_eq!(n, 2);
        assert_eq!(out, format!("{}{}", golden(want), golden(want)));
        // Already current: unchanged, and a second pass changes nothing.
        let (again, n) = replace_cards(&out, want).unwrap();
        assert_eq!((again.as_str(), n), (out.as_str(), 2));
        // A managed board's context has a Board CLI line of its own and no card.
        let managed = "Board CLI: <cli> <command>. `<cli> board show` reads the server";
        assert_eq!(
            replace_cards(managed, want).unwrap(),
            (managed.to_owned(), 0)
        );
    }

    #[test]
    fn a_card_with_no_state_line_after_it_is_an_error() {
        let text = "Board CLI: <cli> <command>. Add `--session s` to it.\\\\ncard only";
        assert!(
            replace_cards(text, "x")
                .unwrap_err()
                .to_string()
                .contains("no board state line")
        );
    }

    #[test]
    fn repo_copies_of_the_card_are_current() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        run(root, &["--check".to_owned()]).unwrap();
        assert!(run(root, &["--bogus".to_owned()]).is_err());
    }
}

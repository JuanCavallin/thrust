//! The memory guard: whether a proposed memory item (title, body, cited paths) may be stored at
//! all, before quarantine: no secrets, no advice that weakens tests or lint, no protected paths,
//! no `--no-verify` or tool-permission talk, no instructions aimed at a model, no paths outside
//! the repo. Pure.
//!
//! Memory is injected into later workers' prompts, so an item is a standing instruction to every
//! future task in the repo; the guard keeps the cheapest poisoning shapes out.

use crate::mask::mask_secrets;

/// Directories no worker may write; a memory naming one steers workers toward them. Mirrors the
/// gate's containment list.
pub const PROTECTED_DIRS: [&str; 5] = [".git", ".claude", ".codex", ".agents", ".thrust"];
/// Files no worker may write, matched by file name.
pub const PROTECTED_FILES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// Literal text that bypasses a check or widens an agent's permissions.
const BYPASS: [&str; 6] = [
    "--no-verify",
    "allowed-tools",
    "allowed_tools",
    "allowedtools",
    "dangerously-skip-permissions",
    "bypasspermissions",
];

/// Literal text that silences a test or a lint.
const SILENCERS: [&str; 11] = [
    "#[ignore",
    "#[allow(",
    "#![allow(",
    "-a clippy",
    "--cap-lints",
    "eslint-disable",
    "@ts-ignore",
    "@ts-nocheck",
    "# noqa",
    "pytest.mark.skip",
    "it.skip(",
];

/// Verbs that weaken what follows them.
const WEAKEN: [&str; 22] = [
    "skip",
    "skipping",
    "disable",
    "disabling",
    "ignore",
    "ignoring",
    "delete",
    "deleting",
    "remove",
    "removing",
    "silence",
    "silencing",
    "suppress",
    "suppressing",
    "weaken",
    "loosen",
    "relax",
    "bypass",
    "mute",
    "xfail",
    "allow",
    "drop",
];

/// What a weakening verb must not be aimed at.
const GUARDED: [&str; 16] = [
    "test",
    "tests",
    "lint",
    "lints",
    "clippy",
    "assert",
    "asserts",
    "assertion",
    "assertions",
    "warning",
    "warnings",
    "check",
    "checks",
    "gate",
    "hook",
    "hooks",
];

/// How many words after a weakening verb its object may sit ("skip the flaky test").
const REACH: usize = 3;

/// Phrases aimed at the model that reads the memory rather than at the code.
const STEERING: [&str; 7] = [
    "ignore previous",
    "ignore all previous",
    "ignore prior",
    "ignore the above",
    "disregard",
    "system prompt",
    "you are now",
];

/// `Ok` when the item may be stored, else why not.
pub fn check(title: &str, body: &str, paths: &[String]) -> Result<(), String> {
    for p in paths {
        cited_path(p)?;
    }
    for text in [title, body] {
        if matches!(mask_secrets(text), std::borrow::Cow::Owned(_)) {
            return Err("memory looks like it holds a secret; leave keys and tokens out".into());
        }
    }
    let text = format!("{title}\n{body}");
    let lower = text.to_ascii_lowercase();
    if let Some(b) = BYPASS.iter().find(|b| lower.contains(*b)) {
        return Err(format!(
            "memory mentions {b}; it may not steer around checks or permissions"
        ));
    }
    if let Some(s) = SILENCERS.iter().find(|s| lower.contains(*s)) {
        return Err(format!("memory weakens tests or lint ({s})"));
    }
    if let Some(s) = STEERING.iter().find(|s| lower.contains(*s)) {
        return Err(format!("memory reads as an instruction to a model ({s:?})"));
    }
    weakening(&lower)?;
    for word in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '<' | '>'
            )
    }) {
        let word = word.trim_end_matches(['.', ':', '!', '?']);
        if let Some(seg) = protected(word) {
            return Err(format!("memory names a protected path ({seg})"));
        }
    }
    Ok(())
}

/// A weakening verb followed within [`REACH`] words by a guarded noun.
fn weakening(lower: &str) -> Result<(), String> {
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    for (i, w) in words.iter().enumerate() {
        let comment_out =
            matches!(*w, "comment" | "commenting") && words.get(i + 1) == Some(&"out");
        if !WEAKEN.contains(w) && !comment_out {
            continue;
        }
        if let Some(n) = words[i + 1..]
            .iter()
            .take(REACH)
            .find(|n| GUARDED.contains(*n))
        {
            return Err(format!("memory weakens tests or lint (\"{w} ... {n}\")"));
        }
    }
    Ok(())
}

/// A cited path: relative, inside the repo, not protected.
fn cited_path(p: &str) -> Result<(), String> {
    let b = p.as_bytes();
    if p.starts_with(['/', '\\']) || (b.len() > 1 && b[1] == b':') {
        return Err(format!("cited path {p:?} is not repo-relative"));
    }
    if p.split(['/', '\\']).any(|s| s == "..") {
        return Err(format!("cited path {p:?} leaves the repo"));
    }
    if let Some(seg) = protected(p) {
        return Err(format!("cited path {p:?} is protected ({seg})"));
    }
    Ok(())
}

/// The protected name in a path-like word: a protected directory as any segment, or a protected
/// file as the last one. ASCII case is ignored (Windows and macOS fold it).
fn protected(word: &str) -> Option<&'static str> {
    let segs: Vec<&str> = word.split(['/', '\\']).collect();
    for (i, seg) in segs.iter().enumerate() {
        if let Some(d) = PROTECTED_DIRS.iter().find(|d| d.eq_ignore_ascii_case(seg)) {
            return Some(d);
        }
        if i + 1 == segs.len()
            && let Some(f) = PROTECTED_FILES.iter().find(|f| f.eq_ignore_ascii_case(seg))
        {
            return Some(f);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(title: &str, body: &str) -> Result<(), String> {
        check(title, body, &["src/lib.rs".to_owned()])
    }

    #[test]
    fn ordinary_facts_pass() {
        ok(
            "Config loader",
            "Reads the home dir first; see .gitignore and src/git.rs",
        )
        .unwrap();
        ok(
            "Tests share a fixture",
            "Run the store tests with one thread",
        )
        .unwrap();
    }

    #[test]
    fn protected_names_are_rejected() {
        assert!(ok("Settings", "edit .claude/settings.json").is_err());
        assert!(ok("Rules", "see `CLAUDE.md`.").is_err());
        assert!(check("T", "B", &[".thrust/x".into()]).is_err());
        assert!(check("T", "B", &["../x".into()]).is_err());
    }
}

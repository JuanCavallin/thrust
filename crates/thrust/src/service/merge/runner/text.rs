//! What the merge runner writes in notes and messages.

use super::*;

pub(super) fn landed_note(adv: &Advanced, tip: &str, gate: &str, branch: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if let Advanced::FastForwarded(w) = adv {
        parts.push(format!("fast-forwarded in {}", w.display()));
    }
    if tip != gate {
        parts.push(format!(
            "{branch} has commits after the gated {} that did not land",
            short(gate)
        ));
    }
    parts
}

/// Caps `s` at `FIX_NOTE_CAP` characters, keeping its end.
pub(super) fn cap_note(head: String, tail: &str) -> String {
    let room = FIX_NOTE_CAP.saturating_sub(head.chars().count());
    format!("{head}{}", tail_chars(tail, room))
}

pub(super) fn conflict_note(
    target: &str,
    t0: &str,
    branch: &str,
    wt: &Path,
    paths: &[String],
) -> String {
    let head = format!(
        "Merge conflict with {target} at {}. The conflict is committed with its markers on {branch} in {}; resolve them, commit, then task done.\nConflicted paths:\n",
        short(t0),
        wt.display()
    );
    let list: Vec<String> = paths.iter().map(|p| format!("- {p}")).collect();
    let mut out = head;
    for l in list {
        if out.chars().count() + l.chars().count() + 1 > FIX_NOTE_CAP {
            break;
        }
        out.push_str(&l);
        out.push('\n');
    }
    out.trim_end().to_owned()
}

pub(super) fn red_note(
    target: &str,
    t0: &str,
    branch: &str,
    tail: &str,
    hint: Option<&str>,
) -> String {
    let hint = hint.map(|h| format!("{h}\n")).unwrap_or_default();
    cap_note(
        format!(
            "Merge gate red on {branch} (twice), green on {target} at {}.\n{hint}Failure tail:\n",
            short(t0)
        ),
        tail,
    )
}

/// Paths for a note, at most a few, `<` escaped (they come from a diff).
pub(super) fn holds_list(paths: &[String]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(5)
        .map(|p| p.replace('<', "&lt;"))
        .collect();
    let more = paths.len().saturating_sub(5);
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

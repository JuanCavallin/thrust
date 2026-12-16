//! Tells a red gate verify caused by build infrastructure from a red caused by the task's code.
//! Pure: it reads the verify's output and the checkout the verify ran in, nothing else.
//!
//! Conservative on purpose: only signatures seen on real runs count, and a path error counts only
//! when the path in the message lies outside the checkout (a compile-time path baked in by a
//! target dir shared with another checkout). Anything else is red, so a real failure still gets
//! its fix task; a false "infra" costs one clean retry and, at worst, a held item.

use std::path::Path;

/// Kinds of infrastructure failure, each a signature from a real gate run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfraKind {
    /// cargo could not replace a build output another process holds (os error 5 or 32).
    LockedFile,
    /// The MSVC linker could not open its output (`LNK1104`), held by another build.
    LinkerLocked,
    /// A path from another checkout, compiled in from a shared target dir, does not exist.
    StalePath,
    /// An insta snapshot compared against another checkout's snapshot files.
    StaleSnapshot,
}

impl InfraKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InfraKind::LockedFile => "locked_file",
            InfraKind::LinkerLocked => "linker_locked",
            InfraKind::StalePath => "stale_path",
            InfraKind::StaleSnapshot => "stale_snapshot",
        }
    }

    /// A fixed description: safe in a reason, unlike the output line itself.
    pub fn describe(self) -> &'static str {
        match self {
            InfraKind::LockedFile => "a build output locked by another process",
            InfraKind::LinkerLocked => "the linker could not open its output",
            InfraKind::StalePath => "a path compiled in from another checkout",
            InfraKind::StaleSnapshot => "snapshots read from another checkout",
        }
    }
}

/// An infra verdict: its kind and the output line that showed it (untrusted text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Infra {
    pub kind: InfraKind,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The task's code (or anything not clearly infrastructure).
    Red,
    Infra(Infra),
}

/// The longest output line an [`Infra`] keeps.
const LINE_CAP: usize = 400;

/// Classifies the output of a failed verify that ran in `checkout`.
pub fn classify(output: &str, checkout: &Path) -> Verdict {
    let root = Norm::of(&checkout.to_string_lossy());
    let snapshots = output.contains("snapshot assertion for");
    // The line of cargo's last "failed to remove file", whose cause follows a few lines on.
    let mut removing: Option<usize> = None;
    for (i, line) in output.lines().enumerate() {
        if line.contains("failed to remove file") {
            removing = Some(i);
        }
        let after_remove = removing.is_some_and(|r| i - r <= REMOVE_CAUSE_LINES);
        if let Some(kind) = line_kind(line, after_remove, &root, snapshots) {
            return Verdict::Infra(Infra {
                kind,
                line: line.trim().chars().take(LINE_CAP).collect(),
            });
        }
    }
    Verdict::Red
}

/// How far after "failed to remove file" cargo prints its cause (a blank line and "Caused by:").
const REMOVE_CAUSE_LINES: usize = 4;

fn line_kind(
    line: &str,
    after_remove: bool,
    root: &Option<Norm>,
    snapshots: bool,
) -> Option<InfraKind> {
    // cargo: "error: failed to remove file `...thrust.exe`", "", "Caused by:",
    // "  Access is denied. (os error 5)".
    if after_remove && (line.contains("(os error 5)") || line.contains("(os error 32)")) {
        return Some(InfraKind::LockedFile);
    }
    if line.contains("fatal error LNK1104") {
        return Some(InfraKind::LinkerLocked);
    }
    if line.contains("(os error 3)") || line.contains("(os error 267)") {
        match first_abs_path(line) {
            Some(p) if outside(&p, root) => return Some(InfraKind::StalePath),
            Some(_) => {}
            // xtask's top-level error when its compiled-in workspace dir is gone: the verify's
            // own cwd exists, so only a baked-in directory can be invalid.
            None if line.contains("(os error 267)") && line.trim_start().starts_with("Error: ") => {
                return Some(InfraKind::StalePath);
            }
            None => {}
        }
    }
    if snapshots
        && let Some(rest) = line.trim_start().strip_prefix("Source: ")
        && first_abs_path(rest).is_some_and(|p| outside(&p, root))
    {
        return Some(InfraKind::StaleSnapshot);
    }
    None
}

/// Whether `path` lies outside `root`; with no usable root nothing is outside.
fn outside(path: &str, root: &Option<Norm>) -> bool {
    match (Norm::of(path), root) {
        (Some(p), Some(r)) => !p.within(r),
        _ => false,
    }
}

/// The first absolute path in `line` (`C:\...`, `C:/...` or `/...`), up to `": "`, a quote, a
/// backtick or the end, without a trailing `:<line>[:<col>]`.
fn first_abs_path(line: &str) -> Option<String> {
    let b = line.as_bytes();
    let start = (0..b.len()).find(|&i| {
        let boundary = i == 0 || matches!(b[i - 1], b' ' | b'\t' | b'\'' | b'"' | b'`' | b'(');
        let drive = i + 2 < b.len()
            && b[i].is_ascii_alphabetic()
            && b[i + 1] == b':'
            && matches!(b[i + 2], b'\\' | b'/')
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric());
        drive || (boundary && b[i] == b'/' && b.get(i + 1).is_some_and(|c| *c != b'/'))
    })?;
    let rest = &line[start..];
    let end = [": ", "'", "\"", "`"]
        .iter()
        .filter_map(|s| rest.find(s))
        .min()
        .unwrap_or(rest.len());
    let mut p = rest[..end].trim_end();
    // `...\crates\x:85` or `...\a.rs:12:5`.
    for _ in 0..2 {
        if let Some((head, tail)) = p.rsplit_once(':')
            && !tail.is_empty()
            && tail.bytes().all(|c| c.is_ascii_digit())
        {
            p = head;
        }
    }
    (!p.is_empty()).then(|| p.to_owned())
}

/// A lexically normalized absolute path: `\\?\` dropped, `.` and `..` resolved, compared
/// case-insensitively when it has a drive letter.
#[derive(Debug, PartialEq, Eq)]
struct Norm {
    drive: bool,
    parts: Vec<String>,
}

impl Norm {
    fn of(p: &str) -> Option<Norm> {
        let p = p
            .strip_prefix(r"\\?\")
            .or_else(|| p.strip_prefix("//?/"))
            .unwrap_or(p);
        let b = p.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        if !drive && !p.starts_with('/') {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        for seg in p.split(['/', '\\']) {
            match seg {
                "" | "." => {}
                ".." => {
                    if parts.len() > usize::from(drive) {
                        parts.pop();
                    }
                }
                s if drive => parts.push(s.to_ascii_lowercase()),
                s => parts.push(s.to_owned()),
            }
        }
        Some(Norm { drive, parts })
    }

    fn within(&self, root: &Norm) -> bool {
        self.drive == root.drive && self.parts.starts_with(&root.parts)
    }
}

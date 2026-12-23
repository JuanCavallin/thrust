//! Tells a red gate verify caused by build infrastructure from a red caused by the task's code.
//! Pure: it reads the verify's output and the checkout the verify ran in, nothing else.
//!
//! Conservative on purpose: only signatures seen on real runs count (plus the linker, disk and
//! timeout signatures a loaded Windows box produced), and a path error counts only
//! when the path in the message lies outside the checkout (a compile-time path baked in by a
//! target dir shared with another checkout). Anything else is red, so a real failure still gets
//! its fix task; a false "infra" costs one clean retry and, at worst, a held item.
//!
//! Also here, for an owned red: [`signature`], the failure with what changes between runs taken
//! out (a fix chain stops when a fix fails the same way), and [`failing_test_files`], the test
//! files a fix task needs in its scope.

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
    /// The machine ran out of memory: the paging file, a failed allocation, the linker, or a
    /// compiler the OS killed.
    OutOfMemory,
    /// The disk is full.
    DiskFull,
    /// The linker ran out of a resource that is not memory or disk proper: `LNK1108` (cannot
    /// write), `LNK1140` (too many modules for the PDB) and `LNK1318` (PDB error: limit).
    LinkerResources,
    /// The stale MSYS `/tmp` mount: Git Bash is pinned to a temp dir that was removed.
    StaleTmp,
    /// The check ran past its timeout and its process tree was killed.
    Timeout,
    /// The check timed out while cargo waited for a build-dir lock a hung build holds.
    BuildLock,
}

impl InfraKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InfraKind::LockedFile => "locked_file",
            InfraKind::LinkerLocked => "linker_locked",
            InfraKind::StalePath => "stale_path",
            InfraKind::StaleSnapshot => "stale_snapshot",
            InfraKind::OutOfMemory => "out_of_memory",
            InfraKind::DiskFull => "disk_full",
            InfraKind::LinkerResources => "linker_resources",
            InfraKind::StaleTmp => "stale_tmp",
            InfraKind::Timeout => "timeout",
            InfraKind::BuildLock => "build_lock",
        }
    }

    /// A fixed description: safe in a reason, unlike the output line itself.
    pub fn describe(self) -> &'static str {
        match self {
            InfraKind::LockedFile => "a build output locked by another process",
            InfraKind::LinkerLocked => "the linker could not open its output",
            InfraKind::StalePath => "a path compiled in from another checkout",
            InfraKind::StaleSnapshot => "snapshots read from another checkout",
            InfraKind::OutOfMemory => "the machine ran out of memory",
            InfraKind::DiskFull => "the disk is full",
            InfraKind::LinkerResources => "the linker ran out of resources",
            InfraKind::StaleTmp => "a stale /tmp mount in Git Bash",
            InfraKind::Timeout => "the check timed out",
            InfraKind::BuildLock => "a hung build held cargo's build-dir lock",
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
    if let Some(infra) = timed_out(output) {
        return Verdict::Infra(infra);
    }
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

/// The infra verdict for a check the runner killed at its timeout: the verify wrapper ends the
/// output with `timed out after <N>ms`, and only that last line counts (a test may print the
/// words itself). A build whose output shows cargo waiting for a file lock was held by another
/// build, usually a hung one.
pub fn timed_out(output: &str) -> Option<Infra> {
    let last = output.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let ms = last.strip_prefix("timed out after ")?.strip_suffix("ms")?;
    if ms.is_empty() || !ms.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let kind = if output.contains("Blocking waiting for file lock") {
        InfraKind::BuildLock
    } else {
        InfraKind::Timeout
    };
    Some(Infra {
        kind,
        line: last.to_owned(),
    })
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
    // rustc's own summary prints link.exe's exit code, which is the LNK number, without the
    // `LNK` text: "error: linking with `link.exe` failed: exit code: 1108".
    if let Some(kind) = link_exit_kind(line) {
        return Some(kind);
    }
    if line.contains("fatal error LNK1104") {
        return Some(InfraKind::LinkerLocked);
    }
    // link.exe out of resources, seen on gate runs of a loaded 16 GB box: "fatal error
    // LNK1108: cannot write file at 0x30000", "fatal error LNK1318: Unexpected PDB error;
    // LIMIT (12) '...pdb'", "fatal error LNK1140: too many modules for program database".
    if line.contains("fatal error LNK1108")
        || line.contains("fatal error LNK1140")
        || line.contains("fatal error LNK1318")
    {
        return Some(InfraKind::LinkerResources);
    }
    if line.contains("fatal error LNK1180") {
        return Some(InfraKind::DiskFull);
    }
    // Git Bash after the runner removed the temp dir its /tmp mount was pinned to.
    if line.contains("could not find /tmp, please create") {
        return Some(InfraKind::StaleTmp);
    }
    // Windows: "The paging file is too small for this operation to complete. (os error 1455)";
    // Rust's allocator: "memory allocation of 123 bytes failed"; link.exe: LNK1102; cargo, when
    // the OOM killer took rustc: "(signal: 9, SIGKILL: kill)"; cargo on Windows, when rustc
    // died of STATUS_COMMITMENT_LIMIT or STATUS_NO_MEMORY: "(exit code: 0xc000012d)".
    // Windows with no commit or kernel pool left: "Insufficient system resources exist to complete
    // the requested service. (os error 1450)", or rustc's "could not write output to x.rcgu.o:
    // unknown error" with nothing wrong with the disk.
    if line.contains("(os error 1455)")
        || line.contains("(os error 1450)")
        || (line.contains("could not write output to ") && line.contains("unknown error"))
        || line.contains("(exit code: 0xc000012d)")
        || line.contains("(exit code: 0xc0000017)")
        || (line.contains("memory allocation of ") && line.contains(" failed"))
        || line.contains("fatal error LNK1102")
        || line.contains("(signal: 9, SIGKILL: kill)")
    {
        return Some(InfraKind::OutOfMemory);
    }
    if line.contains("(os error 28)")
        || line.contains("(os error 112)")
        || line.contains("No space left on device")
    {
        return Some(InfraKind::DiskFull);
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

/// The infra kind of rustc's `linking with `link.exe` failed: exit code: N` line. Only the codes
/// of memory, disk and locked-file failures count (1102, 1104, 1108, 1140, 1180, 1318); any
/// other exit (1120 and 2019 are unresolved symbols) is the code's own error.
fn link_exit_kind(line: &str) -> Option<InfraKind> {
    let rest = line
        .split_once("linking with `link.exe` failed: exit code: ")?
        .1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    match digits.parse::<u32>().ok()? {
        1102 => Some(InfraKind::OutOfMemory),
        1104 => Some(InfraKind::LinkerLocked),
        1108 | 1140 | 1318 => Some(InfraKind::LinkerResources),
        1180 => Some(InfraKind::DiskFull),
        _ => None,
    }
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
/// case-insensitively when it has a drive letter. Its parts keep their case.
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
                s => parts.push(s.to_owned()),
            }
        }
        Some(Norm { drive, parts })
    }

    fn within(&self, root: &Norm) -> bool {
        self.drive == root.drive
            && self.parts.len() >= root.parts.len()
            && self.parts.iter().zip(&root.parts).all(|(a, b)| {
                if self.drive {
                    a.eq_ignore_ascii_case(b)
                } else {
                    a == b
                }
            })
    }
}

// ---- an owned red: its signature and its test files ---------------------------------------------

/// The most test files [`failing_test_files`] returns.
pub const MAX_TEST_FILES: usize = 10;

/// What a failure says failed, with what differs between two runs of the same failure taken out:
/// colours, numbers (lines, timings, thread ids), hashes and spacing. Only the lines that name an
/// error or a failure count, unless none does. Two red gates with the same signature failed the
/// same way. Empty when the output says nothing.
pub fn signature(output: &str) -> String {
    let mut lines: Vec<String> = output.lines().map(strip_ansi).collect();
    // A capped tail usually starts mid-line, at a different place each time.
    if output.chars().count() >= crate::service::VERIFY_OUTPUT_TAIL && !lines.is_empty() {
        lines.remove(0);
    }
    let telling: Vec<&String> = lines.iter().filter(|l| is_telling(l)).collect();
    let pick: Vec<&String> = if telling.is_empty() {
        lines.iter().collect()
    } else {
        telling
    };
    let mut out: Vec<String> = Vec::new();
    for l in pick {
        let n = normalize_line(l);
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out.join("\n")
}

fn is_telling(line: &str) -> bool {
    const MARKS: &[&str] = &[
        "error",
        "Error",
        "ERROR",
        "panicked at",
        "FAILED",
        "FAIL ",
        "failed",
        "Diff in",
        "assertion",
        "left:",
        "right:",
    ];
    MARKS.iter().any(|m| line.contains(m))
}

/// `line` with each hash (7+ hex digits, one a number) as `#`, each run of digits as `N` and
/// whitespace collapsed. An error code (`E0308`, `TS2322`, `LNK1104`) stays: it says which error.
fn normalize_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.is_empty() {
            return;
        }
        let hash = word.len() >= 7
            && word.bytes().all(|c| c.is_ascii_hexdigit())
            && word.bytes().any(|c| c.is_ascii_digit());
        let letters = word.bytes().take_while(u8::is_ascii_uppercase).count();
        let code = (1..=3).contains(&letters)
            && (4..=5).contains(&(word.len() - letters))
            && word.bytes().skip(letters).all(|c| c.is_ascii_digit());
        if hash {
            out.push('#');
        } else if code {
            out.push_str(word);
        } else {
            let mut digits = false;
            for c in word.chars() {
                if c.is_ascii_digit() {
                    if !digits {
                        out.push('N');
                    }
                    digits = true;
                } else {
                    out.push(c);
                    digits = false;
                }
            }
        }
        word.clear();
    };
    let mut space = false;
    for c in line.trim().chars() {
        if c.is_ascii_alphanumeric() {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            word.push(c);
            continue;
        }
        flush(&mut word, &mut out);
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    flush(&mut word, &mut out);
    out
}

/// `s` without ANSI escape sequences (`ESC [ ... <final>`).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for f in it.by_ref() {
                    if ('@'..='~').contains(&f) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// The test files an owned red failed in, as `/`-separated paths relative to `checkout`, each an
/// existing file there, at most [`MAX_TEST_FILES`]: where a test panicked (Rust), and test files
/// named by a compile error (`--> path`), pytest (`FAILED path::test`) or jest (`FAIL path`).
/// Paths outside the checkout (a dependency's source) are left out.
pub fn failing_test_files(output: &str, checkout: &Path) -> Vec<String> {
    let root = Norm::of(&checkout.to_string_lossy());
    let mut out: Vec<String> = Vec::new();
    for raw in output.lines() {
        let line = strip_ansi(raw);
        let l = line.trim();
        let (cand, any_file) = if let Some(i) = l.find("panicked at ") {
            (&l[i + "panicked at ".len()..], true)
        } else if let Some(r) = l.strip_prefix("--> ") {
            (r, false)
        } else if let Some(r) = l.strip_prefix("FAILED ") {
            (r, false)
        } else if let Some(r) = l.strip_prefix("FAIL ") {
            (r, false)
        } else {
            continue;
        };
        let Some(rel) = path_token(cand).and_then(|p| relative_to(&p, &root)) else {
            continue;
        };
        if !(any_file || is_test_path(&rel)) || !checkout.join(&rel).is_file() {
            continue;
        }
        if !out.contains(&rel) {
            out.push(rel);
            if out.len() >= MAX_TEST_FILES {
                break;
            }
        }
    }
    out
}

/// The path at the start of `s`: up to `": "`, `"::"`, `" ("` or `" - "`, without a trailing
/// `:<line>[:<col>]` or `:`.
fn path_token(s: &str) -> Option<String> {
    let end = [": ", "::", " (", " - "]
        .iter()
        .filter_map(|m| s.find(m))
        .min()
        .unwrap_or(s.len());
    let mut p = s[..end].trim().trim_end_matches(':');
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

/// `p` as a `/`-separated path relative to `root`: an absolute path inside it, or a relative
/// path without `..`.
fn relative_to(p: &str, root: &Option<Norm>) -> Option<String> {
    let parts: Vec<String> = match Norm::of(p) {
        Some(abs) => {
            let root = root.as_ref()?;
            if !abs.within(root) {
                return None;
            }
            abs.parts[root.parts.len()..].to_vec()
        }
        None => {
            let mut parts = Vec::new();
            for seg in p.split(['/', '\\']) {
                match seg {
                    "" | "." => {}
                    ".." => return None,
                    s => parts.push(s.to_owned()),
                }
            }
            parts
        }
    };
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The files a failed format check (`cargo fmt --check`) shows diffs for, as printed: rustfmt's
/// `Diff in <path>:<line>:` or `Diff in <path> at line <n>:`. Empty when the output has none.
pub fn format_diff_files(output: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(rest) = strip_ansi(line)
            .trim()
            .strip_prefix("Diff in ")
            .map(str::to_owned)
        else {
            continue;
        };
        let rest = rest.trim_end().trim_end_matches(':');
        let path = match rest.find(" at line ") {
            Some(i) => &rest[..i],
            None => match rest.rsplit_once(':') {
                Some((head, n)) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => head,
                _ => rest,
            },
        };
        if !path.is_empty() && !files.iter().any(|f| f == path) {
            files.push(path.to_owned());
        }
    }
    files
}

/// Whether a red is formatting and nothing else: format diffs, and no compiler or clippy
/// diagnostic (`-->` lines, `error[`), no failed or panicked test and no failed build.
pub fn format_only(output: &str) -> bool {
    if format_diff_files(output).is_empty() {
        return false;
    }
    !output.lines().any(|l| {
        let l = l.trim();
        l.starts_with("-->")
            || l.contains("error[")
            || l.contains("could not compile")
            || l.contains("panicked at")
            || l.contains("FAILED")
            || l.starts_with("failures:")
            || l.contains("test result: FAILED")
    })
}

/// Whether `rel` looks like a test file: under a `tests`, `test`, `__tests__` or `spec`
/// directory, or named `test_*`, `*_test.*`, `*.test.*` or `*.spec.*`.
pub(crate) fn is_test_path(rel: &str) -> bool {
    let segs: Vec<&str> = rel.split('/').collect();
    let Some((name, dirs)) = segs.split_last() else {
        return false;
    };
    let dir = dirs
        .iter()
        .any(|d| matches!(*d, "tests" | "test" | "__tests__" | "spec"));
    let name = name.to_ascii_lowercase();
    dir || name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
}

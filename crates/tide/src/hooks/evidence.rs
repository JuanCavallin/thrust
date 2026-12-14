//! What a Bash command proves: a test run or a commit. A port of board-lite's `classifyCommand`
//! without a regex engine: words are matched on JS `\b` boundaries (ASCII word characters).

/// Evidence kinds a Bash command can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Test,
    Commit,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Test => "test",
            Kind::Commit => "commit",
        }
    }
}

/// Every spelling of TS `TEST_RE`'s alternation, expanded.
const TESTS: &[&str] = &[
    "vitest",
    "jest",
    "pytest",
    "cargo nextest",
    "cargo test",
    "go test",
    "npm test",
    "npm run test",
    "pnpm test",
    "pnpm run test",
    "yarn test",
    "yarn run test",
    "bun test",
    "bun run test",
    "mvn test",
    "gradle test",
    "gradlew test",
    "dotnet test",
];

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Byte offsets where `word` occurs in `s` with a `\b` on both sides.
fn bounded(s: &str, word: &str) -> impl Iterator<Item = usize> {
    let b = s.as_bytes();
    let w = word.as_bytes();
    (0..b.len().saturating_sub(w.len() - 1)).filter(move |&i| {
        b[i..].starts_with(w)
            && (i == 0 || !is_word(b[i - 1]))
            && b.get(i + w.len()).is_none_or(|&c| !is_word(c))
    })
}

/// JS `/\bgit\b.*\bcommit\b/`: `.` stops at line terminators, so both words share a line.
fn is_commit(cmd: &str) -> bool {
    cmd.split(['\n', '\r', '\u{2028}', '\u{2029}']).any(|line| {
        bounded(line, "git")
            .next()
            .is_some_and(|g| bounded(line, "commit").any(|c| c >= g + 3))
    })
}

fn is_test(cmd: &str) -> bool {
    TESTS.iter().any(|t| bounded(cmd, t).next().is_some())
}

/// Commit is checked first: a commit message that mentions a test runner must not become
/// forged test evidence.
pub fn classify_command(cmd: &str) -> Option<Kind> {
    if is_commit(cmd) {
        Some(Kind::Commit)
    } else if is_test(cmd) {
        Some(Kind::Test)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_classified_before_test() {
        assert_eq!(
            classify_command(r#"git commit -m "fix tests""#),
            Some(Kind::Commit)
        );
        assert_eq!(
            classify_command("git commit -m 'run cargo test'"),
            Some(Kind::Commit)
        );
    }

    #[test]
    fn table() {
        let rows: &[(&str, Option<Kind>)] = &[
            ("cargo test -p x", Some(Kind::Test)),
            ("pnpm run test", Some(Kind::Test)),
            ("npx vitest run", Some(Kind::Test)),
            ("go test ./...", Some(Kind::Test)),
            ("./gradlew test", Some(Kind::Test)),
            ("cargo testing", None),
            ("myjest", None),
            ("git status", None),
            ("git -C x commit -am y", Some(Kind::Commit)),
            ("git log\ncommit", None),
            ("echo commit git", None),
            ("ls", None),
        ];
        for (cmd, want) in rows {
            assert_eq!(classify_command(cmd), *want, "{cmd}");
        }
    }
}

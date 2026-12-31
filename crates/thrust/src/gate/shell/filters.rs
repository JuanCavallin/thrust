//! The arguments a declared command may take besides its own.

/// Flags a declared command may take besides its declared argv: they only filter, repeat or
/// quiet what it runs. None names a file, a directory, a config or another project.
pub(super) const FILTER_FLAGS: &[&str] = &[
    "-q",
    "-v",
    "-vv",
    "-x",
    "-s",
    "--quiet",
    "--verbose",
    "--nocapture",
    "--no-capture",
    "--no-fail-fast",
    "--exact",
    "--ignored",
    "--include-ignored",
    "--show-output",
    "--lib",
    "--bins",
    "--tests",
    "--all-targets",
    "--workspace",
    "--release",
    "--locked",
    "--frozen",
    "--offline",
    "-failfast",
    "-short",
    "-race",
    "--lf",
    "--ff",
    "--last-failed",
    "--failed-first",
    "--exitfirst",
    "--no-header",
    "--bail",
    "--passWithNoTests",
    "--silent",
    "--ci",
    "--runInBand",
    "--test-only",
];

/// Filter flags that take a value (`--test gate`, `-k "not slow"`, `--skip=x`): a test, package
/// or feature name, a pattern or a number.
pub(super) const FILTER_VALUE_FLAGS: &[&str] = &[
    "--test",
    "--bin",
    "--example",
    "--bench",
    "-p",
    "--package",
    "--features",
    "-F",
    "-k",
    "-m",
    "-t",
    "--skip",
    "--test-threads",
    "-run",
    "--run",
    "-count",
    "--count",
    "--grep",
    "--testNamePattern",
    "--test-name-pattern",
    "--test-skip-pattern",
    "--tb",
    "--maxfail",
    "--timeout",
    "-timeout",
    "-j",
    "--jobs",
];

/// A positional filter: a test name, a module path or a file. Not an option, not `K=v` (make
/// and dotnet read those as settings).
pub(super) fn filter_word(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '-' | '/' | '\\' | ',' | '+')
        })
}

/// The extra arguments after a declared argv, when each only filters what it runs: the paths
/// among them, which must stay inside the worktree. `None` when one is anything else.
pub(super) fn filter_args(extra: &[&str]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut it = extra.iter();
    while let Some(&a) = it.next() {
        if a == "--" || FILTER_FLAGS.contains(&a) {
            continue;
        }
        if FILTER_VALUE_FLAGS.contains(&a) {
            it.next()?;
            continue;
        }
        if let Some((flag, _)) = a.split_once('=')
            && flag.starts_with('-')
        {
            if !FILTER_VALUE_FLAGS.contains(&flag) {
                return None;
            }
            continue;
        }
        if !filter_word(a) {
            return None;
        }
        // A file or directory (`tests/test_x.py::test_y`, `./pkg/...`): kept inside.
        let path = a.split("::").next().unwrap_or(a);
        if path.contains(['/', '\\']) || path.starts_with('.') {
            paths.push(path.trim_end_matches("...").to_owned());
        }
    }
    Some(paths)
}

/// The words after `declared` when `t` starts with it. A declared `{name}` word (commands.json's
/// `testRelated`) stands for one filter word.
pub(super) fn after_declared<'a, 'b>(
    t: &'b [&'a str],
    declared: &[String],
) -> Option<&'b [&'a str]> {
    if declared.is_empty() || t.len() < declared.len() {
        return None;
    }
    let ok = declared.iter().zip(t).all(|(d, w)| {
        let hole = d.len() > 2 && d.starts_with('{') && d.ends_with('}');
        if hole { filter_word(w) } else { d == w }
    });
    ok.then(|| &t[declared.len()..])
}

/// Runner profiles the tiered gate adds to [`runner`]: `node --test` and `npm|pnpm|yarn test`
/// with filter arguments. Their writes go only to scratch dirs. The paths they must keep
/// inside the worktree.
pub(super) fn tier_profile(t: &[&str]) -> Option<Vec<String>> {
    match t {
        ["node", "--test", rest @ ..] => {
            let mut paths = Vec::new();
            let mut it = rest.iter();
            while let Some(&a) = it.next() {
                match a {
                    "--test-only" | "--no-warnings" => {}
                    "--test-name-pattern"
                    | "--test-skip-pattern"
                    | "--test-concurrency"
                    | "--test-timeout" => {
                        it.next()?;
                    }
                    _ if a.starts_with("--test-reporter=") => {
                        let v = &a["--test-reporter=".len()..];
                        if !matches!(v, "spec" | "tap" | "dot") {
                            return None;
                        }
                    }
                    _ if [
                        "--test-name-pattern=",
                        "--test-skip-pattern=",
                        "--test-concurrency=",
                        "--test-timeout=",
                    ]
                    .iter()
                    .any(|p| a.starts_with(p)) => {}
                    _ if filter_word(a) => paths.push(a.to_owned()),
                    _ => return None,
                }
            }
            Some(paths)
        }
        ["npm" | "pnpm" | "yarn", "test" | "t", rest @ ..]
        | ["npm" | "pnpm" | "yarn", "run", "test", rest @ ..] => filter_args(rest),
        _ => None,
    }
}

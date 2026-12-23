//! `cargo xtask affected -- <files...>`: runs only the test targets a change maps to, so a red
//! change fails before the full check. It is a quick first look, never a replacement for
//! `cargo xtask ci`: a path with no quick target selects nothing.
//!
//! `cargo xtask affected --merge -- <files...>` is what a merge can run while the full check
//! waits for the last one: formatting, clippy over every target (so all tests still compile),
//! then the selection widened by [`related_tests`]. It does not print what it selected.
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// The cargo test targets a set of changed files selects.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Affected {
    /// `--lib`: a file under `crates/*/src/` changed.
    pub lib: bool,
    /// `--bins`: a file under `xtask/src/` changed (xtask has no library).
    pub bins: bool,
    /// `--test <name>`: integration tests that changed and still exist.
    pub tests: BTreeSet<String>,
}

impl Affected {
    /// The cargo arguments that run the selection; `None` when nothing is selected.
    fn cargo_args(&self) -> Option<Vec<String>> {
        if *self == Self::default() {
            return None;
        }
        // `--workspace`, not `-p`: selecting packages can change features and force a rebuild.
        let mut args: Vec<String> = ["test", "--workspace", "--no-fail-fast"]
            .map(str::to_owned)
            .into();
        if self.lib {
            args.push("--lib".to_owned());
        }
        if self.bins {
            args.push("--bins".to_owned());
        }
        for name in &self.tests {
            args.extend(["--test".to_owned(), name.clone()]);
        }
        Some(args)
    }
}

/// Maps repo-relative changed `files` (either slash) to test targets. A deleted test file selects
/// nothing, since cargo fails on a `--test` name with no target.
pub fn select(root: &Path, files: &[String]) -> Affected {
    let mut out = Affected::default();
    for file in files {
        let file = file.replace('\\', "/");
        let parts: Vec<&str> = file.split('/').collect();
        match parts.as_slice() {
            ["crates", _, "src", _, ..] => out.lib = true,
            ["xtask", "src", _, ..] => out.bins = true,
            ["crates", _, "tests", name] => {
                if let Some(name) = name.strip_suffix(".rs")
                    && root.join(&file).is_file()
                {
                    out.tests.insert(name.to_owned());
                }
            }
            _ => {}
        }
    }
    out
}

/// Integration tests to run for a source file no test name matches: broad and quick to read.
const FALLBACK_TESTS: [&str; 3] = ["cli_contracts", "golden", "hooks"];

/// The integration tests a merge of `files` runs: those whose file name shares a word with a
/// changed source path (`src/service/merge/gate.rs` selects `merge*` and `gate*`), and
/// [`FALLBACK_TESTS`] for a source file or test helper that matches none.
pub fn related_tests(files: &[String], tests: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for file in files {
        let file = file.replace('\\', "/");
        let Some(rest) = file.strip_prefix("crates/") else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').skip(1).collect();
        let words: Vec<&str> = match parts.as_slice() {
            ["src", "runner", rest @ ..] => std::iter::once("run").chain(words_of(rest)).collect(),
            ["src", rest @ ..] => words_of(rest).collect(),
            ["tests", "common", ..] => Vec::new(),
            _ => continue,
        };
        let hits: Vec<&String> = tests
            .iter()
            .filter(|t| t.split('_').any(|w| words.contains(&w)))
            .collect();
        if hits.is_empty() {
            let known = |f: &&str| tests.iter().any(|t| t == f);
            out.extend(
                FALLBACK_TESTS
                    .iter()
                    .copied()
                    .filter(known)
                    .map(str::to_owned),
            );
        }
        out.extend(hits.into_iter().cloned());
    }
    out
}

/// The words of a source path that can name a test; layer names such as `service` do not.
fn words_of<'a>(parts: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
    parts
        .iter()
        .flat_map(|p| p.trim_end_matches(".rs").split('_'))
        .filter(|w| !matches!(*w, "mod" | "lib" | "main" | "service" | "cli" | "runner"))
}

/// The names of the integration test files in `root`'s crates.
fn test_names(root: &Path) -> Vec<String> {
    let crates = std::fs::read_dir(root.join("crates")).into_iter().flatten();
    crates
        .flatten()
        .flat_map(|c| {
            std::fs::read_dir(c.path().join("tests"))
                .into_iter()
                .flatten()
        })
        .flatten()
        .filter_map(|f| Some(f.file_name().to_str()?.strip_suffix(".rs")?.to_owned()))
        .collect()
}

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let (merge, files) = match args {
        [sep, files @ ..] if sep == "--" => (false, files),
        [flag, sep, files @ ..] if flag == "--merge" && sep == "--" => (true, files),
        _ => anyhow::bail!("usage: cargo xtask affected [--merge] -- <files...>"),
    };
    let mut selected = select(root, files);
    if merge {
        selected
            .tests
            .extend(related_tests(files, &test_names(root)));
        cargo(root, &["fmt", "--all", "--check"])?;
        #[rustfmt::skip]
        cargo(root, &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])?;
    }
    let Some(args) = selected.cargo_args() else {
        println!("affected: nothing quick to run");
        return Ok(());
    };
    if !merge {
        eprintln!("xtask affected: cargo {}", args.join(" "));
    }
    cargo(root, &args)
}

/// Runs cargo in `root` and exits with its code when it fails.
fn cargo<S: AsRef<std::ffi::OsStr>>(root: &Path, args: &[S]) -> anyhow::Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = Command::new(cargo).args(args).current_dir(root).status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Selects in a scratch root that holds only `crates/thrust/tests/{merge,common/fake_claude}.rs`.
    fn pick(files: &[&str]) -> Affected {
        let dir = tempfile::tempdir().unwrap();
        let tests = dir.path().join("crates/thrust/tests");
        std::fs::create_dir_all(tests.join("common")).unwrap();
        std::fs::write(tests.join("merge.rs"), "").unwrap();
        std::fs::write(tests.join("common/fake_claude.rs"), "").unwrap();
        let files: Vec<String> = files.iter().map(|f| (*f).to_owned()).collect();
        select(dir.path(), &files)
    }

    #[test]
    fn source_files_select_their_unit_tests() {
        let lib = Affected {
            lib: true,
            ..Default::default()
        };
        assert_eq!(pick(&["crates/thrust-core/src/glob.rs"]), lib);
        assert_eq!(pick(&["crates\\thrust\\src\\cli\\doctor.rs"]), lib);
        let bins = Affected {
            bins: true,
            ..Default::default()
        };
        assert_eq!(pick(&["xtask/src/eval/corpus.rs"]), bins);
    }

    #[test]
    fn a_test_file_selects_its_target_only_while_it_exists() {
        let merge = Affected {
            tests: BTreeSet::from(["merge".to_owned()]),
            ..Default::default()
        };
        assert_eq!(pick(&["crates/thrust/tests/merge.rs"]), merge);
        assert_eq!(
            pick(&["crates/thrust/tests/deleted.rs"]),
            Affected::default()
        );
    }

    #[test]
    fn helpers_docs_and_manifests_select_nothing() {
        let got = pick(&[
            "crates/thrust/tests/common/fake_claude.rs",
            "docs/eval.md",
            "crates/thrust/Cargo.toml",
        ]);
        assert_eq!(got, Affected::default());
        assert_eq!(got.cargo_args(), None);
    }

    #[test]
    fn a_merge_widens_a_source_change_to_the_tests_named_like_it() {
        let names = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let tests = names(&[
            "merge",
            "merge_batch",
            "gate",
            "golden",
            "run_mode",
            "cli_plan",
        ]);
        let pick = |f: &str| {
            related_tests(&names(&[f]), &tests)
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pick("crates/thrust/src/service/merge/gate.rs"),
            ["gate", "merge", "merge_batch"]
        );
        assert_eq!(pick("crates\\thrust\\src\\runner\\mod.rs"), ["run_mode"]);
        assert_eq!(pick("crates/thrust/src/cli/mod.rs"), ["golden"]);
        assert_eq!(pick("crates/thrust/tests/common/mod.rs"), ["golden"]);
        assert!(pick("docs/merge.md").is_empty());
    }

    #[test]
    fn a_mixed_change_becomes_one_cargo_command() {
        let got = pick(&[
            "crates/thrust/tests/merge.rs",
            "xtask/src/main.rs",
            "crates/thrust/src/lib.rs",
        ]);
        assert_eq!(
            got.cargo_args().unwrap().join(" "),
            "test --workspace --no-fail-fast --lib --bins --test merge"
        );
    }
}

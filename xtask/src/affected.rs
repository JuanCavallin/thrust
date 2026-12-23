//! `cargo xtask affected -- <files...>`: runs only the test targets a change maps to, so a red
//! change fails before the full check. It is a quick first look, never a replacement for
//! `cargo xtask ci`: a path with no quick target selects nothing.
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

pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let files = match args {
        [sep, files @ ..] if sep == "--" => files,
        _ => anyhow::bail!("usage: cargo xtask affected -- <files...>"),
    };
    let Some(args) = select(root, files).cargo_args() else {
        println!("affected: nothing quick to run");
        return Ok(());
    };
    eprintln!("xtask affected: cargo {}", args.join(" "));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = Command::new(cargo).args(&args).current_dir(root).status()?;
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

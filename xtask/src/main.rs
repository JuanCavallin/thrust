//! Release and fixture helpers. `golden` is the normalizer the golden-fixture harness uses;
//! `sync-skills` copies the plan-format block into the skills; `cards` regenerates every copy of
//! the session card (the skill's worker block and the golden files) from `docs/card.md`; `ci`
//! checks the card copies and the docs (`docs`) and runs fmt, clippy and tests;
//! `size` builds the release binary and checks it against the 6 MiB budget; `bench orch` runs the
//! orchestration benchmark on the fake `claude` (`--check`: against the stored thresholds); `eval`
//! runs paired arms on the eval set and the bench fixtures (docs/eval.md); `brief` runs cargo and
//! prints only errors, failing tests and a count (`ci --brief` does it for each step);
//! `suite` runs every test program, several at a time, and goes on where a killed run stopped;
//! `affected` runs only the test targets the named changed files map to.
mod affected;
mod bench_orch;
mod brief;
mod cards;
mod docs;
mod eval;
mod golden;
mod sim_sweep;
mod size;
mod suite;
mod sync_skills;

use std::path::{Path, PathBuf};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = workspace_root();
    let root = root.as_path();
    match args.first().map(String::as_str) {
        Some("suite") => suite::run(root),
        Some("docs") => docs::run(root, &args[1..]),
        Some("sync-skills") => sync_skills::run(root, &args[1..]).map_err(anyhow::Error::msg),
        Some("cards") => cards::run(root, &args[1..]),
        Some("ci") => ci(root, args.get(1).map(String::as_str) == Some("--brief")),
        Some("brief") => brief::run(root, &args[1..]),
        Some("affected") => affected::run(root, &args[1..]),
        Some("size") => size::run(root, &args[1..]),
        Some("bench") => bench_orch::run(root, &args[1..]),
        Some("eval") => eval::run(root, &args[1..]),
        Some("sim") => sim_sweep::run(root, &args[1..]),
        _ => anyhow::bail!(
            "usage: cargo xtask sync-skills [--check] | cargo xtask cards [--check] \
             | cargo xtask ci [--brief] | cargo xtask affected [--merge] -- <files...> | cargo xtask suite | cargo xtask size \
             | cargo xtask bench orch [--check] [--thresholds <file>] \
             | cargo xtask eval --fingerprint A,B --runs N --budget <usd> [--dry-run] \
             | cargo xtask sim sweep [--history <dir>] [--workers 1,2,4,8] [--max-files 2,5,15] [--json] \
             | cargo xtask brief [--max-lines N] [--log <file|->] [-- <cargo args>]"
        ),
    }
}

/// The checks every commit must pass (CLAUDE.md), as one command a board can verify with:
/// `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, a build of the tests
/// (`cargo test --no-run`, so compile and test time are recorded apart) and the tests
/// ([`test_steps`]), with `thrust structure check` after clippy; first, without a build, that no copy of the session card is stale
/// (`cards --check`). `brief` prints each cargo step through [`brief::run_cargo`] instead of
/// cargo's whole output. `THRUST_NEXTEST=1` runs the tests with cargo-nextest.
fn ci(root: &Path, brief: bool) -> anyhow::Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let nextest = std::env::var("THRUST_NEXTEST").is_ok_and(|v| v == "1");
    if nextest
        && !std::process::Command::new(&cargo)
            .args(["nextest", "--version"])
            .current_dir(root)
            .output()?
            .status
            .success()
    {
        anyhow::bail!("THRUST_NEXTEST=1 needs cargo-nextest, which is not installed");
    }
    eprintln!("xtask ci: cards --check");
    let started = std::time::Instant::now();
    let cards = cards::run(root, &["--check".to_owned()]);
    eprintln!(
        "xtask ci: step cards {} {}ms",
        if cards.is_ok() { "ok" } else { "failed" },
        started.elapsed().as_millis()
    );
    cards?;
    eprintln!("xtask ci: docs");
    docs::run(root, &[])?;
    let base = std::env::var("THRUST_STRUCTURE_BASE").unwrap_or_default();
    let steps: [(&str, Vec<Vec<&str>>); 5] = [
        ("fmt", vec![vec!["fmt", "--all", "--check"]]),
        (
            "clippy",
            vec![vec![
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ]],
        ),
        ("structure", vec![structure_step(&base)]),
        ("build", vec![vec!["test", "--workspace", "--no-run"]]),
        ("test", test_steps(nextest)),
    ];
    for (name, commands) in steps {
        let started = std::time::Instant::now();
        // Every command of a step runs, so red tests do not hide red doctests.
        let mut failed = None;
        for args in commands {
            eprintln!("xtask ci: cargo {}", args.join(" "));
            let ok = if brief {
                brief::run_cargo(root, &args, 30)? == 0
            } else {
                std::process::Command::new(&cargo)
                    .args(&args)
                    .current_dir(root)
                    .status()?
                    .success()
            };
            if !ok {
                failed.get_or_insert_with(|| args.join(" "));
            }
        }
        // One timing line per step, read back by the merge gate's ledger.
        eprintln!(
            "xtask ci: step {name} {} {}ms",
            if failed.is_none() { "ok" } else { "failed" },
            started.elapsed().as_millis()
        );
        if let Some(args) = failed {
            anyhow::bail!("cargo {args} failed");
        }
    }
    Ok(())
}

/// The structure check, against `base` when it is not empty, else against the command's default.
fn structure_step(base: &str) -> Vec<&str> {
    let mut args = vec!["run", "-q", "-p", "thrust-board", "--bin", "thrust", "--"];
    args.extend(["structure", "check"]);
    if !base.is_empty() {
        args.extend(["--base", base]);
    }
    args
}

/// The cargo commands of the test step. Every test binary runs, so one red binary does not hide
/// the next. Neither [`suite`] nor nextest runs doctests, so they follow on their own.
fn test_steps(nextest: bool) -> Vec<Vec<&'static str>> {
    if nextest {
        vec![
            vec!["nextest", "run", "--workspace", "--no-fail-fast"],
            vec!["test", "--workspace", "--doc"],
        ]
    } else {
        vec![vec!["xtask", "suite"], vec!["test", "--workspace", "--doc"]]
    }
}

/// The workspace root, found from the current directory so a cached xtask binary built in another
/// (since deleted) worktree still works; falls back to the compile-time manifest dir's parent.
fn workspace_root() -> PathBuf {
    std::env::current_dir()
        .ok()
        .and_then(|cwd| find_root(&cwd))
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("xtask sits in the workspace root")
                .to_path_buf()
        })
}

/// The first directory at or above `start` whose Cargo.toml has a line starting with `[workspace]`.
fn find_root(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| {
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
        manifest
            .lines()
            .any(|l| l.starts_with("[workspace]"))
            .then(|| dir.to_path_buf())
    })
}

#[cfg(test)]
mod tests {
    use super::{find_root, structure_step, test_steps};

    #[test]
    fn nextest_replaces_the_test_step_only_when_asked() {
        assert_eq!(
            test_steps(false),
            [&["xtask", "suite"][..], &["test", "--workspace", "--doc"]]
        );
        assert_eq!(
            test_steps(true),
            [
                vec!["nextest", "run", "--workspace", "--no-fail-fast"],
                vec!["test", "--workspace", "--doc"]
            ]
        );
    }

    #[test]
    fn the_structure_step_passes_a_base_only_when_there_is_one() {
        assert!(structure_step("").ends_with(&["structure", "check"]));
        assert!(structure_step("abc").ends_with(&["structure", "check", "--base", "abc"]));
    }

    #[test]
    fn finds_nearest_workspace_manifest_upwards() {
        let base = std::env::temp_dir().join(format!("xtask-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let member = base.join("crates").join("member");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(base.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::write(member.join("Cargo.toml"), "[package]\nname = \"m\"\n").unwrap();
        let found = find_root(&member);
        let none = find_root(&base.join("crates")).map(|p| p == base);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(found, Some(base));
        assert_eq!(none, Some(true));
    }
}

//! The release size budget (CLAUDE.md: release binary under 6 MB): build the release `thrust`
//! binary and fail if it is 6 MiB or larger. CI runs it on every OS, since the size is per target.
//!
//! Built as the `size` test target of xtask (see xtask/Cargo.toml), so it runs as
//! `cargo test -p xtask --test size -- --ignored`; `run` is written to back a
//! `cargo xtask size` subcommand once main.rs dispatches to it.
use std::path::{Path, PathBuf};

/// The budget: the binary must be strictly smaller than 6 MiB.
pub const LIMIT: u64 = 6 * 1024 * 1024;

/// Builds `thrust-board` in release and checks the `thrust` binary against [`LIMIT`].
pub fn run(root: &Path, args: &[String]) -> anyhow::Result<()> {
    if let Some(extra) = args.first() {
        anyhow::bail!("the size check takes no arguments (got {extra})");
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let build = ["build", "--release", "--locked", "-p", "thrust-board"];
    eprintln!("xtask size: cargo {}", build.join(" "));
    let status = std::process::Command::new(&cargo)
        .args(build)
        .current_dir(root)
        .status()?;
    if !status.success() {
        anyhow::bail!("cargo {} failed ({status})", build.join(" "));
    }
    let bin = binary_path(root);
    let size = std::fs::metadata(&bin)
        .map_err(|e| anyhow::anyhow!("{}: {e}", bin.display()))?
        .len();
    let report = check(size, LIMIT).map_err(anyhow::Error::msg)?;
    println!("{}: {report}", bin.display());
    Ok(())
}

/// The release binary: under `CARGO_TARGET_DIR` (relative to the workspace root) when set, else
/// under `target`.
fn binary_path(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target"));
    root.join(target)
        .join("release")
        .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
}

/// `Ok` with a one-line report when `size` is under `limit`, `Err` with the overrun otherwise.
fn check(size: u64, limit: u64) -> Result<String, String> {
    let line = format!(
        "{size} bytes ({:.2} MiB), limit {limit} bytes ({:.2} MiB)",
        mib(size),
        mib(limit)
    );
    if size < limit {
        Ok(format!("{line}, {} bytes to spare", limit - size))
    } else {
        Err(format!(
            "release binary too large: {line}, over by {} bytes",
            size - limit + 1
        ))
    }
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::{LIMIT, check, run};
    use std::path::Path;

    /// The real check: a release build (minutes), so CI runs it on its own with `--ignored`.
    #[test]
    #[ignore = "release build; run with: cargo test -p xtask --test size -- --ignored"]
    fn release_binary_is_under_the_size_budget() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask sits in the workspace root");
        if let Err(e) = run(root, &[]) {
            panic!("{e}");
        }
    }

    #[test]
    fn size_under_limit_passes() {
        let report = check(LIMIT - 1, LIMIT).unwrap();
        assert!(report.contains(", 1 bytes to spare"), "{report}");
    }

    #[test]
    fn size_at_limit_fails() {
        let err = check(LIMIT, LIMIT).unwrap_err();
        assert!(err.contains("over by 1 bytes"), "{err}");
    }

    #[test]
    fn size_check_fails_on_a_limit_below_the_size() {
        let err = check(7_474_176, LIMIT).unwrap_err();
        assert!(err.contains("too large: 7474176 bytes"), "{err}");
        assert!(check(6_000_000, 5_999_999).is_err());
        assert!(check(6_000_000, 6_000_001).is_ok());
    }
}

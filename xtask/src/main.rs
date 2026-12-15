//! Release and fixture helpers. `golden` is the normalizer the golden-fixture harness uses;
//! `sync-skills` copies the plan-format block into the skills; `ci` runs fmt, clippy and tests.
mod golden;
mod sync_skills;

use std::path::Path;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace root");
    match args.first().map(String::as_str) {
        Some("sync-skills") => sync_skills::run(root, &args[1..]).map_err(anyhow::Error::msg),
        Some("ci") => ci(root),
        _ => anyhow::bail!("usage: cargo xtask sync-skills [--check] | cargo xtask ci"),
    }
}

/// The checks every commit must pass (CLAUDE.md), as one command a board can verify with:
/// `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`.
fn ci(root: &Path) -> anyhow::Result<()> {
    let steps: [&[&str]; 3] = [
        &["fmt", "--all", "--check"],
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
        &["test", "--workspace"],
    ];
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    for args in steps {
        eprintln!("xtask ci: cargo {}", args.join(" "));
        let status = std::process::Command::new(&cargo)
            .args(args)
            .current_dir(root)
            .status()?;
        if !status.success() {
            anyhow::bail!("cargo {} failed ({status})", args.join(" "));
        }
    }
    Ok(())
}

//! Release and fixture helpers. `golden` is the normalizer the golden-fixture harness uses;
//! `sync-skills` copies the plan-format block into the skills; release helpers arrive later.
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
        _ => anyhow::bail!("usage: cargo xtask sync-skills [--check]"),
    }
}

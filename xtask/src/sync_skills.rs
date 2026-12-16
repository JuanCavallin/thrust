//! `cargo xtask sync-skills [--check]`: copies the plan-format block of `docs/plan-format.md`
//! into the skill that teaches it (the plan skill; the board and board-worker skills route plan
//! writing through it, so the block is loaded once). Installed plugins only carry their own directory, so the block
//! cannot be a link. `--check` changes nothing and fails when a copy differs; CI runs it, and
//! `crates/thrust/tests/plugin_shim.rs` (`skills_in_sync`) includes this file to run the same check.
//!
//! std only, so that test can `#[path]`-include it without the xtask crate's dependencies.

use std::fs;
use std::path::{Path, PathBuf};

pub const SOURCE: &str = "docs/plan-format.md";
pub const TARGETS: &[&str] = &["plugins/thrust-board/skills/plan/SKILL.md"];
const BEGIN: &str = "<!-- plan-format:begin -->";
const END: &str = "<!-- plan-format:end -->";

/// The `BEGIN ... END` span of `text`, markers included, as byte offsets.
fn span(text: &str, what: &Path) -> Result<(usize, usize), String> {
    let start = text
        .find(BEGIN)
        .ok_or_else(|| format!("{}: no {BEGIN} marker", what.display()))?;
    let end = text[start..]
        .find(END)
        .map(|i| start + i + END.len())
        .ok_or_else(|| format!("{}: no {END} after {BEGIN}", what.display()))?;
    if text[end..].contains(BEGIN) {
        return Err(format!(
            "{}: more than one plan-format block",
            what.display()
        ));
    }
    Ok((start, end))
}

/// Brings every target in line with the source under `root`, or with `check` only reports.
/// Returns the targets that differed (and, without `check`, were rewritten).
pub fn sync(root: &Path, check: bool) -> Result<Vec<PathBuf>, String> {
    let read = |p: &Path| fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let src_path = root.join(SOURCE);
    let src = read(&src_path)?;
    let (s, e) = span(&src, &src_path)?;
    let block = &src[s..e];
    let mut drifted = Vec::new();
    for t in TARGETS {
        let path = root.join(t);
        let text = read(&path)?;
        let (ts, te) = span(&text, &path)?;
        if &text[ts..te] == block {
            continue;
        }
        if !check {
            let new = format!("{}{block}{}", &text[..ts], &text[te..]);
            fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        drifted.push(path);
    }
    Ok(drifted)
}

/// The CLI entry: `--check` fails on drift; otherwise rewrites and lists what changed.
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => return Err("usage: cargo xtask sync-skills [--check]".into()),
    };
    let drifted = sync(root, check)?;
    if check && !drifted.is_empty() {
        let list: Vec<String> = drifted.iter().map(|p| p.display().to_string()).collect();
        return Err(format!(
            "plan-format block differs from {SOURCE} in: {}; run `cargo xtask sync-skills`",
            list.join(", ")
        ));
    }
    for p in &drifted {
        println!("updated {}", p.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(skill: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xtask-sync-{}-{}", std::process::id(), skill.len()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::create_dir_all(dir.join(TARGETS[0]).parent().unwrap()).unwrap();
        fs::write(
            dir.join(SOURCE),
            format!("intro\n{BEGIN}\nnew rules\n{END}\noutro\n"),
        )
        .unwrap();
        fs::write(dir.join(TARGETS[0]), skill).unwrap();
        dir
    }

    #[test]
    fn check_reports_drift_and_sync_fixes_it() {
        let dir = tree(&format!("# Skill\n{BEGIN}\nold\n{END}\ntail\n"));
        assert_eq!(sync(&dir, true).unwrap().len(), 1);
        assert!(run(&dir, &["--check".into()]).is_err());
        assert_eq!(sync(&dir, false).unwrap().len(), 1);
        let text = fs::read_to_string(dir.join(TARGETS[0])).unwrap();
        assert_eq!(text, format!("# Skill\n{BEGIN}\nnew rules\n{END}\ntail\n"));
        assert!(sync(&dir, true).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_marker_is_an_error() {
        let dir = tree("# Skill without a block\n");
        assert!(
            sync(&dir, true)
                .unwrap_err()
                .contains("no <!-- plan-format:begin")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn repo_skills_are_in_sync() {
        // Also compiled into crates/thrust's shim test, so find the root rather than assume it.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .find(|d| d.join(SOURCE).is_file())
            .unwrap();
        assert_eq!(sync(root, true).unwrap(), Vec::<PathBuf>::new());
    }
}

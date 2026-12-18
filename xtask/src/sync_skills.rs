//! `cargo xtask sync-skills [--check]`: copies generated blocks from their `docs/` source into
//! the skills that carry them. Installed plugins only carry their own directory, so a block
//! cannot be a link:
//! - the plan-format block of `docs/plan-format.md` into the plan skill (the board and
//!   board-worker skills route plan writing through it, so the block is loaded once);
//! - the worker part of the session card, `docs/card.md`, into the board-worker skill, which a
//!   dispatched subagent loads without the SessionStart context that carries the card.
//!
//! `--check` changes nothing and fails when a copy differs; CI runs it, and
//! `crates/thrust/tests/plugin_shim.rs` (`skills_in_sync`) includes this file to run the same check.
//!
//! std only, so that test can `#[path]`-include it without the xtask crate's dependencies.

use std::fs;
use std::path::{Path, PathBuf};

/// One generated block: the `begin ... end` span of `source`, markers included, copied into each
/// target.
#[derive(Clone, Copy)]
pub struct Block {
    pub source: &'static str,
    pub begin: &'static str,
    pub end: &'static str,
    pub targets: &'static [&'static str],
}

const PLAN_FORMAT: Block = Block {
    source: "docs/plan-format.md",
    begin: "<!-- plan-format:begin -->",
    end: "<!-- plan-format:end -->",
    targets: &["plugins/thrust-board/skills/plan/SKILL.md"],
};

/// The card's worker part. `cargo xtask cards` also keeps the other copies of the card in step.
const CARD: Block = Block {
    source: "docs/card.md",
    begin: "<!-- worker:begin -->",
    end: "<!-- worker:end -->",
    targets: &["plugins/thrust-board/skills/board-worker/SKILL.md"],
};

pub const BLOCKS: &[Block] = &[PLAN_FORMAT, CARD];

/// The `begin ... end` span of `text`, markers included, as byte offsets.
fn span(text: &str, b: &Block, what: &Path) -> Result<(usize, usize), String> {
    let start = text
        .find(b.begin)
        .ok_or_else(|| format!("{}: no {} marker", what.display(), b.begin))?;
    let end = text[start..]
        .find(b.end)
        .map(|i| start + i + b.end.len())
        .ok_or_else(|| format!("{}: no {} after {}", what.display(), b.end, b.begin))?;
    if text[end..].contains(b.begin) {
        return Err(format!(
            "{}: more than one {} block",
            what.display(),
            b.begin
        ));
    }
    Ok((start, end))
}

/// Brings every target of `blocks` in line with its source under `root`, or with `check` only
/// reports. Returns the targets that differed (and, without `check`, were rewritten).
fn sync_blocks(root: &Path, blocks: &[Block], check: bool) -> Result<Vec<PathBuf>, String> {
    let read = |p: &Path| fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
    let mut drifted = Vec::new();
    for b in blocks {
        let src_path = root.join(b.source);
        let src = read(&src_path)?;
        let (s, e) = span(&src, b, &src_path)?;
        let block = &src[s..e];
        for t in b.targets {
            let path = root.join(t);
            let text = read(&path)?;
            let (ts, te) = span(&text, b, &path)?;
            if &text[ts..te] == block {
                continue;
            }
            if !check {
                let new = format!("{}{block}{}", &text[..ts], &text[te..]);
                fs::write(&path, new).map_err(|e| format!("{}: {e}", path.display()))?;
            }
            drifted.push(path);
        }
    }
    Ok(drifted)
}

/// [`sync_blocks`] over [`BLOCKS`].
pub fn sync(root: &Path, check: bool) -> Result<Vec<PathBuf>, String> {
    sync_blocks(root, BLOCKS, check)
}

/// [`sync_blocks`] over the card's block alone: the skill part of `cargo xtask cards`.
pub fn sync_card(root: &Path, check: bool) -> Result<Vec<PathBuf>, String> {
    sync_blocks(root, &[CARD], check)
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
        let sources: Vec<&str> = BLOCKS.iter().map(|b| b.source).collect();
        return Err(format!(
            "a generated block differs from its source ({}) in: {}; run `cargo xtask sync-skills`",
            sources.join(", "),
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

    const TEST: &[Block] = &[Block {
        source: "docs/src.md",
        begin: "<!-- x:begin -->",
        end: "<!-- x:end -->",
        targets: &["skills/a/SKILL.md"],
    }];

    fn tree(skill: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("xtask-sync-{}-{}", std::process::id(), skill.len()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("docs")).unwrap();
        fs::create_dir_all(dir.join(TEST[0].targets[0]).parent().unwrap()).unwrap();
        fs::write(
            dir.join(TEST[0].source),
            "intro\n<!-- x:begin -->\nnew rules\n<!-- x:end -->\noutro\n",
        )
        .unwrap();
        fs::write(dir.join(TEST[0].targets[0]), skill).unwrap();
        dir
    }

    #[test]
    fn check_reports_drift_and_sync_fixes_it() {
        let dir = tree("# Skill\n<!-- x:begin -->\nold\n<!-- x:end -->\ntail\n");
        assert_eq!(sync_blocks(&dir, TEST, true).unwrap().len(), 1);
        assert_eq!(sync_blocks(&dir, TEST, false).unwrap().len(), 1);
        let text = fs::read_to_string(dir.join(TEST[0].targets[0])).unwrap();
        assert_eq!(
            text,
            "# Skill\n<!-- x:begin -->\nnew rules\n<!-- x:end -->\ntail\n"
        );
        assert!(sync_blocks(&dir, TEST, true).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_marker_is_an_error() {
        let dir = tree("# Skill without a block\n");
        assert!(
            sync_blocks(&dir, TEST, true)
                .unwrap_err()
                .contains("no <!-- x:begin")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn repo_skills_are_in_sync() {
        // Also compiled into crates/thrust's shim test, so find the root rather than assume it.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .find(|d| d.join(BLOCKS[0].source).is_file())
            .unwrap();
        assert_eq!(sync(root, true).unwrap(), Vec::<PathBuf>::new());
        assert!(run(root, &["--check".into()]).is_ok());
    }
}

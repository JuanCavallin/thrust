//! Reads of a revision's tree: which paths exist as files there, and at which blob.

use std::collections::BTreeMap;

use crate::{Git, GitError, validate_rev};

/// Maps each of `paths` that exists as a blob at `rev` to its blob sha. A path that is absent,
/// or is a directory or submodule there, is missing from the map.
pub fn blobs_at(
    git: &Git,
    rev: &str,
    paths: &[String],
) -> Result<BTreeMap<String, String>, GitError> {
    validate_rev(rev)?;
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut args: Vec<&str> = vec!["ls-tree", "-z", "--full-tree", rev, "--"];
    args.extend(paths.iter().map(String::as_str));
    let out = git.run(&args)?;
    let mut map = BTreeMap::new();
    for entry in out.stdout.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let s = String::from_utf8_lossy(entry);
        // `<mode> SP <type> SP <sha> TAB <path>`
        let Some((meta, path)) = s.split_once('\t') else {
            continue;
        };
        let mut f = meta.split(' ');
        if let (Some(_mode), Some("blob"), Some(sha)) = (f.next(), f.next(), f.next())
            && paths.iter().any(|p| p == path)
        {
            map.insert(path.to_string(), sha.to_string());
        }
    }
    Ok(map)
}

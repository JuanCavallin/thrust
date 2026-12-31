//! Checks what a session reports: its text, its paths and its patch.

use super::*;

/// The files a patch changes, and those of them that it creates.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PatchPaths {
    pub(super) touched: Vec<String>,
    pub(super) created: Vec<String>,
}

/// Reads the file names of a `git diff`. Hunks are skipped by their line counts, so that a changed
/// line that looks like a header is not taken for one.
pub(super) fn patch_paths(patch: &str) -> std::result::Result<PatchPaths, String> {
    let mut out = PatchPaths::default();
    let (mut old, mut new) = (0u64, 0u64);
    // The file of a `diff --git` line; none where the two names differ, as for a rename.
    let mut file: Option<String> = None;
    let mut unnamed = false;
    let mut creates = false;
    let add = |list: &mut Vec<String>, p: &str| {
        if !list.iter().any(|x| x == p) {
            list.push(p.to_owned());
        }
    };
    for line in patch.lines() {
        if old > 0 || new > 0 {
            let (o, n) = match line.bytes().next() {
                None | Some(b' ') => (1, 1),
                Some(b'-') => (1, 0),
                Some(b'+') => (0, 1),
                Some(b'\\') => (0, 0),
                Some(_) => return Err("a hunk is shorter than its header says".into()),
            };
            if o > old || n > new {
                return Err("a hunk is longer than its header says".into());
            }
            (old, new) = (old - o, new - n);
            continue;
        }
        let header = ["diff --git ", "--- ", "+++ ", "rename ", "copy "];
        if line.contains('"') && header.iter().any(|h| line.starts_with(h)) {
            return Err("it names a file with characters git quotes".into());
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if unnamed {
                return Err("it does not name every file it changes".into());
            }
            // `a/<path> b/<path>`: a space in the path makes any other split ambiguous.
            let half = rest.len().saturating_sub(1) / 2;
            let same = match (rest.get(..half), rest.get(half + 1..)) {
                (Some(a), Some(b)) => a
                    .strip_prefix("a/")
                    .filter(|p| b.strip_prefix("b/") == Some(p)),
                _ => None,
            };
            file = same.map(str::to_owned);
            unnamed = file.is_none();
            creates = false;
            if let Some(p) = &file {
                add(&mut out.touched, p);
            }
        } else if line.starts_with("new file mode ") {
            if let Some(p) = &file {
                add(&mut out.created, p);
            }
        } else if let Some(p) = ["rename from ", "copy from "]
            .iter()
            .find_map(|h| line.strip_prefix(h))
        {
            add(&mut out.touched, p);
        } else if let Some(p) = ["rename to ", "copy to "]
            .iter()
            .find_map(|h| line.strip_prefix(h))
        {
            add(&mut out.touched, p);
            add(&mut out.created, p);
            unnamed = false;
        } else if let Some(rest) = line.strip_prefix("--- ") {
            let name = rest.trim_end_matches('\t');
            creates = name == "/dev/null";
            if !creates {
                let p = name
                    .strip_prefix("a/")
                    .ok_or("its file names have no a/ and b/ in front; make it with `git diff`")?;
                add(&mut out.touched, p);
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let name = rest.trim_end_matches('\t');
            if name != "/dev/null" {
                let p = name
                    .strip_prefix("b/")
                    .ok_or("its file names have no a/ and b/ in front; make it with `git diff`")?;
                add(&mut out.touched, p);
                if creates {
                    add(&mut out.created, p);
                }
            }
        } else if line.starts_with("@@@") {
            return Err("it is the diff of a merge".into());
        } else if let Some(rest) = line.strip_prefix("@@ -") {
            if out.touched.is_empty() {
                return Err("a hunk has no file".into());
            }
            let count = |s: Option<&str>| -> Option<u64> {
                match s?.split_once(',') {
                    Some((_, n)) => n.parse().ok(),
                    None => Some(1),
                }
            };
            let mut parts = rest.split(' ');
            let (o, n) = (count(parts.next()), count(parts.next()));
            (old, new) = o.zip(n).ok_or("a hunk header cannot be read")?;
        }
    }
    if old > 0 || new > 0 {
        return Err("it is cut off".into());
    }
    if unnamed {
        return Err("it does not name every file it changes".into());
    }
    if out.touched.is_empty() {
        return Err("it changes no file; make it with `git diff`".into());
    }
    Ok(out)
}

/// `n` with its paths normalised, and the paths its patch creates.
pub(super) fn checked(n: &NewFinding) -> Result<(NewFinding, Vec<String>)> {
    let bad = |m: String| err(Code::Invalid, m);
    for (what, text, most) in [
        ("--problem", &n.problem, MAX_PROBLEM),
        ("--evidence", &n.evidence, MAX_EVIDENCE),
    ] {
        if text.trim().is_empty() {
            return bad(format!("a finding needs {what}"));
        }
        if text.chars().count() > most {
            return bad(format!("{what} takes at most {most} characters"));
        }
    }
    if n.paths.is_empty() || n.paths.len() > MAX_PATHS {
        return bad(format!("a finding names 1 to {MAX_PATHS} files"));
    }
    let clean = |raw: &str| -> Result<String> {
        let refuse = |why: String| BoardError::new(Code::Invalid, format!("path {raw}: {why}"));
        // A drive or another repository's name.
        if raw.contains(':') {
            return Err(refuse("not a path in this repository".into()));
        }
        let path = to_repo_path(raw).map_err(|e| refuse(e.to_string()))?;
        Ok(path.as_str().to_owned())
    };
    let mut paths: Vec<String> = Vec::new();
    for raw in &n.paths {
        let p = clean(raw)?;
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    let mut created = Vec::new();
    if let Some(patch) = &n.patch {
        if patch.len() > MAX_PATCH {
            return bad(format!("a patch takes at most {MAX_PATCH} bytes"));
        }
        let found = match patch_paths(patch) {
            Ok(p) => p,
            Err(why) => return bad(format!("the patch cannot be used: {why}")),
        };
        for p in &found.touched {
            if !paths.contains(&clean(p)?) {
                return bad(format!(
                    "the patch changes {p}, which --paths does not name"
                ));
            }
        }
        for p in &found.created {
            created.push(clean(p)?);
        }
    }
    let new = NewFinding {
        problem: mask_secrets(n.problem.trim()).into_owned(),
        evidence: mask_secrets(n.evidence.trim()).into_owned(),
        paths,
        ..n.clone()
    };
    Ok((new, created))
}

/// Those of `paths` that are not files on the board's target branch. Runs git.
pub(super) fn missing(board: &Board, paths: &[String]) -> Result<Vec<String>> {
    let git = Git::new(Path::new(&board.repo_root));
    let target = board.target_ref.as_deref().unwrap_or("HEAD");
    let Some(tip) = branch_sha(&git, target)? else {
        return err(
            Code::Conflict,
            format!("the target branch {target} does not exist"),
        );
    };
    let is_file = |p: &str| {
        let kind = git.run(&["cat-file", "-t", &format!("{tip}:{p}")]);
        kind.is_ok_and(|o| o.text().trim() == "blob")
    };
    Ok(paths.iter().filter(|p| !is_file(p)).cloned().collect())
}

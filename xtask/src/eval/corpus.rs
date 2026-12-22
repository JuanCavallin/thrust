//! Portable replay tasks and offline reward rescoring. No model is involved.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::{exec, git, hash_hex, read_json, subdirs, tail, walk};

const LIMIT: Duration = Duration::from_secs(300);

fn default_exe(root: &Path) -> PathBuf {
    root.join("target/release")
        .join(format!("thrust{}", std::env::consts::EXE_SUFFIX))
}

fn thrust(exe: &Path, cwd: &Path, args: &[&str], db: &Path) -> anyhow::Result<String> {
    let mut argv = vec![exe.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    let env = [
        (
            "THRUST_BOARD_DB".to_owned(),
            db.to_string_lossy().into_owned(),
        ),
        ("THRUST_PLANNER_SIDECAR".to_owned(), String::new()),
        ("THRUST_PLANNER_PROMPT_FILE".to_owned(), String::new()),
    ];
    let result = exec(&argv, cwd, &env, None, LIMIT)?;
    if result.code != Some(0) {
        bail!("{}: {}", args.join(" "), tail(&result.out, 8));
    }
    Ok(result.out)
}

pub(super) fn rescore(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let [dir, options @ ..] = args else {
        bail!(
            "cargo xtask eval rescore <run-directory> [--thrust <exe>] [--facts <facts.json>] [--mode <mode>]"
        );
    };
    let mut exe = default_exe(root);
    let mut fallback_facts = None;
    let mut mode = "default";
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        let value = options
            .next()
            .with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--thrust" => exe = std::fs::canonicalize(value)?,
            "--facts" => fallback_facts = Some(read_json(Path::new(value))?),
            "--mode" => mode = value,
            _ => bail!("unknown argument {flag}"),
        }
    }
    let dir = std::fs::canonicalize(dir)?;
    let mut files = Vec::new();
    walk(&dir, &mut files)?;
    let cells: BTreeSet<_> = files
        .iter()
        .filter(|p| {
            matches!(
                p.file_name().and_then(|f| f.to_str()),
                Some("completion.txt" | "plan.json")
            ) && p.with_file_name("diff.txt").is_file()
        })
        .filter_map(|p| p.parent())
        .collect();
    if cells.is_empty() {
        bail!(
            "no replay cells with a plan and diff under {}",
            dir.display()
        );
    }
    let tmp = tempfile::tempdir()?;
    let batch = tmp.path().join("rollouts.jsonl");
    let mut writer = BufWriter::new(std::fs::File::create(&batch)?);
    for cell in &cells {
        let raw = cell.join("completion.txt");
        let completion = std::fs::read_to_string(if raw.is_file() {
            raw
        } else {
            cell.join("plan.json")
        })?;
        let diff = std::fs::read_to_string(cell.join("diff.txt"))?;
        let changed = split_paths(&diff);
        let facts_path = cell.join("facts.json");
        let facts = if facts_path.is_file() {
            Some(read_json(&facts_path)?)
        } else {
            fallback_facts.clone()
        };
        serde_json::to_writer(
            &mut writer,
            &json!({ "completion": completion, "changed": changed, "facts": facts }),
        )?;
        writeln!(writer)?;
    }
    writer.flush()?;
    drop(writer);
    let output = thrust(
        &exe,
        tmp.path(),
        &[
            "plan",
            "score",
            "--reward",
            "--batch",
            &batch.to_string_lossy(),
            "--mode",
            mode,
            "--json",
        ],
        &tmp.path().join("unused.sqlite"),
    )?;
    let scored: Vec<Value> = output
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    if scored.len() != cells.len() {
        bail!(
            "batch scorer returned {} rows for {} cells",
            scored.len(),
            cells.len()
        );
    }
    let mut report = tempfile::NamedTempFile::new_in(&dir)?;
    for (cell, score) in cells.into_iter().zip(scored) {
        let relative = cell.strip_prefix(&dir)?;
        let has_facts = cell.join("facts.json").is_file() || fallback_facts.is_some();
        serde_json::to_writer(
            &mut report,
            &json!({"cell": relative, "hasFacts": has_facts, "reward": score}),
        )?;
        writeln!(report)?;
    }
    report.persist(dir.join("reward.jsonl"))?;
    Ok(())
}

pub(super) fn split_paths(diff: &str) -> Vec<&str> {
    if diff.contains('\0') {
        diff.split('\0').filter(|p| !p.is_empty()).collect()
    } else {
        diff.lines().filter(|p| !p.is_empty()).collect()
    }
}

pub(super) fn mine(root: &Path, args: &[String]) -> anyhow::Result<()> {
    let [repo, options @ ..] = args else {
        bail!(
            "cargo xtask eval mine <repo> [--titles <json>] [--repo-id <owner/repo>] [--out <dataset>] [--limit <N>] [--wave <K>] [--thrust <exe>]"
        );
    };
    let repo = std::fs::canonicalize(repo)?;
    let is_thrust = repo == std::fs::canonicalize(root)?;
    let origin = git(&repo, &["remote", "get-url", "origin"]).ok();
    let mut repo_id = origin.as_deref().map(repository_id).unwrap_or_else(|| {
        repo.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    let mut exe = default_exe(root);
    let mut out = root.join("dataset");
    let mut limit = 2000;
    let mut wave = 1usize;
    let mut titles = BTreeMap::<String, String>::new();
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        let value = options
            .next()
            .with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--repo-id" => repo_id = repository_id(value),
            "--thrust" => exe = std::fs::canonicalize(value)?,
            "--out" => out = PathBuf::from(value),
            "--limit" => limit = value.parse().context("--limit takes a positive integer")?,
            "--wave" => wave = value.parse().context("--wave takes a positive integer")?,
            "--titles" => titles = serde_json::from_value(read_json(Path::new(value))?)?,
            _ => bail!("unknown argument {flag}"),
        }
    }
    if limit == 0 || wave == 0 || repo_id.is_empty() {
        bail!("nonempty repo ID, positive limit and positive wave required");
    }
    let hash = hash_hex(repo_id.as_bytes());
    let heldout = u64::from_str_radix(&hash, 16)? % 4 == 0;
    let split = if heldout { "heldout" } else { "train" };
    let dataset = out.join(split);
    std::fs::create_dir_all(&dataset)?;
    let mut manifest = tempfile::NamedTempFile::new_in(&dataset)?;
    let tmp = tempfile::tempdir()?;
    let hist = tmp.path().join("base");
    // Git on Windows treats the colon in a verbatim canonical path as remote syntax.
    git(
        &repo,
        &[
            "clone",
            "-q",
            "--shared",
            "--no-checkout",
            ".",
            &hist.to_string_lossy(),
        ],
    )?;
    let database = tmp.path().join("planner.sqlite");

    // A curated history request predates its landing. Other requests come from supplied issue
    // metadata or the PR title recorded as a GitHub squash subject. The diff never writes one.
    let mut known = BTreeMap::new();
    if is_thrust {
        let history = root.join("eval/history");
        for key in subdirs(&history)? {
            let dir = history.join(key);
            let meta = read_json(&dir.join("task.json"))?;
            if let Some(landing) = meta["merge"].as_str() {
                known.insert(
                    landing.to_owned(),
                    std::fs::read_to_string(dir.join("request.md"))?,
                );
            }
        }
    }
    let log = git(
        &repo,
        &[
            "log",
            "--first-parent",
            "--no-merges",
            "--format=%H%x09%P%x09%s",
        ],
    )?;
    // Landings in history order, oldest first, with the request each one answers.
    let mut landings = Vec::new();
    for line in log.lines().rev() {
        let fields: Vec<_> = line.splitn(3, '\t').collect();
        let [commit, base, subject] = fields.as_slice() else {
            continue;
        };
        let request = titles
            .get(*commit)
            .or_else(|| known.get(*commit))
            .map(String::as_str)
            .or_else(|| squash_title(subject))
            .unwrap_or_default()
            .trim();
        landings.push(((*commit).to_owned(), (*base).to_owned(), request.to_owned()));
    }
    let candidates = if wave == 1 {
        landings
            .into_iter()
            .filter(|(_, base, request)| !base.is_empty() && !request.is_empty())
            .map(|(commit, base, request)| (commit.clone(), base, commit, request))
            .rev()
            .collect::<Vec<_>>()
    } else {
        waves(&landings, wave)
    };
    // A wave is several requests planned together, so it may touch many more files.
    let (files, lines) = if wave == 1 {
        (2..=15, 1..=1500)
    } else {
        (wave..=(15 * wave), 1..=(1500 * wave))
    };
    let mut mined = 0;
    for (label, base, commit, request) in &candidates {
        let (label, base, commit, request) = (
            label.as_str(),
            base.as_str(),
            commit.as_str(),
            request.as_str(),
        );
        let names = git(
            &repo,
            &["diff", "--no-renames", "--name-only", "-z", base, commit],
        )?;
        let changed = split_paths(&names);
        let non_tests = changed.iter().filter(|p| !test_path(p)).count();
        if !files.contains(&non_tests) {
            continue;
        }
        let stats = git(
            &repo,
            &["diff", "--no-renames", "--numstat", "-z", base, commit],
        )?;
        let edited = stats.split_terminator('\0').try_fold(0usize, |acc, row| {
            let mut fields = row.split('\t');
            Some(
                acc + fields.next()?.parse::<usize>().ok()?
                    + fields.next()?.parse::<usize>().ok()?,
            )
        });
        if !edited.is_some_and(|n| lines.contains(&n)) {
            continue;
        }

        git(
            &hist,
            &[
                "-c",
                "core.autocrlf=false",
                "checkout",
                "-q",
                "--detach",
                base,
            ],
        )?;
        let paths = git(&hist, &["ls-files", "-z"])?;
        let stripped = strip_names(request, changed.iter().copied().chain(split_paths(&paths)));
        let prompt = |request: &str| {
            thrust(
                &exe,
                &hist,
                &["plan", "prompt", "--request", request, "--no-intake"],
                &database,
            )
        };
        let brief = prompt(&stripped)?;
        let raw_brief = if stripped == request {
            brief.clone()
        } else {
            prompt(request)?
        };
        let facts: Value = serde_json::from_str(&thrust(
            &exe,
            &hist,
            &["plan", "score", "--export-facts", "--json"],
            &database,
        )?)?;
        let cell = out.join("tasks").join(&hash).join(label);
        std::fs::create_dir_all(&cell)?;
        std::fs::write(cell.join("brief.md"), &brief)?;
        std::fs::write(cell.join("brief-raw.md"), &raw_brief)?;
        std::fs::write(cell.join("facts.json"), serde_json::to_vec(&facts)?)?;
        std::fs::write(cell.join("diff.txt"), &names)?;
        std::fs::write(cell.join("request.md"), &stripped)?;
        std::fs::write(cell.join("request-raw.md"), request)?;
        serde_json::to_writer(
            &mut manifest,
            &json!({
                "schema": 1, "id": format!("{hash}/{label}"), "repo": repo_id, "split": split,
                "base": base, "commit": commit, "wave": wave, "request": stripped, "raw_request": request,
                "brief": brief, "raw_brief": raw_brief, "facts": facts, "changed": changed,
            }),
        )?;
        writeln!(manifest)?;
        mined += 1;
        if mined >= limit {
            break;
        }
    }
    if mined == 0 {
        bail!(
            "no tasks passed mining filters for {repo_id}. Supply PR or issue titles keyed by full commit SHA with --titles"
        );
    }
    let file = if wave == 1 {
        dataset.join(format!("{hash}.jsonl"))
    } else {
        dataset.join(format!("{hash}-w{wave}.jsonl"))
    };
    manifest.persist(&file)?;
    println!("mined {mined} tasks ({split}) into {}", file.display());
    Ok(())
}

/// Windows of `size` consecutive requested landings, newest first, as one multi-feature task:
/// (label, base, last landing, numbered requests). Each landing must build directly on the
/// previous one, so the window's diff holds only requested work. Windows do not overlap.
fn waves(
    landings: &[(String, String, String)],
    size: usize,
) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    let mut run: Vec<&(String, String, String)> = Vec::new();
    for landing in landings {
        let (_, base, request) = landing;
        let joined = run.last().is_some_and(|(previous, _, _)| previous == base);
        if request.is_empty() || base.is_empty() || !joined {
            run.clear();
        }
        if request.is_empty() || base.is_empty() {
            continue;
        }
        run.push(landing);
        if run.len() == size {
            let request = run
                .iter()
                .enumerate()
                .map(|(i, (_, _, request))| format!("{}. {request}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            let last = &run[size - 1].0;
            out.push((
                format!("w{size}-{last}"),
                run[0].1.clone(),
                last.clone(),
                request,
            ));
            run.clear();
        }
    }
    out.reverse();
    out
}

fn repository_id(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, rest)| rest);
    rest.trim_end_matches('/')
        .trim_end_matches(".git")
        .replace(':', "/")
        .to_lowercase()
}

fn squash_title(subject: &str) -> Option<&str> {
    let (title, suffix) = subject.strip_suffix(')')?.rsplit_once(" (#")?;
    (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())).then_some(title)
}

fn test_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or(&path);
    path.split('/')
        .any(|p| matches!(p, "test" | "tests" | "__tests__" | "testdata" | "spec"))
        || name.starts_with("test_")
        || name.ends_with("_test.go")
        || name.ends_with("_test.py")
        || name.contains(".test.")
        || name.contains(".spec.")
}

pub(super) fn strip_names<'a>(request: &str, paths: impl Iterator<Item = &'a str>) -> String {
    let mut names = BTreeSet::new();
    for path in paths {
        let file = path.rsplit('/').next().unwrap_or(path);
        for name in [path.to_owned(), path.replace('/', "\\"), file.to_owned()] {
            if request.contains(&name) {
                names.insert(name);
            }
        }
    }
    let mut names: Vec<_> = names.into_iter().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let is_path_char = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '/' | '\\');
    let mut result = request.to_owned();
    for name in names {
        let matches: Vec<_> = result
            .match_indices(&name)
            .filter_map(|(start, _)| {
                let end = start + name.len();
                (!result[..start]
                    .chars()
                    .next_back()
                    .is_some_and(is_path_char)
                    && !result[end..].chars().next().is_some_and(is_path_char))
                .then_some(start..end)
            })
            .collect();
        for range in matches.into_iter().rev() {
            result.replace_range(range, "[file]");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waves_join_only_contiguous_requested_landings() {
        let l = |c: &str, b: &str, r: &str| (c.to_owned(), b.to_owned(), r.to_owned());
        let landings = [
            l("a", "root", "Add a"),
            l("b", "a", "Add b"),
            l("c", "b", ""),
            l("d", "c", "Add d"),
            l("e", "d", "Add e"),
            l("f", "x", "Add f"),
            l("g", "f", "Add g"),
        ];
        let got = waves(&landings, 2);
        assert_eq!(
            got,
            vec![
                (
                    "w2-g".into(),
                    "x".into(),
                    "g".into(),
                    "1. Add f\n2. Add g".into()
                ),
                (
                    "w2-e".into(),
                    "c".into(),
                    "e".into(),
                    "1. Add d\n2. Add e".into()
                ),
                (
                    "w2-b".into(),
                    "root".into(),
                    "b".into(),
                    "1. Add a\n2. Add b".into()
                ),
            ]
        );
        assert!(waves(&landings, 3).is_empty());
    }

    #[test]
    fn strips_paths_and_basenames_with_boundaries() {
        assert_eq!(
            strip_names(
                "Change src/test.rs, test.rs and latest.rs.",
                ["src/test.rs"].into_iter()
            ),
            "Change [file], [file] and latest.rs."
        );
    }

    #[test]
    fn uses_only_squash_titles_and_normalizes_origin() {
        assert_eq!(squash_title("Add parser (#24)"), Some("Add parser"));
        assert_eq!(squash_title("Fix parser (followup)"), None);
        assert_eq!(
            repository_id("git@github.com:Owner/Repo.git"),
            repository_id("https://github.com/owner/repo")
        );
    }
}

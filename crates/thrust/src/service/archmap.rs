//! The architecture map service (spec 2026-12-15 planner, section 2): lists and reads the repo's
//! files with git, reads the numstat log, builds the map with `thrust_core::archmap` and caches
//! its JSON in `arch_cache` by repo key and `HEAD^{tree}` (a dirty tree bypasses the cache).
//!
//! Git runs through [`thrust_git::Git`] (fixed argv, hooks off). `ctags`, when it resolves on
//! PATH, runs with fixed argv, `--options=NONE` (no repo option files) and a timeout; any
//! failure of it is skipped silently.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use thrust_core::archmap::{self, ArchMap, FileFacts, Lang, Manifest, ManifestKind, SourceFile};
use thrust_core::coupling::{self, ChurnStats};
use thrust_git::{Git, GitError, Output};
use thrust_store::rusqlite::{OptionalExtension, params};

use super::{BoardError, Code, Result, Service};
use crate::proc::{EnvPolicy, RunSpec, resolve_binary, run_bounded};
use thrust_core::archmap::likely::Landing;

/// Files larger than this are not read (spec 2).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// A NUL in this many leading bytes marks a binary file.
pub const BINARY_SNIFF_BYTES: usize = 8 * 1024;
/// Commits of history read for churn and coupling.
pub const LOG_COMMITS: u32 = 500;
/// Co-change pairs need this many shared commits.
pub const MIN_SHARED: u32 = 2;
/// Commits touching more files than this are bulk changes and count toward nothing.
pub const MAX_FILES_PER_COMMIT: usize = 50;
/// Cached maps kept per repo (newest first); older trees are pruned on insert.
pub const CACHE_KEEP: u32 = 8;

const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const CTAGS_TIMEOUT: Duration = Duration::from_secs(30);

/// A map and where it came from.
#[derive(Debug, Clone)]
pub struct ArchOutcome {
    pub map: ArchMap,
    /// `HEAD^{tree}`; `None` before the first commit.
    pub tree: Option<String>,
    /// Read from `arch_cache` rather than built.
    pub cached: bool,
    /// Tracked files differ from `HEAD`: the map was built and not cached.
    pub dirty: bool,
}

impl Service<'_> {
    /// The newest first-parent landings before `HEAD` (subject and changed files), at most
    /// [`LOG_COMMITS`], for ranking the files a request is likely to change. Bulk commits
    /// (more than [`MAX_FILES_PER_COMMIT`] files) are left out; an unborn `HEAD` has none.
    pub fn landing_history(&self, repo_root: &Path) -> Result<Vec<Landing>> {
        let (_, git) = open_repo(repo_root)?;
        if head_tree(&git)?.is_none() {
            return Ok(Vec::new());
        }
        let n = LOG_COMMITS.to_string();
        let log = run_git(
            &git,
            &[
                "-c",
                "core.quotePath=false",
                "log",
                "--first-parent",
                "--no-merges",
                "--no-renames",
                "--name-only",
                "--format=%x1e%s",
                "-n",
                &n,
            ],
        )?;
        Ok(parse_landings(&String::from_utf8_lossy(&log.stdout)))
    }

    /// The map of the repository at `repo_root`, from the cache unless `refresh`.
    pub fn arch_map(&self, repo_root: &Path, refresh: bool) -> Result<ArchMap> {
        Ok(self.arch_map_outcome(repo_root, refresh)?.map)
    }

    /// [`Service::arch_map`] with the tree it describes and whether the cache answered.
    /// A clean tree is read from the cache (unless `refresh`) or built and stored; a dirty tree
    /// or an unborn `HEAD` is always built and never stored.
    pub fn arch_map_outcome(&self, repo_root: &Path, refresh: bool) -> Result<ArchOutcome> {
        let (key, git) = open_repo(repo_root)?;
        let tree = head_tree(&git)?;
        let dirty = tree.is_some() && is_dirty(&git)?;
        let cacheable = tree.clone().filter(|_| !dirty);
        if !refresh
            && let Some(t) = &cacheable
            && let Some(map) = self.cached_map(&key, t)?
        {
            return Ok(ArchOutcome {
                map,
                tree,
                cached: true,
                dirty,
            });
        }
        let map = build_map(&git, tree.is_some())?;
        if let Some(t) = &cacheable {
            self.store_map(&key, t, &map)?;
        }
        Ok(ArchOutcome {
            map,
            tree,
            cached: false,
            dirty,
        })
    }

    /// The cached map of the current `HEAD` tree without building one: `None` when there is
    /// none, the tree is dirty or `HEAD` is unborn.
    pub fn arch_map_cached(&self, repo_root: &Path) -> Result<Option<ArchMap>> {
        let (key, git) = open_repo(repo_root)?;
        let Some(tree) = head_tree(&git)? else {
            return Ok(None);
        };
        if is_dirty(&git)? {
            return Ok(None);
        }
        self.cached_map(&key, &tree)
    }

    /// A row that no longer parses (an older map shape) reads as a miss and is rebuilt.
    fn cached_map(&self, key: &str, tree: &str) -> Result<Option<ArchMap>> {
        let json: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT json FROM arch_cache WHERE repo_key = ?1 AND tree = ?2",
                params![key, tree],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    fn store_map(&self, key: &str, tree: &str, map: &ArchMap) -> Result<()> {
        let json = serde_json::to_string(map)
            .map_err(|e| BoardError::new(Code::Invalid, format!("arch map JSON: {e}")))?;
        self.tx(|tx| {
            let now = tx.now();
            tx.execute(
                "INSERT OR REPLACE INTO arch_cache (repo_key, tree, json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![key, tree, json, now],
            )?;
            tx.execute(
                "DELETE FROM arch_cache WHERE repo_key = ?1 AND tree NOT IN (
                   SELECT tree FROM arch_cache WHERE repo_key = ?1
                   ORDER BY created_at DESC, tree DESC LIMIT ?2)",
                params![key, CACHE_KEEP],
            )?;
            Ok(())
        })
    }
}

pub(super) fn git_err(e: GitError) -> BoardError {
    BoardError::new(Code::Unavailable, e.to_string())
}

/// The repo key and a git runner at the worktree's top level.
fn open_repo(repo_root: &Path) -> Result<(String, Git)> {
    let repo = thrust_git::repo_key(repo_root)
        .map_err(git_err)?
        .ok_or_else(|| {
            BoardError::new(
                Code::Invalid,
                format!("{} is not inside a git repository", repo_root.display()),
            )
        })?;
    let git = Git::new(repo.toplevel).with_timeout(GIT_TIMEOUT);
    Ok((repo.key, git))
}

pub(super) fn run_git(git: &Git, args: &[&str]) -> Result<Output> {
    git.run(args).map_err(git_err)
}

/// `HEAD^{tree}`, or `None` before the first commit.
fn head_tree(git: &Git) -> Result<Option<String>> {
    match git.run(&["rev-parse", "--verify", "--quiet", "HEAD^{tree}"]) {
        Ok(o) => Ok(Some(o.text().trim().to_owned()).filter(|t| !t.is_empty())),
        Err(GitError::Failed { .. }) => Ok(None),
        Err(e) => Err(git_err(e)),
    }
}

/// Tracked changes only: untracked files (`.thrust/architecture.md` among them) are not in the
/// map, so they do not make it stale.
fn is_dirty(git: &Git) -> Result<bool> {
    let out = run_git(git, &["status", "--porcelain", "--untracked-files=no"])?;
    Ok(!out.text().trim().is_empty())
}

pub(crate) fn build_map(git: &Git, has_head: bool) -> Result<ArchMap> {
    let listed = run_git(git, &["ls-files", "-z"])?;
    let texts: Vec<(String, String)> = listed
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter_map(|p| read_text(git.cwd(), &p).map(|t| (p, t)))
        .collect();
    let manifests: Vec<Manifest> = texts
        .iter()
        .filter_map(|(p, t)| archmap::parse_manifest(p, t))
        .collect();
    let mut files = extract_all(&texts, &manifests);
    if let Some(tags) = run_ctags(git.cwd(), &files) {
        add_exports(&mut files, &tags);
    }
    let churn = if has_head {
        let n = LOG_COMMITS.to_string();
        let log = run_git(
            git,
            &[
                "log",
                "--numstat",
                "--no-renames",
                "--format=%x1e",
                "-n",
                &n,
            ],
        )?;
        let commits = coupling::parse_numstat_log(&String::from_utf8_lossy(&log.stdout));
        coupling::analyze(&commits, MIN_SHARED, MAX_FILES_PER_COMMIT)
    } else {
        ChurnStats::default()
    };
    Ok(archmap::build(files, manifests, &churn))
}

/// `git log --name-only --format=%x1e%s` output as landings.
fn parse_landings(log: &str) -> Vec<Landing> {
    log.split('\x1e')
        .filter_map(|entry| {
            let mut lines = entry.lines();
            let subject = lines.next()?.trim().to_owned();
            let files: Vec<String> = lines
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();
            (!subject.is_empty() && !files.is_empty() && files.len() <= MAX_FILES_PER_COMMIT)
                .then_some(Landing { subject, files })
        })
        .collect()
}

/// A tracked regular file's text, or `None` when it is missing, a link, larger than
/// [`MAX_FILE_BYTES`] or has a NUL in its first [`BINARY_SNIFF_BYTES`].
fn read_text(root: &Path, rel: &str) -> Option<String> {
    let path = root.join(rel);
    // Not `metadata`: a tracked symlink may point outside the repo.
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_FILE_BYTES || buf[..buf.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Facts for every file. Rust paths into a workspace crate whose directory is not its package
/// name (`crates/thrust` is `thrust-board`) resolve through a virtual `crates/<package>/src`
/// copy of the crate's paths, mapped back to the real files afterwards.
fn extract_all(texts: &[(String, String)], manifests: &[Manifest]) -> Vec<FileFacts> {
    let all = texts.iter().map(|(p, _)| p.clone()).collect();
    extract_in(texts, all, manifests)
}

/// [`extract_all`] for `texts` that are only some of the paths in `all`.
pub(crate) fn extract_in(
    texts: &[(String, String)],
    mut all: BTreeSet<String>,
    manifests: &[Manifest],
) -> Vec<FileFacts> {
    let aliases = crate_aliases(manifests, &all);
    for (alias, real) in &aliases {
        let virt: Vec<String> = all
            .iter()
            .filter_map(|p| p.strip_prefix(real.as_str()))
            .map(|rest| format!("{alias}{rest}"))
            .collect();
        all.extend(virt);
    }
    texts
        .iter()
        .map(|(path, text)| {
            let mut f = archmap::extract(&SourceFile { path, text }, &all);
            if !aliases.is_empty() {
                let mut imports: Vec<String> = f
                    .imports
                    .iter()
                    .map(|i| unalias(i, &aliases))
                    .filter(|i| i != path)
                    .collect();
                imports.sort();
                imports.dedup();
                f.imports = imports;
            }
            f
        })
        .collect()
}

/// `(virtual src prefix, real src prefix)`, both ending in `/`, for each Cargo package with a
/// `src/lib.rs` whose `crates/<package>` directory holds no real file.
fn crate_aliases(manifests: &[Manifest], paths: &BTreeSet<String>) -> Vec<(String, String)> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for m in manifests.iter().filter(|m| m.kind == ManifestKind::Cargo) {
        let Some(name) = m.name.as_deref() else {
            continue;
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        let dir = m.path.rsplit_once('/').map_or("", |(d, _)| d);
        let real = if dir.is_empty() {
            "src/".to_owned()
        } else {
            format!("{dir}/src/")
        };
        let alias_dir = format!("crates/{name}/");
        if !paths.contains(&format!("{real}lib.rs"))
            || paths.iter().any(|p| p.starts_with(&alias_dir))
        {
            continue;
        }
        out.entry(format!("{alias_dir}src/")).or_insert(real);
    }
    out.into_iter().collect()
}

fn unalias(path: &str, aliases: &[(String, String)]) -> String {
    aliases
        .iter()
        .find_map(|(alias, real)| {
            path.strip_prefix(alias.as_str())
                .map(|r| format!("{real}{r}"))
        })
        .unwrap_or_else(|| path.to_owned())
}

/// Languages whose exports ctags may add to. Rust `pub` and TS/JS `export` are exact in the
/// line scanner and invisible to ctags, so those files are left alone.
fn ctags_lang(lang: Lang) -> bool {
    matches!(lang, Lang::Python | Lang::Go | Lang::Other)
}

/// Universal Ctags' JSON tags for the files ctags may enrich, or `None` when ctags does not
/// resolve on PATH, fails, times out or writes nothing readable.
fn run_ctags(root: &Path, files: &[FileFacts]) -> Option<String> {
    let bin = resolve_binary("ctags", &std::env::var_os("PATH")?)?;
    let list: Vec<&str> = files
        .iter()
        .filter(|f| ctags_lang(f.lang) && !f.path.contains(['\n', '\r']))
        .map(|f| f.path.as_str())
        .collect();
    if list.is_empty() {
        return None;
    }
    let out = temp_file()?;
    let r = run_bounded(RunSpec {
        argv: vec![
            bin.into_os_string(),
            "--options=NONE".into(),
            "--output-format=json".into(),
            "--fields=+a".into(),
            OsString::from("-f"),
            out.clone().into_os_string(),
            "-L".into(),
            "-".into(),
        ],
        cwd: root.to_path_buf(),
        env: EnvPolicy::StripBilling,
        stdin: Some(format!("{}\n", list.join("\n")).into_bytes()),
        timeout: CTAGS_TIMEOUT,
        output_cap: 4096,
    });
    let text = (r.exit == 0 && !r.timed_out)
        .then(|| std::fs::read_to_string(&out).ok())
        .flatten();
    let _ = std::fs::remove_file(&out);
    text
}

/// A fresh empty file in the temp dir for ctags to write; `create_new` so a planted link
/// there is never followed.
fn temp_file() -> Option<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path =
        std::env::temp_dir().join(format!("thrust-ctags-{}-{nanos}.json", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .ok()?;
    Some(path)
}

/// Definition kinds whose top-level names count as exports.
const EXPORT_KINDS: &[&str] = &[
    "function",
    "func",
    "class",
    "struct",
    "enum",
    "interface",
    "trait",
    "type",
    "typedef",
    "alias",
    "union",
    "record",
    "macro",
    "constant",
    "const",
    "subroutine",
];

/// Exported names by path from ctags JSON lines: top-level (no scope) definitions of
/// [`EXPORT_KINDS`] that are not private, protected or `_`-prefixed, and in Go capitalized.
/// Lines that are not tags are ignored. Names keep ctags' order, without repeats.
pub(crate) fn parse_ctags(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let s = |k: &str| v.get(k).and_then(Value::as_str);
        let (Some("tag"), Some(name), Some(path), Some(kind)) =
            (s("_type"), s("name"), s("path"), s("kind"))
        else {
            continue;
        };
        let path = path.replace('\\', "/");
        let path = path.strip_prefix("./").unwrap_or(&path).to_owned();
        let exported = EXPORT_KINDS.contains(&kind)
            && v.get("scope").is_none()
            && v.get("scopeKind").is_none()
            && !matches!(s("access"), Some("private" | "protected"))
            && !name.starts_with('_')
            && !name.is_empty()
            && name.len() <= 200
            && !name.chars().any(|c| c.is_whitespace() || c.is_control())
            && (archmap::lang_of(&path) != Lang::Go
                || name.chars().next().is_some_and(char::is_uppercase));
        if !exported {
            continue;
        }
        let names = out.entry(path).or_default();
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    out
}

/// Appends ctags names a file's exports lack, for the languages ctags may enrich.
fn add_exports(files: &mut [FileFacts], ctags_json: &str) {
    let tags = parse_ctags(ctags_json);
    for f in files.iter_mut().filter(|f| ctags_lang(f.lang)) {
        for name in tags.get(&f.path).into_iter().flatten() {
            if !f.exports.contains(name) {
                f.exports.push(name.clone());
            }
        }
    }
}

/// Files of the PPR slice listed with their exports.
pub const PPR_TOP: usize = 5;
/// Files listed after those with their path and why they are near.
pub const PPR_NEXT: usize = 10;
/// Ranked files considered at all; the rest of these past the listed ones are folded to a count.
pub const PPR_CONSIDER: usize = 60;
/// Exports named per top file.
const PPR_EXPORTS: usize = 8;

/// Files outside the write `scope` near it in the import and co-change graph (personalized rank
/// seeded from the scope's files, `thrust_core::archmap::rank::ppr_from`), as lines within
/// `budget` characters: the top [`PPR_TOP`] with their export names, the next [`PPR_NEXT`] with
/// their path and why they are near (imports, imported by, co-change n), the rest folded to a
/// count. Scope files are seeds and never listed, so their definitions are not repeated. Empty
/// when the scope matches no mapped file or nothing is near it. The lines are repo text: the
/// caller wraps them as untrusted content.
pub fn ppr_slice(map: &ArchMap, scope: &[String], fold_case: bool, budget: usize) -> Vec<String> {
    let Ok(scope) = thrust_core::scope::Scope::parse(scope, fold_case) else {
        return Vec::new();
    };
    let seeds: Vec<&str> = map
        .files
        .iter()
        .filter(|f| thrust_core::scope::to_repo_path(&f.path).is_ok_and(|rp| scope.matches(&rp)))
        .map(|f| f.path.as_str())
        .collect();
    if seeds.is_empty() {
        return Vec::new();
    }
    let ranked = archmap::rank::ppr_from(map, &seeds);
    let exports = |path: &str| -> Vec<String> {
        map.files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.exports.clone())
            .unwrap_or_default()
    };
    let mut lines = Vec::new();
    let mut used = 0;
    let mut listed = 0;
    for (i, r) in ranked.iter().take(PPR_CONSIDER).enumerate() {
        let line = if i < PPR_TOP {
            let ex = exports(&r.path);
            if ex.is_empty() {
                format!("- {} ({})", r.path, reason(&r.near))
            } else {
                let more = ex.len().saturating_sub(PPR_EXPORTS);
                let mut l = format!(
                    "- {} ({}); exports: {}",
                    r.path,
                    reason(&r.near),
                    ex.iter()
                        .take(PPR_EXPORTS)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                if more > 0 {
                    l.push_str(&format!(" (and {more} more)"));
                }
                l
            }
        } else if i < PPR_TOP + PPR_NEXT {
            format!("- {} ({})", r.path, reason(&r.near))
        } else {
            break;
        };
        let n = line.chars().count() + 1;
        if used + n > budget {
            break;
        }
        used += n;
        lines.push(line);
        listed += 1;
    }
    let rest = ranked.len().min(PPR_CONSIDER) - listed;
    if rest > 0 && !lines.is_empty() {
        let l = format!("- and {rest} more related files");
        if used + l.chars().count() < budget {
            lines.push(l);
        }
    }
    lines
}

/// Why a ranked file is near the scope, in a few words.
fn reason(n: &archmap::rank::Near) -> String {
    let few = |v: &[String]| {
        let mut s = v.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if v.len() > 3 {
            s.push_str(&format!(" +{}", v.len() - 3));
        }
        s
    };
    let mut parts = Vec::new();
    if !n.imports.is_empty() {
        parts.push(format!("imports {}", few(&n.imports)));
    }
    if !n.imported_by.is_empty() {
        parts.push(format!("imported by {}", few(&n.imported_by)));
    }
    if n.cochange > 0 {
        parts.push(format!("co-change {}", n.cochange));
    }
    if parts.is_empty() {
        "indirect".to_owned()
    } else {
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect()
    }

    fn manifests(t: &[(String, String)]) -> Vec<Manifest> {
        t.iter()
            .filter_map(|(p, x)| archmap::parse_manifest(p, x))
            .collect()
    }

    #[test]
    fn crate_named_unlike_its_directory_still_resolves() {
        let t = texts(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
            (
                "crates/thrust/Cargo.toml",
                "[package]\nname = \"thrust-board\"\n",
            ),
            ("crates/thrust/src/lib.rs", "pub mod cli;\n"),
            ("crates/thrust/src/cli.rs", "pub fn run() {}\n"),
            (
                "crates/thrust/src/main.rs",
                "use thrust_board::cli::run;\nfn main() { run(); }\n",
            ),
            (
                "crates/thrust/tests/it.rs",
                "use thrust_board::cli;\n#[test]\nfn t() { cli::run(); }\n",
            ),
        ]);
        let files = extract_all(&t, &manifests(&t));
        let imports = |p: &str| {
            files
                .iter()
                .find(|f| f.path == p)
                .map(|f| f.imports.clone())
                .unwrap()
        };
        assert_eq!(
            imports("crates/thrust/tests/it.rs"),
            ["crates/thrust/src/cli.rs"]
        );
        assert_eq!(
            imports("crates/thrust/src/main.rs"),
            ["crates/thrust/src/cli.rs"]
        );
        assert!(
            files
                .iter()
                .flat_map(|f| &f.imports)
                .all(|i| !i.starts_with("crates/thrust-board/")),
            "no virtual path leaks"
        );
    }

    #[test]
    fn no_alias_when_the_directory_matches_or_is_taken() {
        let paths: BTreeSet<String> = [
            "crates/core/src/lib.rs",
            "crates/b/src/lib.rs",
            "crates/taken/x.rs",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let t = texts(&[
            ("crates/core/Cargo.toml", "[package]\nname = \"core\"\n"),
            ("crates/b/Cargo.toml", "[package]\nname = \"taken\"\n"),
        ]);
        assert!(crate_aliases(&manifests(&t), &paths).is_empty());
        let t = texts(&[("crates/b/Cargo.toml", "[package]\nname = \"../x\"\n")]);
        assert!(crate_aliases(&manifests(&t), &paths).is_empty());
    }

    #[test]
    fn ctags_json_adds_top_level_public_names() {
        let json = [
            r#"{"_type": "ptag", "name": "JSON_OUTPUT_VERSION", "path": "0.0"}"#,
            r#"{"_type": "tag", "name": "Server", "path": "srv/main.go", "kind": "struct"}"#,
            r#"{"_type": "tag", "name": "helper", "path": "srv/main.go", "kind": "func"}"#,
            r#"{"_type": "tag", "name": "load", "path": "./py/app.py", "kind": "function"}"#,
            r#"{"_type": "tag", "name": "_hidden", "path": "py/app.py", "kind": "function"}"#,
            r#"{"_type": "tag", "name": "run", "path": "py/app.py", "kind": "member", "scope": "App"}"#,
            r#"{"_type": "tag", "name": "Inner", "path": "py/app.py", "kind": "class", "scope": "App", "scopeKind": "class"}"#,
            r#"{"_type": "tag", "name": "Secret", "path": "lib/x.java", "kind": "class", "access": "private"}"#,
            r#"{"_type": "tag", "name": "Api", "path": "lib/x.java", "kind": "class", "access": "public"}"#,
            r#"{"_type": "tag", "name": "x", "path": "py/app.py", "kind": "variable"}"#,
            "not json",
            r#"{"_type": "tag", "name": "load", "path": "py/app.py", "kind": "function"}"#,
        ]
        .join("\n");
        let tags = parse_ctags(&json);
        let want: BTreeMap<String, Vec<String>> = [
            ("lib/x.java", vec!["Api"]),
            ("py/app.py", vec!["load"]),
            ("srv/main.go", vec!["Server"]),
        ]
        .into_iter()
        .map(|(p, n)| (p.to_owned(), n.into_iter().map(str::to_owned).collect()))
        .collect();
        assert_eq!(tags, want);
    }

    #[test]
    fn ctags_leaves_rust_and_ts_exports_alone() {
        let t = texts(&[
            ("src/lib.rs", "fn private() {}\n"),
            ("web/a.ts", "function f() {}\n"),
            ("py/app.py", "def load():\n    pass\n"),
        ]);
        let mut files = extract_all(&t, &[]);
        let json = [
            r#"{"_type": "tag", "name": "private", "path": "src/lib.rs", "kind": "function"}"#,
            r#"{"_type": "tag", "name": "f", "path": "web/a.ts", "kind": "function"}"#,
            r#"{"_type": "tag", "name": "Loader", "path": "py/app.py", "kind": "class"}"#,
        ]
        .join("\n");
        add_exports(&mut files, &json);
        let exports: BTreeMap<&str, &Vec<String>> = files
            .iter()
            .map(|f| (f.path.as_str(), &f.exports))
            .collect();
        assert!(exports["src/lib.rs"].is_empty());
        assert!(exports["web/a.ts"].is_empty());
        assert_eq!(
            exports["py/app.py"],
            &vec!["load".to_owned(), "Loader".to_owned()]
        );
    }

    #[test]
    fn read_text_skips_large_binary_and_missing_files() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("ok.txt"), "hi\n").unwrap();
        std::fs::write(d.path().join("bin.dat"), b"ab\0cd").unwrap();
        std::fs::write(
            d.path().join("big.txt"),
            vec![b'a'; MAX_FILE_BYTES as usize + 1],
        )
        .unwrap();
        std::fs::write(
            d.path().join("edge.txt"),
            vec![b'a'; MAX_FILE_BYTES as usize],
        )
        .unwrap();
        let mut late_nul = vec![b'a'; BINARY_SNIFF_BYTES + 10];
        late_nul[BINARY_SNIFF_BYTES + 1] = 0;
        std::fs::write(d.path().join("late.txt"), &late_nul).unwrap();
        assert_eq!(read_text(d.path(), "ok.txt").as_deref(), Some("hi\n"));
        assert_eq!(read_text(d.path(), "bin.dat"), None);
        assert_eq!(read_text(d.path(), "big.txt"), None);
        assert!(read_text(d.path(), "edge.txt").is_some());
        assert!(
            read_text(d.path(), "late.txt").is_some(),
            "NUL past the sniff"
        );
        assert_eq!(read_text(d.path(), "gone.txt"), None);
    }
}

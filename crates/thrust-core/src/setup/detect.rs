//! Stack, verify-command and Claude-asset detection over a [`RepoListing`] (task `setup-detect`).
//!
//! Pure: reads only the listing's paths and contents. The rules:
//!
//! - **Stacks.** One per manifest directory: `Cargo.toml` (rust), `package.json` (node),
//!   `pyproject.toml`, `requirements.txt`, `setup.cfg` or `setup.py` (python), `go.mod` or
//!   `go.work` (go). A manifest below a workspace root of the same language is a member and
//!   merges into the shallowest such root: a `Cargo.toml` with `[workspace]`, a `package.json`
//!   with `workspaces` or a `pnpm-workspace.yaml` beside it, a `pyproject.toml` with
//!   `[tool.uv.workspace]`, a `go.work`. Any other nested manifest is a stack of its own. Paths
//!   under a dot directory or one of [`SKIP_DIRS`] are not the repo's own stacks. Stacks are
//!   sorted by root, then name.
//! - **Managers.** rust `cargo`, go `go`. node: the `packageManager` field, else the lockfile
//!   beside the root manifest ([`NODE_LOCKS`], in that order), else none. python: `uv`
//!   (`uv.lock` or a `[tool.uv]` table), `poetry` (`poetry.lock` or `[tool.poetry]`), else `pip`.
//! - **Frameworks.** Dependency names (all dependency tables, members included) looked up in
//!   the small tables below; nothing else is reported.
//! - **Verify.** Each stack offers at most one argv. rust: `cargo xtask ci` when the repo root
//!   has `xtask/Cargo.toml` and a `.cargo/config[.toml]` `xtask` alias, else
//!   `cargo test --workspace`. node: the root manifest's `scripts.test` through the manager
//!   (`npm` when unknown; npm's placeholder script does not count). python: `pytest` through the
//!   manager when pytest shows up (a dependency, a `[tool.pytest...]` or `[tool:pytest]`
//!   section, `pytest.ini`, `conftest.py`, `test_*.py` or `*_test.py` below the root). go:
//!   `go test ./...`. The argv runs at the repo root, so a stack below it names its directory
//!   with the tool's own flag (`--manifest-path`, `--prefix`, `--dir`, `--cwd`, `--directory`,
//!   `-C`, or a pytest path). The shallowest root wins, then rust, node, python, go, then root
//!   path; other distinct argvs are listed in a warning.
//! - **Claude assets.** `.claude/agents/<name>.md` stems, `.claude/skills/<name>/SKILL.md`
//!   directory names, `.mcp.json` `mcpServers` keys, and whether a root `CLAUDE.md` exists.
//! - **Untrusted text.** Names and paths taken from the repo lose control characters and are
//!   cut to [`MAX_NAME`] or [`MAX_PATH`] characters; each name list keeps [`MAX_NAMES`].
//! - **Warnings**, in this order: manifests not read or not parseable (path order), several
//!   lockfiles, the xtask crate without an alias, `.mcp.json` problems, cut name lists, several
//!   verify commands.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{CONTENT_CAP, ClaudeAssets, MAX_CONTENT_FILES, RepoListing, SetupReport, Stack};

/// Longest name (agent, skill, MCP server) reported, in characters.
const MAX_NAME: usize = 64;
/// Longest repo path reported (stack roots, paths in warnings and argvs), in characters.
const MAX_PATH: usize = 256;
/// Most names reported in each Claude asset list.
const MAX_NAMES: usize = 100;
/// Most alternative verify commands a warning lists.
const MAX_ALTERNATIVES: usize = 5;

/// Directory names whose manifests are not the repo's own stacks (dependencies, build output,
/// test fixtures). Dot directories are skipped as well.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "vendor",
    "third_party",
    "target",
    "venv",
    "fixtures",
    "testdata",
];

/// Node lockfiles (and pnpm's workspace file) and the manager each implies, in priority order.
const NODE_LOCKS: &[(&str, &str)] = &[
    ("pnpm-lock.yaml", "pnpm"),
    ("pnpm-workspace.yaml", "pnpm"),
    ("yarn.lock", "yarn"),
    ("bun.lock", "bun"),
    ("bun.lockb", "bun"),
    ("package-lock.json", "npm"),
    ("npm-shrinkwrap.json", "npm"),
];

/// Framework tables: dependency name (lower case, `_` and `.` as `-`) -> framework.
const RUST_FRAMEWORKS: &[(&str, &str)] = &[
    ("axum", "axum"),
    ("actix-web", "actix-web"),
    ("rocket", "rocket"),
    ("tauri", "tauri"),
    ("leptos", "leptos"),
    ("bevy", "bevy"),
];
const NODE_FRAMEWORKS: &[(&str, &str)] = &[
    ("react", "react"),
    ("next", "next"),
    ("vue", "vue"),
    ("nuxt", "nuxt"),
    ("svelte", "svelte"),
    ("@angular/core", "angular"),
    ("astro", "astro"),
    ("vite", "vite"),
    ("express", "express"),
];
const PYTHON_FRAMEWORKS: &[(&str, &str)] = &[
    ("django", "django"),
    ("fastapi", "fastapi"),
    ("flask", "flask"),
];
/// Go: module path -> framework; a `/vN` (or any `/...`) suffix still matches.
const GO_FRAMEWORKS: &[(&str, &str)] = &[
    ("github.com/gin-gonic/gin", "gin"),
    ("github.com/labstack/echo", "echo"),
    ("github.com/gofiber/fiber", "fiber"),
    ("github.com/go-chi/chi", "chi"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Rust,
    Node,
    Python,
    Go,
}

impl Kind {
    fn of(file: &str) -> Option<Kind> {
        match file {
            "Cargo.toml" => Some(Kind::Rust),
            "package.json" => Some(Kind::Node),
            "pyproject.toml" | "requirements.txt" | "setup.cfg" | "setup.py" => Some(Kind::Python),
            "go.mod" | "go.work" => Some(Kind::Go),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Rust => "rust",
            Kind::Node => "node",
            Kind::Python => "python",
            Kind::Go => "go",
        }
    }
}

/// What one manifest says.
#[derive(Debug, Default)]
struct Manifest {
    /// Dependency names: normalized for rust, node and python, module paths for go.
    deps: Vec<String>,
    /// A workspace root of its language.
    workspace: bool,
    /// node: a real `scripts.test`.
    test_script: bool,
    /// node: the `packageManager` field's manager.
    package_manager: Option<&'static str>,
    /// python: `[tool.uv]`, `[tool.poetry]`, pytest configuration.
    uv: bool,
    poetry: bool,
    pytest: bool,
}

/// Detect the stacks, verify command and Claude assets of a listing.
pub fn detect(listing: &RepoListing) -> SetupReport {
    let mut warnings = Vec::new();
    let present: BTreeSet<&str> = listing.paths.iter().map(String::as_str).collect();

    // Manifests by (language, directory), parsed in path order.
    let mut groups: BTreeMap<(Kind, &str), Vec<Manifest>> = BTreeMap::new();
    for path in &listing.paths {
        let (dir, file) = split(path);
        let Some(kind) = Kind::of(file) else { continue };
        if skipped(dir) {
            continue;
        }
        let mut m = match listing.content(path) {
            Some(text) => parse_manifest(file, text).unwrap_or_else(|e| {
                warnings.push(format!("{}: could not parse ({e})", clean(path, MAX_PATH)));
                Manifest::default()
            }),
            None => {
                if !matches!(file, "go.work" | "setup.py") {
                    warnings.push(not_read(path));
                }
                Manifest::default()
            }
        };
        if file == "go.work"
            || (file == "package.json"
                && present.contains(join(dir, "pnpm-workspace.yaml").as_str()))
        {
            m.workspace = true;
        }
        if m.deps.iter().any(|d| d == "pytest") {
            m.pytest = true;
        }
        groups.entry((kind, dir)).or_default().push(m);
    }

    // Each group joins the shallowest workspace root of its language above it, if any.
    let roots: Vec<(Kind, &str)> = groups
        .iter()
        .filter(|(_, ms)| ms.iter().any(|m| m.workspace))
        .map(|(k, _)| *k)
        .collect();
    let mut owned: BTreeMap<(Kind, &str), Vec<&Manifest>> = BTreeMap::new();
    for ((kind, dir), ms) in &groups {
        let owner = roots
            .iter()
            .filter(|(k, r)| k == kind && is_below(dir, r))
            .min_by_key(|(_, r)| depth(r))
            .map_or(*dir, |(_, r)| *r);
        owned.entry((*kind, owner)).or_default().extend(ms.iter());
    }

    let mut stacks = Vec::new();
    let mut candidates: Vec<(usize, Kind, Vec<String>)> = Vec::new();
    for ((kind, root), ms) in &owned {
        let own = &groups[&(*kind, *root)];
        let (manager, verify) = match kind {
            Kind::Rust => (
                Some("cargo"),
                Some(rust_verify(listing, &present, root, &mut warnings)),
            ),
            Kind::Node => {
                let manager = own
                    .iter()
                    .find_map(|m| m.package_manager)
                    .or_else(|| node_lock_manager(&present, root, &mut warnings));
                let verify = own
                    .iter()
                    .any(|m| m.test_script)
                    .then(|| node_verify(manager.unwrap_or("npm"), root));
                (manager, verify)
            }
            Kind::Python => {
                let manager = if present.contains(join(root, "uv.lock").as_str())
                    || own.iter().any(|m| m.uv)
                {
                    "uv"
                } else if present.contains(join(root, "poetry.lock").as_str())
                    || own.iter().any(|m| m.poetry)
                {
                    "poetry"
                } else {
                    "pip"
                };
                let pytest = ms.iter().any(|m| m.pytest) || has_pytest_files(&listing.paths, root);
                (Some(manager), pytest.then(|| python_verify(manager, root)))
            }
            Kind::Go => (Some("go"), Some(go_verify(root))),
        };
        if let Some(argv) = verify {
            candidates.push((depth(root), *kind, argv));
        }
        stacks.push(Stack {
            name: kind.name().to_owned(),
            root: clean(root, MAX_PATH),
            manager: manager.map(str::to_owned),
            frameworks: frameworks(*kind, ms.iter().flat_map(|m| &m.deps)),
        });
    }
    stacks.sort_by(|a, b| (&a.root, &a.name).cmp(&(&b.root, &b.name)));

    let claude = claude_assets(listing, &present, &mut warnings);

    // `owned` is in (kind, root) order, so a stable sort keeps root order on ties.
    candidates.sort_by_key(|(d, k, _)| (*d, *k));
    let mut distinct: Vec<Vec<String>> = Vec::new();
    for (_, _, argv) in candidates {
        if !distinct.contains(&argv) {
            distinct.push(argv);
        }
    }
    if distinct.len() > 1 {
        let others: Vec<String> = distinct[1..]
            .iter()
            .take(MAX_ALTERNATIVES)
            .map(|a| format!("`{}`", a.join(" ")))
            .collect();
        let mut w = format!(
            "several verify commands: using `{}`; also {}",
            distinct[0].join(" "),
            others.join(", ")
        );
        let more = distinct.len() - 1 - others.len();
        if more > 0 {
            w.push_str(&format!(" and {more} more"));
        }
        warnings.push(w);
    }

    SetupReport {
        stacks,
        verify: distinct.into_iter().next(),
        claude,
        warnings,
        ..SetupReport::default()
    }
}

fn parse_manifest(file: &str, text: &str) -> Result<Manifest, String> {
    match file {
        "Cargo.toml" => parse_cargo(text),
        "package.json" => parse_package_json(text),
        "pyproject.toml" => parse_pyproject(text),
        "requirements.txt" => Ok(parse_requirements(text)),
        "setup.cfg" => Ok(parse_setup_cfg(text)),
        "go.mod" => Ok(parse_go_mod(text)),
        // go.work and setup.py: their presence is all detection uses.
        _ => Ok(Manifest::default()),
    }
}

fn parse_cargo(text: &str) -> Result<Manifest, String> {
    let t = parse_toml(text)?;
    let mut m = Manifest {
        workspace: t
            .tables
            .iter()
            .any(|x| x == "workspace" || x.starts_with("workspace.")),
        ..Manifest::default()
    };
    for e in &t.entries {
        if is_deps_table(&e.table) {
            m.deps.push(normalize(first_segment(&e.key)));
        }
    }
    // `[dependencies.axum]`
    for table in &t.tables {
        if let Some((parent, name)) = table.rsplit_once('.')
            && is_deps_table(parent)
        {
            m.deps.push(normalize(name));
        }
    }
    Ok(m)
}

fn parse_package_json(text: &str) -> Result<Manifest, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON at line {}", e.line()))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "not a JSON object".to_owned())?;
    let mut m = Manifest {
        workspace: obj.contains_key("workspaces"),
        ..Manifest::default()
    };
    for section in ["dependencies", "devDependencies"] {
        if let Some(Value::Object(deps)) = obj.get(section) {
            m.deps.extend(deps.keys().map(|k| normalize(k)));
        }
    }
    m.test_script = obj
        .get("scripts")
        .and_then(|s| s.get("test"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"));
    m.package_manager = obj
        .get("packageManager")
        .and_then(Value::as_str)
        .and_then(|s| {
            let name = s.split('@').next()?;
            ["npm", "pnpm", "yarn", "bun"]
                .into_iter()
                .find(|m| *m == name)
        });
    Ok(m)
}

fn parse_pyproject(text: &str) -> Result<Manifest, String> {
    let t = parse_toml(text)?;
    let has = |name: &str| {
        t.tables
            .iter()
            .any(|x| x == name || x.strip_prefix(name).is_some_and(|r| r.starts_with('.')))
    };
    let mut m = Manifest {
        workspace: t.tables.iter().any(|x| x == "tool.uv.workspace"),
        uv: has("tool.uv"),
        poetry: has("tool.poetry"),
        pytest: has("tool.pytest"),
        ..Manifest::default()
    };
    for e in &t.entries {
        let pep508_list = (e.table == "project" && e.key == "dependencies")
            || e.table == "project.optional-dependencies"
            || e.table == "dependency-groups"
            || (e.table == "tool.uv" && e.key == "dev-dependencies");
        if pep508_list {
            m.deps
                .extend(scan(&e.value).strings.iter().filter_map(|s| pep508_name(s)));
        }
        if e.table.starts_with("tool.poetry") && is_deps_table(&e.table) && e.key != "python" {
            m.deps.push(normalize(first_segment(&e.key)));
        }
    }
    Ok(m)
}

fn parse_requirements(text: &str) -> Manifest {
    let deps = text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty() && !l.starts_with('-'))
        .filter_map(pep508_name)
        .collect();
    Manifest {
        deps,
        ..Manifest::default()
    }
}

/// `[options] install_requires` / `tests_require` (one per indented line) and `[tool:pytest]`.
fn parse_setup_cfg(text: &str) -> Manifest {
    let mut m = Manifest::default();
    let mut section = String::new();
    let mut in_requires = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_lowercase();
            in_requires = false;
            m.pytest |= section == "tool:pytest";
            continue;
        }
        if raw.starts_with([' ', '\t']) {
            if in_requires {
                m.deps.extend(pep508_name(line));
            }
            continue;
        }
        in_requires = false;
        if section == "options"
            && let Some((key, value)) = line.split_once('=')
            && matches!(key.trim(), "install_requires" | "tests_require")
        {
            in_requires = true;
            m.deps.extend(pep508_name(value.trim()));
        }
    }
    m
}

/// `require` lines and blocks; module paths as written.
fn parse_go_mod(text: &str) -> Manifest {
    let mut m = Manifest::default();
    let mut in_block = false;
    for raw in text.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if in_block {
            if line == ")" {
                in_block = false;
            } else if let Some(module) = line.split_whitespace().next() {
                m.deps.push(module.to_owned());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("require")
            && rest.starts_with(|c: char| c.is_whitespace() || c == '(')
        {
            let rest = rest.trim();
            if rest == "(" {
                in_block = true;
            } else if let Some(module) = rest.split_whitespace().next() {
                m.deps.push(module.to_owned());
            }
        }
    }
    m
}

fn rust_verify(
    listing: &RepoListing,
    present: &BTreeSet<&str>,
    root: &str,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    if !root.is_empty() {
        let manifest = format!("{}/Cargo.toml", dir_arg(root));
        return argv(&["cargo", "test", "--manifest-path", &manifest, "--workspace"]);
    }
    if present.contains("xtask/Cargo.toml") {
        if xtask_alias(listing, present) {
            return argv(&["cargo", "xtask", "ci"]);
        }
        warnings.push(
            "xtask/Cargo.toml has no `xtask` alias in .cargo/config.toml; using `cargo test --workspace`"
                .to_owned(),
        );
    }
    argv(&["cargo", "test", "--workspace"])
}

/// Whether the root cargo config defines `alias.xtask`; a config listed but not read counts.
fn xtask_alias(listing: &RepoListing, present: &BTreeSet<&str>) -> bool {
    [".cargo/config.toml", ".cargo/config"]
        .into_iter()
        .filter(|p| present.contains(p))
        .any(|p| match listing.content(p) {
            None => true,
            Some(text) => parse_toml(text).is_ok_and(|t| {
                t.entries.iter().any(|e| {
                    (e.table == "alias" && e.key == "xtask")
                        || (e.table.is_empty() && e.key == "alias.xtask")
                })
            }),
        })
}

fn node_lock_manager(
    present: &BTreeSet<&str>,
    root: &str,
    warnings: &mut Vec<String>,
) -> Option<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    for (file, manager) in NODE_LOCKS {
        if present.contains(join(root, file).as_str()) && !found.contains(manager) {
            found.push(manager);
        }
    }
    if found.len() > 1 {
        warnings.push(format!(
            "{}: lockfiles of several package managers ({}); using {}",
            display_dir(root),
            found.join(", "),
            found[0]
        ));
    }
    found.first().copied()
}

fn node_verify(manager: &str, root: &str) -> Vec<String> {
    if root.is_empty() {
        return match manager {
            "bun" => argv(&["bun", "run", "test"]),
            m => argv(&[m, "test"]),
        };
    }
    let d = dir_arg(root);
    match manager {
        "pnpm" => argv(&["pnpm", "--dir", &d, "test"]),
        "yarn" => argv(&["yarn", "--cwd", &d, "test"]),
        "bun" => argv(&["bun", "--cwd", &d, "run", "test"]),
        _ => argv(&["npm", "--prefix", &d, "test"]),
    }
}

fn python_verify(manager: &str, root: &str) -> Vec<String> {
    let d = dir_arg(root);
    match (manager, root.is_empty()) {
        ("uv", true) => argv(&["uv", "run", "pytest"]),
        ("uv", false) => argv(&["uv", "run", "--directory", &d, "pytest"]),
        ("poetry", true) => argv(&["poetry", "run", "pytest"]),
        ("poetry", false) => argv(&["poetry", "--directory", &d, "run", "pytest"]),
        (_, true) => argv(&["pytest"]),
        (_, false) => argv(&["pytest", &d]),
    }
}

fn go_verify(root: &str) -> Vec<String> {
    if root.is_empty() {
        argv(&["go", "test", "./..."])
    } else {
        argv(&["go", "-C", &dir_arg(root), "test", "./..."])
    }
}

/// pytest configuration or test files below `root`, outside skipped directories.
fn has_pytest_files(paths: &[String], root: &str) -> bool {
    paths.iter().any(|p| {
        let (dir, file) = split(p);
        let below = root.is_empty() || dir == root || is_below(dir, root);
        below
            && !skipped(dir)
            && (matches!(file, "pytest.ini" | "conftest.py")
                || (file.starts_with("test_") && file.ends_with(".py"))
                || file.ends_with("_test.py"))
    })
}

fn frameworks<'a>(kind: Kind, deps: impl Iterator<Item = &'a String>) -> Vec<String> {
    let table = match kind {
        Kind::Rust => RUST_FRAMEWORKS,
        Kind::Node => NODE_FRAMEWORKS,
        Kind::Python => PYTHON_FRAMEWORKS,
        Kind::Go => GO_FRAMEWORKS,
    };
    let mut out = BTreeSet::new();
    for dep in deps {
        let hit = table.iter().find(|(name, _)| {
            dep == name
                || (kind == Kind::Go
                    && dep
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.starts_with('/')))
        });
        if let Some((_, framework)) = hit {
            out.insert(*framework);
        }
    }
    out.into_iter().map(str::to_owned).collect()
}

fn claude_assets(
    listing: &RepoListing,
    present: &BTreeSet<&str>,
    warnings: &mut Vec<String>,
) -> ClaudeAssets {
    let mut agents = BTreeSet::new();
    let mut skills = BTreeSet::new();
    for path in &listing.paths {
        let parts: Vec<&str> = path.split('/').collect();
        match parts.as_slice() {
            [".claude", "agents", file] => {
                if let Some(stem) = file.strip_suffix(".md") {
                    insert_name(&mut agents, stem);
                }
            }
            [".claude", "skills", name, "SKILL.md"] => insert_name(&mut skills, name),
            _ => {}
        }
    }
    let mut servers = BTreeSet::new();
    if present.contains(".mcp.json") {
        match listing.content(".mcp.json") {
            None => warnings.push(not_read(".mcp.json")),
            Some(text) => match serde_json::from_str::<Value>(text) {
                Err(e) => warnings.push(format!(
                    ".mcp.json: could not parse (invalid JSON at line {})",
                    e.line()
                )),
                Ok(v) => match v.get("mcpServers") {
                    None => {}
                    Some(Value::Object(map)) => {
                        for name in map.keys() {
                            insert_name(&mut servers, name);
                        }
                    }
                    Some(_) => warnings.push(".mcp.json: `mcpServers` is not an object".to_owned()),
                },
            },
        }
    }
    ClaudeAssets {
        agents: capped(agents, "agents", warnings),
        skills: capped(skills, "skills", warnings),
        mcp_servers: capped(servers, "MCP servers", warnings),
        claude_md: present.contains("CLAUDE.md"),
    }
}

fn insert_name(set: &mut BTreeSet<String>, raw: &str) {
    let name = clean(raw, MAX_NAME);
    if !name.trim().is_empty() {
        set.insert(name);
    }
}

fn capped(set: BTreeSet<String>, what: &str, warnings: &mut Vec<String>) -> Vec<String> {
    if set.len() > MAX_NAMES {
        warnings.push(format!(
            "{} {what} found; only the first {MAX_NAMES} are listed",
            set.len()
        ));
    }
    set.into_iter().take(MAX_NAMES).collect()
}

// --- TOML, the subset manifests use ---------------------------------------------------------

/// A TOML document as table headers and `key = value` entries with raw values. Enough for
/// dependency tables, workspace markers and string arrays; not a validating parser.
struct Toml {
    /// Table headers in order, normalized (`[target.'cfg(x)'.dependencies]` ->
    /// `target.cfg(x).dependencies`, `[[bin]]` -> `bin`).
    tables: Vec<String>,
    entries: Vec<Entry>,
}

struct Entry {
    table: String,
    key: String,
    /// The raw value, multi-line arrays and strings included.
    value: String,
}

fn parse_toml(text: &str) -> Result<Toml, String> {
    let mut toml = Toml {
        tables: Vec::new(),
        entries: Vec::new(),
    };
    let mut table = String::new();
    let mut pending: Option<(usize, String, String)> = None;
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        if let Some((start, key, mut value)) = pending.take() {
            value.push('\n');
            value.push_str(raw);
            if scan(&value).complete {
                toml.entries.push(Entry {
                    table: table.clone(),
                    key,
                    value,
                });
            } else {
                pending = Some((start, key, value));
            }
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let line = strip_comment(line).trim_end();
            let inner = line
                .strip_suffix(']')
                .map(|s| s.trim_start_matches('[').trim_end_matches(']').trim())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("line {n}: bad table header"))?;
            table = normalize_key(inner);
            toml.tables.push(table.clone());
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .map(|(k, v)| (normalize_key(k), v.trim().to_owned()))
            .filter(|(k, v)| !k.is_empty() && !v.is_empty())
            .ok_or_else(|| format!("line {n}: expected `key = value`"))?;
        if scan(&value).complete {
            toml.entries.push(Entry {
                table: table.clone(),
                key,
                value,
            });
        } else {
            pending = Some((n, key, value));
        }
    }
    match pending {
        Some((start, _, _)) => Err(format!("line {start}: unterminated value")),
        None => Ok(toml),
    }
}

/// The result of scanning a raw TOML value.
struct Scan {
    /// No open string, array or inline table.
    complete: bool,
    /// The strings directly inside the outer array (not in a nested array or inline table).
    strings: Vec<String>,
}

fn scan(value: &str) -> Scan {
    let b: Vec<char> = value.chars().collect();
    let mut strings = Vec::new();
    let (mut i, mut arrays, mut tables) = (0, 0i32, 0i32);
    while i < b.len() {
        let c = b[i];
        match c {
            '#' => {
                while i < b.len() && b[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '[' => arrays += 1,
            ']' => arrays -= 1,
            '{' => tables += 1,
            '}' => tables -= 1,
            '"' | '\'' => {
                let triple = b.get(i + 1) == Some(&c) && b.get(i + 2) == Some(&c);
                let width = if triple { 3 } else { 1 };
                let mut j = i + width;
                let mut s = String::new();
                let mut closed = false;
                while j < b.len() {
                    if c == '"' && b[j] == '\\' && j + 1 < b.len() {
                        s.push(b[j + 1]);
                        j += 2;
                        continue;
                    }
                    if b[j] == c
                        && (!triple || (b.get(j + 1) == Some(&c) && b.get(j + 2) == Some(&c)))
                    {
                        closed = true;
                        break;
                    }
                    if !triple && b[j] == '\n' {
                        break;
                    }
                    s.push(b[j]);
                    j += 1;
                }
                if !closed {
                    return Scan {
                        complete: false,
                        strings,
                    };
                }
                if arrays == 1 && tables == 0 {
                    strings.push(s);
                }
                i = j + width;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    Scan {
        complete: arrays <= 0 && tables <= 0,
        strings,
    }
}

/// `line` up to a `#` outside quotes.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (None, '#') => return &line[..i],
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            _ => {}
        }
    }
    line
}

/// A dotted key or header with its segments trimmed and unquoted.
fn normalize_key(key: &str) -> String {
    key.split('.')
        .map(|s| s.trim().trim_matches(['"', '\'']))
        .collect::<Vec<_>>()
        .join(".")
}

/// Whether a table holds dependencies: its last segment ends in `dependencies`.
fn is_deps_table(table: &str) -> bool {
    table
        .rsplit('.')
        .next()
        .is_some_and(|last| last.ends_with("dependencies"))
}

fn first_segment(key: &str) -> &str {
    key.split('.').next().unwrap_or(key)
}

/// The distribution name at the start of a PEP 508 requirement, normalized.
fn pep508_name(req: &str) -> Option<String> {
    let name: String = req
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    (!name.is_empty()).then(|| normalize(&name))
}

/// Lower case with `_` and `.` as `-`, so `Flask`, `pydantic_settings` and `actix_web` match.
fn normalize(name: &str) -> String {
    name.to_lowercase().replace(['_', '.'], "-")
}

// --- paths and text -------------------------------------------------------------------------

/// `(directory, file name)`; the directory is `""` at the root.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    }
}

fn skipped(dir: &str) -> bool {
    !dir.is_empty()
        && dir
            .split('/')
            .any(|c| c.starts_with('.') || SKIP_DIRS.contains(&c))
}

fn depth(dir: &str) -> usize {
    if dir.is_empty() {
        0
    } else {
        dir.matches('/').count() + 1
    }
}

/// Whether `dir` is strictly below `root`.
fn is_below(dir: &str, root: &str) -> bool {
    if root.is_empty() {
        !dir.is_empty()
    } else {
        dir.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
    }
}

/// A directory as an argv value: cleaned, and never mistaken for a flag.
fn dir_arg(root: &str) -> String {
    let d = clean(root, MAX_PATH);
    if d.starts_with('-') {
        format!("./{d}")
    } else {
        d
    }
}

fn display_dir(root: &str) -> String {
    if root.is_empty() {
        ".".to_owned()
    } else {
        clean(root, MAX_PATH)
    }
}

fn not_read(path: &str) -> String {
    format!(
        "{}: not read (over {} KiB, not UTF-8 or past the first {} files)",
        clean(path, MAX_PATH),
        CONTENT_CAP / 1024,
        MAX_CONTENT_FILES
    )
}

/// Repo text as data: no control characters, at most `max` characters.
fn clean(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

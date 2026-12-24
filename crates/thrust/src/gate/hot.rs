//! Hot files (spec §6): manifests and lockfiles that many tasks would like to touch. A worker
//! may write one only when its scope names the file literally (no wildcard grants it), or when
//! the file does not exist yet and lies inside the scope.

use thrust_core::scope::{RepoPath, Scope};

/// Basenames that are hot. `THRUST_HOT_FILES_EXT` (comma-separated basenames) adds more.
pub const HOT_FILES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "deno.json",
    "deno.lock",
    "Cargo.toml",
    "Cargo.lock",
    "go.mod",
    "go.sum",
    "go.work",
    "pyproject.toml",
    "poetry.lock",
    "uv.lock",
    "Pipfile",
    "Pipfile.lock",
    "requirements.txt",
    "Gemfile",
    "Gemfile.lock",
    "composer.json",
    "composer.lock",
];

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether `path` (repo-relative) is a hot file. Basenames compare case-insensitively: a
/// casing trick must not make `PACKAGE.JSON` cold on a case-insensitive filesystem.
pub fn is_hot(path: &str) -> bool {
    let name = basename(path);
    let ext = std::env::var("THRUST_HOT_FILES_EXT").unwrap_or_default();
    HOT_FILES
        .iter()
        .copied()
        .chain(ext.split(',').map(str::trim).filter(|s| !s.is_empty()))
        .any(|h| h.eq_ignore_ascii_case(name))
}

/// Whether `scope` lets a worker write the hot file `path`: a scope entry equal to the path
/// (no glob characters), or, for a file that does not exist yet, any match.
pub fn granted(scope: &Scope, path: &RepoPath, exists: bool) -> bool {
    let fold = scope.fold_case();
    let literal = scope.globs().iter().any(|g| {
        // A root file is written `./name` in a scope: without the `./` it matches any directory.
        let s = g.as_str();
        let s = s.strip_prefix("./").unwrap_or(s);
        !s.contains(['*', '?', '[', '{'])
            && if fold {
                s.to_lowercase() == path.as_str().to_lowercase()
            } else {
                s == path.as_str()
            }
    });
    literal || (!exists && scope.matches(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use thrust_core::scope::to_repo_path;

    #[test]
    fn hot_names() {
        assert!(is_hot("package.json"));
        assert!(is_hot("web/PACKAGE.JSON"));
        assert!(is_hot("crates/x/Cargo.toml"));
        assert!(!is_hot("src/package.json.ts"));
    }

    #[test]
    fn gate_hot_file_literal_only() {
        let p = to_repo_path("web/package.json").unwrap();
        let glob = Scope::parse(&["web/**"], false).unwrap();
        let star = Scope::parse(&["web/*.json"], false).unwrap();
        let lit = Scope::parse(&["web/**", "web/package.json"], false).unwrap();
        assert!(!granted(&glob, &p, true));
        assert!(!granted(&star, &p, true));
        assert!(granted(&lit, &p, true));
        let folded = Scope::parse(&["Web/Package.json"], true).unwrap();
        assert!(granted(&folded, &p, true));
        // The planner is told to write a root file as `./name`.
        let root = to_repo_path("go.work").unwrap();
        let dotted = Scope::parse(&["./go.work"], false).unwrap();
        assert!(granted(&dotted, &root, true));
        assert!(!granted(&dotted, &to_repo_path("x/go.work").unwrap(), true));
    }

    #[test]
    fn gate_hot_file_create_inside_scope() {
        let p = to_repo_path("tools/new/Cargo.toml").unwrap();
        let s = Scope::parse(&["tools/new/**"], false).unwrap();
        assert!(granted(&s, &p, false));
        assert!(!granted(&s, &p, true));
        let outside = Scope::parse(&["src/**"], false).unwrap();
        assert!(!granted(&outside, &p, false));
    }
}

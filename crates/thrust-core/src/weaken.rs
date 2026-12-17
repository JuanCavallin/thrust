//! Test weakening: what a diff does to the tests it touches (ignored tests added, tests removed,
//! test files deleted, fewer assertions), so the merge gate can flag a green that was bought by
//! weakening the suite. Pure.
//!
//! Contract: the type is final; [`scan`] is a stub until the weakening task fills it in.

use serde::{Deserialize, Serialize};

/// What a diff weakened, each entry a test id or a repo path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Weakening {
    /// Tests newly marked ignored or skipped.
    pub ignored_added: Vec<String>,
    /// Tests removed.
    pub tests_lost: Vec<String>,
    /// Test files deleted.
    pub files_deleted: Vec<String>,
    /// Tests left with fewer assertions.
    pub fewer_asserts: Vec<String>,
}

/// What the unified diff `diff` weakens.
pub fn scan(diff: &str) -> Result<Weakening, String> {
    let _ = diff;
    Err("weaken::scan is not implemented yet".to_owned())
}

//! Scaffolding: the files and stubs a plan's interfaces imply, written before the tasks run so
//! every task builds against the same signatures. Pure.
//!
//! [`generate`] joins the Rust and Go generators; each takes the `interfaces.spec` entries whose
//! `at` is a file of its language.

pub mod go;
pub mod gosig;
pub mod locate;
pub mod ops;
pub mod rust;
pub mod sig;
pub mod spec;

use crate::plan::PlanFile;

/// How a file op changes the repo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Create,
    Append,
    Replace,
}

/// What a file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Source,
    Test,
    Module,
    Manifest,
}

/// One file operation of a scaffold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOp {
    pub path: String,
    pub kind: OpKind,
    pub role: Role,
    pub content: String,
    /// The task key that owns the file afterwards.
    pub owner: Option<String>,
}

/// The scaffold of a plan: its ops and the paths frozen once it lands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScaffoldPlan {
    pub ops: Vec<FileOp>,
    pub frozen: Vec<String>,
}

/// What the scaffold knows about the repo: its files.
#[derive(Clone, Debug, Default)]
pub struct RepoView {
    pub files: Vec<String>,
}

/// Why a scaffold could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScaffoldError {
    Sig(sig::SigError),
}

impl std::fmt::Display for ScaffoldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScaffoldError::Sig(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ScaffoldError {}

/// The scaffold of `plan` over `repo`, reading existing files through `read`.
pub fn generate(
    plan: &PlanFile,
    repo: &RepoView,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<ScaffoldPlan, ScaffoldError> {
    let mut out = rust::generate(plan, repo, read)?;
    let go = go::generate(plan, repo, read)?;
    out.ops.extend(go.ops);
    out.frozen.extend(go.frozen);
    Ok(out)
}

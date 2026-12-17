//! Scaffolding: the files and stubs a plan's interfaces imply, written before the tasks run so
//! every task builds against the same signatures. Pure.
//!
//! Contract: the types are final; [`generate`] is a stub until the scaffold task fills it in.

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
    NotImplemented,
    Sig(sig::SigError),
}

impl std::fmt::Display for ScaffoldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScaffoldError::NotImplemented => {
                f.write_str("scaffold::generate is not implemented yet")
            }
            ScaffoldError::Sig(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ScaffoldError {}

/// The scaffold of `plan` over `repo`.
pub fn generate(_plan: &PlanFile, _repo: &RepoView) -> Result<ScaffoldPlan, ScaffoldError> {
    Err(ScaffoldError::NotImplemented)
}

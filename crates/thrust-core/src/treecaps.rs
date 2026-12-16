//! Nesting rails (spec 2026-12-15 planner, section 6): how deep and wide child boards may grow,
//! and the re-evaluation envelope.
//!
//! Contract stubs: the bodies are filled by task `nest-core`.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TreeLimits {
    pub max_depth: u32,
    pub max_children: u32,
    pub max_descendants: u32,
}

impl Default for TreeLimits {
    fn default() -> Self {
        TreeLimits {
            max_depth: 2,
            max_children: 1,
            max_descendants: 16,
        }
    }
}

/// A board in the tree: its parent board, and whether it is done or cancelled.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardNode {
    pub id: String,
    pub parent_board: Option<String>,
    pub settled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeCap {
    Depth,
    Children,
    Descendants,
    Parent,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapRefusal {
    pub cap: TreeCap,
    pub detail: String,
}

/// Depth of a new child of `parent_board` (root = 0), or the cap it would break. Children are
/// counted per parent task (`max_children` unsettled child boards per task).
/// Stub: filled by `nest-core`.
pub fn check_child_board(
    nodes: &[BoardNode],
    parent_board: &str,
    siblings_of_task: u32,
    limits: &TreeLimits,
) -> Result<u32, CapRefusal> {
    let _ = (nodes, parent_board, siblings_of_task, limits);
    Ok(0)
}

/// How far the re-evaluation loop may go on one board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Envelope {
    pub max_generations: u32,
    pub max_fix_depth: u32,
    pub max_added_per_generation: u32,
}

impl Default for Envelope {
    fn default() -> Self {
        Envelope {
            max_generations: 5,
            max_fix_depth: 3,
            max_added_per_generation: 8,
        }
    }
}

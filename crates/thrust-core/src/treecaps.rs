//! Nesting rails (spec 2026-12-15 planner, section 6): how deep and wide child boards may grow,
//! and the re-evaluation envelope.
//!
//! Only unsettled boards hold a slot: a settled (done or cancelled) board frees its slot with no
//! release step, so the caps bound how much of the tree is live at once. The caller checks and
//! registers a child under one lock (or transaction) per root, so concurrent spawns cannot both
//! pass.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
///
/// `siblings_of_task` is the number of unsettled child boards the parent task already has. A
/// parent that is missing, settled, or whose ancestry is broken (a missing ancestor or a cycle in
/// the records) is refused as `Parent`, never walked forever.
pub fn check_child_board(
    nodes: &[BoardNode],
    parent_board: &str,
    siblings_of_task: u32,
    limits: &TreeLimits,
) -> Result<u32, CapRefusal> {
    // First record wins on a duplicated id, so the answer does not depend on map internals.
    let mut by_id: BTreeMap<&str, &BoardNode> = BTreeMap::new();
    for n in nodes {
        by_id.entry(n.id.as_str()).or_insert(n);
    }
    let refuse = |cap: TreeCap, detail: String| Err(CapRefusal { cap, detail });

    let parent = match by_id.get(parent_board) {
        Some(p) if !p.settled => *p,
        _ => return refuse(TreeCap::Parent, format!("board {parent_board} is not open")),
    };

    // Walk up to the root. A cycle or a dangling parent id is a refused parent, not a hang.
    let mut root = parent;
    let mut depth: u32 = 1;
    let mut seen: BTreeSet<&str> = BTreeSet::from([parent.id.as_str()]);
    while let Some(up_id) = root.parent_board.as_deref() {
        match by_id.get(up_id) {
            Some(up) if seen.insert(up.id.as_str()) => {
                root = up;
                depth = depth.saturating_add(1);
            }
            _ => return refuse(TreeCap::Parent, format!("board {parent_board} has no root")),
        }
    }
    if depth > limits.max_depth {
        return refuse(
            TreeCap::Depth,
            format!(
                "a child of {parent_board} would be at depth {depth} (max {})",
                limits.max_depth
            ),
        );
    }

    if siblings_of_task >= limits.max_children {
        return refuse(
            TreeCap::Children,
            format!(
                "the parent task has {siblings_of_task} open child boards (max {})",
                limits.max_children
            ),
        );
    }

    // Unsettled boards under the root, at any depth. `visited` guards cycles below the root.
    let mut kids: BTreeMap<&str, Vec<&BoardNode>> = BTreeMap::new();
    for n in by_id.values() {
        if let Some(p) = n.parent_board.as_deref() {
            kids.entry(p).or_default().push(n);
        }
    }
    let mut descendants: u32 = 0;
    let mut visited: BTreeSet<&str> = BTreeSet::from([root.id.as_str()]);
    let mut stack: Vec<&BoardNode> = kids.get(root.id.as_str()).cloned().unwrap_or_default();
    while let Some(n) = stack.pop() {
        if !visited.insert(n.id.as_str()) {
            continue;
        }
        if !n.settled {
            descendants = descendants.saturating_add(1);
        }
        if let Some(more) = kids.get(n.id.as_str()) {
            stack.extend(more.iter().copied());
        }
    }
    if descendants >= limits.max_descendants {
        return refuse(
            TreeCap::Descendants,
            format!(
                "root {} has {descendants} open boards under it (max {})",
                root.id, limits.max_descendants
            ),
        );
    }
    Ok(depth)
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

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn node(id: &str, parent: Option<&str>, settled: bool) -> BoardNode {
        BoardNode {
            id: id.to_owned(),
            parent_board: parent.map(str::to_owned),
            settled,
        }
    }

    fn cap(r: Result<u32, CapRefusal>) -> TreeCap {
        r.expect_err("expected a refusal").cap
    }

    #[test]
    fn treecaps_defaults() {
        let l = TreeLimits::default();
        assert_eq!((l.max_depth, l.max_children, l.max_descendants), (2, 1, 16));
        let e = Envelope::default();
        assert_eq!(
            (
                e.max_generations,
                e.max_fix_depth,
                e.max_added_per_generation
            ),
            (5, 3, 8)
        );
        assert_eq!(
            serde_json::to_value(TreeCap::Descendants).unwrap(),
            "descendants"
        );
    }

    #[test]
    fn treecaps_depth_counts_from_root() {
        let l = TreeLimits::default();
        let nodes = [
            node("root", None, false),
            node("c1", Some("root"), false),
            node("c2", Some("c1"), false),
        ];
        assert_eq!(check_child_board(&nodes, "root", 0, &l), Ok(1));
        assert_eq!(check_child_board(&nodes, "c1", 0, &l), Ok(2));
        let r = check_child_board(&nodes, "c2", 0, &l);
        assert_eq!(cap(r.clone()), TreeCap::Depth);
        assert_eq!(
            r.unwrap_err().detail,
            "a child of c2 would be at depth 3 (max 2)"
        );
    }

    #[test]
    fn treecaps_parent_must_be_open_and_rooted() {
        let l = TreeLimits::default();
        let nodes = [
            node("root", None, false),
            node("done", Some("root"), true),
            node("orphan", Some("gone"), false),
        ];
        assert_eq!(
            cap(check_child_board(&nodes, "missing", 0, &l)),
            TreeCap::Parent
        );
        assert_eq!(
            cap(check_child_board(&nodes, "done", 0, &l)),
            TreeCap::Parent
        );
        let r = check_child_board(&nodes, "orphan", 0, &l).unwrap_err();
        assert_eq!(r.cap, TreeCap::Parent);
        assert_eq!(r.detail, "board orphan has no root");
    }

    #[test]
    fn treecaps_walk_up_cycle_is_refused_not_a_hang() {
        let l = TreeLimits {
            max_depth: 100,
            ..TreeLimits::default()
        };
        let nodes = [node("a", Some("b"), false), node("b", Some("a"), false)];
        assert_eq!(cap(check_child_board(&nodes, "a", 0, &l)), TreeCap::Parent);
        let selfloop = [node("s", Some("s"), false)];
        assert_eq!(
            cap(check_child_board(&selfloop, "s", 0, &l)),
            TreeCap::Parent
        );
    }

    #[test]
    fn treecaps_children_are_per_task() {
        let l = TreeLimits::default();
        let nodes = [node("root", None, false)];
        assert_eq!(check_child_board(&nodes, "root", 0, &l), Ok(1));
        let r = check_child_board(&nodes, "root", 1, &l).unwrap_err();
        assert_eq!(r.cap, TreeCap::Children);
        assert_eq!(r.detail, "the parent task has 1 open child boards (max 1)");
        let wide = TreeLimits {
            max_children: 3,
            ..l
        };
        assert_eq!(check_child_board(&nodes, "root", 2, &wide), Ok(1));
        assert_eq!(
            cap(check_child_board(&nodes, "root", 3, &wide)),
            TreeCap::Children
        );
    }

    #[test]
    fn treecaps_descendants_count_only_unsettled_under_root() {
        let l = TreeLimits {
            max_depth: 5,
            max_children: 1,
            max_descendants: 3,
        };
        let mut nodes = vec![
            node("root", None, false),
            node("a", Some("root"), false),
            node("b", Some("root"), false),
            node("a1", Some("a"), true),
            node("other", None, false),
            node("o1", Some("other"), false),
        ];
        // a, b open (a1 settled, other tree not counted): 2 < 3.
        assert_eq!(check_child_board(&nodes, "a", 0, &l), Ok(2));
        nodes.push(node("b1", Some("b"), false));
        let r = check_child_board(&nodes, "a", 0, &l).unwrap_err();
        assert_eq!(r.cap, TreeCap::Descendants);
        assert_eq!(r.detail, "root root has 3 open boards under it (max 3)");
        // Settling one frees its slot with no release step.
        nodes.last_mut().unwrap().settled = true;
        assert_eq!(check_child_board(&nodes, "root", 0, &l), Ok(1));
    }

    #[test]
    fn treecaps_cycle_below_root_terminates() {
        let l = TreeLimits {
            max_depth: 5,
            max_children: 1,
            max_descendants: 16,
        };
        // x and y point at each other and are unreachable from root; the down-walk ignores them.
        let nodes = [
            node("root", None, false),
            node("x", Some("y"), false),
            node("y", Some("x"), false),
        ];
        assert_eq!(check_child_board(&nodes, "root", 0, &l), Ok(1));
    }

    fn arb_nodes() -> impl Strategy<Value = Vec<BoardNode>> {
        prop::collection::vec((0u8..8, prop::option::of(0u8..8), any::<bool>()), 0..12).prop_map(
            |raw| {
                raw.into_iter()
                    .map(|(id, parent, settled)| BoardNode {
                        id: format!("b{id}"),
                        parent_board: parent.map(|p| format!("b{p}")),
                        settled,
                    })
                    .collect()
            },
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Any record set, cycles included, gives an answer, and an accepted child respects
        /// every cap.
        #[test]
        fn treecaps_prop_terminates_and_respects_caps(
            nodes in arb_nodes(),
            parent in 0u8..8,
            siblings in 0u32..3,
            max_depth in 0u32..4,
            max_children in 0u32..3,
            max_descendants in 0u32..6,
        ) {
            let l = TreeLimits { max_depth, max_children, max_descendants };
            let parent = format!("b{parent}");
            if let Ok(depth) = check_child_board(&nodes, &parent, siblings, &l) {
                prop_assert!(depth >= 1 && depth <= max_depth);
                prop_assert!(siblings < max_children);
                let p = nodes.iter().find(|n| n.id == parent).unwrap();
                prop_assert!(!p.settled);
            }
        }
    }
}

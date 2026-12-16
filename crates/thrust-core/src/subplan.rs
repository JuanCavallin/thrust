//! The sub-plan gate (spec 2026-12-15 planner, section 6): what a deferred node's children must
//! satisfy before they become a child board.
//!
//! Every gate is deterministic and needs no model call. Scope containment is conservative: a
//! child glob that cannot be proven to lie inside the node's scope counts as escaping.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::glob::{Glob, expand_braces};
use crate::plan::{PlannedTask, ProblemCode, check_plan, check_scope};
use crate::scope::{normalize_rel, split_repo};
use crate::treecaps::TreeLimits;

/// Most children one sub-plan may have.
pub const MAX_SUBPLAN_CHILDREN: usize = 8;

/// A node with at least this many criteria must split into more than one child.
pub const UNDER_SPLIT_CRITERIA: usize = 8;

/// A child estimated under this share of its node's estimate is an over-split.
pub const OVER_SPLIT_RATIO: f64 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SubplanCode {
    CriteriaNotConserved,
    ScopeEscapes,
    TooMany,
    UnderSplit,
    OverSplit,
    TooDeep,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SubplanIssue {
    pub code: SubplanCode,
    pub keys: Vec<String>,
    pub message: String,
}

/// Gates on a deferred node's sub-plan: every node criterion id is in some child's `covers`;
/// every child scope lies inside the node's scope (glob containment; add `scope::within` if absent);
/// at most 8 children; under-split (node has >= 8 criteria and one child) and over-split
/// (a child estimate under 0.25 of the node's); a deferred child beyond `max_depth`;
/// `check_plan` problems other than scope conflicts are `Invalid`.
///
/// `child_depth` is the depth of the child board the sub-plan would become, so a deferred child
/// (whose own board would sit at `child_depth + 1`) is `TooDeep` when that exceeds `max_depth`.
/// Keys name the offending children, except `CriteriaNotConserved`, whose keys are the missing
/// criterion ids. Issues come in [`SubplanCode`] order, children in plan order.
pub fn check_subplan(
    node: &PlannedTask,
    children: &[PlannedTask],
    child_depth: u32,
    limits: &TreeLimits,
    fold_case: bool,
) -> Vec<SubplanIssue> {
    let mut issues = Vec::new();
    let mut push = |code: SubplanCode, keys: Vec<String>, message: String| {
        issues.push(SubplanIssue {
            code,
            keys,
            message,
        })
    };
    let keys_of = |tasks: &[&PlannedTask]| tasks.iter().map(|t| t.key.clone()).collect::<Vec<_>>();

    // Criteria conservation: every node criterion id is covered by some child.
    let covered: BTreeSet<String> = children.iter().flat_map(PlannedTask::covers).collect();
    let mut missing: Vec<String> = Vec::new();
    for c in node.criteria.iter().flatten() {
        if !covered.contains(&c.id) && !missing.contains(&c.id) {
            missing.push(c.id.clone());
        }
    }
    if !missing.is_empty() {
        push(
            SubplanCode::CriteriaNotConserved,
            missing.clone(),
            format!(
                "criteria {} of {} are not in any child's covers",
                missing.join(", "),
                node.key
            ),
        );
    }

    // Scope containment.
    let node_scope = scope_alts(&node.write_scope, fold_case);
    for c in children {
        let escaping: Vec<&str> = c
            .write_scope
            .iter()
            .filter(|g| !glob_contained(g, node_scope.as_deref(), fold_case))
            .map(String::as_str)
            .collect();
        if !escaping.is_empty() {
            push(
                SubplanCode::ScopeEscapes,
                vec![c.key.clone()],
                format!(
                    "{} writes {} outside the scope of {}",
                    c.key,
                    escaping.join(", "),
                    node.key
                ),
            );
        }
    }

    // Size.
    if children.len() > MAX_SUBPLAN_CHILDREN {
        push(
            SubplanCode::TooMany,
            children.iter().map(|c| c.key.clone()).collect(),
            format!(
                "the sub-plan has {} children (max {MAX_SUBPLAN_CHILDREN})",
                children.len()
            ),
        );
    }
    let node_criteria = node.criteria.as_ref().map_or(0, Vec::len);
    if node_criteria >= UNDER_SPLIT_CRITERIA && children.len() == 1 {
        push(
            SubplanCode::UnderSplit,
            vec![children[0].key.clone()],
            format!(
                "{} has {node_criteria} criteria but the sub-plan has one child; split it",
                node.key
            ),
        );
    }
    if let Some(node_mean) = node.estimate().map(|e| pert_mean(&e))
        && node_mean.is_finite()
        && node_mean > 0.0
    {
        let floor = node_mean * OVER_SPLIT_RATIO;
        let small: Vec<&PlannedTask> = children
            .iter()
            .filter(|c| {
                c.estimate()
                    .map(|e| pert_mean(&e))
                    .is_some_and(|m| m < floor)
            })
            .collect();
        if !small.is_empty() {
            let keys = keys_of(&small);
            push(
                SubplanCode::OverSplit,
                keys.clone(),
                format!(
                    "{} estimate under a quarter of {} ({node_mean:.0} min); merge them",
                    keys.join(", "),
                    node.key
                ),
            );
        }
    }

    // Depth: a deferred child would open a board one level further down.
    let grand_depth = child_depth.saturating_add(1);
    if grand_depth > limits.max_depth {
        let deep: Vec<&PlannedTask> = children.iter().filter(|c| c.deferred()).collect();
        if !deep.is_empty() {
            let keys = keys_of(&deep);
            push(
                SubplanCode::TooDeep,
                keys.clone(),
                format!(
                    "{} are deferred, but their child board would be at depth {grand_depth} (max {})",
                    keys.join(", "),
                    limits.max_depth
                ),
            );
        }
    }

    // Plan invariants; scope conflicts only make the order arbitrary.
    if children.is_empty() {
        push(
            SubplanCode::Invalid,
            Vec::new(),
            "a sub-plan needs at least one child".to_owned(),
        );
    }
    for p in check_plan(children, fold_case).problems {
        if p.code != ProblemCode::ScopeConflict {
            push(SubplanCode::Invalid, p.keys, p.message);
        }
    }
    issues
}

/// The PERT mean of a three-point estimate.
fn pert_mean(e: &crate::sim::Estimate) -> f64 {
    (e.low + 4.0 * e.mode + e.high) / 6.0
}

/// One glob read the way [`Glob::parse`] reads it: its repo qualifier and its brace
/// alternatives as segment lists (a slash-less glob starts with `**`), folded with `fold_case`.
struct GlobAlts {
    repo: Option<String>,
    alts: Vec<Vec<String>>,
}

/// Parse one scope entry. `None` when it is not a valid glob.
fn glob_alts(raw: &str, fold_case: bool) -> Option<GlobAlts> {
    // Normalise as the plan check stores it (`\` to `/`, anchored entries keep `./`).
    let (norm, _) = check_scope(&[raw.to_owned()], fold_case).ok()?;
    let norm = norm.into_iter().next()?;
    Glob::parse(&norm, fold_case).ok()?;
    let (repo, rest) = split_repo(&norm);
    let basename = !rest.contains('/');
    let mut alts = Vec::new();
    for alt in expand_braces(rest).ok()? {
        let rel = normalize_rel(&alt).ok()?;
        let rel = if fold_case { rel.to_lowercase() } else { rel };
        let mut segs: Vec<String> = rel.split('/').map(str::to_owned).collect();
        if basename {
            segs.insert(0, "**".to_owned());
        }
        alts.push(segs);
    }
    Some(GlobAlts {
        repo: repo.map(str::to_owned),
        alts,
    })
}

/// Every entry of a scope, or `None` when one does not parse (nothing can be proven inside it).
fn scope_alts(scope: &[String], fold_case: bool) -> Option<Vec<GlobAlts>> {
    scope.iter().map(|g| glob_alts(g, fold_case)).collect()
}

/// Does every path `glob` matches lie inside `scope`? Conservative: false when unsure.
fn glob_contained(glob: &str, scope: Option<&[GlobAlts]>, fold_case: bool) -> bool {
    let (Some(scope), Some(g)) = (scope, glob_alts(glob, fold_case)) else {
        return false;
    };
    g.alts.iter().all(|alt| {
        scope.iter().any(|outer| {
            let repo_ok = match &outer.repo {
                None => true,
                Some(r) => g.repo.as_ref() == Some(r),
            };
            repo_ok && outer.alts.iter().any(|o| seg_list_within(alt, o))
        })
    })
}

/// Is every path matched by segment list `inner` matched by `outer`? A `**` segment is zero or
/// more segments, except a trailing one, which needs at least one. Sound, not complete.
fn seg_list_within(inner: &[String], outer: &[String]) -> bool {
    let cols = inner.len() + 1;
    let mut memo: Vec<Option<bool>> = vec![None; (outer.len() + 1) * cols];
    fn go(
        inner: &[String],
        outer: &[String],
        i: usize,
        j: usize,
        cols: usize,
        memo: &mut [Option<bool>],
    ) -> bool {
        if let Some(hit) = memo[i * cols + j] {
            return hit;
        }
        let out = if i == outer.len() {
            // Any non-empty rest of `inner` needs at least one segment.
            j == inner.len()
        } else if outer[i] == "**" {
            if i + 1 == outer.len() {
                j < inner.len()
            } else {
                // Match zero segments, or absorb whatever inner[j] matches (its `**` included).
                go(inner, outer, i + 1, j, cols, memo)
                    || (j < inner.len() && go(inner, outer, i, j + 1, cols, memo))
            }
        } else {
            j < inner.len()
                && inner[j] != "**"
                && seg_within(&inner[j], &outer[i])
                && go(inner, outer, i + 1, j + 1, cols, memo)
        };
        memo[i * cols + j] = Some(out);
        out
    }
    go(inner, outer, 0, 0, cols, &mut memo)
}

fn is_wild(seg: &str) -> bool {
    seg.contains(['*', '?'])
}

fn literal_prefix(seg: &str) -> &str {
    seg.find(['*', '?']).map_or(seg, |i| &seg[..i])
}

fn literal_suffix(seg: &str) -> &str {
    seg.rfind(['*', '?']).map_or(seg, |i| &seg[i + 1..])
}

/// One segment pattern against one name: `*` is any run of characters, `?` exactly one.
fn seg_matches(pat: &str, name: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if p < pat.len() && (pat[p] == '?' || pat[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

/// Is every name `inner` matches also matched by `outer`? A literal is checked directly; a
/// wildcard `inner` is proven only against an `outer` of the form `prefix*suffix` (one run of
/// stars, no `?`) whose prefix and suffix it carries.
fn seg_within(inner: &str, outer: &str) -> bool {
    if inner == outer {
        return true;
    }
    if !is_wild(inner) {
        return seg_matches(outer, inner);
    }
    if !is_wild(outer) || outer.contains('?') {
        return false;
    }
    let (po, so) = (literal_prefix(outer), literal_suffix(outer));
    if !outer[po.len()..outer.len() - so.len()]
        .chars()
        .all(|c| c == '*')
    {
        return false;
    }
    // Every inner name is literal_prefix(inner) + .. + literal_suffix(inner), the two parts
    // disjoint, so it starts with `po` and ends with `so` without them overlapping.
    literal_prefix(inner).starts_with(po) && literal_suffix(inner).ends_with(so)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::Criterion;
    use crate::scope::{Scope, to_repo_path};
    use proptest::prelude::*;
    use serde_json::{Map, Value, json};

    fn task(key: &str, scope: &[&str], extra: Value) -> PlannedTask {
        let extra: Map<String, Value> = match extra {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        PlannedTask {
            key: key.to_owned(),
            title: format!("task {key}"),
            acceptance: "works".to_owned(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on_keys: Vec::new(),
            workflow_id: "default".to_owned(),
            criteria: None,
            extra,
        }
    }

    fn with_criteria(mut t: PlannedTask, ids: &[&str]) -> PlannedTask {
        t.criteria = Some(
            ids.iter()
                .map(|id| Criterion {
                    id: id.to_string(),
                    text: format!("criterion {id}"),
                    test: None,
                    manual: None,
                })
                .collect(),
        );
        t
    }

    fn est(mode: f64) -> Value {
        json!({"low": mode, "mode": mode, "high": mode})
    }

    fn codes(issues: &[SubplanIssue]) -> Vec<SubplanCode> {
        issues.iter().map(|i| i.code).collect()
    }

    fn check(node: &PlannedTask, children: &[PlannedTask]) -> Vec<SubplanIssue> {
        check_subplan(node, children, 1, &TreeLimits::default(), false)
    }

    fn contained(child: &str, node: &[&str], fold: bool) -> bool {
        let node: Vec<String> = node.iter().map(|s| s.to_string()).collect();
        glob_contained(child, scope_alts(&node, fold).as_deref(), fold)
    }

    fn node() -> PlannedTask {
        with_criteria(
            task("n", &["src/nest/**"], json!({"estimate": est(120.0)})),
            &["c1", "c2"],
        )
    }

    #[test]
    fn subplan_good_split_passes() {
        let children = [
            task(
                "a",
                &["src/nest/a.rs"],
                json!({"covers": ["c1"], "estimate": est(60.0)}),
            ),
            task(
                "b",
                &["src/nest/b/**"],
                json!({"covers": ["c2"], "estimate": est(60.0)}),
            ),
        ];
        assert_eq!(check(&node(), &children), Vec::new());
    }

    #[test]
    fn subplan_criteria_not_conserved_names_the_ids() {
        let children = [task("a", &["src/nest/a.rs"], json!({"covers": ["c1"]}))];
        let issues = check(&node(), &children);
        assert_eq!(codes(&issues), [SubplanCode::CriteriaNotConserved]);
        assert_eq!(issues[0].keys, ["c2"]);
        assert_eq!(
            issues[0].message,
            "criteria c2 of n are not in any child's covers"
        );
    }

    #[test]
    fn subplan_scope_escapes() {
        let children = [
            task(
                "a",
                &["src/nest/a.rs", "src/other.rs"],
                json!({"covers": ["c1", "c2"]}),
            ),
            task("b", &["src/nest/**"], json!({})),
        ];
        // a and b also overlap: that scope conflict is not an issue.
        let issues = check(&node(), &children);
        assert_eq!(codes(&issues), [SubplanCode::ScopeEscapes]);
        assert_eq!(issues[0].keys, ["a"]);
        assert_eq!(
            issues[0].message,
            "a writes src/other.rs outside the scope of n"
        );
        // A bad glob cannot be proven inside: it escapes, and the plan check calls it Invalid.
        let bad = [task("a", &["../x"], json!({"covers": ["c1", "c2"]}))];
        assert_eq!(
            codes(&check(&node(), &bad)),
            [SubplanCode::ScopeEscapes, SubplanCode::Invalid]
        );
    }

    #[test]
    fn subplan_scope_conflicts_are_not_invalid() {
        let children = [
            task("a", &["src/nest/**"], json!({"covers": ["c1"]})),
            task("b", &["src/nest/b.rs"], json!({"covers": ["c2"]})),
        ];
        assert_eq!(check(&node(), &children), Vec::new());
    }

    #[test]
    fn subplan_too_many_children() {
        let children: Vec<PlannedTask> = (0..9)
            .map(|i| {
                task(
                    &format!("k{i}"),
                    &[&format!("src/nest/{i}.rs")],
                    json!({"covers": ["c1", "c2"]}),
                )
            })
            .collect();
        let issues = check(&node(), &children);
        assert_eq!(codes(&issues), [SubplanCode::TooMany]);
        assert_eq!(issues[0].keys.len(), 9);
        assert!(check(&node(), &children[..8]).is_empty());
    }

    #[test]
    fn subplan_under_split() {
        let ids = ["c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8"];
        let big = with_criteria(task("n", &["src/nest/**"], json!({})), &ids);
        let one = [task("a", &["src/nest/**"], json!({"covers": ids}))];
        let issues = check(&big, &one);
        assert_eq!(codes(&issues), [SubplanCode::UnderSplit]);
        assert_eq!(issues[0].keys, ["a"]);
        // Seven criteria and one child is fine.
        let small = with_criteria(task("n", &["src/nest/**"], json!({})), &ids[..7]);
        assert!(check(&small, &one).is_empty());
    }

    #[test]
    fn subplan_over_split() {
        let children = [
            task(
                "a",
                &["src/nest/a.rs"],
                json!({"covers": ["c1"], "estimate": est(29.0)}),
            ),
            task(
                "b",
                &["src/nest/b.rs"],
                json!({"covers": ["c2"], "estimate": est(30.0)}),
            ),
            task("c", &["src/nest/c.rs"], json!({})),
        ];
        let issues = check(&node(), &children);
        assert_eq!(codes(&issues), [SubplanCode::OverSplit]);
        assert_eq!(issues[0].keys, ["a"]);
        // No node estimate: no over-split judgement.
        let bare = with_criteria(task("n", &["src/nest/**"], json!({})), &["c1", "c2"]);
        assert!(check(&bare, &children).is_empty());
    }

    #[test]
    fn subplan_too_deep() {
        let deferred =
            json!({"covers": ["c1", "c2"], "expand": {"mode": "deferred", "reason": "big"}});
        let children = [task("a", &["src/nest/**"], deferred)];
        let l = TreeLimits::default();
        // A child board at depth 1 may hold deferred tasks (their board is at depth 2).
        assert!(check_subplan(&node(), &children, 1, &l, false).is_empty());
        let issues = check_subplan(&node(), &children, 2, &l, false);
        assert_eq!(codes(&issues), [SubplanCode::TooDeep]);
        assert_eq!(issues[0].keys, ["a"]);
    }

    #[test]
    fn subplan_invalid_plan_problems() {
        let mut a = task("a", &["src/nest/a.rs"], json!({"covers": ["c1", "c2"]}));
        a.depends_on_keys = vec!["ghost".to_owned()];
        let issues = check(&node(), &[a]);
        assert_eq!(codes(&issues), [SubplanCode::Invalid]);
        assert_eq!(issues[0].message, "unknown dependency ghost of a");

        let dup = [
            task("a", &["src/nest/a.rs"], json!({"covers": ["c1", "c2"]})),
            task("a", &["src/nest/b.rs"], json!({})),
        ];
        assert_eq!(codes(&check(&node(), &dup)), [SubplanCode::Invalid]);

        let empty = check(&node(), &[]);
        assert_eq!(
            codes(&empty),
            [SubplanCode::CriteriaNotConserved, SubplanCode::Invalid]
        );
    }

    #[test]
    fn subplan_codes_serialize_screaming() {
        assert_eq!(
            serde_json::to_value(SubplanCode::CriteriaNotConserved).unwrap(),
            "CRITERIA_NOT_CONSERVED"
        );
    }

    #[test]
    fn subplan_containment_table() {
        // (child glob, node scope, fold_case, contained)
        let cases: &[(&str, &[&str], bool, bool)] = &[
            ("src/a.rs", &["src/**"], false, true),
            ("src/a/b/c.rs", &["src/**"], false, true),
            ("src/**", &["src/**"], false, true),
            ("src/a/**", &["src/**"], false, true),
            ("src/*.rs", &["src/**"], false, true),
            ("src/**/x.rs", &["src/**"], false, true),
            ("src", &["src/**"], false, false),
            ("src/**", &["src/a/**"], false, false),
            ("src/**", &["src/*"], false, false),
            ("src/*.rs", &["src/*"], false, true),
            ("src/a*.rs", &["src/*.rs"], false, true),
            ("src/a?.rs", &["src/a*"], false, true),
            ("src/*.rs", &["src/a*.rs"], false, false),
            ("src/*.rs", &["src/?.rs"], false, false),
            ("src/{a,b}.rs", &["src/a.rs", "src/b.rs"], false, true),
            ("src/{a,c}.rs", &["src/a.rs", "src/b.rs"], false, false),
            ("src/a.rs", &["src/{a,b}.rs"], false, true),
            // A basename glob means anywhere: only `**` scopes hold it.
            ("foo.rs", &["src/**"], false, false),
            ("foo.rs", &["**"], false, true),
            ("foo.rs", &["**/*.rs"], false, true),
            ("src/foo.rs", &["foo.rs"], false, true),
            ("./foo.rs", &["foo.rs"], false, true),
            ("foo.rs", &["./foo.rs"], false, false),
            // Repo qualifiers.
            ("api:src/a.rs", &["api:src/**"], false, true),
            ("api:src/a.rs", &["src/**"], false, true),
            ("src/a.rs", &["api:src/**"], false, false),
            ("app:src/a.rs", &["api:src/**"], false, false),
            // Case folding.
            ("SRC/a.rs", &["src/**"], true, true),
            ("SRC/a.rs", &["src/**"], false, false),
            // Backslashes are normalised as the plan check does.
            ("src\\a.rs", &["src/**"], false, true),
            // Unparsable globs prove nothing.
            ("../x", &["**"], false, false),
            ("src/a.rs", &["src/{a"], false, false),
        ];
        for &(child, node, fold, want) in cases {
            assert_eq!(
                contained(child, node, fold),
                want,
                "{child:?} within {node:?} (fold {fold})"
            );
        }
    }

    fn arb_glob() -> impl Strategy<Value = String> {
        let seg = prop::sample::select(vec![
            "a", "b", "ab", "*", "a*", "*b", "?", "**", "x.ts", "*.ts", "{a,b}", "a?",
        ]);
        (
            prop::sample::select(vec!["", "api:", "app:"]),
            prop::collection::vec(seg, 1..4),
        )
            .prop_map(|(repo, segs)| format!("{repo}{}", segs.join("/")))
    }

    fn arb_path() -> impl Strategy<Value = String> {
        let seg = prop::sample::select(vec!["a", "b", "ab", "ba", "x.ts", "y.ts", "aa"]);
        (
            prop::sample::select(vec!["", "api:", "app:"]),
            prop::collection::vec(seg, 1..5),
        )
            .prop_map(|(repo, segs)| format!("{repo}{}", segs.join("/")))
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 2000,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        /// Containment is sound against the real matcher: a contained glob never matches a path
        /// its container does not.
        #[test]
        fn subplan_prop_containment_is_sound(
            inner in arb_glob(),
            outer in arb_glob(),
            paths in prop::collection::vec(arb_path(), 1..12),
        ) {
            if contained(&inner, &[&outer], false) {
                let si = Scope::parse(&[&inner], false).unwrap();
                let so = Scope::parse(&[&outer], false).unwrap();
                for p in &paths {
                    let p = to_repo_path(p).unwrap();
                    prop_assert!(
                        !si.matches(&p) || so.matches(&p),
                        "{inner} within {outer}, but {p} escapes"
                    );
                }
            }
        }

        /// Every valid glob lies within itself.
        #[test]
        fn subplan_prop_containment_is_reflexive(g in arb_glob()) {
            prop_assert!(contained(&g, &[&g], false), "{g} not within itself");
        }
    }
}

//! Mechanical plan repair (spec 2026-12-15 planner, section 4): fixes that need no model call.
//!
//! The passes run in a fixed order so a second `repair` finds nothing to do: trim, kebab-case
//! keys (and references), dedupe keys, clean dependencies, normalize scopes, default
//! `workflowId`, then order scope conflicts.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

use crate::plan::{InterfaceSpec, Needs, PlanFile, PlannedTask, ProblemCode, SpecKind, check_plan};
use crate::planlint::norm_sig;
use crate::scope::split_repo;

/// One fix applied, on a task (`key`) or the whole plan.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fix {
    pub key: Option<String>,
    pub what: String,
}

/// The `workflowId` an empty one becomes.
pub const DEFAULT_WORKFLOW: &str = "default";
/// The schema's cap on `dependsOnKeys`; ordering a conflict never goes past it.
const MAX_DEPS: usize = 32;

/// Mechanical fixes only: trim fields; kebab-case keys and rewrite references; drop self and
/// unknown dependencies; dedupe keys with a numeric suffix; normalize scope globs (`\` to `/`,
/// strip `./`, collapse `//`); default `workflowId`; fill a missing spec `at`; then, until
/// nothing changes: add the dependency on a consumed signature's only producer, drop
/// `needs: compile`-only dependencies (where Rust stubs can land), fold tests-only
/// steps, order each SCOPE_CONFLICT pair by adding a dependency from the later task (plan order)
/// to the earlier one when that adds no cycle, and fold foundation chains within the caps
/// (scaffold mode).
pub fn repair(plan: &mut crate::plan::PlanFile, fold_case: bool) -> Vec<Fix> {
    repair_with(plan, fold_case, false)
}

/// [`repair`]; with `allow_overlap` a SCOPE_CONFLICT pair stays unordered, for boards whose
/// merge step combines tasks that write the same files.
pub fn repair_with(
    plan: &mut crate::plan::PlanFile,
    fold_case: bool,
    allow_overlap: bool,
) -> Vec<Fix> {
    let mut fixes = Vec::new();
    trim(plan, &mut fixes);
    kebab_keys(plan, &mut fixes);
    dedupe_keys(plan, &mut fixes);
    clean_deps(plan, &mut fixes);
    normalize_scopes(plan, &mut fixes);
    default_workflow(plan, &mut fixes);
    normalize_interfaces(plan, &mut fixes);
    fill_spec_at(plan, &mut fixes);
    // Each pass can make work for another (a dropped edge leaves a tests step with one
    // dependency, a fold merges consumes); run them until none finds anything.
    for _ in 0..plan.tasks.len() + 2 {
        let before = fixes.len();
        add_producer_edges(plan, &mut fixes);
        drop_compile_edges(plan, fold_case, &mut fixes);
        fold_tests_steps(plan, &mut fixes);
        if !allow_overlap {
            order_conflicts(plan, fold_case, &mut fixes);
        }
        fold_foundation_chains(plan, &mut fixes);
        if fixes.len() == before {
            break;
        }
    }
    fixes
}

/// Coerce `interfaces.needs` from an empty array `[]` (a common planner draft typo) to `{}`.
fn normalize_interfaces(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for t in &mut plan.tasks {
        let Some(ifaces) = t.extra.get_mut("interfaces").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(needs) = ifaces.get_mut("needs")
            && let Some(arr) = needs.as_array()
            && arr.is_empty()
        {
            *needs = Value::Object(serde_json::Map::new());
            fix(
                fixes,
                &t.key,
                "normalized `interfaces.needs` from [] to {}".to_owned(),
            );
        }
    }
}

/// A Rust `interfaces.spec` entry without `at` gets its owner's (implementer's, else its own
/// task's) first concrete `.rs` scope entry.
fn fill_spec_at(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for ti in 0..plan.tasks.len() {
        let key = plan.tasks[ti].key.clone();
        let Some(arr) = plan.tasks[ti]
            .extra
            .get("interfaces")
            .and_then(|i| i.get("spec"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        let mut fills = Vec::new();
        for (j, v) in arr.iter().enumerate() {
            let Ok(s) = serde_json::from_value::<InterfaceSpec>(v.clone()) else {
                continue;
            };
            if s.at.is_some() || !matches!(s.kind, SpecKind::Fn | SpecKind::Type | SpecKind::Trait)
            {
                continue;
            }
            let owner = s.implementer.clone().unwrap_or_else(|| key.clone());
            let Some(o) = plan.tasks.iter().find(|t| t.key == owner) else {
                continue;
            };
            let at = o
                .write_scope
                .iter()
                .find_map(|g| crate::planlint::literal_path(g).filter(|p| p.ends_with(".rs")));
            if let Some(at) = at {
                fills.push((j, s.name, at));
            }
        }
        for (j, name, at) in fills {
            if let Some(entry) = plan.tasks[ti]
                .extra
                .get_mut("interfaces")
                .and_then(|i| i.get_mut("spec"))
                .and_then(|s| s.get_mut(j))
                .and_then(Value::as_object_mut)
            {
                entry.insert("at".into(), Value::from(at.clone()));
                fix(
                    fixes,
                    &key,
                    format!("set `at` of spec entry {name} to {at} (first .rs scope entry)"),
                );
            }
        }
    }
}

/// Make a task depend on the producer of what it consumes when the plan forgot to: exactly one
/// other task produces the signature and nothing the task waits on does. Skipped where a Rust
/// stub stands in for the producer (`needs: compile`), and where the edge would close a cycle.
fn add_producer_edges(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    let stubbed = crate::planlint::stubs_can_land(plan);
    let produces: Vec<BTreeSet<String>> = plan
        .tasks
        .iter()
        .map(|t| t.interfaces().1.iter().map(|s| norm_sig(s)).collect())
        .collect();
    for i in 0..plan.tasks.len() {
        for (sig, needs) in plan.tasks[i].consume_needs() {
            let sig = norm_sig(&sig);
            if sig.is_empty() || (stubbed && needs == Needs::Compile) || produces[i].contains(&sig)
            {
                continue;
            }
            let mut from = (0..plan.tasks.len()).filter(|&p| produces[p].contains(&sig));
            let (Some(p), None) = (from.next(), from.next()) else {
                continue;
            };
            if reaches(&plan.tasks, i, p)
                || reaches(&plan.tasks, p, i)
                || plan.tasks[i].depends_on_keys.len() >= MAX_DEPS
            {
                continue;
            }
            let dep = plan.tasks[p].key.clone();
            let t = &mut plan.tasks[i];
            t.depends_on_keys.push(dep.clone());
            fix(
                fixes,
                &t.key,
                format!("added dependency on {dep}: it produces `{sig}`, which this task consumes"),
            );
        }
    }
}

/// Where Rust stubs can land, drop each dependency that exists only for `needs: compile` consumes
/// (`planlint::compile_only_edges`): the scaffold's stubs compile without the producer.
fn drop_compile_edges(plan: &mut PlanFile, fold_case: bool, fixes: &mut Vec<Fix>) {
    if !crate::planlint::stubs_can_land(plan) {
        return;
    }
    let edges: Vec<(usize, String)> = crate::planlint::compile_only_edges(plan, fold_case)
        .into_iter()
        .map(|(t, d)| (t, plan.tasks[d].key.clone()))
        .collect();
    for (t, dep) in edges {
        let task = &mut plan.tasks[t];
        task.depends_on_keys.retain(|k| *k != dep);
        fix(
            fixes,
            &task.key.clone(),
            format!(
                "dropped dependency on {dep}: it only consumes `needs: compile` interfaces, which the scaffold stubs"
            ),
        );
    }
}

/// In scaffold mode, fold each FOUNDATION_CHAIN (`planlint::foundation_chains`) into its first
/// task when the merged task stays within the scaffold caps.
fn fold_foundation_chains(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    if !crate::planlint::scaffold_mode(plan) {
        return;
    }
    for _ in 0..plan.tasks.len() {
        let chains = crate::planlint::foundation_chains(plan);
        let Some(chain) = chains
            .into_iter()
            .find(|c| crate::planlint::within_scaffold_caps(plan, c))
        else {
            return;
        };
        let keys: Vec<String> = chain.iter().map(|&i| plan.tasks[i].key.clone()).collect();
        for k in &keys[1..] {
            let pos = |k: &str| plan.tasks.iter().position(|t| t.key == k);
            if let (Some(t), Some(d)) = (pos(k), pos(&keys[0])) {
                fold(plan, t, d, "foundation task", "FOUNDATION_CHAIN", fixes);
            }
        }
    }
}

/// Fold every STANDALONE_TESTS_STEP task (`planlint::standalone_tests_steps`) into its one
/// dependency, until none is left (a fold can make the next one).
fn fold_tests_steps(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for _ in 0..plan.tasks.len() {
        let Some(&(t, d)) = crate::planlint::standalone_tests_steps(plan).first() else {
            return;
        };
        fold(
            plan,
            t,
            d,
            "tests-only task",
            "STANDALONE_TESTS_STEP",
            fixes,
        );
    }
}

/// Task `t` merged into task `d`: its scope, dependencies, criteria (a clashing id gets the
/// folded key as a prefix), acceptance, covers, interfaces and estimate join `d`'s, and every
/// reference to `t` (dependencies, decision `blocks`, spec `implementer`) now means `d`.
fn fold(plan: &mut PlanFile, t: usize, d: usize, what: &str, code: &str, fixes: &mut Vec<Fix>) {
    let tests = plan.tasks.remove(t);
    let d = if d > t { d - 1 } else { d };
    let into = plan.tasks[d].key.clone();
    let dst = &mut plan.tasks[d];
    for g in &tests.write_scope {
        if !dst.write_scope.contains(g) {
            dst.write_scope.push(g.clone());
        }
    }
    for k in &tests.depends_on_keys {
        if *k != into && *k != tests.key && !dst.depends_on_keys.contains(k) {
            dst.depends_on_keys.push(k.clone());
        }
    }
    if let Some(crit) = tests.criteria.clone() {
        let have = dst.criteria.get_or_insert_with(Vec::new);
        for mut c in crit {
            let mut id = c.id.clone();
            if have.iter().any(|h| h.id == id) {
                id = format!("{}-{}", tests.key, c.id);
                let base = id.clone();
                let mut n = 2;
                while have.iter().any(|h| h.id == id) {
                    id = format!("{base}-{n}");
                    n += 1;
                }
            }
            c.id = id;
            have.push(c);
        }
    }
    if !tests.acceptance.is_empty() && tests.acceptance != dst.acceptance {
        dst.acceptance = if dst.acceptance.is_empty() {
            tests.acceptance.clone()
        } else {
            format!("{} {}", dst.acceptance, tests.acceptance)
        };
    }
    let covers = dedup_strs(dst.covers().into_iter().chain(tests.covers()));
    if !covers.is_empty() {
        dst.extra.insert("covers".into(), Value::from(covers));
    }
    if dst.extra.contains_key("interfaces") || tests.extra.contains_key("interfaces") {
        let ((c1, p1), (c2, p2)) = (dst.interfaces(), tests.interfaces());
        let produces = dedup_strs(p1.into_iter().chain(p2));
        let consumes: Vec<String> = dedup_strs(c1.into_iter().chain(c2))
            .into_iter()
            .filter(|c| !produces.contains(c))
            .collect();
        let part = |t: &PlannedTask, k: &str| {
            t.extra
                .get("interfaces")
                .and_then(|i| i.get(k))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let mut merged = serde_json::Map::new();
        merged.insert("consumes".into(), Value::from(consumes.clone()));
        merged.insert("produces".into(), Value::from(produces));
        let spec: Vec<Value> = [part(dst, "spec"), part(&tests, "spec")]
            .into_iter()
            .filter_map(|v| match v {
                Value::Array(a) => Some(a),
                _ => None,
            })
            .flatten()
            .collect();
        if !spec.is_empty() {
            merged.insert("spec".into(), Value::Array(spec));
        }
        let mut needs = serde_json::Map::new();
        for v in [part(&tests, "needs"), part(dst, "needs")] {
            if let Value::Object(o) = v {
                needs.extend(o.into_iter().filter(|(k, _)| consumes.contains(k)));
            }
        }
        if !needs.is_empty() {
            merged.insert("needs".into(), Value::Object(needs));
        }
        dst.extra.insert("interfaces".into(), Value::Object(merged));
    }
    if let (Some(a), Some(b)) = (dst.estimate(), tests.estimate()) {
        dst.extra.insert(
            "estimate".into(),
            serde_json::json!({"low": a.low + b.low, "mode": a.mode + b.mode, "high": a.high + b.high}),
        );
    }
    for o in &mut plan.tasks {
        let own = o.key.clone();
        let deps = std::mem::take(&mut o.depends_on_keys);
        o.depends_on_keys = dedup_strs(
            deps.into_iter()
                .map(|k| if k == tests.key { into.clone() } else { k })
                .filter(|k| *k != own),
        );
    }
    for dec in plan.decisions.iter_mut().flatten() {
        let blocks = std::mem::take(&mut dec.blocks);
        dec.blocks = dedup_strs(
            blocks
                .into_iter()
                .map(|k| if k == tests.key { into.clone() } else { k }),
        );
    }
    for o in &mut plan.tasks {
        let Some(spec) = o
            .extra
            .get_mut("interfaces")
            .and_then(|i| i.get_mut("spec"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for e in spec.iter_mut().filter_map(Value::as_object_mut) {
            if e.get("implementer").and_then(Value::as_str) == Some(tests.key.as_str()) {
                e.insert("implementer".into(), Value::from(into.clone()));
            }
        }
    }
    fix(
        fixes,
        &into,
        format!("folded {what} {} into {into} ({code})", tests.key),
    );
}

fn dedup_strs(it: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in it {
        if !v.contains(&s) {
            v.push(s);
        }
    }
    v
}

fn fix(fixes: &mut Vec<Fix>, key: &str, what: String) {
    fixes.push(Fix {
        key: Some(key.to_owned()),
        what,
    });
}

/// Trim `s` in place; true when it changed.
fn trim_in(s: &mut String) -> bool {
    let t = s.trim();
    if t.len() == s.len() {
        return false;
    }
    *s = t.to_owned();
    true
}

/// Trim each entry and drop the blank ones; true when anything changed.
fn trim_list(v: &mut Vec<String>) -> bool {
    let mut changed = false;
    for s in v.iter_mut() {
        changed |= trim_in(s);
    }
    let n = v.len();
    v.retain(|s| !s.is_empty());
    changed || v.len() != n
}

fn trim(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for t in &mut plan.tasks {
        let mut fields = Vec::new();
        if trim_in(&mut t.key) {
            fields.push("key");
        }
        if trim_in(&mut t.title) {
            fields.push("title");
        }
        if trim_in(&mut t.acceptance) {
            fields.push("acceptance");
        }
        if trim_list(&mut t.write_scope) {
            fields.push("writeScope");
        }
        if trim_list(&mut t.depends_on_keys) {
            fields.push("dependsOnKeys");
        }
        if trim_in(&mut t.workflow_id) {
            fields.push("workflowId");
        }
        let mut crit = false;
        for c in t.criteria.iter_mut().flatten() {
            crit |= trim_in(&mut c.id) | trim_in(&mut c.text);
            if let Some(test) = c.test.as_mut() {
                crit |= trim_in(test);
            }
        }
        if crit {
            fields.push("criteria");
        }
        if !fields.is_empty() {
            fix(fixes, &t.key, format!("trimmed {}", fields.join(", ")));
        }
    }
}

/// `fooBar_baz Qux` -> `foo-bar-baz-qux`: ASCII lowercased with a break before an uppercase
/// letter that follows a lowercase letter or digit; every run of other ASCII characters is one
/// `-`; non-ASCII letters and digits are kept as they are. Idempotent; empty becomes `task`.
pub fn kebab(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_lower = false;
    let mut pending_dash = false;
    for ch in s.chars() {
        let keep = ch.is_ascii_alphanumeric() || (!ch.is_ascii() && ch.is_alphanumeric());
        if !keep {
            pending_dash = true;
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower {
            pending_dash = true;
        }
        if pending_dash && !out.is_empty() {
            out.push('-');
        }
        pending_dash = false;
        prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        out.push(ch.to_ascii_lowercase());
    }
    if out.is_empty() {
        "task".to_owned()
    } else {
        out
    }
}

/// Kebab-case every key and every reference to one (dependencies, decision `blocks`), so a
/// reference written the way the key was written still resolves.
fn kebab_keys(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for t in &mut plan.tasks {
        let k = kebab(&t.key);
        if k != t.key {
            fix(fixes, &k, format!("renamed key {} to {k}", t.key));
            t.key = k;
        }
    }
    for t in &mut plan.tasks {
        let mut rewrote = Vec::new();
        for d in &mut t.depends_on_keys {
            let k = kebab(d);
            if k != *d {
                rewrote.push(format!("{d} to {k}"));
                *d = k;
            }
        }
        if !rewrote.is_empty() {
            fix(
                fixes,
                &t.key,
                format!("rewrote dependencies {}", rewrote.join(", ")),
            );
        }
    }
    for d in plan.decisions.iter_mut().flatten() {
        let mut rewrote = Vec::new();
        for b in &mut d.blocks {
            let k = kebab(b);
            if k != *b {
                rewrote.push(format!("{b} to {k}"));
                *b = k;
            }
        }
        if !rewrote.is_empty() {
            fixes.push(Fix {
                key: None,
                what: format!("decision {}: rewrote blocks {}", d.id, rewrote.join(", ")),
            });
        }
    }
}

/// A repeated key gets the smallest free `-N` (N >= 2); references keep meaning the first task.
fn dedupe_keys(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    let mut all: BTreeSet<String> = plan.tasks.iter().map(|t| t.key.clone()).collect();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for t in &mut plan.tasks {
        if seen.insert(t.key.clone()) {
            continue;
        }
        let new = (2..)
            .map(|n| format!("{}-{n}", t.key))
            .find(|k| !all.contains(k))
            .expect("some suffix is free");
        fix(
            fixes,
            &new,
            format!("renamed duplicate key {} to {new}", t.key),
        );
        all.insert(new.clone());
        seen.insert(new.clone());
        t.key = new;
    }
}

fn clean_deps(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    let keys: BTreeSet<String> = plan.tasks.iter().map(|t| t.key.clone()).collect();
    for t in &mut plan.tasks {
        let mut kept: Vec<String> = Vec::with_capacity(t.depends_on_keys.len());
        let mut dropped = Vec::new();
        for d in t.depends_on_keys.drain(..) {
            if d == t.key {
                dropped.push("itself".to_owned());
            } else if !keys.contains(&d) {
                dropped.push(format!("unknown {d}"));
            } else if kept.contains(&d) {
                dropped.push(format!("repeated {d}"));
            } else {
                kept.push(d);
            }
        }
        t.depends_on_keys = kept;
        if !dropped.is_empty() {
            fix(
                fixes,
                &t.key,
                format!("dropped dependencies on {}", dropped.join(", ")),
            );
        }
    }
}

/// `\` to `/`, `//` collapsed, leading `./` stripped. A slash-less remainder keeps one `./`: a
/// glob without a slash matches a basename anywhere, so the `./` is what anchors it to the root
/// (as `plan check` stores it).
pub fn normalize_glob(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    let (repo, rest) = split_repo(&s);
    let mut rest = rest.to_owned();
    while rest.contains("//") {
        rest = rest.replace("//", "/");
    }
    let mut stripped = false;
    while let Some(r) = rest.strip_prefix("./") {
        rest = r.to_owned();
        stripped = true;
    }
    if stripped && !rest.contains('/') {
        rest = format!("./{rest}");
    }
    match repo {
        Some(r) => format!("{r}:{rest}"),
        None => rest,
    }
}

fn normalize_scopes(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for t in &mut plan.tasks {
        let mut out: Vec<String> = Vec::with_capacity(t.write_scope.len());
        let mut notes = Vec::new();
        for g in t.write_scope.drain(..) {
            let n = normalize_glob(&g);
            if n != g {
                notes.push(format!("{g} to {n}"));
            }
            if out.contains(&n) {
                notes.push(format!("dropped repeated {n}"));
            } else {
                out.push(n);
            }
        }
        t.write_scope = out;
        if !notes.is_empty() {
            fix(
                fixes,
                &t.key,
                format!("normalized writeScope: {}", notes.join(", ")),
            );
        }
    }
}

fn default_workflow(plan: &mut PlanFile, fixes: &mut Vec<Fix>) {
    for t in &mut plan.tasks {
        if t.workflow_id.is_empty() {
            t.workflow_id = DEFAULT_WORKFLOW.to_owned();
            fix(
                fixes,
                &t.key,
                format!("set workflowId to {DEFAULT_WORKFLOW}"),
            );
        }
    }
}

/// True when task `from` transitively depends on task `to` (indices; keys are unique here).
fn reaches(tasks: &[PlannedTask], from: usize, to: usize) -> bool {
    let mut seen = vec![false; tasks.len()];
    let mut stack = vec![from];
    while let Some(i) = stack.pop() {
        if i == to {
            return true;
        }
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        for d in &tasks[i].depends_on_keys {
            if let Some(j) = tasks.iter().position(|t| t.key == *d) {
                stack.push(j);
            }
        }
    }
    false
}

/// Each SCOPE_CONFLICT pair becomes "later depends on earlier" unless the pair is already
/// ordered (an edge added earlier in this pass may have done it), the edge would close a cycle,
/// or the later task already has the schema's maximum of dependencies.
fn order_conflicts(plan: &mut PlanFile, fold_case: bool, fixes: &mut Vec<Fix>) {
    let report = check_plan(&plan.tasks, fold_case);
    for p in report.problems {
        if p.code != ProblemCode::ScopeConflict || p.keys.len() != 2 {
            continue;
        }
        let pos = |k: &str| plan.tasks.iter().position(|t| t.key == k);
        let (Some(x), Some(y)) = (pos(&p.keys[0]), pos(&p.keys[1])) else {
            continue;
        };
        let (early, late) = (x.min(y), x.max(y));
        // Already ordered either way; the second check is also the cycle guard, since adding
        // late -> early closes a cycle exactly when early already reaches late.
        if reaches(&plan.tasks, late, early) || reaches(&plan.tasks, early, late) {
            continue;
        }
        if plan.tasks[late].depends_on_keys.len() >= MAX_DEPS {
            continue;
        }
        let dep = plan.tasks[early].key.clone();
        let t = &mut plan.tasks[late];
        t.depends_on_keys.push(dep.clone());
        fix(
            fixes,
            &t.key,
            format!("added dependency on {dep} (overlapping write scopes)"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Criterion, PlanDecision};
    use proptest::prelude::*;
    use serde_json::Map;

    fn task(key: &str, scope: &[&str], deps: &[&str]) -> PlannedTask {
        PlannedTask {
            key: key.into(),
            title: format!("Task {key}"),
            acceptance: "it works".into(),
            write_scope: scope.iter().map(|s| s.to_string()).collect(),
            depends_on_keys: deps.iter().map(|s| s.to_string()).collect(),
            workflow_id: "default".into(),
            criteria: None,
            extra: Map::new(),
        }
    }

    fn plan(tasks: Vec<PlannedTask>) -> PlanFile {
        PlanFile {
            request: None,
            verify: None,
            workspace: None,
            tasks,
            requirements: None,
            constraints: None,
            decisions: None,
        }
    }

    fn keys(p: &PlanFile) -> Vec<&str> {
        p.tasks.iter().map(|t| t.key.as_str()).collect()
    }

    fn has_cycle(p: &PlanFile, fold_case: bool) -> bool {
        check_plan(&p.tasks, fold_case)
            .problems
            .iter()
            .any(|p| p.code == ProblemCode::Cycle)
    }

    /// Repair twice: the second pass finds nothing and changes nothing.
    fn assert_idempotent(p: &mut PlanFile) -> Vec<Fix> {
        let fixes = repair(p, false);
        let once = p.clone();
        assert_eq!(repair(p, false), Vec::new(), "second repair of {once:?}");
        assert_eq!(*p, once);
        fixes
    }

    #[test]
    fn kebab_cases() {
        for (raw, want) in [
            ("lintRepair", "lint-repair"),
            ("Lint Repair", "lint-repair"),
            ("lint_repair--core", "lint-repair-core"),
            ("v2Api", "v2-api"),
            ("HTTPServer", "httpserver"),
            ("-a-", "a"),
            ("tâche", "tâche"),
            ("", "task"),
            ("!!", "task"),
            ("already-kebab-2", "already-kebab-2"),
        ] {
            assert_eq!(kebab(raw), want, "{raw}");
            assert_eq!(kebab(want), want, "idempotent on {want}");
        }
    }

    #[test]
    fn trims_fields() {
        let mut t = task(" a ", &[" src/a.rs", "  "], &[]);
        t.title = " T ".into();
        t.acceptance = "ok\n".into();
        t.workflow_id = " default ".into();
        t.criteria = Some(vec![Criterion {
            id: " c1".into(),
            text: "x".into(),
            test: Some("cargo test ".into()),
            manual: None,
        }]);
        let mut p = plan(vec![t]);
        let fixes = assert_idempotent(&mut p);
        let t = &p.tasks[0];
        assert_eq!(
            (t.key.as_str(), t.title.as_str(), t.acceptance.as_str()),
            ("a", "T", "ok")
        );
        assert_eq!(t.write_scope, vec!["src/a.rs"]);
        assert_eq!(t.workflow_id, "default");
        let c = &t.criteria.as_ref().unwrap()[0];
        assert_eq!(
            (c.id.as_str(), c.test.as_deref()),
            ("c1", Some("cargo test"))
        );
        assert_eq!(
            fixes[0].what,
            "trimmed key, title, acceptance, writeScope, workflowId, criteria"
        );
    }

    #[test]
    fn kebab_keys_and_rewrites_references() {
        let mut p = plan(vec![
            task("Api Core", &["src/a.rs"], &[]),
            task("cli_wire", &["src/b.rs"], &["Api Core"]),
        ]);
        p.decisions = Some(vec![PlanDecision {
            id: "D1".into(),
            question: "?".into(),
            options: vec!["a".into(), "b".into()],
            default: None,
            touches: vec![],
            reversible: None,
            blocks: vec!["cli_wire".into()],
        }]);
        let fixes = assert_idempotent(&mut p);
        assert_eq!(keys(&p), vec!["api-core", "cli-wire"]);
        assert_eq!(p.tasks[1].depends_on_keys, vec!["api-core"]);
        assert_eq!(p.decisions.as_ref().unwrap()[0].blocks, vec!["cli-wire"]);
        assert!(
            fixes
                .iter()
                .any(|f| f.what == "renamed key Api Core to api-core")
        );
        assert!(check_plan(&p.tasks, false).ok);
    }

    #[test]
    fn drops_self_unknown_and_repeated_deps() {
        let mut p = plan(vec![
            task("a", &["src/a.rs"], &[]),
            task("b", &["src/b.rs"], &["b", "nope", "a", "a"]),
        ]);
        let fixes = assert_idempotent(&mut p);
        assert_eq!(p.tasks[1].depends_on_keys, vec!["a"]);
        assert_eq!(
            fixes,
            vec![Fix {
                key: Some("b".into()),
                what: "dropped dependencies on itself, unknown nope, repeated a".into()
            }]
        );
    }

    #[test]
    fn dedupes_keys_with_suffix() {
        let mut p = plan(vec![
            task("a", &["src/a.rs"], &[]),
            task("a", &["src/b.rs"], &[]),
            task("a-2", &["src/c.rs"], &[]),
            task("A", &["src/d.rs"], &["a"]),
        ]);
        assert_idempotent(&mut p);
        assert_eq!(keys(&p), vec!["a", "a-3", "a-2", "a-4"]);
        // A reference keeps meaning the first task with the key.
        assert_eq!(p.tasks[3].depends_on_keys, vec!["a"]);
        assert!(check_plan(&p.tasks, false).ok);
    }

    #[test]
    fn normalizes_scope_globs() {
        for (raw, want) in [
            ("src\\a.rs", "src/a.rs"),
            ("./src/a.rs", "src/a.rs"),
            ("././src//x///y.rs", "src/x/y.rs"),
            ("./Cargo.toml", "./Cargo.toml"),
            (".//Cargo.toml", "./Cargo.toml"),
            ("api:./src/x.ts", "api:src/x.ts"),
            ("src/**", "src/**"),
        ] {
            assert_eq!(normalize_glob(raw), want, "{raw}");
            assert_eq!(normalize_glob(want), want, "idempotent on {want}");
        }
        let mut p = plan(vec![task(
            "a",
            &["src\\a.rs", "./src/a.rs", "docs//x.md"],
            &[],
        )]);
        assert_idempotent(&mut p);
        assert_eq!(p.tasks[0].write_scope, vec!["src/a.rs", "docs/x.md"]);
    }

    #[test]
    fn defaults_workflow_id() {
        let mut t = task("a", &["src/a.rs"], &[]);
        t.workflow_id = String::new();
        let mut p = plan(vec![t]);
        let fixes = assert_idempotent(&mut p);
        assert_eq!(p.tasks[0].workflow_id, DEFAULT_WORKFLOW);
        assert_eq!(fixes[0].what, "set workflowId to default");
    }

    #[test]
    fn lenient_parse_accepts_empty_workflow_id_and_repair_defaults_it() {
        let text = r#"{"tasks":[{"key":"a","title":"A","acceptance":"ok","writeScope":["src/a.rs"],
            "dependsOnKeys":[],"workflowId":""}]}"#;
        assert!(crate::plan::parse_plan_file(text).is_err());
        let mut p = crate::plan::parse_plan_file_lenient(text).unwrap();
        let fixes = assert_idempotent(&mut p);
        assert_eq!(p.tasks[0].workflow_id, DEFAULT_WORKFLOW);
        assert_eq!(fixes[0].what, "set workflowId to default");
    }

    #[test]
    fn orders_scope_conflicts_in_plan_order() {
        let mut p = plan(vec![
            task("a", &["src/**"], &[]),
            task("b", &["src/b.rs"], &[]),
            task("c", &["src/b.rs"], &[]),
        ]);
        let fixes = assert_idempotent(&mut p);
        // b -> a, then c -> a; b/c are still unordered, so c -> b.
        assert_eq!(p.tasks[1].depends_on_keys, vec!["a"]);
        assert_eq!(p.tasks[2].depends_on_keys, vec!["a", "b"]);
        assert_eq!(fixes.len(), 3);
        let report = check_plan(&p.tasks, false);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        assert_eq!(
            report.waves,
            Some(vec![vec!["a".into()], vec!["b".into()], vec!["c".into()]])
        );
    }

    #[test]
    fn allowed_overlaps_stay_unordered() {
        let overlapping = || {
            plan(vec![
                task("a", &["src/x.rs"], &[]),
                task("b", &["src/**"], &[]),
            ])
        };
        let mut ordered = overlapping();
        repair(&mut ordered, false);
        assert_eq!(ordered.tasks[1].depends_on_keys, ["a"]);
        let mut free = overlapping();
        assert_eq!(repair_with(&mut free, false, true), Vec::new());
        assert!(free.tasks.iter().all(|t| t.depends_on_keys.is_empty()));
        assert!(check_plan(&free.tasks, false).ok);
    }

    #[test]
    fn conflict_already_ordered_by_an_added_edge_is_skipped() {
        // a/b and a/c conflict (b/c are ordered); once b -> a is added, c -> b -> a covers a/c.
        let mut p = plan(vec![
            task("a", &["src/x.rs"], &[]),
            task("b", &["src/x.rs"], &[]),
            task("c", &["src/x.rs"], &["b"]),
        ]);
        assert_idempotent(&mut p);
        assert_eq!(p.tasks[1].depends_on_keys, vec!["a"]);
        assert_eq!(p.tasks[2].depends_on_keys, vec!["b"]);
    }

    #[test]
    fn never_adds_an_edge_that_closes_a_cycle() {
        let mut p = plan(vec![
            task("a", &["src/x.rs"], &["b"]),
            task("b", &["src/x.rs"], &[]),
        ]);
        // a already waits on b: no conflict reported, nothing added.
        assert_eq!(repair(&mut p, false), Vec::new());
        assert!(!reaches(&p.tasks, 1, 0));
        assert!(!has_cycle(&p, false));
    }

    #[test]
    fn respects_the_dependency_cap() {
        let mut tasks: Vec<PlannedTask> = (0..MAX_DEPS)
            .map(|i| task(&format!("d{i}"), &[&format!("lib/{i}.rs")], &[]))
            .collect();
        let deps: Vec<String> = (0..MAX_DEPS).map(|i| format!("d{i}")).collect();
        let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
        tasks.insert(0, task("first", &["src/x.rs"], &[]));
        tasks.push(task("full", &["src/x.rs"], &deps));
        let mut p = plan(tasks);
        assert_eq!(repair(&mut p, false), Vec::new());
        assert_eq!(p.tasks.last().unwrap().depends_on_keys.len(), MAX_DEPS);
    }

    #[test]
    fn folds_a_tests_only_task_into_its_dependency() {
        let mut core = task("core", &["src/core.rs"], &[]);
        core.criteria = Some(vec![Criterion {
            id: "c1".into(),
            text: "works".into(),
            test: Some("cargo test".into()),
            manual: None,
        }]);
        let mut tests = task("core-tests", &["tests/core.rs"], &["core"]);
        tests.criteria = core.criteria.clone();
        tests.acceptance = "tests pass".into();
        let mut p = plan(vec![
            core,
            tests,
            task("other", &["src/other.rs"], &["core-tests"]),
        ]);
        // `other` depends on the tests task, so it is kept until that edge is gone.
        assert_eq!(repair(&mut p.clone(), false), Vec::new());
        p.tasks[2].depends_on_keys.clear();
        p.decisions = Some(vec![PlanDecision {
            id: "D1".into(),
            question: "?".into(),
            options: vec!["a".into(), "b".into()],
            default: None,
            touches: vec![],
            reversible: None,
            blocks: vec!["core-tests".into()],
        }]);
        let fixes = assert_idempotent(&mut p);
        assert_eq!(keys(&p), vec!["core", "other"]);
        let core = &p.tasks[0];
        assert_eq!(core.write_scope, vec!["src/core.rs", "tests/core.rs"]);
        let ids: Vec<&str> = core
            .criteria
            .iter()
            .flatten()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, vec!["c1", "core-tests-c1"]);
        assert_eq!(core.acceptance, "it works tests pass");
        assert_eq!(p.decisions.as_ref().unwrap()[0].blocks, vec!["core"]);
        assert_eq!(
            fixes,
            vec![Fix {
                key: Some("core".into()),
                what: "folded tests-only task core-tests into core (STANDALONE_TESTS_STEP)".into()
            }]
        );
        assert!(check_plan(&p.tasks, false).ok);
    }

    #[test]
    fn fold_case_reaches_the_conflict_check() {
        let mut p = plan(vec![
            task("a", &["SRC/a.rs"], &[]),
            task("b", &["src/a.rs"], &[]),
        ]);
        assert_eq!(repair(&mut p.clone(), false), Vec::new());
        assert_eq!(repair(&mut p, true).len(), 1);
        assert_eq!(p.tasks[1].depends_on_keys, vec!["a"]);
    }

    const KEYS: &[&str] = &["a", "A", " a ", "b_c", "B C", "task", "a-2", "Δx", "", "c"];
    const SCOPES: &[&str] = &[
        "src/a.rs",
        "src\\a.rs",
        "./src/a.rs",
        ".//src//b.rs",
        "src/**",
        " src/c.rs",
        "./Cargo.toml",
        "docs/",
        "lib/x.rs",
    ];
    const WORKFLOWS: &[&str] = &["", " default ", "implement"];

    fn noisy_task() -> impl Strategy<Value = PlannedTask> {
        (
            prop::sample::select(KEYS),
            prop::collection::vec(prop::sample::select(SCOPES), 0..3),
            prop::collection::vec(prop::sample::select(KEYS), 0..4),
            prop::sample::select(WORKFLOWS),
        )
            .prop_map(|(key, scope, deps, wf)| {
                let mut t = task(key, &scope, &deps);
                t.workflow_id = wf.to_owned();
                t
            })
    }

    /// Clean keys `t0..tn`, each depending on random earlier tasks (acyclic), random scopes.
    fn clean_plan() -> impl Strategy<Value = PlanFile> {
        prop::collection::vec(
            (
                prop::collection::vec(prop::sample::select(SCOPES), 1..3),
                prop::collection::vec(any::<prop::sample::Index>(), 0..3),
            ),
            1..10,
        )
        .prop_map(|raw| {
            let tasks = raw
                .iter()
                .enumerate()
                .map(|(i, (scope, deps))| {
                    let scope: Vec<String> =
                        scope.iter().map(|s| normalize_glob(s.trim())).collect();
                    let scope: Vec<&str> = scope.iter().map(String::as_str).collect();
                    let mut deps: Vec<String> = if i == 0 {
                        Vec::new()
                    } else {
                        deps.iter().map(|d| format!("t{}", d.index(i))).collect()
                    };
                    deps.dedup();
                    let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
                    task(&format!("t{i}"), &scope, &deps)
                })
                .collect();
            plan(tasks)
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig { failure_persistence: None, cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn repair_is_idempotent(tasks in prop::collection::vec(noisy_task(), 1..8), fold in any::<bool>()) {
            let mut p = plan(tasks);
            repair(&mut p, fold);
            let once = p.clone();
            prop_assert_eq!(repair(&mut p, fold), Vec::new());
            prop_assert_eq!(&p, &once);
            let unique: BTreeSet<&str> = keys(&p).into_iter().collect();
            prop_assert_eq!(unique.len(), p.tasks.len());
        }

        #[test]
        fn repair_never_introduces_a_cycle(p in clean_plan(), fold in any::<bool>()) {
            let mut p = p;
            prop_assume!(!has_cycle(&p, fold));
            repair(&mut p, fold);
            prop_assert!(!has_cycle(&p, fold));
            let report = check_plan(&p.tasks, fold);
            prop_assert!(report.ok, "{:?}", report.problems);
            prop_assert!(
                report.problems.iter().all(|x| x.code != ProblemCode::ScopeConflict),
                "{:?}", report.problems
            );
        }
    }

    #[test]
    fn repair_coerces_empty_interfaces_needs_array_to_object() {
        let mut p = plan(vec![task("a", &["src/a.rs"], &[])]);
        p.tasks[0].extra.insert(
            "interfaces".into(),
            serde_json::json!({"consumes": [], "produces": [], "needs": []}),
        );
        let fixes = repair(&mut p, false);
        assert!(fixes.iter().any(|f| f.what.contains("interfaces.needs")));
        assert_eq!(
            p.tasks[0].extra["interfaces"]["needs"],
            serde_json::json!({})
        );
        assert!(crate::plan::parse_plan_file(&serde_json::to_string(&p).unwrap()).is_ok());
    }
}

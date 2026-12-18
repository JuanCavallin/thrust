//! PageRank by power iteration. Dangling nodes (no out-edges) spread their mass like the
//! teleport, by the personalization vector, so the scores keep summing to 1.

pub(super) fn pagerank(
    n: usize,
    edges: &[(usize, usize)],
    personalize: Option<&[f64]>,
    damping: f64,
    iters: u32,
) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let d = if damping.is_finite() {
        damping.clamp(0.0, 1.0)
    } else {
        0.85
    };
    let p = teleport(n, personalize);
    let mut out_deg = vec![0usize; n];
    let edges: Vec<(usize, usize)> = edges
        .iter()
        .copied()
        .filter(|&(u, v)| u < n && v < n && u != v)
        .collect();
    for &(u, _) in &edges {
        out_deg[u] += 1;
    }
    let mut r = p.clone();
    let mut next = vec![0.0; n];
    for _ in 0..iters {
        let dangling: f64 = (0..n).filter(|&u| out_deg[u] == 0).map(|u| r[u]).sum();
        for (x, pv) in next.iter_mut().zip(&p) {
            *x = ((1.0 - d) + d * dangling) * pv;
        }
        for &(u, v) in &edges {
            next[v] += d * r[u] / out_deg[u] as f64;
        }
        std::mem::swap(&mut r, &mut next);
    }
    // Renormalize away floating-point drift.
    let sum: f64 = r.iter().sum();
    if sum > 0.0 && sum.is_finite() {
        for x in &mut r {
            *x /= sum;
        }
    }
    r
}

/// The personalization vector normalized to sum 1, or uniform when it is missing, the wrong
/// length, negative, not finite or all zero.
fn teleport(n: usize, personalize: Option<&[f64]>) -> Vec<f64> {
    let uniform = || vec![1.0 / n as f64; n];
    let Some(p) = personalize else {
        return uniform();
    };
    if p.len() != n || p.iter().any(|x| !x.is_finite() || *x < 0.0) {
        return uniform();
    }
    let sum: f64 = p.iter().sum();
    if sum <= 0.0 || !sum.is_finite() {
        return uniform();
    }
    p.iter().map(|x| x / sum).collect()
}

/// Damping of the personalized rank from a write scope: low, so the mass stays near the seeds.
pub const PPR_DAMPING: f64 = 0.6;
/// Weight of a co-change edge relative to an import edge (1.0).
pub const COCHANGE_WEIGHT: f64 = 0.3;
/// Iterations of the personalized rank.
pub const PPR_ITERS: u32 = 40;

/// Personalized PageRank on an undirected, weighted graph: each edge `(u, v, w)` carries mass
/// both ways in proportion to `w` over the node's total weight. The teleport goes to `seeds`,
/// each weighted `1/sqrt(degree)` (degree at least 1), so a hub in the scope does not drown the
/// rest. A node with no edges sends its mass back to the seeds. Uniform teleport without seeds.
/// Deterministic: the same graph gives the same scores.
pub fn ppr(
    n: usize,
    edges: &[(usize, usize, f64)],
    seeds: &[usize],
    damping: f64,
    iters: u32,
) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    let d = if damping.is_finite() {
        damping.clamp(0.0, 1.0)
    } else {
        PPR_DAMPING
    };
    let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for &(u, v, w) in edges {
        if u < n && v < n && u != v && w.is_finite() && w > 0.0 {
            adj[u].push((v, w));
            adj[v].push((u, w));
        }
    }
    let total: Vec<f64> = adj.iter().map(|a| a.iter().map(|(_, w)| w).sum()).collect();
    let mut p = vec![0.0; n];
    for &s in seeds.iter().filter(|&&s| s < n) {
        p[s] = 1.0 / (adj[s].len().max(1) as f64).sqrt();
    }
    let p = teleport(n, Some(&p));
    let mut r = p.clone();
    let mut next = vec![0.0; n];
    for _ in 0..iters {
        let dangling: f64 = (0..n).filter(|&u| total[u] == 0.0).map(|u| r[u]).sum();
        for (x, pv) in next.iter_mut().zip(&p) {
            *x = ((1.0 - d) + d * dangling) * pv;
        }
        for (u, a) in adj.iter().enumerate() {
            if total[u] == 0.0 {
                continue;
            }
            for &(v, w) in a {
                next[v] += d * r[u] * w / total[u];
            }
        }
        std::mem::swap(&mut r, &mut next);
    }
    let sum: f64 = r.iter().sum();
    if sum > 0.0 && sum.is_finite() {
        for x in &mut r {
            *x /= sum;
        }
    }
    r
}

/// Why a file is near the seeds: the edges it has to them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Near {
    /// Seed files this file imports.
    pub imports: Vec<String>,
    /// Seed files that import this file.
    pub imported_by: Vec<String>,
    /// Seed files it changed together with, and how often (the most).
    pub cochange: u32,
}

/// One ranked file outside the seeds.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranked {
    pub path: String,
    pub score: f64,
    pub near: Near,
}

/// Files of `map` ranked by personalized rank from `seeds` (paths in the map), over import
/// edges (weight 1) and co-change pairs (weight [`COCHANGE_WEIGHT`]). The seeds and files with
/// no score are left out; best first, ties by path.
pub fn ppr_from(map: &super::ArchMap, seeds: &[&str]) -> Vec<Ranked> {
    use std::collections::{BTreeMap, BTreeSet};
    let index: BTreeMap<&str, usize> = map
        .files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.path.as_str(), i))
        .collect();
    let mut weights: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    let mut add = |a: usize, b: usize, w: f64| {
        if a != b {
            let k = (a.min(b), a.max(b));
            let e = weights.entry(k).or_insert(0.0);
            *e = e.max(w);
        }
    };
    for (u, f) in map.files.iter().enumerate() {
        for imp in &f.imports {
            if let Some(&v) = index.get(imp.as_str()) {
                add(u, v, 1.0);
            }
        }
    }
    for c in &map.coupling {
        if let (Some(&a), Some(&b)) = (index.get(c.a.as_str()), index.get(c.b.as_str())) {
            add(a, b, COCHANGE_WEIGHT);
        }
    }
    let edges: Vec<(usize, usize, f64)> = weights.iter().map(|(&(a, b), &w)| (a, b, w)).collect();
    let seed_set: BTreeSet<&str> = seeds.iter().copied().collect();
    let seed_ix: Vec<usize> = seeds.iter().filter_map(|s| index.get(s).copied()).collect();
    if seed_ix.is_empty() {
        return Vec::new();
    }
    let scores = ppr(map.files.len(), &edges, &seed_ix, PPR_DAMPING, PPR_ITERS);
    let mut out: Vec<Ranked> = map
        .files
        .iter()
        .zip(&scores)
        .filter(|(f, s)| !seed_set.contains(f.path.as_str()) && **s > 1e-9)
        .map(|(f, s)| Ranked {
            path: f.path.clone(),
            score: *s,
            near: near(map, &f.path, &seed_set),
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.path.cmp(&b.path)));
    out
}

fn near(map: &super::ArchMap, path: &str, seeds: &std::collections::BTreeSet<&str>) -> Near {
    let mut n = Near::default();
    if let Some(f) = map.files.iter().find(|f| f.path == path) {
        n.imports = f
            .imports
            .iter()
            .filter(|i| seeds.contains(i.as_str()))
            .cloned()
            .collect();
    }
    n.imported_by = map
        .files
        .iter()
        .filter(|f| seeds.contains(f.path.as_str()) && f.imports.iter().any(|i| i == path))
        .map(|f| f.path.clone())
        .collect();
    n.cochange = map
        .coupling
        .iter()
        .filter(|c| {
            (c.a == path && seeds.contains(c.b.as_str()))
                || (c.b == path && seeds.contains(c.a.as_str()))
        })
        .map(|c| c.shared)
        .max()
        .unwrap_or(0);
    n
}

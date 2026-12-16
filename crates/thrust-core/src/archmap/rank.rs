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

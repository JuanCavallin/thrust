//! Personalized rank from a write scope over import and co-change edges.

use thrust_core::archmap::rank::{COCHANGE_WEIGHT, PPR_DAMPING, ppr, ppr_from};
use thrust_core::archmap::{ArchMap, FileFacts, Lang, build};
use thrust_core::coupling::{ChurnStats, Coupling};

fn file(path: &str, imports: &[&str]) -> FileFacts {
    FileFacts {
        path: path.into(),
        lang: Lang::Rust,
        imports: imports.iter().map(|s| (*s).to_owned()).collect(),
        exports: vec![format!("fn_{}", path.len())],
        is_test: false,
        loc: 10,
        complexity: 1,
    }
}

/// `src/a.rs` is the scope: it imports `b`, `c` imports it, `d` changes with it, `b` imports
/// `h`; `e` and `f` only know each other.
fn fixture() -> ArchMap {
    let files = vec![
        file("src/a.rs", &["src/b.rs"]),
        file("src/b.rs", &["src/h.rs"]),
        file("src/c.rs", &["src/a.rs"]),
        file("src/d.rs", &[]),
        file("src/e.rs", &["src/f.rs"]),
        file("src/f.rs", &[]),
        file("src/h.rs", &[]),
    ];
    let churn = ChurnStats {
        pairs: vec![Coupling {
            a: "src/a.rs".into(),
            b: "src/d.rs".into(),
            shared: 4,
            degree: 80,
        }],
        ..Default::default()
    };
    build(files, Vec::new(), &churn)
}

/// C1: deterministic top-N; direct importers and co-changed files above unrelated files.
#[test]
fn scope_rank_puts_neighbours_first_and_is_deterministic() {
    let map = fixture();
    let got = ppr_from(&map, &["src/a.rs"]);
    let paths: Vec<&str> = got.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(&paths[..2], ["src/b.rs", "src/c.rs"], "{got:?}");
    assert!(!paths.contains(&"src/a.rs"), "the seed is not listed");
    assert!(!paths.contains(&"src/e.rs") && !paths.contains(&"src/f.rs"));
    let pos = |p: &str| paths.iter().position(|x| *x == p).unwrap();
    assert!(
        pos("src/d.rs") > pos("src/c.rs"),
        "co-change weighs less than an import"
    );
    assert_eq!(ppr_from(&map, &["src/a.rs"]), got, "deterministic");
    let b = &got[0].near;
    assert_eq!(b.imported_by, ["src/a.rs"]);
    let c = &got[1].near;
    assert_eq!(c.imports, ["src/a.rs"]);
    let d = got.iter().find(|r| r.path == "src/d.rs").unwrap();
    assert_eq!(d.near.cochange, 4);
    assert!(ppr_from(&map, &["nope.rs"]).is_empty());
}

#[test]
fn ppr_is_undirected_weighted_and_sums_to_one() {
    // 0 - 1 (import), 0 - 2 (co-change): 1 gets more than 2, both reach 0's mass both ways.
    let r = ppr(
        4,
        &[(1, 0, 1.0), (0, 2, COCHANGE_WEIGHT)],
        &[0],
        PPR_DAMPING,
        40,
    );
    assert!((r.iter().sum::<f64>() - 1.0).abs() < 1e-9);
    assert!(r[1] > r[2] && r[2] > 0.0, "{r:?}");
    assert!(r[3] < 1e-12, "unconnected node gets nothing: {r:?}");
    assert!(ppr(0, &[], &[], PPR_DAMPING, 10).is_empty());
}

#[test]
fn a_hub_seed_is_damped_by_its_degree() {
    // Seeds 0 (four neighbours) and 5 (one): 5's neighbour gets more than any of 0's.
    let edges = [
        (0, 1, 1.0),
        (0, 2, 1.0),
        (0, 3, 1.0),
        (0, 4, 1.0),
        (5, 6, 1.0),
    ];
    let r = ppr(7, &edges, &[0, 5], PPR_DAMPING, 40);
    assert!(r[6] > r[1], "{r:?}");
}

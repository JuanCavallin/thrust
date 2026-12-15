//! Property: overlap is conservative. If any path matches both globs, `overlaps` says so.
//! A false "disjoint" would let two agents edit one file; a false "overlap" only costs
//! parallelism.

mod scope {
    use proptest::prelude::*;
    use thrust_core::scope::{RepoPath, Scope, overlaps, to_repo_path};

    // `A` is a mixed-case token, so `fold = true` changes what matches.
    const TOKENS: &[&str] = &["a", "b", "A", "*", "**", "?", "{a,b}"];
    const PATH_SEGMENTS: &[&str] = &["a", "b", "ab"];

    /// One segment: one to three tokens, so `a*`, `**b`, `?{a,b}` and plain `**` all occur.
    fn segment() -> impl Strategy<Value = String> {
        prop::collection::vec(prop::sample::select(TOKENS), 1..=3).prop_map(|t| t.concat())
    }

    fn glob() -> impl Strategy<Value = String> {
        prop::collection::vec(segment(), 1..=4).prop_map(|s| s.join("/"))
    }

    /// Every path of one to four segments over `{a, b, ab}` (120 paths).
    fn all_paths() -> Vec<RepoPath> {
        let mut out: Vec<Vec<&str>> = vec![vec![]];
        let mut paths = Vec::new();
        for _ in 0..4 {
            out = out
                .iter()
                .flat_map(|p| {
                    PATH_SEGMENTS.iter().map(move |s| {
                        let mut q = p.clone();
                        q.push(s);
                        q
                    })
                })
                .collect();
            paths.extend(out.iter().map(|p| to_repo_path(&p.join("/")).unwrap()));
        }
        paths
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        #[test]
        fn overlap_is_conservative(a in glob(), b in glob(), fold in any::<bool>()) {
            let sa = Scope::parse(&[a.as_str()], fold).unwrap();
            let sb = Scope::parse(&[b.as_str()], fold).unwrap();
            if let Some(p) = all_paths().into_iter().find(|p| sa.matches(p) && sb.matches(p)) {
                prop_assert!(
                    overlaps(&sa, &sb),
                    "{a:?} and {b:?} both match {:?} but overlaps() is false",
                    p.as_str()
                );
            }
        }

        #[test]
        fn overlap_is_symmetric(a in glob(), b in glob()) {
            let sa = Scope::parse(&[a.as_str()], false).unwrap();
            let sb = Scope::parse(&[b.as_str()], false).unwrap();
            prop_assert_eq!(overlaps(&sa, &sb), overlaps(&sb, &sa));
        }
    }
}

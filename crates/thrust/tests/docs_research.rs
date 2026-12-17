use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Whether `text` names an arXiv id (`NNNN.NNNNN` or `NNNN.NNNN`) or an http(s) URL.
fn has_source(text: &str) -> bool {
    if text.contains("https://") || text.contains("http://") {
        return true;
    }
    text.split("arXiv ").skip(1).any(|rest| {
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let id = id.trim_end_matches('.');
        matches!(id.split_once('.'), Some((a, b))
            if a.len() == 4 && (4..=5).contains(&b.len()) && b.chars().all(|c| c.is_ascii_digit()))
    })
}

/// Relative markdown link targets (`](target)`), without anchors; URLs and anchors skipped.
fn relative_links(doc: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in doc.split("](").skip(1) {
        let Some(end) = part.find(')') else { continue };
        let target = &part[..end];
        if target.starts_with("http://")
            || target.starts_with("https://")
            || target.starts_with('#')
        {
            continue;
        }
        out.push(target.split('#').next().unwrap_or(target).to_string());
    }
    out
}

#[test]
fn entries_cited_and_links_resolve() {
    let dir = root().join("docs/research");
    let doc = std::fs::read_to_string(dir.join("task-creation.md")).expect("doc exists");

    let start = doc.find("\n## Rules\n").expect("a Rules section");
    let rest = &doc[start + 1..];
    let end = rest[3..].find("\n## ").map_or(rest.len(), |i| i + 3);
    let entries: Vec<&str> = rest[..end].split("\n### ").skip(1).collect();
    assert!(entries.len() >= 5, "at least five rule entries");
    for e in &entries {
        let title = e.lines().next().unwrap_or("");
        let line = |key: &str| {
            e.find(&format!("\n- {key}:"))
                .map(|i| {
                    let s = &e[i + 1..];
                    s[..s[1..].find("\n- ").map_or(s.len(), |j| j + 1)].to_string()
                })
                .unwrap_or_else(|| panic!("entry {title:?} has {key}"))
        };
        let strength = line("Strength");
        let tag = strength["- Strength:".len()..].trim_start();
        assert!(
            ["strong", "weak", "unverified"]
                .iter()
                .any(|t| tag.starts_with(t)),
            "entry {title:?} has a strength tag, got {tag:?}"
        );
        assert!(
            has_source(&line("Literature")),
            "entry {title:?} names an arXiv id or URL"
        );
        assert!(line("Tasks").contains('`') || line("Tasks").contains("none"));
        line("Thrust data");
    }

    assert!(doc.contains("\n## Where the research points elsewhere\n"));
    assert!(
        doc.contains("machine-local"),
        "tide paths marked machine-local"
    );
    for required in [
        "../superpowers/specs/2026-12-15-planner-design.md",
        "../measurement.md",
        "../BENCHMARKS.md",
        "../../tools/bench/README.md",
    ] {
        assert!(
            doc.contains(&format!("]({required})")),
            "doc links {required}"
        );
    }
    let links = relative_links(&doc);
    assert!(!links.is_empty());
    for l in links {
        assert!(Path::new(&dir).join(&l).exists(), "linked path {l} exists");
    }
}

#[test]
fn source_detection() {
    assert!(has_source("Kim et al., arXiv 2512.08296: x"));
    assert!(has_source("see https://example.org"));
    assert!(!has_source("arXiv soon, n=13"));
    assert!(!has_source("arXiv 12.3"));
}

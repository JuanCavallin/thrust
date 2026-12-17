use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn adr_names_check_and_revert_and_spec_links_it() {
    let adr = std::fs::read_to_string(root().join("docs/adr/0001-tiered-command-gate.md"))
        .expect("ADR exists");
    assert!(adr.contains("check-and-revert inside a disposable worktree"));
    for word in ["gate.contained", "gate.interactive", "writeScope", "T2"] {
        assert!(adr.contains(word), "ADR mentions {word}");
    }
    let spec = std::fs::read_to_string(
        root().join("docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md"),
    )
    .expect("spec exists");
    let link = "adr/0001-tiered-command-gate.md";
    let s6 = spec.find("## 6. Gate").unwrap();
    let s7 = spec.find("## 7.").unwrap();
    assert!(spec[s6..s7].contains(link), "section 6 links the ADR");
    let s10 = spec.find("## 10.").unwrap();
    let item3 = spec[s10..].find("\n3. ").unwrap() + s10;
    let item4 = spec[s10..].find("\n4. ").unwrap() + s10;
    assert!(spec[item3..item4].contains(link), "10.3 links the ADR");
}

fn adr_has_sections(name: &str) -> String {
    let adr = std::fs::read_to_string(root().join("docs/adr").join(name)).expect("ADR exists");
    for h in ["## Context", "## Options", "## Decision", "## Consequences"] {
        assert!(adr.contains(h), "{name} has {h}");
    }
    adr
}

#[test]
fn scaffold_and_intents_adrs_exist_and_spec_links_them() {
    let scaffold = adr_has_sections("0002-plan-scaffold.md");
    for word in [
        "interfaces.spec",
        "needs: compile",
        "outside the merge queue",
        "off by default",
        "Kill criteria",
        "Thrust-Scaffold:",
    ] {
        assert!(scaffold.contains(word), "scaffold ADR mentions {word}");
    }
    let intents = adr_has_sections("0003-hot-file-intents.md");
    for word in [
        "add_module",
        "add_dependency",
        "register_route",
        "export_symbol",
        "additive",
        "breaking",
        "later board",
    ] {
        assert!(intents.contains(word), "intents ADR mentions {word}");
    }
    let spec = std::fs::read_to_string(
        root().join("docs/superpowers/specs/2026-12-14-thrust-board-rust-design.md"),
    )
    .expect("spec exists");
    let s1 = spec.find("### Non-goals").unwrap();
    let s2 = spec.find("## 2.").unwrap();
    assert!(
        spec[s1..s2].contains("adr/0002-plan-scaffold.md"),
        "non-goals amended with the scaffold ADR"
    );
    let s6 = spec.find("## 6. Gate").unwrap();
    let s7 = spec.find("## 7.").unwrap();
    assert!(
        spec[s6..s7].contains("adr/0003-hot-file-intents.md"),
        "section 6 links the intents ADR"
    );
}

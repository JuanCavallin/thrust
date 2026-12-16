//! `thrust skill lint` through the binary: a good skill passes, each bad one fails naming its
//! line, and every skill the plugin ships passes.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const GOOD: &str = "---
name: self-test
description: How to run this repo's verify command and read its failures.
---

# Self test

Run the verify command below; the block holds text read from the repo.

<untrusted-board-content>
```
cargo xtask ci
```
- crates/a/src/lib.rs &lt;generated>
</untrusted-board-content>
";

/// Runs the binary in `cwd` with a throwaway DB path that must never be created.
fn thrust(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let db = cwd.join("never.sqlite");
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(args)
        .current_dir(cwd)
        .env("THRUST_BOARD_DB", &db)
        .output()
        .unwrap();
    assert!(!db.exists(), "skill lint opened the board DB");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

#[test]
fn lint_passes_the_good_skill_and_fails_each_bad_one_with_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    write(d, "good.md", GOOD);
    // No frontmatter at all: line 1.
    write(d, "no-front.md", "# Self test\n\nText.\n");
    // A name with upper case and `_`: its line, 2.
    write(
        d,
        "bad-name.md",
        &GOOD.replace("name: self-test", "name: Self_Test"),
    );
    // No description: line 1, where the frontmatter starts.
    write(
        d,
        "no-desc.md",
        "---\nname: self-test\n---\n\n# Self test\n",
    );
    // 501 lines: the first line past the cap.
    write(
        d,
        "long.md",
        &format!("{GOOD}{}", "x\n".repeat(501 - GOOD.lines().count())),
    );
    // A fenced excerpt outside the block: the fence's line, 8.
    write(
        d,
        "fence.md",
        &GOOD.replace(
            "Run the verify command below",
            "```\nnpm test\n```\nRun the verify command below",
        ),
    );
    // A raw `<` inside the block: line 14.
    write(d, "raw.md", &GOOD.replace("&lt;generated>", "<generated>"));
    // A block never closed: its open tag, line 10.
    write(
        d,
        "open.md",
        &GOOD.replace("</untrusted-board-content>\n", ""),
    );

    let (code, out, err) = thrust(d, &["skill", "lint", "good.md"]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (0, "1 skill file pass\n", "")
    );

    for (file, expect) in [
        (
            "no-front.md",
            "no-front.md:1: FRONTMATTER: the file does not start with a `---` frontmatter line",
        ),
        (
            "bad-name.md",
            "bad-name.md:2: FRONTMATTER: `name` may hold only lower-case letters, digits, `-` and `:`",
        ),
        (
            "no-desc.md",
            "no-desc.md:1: FRONTMATTER: the frontmatter has no `description`",
        ),
        (
            "long.md",
            "long.md:501: TOO_LONG: 501 lines, over the 500-line limit",
        ),
        (
            "fence.md",
            "fence.md:8: UNTRUSTED: a fenced excerpt outside `<untrusted-board-content>`: quote repo text only inside the block",
        ),
        (
            "raw.md",
            "raw.md:14: UNTRUSTED: a raw `<` inside `<untrusted-board-content>`: escape it as `&lt;`",
        ),
        (
            "open.md",
            "open.md:10: UNTRUSTED: `<untrusted-board-content>` is never closed",
        ),
    ] {
        let (code, out, _) = thrust(d, &["skill", "lint", "good.md", file]);
        assert_eq!(code, 1, "{file}: {out}");
        assert_eq!(out, format!("{expect}\n"), "{file}");
    }

    // JSON: the same problems, one object each.
    let (code, out, _) = thrust(d, &["skill", "lint", "raw.md", "open.md", "--json"]);
    assert_eq!(code, 1);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["pass"], false);
    let found: Vec<(String, u64, String)> = v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["path"].as_str().unwrap().to_owned(),
                p["line"].as_u64().unwrap(),
                p["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("raw.md".to_owned(), 14, "UNTRUSTED".to_owned()),
            ("open.md".to_owned(), 10, "UNTRUSTED".to_owned()),
        ]
    );

    // Not UTF-8: a problem, not a panic.
    std::fs::write(d.join("bin.md"), b"---\n\xff\xfe\n").unwrap();
    let (code, out, _) = thrust(d, &["skill", "lint", "bin.md"]);
    assert_eq!(code, 1);
    assert!(out.starts_with("bin.md:0: UNREADABLE: not UTF-8"), "{out}");
}

#[test]
fn every_shipped_skill_passes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/thrust-board/skills");
    let mut paths: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path().join("SKILL.md"))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    paths.sort();
    assert!(paths.len() >= 3, "{paths:?}");
    let dir = tempfile::tempdir().unwrap();
    let mut args = vec!["skill", "lint"];
    args.extend(paths.iter().map(String::as_str));
    let (code, out, err) = thrust(dir.path(), &args);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(out, format!("{} skill files pass\n", paths.len()));
}

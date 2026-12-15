//! Locates (building on first use) the fake `claude` in `crates/thrust/tests/fake-claude`. Include
//! with `#[path = "common/fake_claude.rs"] mod fake_claude;`.
//!
//! Cargo cannot give one package's tests another package's binary, and `cargo test` holds the
//! build-directory lock while tests run, so the fake builds into its own target directory
//! (`<target>/fake-claude`) with the same cargo; after the first build this is a no-op check.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub fn fake_claude() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let thrust = PathBuf::from(env!("CARGO_BIN_EXE_thrust"));
        // <target>/<profile>/thrust(.exe)
        let profile_dir = thrust.parent().expect("profile dir");
        let target = profile_dir
            .parent()
            .expect("target dir")
            .join("fake-claude");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let out = Command::new(env!("CARGO"))
            .args([
                "build",
                "--quiet",
                "--locked",
                "-p",
                "fake-claude",
                "--target-dir",
            ])
            .arg(&target)
            .current_dir(&workspace)
            .output()
            .expect("run cargo");
        assert!(
            out.status.success(),
            "building fake-claude failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        target
            .join("debug")
            .join(format!("fake-claude{}", std::env::consts::EXE_SUFFIX))
    })
}

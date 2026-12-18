//! A pinned machine for tests that route or admit work. `plan route`/`plan apply` cap workers at
//! the runner's memory admission and `thrust run` admits sessions by it, so a test that leaves
//! the machine alone passes or fails with whatever the host has free (dogfood finding 15). Debug
//! builds read `THRUST_TEST_MEM` and `THRUST_TEST_CPUS` in place of the real probes; a faked
//! machine also has no disk reading, so the free-disk hold never fires either.
//!
//! Include with `#[path = "common/machine.rs"] mod machine;`. `test_hygiene.rs` fails a test file
//! that routes or admits without pinning.
#![allow(dead_code)]

use std::process::Command;

pub const GIB: u64 = 1 << 30;

/// `THRUST_TEST_MEM` value for `available` free of `total` bytes.
pub fn mem(available: u64, total: u64) -> String {
    format!("{available},{total}")
}

/// A roomy machine: 64 GiB free of 64 GiB, 16 CPUs, no reserve override. The default of
/// four workers holds on any host.
pub fn pin_machine(cmd: &mut Command) -> &mut Command {
    cmd.env("THRUST_TEST_MEM", mem(64 * GIB, 64 * GIB))
        .env("THRUST_TEST_CPUS", "16")
        .env_remove("THRUST_RUN_RESERVE")
}

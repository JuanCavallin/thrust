# Contributing

Every commit must pass:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
```

Dependencies are limited to the list in section 3 of the design spec; a new crate needs a reason
in the PR description. Windows is first-class: no shell with user text, LF line endings.
Use conventional commit messages (release-please reads them).

The session card has one source, `docs/card.md`. After editing it run `cargo xtask cards`: it
rewrites every copy (the worker block of the board-worker skill and the card in the golden files
of `tests/golden/expected-rust/`); `cargo xtask cards --check` fails when one is stale, and
`cargo xtask ci` runs it. A new CLI command or flag is one entry in `crates/thrust/src/cli/registry.rs`
(see its header), which prints the usage and per-command help and sets the flags the parser accepts.

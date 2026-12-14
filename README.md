# tide-board

A lean Rust binary, `tide`, plus Claude Code plugins: a task board, a scope gate, a zero-token
board UI, a worktree merge queue and a headless runner. Work in progress.

Design: [docs/superpowers/specs/2026-12-14-tide-board-rust-design.md](docs/superpowers/specs/2026-12-14-tide-board-rust-design.md).
Plan: [docs/superpowers/plans/2026-12-14-tide-board-rust.md](docs/superpowers/plans/2026-12-14-tide-board-rust.md).

## Build

```sh
cargo build --release
./target/release/tide --version
```

## Plugins

The repo is its own Claude Code marketplace (`.claude-plugin/marketplace.json`):

- [`plugins/tide-board`](plugins/tide-board/README.md): skills, commands and hooks. Text only;
  every hook calls the `tide` binary through `hooks/run.sh`, and stays silent when the binary is
  missing or the wrong version.

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install tide-board@tide-board
```

`cargo xtask sync-skills` copies the plan-format block of `docs/plan-format.md` into the board
skill; `--check` (and `cargo test --workspace`) fails on drift.

License: MIT.

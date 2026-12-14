# tide-board

A lean Rust binary, `tide`, plus Claude Code plugins: a task board, a scope gate, a zero-token
board UI, a worktree merge queue and a headless runner. Work in progress.

Design: [docs/superpowers/specs/2026-12-14-tide-board-rust-design.md](docs/superpowers/specs/2026-12-14-tide-board-rust-design.md).
Plan: [docs/superpowers/plans/2026-12-14-tide-board-rust.md](docs/superpowers/plans/2026-12-14-tide-board-rust.md).

## Install

Each release publishes archives for Linux (musl), macOS and Windows on x86_64 and aarch64, a
`SHA256SUMS` file, and installers pinned to that release. The installers verify the archive's
SHA-256 against `SHA256SUMS` and install nothing on a mismatch.

```sh
# Linux / macOS: installs to ~/.local/bin
curl -fsSL -o install.sh https://github.com/JuanCavallin/thrust/releases/latest/download/install.sh
sh install.sh
```

```powershell
# Windows: installs to %LOCALAPPDATA%\tide\bin
Invoke-WebRequest https://github.com/JuanCavallin/thrust/releases/latest/download/install.ps1 -OutFile install.ps1
./install.ps1
```

Then run `tide doctor`. Coming from the Node plugin: [docs/migrating-from-node-plugin.md](docs/migrating-from-node-plugin.md).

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
- [`plugins/tide-board-ui`](plugins/tide-board-ui/README.md): a mod that draws `/board`, a
  board pane and a counts band from `tide board map --json`, with no tokens spent.

```sh
claude plugin marketplace add JuanCavallin/thrust
claude plugin install tide-board@tide-board
claude plugin install tide-board-ui@tide-board
```

`cargo xtask sync-skills` copies the plan-format block of `docs/plan-format.md` into the board
skill; `--check` (and `cargo test --workspace`) fails on drift.

License: MIT.

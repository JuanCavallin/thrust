# thrust-board

Rust workspace: crates `thrust-core`, `thrust-store`, `thrust-git`, and `thrust` (package `thrust-board`,
binary `thrust`). Spec and plan in `docs/superpowers/`.

Checks: `cargo xtask ci` (every commit). `cargo xtask ci --brief`, or `cargo xtask brief [-- test <args>]`,
prints only errors, failing tests and a count, with the full log under `target/xtask-brief/`;
hand that log to the read-only `triage` agent instead of reading it whole. It includes
`thrust structure check`, which holds changes to `.thrust/structure.json` (areas, file and comment limits).

## Rules

- Env prefix `THRUST_`, home `~/.thrust`, DB `THRUST_BOARD_DB` else `~/.thrust/board.sqlite`.
- Release binary under 6 MB, no runtime deps (lto fat, codegen-units 1, strip, panic abort).
- Dependencies only as listed in spec section 3; a new crate needs a reason in the PR.
- Windows is first-class: no shell with user text, Job Objects for process trees, LF endings,
  CI on windows/ubuntu/macos.
- Hooks never create the DB. `thrust hook <Event>` always exits 0 interactively. The headless gate
  denies on anything but an explicit allow.
- No network except `board push`/`board show` on a pushed board, the installer, and a push of landed
  commits to the one remote branch the user allowed at a terminal (never forced, never the default branch).
- Never read, store or proxy a CLI login. No billing API keys reach a spawned agent.
- Plugins contain no binaries and no minified or generated code.
- Untrusted text (titles, notes, claimant ids, message bodies) appears in human output only inside
  `<untrusted-board-content>`, with `<` escaped as `&lt;`.
- PreToolUse gate p95 <= 30 ms on the Windows CI runner (`cargo bench -p thrust --bench hook`).
- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --workspace`.

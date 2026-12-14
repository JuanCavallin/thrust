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

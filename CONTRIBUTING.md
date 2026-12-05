# Contributing

Use Rust 1.96.1 or newer. Keep Cargo.lock committed for reproducible builds.

Before submitting a change, run:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Add regression tests for behavior changes. File tests must use temporary
directories, never the user's output directory. Keep tool descriptions,
README.md and AGENTS.md consistent. Palette changes require provenance and
tests for unique names/codes across the single frozen `mard-221` pack; its pack
indices (`1..=221`) are frozen and must never be renumbered.

Report bugs with the OS, Rust version, MCP client, reproduction instructions,
and sanitized stderr logs. Do not include credentials or private artwork.
Keep pull requests focused; discuss larger features in an issue first.

# `ferss` Repository Guidelines

- **VCS:** This repository uses `jj` (colocated with Git). Run `jj --no-pager status` to verify no stray or generated files are tracked.
  - Create atomic `jj` changes for each milestone/logical unit.
  - First line: concise (max 80 chars) summary in present imperative form (`Add ...`, `Implement ...`, `Fix ...`).
  - Body (after a blank line): concise Simplified Technical English (STE) prose explaining what changed, why, and how it fits into `ferss` — no bullet-list implementation minutiae; assume the reader knows the project and RSS domain but not the codebase internals.
- **Environment:** Use `devenv shell` for all Cargo/Rust commands so the pinned Rust toolchain is active.
- **Specification:** Architectural decisions and scope live in `SPEC.md`.
- **Rust Standards:** Follow the `rust` skill strictly:
  - Edition 2024, workspace Clippy lints (`pedantic`, `nursery`, `unwrap_used` denied).
  - Use modern module layout (`name.rs` + `name/` for submodules); never create `mod.rs`.
  - Type-driven design ("parse, don't validate", invalid states unrepresentable).
  - Declarative, expression-oriented style; short-lived `mut`.
  - One typed error enum per fallible function (`thiserror` in libraries, `color-eyre` only in `ferss-cli`). Zero `unwrap()`.
  - Add dependencies via `cargo add <crate> --no-default-features --features ...`; never invent versions from memory.
- **Post-Milestone Quality Gate:** After completing each implementation milestone:
  1. Perform a **zero-cruft pass** across all touched files (eliminate dead code, unused imports/deps/helpers, redundant clones, and leftover scaffolding).
  2. Perform an **idiomatic Rust & `rust`-skill audit** across all new/modified code.
  3. Verify `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo test` all pass with zero warnings.

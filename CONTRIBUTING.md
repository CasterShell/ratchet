# Contributing to Ratchet

Thanks for your interest in contributing to Ratchet!

## Prerequisites

- Rust 1.82+ (`rustup` stable toolchain with `clippy`)
- `git` and `bash` (for end-to-end tests)

## Architecture Overview

Ratchet is a Cargo workspace with 7 crates (`#![forbid(unsafe_code)]` everywhere):

- `ratchet-core` — pure types, rule matching, artifact/freshness evaluation, message rendering
- `ratchet-shell` — shell command lexer & wrapper unwrapping
- `ratchet-syntax` — strict `checks.yaml` and inline ```` ```rule ```` / ```` ```scenario ```` parsers
- `ratchet-io` — git queries, plan discovery/caching, harness hook writers, local state
- `ratchet-hook` — low-latency tool-call hook handlers with strict exit discipline
- `ratchet-modeltest` — `ratchet test --models` sandbox runner and harness drivers
- `ratchet-cli` — CLI commands, `ratchet lint`, starter packs, toolchain detection

See [ARCHITECTURE.md](ARCHITECTURE.md), [docs/GUIDE.md](docs/GUIDE.md), and [docs/SKILL-FORMAT.md](docs/SKILL-FORMAT.md) for detailed design contracts.

## Local Checks

Before opening a pull request, run the full check suite:

```sh
cargo clippy --workspace --all-targets -- -D warnings
RUSTFLAGS="-D warnings" cargo test --workspace
cargo build --release
bash scripts/e2e.sh target/release/ratchet
```

## Guidelines

- Keep changes focused, deterministic (`BTreeMap`/`BTreeSet`), and warning-free.
- Preserve the hook hot-path budget (< 5 ms median) and fail-open guarantees on internal errors.
- Add unit or integration tests for new rules, lint diagnostics, harness adapters, or bug fixes.
- Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE); contributions are submitted under the same terms.

# Changelog

All notable changes to Ratchet are documented in this file.

## [Unreleased]

### Fixed
- Include required `--reason "..."` flag in all `ratchet demote` CLI hints and documentation examples.
- Update `ratchet ci init` generated GitHub Actions workflow to install Ratchet via `scripts/install.sh` (adding `$HOME/.local/bin` to `$GITHUB_PATH`) instead of an unpublished crates.io package.
- Align `ratchet lint --help` `--rules` description with actual `level: enforce` insertion behavior.
- Harden `scripts/install.sh` to resolve the latest release tag via HTTP redirect (avoiding GitHub API unauthenticated rate limits), support Linux ARM64 (`aarch64-unknown-linux-gnu`), handle `INT`/`TERM` traps cleanly, and point unsupported-platform fallback instructions to `cargo install --git`.
- Scope GitHub Actions workflow permissions to least privilege (`contents: read` by default; `contents: write` only on the release `publish` job), build Linux `x86_64` releases on `ubuntu-22.04` for broader glibc compatibility, and add Linux `aarch64` release artifacts.

### Added
- `SECURITY.md`, `CONTRIBUTING.md`, and `CHANGELOG.md`.

## [0.1.0] - 2026-11-28

### Added
- Initial release of Ratchet (`ratchet` single Rust binary):
  - `ratchet lint` static skill typechecker (`E001`–`E005`, `W101`–`W107`) with `--fix` and `--fix --rules`.
  - Deterministic tool-call enforcement hooks (~1.8 ms median) across 9 coding-agent harnesses (Claude Code, Antigravity, Codex CLI, Cursor, Gemini CLI, Amp, GitHub Copilot CLI, OpenCode, Windsurf).
  - One-command onboarding (`ratchet setup`), instant dry-run (`ratchet try`), LLM-assisted proposal verification (`ratchet propose --prompt | ... | --stdin`), starter packs (`ratchet add`), historical audit (`ratchet audit`), model benchmarking (`ratchet test --models`), Git pre-commit hooks (`ratchet git-hook`), and CI anti-weakening verification (`ratchet check --ci`).
  - Dual MIT / Apache-2.0 licensing, prebuilt release installer (`scripts/install.sh`), and comprehensive unit, integration, and end-to-end test suites.

# Changelog

All notable changes to Ratchet are documented in this file.

## [Unreleased]

## [0.1.1] - 2026-11-29

### Added
- `ratchet update` self-updater (`--check`, `--version <TAG>`, `--force`, `--json`): resolves the latest GitHub release, verifies SHA-256 in pure Rust (`sha2`), sanity-checks the new binary with `--version`, and atomically swaps it into place without needing to re-run `curl | sh`.
- `ratchet approve` one-shot human approval waivers (`ratchet approve [CMD] [--write <PATH>] [--rule <ID>] [--ttl 2m] [--uses 1] [--list | --clear]`): allow a single blocked command or file write once without weakening or disabling the rule. Backed by an exclusive lockfile (`overrides.lock`), multi-rule same-subject deduplication, `tool_use_id` sibling-handler coordination, clean session telemetry (`SessionEntry::Approved`), and an unconditional Bash hook guard preventing agents from self-approving (including in write-only repos).
- `level: ask` rule enforcement level (`shadow < warn < ask < enforce`): emits native interactive confirmation (`permissionDecision: "ask"` / `permission: "ask"`) on Claude Code and Cursor, and gracefully falls back to deny with a `ratchet approve` hint on binary allow/deny harnesses (Codex, Antigravity, Gemini CLI, Amp, Copilot CLI, OpenCode, Windsurf).
- Clear "How It Works" architecture diagram and level guide in `README.md`.

### Fixed
- Serialize all `overrides.json` read-modify-write mutations (`ratchet approve`, `wrong`, `off`, `on`, `promote`, and `PreToolUse` waiver consumption) under an exclusive lockfile so concurrent hook invocations cannot double-consume a single-use waiver or lose updates.
- Include `level: ask` findings in `ratchet check` warning counts and `suggested_demotions` dispute ratios.
- Include required `--reason "..."` flag in all `ratchet demote` CLI hints and documentation examples.
- Update `ratchet ci init` generated GitHub Actions workflow to install Ratchet via `scripts/install.sh` (adding `$HOME/.local/bin` to `$GITHUB_PATH`) instead of an unpublished crates.io package.
- Align `ratchet lint --help` `--rules` description with actual `level: enforce` insertion behavior.
- Harden `scripts/install.sh` to resolve the latest release tag via HTTP redirect (avoiding GitHub API unauthenticated rate limits), support Linux ARM64 (`aarch64-unknown-linux-gnu`), handle `INT`/`TERM` traps cleanly, and point unsupported-platform fallback instructions to `cargo install --git`.
- Scope GitHub Actions workflow permissions to least privilege (`contents: read` by default; `contents: write` only on the release `publish` job), build Linux `x86_64` releases on `ubuntu-22.04` for broader glibc compatibility, and add Linux `aarch64` release artifacts.
- `SECURITY.md`, `CONTRIBUTING.md`, and `CHANGELOG.md`.

## [0.1.0] - 2026-11-28

### Added
- Initial release of Ratchet (`ratchet` single Rust binary):
  - `ratchet lint` static skill typechecker (`E001`–`E005`, `W101`–`W107`) with `--fix` and `--fix --rules`.
  - Deterministic tool-call enforcement hooks (~1.8 ms median) across 9 coding-agent harnesses (Claude Code, Antigravity, Codex CLI, Cursor, Gemini CLI, Amp, GitHub Copilot CLI, OpenCode, Windsurf).
  - One-command onboarding (`ratchet setup`), instant dry-run (`ratchet try`), LLM-assisted proposal verification (`ratchet propose --prompt | ... | --stdin`), starter packs (`ratchet add`), historical audit (`ratchet audit`), model benchmarking (`ratchet test --models`), Git pre-commit hooks (`ratchet git-hook`), and CI anti-weakening verification (`ratchet check --ci`).
  - MIT license, prebuilt release installer (`scripts/install.sh`), and comprehensive unit, integration, and end-to-end test suites.

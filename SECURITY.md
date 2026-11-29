# Security Policy

## Scope

Ratchet executes as a local CLI and tool-call hook binary invoked by coding agents (Claude Code, Antigravity, Codex CLI, Cursor, Gemini CLI, Amp, GitHub Copilot CLI, OpenCode, Windsurf) and Git/CI hooks. Security-relevant areas include:

- **Shell command parsing and rule bypasses** (`crates/ratchet-shell`, `crates/ratchet-core/src/action.rs`) where a denied command could slip past a `when: run` rule
- **Path traversal or write-rule bypasses** (`crates/ratchet-io/src/paths.rs`, `crates/ratchet-core/src/action.rs`)
- **Hook input handling and fail-open behavior** (`crates/ratchet-hook`) — Ratchet never executes untrusted hook payloads and forbids `unsafe` code (`#![forbid(unsafe_code)]`) across every workspace crate
- **Release distribution & checksum verification** (`scripts/install.sh`, `.github/workflows/release.yml`)

## Reporting a Vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately through GitHub's **Security Advisories** ("Report a vulnerability" on the repository's **Security** tab).

Please include:
- A concise description of the issue and affected command, rule type, or harness
- Minimal reproduction steps (e.g., rule block + input command/path/diff)
- Expected vs. actual behavior

## Supported Versions

Only the latest release on `main` is actively supported with security fixes.

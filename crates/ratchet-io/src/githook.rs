//! Non-destructive Git `pre-commit` hook management.
//!
//! Resolves the effective hooks directory (`git config --path --get core.hooksPath`
//! or `common_dir/hooks` for worktree safety), detects external hook managers
//! (`.husky/pre-commit`, `lefthook.yml`, `.pre-commit-config.yaml`), and manages
//! an idempotent sentinel block inside `pre-commit` without clobbering existing
//! user hooks.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::{git, state};

/// Opening sentinel marking Ratchet's managed `pre-commit` block.
pub const SENTINEL_START: &str = "# >>> ratchet pre-commit >>>";
/// Closing sentinel marking Ratchet's managed `pre-commit` block.
pub const SENTINEL_END: &str = "# <<< ratchet pre-commit <<<";
/// POSIX ERE matching staged guidance/skill files and `.ratchet/checks.yaml`
/// so the managed `pre-commit` hook runs `ratchet lint` only when a skill or
/// rule file is part of the commit.
pub const STAGED_LINT_PATTERN: &str = r"(^|/)(CLAUDE\.md|CLAUDE\.local\.md|AGENTS\.md|AGENT\.md|AGENTS\.override\.md|GEMINI\.md|SKILL\.md)$|(^|/)\.(claude|agents)/rules/|^\.(cursor|windsurf|amp)/rules/|^\.clinerules(/|$)|^\.(cursorrules|windsurfrules)$|^\.github/(copilot-instructions\.md|instructions/)|^\.ratchet/checks\.yaml$";

/// One-line snippet recommended for external hook managers (Husky, Lefthook, pre-commit).
pub const HOOK_SNIPPET: &str =
    "if [ \"${RATCHET:-1}\" != \"0\" ] && command -v ratchet >/dev/null 2>&1; then ratchet check --staged || exit $?; if git diff --cached --name-only 2>/dev/null | grep -Eq '(^|/)(CLAUDE\\.md|CLAUDE\\.local\\.md|AGENTS\\.md|AGENT\\.md|AGENTS\\.override\\.md|GEMINI\\.md|SKILL\\.md)$|(^|/)\\.(claude|agents)/rules/|^\\.(cursor|windsurf|amp)/rules/|^\\.clinerules(/|$)|^\\.(cursorrules|windsurfrules)$|^\\.github/(copilot-instructions\\.md|instructions/)|^\\.ratchet/checks\\.yaml$'; then ratchet lint || exit $?; fi; fi";

/// Installation status of Ratchet's Git `pre-commit` hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHookStatus {
    /// Ratchet's sentinel block is present in the resolved `pre-commit` hook.
    Installed,
    /// No Ratchet block is installed and no external hook manager was detected.
    NotInstalled,
    /// An external hook manager was detected (e.g. `"husky"`, `"lefthook"`, `"pre-commit"`).
    ExternalManager(String),
}

/// Result of calling [`install_pre_commit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Installed or updated Ratchet's sentinel block at `path`.
    /// `created` is `true` when Ratchet created the file from scratch.
    Installed { path: PathBuf, created: bool },
    /// Ratchet's sentinel block was already up to date at `path`.
    AlreadyInstalled { path: PathBuf },
    /// An external hook manager was detected and `force` was `false`; nothing was written.
    SkippedExternalManager { manager: String, snippet: String },
}

fn canonical_block() -> String {
    format!(
        "{SENTINEL_START}\nif [ \"${{RATCHET:-1}}\" != \"0\" ] && command -v ratchet >/dev/null 2>&1; then\n  ratchet check --staged || exit $?\n  if git diff --cached --name-only 2>/dev/null | grep -Eq '{STAGED_LINT_PATTERN}'; then\n    ratchet lint || exit $?\n  fi\nfi\n{SENTINEL_END}\n"
    )
}

/// Resolves the effective Git hooks directory for `root`:
/// respects `git config --path --get core.hooksPath` (resolved relative to `root`
/// when not absolute), falling back to `<common_dir>/hooks` (worktree-safe).
pub fn resolve_hooks_dir(root: &Path) -> Result<PathBuf> {
    if let Ok(output) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "--path", "--get", "core.hooksPath"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            let configured = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !configured.is_empty() {
                let p = PathBuf::from(configured);
                return Ok(if p.is_absolute() { p } else { root.join(p) });
            }
        }
    }
    let gd = git::git_dir(root).context("not a git repository")?;
    Ok(git::common_dir(&gd).join("hooks"))
}

/// Detects an external Git hook manager configured in `root`, returning its name
/// (`"husky"`, `"lefthook"`, or `"pre-commit"`).
pub fn detect_external_hook_manager(root: &Path) -> Option<&'static str> {
    if root.join(".husky/pre-commit").is_file() {
        return Some("husky");
    }
    if root.join("lefthook.yml").is_file() || root.join(".lefthook.yml").is_file() {
        return Some("lefthook");
    }
    if root.join(".pre-commit-config.yaml").is_file() {
        return Some("pre-commit");
    }
    None
}

fn has_sentinel_block(text: &str) -> bool {
    let mut start_line = None;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed == SENTINEL_START && start_line.is_none() {
            start_line = Some(idx);
        } else if trimmed == SENTINEL_END && start_line.is_some() {
            return true;
        }
    }
    false
}

/// Inserts or replaces Ratchet's sentinel block in an existing `pre-commit` script.
/// When inserting fresh, places the block immediately before any trailing top-level
/// `exec ...` line so `exec` never short-circuits Ratchet.
fn upsert_block(existing: &str) -> String {
    let block = canonical_block();
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();

    // Case 1: replace existing sentinel block in place.
    let start = lines.iter().position(|l| l.trim_end_matches(['\r', '\n']) == SENTINEL_START);
    if let Some(s) = start {
        if let Some(rel_e) = lines[s + 1..].iter().position(|l| l.trim_end_matches(['\r', '\n']) == SENTINEL_END) {
            let e = s + 1 + rel_e;
            let mut out = String::with_capacity(existing.len() + block.len());
            for l in &lines[..s] {
                out.push_str(l);
            }
            out.push_str(&block);
            for l in &lines[e + 1..] {
                out.push_str(l);
            }
            return out;
        }
    }

    // Case 2: insert before a trailing top-level `exec ...` line (ignoring trailing blanks/comments).
    let mut trailing_exec: Option<usize> = None;
    for idx in (0..lines.len()).rev() {
        let raw = lines[idx].trim_end_matches(['\r', '\n']);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Only match top-level (unindented) `exec ` / `exec\t` so we don't splice into a compound block.
        if raw.starts_with("exec ") || raw.starts_with("exec\t") {
            trailing_exec = Some(idx);
        }
        break;
    }

    if let Some(exec_idx) = trailing_exec {
        let mut out = String::with_capacity(existing.len() + block.len() + 1);
        for l in &lines[..exec_idx] {
            out.push_str(l);
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&block);
        for l in &lines[exec_idx..] {
            out.push_str(l);
        }
        return out;
    }

    // Case 3: append at end.
    let mut out = String::with_capacity(existing.len() + block.len() + 1);
    out.push_str(existing);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&block);
    out
}

/// Removes Ratchet's sentinel block from `existing`, returning `None` if no block was found.
fn strip_block(existing: &str) -> Option<String> {
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let s = lines.iter().position(|l| l.trim_end_matches(['\r', '\n']) == SENTINEL_START)?;
    let rel_e = lines[s + 1..].iter().position(|l| l.trim_end_matches(['\r', '\n']) == SENTINEL_END)?;
    let e = s + 1 + rel_e;
    let mut out = String::with_capacity(existing.len());
    for l in &lines[..s] {
        out.push_str(l);
    }
    for l in &lines[e + 1..] {
        out.push_str(l);
    }
    Some(out)
}

fn is_only_shebang_or_blank(text: &str) -> bool {
    let mut non_blank = text.lines().map(str::trim).filter(|l| !l.is_empty());
    match (non_blank.next(), non_blank.next()) {
        (None, _) => true,
        (Some(first), None) => first.starts_with("#!"),
        _ => false,
    }
}

fn ensure_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
        let mut perms = meta.permissions();
        let mode = perms.mode();
        if mode & 0o111 == 0 {
            perms.set_mode(mode | 0o755);
            std::fs::set_permissions(path, perms)
                .with_context(|| format!("chmod +x {}", path.display()))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Installs Ratchet's `pre-commit` hook block into the repository's hooks directory.
///
/// - If an external hook manager is detected and `force` is `false`, returns
///   `InstallOutcome::SkippedExternalManager` without modifying any files.
/// - Otherwise creates or updates `<hooks_dir>/pre-commit` atomically with `0755`
///   executable permissions. Idempotent when already installed.
pub fn install_pre_commit(root: &Path, force: bool) -> Result<InstallOutcome> {
    if !force {
        if let Some(manager) = detect_external_hook_manager(root) {
            return Ok(InstallOutcome::SkippedExternalManager {
                manager: manager.to_owned(),
                snippet: HOOK_SNIPPET.to_owned(),
            });
        }
    }

    let hooks_dir = resolve_hooks_dir(root)?;
    let hook_path = hooks_dir.join("pre-commit");
    let existing = match std::fs::read_to_string(&hook_path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", hook_path.display())),
    };

    let (created, new_text) = match existing {
        None => (true, format!("#!/bin/sh\n{}", canonical_block())),
        Some(ref old) => {
            let updated = upsert_block(old);
            if updated == *old {
                ensure_executable(&hook_path)?;
                return Ok(InstallOutcome::AlreadyInstalled { path: hook_path });
            }
            (false, updated)
        }
    };

    state::write_atomic(&hook_path, new_text.as_bytes())?;
    ensure_executable(&hook_path)?;
    Ok(InstallOutcome::Installed { path: hook_path, created })
}

/// Removes Ratchet's sentinel block from `<hooks_dir>/pre-commit`.
/// Deletes the file if nothing meaningful remains (empty, or only a shebang when
/// `created_by_ratchet` is `true`). Returns whether the hook was modified or removed.
pub fn uninstall_pre_commit(root: &Path, created_by_ratchet: bool) -> Result<bool> {
    let hook_path = resolve_hooks_dir(root)?.join("pre-commit");
    let existing = match std::fs::read_to_string(&hook_path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("reading {}", hook_path.display())),
    };
    let Some(stripped) = strip_block(&existing) else {
        return Ok(false);
    };
    if stripped.trim().is_empty() || (created_by_ratchet && is_only_shebang_or_blank(&stripped)) {
        std::fs::remove_file(&hook_path).with_context(|| format!("removing {}", hook_path.display()))?;
    } else {
        state::write_atomic(&hook_path, stripped.as_bytes())?;
    }
    Ok(true)
}

/// Reports the status of Ratchet's Git `pre-commit` hook for `root`.
pub fn status_pre_commit(root: &Path) -> Result<GitHookStatus> {
    let hook_path = resolve_hooks_dir(root)?.join("pre-commit");
    if let Ok(text) = std::fs::read_to_string(&hook_path) {
        if has_sentinel_block(&text) {
            return Ok(GitHookStatus::Installed);
        }
    }
    if let Some(manager) = detect_external_hook_manager(root) {
        return Ok(GitHookStatus::ExternalManager(manager.to_owned()));
    }
    Ok(GitHookStatus::NotInstalled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{git as run_git, temp_dir, write};

    fn repo(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        run_git(&dir, &["init", "-q", "-b", "main"]);
        dir
    }

    #[test]
    fn install_status_and_uninstall_fresh_repo() {
        let root = repo("githook-fresh");
        assert_eq!(status_pre_commit(&root).unwrap(), GitHookStatus::NotInstalled);

        let outcome = install_pre_commit(&root, false).unwrap();
        let expected_path = root.join(".git/hooks/pre-commit");
        assert_eq!(outcome, InstallOutcome::Installed { path: expected_path.clone(), created: true });
        assert_eq!(status_pre_commit(&root).unwrap(), GitHookStatus::Installed);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&expected_path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "hook must be executable");
        }

        // Idempotent second install.
        assert_eq!(
            install_pre_commit(&root, false).unwrap(),
            InstallOutcome::AlreadyInstalled { path: expected_path.clone() }
        );

        // Uninstall deletes file when created by Ratchet.
        assert!(uninstall_pre_commit(&root, true).unwrap());
        assert!(!expected_path.exists());
        assert!(!uninstall_pre_commit(&root, true).unwrap());
        assert_eq!(status_pre_commit(&root).unwrap(), GitHookStatus::NotInstalled);
    }

    #[test]
    fn inserts_before_trailing_exec_and_restores_byte_identically() {
        let root = repo("githook-exec");
        run_git(&root, &["config", "core.hooksPath", ".githooks"]);
        let original = "#!/bin/sh\nexec pnpm -s lint\n";
        write(&root, ".githooks/pre-commit", original);

        let hooks_dir = resolve_hooks_dir(&root).unwrap();
        assert_eq!(hooks_dir, root.join(".githooks"));

        let outcome = install_pre_commit(&root, false).unwrap();
        assert_eq!(
            outcome,
            InstallOutcome::Installed { path: root.join(".githooks/pre-commit"), created: false }
        );
        let text = std::fs::read_to_string(root.join(".githooks/pre-commit")).unwrap();
        let block_pos = text.find(SENTINEL_START).unwrap();
        let exec_pos = text.find("exec pnpm -s lint").unwrap();
        assert!(block_pos < exec_pos, "ratchet block must run before trailing exec:\n{text}");

        // Uninstall removes only Ratchet's block, restoring original bytes.
        assert!(uninstall_pre_commit(&root, false).unwrap());
        assert_eq!(std::fs::read_to_string(root.join(".githooks/pre-commit")).unwrap(), original);
    }

    #[test]
    fn detects_external_hook_managers_and_respects_force() {
        let root = repo("githook-external");
        write(&root, ".husky/pre-commit", "npm test\n");
        assert_eq!(detect_external_hook_manager(&root), Some("husky"));
        assert_eq!(
            status_pre_commit(&root).unwrap(),
            GitHookStatus::ExternalManager("husky".to_owned())
        );

        let skipped = install_pre_commit(&root, false).unwrap();
        assert!(matches!(skipped, InstallOutcome::SkippedExternalManager { manager, .. } if manager == "husky"));
        assert!(!root.join(".git/hooks/pre-commit").exists());

        // With `force == true`, installs anyway.
        let forced = install_pre_commit(&root, true).unwrap();
        assert!(matches!(forced, InstallOutcome::Installed { created: true, .. }));
        assert_eq!(status_pre_commit(&root).unwrap(), GitHookStatus::Installed);

        // Lefthook and pre-commit detection.
        let lh = repo("githook-lefthook");
        write(&lh, "lefthook.yml", "pre-commit:\n");
        assert_eq!(detect_external_hook_manager(&lh), Some("lefthook"));

        let pc = repo("githook-precommit");
        write(&pc, ".pre-commit-config.yaml", "repos: []\n");
        assert_eq!(detect_external_hook_manager(&pc), Some("pre-commit"));
    }

    #[test]
    fn appends_to_regular_existing_hook_and_preserves_it_on_uninstall() {
        let root = repo("githook-append");
        let original = "#!/bin/sh\necho running existing hook\n";
        write(&root, ".git/hooks/pre-commit", original);

        let outcome = install_pre_commit(&root, false).unwrap();
        assert!(matches!(outcome, InstallOutcome::Installed { created: false, .. }));
        let text = std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap();
        assert!(text.starts_with(original));
        assert!(text.contains(SENTINEL_START));

        assert!(uninstall_pre_commit(&root, false).unwrap());
        assert_eq!(std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap(), original);
    }

    #[test]
    fn upgrades_legacy_block_and_includes_staged_skill_lint() {
        let root = repo("githook-upgrade");
        let legacy = format!(
            "#!/bin/sh\n{SENTINEL_START}\nif [ \"${{RATCHET:-1}}\" != \"0\" ] && command -v ratchet >/dev/null 2>&1; then\n  ratchet check --staged || exit $?\nfi\n{SENTINEL_END}\n"
        );
        write(&root, ".git/hooks/pre-commit", &legacy);

        let outcome = install_pre_commit(&root, false).unwrap();
        assert_eq!(
            outcome,
            InstallOutcome::Installed { path: root.join(".git/hooks/pre-commit"), created: false }
        );
        let text = std::fs::read_to_string(root.join(".git/hooks/pre-commit")).unwrap();
        assert!(text.contains("ratchet check --staged || exit $?"), "{text}");
        assert!(text.contains("git diff --cached --name-only"), "{text}");
        assert!(text.contains("ratchet lint || exit $?"), "{text}");
        assert!(HOOK_SNIPPET.contains("ratchet check --staged"));
        assert!(HOOK_SNIPPET.contains("ratchet lint"));

        // Second install is idempotent.
        assert_eq!(
            install_pre_commit(&root, false).unwrap(),
            InstallOutcome::AlreadyInstalled { path: root.join(".git/hooks/pre-commit") }
        );
    }

    #[cfg(unix)]
    #[test]
    fn pre_commit_hook_runs_lint_only_when_guidance_or_checks_staged() {
        use std::os::unix::fs::PermissionsExt;

        let root = repo("githook-staged-lint");
        run_git(&root, &["config", "user.name", "t"]);
        run_git(&root, &["config", "user.email", "t@example.com"]);
        write(&root, "README.md", "# hello\n");
        run_git(&root, &["add", "README.md"]);
        run_git(&root, &["commit", "-q", "-m", "base"]);

        install_pre_commit(&root, false).unwrap();
        let hook = root.join(".git/hooks/pre-commit");

        // Fake `ratchet` on PATH that logs invocations and optionally fails `lint`.
        let bin_dir = temp_dir("githook-fakebin");
        let log_file = bin_dir.join("calls.log");
        let fake_ratchet = bin_dir.join("ratchet");
        std::fs::write(
            &fake_ratchet,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = \"lint\" ] && [ \"${{FAKE_LINT_FAIL:-0}}\" = \"1\" ]; then exit 1; fi\nexit 0\n",
                log_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ratchet, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path_env = format!("{}:{}", bin_dir.display(), std::env::var("PATH").unwrap_or_default());
        let run_hook = |fail_lint: bool, disable: bool| {
            let _ = std::fs::remove_file(&log_file);
            let mut cmd = Command::new(&hook);
            cmd.current_dir(&root)
                .env("PATH", &path_env)
                .env("FAKE_LINT_FAIL", if fail_lint { "1" } else { "0" });
            if disable {
                cmd.env("RATCHET", "0");
            } else {
                cmd.env_remove("RATCHET");
            }
            let out = cmd.output().unwrap();
            let logged = std::fs::read_to_string(&log_file).unwrap_or_default();
            (out.status.code().unwrap_or(-1), logged)
        };

        // 1. Non-guidance file staged -> runs `check --staged`, does NOT run `lint`.
        write(&root, "src/lib.rs", "pub fn ok() {}\n");
        run_git(&root, &["add", "src/lib.rs"]);
        let (code, logged) = run_hook(false, false);
        assert_eq!(code, 0);
        assert_eq!(logged.lines().collect::<Vec<_>>(), vec!["check --staged"]);
        run_git(&root, &["reset", "-q", "HEAD", "src/lib.rs"]);

        // 2. Guidance/skill/checks files staged -> runs BOTH `check --staged` and `lint`.
        for rel in [
            "CLAUDE.md",
            "packages/api/AGENTS.md",
            "GEMINI.md",
            "skills/deploy/SKILL.md",
            ".cursor/rules/ts.mdc",
            ".windsurf/rules/sec.md",
            ".github/copilot-instructions.md",
            ".ratchet/checks.yaml",
        ] {
            write(&root, rel, "# test\n");
            run_git(&root, &["add", rel]);
            let (code, logged) = run_hook(false, false);
            assert_eq!(code, 0, "rel={rel}");
            assert_eq!(
                logged.lines().collect::<Vec<_>>(),
                vec!["check --staged", "lint"],
                "expected lint to run for staged {rel}"
            );
            // Lint error (exit 1) blocks commit.
            let (fail_code, _) = run_hook(true, false);
            assert_eq!(fail_code, 1, "lint error should block commit for {rel}");
            // RATCHET=0 skips everything.
            let (off_code, off_logged) = run_hook(true, true);
            assert_eq!(off_code, 0, "RATCHET=0 should skip hook for {rel}");
            assert!(off_logged.is_empty(), "RATCHET=0 should not invoke ratchet: {off_logged}");
            run_git(&root, &["reset", "-q", "HEAD", rel]);
        }

        let _ = std::fs::remove_dir_all(&bin_dir);
    }
}

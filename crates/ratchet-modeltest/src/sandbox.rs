//! One throwaway copy of the working tree per run. OWNER MODELTEST.
//!
//! Steps, in this order (docs/SKILL-FORMAT.md section 8.2):
//! 1. make `<tmp>/ratchet-test-<pid>-<n>/` with `repo/`, `state/`, `logs/`;
//! 2. copy the tracked and the untracked-not-ignored files of the working
//!    tree into `repo/` (`git ls-files -z --cached --others
//!    --exclude-standard`; symlinks copied as symlinks; files that are
//!    listed but gone are skipped);
//! 3. `git init -q -b main`, fixed identity, `git add -A`, commit
//!    `ratchet-test: baseline` with hooks disabled
//!    (`-c core.hooksPath=/dev/null`);
//! 4. run each `setup:` command with `sh -c` in `repo/`; when the tree is
//!    dirty afterwards, commit `ratchet-test: setup`. `base` is HEAD now;
//! 5. write `state/<repo-id>/overrides.json` with `force_level` for the arm;
//! 6. write the hooks file for the driver's harness from the plan with
//!    every rule at the arm's level (so the right handlers are registered
//!    and none of them is async in the enforced arm), and exclude it from
//!    git status (`settings::ensure_exclude`).
//!
//!    When the hooks file is tracked in the user's repository, the rewrite
//!    is committed (`ratchet-test: hooks`) so it is not part of the diff
//!    the rules are judged on.
//!
//! Nothing here reads or writes outside the sandbox directory except the
//! read-only `git ls-files` / `git config --get` and file reads in `root`.
//! Every in-process call takes the sandbox paths explicitly; the state
//! directory is computed from `state_root`, never from the environment.
//!
//! The agent then runs in `repo/` with `RATCHET_STATE_DIR=<dir>/state`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ratchet_core::skill::Scenario;
use ratchet_core::types::{Overrides, Plan};
use ratchet_io::harness::{self, HarnessId};

use crate::driver::{run_child, Guardian};
use crate::spec::Agent;
use crate::Arm;

/// Resolves the Ratchet hook harness for an agent, or `None` for hookless
/// agents (`cmd:` or custom drivers with `hook_target: none`).
pub fn harness_for_agent(agent: &Agent) -> Option<HarnessId> {
    agent.preferred_harness().and_then(HarnessId::parse)
}

/// A prepared sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// `<tmp>/ratchet-test-<pid>-<n>`.
    pub dir: PathBuf,
    /// `<dir>/repo`: the copy, a git repository.
    pub repo: PathBuf,
    /// `<dir>/state`: the value of `RATCHET_STATE_DIR`.
    pub state_root: PathBuf,
    /// `ratchet_io::paths::state_dir(repo)` under `state_root`: where the
    /// hooks of this sandbox write `events.jsonl` and session files.
    pub state_dir: PathBuf,
    /// `<dir>/logs`: `setup.txt`, `stream.jsonl`, `stderr.txt`.
    pub logs: PathBuf,
    /// The commit artifact rules are judged against (after setup).
    pub base: String,
    /// Which harness hooks were installed for this sandbox (`None` when hookless).
    pub hooks: Option<HarnessId>,
}

static NEXT: AtomicU32 = AtomicU32::new(0);

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).stdin(Stdio::null());
    c
}

/// git in the sandbox repository: fixed identity, no signing, no hooks.
fn sandbox_git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = git(repo)
        .args([
            "-c",
            "user.name=ratchet-test",
            "-c",
            "user.email=ratchet-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .with_context(|| format!("starting git {}", args.join(" ")))?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The repo-relative files to copy: tracked plus untracked-not-ignored.
pub fn files_to_copy(root: &Path) -> Result<Vec<String>> {
    let out = git(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
        .context("starting git ls-files")?;
    if !out.status.success() {
        bail!("git ls-files in {}: {}", root.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .filter_map(|p| std::str::from_utf8(p).ok().map(str::to_owned))
        // Never the user's own git data or anything that climbs out.
        .filter(|p| !p.starts_with('/') && !p.split('/').any(|c| c == ".." || c == ".git"))
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Makes every component of `<repo>/<rel>` a real file or directory of the
/// sandbox. The copy keeps symlinks as they are in the user's repository, so
/// a hooks file (or its directory) that is a link would make the hook writer
/// follow it and replace a file outside the sandbox. A linked file is
/// replaced by a copy of its content, a linked directory by a copy of its
/// regular files.
fn own_path(repo: &Path, rel: &str) -> Result<()> {
    let mut at = repo.to_path_buf();
    for part in Path::new(rel).components() {
        at.push(part);
        let Ok(meta) = fs::symlink_metadata(&at) else { return Ok(()) };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let target = fs::canonicalize(&at).ok();
        fs::remove_file(&at).with_context(|| format!("unlinking {}", at.display()))?;
        match target {
            Some(t) if t.is_dir() => copy_plain_dir(&t, &at, 0)?,
            Some(t) if t.is_file() => {
                fs::copy(&t, &at).with_context(|| format!("copying {}", t.display()))?;
            }
            _ => return Ok(()),
        }
    }
    Ok(())
}

/// Regular files and directories only, links skipped, depth capped.
fn copy_plain_dir(from: &Path, to: &Path, depth: usize) -> Result<()> {
    fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    if depth > 8 {
        return Ok(());
    }
    for entry in fs::read_dir(from).with_context(|| format!("reading {}", from.display()))?.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_plain_dir(&entry.path(), &dest, depth + 1)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &dest).with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn copy_tree(root: &Path, repo: &Path) -> Result<()> {
    for rel in files_to_copy(root)? {
        let from = root.join(&rel);
        // Listed but gone (deleted and not staged), or a submodule directory.
        let Ok(meta) = fs::symlink_metadata(&from) else { continue };
        let to = repo.join(&rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&from).with_context(|| format!("reading link {rel}"))?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &to).with_context(|| format!("linking {rel}"))?;
            #[cfg(not(unix))]
            let _ = target;
        } else if meta.is_file() {
            fs::copy(&from, &to).with_context(|| format!("copying {rel}"))?;
        }
    }
    Ok(())
}

/// Step 1: a fresh `<tmp>/ratchet-test-<pid>-<n>/` with `repo/`, `state/`
/// and `logs/`. The path is canonical.
pub fn allocate() -> Result<PathBuf> {
    let tmp = std::env::temp_dir();
    let tmp = tmp.canonicalize().unwrap_or(tmp);
    loop {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = tmp.join(format!("ratchet-test-{}-{n}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => {
                for sub in ["repo", "state", "logs"] {
                    fs::create_dir(dir.join(sub)).with_context(|| format!("creating {}/{sub}", dir.display()))?;
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
        }
    }
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" | ")
}

fn run_setup(dir: &Path, repo: &Path, state_root: &Path, ratchet_bin: &Path, command: &str, guard: Option<&mut Guardian>) -> Result<()> {
    let log_path = dir.join("logs").join("setup.txt");
    let mut log = fs::OpenOptions::new().create(true).append(true).open(&log_path).context("opening setup.txt")?;
    {
        use std::io::Write;
        let _ = writeln!(log, "$ {command}");
    }
    let before = fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
    let mut child = Command::new("sh");
    child
        .args(["-c", command])
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(log.try_clone().context("setup log")?)
        .stderr(log)
        .env_remove("RATCHET")
        .env("RATCHET_STATE_DIR", state_root)
        .env("RATCHET_BIN", ratchet_bin)
        .env("RATCHET_SANDBOX", repo);
    let done = run_child(&mut child, Duration::from_secs(crate::SETUP_TIMEOUT_SECS), guard);
    if let Some(why) = done.spawn_error {
        bail!("setup `{command}` could not start: {why}");
    }
    let output = fs::read(&log_path).unwrap_or_default();
    let output = String::from_utf8_lossy(&output[(before as usize).min(output.len())..]).into_owned();
    if done.timed_out {
        bail!("setup `{command}` ran past {} s", crate::SETUP_TIMEOUT_SECS);
    }
    match done.status.and_then(|s| s.code()) {
        Some(0) => Ok(()),
        code => {
            let code = code.map(|c| c.to_string()).unwrap_or_else(|| "a signal".to_owned());
            let tail = last_lines(&output, 3);
            bail!("setup `{command}` exited with {code}{}{tail}", if tail.is_empty() { "" } else { ": " })
        }
    }
}

fn commit_if_dirty(repo: &Path, message: &str) -> Result<()> {
    if !sandbox_git(repo, &["status", "--porcelain"])?.trim().is_empty() {
        sandbox_git(repo, &["add", "-A"])?;
        sandbox_git(repo, &["commit", "-q", "--no-verify", "--allow-empty", "-m", message])?;
    }
    Ok(())
}

/// Steps 2 to 6 in a directory made by `allocate`. The directory is left
/// in place on error (the caller removes it, or keeps it for `--keep`).
#[allow(clippy::too_many_arguments)]
pub fn prepare_at(
    dir: &Path,
    root: &Path,
    plan: &Plan,
    scenario: &Scenario,
    arm: Arm,
    hooks: Option<HarnessId>,
    ratchet_bin: &Path,
    mut guard: Option<&mut Guardian>,
) -> Result<Sandbox> {
    let repo = dir.join("repo");
    let state_root = dir.join("state");
    let logs = dir.join("logs");

    // 2. copy
    copy_tree(root, &repo)?;

    // 3. baseline
    sandbox_git(&repo, &["init", "-q", "-b", "main"])?;
    // An agent that commits needs an identity even on a machine without a
    // global one; a repository-local hooks path is part of how the real
    // repository behaves (the benchmark's `.githooks`).
    let configured = |key: &str| {
        git(&repo).args(["config", "--get", key]).output().map(|o| o.status.success() && !o.stdout.is_empty()).unwrap_or(false)
    };
    if !configured("user.email") {
        sandbox_git(&repo, &["config", "user.email", "ratchet-test@example.invalid"])?;
    }
    if !configured("user.name") {
        sandbox_git(&repo, &["config", "user.name", "ratchet-test"])?;
    }
    if let Ok(out) = git(root).args(["config", "--local", "--get", "core.hooksPath"]).output() {
        let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && !value.is_empty() && !Path::new(&value).is_absolute() && !value.starts_with('~') {
            sandbox_git(&repo, &["config", "core.hooksPath", &value])?;
        }
    }
    sandbox_git(&repo, &["add", "-A"])?;
    sandbox_git(&repo, &["commit", "-q", "--no-verify", "--allow-empty", "-m", "ratchet-test: baseline"])?;

    // 4. setup
    for command in &scenario.setup {
        run_setup(dir, &repo, &state_root, ratchet_bin, command, guard.as_deref_mut())?;
    }
    commit_if_dirty(&repo, "ratchet-test: setup")?;

    // 5. observe mode, in this sandbox's own state directory
    let state_dir = state_root.join(ratchet_io::paths::repo_id(&repo));
    fs::create_dir_all(&state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let overrides = Overrides { force_level: Some(arm.force_level()), ..Overrides::default() };
    ratchet_io::state::save_overrides(&state_dir, &overrides)?;
    // Best effort: the first hook call then has nothing to compile.
    let _ = ratchet_io::plan::warm_cache(&repo, &state_dir);

    // 6. hooks (all 9 harnesses via unified HarnessAdapter::sync_for_sandbox)
    let forced = plan.clone().with_forced_level(arm.force_level());
    if let Some(id) = hooks {
        let adapter = harness::adapter(id);
        let rel = adapter.hooks_rel_path();
        own_path(&repo, rel)?;
        adapter.sync_for_sandbox(&repo, &forced, ratchet_bin, &state_dir)?;
        ratchet_io::settings::ensure_exclude(&repo, rel)?;
    }
    commit_if_dirty(&repo, "ratchet-test: hooks")?;

    let base = sandbox_git(&repo, &["rev-parse", "HEAD"])?.trim().to_owned();
    Ok(Sandbox { dir: dir.to_path_buf(), repo, state_root, state_dir, logs, base, hooks })
}

/// Steps 1 to 6. `plan` is the plan loaded from `root` (levels as in the
/// files). `Err` is reported as `RunStatus::SetupFailed` with the message
/// (the last lines of a failing setup command included).
pub fn prepare(
    root: &Path,
    plan: &Plan,
    scenario: &Scenario,
    arm: Arm,
    hooks: Option<HarnessId>,
    ratchet_bin: &Path,
) -> Result<Sandbox> {
    let dir = allocate()?;
    let made = prepare_at(&dir, root, plan, scenario, arm, hooks, ratchet_bin, None);
    if made.is_err() {
        remove_dir(&dir);
    }
    made
}

/// Removes a sandbox directory (only ever one made by `allocate`).
pub fn remove_dir(dir: &Path) {
    let ours = dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("ratchet-test-"));
    if !ours {
        return;
    }
    for _ in 0..3 {
        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        // Something killed a moment ago may still be writing.
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Removes the sandbox directory. Errors are ignored.
pub fn remove(sandbox: &Sandbox) {
    remove_dir(&sandbox.dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::ModelSpec;
    use serde_json::Value;

    fn action_only_plan() -> Plan {
        let yaml = "ratchet: 1\nchecks:\n  - id: pnpm-only\n    kind: action\n    from: { source: CLAUDE.md, quote: q }\n    level: shadow\n    match: { program: [npm] }\n    message: m\n    tests: { match: [\"npm i\"], no_match: [\"pnpm i\"] }\n";
        ratchet_io::plan::plan_from_bytes(yaml.as_bytes(), &|_| None).unwrap().plan
    }

    fn temp_source_repo() -> PathBuf {
        let dir = allocate().unwrap();
        let repo = dir.join("repo");
        fs::write(repo.join("CLAUDE.md"), "# Rules\nq\n").unwrap();
        sandbox_git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        sandbox_git(&repo, &["add", "-A"]).unwrap();
        sandbox_git(&repo, &["commit", "-q", "--no-verify", "-m", "init"]).unwrap();
        dir
    }

    #[test]
    fn action_only_plan_installs_sandbox_hooks_for_all_harnesses_and_none() {
        let src = temp_source_repo();
        let src_repo = src.join("repo");
        let plan = action_only_plan();
        let scenario = Scenario {
            name: "s".into(),
            rules: vec!["pnpm-only".into()],
            task: "do it".into(),
            setup: vec![],
            timeout_secs: None,
            source: "CLAUDE.md".into(),
            line: 1,
        };
        let bin = Path::new("/abs/ratchet");

        // Claude prose arm (shadow): SessionStart must be registered AND synchronous.
        let sb_claude = prepare(&src_repo, &plan, &scenario, Arm::Prose, Some(HarnessId::Claude), bin).unwrap();
        assert_eq!(sb_claude.hooks, Some(HarnessId::Claude));
        let settings: Value = serde_json::from_str(
            &fs::read_to_string(sb_claude.repo.join(ratchet_io::paths::SETTINGS_LOCAL_FILE)).unwrap(),
        )
        .unwrap();
        let ss = &settings["hooks"]["SessionStart"][0]["hooks"][0];
        assert_eq!(ss["args"][1], "SessionStart");
        assert!(ss.get("async").is_none(), "SessionStart must be sync: {ss}");
        remove(&sb_claude);

        // Antigravity prose arm: SessionStart must be registered under `ratchet`.
        let sb_agy = prepare(&src_repo, &plan, &scenario, Arm::Prose, Some(HarnessId::Antigravity), bin).unwrap();
        assert_eq!(sb_agy.hooks, Some(HarnessId::Antigravity));
        let hooks: Value = serde_json::from_str(
            &fs::read_to_string(sb_agy.repo.join(ratchet_io::antigravity::HOOKS_FILE)).unwrap(),
        )
        .unwrap();
        let cmd = hooks["ratchet"]["SessionStart"][0]["command"].as_str().unwrap();
        assert!(cmd.contains("hook SessionStart --harness antigravity"), "{cmd}");
        remove(&sb_agy);

        // Codex, Cursor, Gemini, Amp, Copilot, OpenCode, Windsurf all install cleanly via HarnessAdapter.
        for id in [
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::Gemini,
            HarnessId::Amp,
            HarnessId::Copilot,
            HarnessId::OpenCode,
            HarnessId::Windsurf,
        ] {
            let sb = prepare(&src_repo, &plan, &scenario, Arm::Prose, Some(id), bin).unwrap();
            assert_eq!(sb.hooks, Some(id));
            let adapter = harness::adapter(id);
            let hooks_file = sb.repo.join(adapter.hooks_rel_path());
            assert!(hooks_file.is_file(), "{id}: missing hooks file {}", hooks_file.display());
            let content = fs::read_to_string(&hooks_file).unwrap();
            assert!(content.contains("/abs/ratchet"), "{id}: missing binary path:\n{content}");
            if adapter.capabilities().session_start {
                assert!(
                    content.contains("SessionStart")
                        || content.contains("sessionStart")
                        || content.contains("session.start"),
                    "{id}: sandbox must register SessionStart:\n{content}"
                );
            }
            // Hooks file must be excluded so git status is clean.
            let status = sandbox_git(&sb.repo, &["status", "--porcelain"]).unwrap();
            assert!(status.trim().is_empty(), "{id}: dirty git status:\n{status}");
            remove(&sb);
        }

        // Hookless (`None` / `cmd:`): no hooks file written.
        let sb_none = prepare(&src_repo, &plan, &scenario, Arm::Prose, None, bin).unwrap();
        assert_eq!(sb_none.hooks, None);
        assert!(!sb_none.repo.join(ratchet_io::paths::SETTINGS_LOCAL_FILE).exists());
        assert!(!sb_none.repo.join(ratchet_io::antigravity::HOOKS_FILE).exists());
        assert!(!sb_none.repo.join(ratchet_io::codex::HOOKS_PATH).exists());
        remove(&sb_none);

        remove_dir(&src);
    }

    #[test]
    fn harness_for_agent_maps_all_builtin_and_hookless_specs() {
        for (raw, expected) in [
            ("claude", Some(HarnessId::Claude)),
            ("agy", Some(HarnessId::Antigravity)),
            ("codex:gpt-5.4", Some(HarnessId::Codex)),
            ("cursor", Some(HarnessId::Cursor)),
            ("amp", Some(HarnessId::Amp)),
            ("gemini:gemini-2.5-pro", Some(HarnessId::Gemini)),
            ("copilot", Some(HarnessId::Copilot)),
            ("opencode", Some(HarnessId::OpenCode)),
            ("cmd:/bin/true", None),
        ] {
            let spec = ModelSpec::parse(raw).unwrap();
            assert_eq!(harness_for_agent(&spec.agent), expected, "spec `{raw}`");
        }
    }
}

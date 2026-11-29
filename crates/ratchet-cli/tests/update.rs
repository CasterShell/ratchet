//! Offline end-to-end integration tests for `ratchet update`.
//! Uses a local `file://` release mirror (enabled only in debug/test builds)
//! to verify version checks, SHA-256 verification, `--version` sanity checks,
//! checksum mismatch rejection, and atomic binary replacement.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;
use sha2::{Digest, Sha256};

fn current_target() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        _ => panic!("unsupported test platform"),
    }
}

struct Mirror {
    root: PathBuf,
    install_dir: PathBuf,
    target_bin: PathBuf,
}

impl Mirror {
    fn new(name: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir().join(format!(
            "ratchet-update-test-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("mirror");
        let install_dir = base.join("bin");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&install_dir).unwrap();
        let target_bin = install_dir.join("ratchet");
        fs::write(&target_bin, "#!/bin/sh\necho 'ratchet 0.0.1'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { root, install_dir, target_bin }
    }

    fn publish_release(&self, tag: &str, binary_script: &str, corrupt_sha: bool) {
        let target = current_target();
        let rel_dir = self.root.join("releases").join("download").join(tag);
        fs::create_dir_all(&rel_dir).unwrap();
        let pkg_name = format!("ratchet-{tag}-{target}");
        let staging = self.root.join("staging").join(&pkg_name);
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging).unwrap();
        let bin_path = staging.join("ratchet");
        fs::write(&bin_path, binary_script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let archive_name = format!("{pkg_name}.tar.gz");
        let archive_path = rel_dir.join(&archive_name);
        let st = Command::new("tar")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(self.root.join("staging"))
            .arg(&pkg_name)
            .status()
            .unwrap();
        assert!(st.success(), "tar create failed");

        let bytes = fs::read(&archive_path).unwrap();
        let digest = Sha256::digest(&bytes);
        let mut hex = String::new();
        for b in digest {
            hex.push_str(&format!("{b:02x}"));
        }
        let recorded = if corrupt_sha { "0".repeat(64) } else { hex };
        fs::write(rel_dir.join("SHA256SUMS.txt"), format!("{recorded}  {archive_name}\n")).unwrap();
        fs::write(self.root.join("latest.txt"), format!("{tag}\n")).unwrap();
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_ratchet"))
            .args(args)
            .env("RATCHET_UPDATE_URL", format!("file://{}", self.root.display()))
            .env("RATCHET_UPDATE_TARGET", &self.target_bin)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn installed_text(&self) -> String {
        fs::read_to_string(&self.target_bin).unwrap()
    }

    fn no_temp_files_in_install_dir(&self) -> bool {
        fs::read_dir(&self.install_dir)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| e.file_name() == "ratchet")
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        if let Some(parent) = self.root.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn update_check_install_up_to_date_and_force() {
    let m = Mirror::new("happy");
    m.publish_release("v9.9.9", "#!/bin/sh\necho 'ratchet 9.9.9'\n", false);

    // 1. `--check --json` reports update available without replacing binary.
    let (code, stdout, stderr) = m.run(&["update", "--check", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["latest"], "v9.9.9");
    assert_eq!(v["update_available"], true);
    assert_eq!(v["updated"], false);
    assert!(m.installed_text().contains("0.0.1"), "check must not modify binary");

    // 2. `ratchet update --json` downloads, verifies SHA-256, sanity-checks, and swaps atomically.
    let (code, stdout, stderr) = m.run(&["update", "--json"]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["updated"], true);
    assert_eq!(v["target_version"], "v9.9.9");
    assert!(m.installed_text().contains("9.9.9"), "binary should be replaced");
    assert!(m.no_temp_files_in_install_dir());

    // 3. When latest equals current pkg version, `ratchet update` is a no-op unless `--force`.
    let current_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    m.publish_release(&current_tag, "#!/bin/sh\necho 'ratchet current'\n", false);
    let (code, stdout, stderr) = m.run(&["update", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["up_to_date"], true);
    assert_eq!(v["updated"], false);
    assert!(m.installed_text().contains("9.9.9"), "no-op must keep existing binary");

    let (code, stdout, stderr) = m.run(&["update", "--force", "--json"]);
    assert_eq!(code, 0, "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["updated"], true);
    assert!(m.installed_text().contains("ratchet current"));
    assert!(m.no_temp_files_in_install_dir());
}

#[test]
fn update_rejects_checksum_mismatch_and_broken_binary_without_bricking() {
    let m = Mirror::new("fail-closed");

    // 1. Checksum mismatch must fail and leave existing binary intact.
    m.publish_release("v9.9.9", "#!/bin/sh\necho 'ratchet 9.9.9'\n", true);
    let (code, _, stderr) = m.run(&["update"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("checksum mismatch"), "{stderr}");
    assert!(m.installed_text().contains("0.0.1"), "checksum mismatch must not touch binary");
    assert!(m.no_temp_files_in_install_dir());

    // 2. Binary that fails `--version` sanity check must abort and clean up staged file.
    m.publish_release("v9.9.8", "#!/bin/sh\nexit 1\n", false);
    let (code, _, stderr) = m.run(&["update", "--version", "v9.9.8"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("sanity check"), "{stderr}");
    assert!(m.installed_text().contains("0.0.1"), "broken binary must not replace live binary");
    assert!(m.no_temp_files_in_install_dir());

    // 3. Invalid tag with path traversal is rejected before touching mirror.
    let (code, _, stderr) = m.run(&["update", "--version", "../evil"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("invalid release tag"), "{stderr}");
    assert!(Path::new(&m.target_bin).exists());
}

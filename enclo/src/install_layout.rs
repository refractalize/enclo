//! Where an installation keeps enclo's helper programs.
//!
//! Only `enclo` itself is a command on PATH (`PREFIX/bin`). Host helpers such as
//! `enclo-secrets` live in `PREFIX/libexec/enclo`, and builds for SSH targets in
//! `PREFIX/share/enclo/targets/TRIPLE`. A build tree keeps host helpers beside
//! `enclo` and target builds in `targets/TRIPLE` beside it.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

fn exe_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // Resolve a symlinked `enclo` to the installation it belongs to.
    let exe = exe.canonicalize().unwrap_or(exe);
    Ok(exe
        .parent()
        .context("enclo has no parent directory")?
        .into())
}

fn host_helper_candidates(exe_dir: &Path, name: &str) -> [PathBuf; 2] {
    [
        exe_dir.join("../libexec/enclo").join(name),
        exe_dir.join(name),
    ]
}

/// A host helper from this installation (or build tree), else from PATH.
pub fn host_helper(name: &str) -> Result<PathBuf> {
    let dir = exe_dir()?;
    if let Some(path) = host_helper_candidates(&dir, name)
        .into_iter()
        .find(|p| p.is_file())
    {
        return Ok(path);
    }
    which::which(name).with_context(|| {
        format!("{name} not found in this enclo installation or on PATH; build the workspace first")
    })
}

/// Target triples whose builds run on Linux targets with this machine's
/// architecture, most portable first. Podman machines share the Mac's
/// architecture, and static musl builds run on any Linux libc.
pub fn native_target_triples() -> Vec<String> {
    let arch = std::env::consts::ARCH;
    let mut triples = vec![format!("{arch}-unknown-linux-musl")];
    if cfg!(target_os = "linux") {
        triples.push(format!("{arch}-unknown-linux-gnu"));
    }
    triples
}

/// Directories holding target builds, one `TRIPLE` directory each: the
/// installation's `PREFIX/share/enclo/targets`, then a build tree's `targets`.
fn target_dirs_in(exe_dir: &Path) -> [PathBuf; 2] {
    let prefix = exe_dir.parent().unwrap_or(exe_dir);
    [prefix.join("share/enclo/targets"), exe_dir.join("targets")]
}

/// The directories searched for target builds by this installation.
pub fn target_dirs() -> Vec<PathBuf> {
    exe_dir()
        .map(|dir| target_dirs_in(&dir).into())
        .unwrap_or_default()
}

fn target_candidates(exe_dir: &Path, triples: &[String], name: &str) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for triple in triples {
        for dir in target_dirs_in(exe_dir) {
            candidates.push(dir.join(triple).join(name));
        }
    }
    // A build tree's own client: native on Linux, and on macOS the client for
    // SSH fixtures on this machine. Installations have no client beside enclo.
    candidates.push(exe_dir.join(name));
    candidates
}

/// The installed container client for targets with this machine's architecture.
pub fn bundled_client() -> Option<PathBuf> {
    let dir = exe_dir().ok()?;
    target_candidates(&dir, &native_target_triples(), "enclo-container-client")
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
}

/// The installed container client for Linux targets of another architecture,
/// named by its target-triple architecture (such as `aarch64`). Only staged
/// `targets/TRIPLE` builds qualify; a build tree's own client is native.
pub fn bundled_client_for(arch: &str) -> Option<PathBuf> {
    let dir = exe_dir().ok()?;
    let triples = [
        format!("{arch}-unknown-linux-musl"),
        format!("{arch}-unknown-linux-gnu"),
    ];
    let mut candidates = target_candidates(&dir, &triples, "enclo-container-client");
    candidates.pop();
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn installed_layout_is_preferred_over_build_tree_siblings() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir_all(root.path().join("libexec/enclo")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let [installed, sibling] = host_helper_candidates(&bin, "enclo-secrets");
        assert_eq!(installed, bin.join("../libexec/enclo/enclo-secrets"));
        assert_eq!(sibling, bin.join("enclo-secrets"));

        let triples = vec!["aarch64-unknown-linux-musl".to_string()];
        let candidates = target_candidates(&bin, &triples, "enclo-container-client");
        assert_eq!(
            candidates[..2],
            [
                root.path()
                    .join("share/enclo/targets/aarch64-unknown-linux-musl/enclo-container-client"),
                bin.join("targets/aarch64-unknown-linux-musl/enclo-container-client"),
            ]
        );
    }

    #[test]
    fn native_triples_match_this_architecture() {
        let triples = native_target_triples();
        assert_eq!(
            triples[0],
            format!("{}-unknown-linux-musl", std::env::consts::ARCH)
        );
        assert_eq!(triples.len(), if cfg!(target_os = "linux") { 2 } else { 1 });
    }
}

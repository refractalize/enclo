//! Stable, private runtime layout shared by service and session control APIs.
use anyhow::{ensure, Result};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

/// Resolve a connection profile's directory but keep its file name. The
/// connection name comes from the file name, and a profile may be a symlink
/// (for example a dotfile manager's `default.toml##class.x` alternate) whose
/// target has a different name.
pub fn resolve_profile(profile: &Path) -> std::io::Result<PathBuf> {
    let name = profile.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "connection profile path has no file name",
        )
    })?;
    let parent = match profile.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let resolved = parent.canonicalize()?.join(name);
    // Follows the link: fails like canonicalize() when the profile is missing.
    fs::metadata(&resolved)?;
    Ok(resolved)
}

pub fn directory(profile: &Path, root: Option<&Path>) -> Result<PathBuf> {
    let name = profile
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("profile needs a connection name"))?;
    ensure!(!name.is_empty() && name.len() <= 32 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'), "connection name (profile filename without extension) must contain 1–32 letters, numbers, hyphens or underscores");
    let dir = connections_dir(root).join(name);
    ensure!(
        dir.as_os_str().as_encoded_bytes().len() + 42 < 104,
        "connection runtime path too long; use a shorter --runtime-dir or connection name"
    );
    Ok(dir)
}
pub fn connections_dir(root: Option<&Path>) -> PathBuf {
    let base = root
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("ENCLO_RUNTIME_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|root| PathBuf::from(root).join("enclo"))
        });
    base.unwrap_or_else(default_base).join("connections")
}

/// Fallback runtime root when neither an explicit root nor XDG_RUNTIME_DIR is set.
fn default_base() -> PathBuf {
    if cfg!(target_os = "macos") {
        // macOS has no XDG_RUNTIME_DIR, and its long $TMPDIR is pruned periodically,
        // which could delete live sockets. Contents remain disposable runtime state.
        std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
                    .join(".local/state")
            })
            .join("enclo/run")
    } else {
        std::env::temp_dir().join(format!("enclo-{}", unsafe { libc::geteuid() }))
    }
}

/// Discover private named runtime directories, independent of profile files.
pub fn discover(root: Option<&Path>) -> Result<Vec<String>> {
    let dir = connections_dir(root);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    validate(dir.parent().unwrap())?;
    validate(&dir)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if crate::profiles::validate_name(&name).is_err() {
            continue;
        }
        validate(&entry.path())?;
        names.push(name);
    }
    names.sort();
    Ok(names)
}

pub fn validate(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "runtime directory must be owned by you with mode 0700: {}",
        dir.display()
    );
    Ok(())
}
pub fn prepare(dir: &Path) -> Result<()> {
    // All three components are private; never follow an existing symlink.
    let connections = dir.parent().unwrap();
    let base = connections.parent().unwrap();
    // The default macOS root lives below the state directory, which may not exist yet.
    // Explicit roots keep requiring an existing parent.
    if cfg!(target_os = "macos") && base == default_base() {
        if let Some(parent) = base.parent() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
        }
    }
    for path in [base, connections, dir] {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        validate(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_are_stable_and_cannot_escape_runtime() {
        let root = Some(Path::new("/tmp"));
        assert_eq!(
            directory(Path::new("/one/dev.toml"), root).unwrap(),
            directory(Path::new("/two/dev.toml"), root).unwrap()
        );
        assert_eq!(
            directory(Path::new("dev.toml"), root).unwrap(),
            Path::new("/tmp/connections/dev")
        );
        for name in [
            "bad name.toml",
            ".hidden.toml",
            "dev.other.toml",
            "abcdefghijklmnopqrstuvwxyz1234567.toml",
        ] {
            assert!(directory(Path::new(name), root).is_err());
        }
    }

    #[test]
    fn symlinked_profiles_keep_their_own_name() {
        let dir = std::env::temp_dir().join(format!("enclo-profile-link-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("default.toml##class.macbook"), "").unwrap();
        let link = dir.join("default.toml");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink("default.toml##class.macbook", &link).unwrap();
        let resolved = resolve_profile(&link).unwrap();
        assert_eq!(resolved.file_name().unwrap(), "default.toml");
        assert_eq!(resolved.parent().unwrap(), dir.canonicalize().unwrap());
        assert!(directory(&resolved, Some(Path::new("/tmp"))).is_ok());
        assert!(resolve_profile(&dir.join("missing.toml")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}

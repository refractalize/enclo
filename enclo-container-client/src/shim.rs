//! Program shims: run a real program through the active connection's proxy.
//!
//! A connection lists programs in `services.shims`, and the installation links
//! `~/.local/bin/NAME` to `~/.local/libexec/enclo/enclo-proxy-shim` (this client
//! under another name) for each. The shim takes the program from argv[0]. Containers often have no direct
//! route outside, so tools that run such programs by name (editors, agents) need
//! the proxy without being told about it. A program no active connection lists,
//! or a shim run without published services, runs unchanged.
use crate::services;
use anyhow::{Context, Result};
use std::{
    ffi::{OsStr, OsString},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

/// File name of the installed shim binary: this client, installed as
/// `~/.local/libexec/enclo/enclo-proxy-shim`.
pub const BINARY: &str = "enclo-proxy-shim";
/// Target of the `~/.local/bin/NAME` links; it also marks links enclo manages.
pub const LINK_TARGET: &str = "../libexec/enclo/enclo-proxy-shim";

/// Token handed to `gh` when it has no login of its own. It is never a
/// credential: the proxy replaces the Authorization header for GitHub.
pub const GH_PLACEHOLDER_TOKEN: &str = "enclo-proxy-placeholder";

/// Program names a connection may shim: plain command names that cannot be
/// mistaken for the client itself or its `enclo-*` components.
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        && name != "enclo"
        && !name.starts_with("enclo-")
}

pub fn run(name: &str, args: &[OsString]) -> Result<()> {
    let this = std::env::current_exe()?
        .canonicalize()
        .context("resolve the enclo shim")?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let real = find_real(name, &path, &this).with_context(|| {
        format!("{name} is not installed: enclo's {name} shim found no other {name} on PATH")
    })?;
    let mut cmd = Command::new(&real);
    cmd.arg0(name).args(args);
    // Decide first: a program that is not proxied runs with the environment it
    // was given, untouched. An unavailable connection is worth a warning; the
    // program still runs so offline use keeps working.
    let proxy = match services::select_for_shim(name) {
        // Session environments without an installation carry the proxy directly.
        Ok(services::ShimSelection::Environment) => Some(std::env::var_os("ENCLO_PROXY")),
        Ok(services::ShimSelection::Connection(settings)) => {
            services::apply(&settings, &mut cmd);
            Some(settings.env.get("ENCLO_PROXY").map(OsString::from))
        }
        Ok(services::ShimSelection::Unlisted) => None,
        Err(error) => {
            eprintln!("enclo {name}: {error:#}; running {name} without the enclo proxy");
            None
        }
    };
    if let Some(proxy) = proxy.flatten().filter(|v| !v.is_empty()) {
        for var in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            cmd.env(var, &proxy);
        }
        let no_proxy = no_proxy(
            std::env::var_os("NO_PROXY").as_deref(),
            std::env::var_os("no_proxy").as_deref(),
        );
        cmd.env("NO_PROXY", &no_proxy).env("no_proxy", &no_proxy);
        if name == "gh" && gh_needs_placeholder(|var| std::env::var_os(var), &gh_config_dir()) {
            cmd.env("GH_TOKEN", GH_PLACEHOLDER_TOKEN);
        }
    }
    Err(anyhow::anyhow!(
        "failed to exec {}: {}",
        real.display(),
        cmd.exec()
    ))
}

/// The first executable `name` on `path` that is not this shim (by any link).
pub fn find_real(name: &str, path: &OsStr, this: &Path) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                && candidate.canonicalize().is_ok_and(|c| c != this)
        })
}

/// Loopback addresses always bypass the proxy.
const LOOPBACK: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// The user's own `NO_PROXY` and `no_proxy` entries, combined, with loopback
/// addresses added when missing.
pub fn no_proxy(upper: Option<&OsStr>, lower: Option<&OsStr>) -> OsString {
    let mut entries: Vec<String> = Vec::new();
    for value in [upper, lower].into_iter().flatten() {
        for entry in value.to_string_lossy().split(',') {
            let entry = entry.trim();
            if !entry.is_empty() && !entries.iter().any(|e| e == entry) {
                entries.push(entry.to_owned());
            }
        }
    }
    for entry in LOOPBACK {
        if !entries.iter().any(|e| e == entry) {
            entries.push(entry.to_owned());
        }
    }
    entries.join(",").into()
}

fn gh_config_dir() -> PathBuf {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("GH_CONFIG_DIR")
        .or_else(|| var("XDG_CONFIG_HOME").map(|p| p.join("gh")))
        .or_else(|| var("HOME").map(|p| p.join(".config/gh")))
        .unwrap_or_default()
}

/// gh refuses to make API calls without a login. Supply a placeholder only when
/// it has none, so an existing token or `gh auth login` is left in charge.
pub fn gh_needs_placeholder(var: impl Fn(&str) -> Option<OsString>, config_dir: &Path) -> bool {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .all(|name| var(name).is_none_or(|v| v.is_empty()))
        && !config_dir.join("hosts.yml").exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn executable(path: &Path) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn shim_names_exclude_the_client_and_paths() {
        for name in ["gh", "npm", "pip3", "uv", "g++", "aws.v2"] {
            assert!(name_ok(name), "{name}");
        }
        for name in [
            "",
            "enclo",
            "enclo-web",
            "../gh",
            "a/b",
            "-x",
            ".hidden",
            "a b",
        ] {
            assert!(!name_ok(name), "{name}");
        }
    }

    #[test]
    fn finds_the_first_real_program_after_the_shim() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (shims, plain, real, later) = (
            root.join("shims"),
            root.join("plain"),
            root.join("real"),
            root.join("later"),
        );
        for dir in [&shims, &plain, &real, &later] {
            fs::create_dir(dir).unwrap();
        }
        let enclo = shims.join("enclo");
        executable(&enclo);
        symlink("enclo", shims.join("gh")).unwrap();
        // A second link to the shim elsewhere on PATH must also be skipped.
        symlink(&enclo, plain.join("gh")).unwrap();
        fs::write(real.join("not-gh"), "").unwrap();
        executable(&real.join("gh"));
        executable(&later.join("gh"));
        let path =
            std::env::join_paths([&shims, &plain, Path::new("relative"), &real, &later]).unwrap();
        assert_eq!(find_real("gh", &path, &enclo), Some(real.join("gh")));
        assert_eq!(find_real("npm", &path, &enclo), None);
    }

    #[test]
    fn skips_non_executable_programs_and_reports_none() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("gh"), "").unwrap();
        fs::create_dir(root.path().join("dir")).unwrap();
        fs::create_dir(root.path().join("dir/gh")).unwrap();
        let path = std::env::join_paths([root.path(), &root.path().join("dir")]).unwrap();
        assert_eq!(
            find_real("gh", &path, Path::new("/nonexistent/enclo")),
            None
        );
    }

    #[test]
    fn no_proxy_keeps_user_entries_and_adds_loopback() {
        assert_eq!(no_proxy(None, None), "localhost,127.0.0.1,::1");
        assert_eq!(
            no_proxy(
                Some("github.com, .corp".as_ref()),
                Some("github.com,::1".as_ref())
            ),
            "github.com,.corp,::1,localhost,127.0.0.1"
        );
        assert_eq!(
            no_proxy(Some("".as_ref()), Some("127.0.0.1,localhost".as_ref())),
            "127.0.0.1,localhost,::1"
        );
    }

    #[test]
    fn gh_placeholder_only_without_an_existing_login() {
        let config = tempfile::tempdir().unwrap();
        let none = |_: &str| None;
        assert!(gh_needs_placeholder(none, config.path()));
        assert!(gh_needs_placeholder(|_| Some("".into()), config.path()));
        assert!(!gh_needs_placeholder(
            |n| (n == "GITHUB_TOKEN").then(|| "t".into()),
            config.path()
        ));
        assert!(!gh_needs_placeholder(
            |n| (n == "GH_TOKEN").then(|| "t".into()),
            config.path()
        ));
        fs::write(config.path().join("hosts.yml"), "github.com: {}\n").unwrap();
        assert!(!gh_needs_placeholder(none, config.path()));
    }
}

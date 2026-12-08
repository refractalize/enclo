//! The Podman engine that runs local machines.
//!
//! On Linux, enclo always uses the local rootless engine (`--remote=false`), so
//! `--userns=keep-id` preserves the invoking user's UID. On macOS, Podman always
//! runs containers in a `podman machine` VM: the VM's rootless user owns the
//! keep-id mapping, timezone lookups happen in the VM, and only paths the machine
//! shares can be bind-mounted.
use super::*;

pub(super) fn podman() -> Command {
    let mut command = Command::new("podman");
    // The macOS client is always remote; its engine is the selected machine
    // connection (the default, or CONTAINER_CONNECTION).
    #[cfg(target_os = "linux")]
    command.arg("--remote=false");
    command.kill_on_drop(true);
    command
}

/// The UID that `--userns=keep-id` preserves inside managed containers.
pub(super) async fn keep_id_uid() -> Result<u32> {
    #[cfg(target_os = "linux")]
    {
        Ok(unsafe { libc::geteuid() })
    }
    #[cfg(not(target_os = "linux"))]
    {
        static UID: tokio::sync::OnceCell<u32> = tokio::sync::OnceCell::const_new();
        UID.get_or_try_init(|| async {
            let info = output(podman().args(["info", "--format", "json"]))
                .await
                .map_err(|error| {
                    let missing = error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                    error.context(if missing {
                        "podman was not found on PATH; install Podman 4.3 or later"
                    } else {
                        "cannot reach the Podman machine; start it with `podman machine start` \
                         (select another machine with CONTAINER_CONNECTION)"
                    })
                })?;
            uid_from_info(&serde_json::from_slice(&info).context("parse podman info")?)
        })
        .await
        .copied()
    }
}

/// Read the rootless user's UID from `podman info`: container root maps to it.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn uid_from_info(info: &serde_json::Value) -> Result<u32> {
    let host = &info["host"];
    ensure!(
        host["security"]["rootless"].as_bool() == Some(true),
        "local machines require a rootless Podman engine; use a rootless Podman machine \
         (`podman machine set --rootful=false`)"
    );
    host["idMappings"]["uidmap"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| entry["container_id"].as_u64() == Some(0))
        .and_then(|entry| entry["host_id"].as_u64())
        .and_then(|uid| u32::try_from(uid).ok())
        .filter(|&uid| uid != 0)
        .context("podman info does not report the rootless user's UID mapping")
}

/// The `--tz` value for a profile timezone, where `None` means the local zone.
pub(super) fn timezone(configured: Option<&str>) -> String {
    if let Some(zone) = configured {
        return zone.into();
    }
    #[cfg(not(target_os = "linux"))]
    {
        // `--tz local` would resolve inside the Podman machine, not on this host.
        match local_zone_name() {
            Some(zone) => return zone,
            None => eprintln!(
                "Warning: cannot determine the local timezone from /etc/localtime; \
                 using the Podman machine's timezone. Set [container] timezone to choose one."
            ),
        }
    }
    "local".into()
}

/// Resolve /etc/localtime to an installed IANA zone name, as macOS links it.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn local_zone_name() -> Option<String> {
    zone_from_link(&fs::read_link("/etc/localtime").ok()?).filter(|zone| valid_zone(zone))
}

fn zone_from_link(target: &Path) -> Option<String> {
    let text = target.to_str()?;
    let (_, zone) = text.rsplit_once("zoneinfo/")?;
    Some(zone.to_owned())
}

/// Whether `zone` names an installed IANA timezone, without path traversal.
pub(super) fn valid_zone(zone: &str) -> bool {
    zone.split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
    }) && fs::read(Path::new("/usr/share/zoneinfo").join(zone))
        .is_ok_and(|data| data.starts_with(b"TZif"))
}

/// Extra guidance for a failed `podman run` on this platform.
pub(super) fn run_failure_hint() -> &'static str {
    if cfg!(target_os = "linux") {
        ""
    } else {
        "; the enclo state directory and any bind-mount sources must be on paths the \
         Podman machine shares (by default, under your home directory)"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rootless_uid_comes_from_the_container_root_mapping() {
        let info = json!({"host": {
            "security": {"rootless": true},
            "idMappings": {"uidmap": [
                {"container_id": 0, "host_id": 501, "size": 1},
                {"container_id": 1, "host_id": 100000, "size": 65536}
            ]}
        }});
        assert_eq!(uid_from_info(&info).unwrap(), 501);
    }

    #[test]
    fn rootful_or_unmapped_engines_are_rejected() {
        let rootful = json!({"host": {"security": {"rootless": false}}});
        assert!(uid_from_info(&rootful).is_err());
        let unmapped = json!({"host": {"security": {"rootless": true}, "idMappings": {}}});
        assert!(uid_from_info(&unmapped).is_err());
    }

    #[test]
    fn zone_names_come_from_macos_and_linux_links() {
        for link in [
            "/var/db/timezone/zoneinfo/Europe/Paris",
            "/usr/share/zoneinfo/Europe/Paris",
            "../usr/share/zoneinfo/Europe/Paris",
        ] {
            assert_eq!(
                zone_from_link(Path::new(link)).as_deref(),
                Some("Europe/Paris")
            );
        }
        assert_eq!(zone_from_link(Path::new("/etc/custom")), None);
    }

    #[test]
    fn zone_validation_rejects_traversal() {
        assert!(!valid_zone("../etc/passwd"));
        assert!(!valid_zone(""));
        assert!(!valid_zone("Europe//Paris"));
    }
}

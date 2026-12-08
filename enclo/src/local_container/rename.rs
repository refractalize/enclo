//! Renaming a host profile. Everything durable is keyed by the profile name:
//! the Podman container, instance volumes (names and ownership labels), the
//! persistent state directory and the profile file. Volumes are copied rather
//! than reused, and the originals are retained for the user to remove.
use super::*;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct CopiedVolume {
    pub name: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize)]
pub struct RenameReport {
    pub from: String,
    pub to: String,
    /// The old container, removed after confirming it was stopped.
    pub removed_container: Option<String>,
    /// Copied volumes; the source volumes are kept until removed explicitly.
    pub volumes: Vec<CopiedVolume>,
    pub state_directory: Option<PathBuf>,
    /// False when the new profile already existed and was used as is.
    pub profile_moved: bool,
    /// Connection profiles whose `[target] host` now names the new host.
    pub connections: Vec<PathBuf>,
    /// Symlinked or unparsable profiles that still name the old host.
    pub unchanged_connections: Vec<PathBuf>,
}

struct Planned {
    name: String,
    legacy_home: bool,
    from: String,
    to: String,
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

impl LocalContainer {
    pub async fn rename(&self, new: &LocalContainer) -> Result<RenameReport> {
        ensure!(
            self.name != new.name,
            "the new host name is the same as the old one"
        );
        ensure!(
            self.scope == new.scope && self.state_root == new.state_root,
            "both host names must use the same configuration and state directories"
        );
        // A profile managed elsewhere (such as by a dotfiles manager) may
        // already have been renamed; then profile files are left alone.
        // Otherwise the old profile is moved. Parse whichever is used now so
        // an invalid one is never half-migrated.
        let move_profile = absent(&new.config)?;
        if move_profile {
            self.config()?;
        } else {
            new.config()?;
        }
        ensure!(
            absent(&new.state)?,
            "state for host '{}' already exists at {}; remove it or choose another name",
            new.name,
            new.state.display()
        );
        let _lock = self.lock()?;
        let exists = podman()
            .args(["container", "exists", &new.podman_name])
            .status()
            .await?;
        ensure!(
            exists.code() == Some(1),
            "a container for host '{}' already exists",
            new.name
        );
        let existing = self.inspect().await?;
        if let Some(value) = &existing {
            ensure!(
                value["State"]["Running"] != true,
                "host '{}' is running; stop it first with enclo host stop {}",
                self.name,
                self.name
            );
        }
        let planned = self.plan_volume_copies(new).await?;

        // Preflight complete. The container is only a writable layer over the
        // image; recreation discards it in the same way.
        let removed_container = match existing {
            Some(value) => {
                let id = self.endpoint(&value)?.container_id;
                self.remove_locked(false).await?;
                Some(id)
            }
            None => None,
        };
        let mut volumes: Vec<&Planned> = Vec::new();
        for volume in &planned {
            if let Err(error) = new.copy_volume(volume).await {
                // Leave no partial copies so the rename can simply be retried.
                for created in volumes.iter().copied().chain([volume]) {
                    let _ = output(podman().args(["volume", "rm", &created.to])).await;
                }
                return Err(error.context(format!(
                    "copy volume {} to {}; original volumes are unchanged",
                    volume.from, volume.to
                )));
            }
            volumes.push(volume);
        }

        let state_directory = if absent(&self.state)? {
            None
        } else {
            fs::rename(&self.state, &new.state).context("move persistent host state")?;
            Some(new.state.clone())
        };
        if move_profile {
            // Link then unlink so an existing profile is never replaced. A
            // symlinked profile is moved as a symlink.
            fs::hard_link(&self.config, &new.config).context("create renamed host profile")?;
            fs::remove_file(&self.config)?;
        } else if !absent(&self.config)? {
            eprintln!(
                "Warning: {} still exists; remove it from its source, or `enclo host start {}` will create a new, empty host",
                self.config.display(),
                self.name
            );
        }
        let _ = fs::remove_file(self.dir.join("endpoint.json"));
        let (connections, unchanged_connections) = self.retarget_connections(&new.name)?;
        Ok(RenameReport {
            from: self.name.clone(),
            to: new.name.clone(),
            removed_container,
            volumes: volumes
                .into_iter()
                .map(|v| CopiedVolume {
                    name: v.name.clone(),
                    from: v.from.clone(),
                    to: v.to.clone(),
                })
                .collect(),
            state_directory,
            profile_moved: move_profile,
            connections,
            unchanged_connections,
        })
    }

    /// Every volume owned by this host, configured or not, by ownership label.
    async fn plan_volume_copies(&self, new: &LocalContainer) -> Result<Vec<Planned>> {
        let bytes = output(podman().args([
            "volume",
            "ls",
            "--filter",
            &format!("label=io.enclo.scope={}", self.scope),
            "--format=json",
        ]))
        .await?;
        let listed: Vec<serde_json::Value> = serde_json::from_slice(&bytes)?;
        let mut planned = Vec::new();
        for volume in listed {
            let labels = &volume["Labels"];
            let legacy_home = labels["io.enclo.home"].as_str() == Some(&self.name);
            if !legacy_home && labels["io.enclo.host"].as_str() != Some(&self.name) {
                continue;
            }
            let name = if legacy_home {
                "home".to_owned()
            } else {
                labels["io.enclo.instance-volume"]
                    .as_str()
                    .context("host volume has no instance volume label")?
                    .to_owned()
            };
            crate::profiles::validate_name(&name)?;
            let from = volume["Name"].as_str().context("volume has no name")?;
            ensure!(
                from == self.volume_name(legacy_home, &name),
                "refusing to copy unexpected volume {from} labelled for host '{}'",
                self.name
            );
            let to = new.volume_name(legacy_home, &name);
            let status = podman().args(["volume", "exists", &to]).status().await?;
            ensure!(
                status.code() == Some(1),
                "volume {to} already exists; remove it before renaming"
            );
            planned.push(Planned {
                name,
                legacy_home,
                from: from.to_owned(),
                to,
            });
        }
        planned.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(planned)
    }

    async fn copy_volume(&self, volume: &Planned) -> Result<()> {
        output(podman().args([
            "volume",
            "create",
            "--label",
            &format!("io.enclo.scope={}", self.scope),
            "--label",
            &format!(
                "{}={}",
                if volume.legacy_home {
                    "io.enclo.home"
                } else {
                    "io.enclo.host"
                },
                self.name
            ),
            "--label",
            &format!("io.enclo.instance-volume={}", volume.name),
            &volume.to,
        ]))
        .await?;
        // Stream a tar archive so ownership, modes and links are preserved
        // without depending on tools in the image. No timeout: homes are large.
        let mut export = podman()
            .args(["volume", "export", &volume.from])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stream: Stdio = export.stdout.take().unwrap().try_into()?;
        let import = podman()
            .args(["volume", "import", &volume.to, "-"])
            .stdin(stream)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let (exported, imported) =
            tokio::join!(export.wait_with_output(), import.wait_with_output());
        let (exported, imported) = (exported?, imported?);
        ensure!(
            exported.status.success(),
            "podman volume export failed ({}): {}",
            exported.status,
            String::from_utf8_lossy(&exported.stderr)
        );
        ensure!(
            imported.status.success(),
            "podman volume import failed ({}): {}",
            imported.status,
            String::from_utf8_lossy(&imported.stderr)
        );
        Ok(())
    }

    fn retarget_connections(&self, new: &str) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let dir = self
            .config
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .join("connections");
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e.into()),
        };
        let (mut changed, mut unchanged) = (Vec::new(), Vec::new());
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(mut doc) = text.parse::<toml_edit::DocumentMut>() else {
                if text.contains(&*self.name) {
                    unchanged.push(path);
                }
                continue;
            };
            let Some(host) = doc
                .get_mut("target")
                .and_then(|t| t.as_table_like_mut())
                .and_then(|t| t.get_mut("host"))
            else {
                continue;
            };
            if host.as_str() != Some(&self.name) {
                continue;
            }
            // Never replace a symlink (for example into a dotfiles repository)
            // with a regular file; its source must be edited instead.
            if fs::symlink_metadata(&path)?.file_type().is_symlink() {
                unchanged.push(path);
                continue;
            }
            // Keep the original quoting style and surrounding comments.
            let decor = host.as_value().map(|v| v.decor().clone());
            *host = toml_edit::value(new);
            if let (Some(decor), Some(value)) = (decor, host.as_value_mut()) {
                *value.decor_mut() = decor;
            }
            let mode = fs::metadata(&path)?.permissions();
            atomic_write(&path, doc.to_string())?;
            fs::set_permissions(&path, mode)?;
            changed.push(path);
        }
        changed.sort();
        unchanged.sort();
        Ok((changed, unchanged))
    }
}

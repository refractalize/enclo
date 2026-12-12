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
    /// Aliases `host export --add` wrote to ~/.ssh/config for the old name.
    /// They refer to the old state directory and must be exported again.
    pub exported_ssh_aliases: Vec<String>,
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

const LOCK_FILE: &str = "lifecycle.lock";

/// A state directory that is absent, or holds only a lifecycle lock (left by
/// taking the host's lock, including in an earlier failed rename).
fn unused_state(path: &Path) -> Result<bool> {
    match fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries {
                if entry?.file_name() != LOCK_FILE {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

/// Everything done so far, so a failed rename can be undone in reverse order.
#[derive(Default)]
struct Undo {
    volumes: Vec<String>,
    /// Entries moved from the old state directory to the new one.
    state: Vec<std::ffi::OsString>,
    profile_linked: bool,
    profile_unlinked: bool,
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
        let state_taken = || {
            anyhow::anyhow!(
                "state for host '{}' already exists at {}; remove it or choose another name",
                new.name,
                new.state.display()
            )
        };
        ensure!(unused_state(&new.state)?, state_taken());
        // Hold both hosts' locks so neither can be started meanwhile. Take
        // them in name order so opposite renames cannot deadlock.
        let (_first, _second) = if self.name < new.name {
            let first = self.lock().await?;
            (first, new.lock().await?)
        } else {
            let first = new.lock().await?;
            (first, self.lock().await?)
        };
        ensure!(unused_state(&new.state)?, state_taken());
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
        let removed_container = match &existing {
            Some(value) => {
                ensure!(
                    value["State"]["Running"] != true,
                    "host '{}' is running; stop it first with enclo host stop {}",
                    self.name,
                    self.name
                );
                Some(self.endpoint(value)?.container_id)
            }
            None => None,
        };
        let planned = self.plan_volume_copies(new).await?;
        let exported_ssh_aliases = self.exported_aliases();

        // Preflight complete. Do the reversible steps first and remove the old
        // container (only a writable layer over the image, which recreation
        // discards in the same way) last, undoing everything if any step fails.
        let mut undo = Undo::default();
        let result = self
            .rename_steps(
                new,
                &planned,
                move_profile,
                removed_container.as_deref(),
                &mut undo,
            )
            .await;
        if let Err(error) = result {
            let problems = self.undo_rename(new, &undo).await;
            if problems.is_empty() {
                let _ = fs::remove_file(new.state.join(LOCK_FILE));
                let _ = fs::remove_dir(&new.state);
                return Err(error.context(format!(
                    "rename of host '{}' failed and was undone; nothing was changed",
                    self.name
                )));
            }
            return Err(error.context(format!(
                "rename of host '{}' failed and could not be fully undone; repair by hand:\n  {}",
                self.name,
                problems.join("\n  ")
            )));
        }
        // Committed. The old state directory now holds only its lock.
        let _ = fs::remove_file(self.state.join(LOCK_FILE));
        let _ = fs::remove_dir(&self.state);
        if !move_profile && !absent(&self.config)? {
            eprintln!(
                "Warning: {} still exists; remove it from its source, or `enclo host start {}` will create a new, empty host",
                self.config.display(),
                self.name
            );
        }
        let _ = fs::remove_file(self.dir.join("endpoint.json"));
        let (connections, unchanged_connections) = self
            .retarget_connections(&new.name)
            .with_context(|| format!("host renamed to '{}', but updating connection profiles failed; set [target] host = \"{}\" in them", new.name, new.name))?;
        Ok(RenameReport {
            from: self.name.clone(),
            to: new.name.clone(),
            removed_container,
            volumes: planned
                .into_iter()
                .map(|v| CopiedVolume {
                    name: v.name,
                    from: v.from,
                    to: v.to,
                })
                .collect(),
            state_directory: Some(new.state.clone()),
            profile_moved: move_profile,
            connections,
            unchanged_connections,
            exported_ssh_aliases,
        })
    }

    async fn rename_steps(
        &self,
        new: &LocalContainer,
        planned: &[Planned],
        move_profile: bool,
        container: Option<&str>,
        undo: &mut Undo,
    ) -> Result<()> {
        for volume in planned {
            // Record before creating: a failed copy may leave a partial volume.
            undo.volumes.push(volume.to.clone());
            new.copy_volume(volume)
                .await
                .with_context(|| format!("copy volume {} to {}", volume.from, volume.to))?;
        }
        // The new directory exists (it holds the new host's lock): move the
        // entries, not the directory, keeping the old lock where it is.
        let mut entries: Vec<_> = fs::read_dir(&self.state)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<_>>()?;
        entries.retain(|name| name != LOCK_FILE);
        entries.sort();
        for name in entries {
            fs::rename(self.state.join(&name), new.state.join(&name)).with_context(|| {
                format!(
                    "move persistent host state {} to {}",
                    self.state.join(&name).display(),
                    new.state.display()
                )
            })?;
            undo.state.push(name);
        }
        if move_profile {
            // Link then unlink so an existing profile is never replaced. A
            // symlinked profile is moved as a symlink.
            fs::hard_link(&self.config, &new.config).context("create renamed host profile")?;
            undo.profile_linked = true;
            fs::remove_file(&self.config).context("remove the old host profile")?;
            undo.profile_unlinked = true;
        }
        if let Some(id) = container {
            // Never --force: a container started outside enclo meanwhile
            // makes this fail, and the rename is undone.
            output(podman().args(["rm", id]))
                .await
                .context("remove the old container")?;
        }
        Ok(())
    }

    /// Reverse the recorded steps; returns what could not be restored.
    async fn undo_rename(&self, new: &LocalContainer, undo: &Undo) -> Vec<String> {
        let mut problems = Vec::new();
        if undo.profile_unlinked {
            if let Err(e) = fs::hard_link(&new.config, &self.config) {
                problems.push(format!(
                    "restore {} from {}: {e}",
                    self.config.display(),
                    new.config.display()
                ));
            }
        }
        if undo.profile_linked && problems.is_empty() {
            if let Err(e) = fs::remove_file(&new.config) {
                problems.push(format!("remove {}: {e}", new.config.display()));
            }
        }
        for name in undo.state.iter().rev() {
            if let Err(e) = fs::rename(new.state.join(name), self.state.join(name)) {
                problems.push(format!(
                    "move {} back to {}: {e}",
                    new.state.join(name).display(),
                    self.state.display()
                ));
            }
        }
        for volume in undo.volumes.iter().rev() {
            let exists = podman().args(["volume", "exists", volume]).status().await;
            if exists.is_ok_and(|s| s.code() == Some(1)) {
                continue;
            }
            if let Err(e) = output(podman().args(["volume", "rm", volume])).await {
                problems.push(format!("remove copied volume {volume}: {e:#}"));
            }
        }
        problems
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

//! Instance-owned persistent volumes. Home is a resolved mount destination.
use super::*;
use std::{num::NonZeroU32, path::Component};

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HomeConfig {
    #[serde(default)]
    pub enabled: bool,
    // Init edits are applied explicitly without recreating the container.
    #[serde(default, skip_serializing)]
    pub init: InitConfig,
}
#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct InitConfig {
    pub command: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: Timeout,
}
// A separate default preserves the same timeout whether the table is omitted or present.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub(super) struct Timeout(NonZeroU32);
impl Default for Timeout {
    fn default() -> Self {
        default_timeout()
    }
}
fn default_timeout() -> Timeout {
    Timeout(NonZeroU32::new(300).unwrap())
}
impl HomeConfig {
    pub fn disabled(&self) -> bool {
        !self.enabled
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.enabled || self.init.command.is_none(),
            "home.init.command requires home.enabled = true"
        );
        if let Some(script) = &self.init.command {
            ensure!(
                !script.contains('\0'),
                "instance volume initialization must not contain NUL"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InstanceVolume {
    pub name: String,
    pub target: Target,
    #[serde(default = "default_owner")]
    pub owner: String,
    #[serde(default, skip_serializing)]
    pub init: InitConfig,
}
fn default_owner() -> String {
    "ssh-user".into()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Target {
    Home(HomeTarget),
    Path(PathTarget),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HomeTarget {
    pub home: bool,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PathTarget {
    pub path: String,
}
impl InstanceVolume {
    fn is_home(&self) -> bool {
        matches!(self.target, Target::Home(_))
    }
    fn legacy_home(&self) -> bool {
        self.name == "home" && self.is_home() && self.owner == "ssh-user"
    }
    fn account<'a>(&'a self, config: &'a Config) -> &'a str {
        if self.owner == "ssh-user" {
            &config.ssh.user
        } else {
            &self.owner
        }
    }
}

fn validate_path(path: &str) -> Result<()> {
    ensure!(
        Path::new(path).is_absolute()
            && path != "/"
            && !path.chars().any(|c| c.is_control() || c == ':')
            && Path::new(path)
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_))),
        "volume destination must be an absolute non-root path without '..' or control characters"
    );
    Ok(())
}

impl Config {
    pub(super) fn normalize_volumes(&mut self) -> Result<()> {
        self.home.validate()?;
        let mut names = std::collections::BTreeSet::new();
        for item in &self.instance_volumes {
            crate::profiles::validate_name(&item.name)?;
            ensure!(
                names.insert(item.name.clone()),
                "duplicate instance volume name: {}",
                item.name
            );
            ensure!(
                !item.owner.is_empty()
                    && !item.owner.starts_with('-')
                    && item
                        .owner
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
                "instance volume owner must be an account name"
            );
            match &item.target {
                Target::Home(home) => ensure!(home.home, "target.home must be true"),
                Target::Path(path) => validate_path(&path.path)?,
            }
            ensure!(
                !item.init.command.as_ref().is_some_and(|s| s.contains('\0')),
                "instance volume initialization must not contain NUL"
            );
        }
        ensure!(
            !self.home.enabled || !names.contains("home"),
            "declare either legacy [home] or the home instance volume, not both"
        );
        // Canonicalize the legacy home declaration so changing syntax preserves
        // the configuration fingerprint, volume name, labels and checkpoint.
        if let Some(index) = self
            .instance_volumes
            .iter()
            .position(InstanceVolume::legacy_home)
        {
            let item = self.instance_volumes.remove(index);
            self.home = HomeConfig {
                enabled: true,
                init: item.init,
            };
        }
        for mapping in &self.container.volumes {
            validate_path(crate::volume_mapping::target(mapping)?)?;
        }
        Ok(())
    }
    fn volume_configs(&self) -> Vec<InstanceVolume> {
        let mut items = self.instance_volumes.clone();
        if self.home.enabled {
            items.insert(
                0,
                InstanceVolume {
                    name: "home".into(),
                    target: Target::Home(HomeTarget { home: true }),
                    owner: default_owner(),
                    init: self.home.init.clone(),
                },
            );
        }
        items
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InstanceVolumeSpec {
    pub name: String,
    #[serde(flatten)]
    pub mount: VolumeMount,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VolumeMount {
    pub volume: String,
    pub path: String,
    pub uid: u32,
    pub gid: u32,
}

pub(super) fn recorded_volumes(value: &serde_json::Value) -> Result<Vec<InstanceVolumeSpec>> {
    if let Some(text) = value["Config"]["Labels"]["io.enclo.instance-volumes"].as_str() {
        return Ok(serde_json::from_str(text)?);
    }
    // Old containers have only the home label.
    Ok(value["Config"]["Labels"]["io.enclo.home"]
        .as_str()
        .map(|text| {
            serde_json::from_str(text).map(|mount| InstanceVolumeSpec {
                name: "home".into(),
                mount,
            })
        })
        .transpose()?
        .into_iter()
        .collect())
}

impl LocalContainer {
    fn instance_volume_name(&self, item: &InstanceVolume) -> String {
        self.volume_name(item.legacy_home(), &item.name)
    }
    pub(super) fn volume_name(&self, legacy_home: bool, volume: &str) -> String {
        if legacy_home {
            format!("enclo-home-{}-{}", &self.scope[..12], self.name)
        } else {
            // Length-prefix the host name to avoid ambiguous host/volume pairs.
            format!(
                "enclo-volume-{}-{}-{}-{}",
                &self.scope[..12],
                self.name.len(),
                self.name,
                volume
            )
        }
    }
    pub(super) async fn plan_instance_volumes(
        &self,
        config: &Config,
        existing: Option<&serde_json::Value>,
    ) -> Result<Vec<InstanceVolumeSpec>> {
        let mut specs: Vec<InstanceVolumeSpec> = Vec::new();
        for item in config.volume_configs() {
            let spec = if let Some(value) = existing {
                let all: Vec<InstanceVolumeSpec> = value["Config"]["Labels"]
                    ["io.enclo.instance-volumes"]
                    .as_str()
                    .map(serde_json::from_str)
                    .transpose()?
                    .unwrap_or_default();
                if let Some(spec) = all.into_iter().find(|s| s.name == item.name) {
                    spec.mount
                } else if item.legacy_home() {
                    serde_json::from_str(
                        value["Config"]["Labels"]["io.enclo.home"]
                            .as_str()
                            .context("container has no instance home volume; recreate it first")?,
                    )?
                } else {
                    bail!(
                        "container has no instance volume {}; recreate it first",
                        item.name
                    );
                }
            } else {
                let bytes = output(podman().args([
                    "run",
                    "--rm",
                    "--network=none",
                    "--userns=keep-id",
                    "--user=0:0",
                    "--security-opt=label=disable",
                    "--entrypoint=getent",
                    &config.container.image,
                    "passwd",
                    item.account(config),
                ]))
                .await
                .context(
                    "instance volumes require getent and an existing owner account in the image",
                )?;
                let text = String::from_utf8(bytes)?;
                let fields: Vec<_> = text.trim_end().split(':').collect();
                ensure!(
                    fields.len() == 7 && fields[0] == item.account(config),
                    "invalid volume owner returned by image"
                );
                VolumeMount {
                    volume: self.instance_volume_name(&item),
                    path: match &item.target {
                        Target::Home(_) => fields[5].into(),
                        Target::Path(path) => path.path.clone(),
                    },
                    uid: fields[2].parse()?,
                    gid: fields[3].parse()?,
                }
            };
            ensure!(
                spec.volume == self.instance_volume_name(&item),
                "unexpected instance volume in container metadata"
            );
            validate_path(&spec.path)?;
            if let Target::Path(path) = &item.target {
                ensure!(
                    spec.path == path.path,
                    "instance volume destination differs from configuration"
                );
            }
            for previous in &specs {
                ensure!(
                    !Path::new(&spec.path).starts_with(&previous.mount.path)
                        && !Path::new(&previous.mount.path).starts_with(&spec.path),
                    "instance volume destinations overlap: {} and {}",
                    spec.path,
                    previous.mount.path
                );
            }
            for mapping in &config.container.volumes {
                let target = mapping.split(':').nth(1).unwrap();
                ensure!(
                    !Path::new(&spec.path).starts_with(target),
                    "instance volume conflicts with mapped volume at {target}"
                );
            }
            self.instance_volume_exists(&item, &spec).await?;
            specs.push(InstanceVolumeSpec {
                name: item.name,
                mount: spec,
            });
        }
        Ok(specs)
    }
    async fn instance_volume_exists(
        &self,
        item: &InstanceVolume,
        home: &VolumeMount,
    ) -> Result<bool> {
        let status = podman()
            .args(["volume", "exists", &home.volume])
            .status()
            .await?;
        if status.code() == Some(1) {
            return Ok(false);
        }
        ensure!(status.success(), "cannot inspect instance volume existence");
        let bytes = output(podman().args(["volume", "inspect", &home.volume])).await?;
        let volumes: Vec<serde_json::Value> = serde_json::from_slice(&bytes)?;
        let volume = volumes
            .first()
            .context("missing instance volume metadata")?;
        ensure!(
            volume["Labels"]["io.enclo.scope"].as_str() == Some(&self.scope)
                && if item.legacy_home() {
                    volume["Labels"]["io.enclo.home"].as_str() == Some(&self.name)
                } else {
                    volume["Labels"]["io.enclo.host"].as_str() == Some(&self.name)
                        && volume["Labels"]["io.enclo.instance-volume"].as_str() == Some(&item.name)
                },
            "refusing to adopt an instance volume not owned by this machine configuration"
        );
        Ok(true)
    }
    async fn prepare_volume(
        &self,
        config: &Config,
        item: &InstanceVolume,
        home: &VolumeMount,
    ) -> Result<()> {
        if !self.instance_volume_exists(item, home).await? {
            output(podman().args([
                "volume",
                "create",
                "--label",
                &format!("io.enclo.scope={}", self.scope),
                "--label",
                &format!(
                    "{}={}",
                    if item.legacy_home() {
                        "io.enclo.home"
                    } else {
                        "io.enclo.host"
                    },
                    self.name
                ),
                "--label",
                &format!("io.enclo.instance-volume={}", item.name),
                &home.volume,
            ]))
            .await?;
            // Check the returned volume's labels even if another creator raced us.
            self.instance_volume_exists(item, home).await?;
        }
        output(
            podman()
                .args([
                    "run",
                    "--rm",
                    "--network=none",
                    "--userns=keep-id",
                    "--user=0:0",
                    "--security-opt=label=disable",
                    "--entrypoint=/bin/sh",
                    "--volume",
                ])
                .arg(format!("{}:/enclo-volume:nocopy", home.volume))
                .arg(&config.container.image)
                .args([
                    "-eu",
                    "-c",
                    "chown \"$1:$2\" /enclo-volume; chmod 700 /enclo-volume",
                    "enclo-volume",
                    &home.uid.to_string(),
                    &home.gid.to_string(),
                ]),
        )
        .await
        .context("prepare instance volume ownership")?;
        Ok(())
    }
    async fn initialize_volume(
        &self,
        config: &Config,
        item: &InstanceVolume,
        home: &VolumeMount,
        value: &serde_json::Value,
        rerun: bool,
    ) -> Result<()> {
        let id = value["Id"].as_str().context("missing container ID")?;
        ensure!(
            value["Mounts"].as_array().is_some_and(|mounts| mounts
                .iter()
                .any(|m| m["Type"] == "volume"
                    && m["Name"] == home.volume
                    && m["Destination"] == home.path)),
            "running container does not have the expected instance volume"
        );
        // An account edited inside an existing container must not initialize a
        // different, nonpersistent home or run with the wrong group.
        let account = output(podman().args([
            "exec",
            "--user=0",
            id,
            "getent",
            "passwd",
            item.account(config),
        ]))
        .await?;
        let text = String::from_utf8(account)?;
        let fields: Vec<_> = text.trim_end().split(':').collect();
        ensure!(
            fields.len() == 7
                && fields[2] == home.uid.to_string()
                && fields[3] == home.gid.to_string()
                && fields[0] == item.account(config)
                && (!item.is_home() || fields[5] == home.path),
            "Owner account differs from the instance volume metadata; recreate the machine"
        );
        let Some(script) = &item.init.command else {
            ensure!(
                !rerun,
                "no initialization command is configured for this instance volume"
            );
            return Ok(());
        };
        let digest = format!("{:x}", Sha256::digest(script.as_bytes()));
        let wrapper = r#"umask 077
test ! -L .enclo-init
mkdir -p .enclo-init
test ! -L .enclo-init/central
test ! -L .enclo-init/central.tmp
if [ "$1" = rerun ]; then rm -f .enclo-init/central; fi
if [ -f .enclo-init/central ]; then
    if [ "$(cat .enclo-init/central)" != "$3" ]; then
        printf '%s\n' 'Instance volume initialization changed; keeping completed state. Use enclo host volume-init HOST VOLUME --rerun to apply it.' >&2
    fi
    exit 0
fi
sh -eu -c "$2"
printf '%s' "$3" > .enclo-init/central.tmp
mv .enclo-init/central.tmp .enclo-init/central
"#;
        let mut command = podman();
        command
            .args(["exec", "--user"])
            .arg(format!("{}:{}", home.uid, home.gid))
            .arg("--env")
            .arg(format!("HOME={}", fields[5]))
            .arg("--env")
            .arg(format!("USER={}", item.account(config)))
            .arg("--env")
            .arg(format!("LOGNAME={}", item.account(config)))
            .arg("--workdir")
            .arg(&home.path)
            .arg(id)
            .args([
                "sh",
                "-eu",
                "-c",
                wrapper,
                "enclo-volume-init",
                if rerun { "rerun" } else { "once" },
                script,
                &digest,
            ])
            .kill_on_drop(true)
            .stdin(Stdio::null());
        let result = tokio::time::timeout(
            Duration::from_secs(item.init.timeout_secs.0.get().into()),
            command.output(),
        )
        .await;
        let output = match result {
            Ok(Ok(out)) if out.status.success() => out,
            other => {
                // Killing a Podman exec client does not reliably stop its target
                // process. Stop the machine to prevent timed-out init continuing.
                let stopped = output(podman().args(["stop", id])).await;
                if let Err(error) = stopped {
                    bail!("instance volume initialization failed and stopping the machine failed: {error:#}");
                }
                match other {
                    Err(_) => bail!("instance volume initialization timed out; container stopped; no checkpoint saved"),
                    Ok(Err(error)) => return Err(error).context("instance volume initialization failed; container stopped"),
                    Ok(Ok(out)) => bail!("instance volume initialization failed ({}); container stopped; no checkpoint saved:\n{}", out.status, String::from_utf8_lossy(&out.stderr)),
                }
            }
        };
        if !output.stdout.is_empty() {
            eprint!("{}", String::from_utf8_lossy(&output.stdout));
        }
        if !output.stderr.is_empty() {
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
        }
        Ok(())
    }
    pub(super) async fn prepare_instance_volumes(
        &self,
        config: &Config,
        specs: &[InstanceVolumeSpec],
    ) -> Result<()> {
        for (item, spec) in config.volume_configs().iter().zip(specs) {
            self.prepare_volume(config, item, &spec.mount).await?;
        }
        Ok(())
    }
    pub(super) async fn initialize_instance_volumes(
        &self,
        config: &Config,
        specs: &[InstanceVolumeSpec],
        value: &serde_json::Value,
    ) -> Result<()> {
        for (item, spec) in config.volume_configs().iter().zip(specs) {
            self.initialize_volume(config, item, &spec.mount, value, false)
                .await?;
        }
        Ok(())
    }
    pub async fn home_init(&self, rerun: bool) -> Result<Endpoint> {
        self.volume_init("home", rerun).await
    }
    pub async fn volume_init(&self, name: &str, rerun: bool) -> Result<Endpoint> {
        let config = self.config()?;
        let item = config
            .volume_configs()
            .into_iter()
            .find(|item| item.name == name)
            .context("instance volume is not configured")?;
        let _lock = self.lock().await?;
        let value = self
            .inspect()
            .await?
            .context("container does not exist; start it first")?;
        ensure!(
            value["State"]["Running"] == true,
            "container is stopped; start it first"
        );
        let revision = format!("{:x}", Sha256::digest(serde_json::to_vec(&config)?));
        ensure!(
            value["Config"]["Labels"]["io.enclo.config"] == revision,
            "container configuration changed; recreate before initializing its volumes"
        );
        let specs = self.plan_instance_volumes(&config, Some(&value)).await?;
        let spec = specs.iter().find(|spec| spec.name == name).unwrap();
        self.initialize_volume(&config, &item, &spec.mount, &value, rerun)
            .await?;
        self.endpoint(&value)
    }
}

//! Replace supervisors with the current executable, retaining their profiles.
use super::supervisor::{request, start};
use super::*;

pub struct Candidate {
    pub profile: PathBuf,
    pub target: String,
    pub config: Option<PathBuf>,
}

pub struct RunningServices {
    profiles: Vec<PathBuf>,
    // Prevent session-triggered recovery while the machine is being replaced.
    _locks: Vec<File>,
}

async fn startup_lock(path: &Path, root: Option<&Path>) -> Result<File> {
    let runtime = Runtime::resolve(path, root)?;
    crate::connection_runtime::prepare(&runtime.dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(runtime.dir.join("ensure.lock"))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        ensure!(
            error.kind() == std::io::ErrorKind::WouldBlock,
            "lock services startup: {error}"
        );
        ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for services startup"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn stop_and_wait(path: &Path, root: Option<&Path>) -> Result<()> {
    request(path, root, "stop").await?;
    // The stop acknowledgement precedes final cleanup and releasing the lock.
    let runtime = Runtime::resolve(path, root)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(runtime.dir.join("supervisor-lock"))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        ensure!(
            error.kind() == std::io::ErrorKind::WouldBlock,
            "wait for supervisor shutdown: {error}"
        );
        ensure!(
            tokio::time::Instant::now() < deadline,
            "supervisor shutdown timed out"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn restart(
    path: &Path,
    root: Option<&Path>,
    config_root: &Path,
    state_root: Option<&Path>,
    timeout: Duration,
) -> Result<serde_json::Value> {
    let path =
        crate::connection_runtime::profile_path(path).context("resolve connection profile")?;
    ConnectionProfile::load(&path)?;
    let _lock = startup_lock(&path, root).await?;
    if request(&path, root, "status").await?["supervisor_running"] == true {
        stop_and_wait(&path, root).await?;
    }
    start(&path, root, config_root, state_root, timeout, false).await
}

impl RunningServices {
    /// Discover live owners from runtime status, including explicit profiles
    /// outside the configuration directory. Never start inactive connections.
    /// Running supervisors, with the SSH target and OpenSSH config each uses.
    pub async fn candidates(root: Option<&Path>) -> Result<Vec<Candidate>> {
        let mut found = Vec::new();
        let mut names = crate::connection_runtime::discover(root)?;
        names.sort();
        for name in names {
            let address = PathBuf::from(format!("{name}.toml"));
            let status = request(&address, root, "status").await?;
            if status["supervisor_running"] != true {
                continue;
            }
            let (Some(target), Some(profile)) =
                (status["target"].as_str(), status["profile"].as_str())
            else {
                continue;
            };
            let profile = PathBuf::from(profile);
            let config = ConnectionProfile::load(&profile)
                .ok()
                .and_then(|p| p.target.config);
            found.push(Candidate {
                profile,
                target: target.to_string(),
                config,
            });
        }
        Ok(found)
    }
    /// Lock and take over the chosen supervisors, skipping any whose target
    /// changed since it was chosen.
    pub async fn for_candidates(chosen: Vec<Candidate>, root: Option<&Path>) -> Result<Self> {
        let mut profiles = Vec::new();
        let mut locks = Vec::new();
        for candidate in chosen {
            let path = candidate.profile;
            ConnectionProfile::load(&path)
                .with_context(|| format!("cannot restore services for {}", path.display()))?;
            let lock = startup_lock(&path, root).await?;
            let status = request(&path, root, "status").await?;
            if status["supervisor_running"] == true
                && status["target"].as_str() == Some(candidate.target.as_str())
            {
                profiles.push(path);
                locks.push(lock);
            }
        }
        Ok(Self {
            profiles,
            _locks: locks,
        })
    }
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
    pub async fn stop(&self, root: Option<&Path>) -> Result<()> {
        for path in &self.profiles {
            stop_and_wait(path, root).await.with_context(|| {
                format!(
                    "could not stop services for {}; container operation aborted",
                    path.display()
                )
            })?;
        }
        Ok(())
    }
    pub async fn restore(
        &self,
        root: Option<&Path>,
        config_root: &Path,
        state_root: Option<&Path>,
    ) -> Result<()> {
        let mut errors = Vec::new();
        for path in &self.profiles {
            if let Err(error) = start(
                path,
                root,
                config_root,
                state_root,
                Duration::from_secs(600),
                false,
            )
            .await
            {
                errors.push(format!("{}: {error:#}", path.display()));
            }
        }
        ensure!(
            errors.is_empty(),
            "container is running, but services could not be restored:\n{}",
            errors.join("\n")
        );
        Ok(())
    }
}

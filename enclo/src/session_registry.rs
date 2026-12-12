//! A local session registry independent of service supervisors and host daemons.
//! Each session owner serves its own control socket. Directory discovery plus a
//! live status handshake replaces PID files and a mandatory background manager.
use anyhow::{ensure, Context, Result};
use rand_core::RngCore;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub target: String,
    pub owner_pid: u32,
    pub started_at: u64,
    /// OpenSSH config file the session's target was resolved with, if any.
    /// Lets host lifecycle checks resolve aliases (`ssh -G`) exactly as the
    /// session did. Absent for owners that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_config: Option<PathBuf>,
}

/// A registry entry whose owner could not be queried: it timed out, answered
/// with invalid data, or the registry itself could not be read. Its target is
/// unknown, so callers must not assume it is inactive.
#[derive(Debug, Serialize)]
pub struct UnreadableSession {
    pub connection: String,
    /// Absent when the connection's whole registry could not be read.
    pub id: Option<String>,
    pub error: String,
}
impl std::fmt::Display for UnreadableSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.id {
            Some(id) => write!(f, "sessions/{}/{id}: {}", self.connection, self.error),
            None => write!(f, "sessions/{}: {}", self.connection, self.error),
        }
    }
}

/// Live sessions plus the entries that could not be confirmed either way.
#[derive(Default)]
pub struct Listing {
    pub sessions: Vec<ConnectionSession>,
    pub unreadable: Vec<UnreadableSession>,
}
impl Listing {
    fn warn(&self) {
        for entry in &self.unreadable {
            eprintln!("Warning: could not query session owner: {entry}");
        }
    }
}

pub struct Registry {
    dir: PathBuf,
}
impl Registry {
    /// Stable by connection name across edits and restarts. Listing sessions
    /// does not parse the profile or require its services to be available.
    pub fn resolve(profile: &Path, root: Option<&Path>) -> Result<Self> {
        let dir = crate::connection_runtime::directory(profile, root)?.join("sessions");
        Ok(Self { dir })
    }
    fn validate_dir(&self) -> Result<()> {
        let meta = fs::symlink_metadata(&self.dir)?;
        ensure!(
            meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "session registry must be owned by you with mode 0700"
        );
        Ok(())
    }
    fn path(&self, id: &str) -> Result<PathBuf> {
        ensure!(valid_id(id), "invalid session ID");
        Ok(self.dir.join(id))
    }
    pub fn register(&self, target: String) -> Result<Registration> {
        self.register_with_config(target, None)
    }
    /// Register a session, recording the OpenSSH config its target used.
    pub fn register_with_config(
        &self,
        target: String,
        ssh_config: Option<PathBuf>,
    ) -> Result<Registration> {
        crate::connection_runtime::prepare(self.dir.parent().unwrap())?;
        match fs::DirBuilder::new().mode(0o700).create(&self.dir) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        self.validate_dir()?;
        let mut random = [0u8; 16];
        rand_core::OsRng.fill_bytes(&mut random);
        let id = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = self.path(&id)?;
        let listener = UnixListener::bind(&path)?;
        Ok(Registration {
            listener,
            path,
            info: SessionInfo {
                id,
                target,
                owner_pid: std::process::id(),
                started_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                ssh_config,
            },
        })
    }
    /// Live sessions; entries whose owner could not be queried are skipped
    /// with a warning on stderr. Use [`Registry::list_detailed`] to act on them.
    pub async fn list(&self) -> Result<Vec<SessionInfo>> {
        let (sessions, unreadable) = self.list_detailed().await?;
        for (id, error) in unreadable {
            eprintln!("Warning: could not query session owner {id}: {error}");
        }
        Ok(sessions)
    }
    /// Live sessions and, separately, `(id, error)` for each entry whose owner
    /// did not answer correctly. One slow or broken owner never hides the others.
    pub async fn list_detailed(&self) -> Result<(Vec<SessionInfo>, Vec<(String, String)>)> {
        match self.validate_dir() {
            Ok(()) => (),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(Default::default())
            }
            Err(e) => return Err(e),
        }
        let mut sessions = Vec::new();
        let mut unreadable = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&id) {
                continue;
            }
            match self.request(&id, b'I').await {
                Ok(bytes) if bytes.is_empty() => (),
                Ok(bytes) => match serde_json::from_slice::<SessionInfo>(&bytes) {
                    Ok(info) if info.id == id => sessions.push(info),
                    Ok(_) => unreadable.push((id, "session identity mismatch".into())),
                    Err(error) => unreadable.push((id, format!("invalid session status: {error}"))),
                },
                // A killed owner can leave a socket inode behind. Never infer
                // liveness from it or use its recorded PID to signal anything.
                Err(e)
                    if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                        matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::ConnectionRefused
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::UnexpectedEof
                        )
                    }) => {}
                Err(e) => unreadable.push((id, format!("{e:#}"))),
            }
        }
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        unreadable.sort();
        Ok((sessions, unreadable))
    }
    pub async fn stop(&self, id: &str) -> Result<()> {
        self.validate_dir()?;
        let reply = self
            .request(id, b'S')
            .await
            .context("session owner unavailable or termination unconfirmed")?;
        ensure!(
            reply == b"OK",
            "session termination failed: {}",
            String::from_utf8_lossy(&reply)
        );
        Ok(())
    }
    async fn request(&self, id: &str, request: u8) -> Result<Vec<u8>> {
        let path = self.path(id)?;
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut stream = UnixStream::connect(path).await?;
            stream.write_all(&[request]).await?;
            let mut response = Vec::new();
            (&mut stream).take(8193).read_to_end(&mut response).await?;
            ensure!(response.len() <= 8192, "session response too large");
            Ok(response)
        })
        .await
        .context("session owner did not respond")?
    }
}
#[derive(Serialize)]
pub struct ConnectionSession {
    pub connection: String,
    #[serde(flatten)]
    pub session: SessionInfo,
}

/// Live sessions of every connection; unreadable entries are skipped with a
/// warning on stderr. Use [`list_all_detailed`] where they matter.
pub async fn list_all(root: Option<&Path>) -> Result<Vec<ConnectionSession>> {
    let listing = list_all_detailed(root).await?;
    listing.warn();
    Ok(listing.sessions)
}

/// Every connection's live sessions plus the entries that could not be read.
/// Fails only when the runtime directory itself cannot be enumerated.
pub async fn list_all_detailed(root: Option<&Path>) -> Result<Listing> {
    let mut listing = Listing::default();
    for name in crate::connection_runtime::discover(root)? {
        let profile = PathBuf::from(format!("{name}.toml"));
        let result = match Registry::resolve(&profile, root) {
            Ok(registry) => registry.list_detailed().await,
            Err(error) => Err(error),
        };
        match result {
            Ok((sessions, unreadable)) => {
                listing
                    .sessions
                    .extend(sessions.into_iter().map(|session| ConnectionSession {
                        connection: name.clone(),
                        session,
                    }));
                listing
                    .unreadable
                    .extend(unreadable.into_iter().map(|(id, error)| UnreadableSession {
                        connection: name.clone(),
                        id: Some(id),
                        error,
                    }));
            }
            Err(error) => listing.unreadable.push(UnreadableSession {
                connection: name.clone(),
                id: None,
                error: format!("{error:#}"),
            }),
        }
    }
    Ok(listing)
}

pub async fn stop_by_id(id: &str, root: Option<&Path>) -> Result<()> {
    ensure!(valid_id(id), "invalid session ID");
    let listing = list_all_detailed(root).await?;
    if let Some(entry) = listing
        .unreadable
        .iter()
        .find(|entry| entry.id.as_deref() == Some(id))
    {
        anyhow::bail!("session owner did not answer: {entry}");
    }
    let found: Vec<_> = listing
        .sessions
        .into_iter()
        .filter(|s| s.session.id == id)
        .collect();
    if found.len() != 1 {
        let mut message = format!(
            "expected one live session for ID {id}, found {}",
            found.len()
        );
        for entry in &listing.unreadable {
            message.push_str(&format!("\nunreadable: {entry}"));
        }
        anyhow::bail!(message);
    }
    let profile = PathBuf::from(format!("{}.toml", found[0].connection));
    Registry::resolve(&profile, root)?.stop(id).await
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

pub struct Registration {
    listener: UnixListener,
    path: PathBuf,
    pub info: SessionInfo,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
impl Registration {
    /// Status is handled here; termination is acknowledged by the session owner
    /// only after it has closed and reaped its SSH child.
    pub async fn next_request(&self) -> Result<Option<StopReply>> {
        let (mut stream, _) = self.listener.accept().await?;
        tokio::time::timeout(Duration::from_secs(1), async {
            match stream.read_u8().await? {
                b'I' => {
                    stream.write_all(&serde_json::to_vec(&self.info)?).await?;
                    Ok(None)
                }
                b'S' => Ok(Some(StopReply(stream))),
                _ => {
                    stream.write_all(b"unknown request").await?;
                    Ok(None)
                }
            }
        })
        .await
        .context("incomplete session request")?
    }
}
pub struct StopReply(UnixStream);
impl StopReply {
    pub async fn confirm(&mut self) -> Result<()> {
        self.0.write_all(b"OK").await?;
        self.0.shutdown().await?;
        Ok(())
    }
    pub async fn reject(&mut self, error: &str) -> Result<()> {
        self.0.write_all(error.as_bytes()).await?;
        self.0.shutdown().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_ids_cannot_escape_registry() {
        for id in [
            "../control",
            "",
            "/tmp/session",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert!(!valid_id(id));
        }
        assert!(valid_id("0123456789abcdef0123456789abcdef"));
    }
}

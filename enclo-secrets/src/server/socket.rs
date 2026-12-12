use crate::access::AccessPolicy;
use crate::config::Config;
use crate::store::StoreStack;
use enclo_backend_protocol::{codec, Request, Response, ResponseResult};
use std::{path::PathBuf, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, BufWriter},
    net::{UnixListener, UnixStream},
    sync::{Notify, RwLock, Semaphore},
};

/// Longest request line accepted, including the newline.
pub const MAX_REQUEST_LINE: usize = 64 * 1024;
/// Most client connections served at once. Further connections wait in the
/// listen backlog until a slot frees.
pub const MAX_CONNECTIONS: usize = 64;

pub fn prepare_private_parent(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let metadata = std::fs::symlink_metadata(parent)?;
    anyhow::ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "private store socket must be in an owner-only directory"
    );
    Ok(())
}

pub async fn run(
    socket_path: PathBuf,
    store: Arc<StoreStack>,
    config: Arc<RwLock<Arc<Config>>>,
    shutdown: Arc<Notify>,
    trusted: bool,
) -> anyhow::Result<()> {
    if trusted {
        prepare_private_parent(&socket_path)?;
    }
    let _ = tokio::fs::remove_file(&socket_path).await;

    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| anyhow::anyhow!("failed to bind {}: {e}", socket_path.display()))?;

    if trusted {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }
    tracing::info!("socket listening on {}", socket_path.display());

    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let permit = tokio::select! {
            permit = Arc::clone(&slots).acquire_owned() => permit.expect("semaphore never closes"),
            _ = shutdown.notified() => break,
        };
        tokio::select! {
            result = listener.accept() => {
                match result {
                    Ok((stream, _)) => {
                        let store = Arc::clone(&store);
                        let config = Arc::clone(&config);
                        tokio::spawn(async move {
                            handle_connection(stream, store, config, trusted).await;
                            drop(permit);
                        });
                    }
                    Err(e) => {
                        tracing::warn!("socket accept error: {e}");
                        continue;
                    }
                }
            }

            _ = shutdown.notified() => {
                break;
            }
        }
    }

    let _ = tokio::fs::remove_file(&socket_path).await;
    Ok(())
}

async fn handle_connection(
    stream: UnixStream,
    store: Arc<StoreStack>,
    config: Arc<RwLock<Arc<Config>>>,
    trusted: bool,
) {
    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut writer = BufWriter::new(writer);
    let mut line = Vec::new();

    loop {
        line.clear();
        match read_bounded_line(&mut reader, &mut line).await {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                tracing::warn!(error = %error, "closing socket client");
                break;
            }
        }

        let req: Request = match serde_json::from_slice(line.trim_ascii_end()) {
            Ok(r) => r,
            Err(_) => break,
        };

        if let Err(error) = crate::store::validate_secret_name(&req.name) {
            tracing::warn!(error, "rejecting malformed secret name");
            let resp = Response { id: req.id, result: ResponseResult::NotFound };
            let Ok(bytes) = codec::encode(&resp) else { break };
            if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
                break;
            }
            continue;
        }

        let policy = {
            let cfg = config.read().await;
            AccessPolicy::new(&cfg.secrets.access)
        };

        let permitted = trusted
            || match &policy {
                Ok(policy) => policy.is_permitted(&req.name),
                Err(error) => {
                    tracing::error!(error = %error, "invalid access policy; denying request");
                    false
                }
            };
        let result = if permitted {
            let r = store.get(&req.name).await;
            match &r {
                ResponseResult::Ok { .. } => {
                    tracing::info!(secret = req.name.as_str(), "secret served via socket")
                }
                ResponseResult::NotFound => {
                    tracing::warn!(secret = req.name.as_str(), "secret not found")
                }
                ResponseResult::Error { error } => {
                    tracing::error!(secret = req.name.as_str(), error, "error fetching secret")
                }
            }
            r
        } else {
            tracing::warn!(
                secret = req.name.as_str(),
                "socket secret request denied by access policy"
            );
            ResponseResult::NotFound
        };

        let container_result = if trusted {
            result
        } else {
            match result {
                ResponseResult::Ok { value, expires_at } => {
                    ResponseResult::Ok { value, expires_at }
                }
                ResponseResult::NotFound | ResponseResult::Error { .. } => ResponseResult::NotFound,
            }
        };

        let resp = Response {
            id: req.id,
            result: container_result,
        };

        let bytes = match codec::encode(&resp) {
            Ok(b) => b,
            Err(_) => break,
        };

        if writer.write_all(&bytes).await.is_err() {
            break;
        }
        if writer.flush().await.is_err() {
            break;
        }
    }
}

/// Reads one newline-terminated line of at most [`MAX_REQUEST_LINE`] bytes.
/// Returns `Ok(false)` at a clean end of stream.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> std::io::Result<bool> {
    let n =
        (&mut *reader)
        .take(MAX_REQUEST_LINE as u64)
        .read_until(b'\n', line)
        .await?;
    if n == 0 {
        return Ok(false);
    }
    if line.last() != Some(&b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            if n >= MAX_REQUEST_LINE { "request line too long" } else { "truncated request" },
        ));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn request_lines_are_bounded() {
        let mut ok = &b"{}\n"[..];
        let mut line = Vec::new();
        assert!(read_bounded_line(&mut ok, &mut line).await.unwrap());

        let long = vec![b'a'; MAX_REQUEST_LINE + 10];
        let mut reader = &long[..];
        line.clear();
        let error = read_bounded_line(&mut reader, &mut line).await.unwrap_err();
        assert_eq!(error.to_string(), "request line too long");
        assert_eq!(line.len(), MAX_REQUEST_LINE);

        let mut exact = vec![b'a'; MAX_REQUEST_LINE - 1];
        exact.push(b'\n');
        let mut reader = &exact[..];
        line.clear();
        assert!(read_bounded_line(&mut reader, &mut line).await.unwrap());
    }
}

//! One active connection per target: a target is a machine plus a remote user.
//!
//! A connection that runs the target client claims its target by holding
//! `~/.local/state/enclo/owner.lock` there for the life of its service
//! transport (`enclo service-hold`, run over the SSH master). The kernel
//! releases the lock however the transport ends, so a dead connection never
//! keeps the target. Before connecting, supervisors on this computer are also
//! checked, for a fast and clear refusal; the target's lock stays the authority.
use super::*;
use rand_core::RngCore;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// `user@hostname:port` as OpenSSH resolves the profile's target, so two
/// aliases for one machine and user compare equal.
pub async fn identity(profile: &ConnectionProfile) -> Result<String> {
    let mut cmd = Command::new("ssh");
    if let Some(config) = &profile.target.config {
        cmd.arg("-F").arg(config);
    }
    cmd.arg("-G").arg(&profile.target.ssh);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .context("resolve the SSH target: timed out")?
        .context("resolve the SSH target; ensure OpenSSH is available on PATH")?;
    ensure!(
        output.status.success(),
        "resolve the SSH target {}: {}",
        profile.target.ssh,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse_identity(&String::from_utf8_lossy(&output.stdout))
        .with_context(|| format!("resolve the SSH target {}", profile.target.ssh))
}

fn parse_identity(config: &str) -> Result<String> {
    let field = |name: &str| {
        config.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            (key == name).then(|| value.trim().to_owned())
        })
    };
    let user = field("user").context("ssh -G printed no user")?;
    let host = field("hostname").context("ssh -G printed no hostname")?;
    let port = field("port").context("ssh -G printed no port")?;
    Ok(format!("{user}@{}:{port}", host.to_ascii_lowercase()))
}

/// Refuse to start when another supervisor on this computer already serves
/// the same target, or with `replace` stop it through its normal stop path
/// (its sessions keep running). Supervisors that don't answer quickly are left
/// to the target's lock.
pub async fn check_local(runtime: &Runtime, identity: &str, replace: bool) -> Result<()> {
    let Some(connections) = runtime.dir.parent() else {
        return Ok(());
    };
    let Ok(entries) = fs::read_dir(connections) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == runtime.dir {
            continue;
        }
        let socket = path.join("supervisor.sock");
        let Some(status) = request(&socket, "status", Duration::from_secs(3)).await else {
            continue;
        };
        if status["supervisor_running"] == true
            && status["claims_target"] == true
            && status["target_identity"].as_str() == Some(identity)
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            if replace {
                eprintln!("Stopping connection {name}, which serves the same target");
                ensure!(
                    request(&socket, "stop", Duration::from_secs(120))
                        .await
                        .is_some_and(|s| s["supervisor_running"] == false),
                    "could not stop connection `{name}`, which serves the same target"
                );
                continue;
            }
            bail!(
                "{}",
                in_use(
                    &name,
                    "this computer",
                    None,
                    status["target"].as_str().unwrap_or(identity),
                )
            );
        }
    }
    Ok(())
}

async fn request(socket: &Path, operation: &str, timeout: Duration) -> Option<serde_json::Value> {
    tokio::time::timeout(timeout, async {
        let mut stream = UnixStream::connect(socket).await.ok()?;
        stream.write_all(operation.as_bytes()).await.ok()?;
        stream.shutdown().await.ok()?;
        let mut bytes = Vec::new();
        (&mut stream)
            .take(1024 * 1024)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        let reply: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        Some(reply["status"].clone())
    })
    .await
    .ok()
    .flatten()
}

fn in_use(connection: &str, computer: &str, started: Option<u64>, target: &str) -> String {
    let since = started
        .and_then(|started| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some(format!(
                ", started {} ago",
                age(now.saturating_sub(started))
            ))
        })
        .unwrap_or_default();
    format!(
        "{target} is in use by connection `{connection}` from {computer}{since}; \
         {IN_USE}; stop that connection first or use --replace"
    )
}

/// Part of every refusal, so the command line can offer to replace the owner.
const IN_USE: &str = "only one connection can be active on a target";
pub fn is_in_use(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains(IN_USE)
}

fn age(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

/// This computer's name, as shown to other connections refused by our claim.
fn computer() -> String {
    let mut buf = [0u8; 256];
    let name = if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    };
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() {
        "an unnamed computer".into()
    } else {
        name
    }
}

/// The claim on the target, held by a remote `enclo service-hold` session over
/// the service transport. Closing its stdin releases the claim.
pub struct Holder {
    child: Child,
    stdin: Option<tokio::process::ChildStdin>,
    /// Set when the remote holder reports that another connection replaced us.
    replaced: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl Holder {
    pub async fn acquire(
        runtime: &Runtime,
        target: &str,
        client: &str,
        connection: &str,
        replace: bool,
    ) -> Result<Self> {
        let start = format!("{:016x}", rand_core::OsRng.next_u64());
        let mut cmd = runtime.session_command();
        cmd.arg(target).arg(format!(
            "exec {} service-hold {} {} {}{}",
            quote(client),
            quote(connection),
            quote(&computer()),
            quote(&start),
            if replace { " --replace" } else { "" }
        ));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().context("claim the target")?;
        let stdin = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        // Replacing waits for the old owner to leave, which takes longer.
        let read = tokio::time::timeout(Duration::from_secs(60), stdout.read_line(&mut line)).await;
        let reply: Option<serde_json::Value> = serde_json::from_str(line.trim()).ok();
        match reply.as_ref().and_then(|r| r["status"].as_str()) {
            Some("held") => {
                let replaced = std::sync::Arc::new(std::sync::Mutex::new(None));
                let report = replaced.clone();
                tokio::spawn(async move {
                    let mut line = String::new();
                    while matches!(stdout.read_line(&mut line).await, Ok(n) if n > 0) {
                        if let Ok(reply) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                            if reply["status"] == "replaced" {
                                *report.lock().unwrap() = Some(replaced_by(&reply["by"]));
                            }
                        }
                        line.clear();
                    }
                });
                Ok(Self {
                    child,
                    stdin,
                    replaced,
                })
            }
            Some("busy") => {
                let owner = &reply.as_ref().unwrap()["owner"];
                bail!(
                    "{}",
                    in_use(
                        owner["connection"].as_str().unwrap_or("unknown"),
                        owner["computer"].as_str().unwrap_or("an unknown computer"),
                        owner["started"].as_u64(),
                        target,
                    )
                )
            }
            _ => {
                drop(stdin);
                let _ = child.start_kill();
                let output = child.wait_with_output().await;
                let stderr = output
                    .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                    .unwrap_or_default();
                if read.is_err() {
                    bail!("claiming the target timed out: {stderr}");
                }
                bail!("could not claim the target: {stderr}")
            }
        }
    }

    /// Why the claim ended, once it has: replaced by another connection, or lost
    /// with the transport.
    pub fn ended(&mut self) -> Option<String> {
        if !matches!(self.child.try_wait(), Ok(Some(_)) | Err(_)) {
            return None;
        }
        // The replacement notice precedes the holder's exit on the same pipe.
        for _ in 0..20 {
            if let Some(reason) = self.replaced.lock().unwrap().clone() {
                return Some(reason);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Some("the claim on the target ended; reload to reconnect".into())
    }
    /// Resolves when the remote claim ends without being released.
    pub async fn lost(&mut self) -> ExitStatus {
        self.child
            .wait()
            .await
            .unwrap_or_else(|_| std::os::unix::process::ExitStatusExt::from_raw(1))
    }

    /// Release the claim: closing stdin lets the remote holder withdraw its
    /// record before exiting.
    pub async fn release(mut self) {
        drop(self.stdin.take());
        if tokio::time::timeout(Duration::from_secs(3), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}

fn replaced_by(by: &serde_json::Value) -> String {
    format!(
        "replaced by connection `{}` from {}; start this connection with --replace to take the target back",
        by["connection"].as_str().unwrap_or("unknown"),
        by["computer"].as_str().unwrap_or("an unknown computer"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_comes_from_resolved_user_host_and_port() {
        let config =
            "host dev\nuser alice\nhostname Example.COM\nport 2222\nidentityfile ~/.ssh/id\n";
        assert_eq!(parse_identity(config).unwrap(), "alice@example.com:2222");
        assert!(parse_identity("user alice\nport 22\n").is_err());
    }

    #[test]
    fn refusal_names_the_owner_and_its_age() {
        let message = in_use("work", "laptop", Some(0), "dev");
        assert!(message.starts_with("dev is in use by connection `work` from laptop, started "));
        assert!(message.contains("stop that connection first or use --replace"));
        assert!(is_in_use(&anyhow::anyhow!("{message}").context("start")));
        assert!(!is_in_use(&anyhow::anyhow!("SSH target is not accessible")));
        assert_eq!(
            replaced_by(&serde_json::json!({"connection": "b", "computer": "desk"})),
            "replaced by connection `b` from desk; start this connection with --replace to take the target back"
        );
        assert_eq!(age(59), "59s");
        assert_eq!(age(3 * 3600 + 120), "3h 2m");
        assert_eq!(age(2 * 86400 + 3600), "2d 1h");
    }
}

//! List registrations through the selected service control socket.
use anyhow::{bail, Context, Result};
use enclo::connection_runtime;
use std::{io::ErrorKind, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

async fn query(path: &Path) -> Result<String> {
    let mut socket = match UnixStream::connect(path).await {
        Ok(socket) => socket,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            return Ok(String::new());
        }
        Err(e) => return Err(e.into()),
    };
    socket.write_all(b"{\"op\":\"list\"}\n").await?;
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).await?;
    let reply: serde_json::Value = serde_json::from_str(&line)?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    Ok(reply["output"]
        .as_str()
        .context("missing registry output")?
        .to_owned())
}

pub(super) async fn list(
    selected: Option<&str>,
    root: Option<&Path>,
    socket: &str,
    columns: &str,
) -> Result<()> {
    if let Some(name) = selected {
        enclo::profiles::validate_name(name)?;
    }
    let directory = connection_runtime::connections_dir(root);
    let mut errors = Vec::new();
    println!("CONNECTION\t{columns}");
    for name in connection_runtime::discover(root)? {
        if selected.is_some_and(|filter| filter != name) {
            continue;
        }
        let path = directory.join(&name).join(socket);
        let result = tokio::time::timeout(Duration::from_secs(5), query(&path))
            .await
            .context("registry timed out")
            .and_then(|reply| reply);
        match result {
            Ok(output) => {
                for row in output.lines() {
                    println!("{name}\t{row}");
                }
            }
            Err(error) => errors.push(format!("{name}: {error:#}")),
        }
    }
    anyhow::ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
};

/// Send a registration request and keep a foreground lease alive until disconnect.
pub fn registration(action: &impl Serialize, leased: bool, key: &str, service: &str) -> Result<()> {
    let path = std::env::var_os(key)
        .with_context(|| format!("{service} is unavailable on the selected connection"))?;
    let mut socket =
        UnixStream::connect(path).with_context(|| format!("connect to {service} service"))?;
    serde_json::to_writer(&socket, &action)?;
    socket.write_all(b"\n")?;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let reply: serde_json::Value =
        serde_json::from_str(&line).context("host did not acknowledge registration request")?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    let output = reply["output"].as_str().context("missing service reply")?;
    if !output.is_empty() {
        println!("{output}");
        std::io::stdout().flush()?;
    }
    if leased {
        // Any byte or end of file ends the lease.
        let _ = reader.read(&mut [0])?;
        bail!("{service} lease ended; connection closed");
    }
    Ok(())
}

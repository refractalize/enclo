//! Publish HTTP services through the selected connection's host supervisor.
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::Serialize;
use std::{
    io::{BufRead, BufReader, Read, Write},
    num::NonZeroU16,
    os::unix::net::UnixStream,
};

#[derive(Parser)]
#[command(about = "Publish target-loopback HTTP services on the host")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Action {
    /// Register a site until withdrawn or connection services stop
    Publish {
        name: String,
        #[arg(long)]
        port: NonZeroU16,
    },
    /// Register a site while this command is running
    Serve {
        name: String,
        #[arg(long)]
        port: NonZeroU16,
    },
    /// Show registered sites, ports, lifetimes and URLs
    List,
    /// Withdraw a persistent site
    Unpublish { name: String },
}
fn main() -> Result<()> {
    let action = Cli::parse().command;
    let path = std::env::var_os("ENCLO_WEB_SOCKET")
        .context("web publishing is unavailable on the selected connection")?;
    let mut socket = UnixStream::connect(path).context("connect to web publishing service")?;
    serde_json::to_writer(&socket, &action)?;
    socket.write_all(b"\n")?;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let reply: serde_json::Value =
        serde_json::from_str(&line).context("host did not acknowledge publication request")?;
    if let Some(error) = reply["error"].as_str() {
        bail!("{error}");
    }
    let output = reply["output"]
        .as_str()
        .context("missing web service reply")?;
    if !output.is_empty() {
        println!("{output}");
        std::io::stdout().flush()?;
    }
    if matches!(action, Action::Serve { .. }) {
        reader.read(&mut [0])?;
        bail!("web publication lease ended; connection closed");
    }
    Ok(())
}

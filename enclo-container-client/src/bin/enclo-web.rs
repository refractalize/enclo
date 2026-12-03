//! Publish HTTP services through the selected connection's host supervisor.
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde::Serialize;
use std::num::NonZeroU16;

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
    enclo_container_client::registration(
        &action,
        matches!(action, Action::Serve { .. }),
        "ENCLO_WEB_SOCKET",
        "web publication",
    )
}

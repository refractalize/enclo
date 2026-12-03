use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use std::num::NonZeroU16;

#[derive(Parser)]
#[command(about = "Forward host loopback TCP ports to this target")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Args, Serialize)]
struct Ports {
    /// TCP port on target localhost
    port: NonZeroU16,
    /// Host loopback port (defaults to the target port)
    #[arg(long)]
    host_port: Option<NonZeroU16>,
}

#[derive(Subcommand, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Action {
    /// Open a tunnel until stopped or the supervisor exits
    Start(Ports),
    /// Hold a tunnel while this command runs
    Serve(Ports),
    /// List host addresses, target ports and lifetimes
    List,
    /// Release a persistent tunnel
    Stop {
        #[arg(long)]
        host_port: NonZeroU16,
    },
}

fn main() -> Result<()> {
    let action = Cli::parse().command;
    enclo_container_client::registration(
        &action,
        matches!(action, Action::Serve(_)),
        "ENCLO_TUNNEL_SOCKET",
        "tunnel",
    )
}

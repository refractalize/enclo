mod aws;
mod codex;
mod config;
mod get;
mod proxy;
mod run;
mod services;
mod shim;
mod util;

use clap::{Parser, Subcommand};
use std::{ffi::OsString, path::PathBuf};

use enclo_backend_protocol::DEFAULT_SECRETS_SOCKET;

fn default_socket() -> PathBuf {
    std::env::var_os("ENCLO_SECRETS_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SECRETS_SOCKET))
}

#[derive(Parser)]
#[command(
    name = "enclo",
    about = "enclo container client",
    after_help = "Installed components provide additional commands, including web and tunnel. Run enclo COMMAND --help for options."
)]
struct Cli {
    /// Select active services installed for this user (defaults to the only active connection)
    #[arg(long, global = true)]
    connection: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(external_subcommand)]
    External(Vec<OsString>),
    /// Print AWS credential_process JSON using the host credentials provider
    AwsCredentials {
        /// AWS credentials profile to retrieve
        profile: String,
        /// Path to the enclo-secrets Unix socket
        #[arg(long, short = 's')]
        socket: Option<PathBuf>,
    },
    #[command(hide = true)]
    ServiceInstall { name: String },
    #[command(hide = true)]
    ServiceRemove { name: String, generation: PathBuf },
    /// Claim the target for a connection until stdin closes.
    #[command(hide = true)]
    ServiceHold {
        name: String,
        computer: String,
        start: String,
        /// Take the target over from its current owner.
        #[arg(long)]
        replace: bool,
    },
    /// Prepare a provider to authenticate through the host proxy
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Fetch one or more secrets and print them as a JSON object to stdout
    Get {
        /// Path to the enclo-secrets Unix socket
        #[arg(long, short = 's')]
        socket: Option<PathBuf>,

        /// Path to the client config file (default: $XDG_CONFIG_HOME/enclo/client.toml)
        #[arg(long, short = 'c')]
        config: Option<PathBuf>,

        /// Secret group(s) to fetch; may be comma-separated or repeated
        #[arg(long, short = 'g')]
        group: Vec<String>,

        /// Print secrets as shell export statements for use with eval
        #[arg(long)]
        env: bool,

        /// Secret names to retrieve
        names: Vec<String>,
    },

    /// Fetch secrets and run a command with them set as environment variables
    Run {
        /// Path to the enclo-secrets Unix socket
        #[arg(long, short = 's')]
        socket: Option<PathBuf>,

        /// Path to the client config file (default: $XDG_CONFIG_HOME/enclo/client.toml)
        #[arg(long, short = 'c')]
        config: Option<PathBuf>,

        /// Secret group(s) to fetch; may be comma-separated or repeated
        #[arg(long, short = 'g')]
        group: Vec<String>,

        /// Secret names to fetch and export as environment variables
        names: Vec<String>,

        /// Command and arguments to run
        #[arg(required = true, last = true)]
        cmd: Vec<String>,
    },

    /// Run a command with HTTP_PROXY/HTTPS_PROXY set from $ENCLO_PROXY
    Proxy {
        /// Print proxy env vars as shell export statements for use with eval
        #[arg(long)]
        env: bool,

        /// Command and arguments to run
        #[arg(required = true, last = true, conflicts_with = "env")]
        cmd: Vec<String>,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Install placeholder credentials for the native Codex provider
    Setup {
        #[arg(value_parser = ["codex"])]
        provider: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use std::os::unix::process::CommandExt;
    let argv: Vec<_> = std::env::args_os().collect();
    let invoked = std::path::Path::new(&argv[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    // Program shims are links named after the program to this binary installed
    // as enclo-proxy-shim.
    if std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .is_ok_and(|p| p.file_name() == Some(shim::BINARY.as_ref()))
    {
        anyhow::ensure!(
            shim::name_ok(invoked),
            "run {} through a link named after the program it shims",
            shim::BINARY
        );
        return shim::run(invoked, &argv[1..]);
    }
    // Secrets commands may be installed as hard links to this multicall binary.
    // The launcher passes only the command's own arguments.
    let component = invoked
        .strip_prefix("enclo-")
        .filter(|_| invoked != "enclo-container-client");
    let cli = if let Some(name) = component {
        Cli::parse_from(
            std::iter::once(argv[0].clone())
                .chain(std::iter::once(name.into()))
                .chain(argv[1..].iter().cloned()),
        )
    } else {
        let mut words = &argv[1..];
        let mut selected = None;
        if let Some(option) = words.first().and_then(|v| v.to_str()) {
            if option == "--connection" {
                selected = Some(
                    words
                        .get(1)
                        .and_then(|v| v.to_str())
                        .ok_or_else(|| anyhow::anyhow!("--connection requires a name"))?,
                );
                words = &words[2..];
            } else if let Some(name) = option.strip_prefix("--connection=") {
                selected = Some(name);
                words = &words[1..];
            }
        }
        let name = words.first().and_then(|v| v.to_str()).unwrap_or("--help");
        match name {
            "service-install" | "service-remove" | "service-hold" => {
                return manage_install(Cli::parse_from(&argv).command)
            }
            _ => {}
        }
        // Older built-in commands also accepted a global selector after the verb.
        let legacy_selector = if selected.is_none()
            && words.iter().skip(1).take_while(|v| *v != "--").any(|v| {
                v == "--connection" || v.to_str().is_some_and(|s| s.starts_with("--connection="))
            }) {
            Cli::try_parse_from(&argv)
                .ok()
                .and_then(|cli| cli.connection)
        } else {
            None
        };
        let selector = selected.or(legacy_selector.as_deref());
        let help = matches!(name, "-h" | "--help" | "help");
        let generation = match services::load(selector) {
            Err(_) if help && selector.is_none() => None,
            result => result?,
        };
        // Selection only returns generations that are private to this user,
        // including their commands directory when present.
        if let Some((generation, directory)) = generation
            .map(|p| (p.clone(), p.join("commands")))
            .filter(|(_, p)| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        {
            if help && words.len() <= 1 {
                let mut commands = Vec::new();
                for entry in directory.read_dir()? {
                    let entry = entry?;
                    if let Some(cmd) = entry
                        .file_name()
                        .to_str()
                        .and_then(|s| s.strip_prefix("enclo-"))
                    {
                        commands.push(cmd.to_string());
                    }
                }
                commands.sort();
                println!(
                    "Usage: enclo [--connection NAME] COMMAND [ARGS...]\n\nAvailable commands: {}",
                    commands.join(", ")
                );
                return Ok(());
            }
            if name == "help" {
                words = &words[1..];
            }
            let command = words.first().and_then(|v| v.to_str()).unwrap_or("");
            anyhow::ensure!(
                !command.is_empty()
                    && command
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
                "invalid component command"
            );
            let path = services::component(&generation, command)
                .ok_or_else(|| anyhow::anyhow!("selected connection does not provide {command}"))?;
            let mut child = std::process::Command::new(path);
            child.args(&words[1..]);
            if name == "help" {
                child.arg("--help");
            }
            return Err(child.exec().into());
        }
        // Support standalone use and generations installed before component dispatch.
        Cli::parse_from(&argv)
    };
    match cli.command {
        Command::ServiceInstall { .. }
        | Command::ServiceRemove { .. }
        | Command::ServiceHold { .. } => {
            anyhow::bail!("installation requires the launcher")
        }
        Command::External(args) => anyhow::bail!(
            "no active connection provides {}",
            args[0].to_string_lossy()
        ),
        Command::AwsCredentials { profile, socket } => {
            aws::run(&socket.unwrap_or_else(default_socket), &profile).await
        }
        Command::Auth {
            command:
                AuthCommand::Setup {
                    provider: _,
                    socket,
                },
        } => codex::setup(&socket.unwrap_or_else(default_socket)).await,
        Command::Get {
            socket,
            config,
            group,
            names,
            env,
        } => {
            if names.is_empty() && group.is_empty() {
                anyhow::bail!("at least one secret name or --group is required");
            }
            let cfg = config::ClientConfig::load_or_default(config.as_deref())?;
            let resolved = cfg.resolve(&group, &names)?;
            get::run(socket.unwrap_or_else(default_socket), resolved, env).await
        }
        Command::Run {
            socket,
            config,
            group,
            names,
            cmd,
        } => {
            if names.is_empty() && group.is_empty() {
                anyhow::bail!("at least one secret name or --group is required");
            }
            let cfg = config::ClientConfig::load_or_default(config.as_deref())?;
            let resolved = cfg.resolve(&group, &names)?;
            run::run(socket.unwrap_or_else(default_socket), resolved, cmd).await
        }
        Command::Proxy { env, cmd } => proxy::run(env, &cmd),
    }
}

fn manage_install(command: Command) -> anyhow::Result<()> {
    match command {
        Command::ServiceInstall { name } => {
            services::install(&name, serde_json::from_reader(std::io::stdin())?)
        }
        Command::ServiceRemove { name, generation } => services::remove(&name, &generation),
        Command::ServiceHold {
            name,
            computer,
            start,
            replace,
        } => services::hold(&name, &computer, &start, replace),
        _ => anyhow::bail!("unknown installation operation"),
    }
}

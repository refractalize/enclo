mod auth;
mod registry_list;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "enclo",
    about = "SSH development hosts, connections, and sessions"
)]
struct Cli {
    /// Enclo configuration root (overrides ENCLO_CONFIG_DIR)
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    /// Persistent state root (overrides ENCLO_STATE_DIR)
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage a named local Podman host
    Host {
        #[command(subcommand)]
        action: HostAction,
        #[arg(long, global = true)]
        runtime_dir: Option<PathBuf>,
    },
    /// Manage SSH connections and their services
    Connections {
        #[arg(long, global = true)]
        profile: Option<PathBuf>,
        /// Runtime parent directory (overrides ENCLO_RUNTIME_DIR)
        #[arg(long, global = true)]
        runtime_dir: Option<PathBuf>,
        #[arg(long, hide = true, global = true)]
        startup_fd: Option<i32>,
        #[command(subcommand)]
        action: ConnectionAction,
    },
    /// Inspect published development websites
    Web {
        #[command(subcommand)]
        action: RegistryAction,
        /// Runtime parent directory (overrides ENCLO_RUNTIME_DIR)
        #[arg(long, global = true)]
        runtime_dir: Option<PathBuf>,
    },
    /// Inspect host-loopback TCP tunnels
    Tunnel {
        #[command(subcommand)]
        action: RegistryAction,
        #[arg(long, global = true)]
        runtime_dir: Option<PathBuf>,
    },
    /// List or explicitly terminate SSH sessions, even when services are stopped
    Sessions {
        #[arg(long, global = true)]
        profile: Option<PathBuf>,
        /// Runtime parent directory (overrides ENCLO_RUNTIME_DIR)
        #[arg(long, global = true)]
        runtime_dir: Option<PathBuf>,
        #[command(subcommand)]
        action: SessionAction,
    },
    /// Open an independent shell/command using an established connection profile
    Session {
        /// Named profile from the central connections directory
        name: Option<String>,
        /// Same connection TOML file used by the running services supervisor
        #[arg(long)]
        profile: Option<PathBuf>,
        /// Runtime parent directory (overrides ENCLO_RUNTIME_DIR; same as connections run)
        #[arg(long)]
        runtime_dir: Option<PathBuf>,
        /// Starting directory inside the target; overrides session.workdir in the profile
        #[arg(long)]
        workdir: Option<String>,
        /// Take the target over from another connection that serves it
        #[arg(long)]
        replace: bool,
        /// Remote command and literal arguments; omit for an interactive shell
        #[arg(last = true)]
        cmd: Vec<String>,
    },
    /// Manage host-side credentials dedicated to Enclo containers
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Show running hosts, service supervisors, and sessions
    Status {
        /// Runtime parent directory (overrides ENCLO_RUNTIME_DIR)
        #[arg(long)]
        runtime_dir: Option<PathBuf>,
        /// Print structured output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Sign in to a provider using a dedicated Enclo credential profile
    Login {
        #[arg(value_enum)]
        provider: AuthProvider,
    },
}

#[derive(Args)]
struct ConnectionName {
    name: Option<String>,
}

#[derive(Subcommand)]
enum HostAction {
    /// Initialize a container instance; --rerun explicitly reapplies the script
    Init {
        name: String,
        #[arg(long)]
        rerun: bool,
    },
    /// Export SSH settings, or add/update a managed entry in ~/.ssh/config
    Export {
        name: String,
        #[arg(long)]
        ssh_alias: Option<String>,
        #[arg(long)]
        add: bool,
    },
    /// Initialize a managed home; --rerun explicitly reapplies the configured script
    HomeInit {
        name: String,
        #[arg(long)]
        rerun: bool,
    },
    /// Initialize an instance volume; --rerun explicitly reapplies its script
    VolumeInit {
        name: String,
        volume: String,
        #[arg(long)]
        rerun: bool,
    },
    Start(ConnectionName),
    Status(ConnectionName),
    List,
    Stop {
        name: Option<String>,
        #[arg(long)]
        force: bool,
    },
    Restart {
        name: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Discard the writable layer; keep named volumes and SSH identity
    Remove {
        name: String,
        #[arg(
            long,
            help = "Allow removing a running container, disconnecting its sessions"
        )]
        force: bool,
    },
    /// Rename a stopped host: copy its volumes, move its identity and profile
    ///
    /// The old container's writable layer is discarded, as with recreate. Volumes
    /// are copied to the new name and the originals are kept for you to remove.
    /// Connection profiles targeting the old host are updated.
    Rename {
        name: String,
        new_name: String,
    },
    /// Replace with current config/image; discard writable layer, keep named volumes
    Recreate {
        name: String,
        #[arg(
            long,
            help = "Allow replacing a running container, disconnecting its sessions"
        )]
        force: bool,
    },
}

#[derive(Subcommand)]
enum ConnectionAction {
    /// Start a detached supervisor and wait for readiness
    Start {
        name: Option<String>,
        #[arg(long, default_value = "600")]
        timeout_secs: std::num::NonZeroU64,
        /// Take the target over from another connection that serves it
        #[arg(long)]
        replace: bool,
    },
    /// Replace the services supervisor with the current executable
    Restart {
        name: Option<String>,
        #[arg(long, default_value = "600")]
        timeout_secs: std::num::NonZeroU64,
    },
    /// List all running connection supervisors
    List,
    /// Run the services supervisor in the foreground
    Run {
        name: Option<String>,
        /// Take the target over from another connection that serves it
        #[arg(long)]
        replace: bool,
    },
    Status(ConnectionName),
    Stop(ConnectionName),
    /// Validate and apply the profile, reconnecting the services transport
    Reload(ConnectionName),
}

#[derive(Subcommand)]
enum RegistryAction {
    /// List registrations across running connections, optionally filtered by connection name
    List { connection: Option<String> },
}

#[derive(Subcommand)]
enum SessionAction {
    List(ConnectionName),
    Stop {
        #[arg(long)]
        connection: Option<String>,
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        id: Option<String>,
        /// Stop a snapshot of all sessions registered for this profile
        #[arg(long)]
        all: bool,
    },
}

#[derive(Clone, clap::ValueEnum)]
enum AuthProvider {
    Codex,
}

static CONFIG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn config_dir() -> PathBuf {
    CONFIG_DIR
        .get()
        .cloned()
        .unwrap_or_else(|| enclo::profiles::config_dir(None))
}

/// Run `attempt`; when another connection owns the target, offer to replace it
/// in an interactive terminal.
async fn offer_replace<T, F, Fut>(replace: bool, mut attempt: F) -> Result<T>
where
    F: FnMut(bool) -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    use std::io::IsTerminal;
    match attempt(replace).await {
        Err(error)
            if !replace
                && enclo::connection::is_in_use(&error)
                && std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal() =>
        {
            eprint!("{error:#}\nReplace it? [y/N] ");
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
                attempt(true).await
            } else {
                Err(error)
            }
        }
        result => result,
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    enclo_logging::init("enclo", "enclo=info")?;
    let mut config_root = enclo::profiles::config_dir(cli.config_dir.as_deref());
    if config_root.is_relative() {
        config_root = std::env::current_dir()?.join(config_root);
    }
    CONFIG_DIR
        .set(config_root)
        .expect("configuration root initialized once");

    match cli.command {
        Command::Host {
            action,
            runtime_dir,
        } => {
            if let HostAction::Export {
                name,
                ssh_alias,
                add,
            } = &action
            {
                let machine = enclo::local_container::LocalContainer::new(
                    name,
                    &config_dir(),
                    runtime_dir.as_deref(),
                    cli.state_dir.as_deref(),
                )?;
                let text = machine.export_ssh(ssh_alias.as_deref(), *add).await?;
                if !add {
                    print!("{text}");
                }
                return Ok(());
            }
            if let HostAction::VolumeInit {
                name,
                volume,
                rerun,
            } = &action
            {
                let machine = enclo::local_container::LocalContainer::new(
                    name,
                    &config_dir(),
                    runtime_dir.as_deref(),
                    cli.state_dir.as_deref(),
                )?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&machine.volume_init(volume, *rerun).await?)?
                );
                return Ok(());
            }
            if let HostAction::Rename { name, new_name } = &action {
                let open = |name: &str| {
                    enclo::local_container::LocalContainer::new(
                        name,
                        &config_dir(),
                        runtime_dir.as_deref(),
                        cli.state_dir.as_deref(),
                    )
                };
                let report = open(name)?.rename(&open(new_name)?).await?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                for path in &report.unchanged_connections {
                    eprintln!(
                        "Warning: {} still targets host '{}'; it is a symlink or could not be parsed, so update [target] host in its source",
                        path.display(),
                        report.from
                    );
                }
                if !report.exported_ssh_aliases.is_empty() {
                    eprintln!(
                        "Warning: ~/.ssh/config still has enclo-managed entries for host '{}' (Host {}); they refer to its old state and no longer work. After starting '{}', run enclo host export {} --add (with --ssh-alias for a custom alias), then delete the old '# BEGIN enclo ... {}' blocks",
                        report.from,
                        report.exported_ssh_aliases.join(", Host "),
                        report.to,
                        report.to,
                        report.from
                    );
                }
                if !report.volumes.is_empty() {
                    eprintln!(
                        "Copied {} volume(s). After checking host '{}', remove the originals with: podman volume rm {}",
                        report.volumes.len(),
                        report.to,
                        report.volumes.iter().map(|v| v.from.as_str()).collect::<Vec<_>>().join(" ")
                    );
                }
                return Ok(());
            }
            let (operation, name, force) = match action {
                HostAction::Export { .. }
                | HostAction::VolumeInit { .. }
                | HostAction::Rename { .. } => unreachable!(),
                HostAction::HomeInit { name, rerun } => ("home-init", Some(name), rerun),
                HostAction::Init { name, rerun } => ("init", Some(name), rerun),
                HostAction::Start(selected) => ("start", selected.name, false),
                HostAction::Status(selected) => ("status", selected.name, false),
                HostAction::Stop { name, force } => ("stop", name, force),
                HostAction::Restart { name, force } => ("restart", name, force),
                HostAction::Remove { name, force } => ("remove", Some(name), force),
                HostAction::Recreate { name, force } => ("recreate", Some(name), force),
                HostAction::List => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &enclo::local_container::LocalContainer::list(&config_dir()).await?
                        )?
                    );
                    return Ok(());
                }
            };
            let name = name.ok_or_else(|| anyhow::anyhow!("a host name is required"))?;
            let machine = enclo::local_container::LocalContainer::new(
                &name,
                &config_dir(),
                runtime_dir.as_deref(),
                cli.state_dir.as_deref(),
            )?;
            if operation == "init" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&machine.container_init(force).await?)?
                );
                return Ok(());
            }
            if operation == "home-init" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&machine.home_init(force).await?)?
                );
                return Ok(());
            }
            if operation == "remove" {
                machine.remove(force).await?;
                println!("null");
                return Ok(());
            }
            if operation == "stop" || operation == "restart" {
                // Stopping the machine necessarily kills its SSH sessions.
                if !force {
                    if let Some(endpoint) = machine.status().await? {
                        let listing =
                            enclo::session_registry::list_all_detailed(runtime_dir.as_deref())
                                .await?;
                        let active = machine
                            .sessions_using(&endpoint, &listing, &config_dir())
                            .await;
                        anyhow::ensure!(
                            active.is_empty(),
                            "container has active sessions; close them or use --force:\n  {}",
                            active.join("\n  ")
                        );
                    }
                }
            }
            let services = if operation == "restart" || operation == "recreate" {
                if let Some(endpoint) = machine.status().await? {
                    anyhow::ensure!(
                        operation != "recreate" || force || !endpoint.running,
                        "container is running; stop it first or use --force"
                    );
                    use enclo::connection::service_restart::RunningServices;
                    let mut chosen = Vec::new();
                    for candidate in RunningServices::candidates(runtime_dir.as_deref()).await? {
                        if machine
                            .uses_target(&endpoint, &candidate.target, candidate.config.as_deref())
                            .await
                        {
                            chosen.push(candidate);
                        }
                    }
                    Some(RunningServices::for_candidates(chosen, runtime_dir.as_deref()).await?)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(services) = &services {
                services.stop(runtime_dir.as_deref()).await?;
            }
            // Once services are stopped, always try to bring them back after
            // the machine step, even when it failed, as long as the machine is
            // running; report both failures.
            let result: anyhow::Result<Option<enclo::local_container::Endpoint>> = async {
                if operation == "recreate" {
                    return Ok(Some(machine.recreate(force).await?));
                }
                if operation == "stop" || operation == "restart" {
                    machine.stop().await?;
                }
                if operation == "start" || operation == "restart" {
                    Ok(Some(machine.start().await?))
                } else {
                    machine.status().await
                }
            }
            .await;
            // None: nothing to restore, or the host is not running, so starting
            // services (which would start the host again) is left to the user.
            let restored = match &services {
                None => Some(Ok(())),
                Some(services) if services.is_empty() => Some(Ok(())),
                Some(services) => {
                    let running = match &result {
                        Ok(endpoint) => endpoint.as_ref().is_some_and(|e| e.running),
                        Err(_) => machine
                            .status()
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|e| e.running),
                    };
                    if running {
                        Some(
                            services
                                .restore(
                                    runtime_dir.as_deref(),
                                    &config_dir(),
                                    cli.state_dir.as_deref(),
                                )
                                .await,
                        )
                    } else {
                        None
                    }
                }
            };
            match (result, restored) {
                (Ok(status), Some(Ok(()))) => {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                    Ok(())
                }
                (Ok(status), Some(Err(error))) => {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                    Err(error.context(format!(
                        "host {operation} succeeded, but restoring its connection services failed"
                    )))
                }
                (Ok(status), None) => {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                    Ok(())
                }
                (Err(error), Some(Ok(()))) => Err(error),
                (Err(error), Some(Err(restore))) => Err(anyhow::anyhow!(
                    "host {operation} failed: {error:#}\nrestoring its connection services also failed: {restore:#}"
                )),
                (Err(error), None) => Err(anyhow::anyhow!(
                    "host {operation} failed: {error:#}\nThe connection services stopped for this operation were not restarted because the host is not running; start them with enclo connections start NAME once it is"
                )),
            }
        }
        Command::Connections {
            profile,
            runtime_dir,
            startup_fd,
            action,
        } => {
            anyhow::ensure!(
                startup_fd.is_none() || matches!(action, ConnectionAction::Run { .. }),
                "internal startup FD applies only to connections run"
            );
            if let ConnectionAction::Start {
                name, timeout_secs, ..
            }
            | ConnectionAction::Restart { name, timeout_secs } = &action
            {
                let replace = matches!(action, ConnectionAction::Start { replace: true, .. });
                let path = enclo::profiles::connection(
                    &config_dir(),
                    name.as_deref(),
                    profile.as_deref(),
                )?;
                let timeout = std::time::Duration::from_secs(timeout_secs.get());
                let status = if matches!(action, ConnectionAction::Restart { .. }) {
                    enclo::connection::service_restart::restart(
                        &path,
                        runtime_dir.as_deref(),
                        &config_dir(),
                        cli.state_dir.as_deref(),
                        timeout,
                    )
                    .await?
                } else {
                    let config_root = config_dir();
                    offer_replace(replace, |replace| {
                        enclo::connection::supervisor::start(
                            &path,
                            runtime_dir.as_deref(),
                            &config_root,
                            cli.state_dir.as_deref(),
                            timeout,
                            replace,
                        )
                    })
                    .await?
                };
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            if matches!(action, ConnectionAction::List) {
                anyhow::ensure!(
                    profile.is_none(),
                    "connections list does not accept --profile"
                );
                let mut statuses = Vec::new();
                for name in enclo::connection_runtime::discover(runtime_dir.as_deref())? {
                    let path = PathBuf::from(format!("{name}.toml"));
                    let mut status = enclo::connection::supervisor::request(
                        &path,
                        runtime_dir.as_deref(),
                        "status",
                    )
                    .await?;
                    if status["supervisor_running"] == true {
                        status["connection"] = serde_json::Value::String(name);
                        statuses.push(status);
                    }
                }
                println!("{}", serde_json::to_string_pretty(&statuses)?);
                return Ok(());
            }
            let mut replace = false;
            let (operation, selected) = match action {
                ConnectionAction::List
                | ConnectionAction::Start { .. }
                | ConnectionAction::Restart { .. } => unreachable!(),
                ConnectionAction::Run {
                    name,
                    replace: run_replace,
                } => {
                    replace = run_replace;
                    ("run", ConnectionName { name })
                }
                ConnectionAction::Status(selected) => ("status", selected),
                ConnectionAction::Stop(selected) => ("stop", selected),
                ConnectionAction::Reload(selected) => ("reload", selected),
            };
            let profile = enclo::profiles::connection(
                &config_dir(),
                selected.name.as_deref(),
                profile.as_deref(),
            )?;
            if operation == "run" {
                enclo::connection::supervisor::run_with_startup(
                    &profile,
                    runtime_dir.as_deref(),
                    &config_dir(),
                    cli.state_dir.as_deref(),
                    startup_fd,
                    replace,
                )
                .await
            } else {
                let status = enclo::connection::supervisor::request(
                    &profile,
                    runtime_dir.as_deref(),
                    operation,
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&status)?);
                Ok(())
            }
        }
        Command::Web {
            action: RegistryAction::List { connection },
            runtime_dir,
        } => {
            registry_list::list(
                connection.as_deref(),
                runtime_dir.as_deref(),
                "web-control",
                "NAME\tPORT\tLIFETIME\tURL",
            )
            .await
        }
        Command::Tunnel {
            action: RegistryAction::List { connection },
            runtime_dir,
        } => {
            registry_list::list(
                connection.as_deref(),
                runtime_dir.as_deref(),
                "tunnel-control",
                "HOST ENDPOINTS\tTARGET\tLIFETIME",
            )
            .await
        }
        Command::Sessions {
            profile,
            runtime_dir,
            action,
        } => {
            let selected = match &action {
                SessionAction::List(selected) => selected.name.as_deref(),
                SessionAction::Stop { connection, .. } => connection.as_deref(),
            };
            if selected.is_none() && profile.is_none() {
                match &action {
                    SessionAction::List(_) => println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &enclo::session_registry::list_all(runtime_dir.as_deref()).await?
                        )?
                    ),
                    SessionAction::Stop { id: Some(id), .. } => {
                        enclo::session_registry::stop_by_id(id, runtime_dir.as_deref()).await?
                    }
                    _ => anyhow::bail!("bulk stop requires --connection NAME or --profile FILE"),
                }
                return Ok(());
            }
            let profile = enclo::profiles::connection(&config_dir(), selected, profile.as_deref())?;
            let registry =
                enclo::session_registry::Registry::resolve(&profile, runtime_dir.as_deref())?;
            match action {
                SessionAction::List(_) => {
                    println!("{}", serde_json::to_string_pretty(&registry.list().await?)?);
                }
                SessionAction::Stop { id: Some(id), .. } => registry.stop(&id).await?,
                SessionAction::Stop { all: true, .. } => {
                    let (sessions, unreadable) = registry.list_detailed().await?;
                    let mut errors: Vec<_> = unreadable
                        .into_iter()
                        .map(|(id, error)| format!("{id}: owner did not answer: {error}"))
                        .collect();
                    for session in sessions {
                        if let Err(error) = registry.stop(&session.id).await {
                            errors.push(format!("{}: {error:#}", session.id));
                        }
                    }
                    anyhow::ensure!(errors.is_empty(), "{}", errors.join("\n"));
                }
                _ => anyhow::bail!("specify a session ID or --all"),
            }
            Ok(())
        }
        Command::Session {
            name,
            profile,
            runtime_dir,
            workdir,
            replace,
            cmd,
        } => {
            let profile =
                enclo::profiles::connection(&config_dir(), name.as_deref(), profile.as_deref())?;
            let config_root = config_dir();
            let code = offer_replace(replace, |replace| {
                enclo::connection::shell(
                    &profile,
                    runtime_dir.as_deref(),
                    &config_root,
                    cli.state_dir.as_deref(),
                    workdir.clone(),
                    cmd.clone(),
                    replace,
                )
            })
            .await?;
            std::process::exit(code);
        }
        Command::Auth {
            command:
                AuthCommand::Login {
                    provider: AuthProvider::Codex,
                },
        } => auth::login_codex().await,
        Command::Status { runtime_dir, json } => {
            let status = enclo::status::collect(&config_dir(), runtime_dir.as_deref()).await;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print!("{}", status.render());
            }
            if !status.errors.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn named_host_commands_use_independent_backend() {
        let cli = Cli::try_parse_from([
            "enclo",
            "host",
            "start",
            "dev",
            "--runtime-dir",
            "/tmp/enclo-test",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Command::Host { action: HostAction::Start(ConnectionName { name: Some(name) }), runtime_dir: Some(root) } if name == "dev" && root == std::path::Path::new("/tmp/enclo-test"))
        );
        for action in ["start", "run", "reload"] {
            let error = Cli::try_parse_from(["enclo", "container", action, "dev"])
                .err()
                .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
        }
    }

    #[test]
    fn replace_flags_parse() {
        assert!(matches!(
            Cli::try_parse_from(["enclo", "connections", "start", "work", "--replace"])
                .unwrap()
                .command,
            Command::Connections {
                action: ConnectionAction::Start { replace: true, .. },
                ..
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["enclo", "connections", "run", "work", "--replace"])
                .unwrap()
                .command,
            Command::Connections {
                action: ConnectionAction::Run { replace: true, .. },
                ..
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["enclo", "session", "work", "--replace", "--", "true"])
                .unwrap()
                .command,
            Command::Session { replace: true, .. }
        ));
        assert!(
            Cli::try_parse_from(["enclo", "connections", "stop", "work", "--replace"]).is_err()
        );
    }
    #[test]
    fn named_connections_and_global_discovery_parse() {
        let retired = Cli::try_parse_from(["enclo", "services", "list"])
            .err()
            .unwrap();
        assert_eq!(retired.kind(), clap::error::ErrorKind::InvalidSubcommand);
        assert!(
            matches!(Cli::try_parse_from(["enclo", "connections", "run", "work"]).unwrap().command,
            Command::Connections { action: ConnectionAction::Run { name: Some(name), replace: false }, .. } if name == "work")
        );
        assert!(
            matches!(Cli::try_parse_from(["enclo", "session", "work", "--", "echo", "arg"]).unwrap().command,
            Command::Session { name: Some(name), cmd, .. } if name == "work" && cmd == ["echo", "arg"])
        );
        for args in [
            vec!["enclo", "connections", "list"],
            vec!["enclo", "sessions", "list"],
            vec!["enclo", "sessions", "list", "work"],
            vec!["enclo", "sessions", "stop", "--connection", "work", "--all"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }

    #[test]
    fn session_accepts_workdir_for_shells_and_commands() {
        for selector in [vec!["work"], vec!["--profile", "work.toml"]] {
            for command in [vec![], vec!["--", "pwd", "--workdir"]] {
                let mut args = vec!["enclo", "session"];
                args.extend(selector.clone());
                args.extend(["--workdir", "/workspace/my project"]);
                args.extend(command.clone());
                let cli = Cli::try_parse_from(args).unwrap();
                assert!(
                    matches!(cli.command, Command::Session { workdir: Some(dir), cmd, .. }
                    if dir == "/workspace/my project"
                        && cmd == command.into_iter().skip(1).collect::<Vec<_>>())
                );
            }
        }
    }

    #[test]
    fn services_run_and_session_preserve_remote_arguments() {
        for args in [
            vec!["enclo", "connections", "run", "--profile", "dev.toml"],
            vec!["enclo", "connections", "--profile", "dev.toml", "run"],
        ] {
            assert!(matches!(
                Cli::try_parse_from(args).unwrap().command,
                Command::Connections {
                    action: ConnectionAction::Run { .. },
                    ..
                }
            ));
        }
        let parsed = Cli::try_parse_from([
            "enclo",
            "session",
            "--profile",
            "dev.toml",
            "--",
            "command",
            "arg1",
            "two words",
            "--profile",
            "literal",
            "$(false)",
        ])
        .unwrap();
        match parsed.command {
            Command::Session { profile, cmd, .. } => {
                assert_eq!(profile, Some(PathBuf::from("dev.toml")));
                assert_eq!(
                    cmd,
                    [
                        "command",
                        "arg1",
                        "two words",
                        "--profile",
                        "literal",
                        "$(false)"
                    ]
                );
            }
            _ => panic!("expected session"),
        }
        assert!(
            matches!(Cli::try_parse_from(["enclo", "session", "--profile", "dev.toml"]).unwrap().command,
            Command::Session { cmd, .. } if cmd.is_empty())
        );
        for command in ["connect", "ssh"] {
            assert!(Cli::try_parse_from(["enclo", command, "--profile", "dev.toml"]).is_err());
        }
        assert!(
            Cli::try_parse_from(["enclo", "connections", "start", "--profile", "dev.toml"]).is_ok()
        );
        assert!(Cli::try_parse_from([
            "enclo",
            "connections",
            "start",
            "work",
            "--timeout-secs",
            "0"
        ])
        .is_err());
    }

    #[test]
    fn export_ssh_alias_is_separate_from_profile_selector() {
        let cli = Cli::try_parse_from([
            "enclo",
            "host",
            "export",
            "dev",
            "--ssh-alias",
            "enclo-work",
        ])
        .unwrap();
        assert!(matches!(cli.command,
            Command::Host { action: HostAction::Export { ssh_alias: Some(alias), .. }, .. }
                if alias == "enclo-work"));
    }

    #[test]
    fn legacy_routes_and_selectors_are_rejected() {
        for command in [
            "run",
            "serve",
            "start",
            "stop",
            "restart",
            "enter",
            "exec",
            "reload",
            "home",
            "setup-volume",
            "untrust",
        ] {
            assert!(Cli::try_parse_from(["enclo", command]).is_err());
        }
        for selector in [
            "--host",
            "--container",
            "--config",
            "--directory",
            "-C",
            "-c",
            "-d",
        ] {
            assert!(Cli::try_parse_from(["enclo", selector, "dev", "status"]).is_err());
        }
        assert!(matches!(
            Cli::try_parse_from([
                "enclo",
                "status",
                "--json",
                "--runtime-dir",
                "/tmp/enclo-test"
            ])
            .unwrap()
            .command,
            Command::Status {
                json: true,
                runtime_dir: Some(_)
            }
        ));
    }
}

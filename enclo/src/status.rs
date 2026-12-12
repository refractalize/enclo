//! Read-only overview of the SSH backend; never activates a daemon or service.
use serde::Serialize;
use serde_json::Value;
use std::{
    fmt::Write,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default, Serialize)]
pub struct Status {
    pub hosts: Vec<Value>,
    pub services: Vec<Value>,
    pub sessions: Vec<crate::session_registry::ConnectionSession>,
    pub errors: Vec<String>,
}

pub async fn collect(config: &Path, runtime: Option<&Path>) -> Status {
    let mut status = Status::default();
    let (hosts, services, sessions) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(5),
            crate::local_container::LocalContainer::list(config)
        ),
        services(runtime),
        crate::session_registry::list_all_detailed(runtime),
    );
    match hosts {
        Ok(Ok(Value::Array(hosts))) => {
            status.hosts = hosts
                .into_iter()
                .filter(|h| h["State"] == "running" || h["State"]["Running"] == true)
                .collect()
        }
        Ok(Ok(_)) => status
            .errors
            .push("hosts: unexpected Podman response".into()),
        Ok(Err(error)) => status.errors.push(format!("hosts: {error:#}")),
        Err(_) => status.errors.push("hosts: Podman query timed out".into()),
    }
    status.hosts.sort_by_key(host_name);
    status.services = services.0;
    status.errors.extend(services.1);
    match sessions {
        Ok(listing) => {
            let mut sessions = listing.sessions;
            sessions.sort_by(|a, b| {
                (&a.connection, &a.session.id).cmp(&(&b.connection, &b.session.id))
            });
            status.sessions = sessions;
            // Owners that did not answer are neither listed nor silently dropped.
            status
                .errors
                .extend(listing.unreadable.iter().map(ToString::to_string));
        }
        Err(error) => status.errors.push(format!("sessions: {error:#}")),
    }
    status
}

async fn services(runtime: Option<&Path>) -> (Vec<Value>, Vec<String>) {
    let mut statuses = Vec::new();
    let mut errors = Vec::new();
    let names = match crate::connection_runtime::discover(runtime) {
        Ok(names) => names,
        Err(error) => return (statuses, vec![format!("services: {error:#}")]),
    };
    for name in names {
        let path = PathBuf::from(format!("{name}.toml"));
        match tokio::time::timeout(
            Duration::from_secs(2),
            crate::connection::supervisor::request(&path, runtime, "status"),
        )
        .await
        {
            Ok(Ok(mut status)) if status["supervisor_running"] == true => {
                status["connection"] = name.into();
                statuses.push(status);
            }
            Ok(Ok(_)) => (),
            Ok(Err(error)) => errors.push(format!("services/{name}: {error:#}")),
            Err(_) => errors.push(format!("services/{name}: status query timed out")),
        }
    }
    (statuses, errors)
}

fn host_name(host: &Value) -> String {
    host["Labels"]["io.enclo.container"]
        .as_str()
        .or_else(|| host["Config"]["Labels"]["io.enclo.container"].as_str())
        .or_else(|| host["Names"][0].as_str())
        .or_else(|| host["Names"].as_str())
        .unwrap_or("unknown")
        .into()
}

fn field(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        text.into()
    } else if value.is_null() {
        "-".into()
    } else {
        value.to_string()
    }
}

impl Status {
    pub fn render(&self) -> String {
        let mut text = String::new();
        writeln!(text, "Running hosts ({})", self.hosts.len()).unwrap();
        if self.hosts.is_empty() {
            writeln!(text, "  none").unwrap();
        }
        for host in &self.hosts {
            writeln!(
                text,
                "  {}  running  {}",
                host_name(host),
                field(&host["Id"])
            )
            .unwrap();
        }
        writeln!(text, "\nRunning services ({})", self.services.len()).unwrap();
        if self.services.is_empty() {
            writeln!(text, "  none").unwrap();
        }
        for service in &self.services {
            writeln!(
                text,
                "  {}  {}  PID {}  target {}",
                field(&service["connection"]),
                if service["transport_ready"] == true {
                    "ready"
                } else {
                    "unhealthy"
                },
                field(&service["supervisor_pid"]),
                field(&service["target"])
            )
            .unwrap();
            if !service["secrets"].is_null() {
                writeln!(
                    text,
                    "    secrets: {}  PID {}",
                    if service["secrets"]["running"] == true {
                        "running"
                    } else {
                        "stopped"
                    },
                    field(&service["secrets"]["pid"])
                )
                .unwrap();
            }
            if service["desktop_running"] == true {
                writeln!(text, "    desktop: running").unwrap();
            }
            if let Some(error) = service["last_error"].as_str() {
                writeln!(text, "    error: {error}").unwrap();
            }
        }
        writeln!(text, "\nRunning sessions ({})", self.sessions.len()).unwrap();
        if self.sessions.is_empty() {
            writeln!(text, "  none").unwrap();
        }
        for session in &self.sessions {
            writeln!(
                text,
                "  {}  {}  PID {}  target {}",
                session.connection,
                session.session.id,
                session.session.owner_pid,
                session.session.target
            )
            .unwrap();
        }
        if !self.errors.is_empty() {
            writeln!(text, "\nIncomplete status").unwrap();
            for error in &self.errors {
                writeln!(text, "  {error}").unwrap();
            }
        }
        text
    }
}

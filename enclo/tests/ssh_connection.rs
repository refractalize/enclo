//! Opt-in real OpenSSH integration test. Starts only temporary user-owned sshd,
//! keys, forwards and HTTP fixtures; never uses systemd, D-Bus or installation.
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
    http_stop: Arc<AtomicBool>,
    http: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            if child.try_wait().ok().flatten().is_none() {
                unsafe {
                    libc::kill(child.id() as i32, libc::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_secs(8);
                while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.http_stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.http.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn unused_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "fixture readiness timed out");
        std::thread::sleep(Duration::from_millis(50));
    }
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "essh-{}-{}",
            std::process::id(),
            rand_core::RngCore::next_u32(&mut rand_core::OsRng)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            root,
            children: vec![],
            http_stop: Arc::new(AtomicBool::new(false)),
            http: None,
        }
    }
    fn cli(&self, action: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file");
        cmd.arg(action)
            .arg("--profile")
            .arg(self.root.join("profile.toml"))
            .arg("--runtime-dir")
            .arg(&self.root);
        cmd
    }
    fn named_cli(&self, action: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file");
        cmd.arg(action)
            .arg("--runtime-dir")
            .arg(&self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"));
        cmd
    }
    fn services_run(&self) -> Command {
        let mut cmd = self.cli("connections");
        cmd.arg("run");
        cmd
    }
    fn shell(&self, args: &[&str]) -> std::process::Output {
        self.named_cli("session")
            .arg("profile")
            .arg("--")
            .args(args)
            .output()
            .unwrap()
    }
    fn log(&self, name: &str) -> Stdio {
        Stdio::from(fs::File::create(self.root.join(name)).unwrap())
    }
    fn start_sshd(&mut self) {
        fs::create_dir_all(self.root.join("remote-home")).unwrap();
        for name in ["host", "client"] {
            assert!(Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(self.root.join(name))
                .status()
                .unwrap()
                .success());
        }
        let port = unused_port();
        fs::write(self.root.join("sshd_config"), format!("SetEnv HOME={root}/remote-home\nPort {port}\nListenAddress 127.0.0.1\nHostKey {root}/host\nPidFile {root}/sshd.pid\nAuthorizedKeysFile {root}/client.pub\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nAllowTcpForwarding yes\nAllowStreamLocalForwarding yes\nGatewayPorts no\n", root=self.root.display())).unwrap();
        let host_key = fs::read_to_string(self.root.join("host.pub")).unwrap();
        fs::write(
            self.root.join("known_hosts"),
            format!("[127.0.0.1]:{port} {host_key}"),
        )
        .unwrap();
        let user =
            String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap();
        fs::write(self.root.join("ssh_config"), format!("Host fixture\n HostName 127.0.0.1\n SetEnv HOME={root}/remote-home\nPort {port}\n User {}\n IdentityFile {root}/client\n IdentitiesOnly yes\n UserKnownHostsFile {root}/known_hosts\n GlobalKnownHostsFile /dev/null\n StrictHostKeyChecking yes\n", user.trim(), root=self.root.display())).unwrap();
        let sshd = std::env::var_os("ENCLO_TEST_SSHD")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/sbin/sshd"));
        let child = Command::new(sshd)
            .args(["-D", "-e", "-f"])
            .arg(self.root.join("sshd_config"))
            .stderr(self.log("sshd.log"))
            .spawn()
            .unwrap();
        self.children.push(child);
        wait_for(|| {
            if let Some(status) = self.children[0].try_wait().unwrap() {
                panic!(
                    "sshd exited {status}: {}",
                    fs::read_to_string(self.root.join("sshd.log")).unwrap()
                );
            }
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
    }
    fn start_http(&mut self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = self.http_stop.clone();
        let request_log = self.root.join("http-requests");
        self.http = Some(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok((mut stream, _)) = listener.accept() {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut request = [0u8; 1024];
                    let length = stream.read(&mut request).unwrap_or(0);
                    if length > 0 {
                        let mut log = fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&request_log)
                            .unwrap();
                        log.write_all(&request[..length]).unwrap();
                        let _ =
                            stream.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhello");
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }));
        port
    }
    fn ready(&self) -> bool {
        self.root.join("connections/profile/ready").is_file()
    }
}
fn http_get(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
#[ignore = "requires local OpenSSH server/client and permission to bind fixture sockets"]
fn forwards_outlive_shells_and_disconnect_leaves_machine_running() {
    let mut f = Fixture::new();
    f.start_sshd();
    let http = f.start_http();
    let remote = unused_port();
    let local = unused_port();
    fs::write(f.root.join("profile.toml"), format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[[forwards]]\ndirection='remote'\nspec='127.0.0.1:{remote}:127.0.0.1:{http}'\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{local}:127.0.0.1:{http}'\n")).unwrap();
    let central = f.root.join("config/enclo/connections");
    fs::create_dir_all(&central).unwrap();
    std::os::unix::fs::symlink(f.root.join("profile.toml"), central.join("profile.toml")).unwrap();
    std::os::unix::fs::symlink(f.root.join("ssh_config"), central.join("ssh_config")).unwrap();
    let status = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["supervisor_running"], false);
    let child = f
        .named_cli("connections")
        .args(["run", "profile"])
        .stderr(f.log("connect.log"))
        .spawn()
        .unwrap();
    f.children.push(child);
    wait_for(|| {
        if let Some(status) = f.children[1].try_wait().unwrap() {
            panic!(
                "connect exited {status}: {}",
                fs::read_to_string(f.root.join("connect.log")).unwrap()
            );
        }
        f.ready()
    });
    let all_services = f.named_cli("connections").arg("list").output().unwrap();
    assert!(
        all_services.status.success(),
        "{}",
        String::from_utf8_lossy(&all_services.stderr)
    );
    let all_services: serde_json::Value = serde_json::from_slice(&all_services.stdout).unwrap();
    assert_eq!(all_services.as_array().unwrap().len(), 1);
    assert_eq!(all_services[0]["connection"], "profile");
    let duplicate = f.services_run().output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already have"));
    for _ in 0..2 {
        let output = f.shell(&["printf", "%s", "literal ' ; $(false)"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"literal ' ; $(false)");
        assert!(http_get(remote).ends_with("hello"));
        assert!(http_get(local).ends_with("hello"));
    }
    // Unexpected transport loss leaves the supervisor available for recovery.
    assert!(Command::new("ssh")
        .args(["-F", "none", "-S"])
        .arg(f.root.join("connections/profile/ssh-control"))
        .args(["-O", "exit", "fixture"])
        .output()
        .unwrap()
        .status
        .success());
    wait_for(|| !f.ready());
    let status = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["supervisor_running"], true);
    assert_eq!(status["transport_ready"], false);
    assert!(status["last_error"].is_string());
    assert!(f.children[1].try_wait().unwrap().is_none());
    assert!(f.shell(&["true"]).status.success());
    assert!(http_get(remote).ends_with("hello"));
    assert_eq!(f.shell(&["sh", "-c", "exit 23"]).status.code(), Some(23));
    let workdir = f.root.join("project with spaces and 'quotes");
    fs::create_dir(&workdir).unwrap();
    let output = f
        .cli("session")
        .arg("--workdir")
        .arg(&workdir)
        .args(["--", "pwd"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        workdir.to_str().unwrap()
    );
    let missing = f
        .cli("session")
        .arg("--workdir")
        .arg(f.root.join("missing-directory"))
        .args(["--", "echo", "must not run"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    for index in 0..2 {
        let marker = f.root.join(format!("session-{index}"));
        let script = format!("touch '{}'; sleep 20", marker.display());
        let active = f
            .cli("session")
            .args(["--", "sh", "-c", &script])
            .stderr(f.log(&format!("shell-{index}.log")))
            .spawn()
            .unwrap();
        f.children.push(active);
        wait_for(|| marker.exists());
    }
    // Reload reconciles forwards while independent shell connections remain live.
    let profile_path = f.root.join("profile.toml");
    let original = fs::read_to_string(&profile_path).unwrap();
    let extra = unused_port();
    let desired = format!(
        "{original}\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{extra}:127.0.0.1:{http}'\n"
    );
    fs::write(&profile_path, &desired).unwrap();
    let reload = f.cli("connections").arg("reload").output().unwrap();
    assert!(
        reload.status.success(),
        "{}",
        String::from_utf8_lossy(&reload.stderr)
    );
    let status: serde_json::Value = serde_json::from_slice(&reload.stdout).unwrap();
    assert_eq!(status["transport_ready"], true);
    assert_eq!(status["forwards"].as_array().unwrap().len(), 3);
    assert!(http_get(extra).ends_with("hello"));
    fs::write(&profile_path, "invalid = [").unwrap();
    assert!(!f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(http_get(extra).ends_with("hello"));
    let status = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["supervisor_running"], true);
    assert_eq!(status["transport_ready"], true);
    assert!(status["last_error"].is_string());
    // Failed application restores the last working configuration.
    let occupied_reload = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied_reload.local_addr().unwrap().port();
    fs::write(&profile_path, format!("{desired}\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{port}:127.0.0.1:{http}'\n")).unwrap();
    let failed = f.cli("connections").arg("reload").output().unwrap();
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("previous configuration restored"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(http_get(extra).ends_with("hello"));
    fs::write(&profile_path, &original).unwrap();
    assert!(f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(TcpStream::connect(("127.0.0.1", extra)).is_err());
    for index in 2..4 {
        assert!(f.children[index].try_wait().unwrap().is_none());
    }
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
    wait_for(|| f.children[1].try_wait().unwrap().is_some());
    std::thread::sleep(Duration::from_millis(800));
    for index in 2..4 {
        assert!(f.children[index].try_wait().unwrap().is_none());
    }
    assert!(!f.ready());
    assert!(TcpStream::connect(("127.0.0.1", remote)).is_err());
    assert!(TcpStream::connect(("127.0.0.1", local)).is_err());
    assert!(f.children[0].try_wait().unwrap().is_none());
    let list = f.cli("sessions").arg("list").output().unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let sessions: Vec<enclo::session_registry::SessionInfo> =
        serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(sessions.len(), 2);
    let all_sessions = f.named_cli("sessions").arg("list").output().unwrap();
    assert!(all_sessions.status.success());
    let all_sessions: serde_json::Value = serde_json::from_slice(&all_sessions.stdout).unwrap();
    assert_eq!(all_sessions.as_array().unwrap().len(), 2);
    assert_eq!(all_sessions[0]["connection"], "profile");

    // The registry remains discoverable after a profile edit and service restart.
    let profile = f.root.join("profile.toml");
    fs::write(
        &profile,
        format!("{}\n# edited\n", fs::read_to_string(&profile).unwrap()),
    )
    .unwrap();
    let restarted = f
        .services_run()
        .stderr(f.log("restarted.log"))
        .spawn()
        .unwrap();
    f.children.push(restarted);
    wait_for(|| f.ready());
    for index in 2..4 {
        assert!(f.children[index].try_wait().unwrap().is_none());
    }
    assert!(http_get(remote).ends_with("hello"));
    // Explicit termination must also work with no service supervisor running.
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
    wait_for(|| f.children[4].try_wait().unwrap().is_some());
    let stopped = f
        .named_cli("sessions")
        .args(["stop", &sessions[0].id])
        .output()
        .unwrap();
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let list = f.cli("sessions").arg("list").output().unwrap();
    let remaining: Vec<enclo::session_registry::SessionInfo> =
        serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, sessions[1].id);
    assert!(TcpStream::connect(("127.0.0.1", remote)).is_err());
    assert!(f
        .cli("sessions")
        .args(["stop", "--all"])
        .status()
        .unwrap()
        .success());
    for index in 2..4 {
        wait_for(|| f.children[index].try_wait().unwrap().is_some());
        assert_eq!(f.children[index].wait().unwrap().code(), Some(143));
    }
    assert_eq!(
        f.cli("sessions").arg("list").output().unwrap().stdout,
        b"[]\n"
    );
    // Dead socket files are ignored and can never cause PID-based signalling.
    let registry_dir = f.root.join("connections/profile/sessions");
    let stale = registry_dir.join("00000000000000000000000000000000");
    drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
    assert_eq!(
        f.cli("sessions").arg("list").output().unwrap().stdout,
        b"[]\n"
    );
    assert!(!f
        .cli("sessions")
        .args(["stop", "00000000000000000000000000000000"])
        .output()
        .unwrap()
        .status
        .success());
    // A failed later forward must roll back earlier successful forwards and
    // never publish services as ready.
    let occupied = TcpListener::bind(("127.0.0.1", remote)).unwrap();
    let broken = format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{local}:127.0.0.1:{http}'\n[[forwards]]\ndirection='remote'\nspec='127.0.0.1:{remote}:127.0.0.1:{http}'\n");
    fs::write(f.root.join("profile.toml"), broken).unwrap();
    let failed = f.services_run().output().unwrap();
    assert!(!failed.status.success());
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("failed to establish forward"),
        "{}",
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(!f.ready());
    assert!(TcpStream::connect(("127.0.0.1", local)).is_err());
    drop(occupied);

    // Unknown host keys must not be silently accepted or persisted.
    fs::write(f.root.join("known_hosts"), "").unwrap();
    let untrusted = f.services_run().output().unwrap();
    assert!(!untrusted.status.success());
    assert!(String::from_utf8_lossy(&untrusted.stderr).contains("ssh.log"));
    assert!(
        fs::read_to_string(f.root.join("connections/profile/ssh.log"))
            .unwrap()
            .contains("Host key verification failed")
    );
    assert!(fs::read(f.root.join("known_hosts")).unwrap().is_empty());
    assert!(f.children[0].try_wait().unwrap().is_none());
}

#[test]
#[ignore = "requires local sshd, curl and built enclo-secrets/enclo-container-client binaries"]
fn supervised_secrets_and_proxy_preserve_policies_and_shell_lifetimes() {
    let mut f = Fixture::new();
    f.start_sshd();
    let http = f.start_http();
    let port = unused_port();
    let binaries = PathBuf::from(env!("CARGO_BIN_EXE_enclo"))
        .parent()
        .unwrap()
        .to_owned();
    let service = binaries.join("enclo-secrets");
    let client = binaries.join("enclo-container-client");
    assert!(
        service.is_file() && client.is_file(),
        "build enclo-secrets and enclo-container-client first"
    );
    assert!(Command::new(&service)
        .args(["gen-ca", "--output-dir"])
        .arg(f.root.join("certs"))
        .output()
        .unwrap()
        .status
        .success());
    let bin = f.root.join("bin");
    fs::create_dir(&bin).unwrap();
    let backend = bin.join("enclo-secret-store-fixture");
    fs::write(&backend, format!(r#"#!/usr/bin/python3
import sys,json,os
from pathlib import Path
Path({pid:?}).write_text(str(os.getpid()))
for line in sys.stdin:
    request=json.loads(line)
    with open({requests:?},'a') as log: log.write(request['name']+'\n')
    print(json.dumps({{'requestId':request['requestId'],'status':'ok','value':'synthetic-fixture-value'}}),flush=True)
"#,pid=f.root.join("backend.pid").to_str().unwrap(), requests=f.root.join("requests").to_str().unwrap())).unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o700)).unwrap();
    let policy = r#"
[store]
[[store.backends]]
name = "fixture"
[[store.routes]]
patterns = ["*"]
backend = "fixture"
[store.confirm]
enabled = false
[secrets.access]
mode = "deny-all"
allow = ["ALLOWED"]
[proxy]
enabled = true
# The fixture upstream is on loopback, which the proxy refuses by default.
allow_private_destinations = true
[proxy.tls]
ca_cert = "certs/ca.crt"
ca_key = "certs/ca.key"
[[proxy.rules]]
domain = "127.0.0.1"
[proxy.rules.auth]
type = "bearer"
secret = "PROXY_ONLY"
"#;
    fs::write(f.root.join("secrets.toml"), policy).unwrap();
    let profile = format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[services.secrets]\nconfig='secrets.toml'\nremote_proxy_port={port}\n");
    fs::write(f.root.join("profile.toml"), &profile).unwrap();
    // Relative runtime roots must still work when the credential process uses
    // the policy directory as its working directory.
    let mut command = Command::new(env!("CARGO_BIN_EXE_enclo"));
    command.env("ENCLO_LOG_TARGET", "file");
    command
        .args(["connections", "run", "--profile"])
        .arg(f.root.join("profile.toml"))
        .args(["--runtime-dir", "."])
        .current_dir(&f.root);
    command
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .stderr(f.log("secrets-services.log"));
    f.children.push(command.spawn().unwrap());
    wait_for(|| {
        if let Some(status) = f.children[1].try_wait().unwrap() {
            panic!(
                "services exited {status}: {}",
                fs::read_to_string(f.root.join("secrets-services.log")).unwrap()
            );
        }
        f.ready()
    });
    let direct = |f: &Fixture, args: &[&str]| {
        let command = format!(
            "exec \"$HOME/.local/bin/enclo\" {}",
            args.iter()
                .map(|s| format!("'{}'", s.replace('\'', "'\\''")))
                .collect::<Vec<_>>()
                .join(" ")
        );
        Command::new("ssh")
            .arg("-F")
            .arg(f.root.join("ssh_config"))
            .args(["-T", "fixture"])
            .arg(command)
            .output()
            .unwrap()
    };
    let plain = direct(&f, &["get", "ALLOWED"]);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(f.root.join("remote-home/.local/bin/enclo").is_file());
    let active = f.root.join("remote-home/.local/state/enclo/active.json");
    assert_eq!(
        fs::metadata(&active).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let run = |f: &Fixture, args: &[&str]| f.cli("session").arg("--").args(args).output().unwrap();
    let allowed = run(&f, &["enclo", "get", "ALLOWED"]);
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&allowed.stdout).unwrap()["ALLOWED"],
        "synthetic-fixture-value"
    );
    let denied = run(&f, &["enclo", "get", "PROXY_ONLY"]);
    assert!(!denied.status.success());
    assert!(!fs::read_to_string(f.root.join("requests"))
        .unwrap()
        .contains("PROXY_ONLY"));
    let proxy_args = [
        "enclo",
        "proxy",
        "--",
        "curl",
        "--silent",
        "--show-error",
        "--fail",
        "--max-time",
        "5",
        "--noproxy",
        "",
        &format!("http://127.0.0.1:{http}/"),
    ];
    let proxied = run(&f, &proxy_args);
    assert!(
        proxied.status.success(),
        "{}",
        String::from_utf8_lossy(&proxied.stderr)
    );
    assert_eq!(proxied.stdout, b"hello");
    let request = fs::read_to_string(f.root.join("http-requests"))
        .unwrap()
        .to_lowercase();
    // Credentials are only injected inside TLS, never into plaintext requests,
    // even when a rule matches the destination.
    assert!(!request.contains("authorization:"), "{request}");
    assert!(!request.contains("synthetic-fixture-value"), "{request}");
    let unauthenticated = run(
        &f,
        &[
            "curl",
            "--silent",
            "--max-time",
            "5",
            "--noproxy",
            "",
            "--proxy",
            &format!("http://127.0.0.1:{port}"),
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            &format!("http://127.0.0.1:{http}/"),
        ],
    );
    assert_eq!(unauthenticated.stdout, b"407");

    // The plaintext request never fetched the rule's secret.
    assert!(!fs::read_to_string(f.root.join("requests"))
        .unwrap()
        .contains("PROXY_ONLY"));
    let status = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["secrets"]["running"], true);
    let remote = PathBuf::from(status["secrets"]["remote_directory"].as_str().unwrap());
    assert_eq!(
        fs::metadata(&remote).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(!remote.join("ca.key").exists());
    let environment = fs::read_to_string(remote.join("env.sh")).unwrap();
    let serialized = status.to_string();
    assert!(!serialized.contains("http://enclo:"));
    assert!(environment.contains("ENCLO_PROXY="));
    assert!(!environment.contains("export HTTP_PROXY="));
    // Parse/TLS validation fails before disturbing the working service.
    fs::write(f.root.join("secrets.toml"), "[broken").unwrap();
    assert!(!f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    fs::write(f.root.join("secrets.toml"), policy).unwrap();
    // A valid profile whose forwarding fails rolls back both transport and policy.
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        f.root.join("profile.toml"),
        profile.replace(
            &format!("remote_proxy_port={port}"),
            &format!(
                "remote_proxy_port={}",
                occupied.local_addr().unwrap().port()
            ),
        ),
    )
    .unwrap();
    let failed = f.cli("connections").arg("reload").output().unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("previous configuration restored"));
    fs::write(f.root.join("profile.toml"), &profile).unwrap();
    assert!(run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    // Policy reload takes effect for new requests, while sessions remain independent.
    let marker = f.root.join("long-shell");
    f.children.push(
        f.cli("session")
            .args([
                "--",
                "sh",
                "-c",
                &format!("touch '{}'; sleep 30", marker.display()),
            ])
            .stderr(f.log("long-shell.log"))
            .spawn()
            .unwrap(),
    );
    wait_for(|| marker.exists());
    fs::write(
        f.root.join("secrets.toml"),
        policy.replace("allow = [\"ALLOWED\"]", "allow = []"),
    )
    .unwrap();
    assert!(f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(!run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    assert!(f.children[2].try_wait().unwrap().is_none());
    // A dead credential process makes the whole services generation unready.
    let status = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    let pid = status["secrets"]["pid"].as_u64().unwrap() as i32;
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    wait_for(|| !f.ready());
    assert!(f.children[2].try_wait().unwrap().is_none());
    assert!(run(&f, &["true"]).status.success());
    assert!(f.ready());
    assert!(!run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    assert!(!direct(&f, &["get", "ALLOWED"]).status.success());
    // Both individual transports can be disabled without changing access policy.
    fs::write(
        f.root.join("secrets.toml"),
        policy.replace("[proxy]\nenabled = true", "[proxy]\nenabled = false"),
    )
    .unwrap();
    assert!(f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    assert!(run(&f, &["sh", "-c", "test -z \"${ENCLO_PROXY-}\""])
        .status
        .success());
    fs::write(
        f.root.join("secrets.toml"),
        format!("{policy}\n[secrets.socket]\nenabled=false\n"),
    )
    .unwrap();
    fs::write(
        f.root.join("profile.toml"),
        format!("{profile}proxy_mode='implicit'\n"),
    )
    .unwrap();
    assert!(f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    assert!(
        run(&f, &["sh", "-c", "test \"$HTTP_PROXY\" = \"$ENCLO_PROXY\""])
            .status
            .success()
    );
    assert!(!run(&f, &["enclo", "get", "ALLOWED"]).status.success());
    assert!(run(&f, &proxy_args).status.success());
    let backend_pid: i32 = fs::read_to_string(f.root.join("backend.pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
    assert!(f.children[2].try_wait().unwrap().is_none());
    wait_for(|| unsafe { libc::kill(backend_pid, 0) } == -1);
    assert!(f
        .cli("sessions")
        .args(["stop", "--all"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!f.ready());
    assert!(!f.root.join("connections/profile/services-env").exists());
    assert!(f.root.join("remote-home/.local/bin/enclo").is_file());
    assert!(!active.exists());
    let unavailable = direct(&f, &["get", "ALLOWED"]);
    assert!(!unavailable.status.success());
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("no active enclo services"));
}

#[test]
#[ignore = "requires temporary sshd and local sockets"]
fn background_start_reports_readiness_failure_and_preserves_sessions() {
    let mut f = Fixture::new();
    f.start_sshd();
    let http = f.start_http();
    let port = unused_port();
    let profile = format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{port}:127.0.0.1:{http}'\n");
    fs::write(f.root.join("profile.toml"), &profile).unwrap();
    let central = f.root.join("config/enclo/connections");
    fs::create_dir_all(&central).unwrap();
    std::os::unix::fs::symlink(f.root.join("profile.toml"), central.join("profile.toml")).unwrap();
    std::os::unix::fs::symlink(f.root.join("ssh_config"), central.join("ssh_config")).unwrap();
    // Always stop the detached owner, even if an assertion panics.
    struct Stop(Command);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.output();
        }
    }
    let mut stop = f.cli("connections");
    stop.arg("stop");
    let _stop = Stop(stop);
    let one = f
        .cli("session")
        .args(["--", "printf", "one"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let two = f
        .cli("session")
        .args(["--", "printf", "two"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for (child, expected) in [(one, "one"), (two, "two")] {
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, expected.as_bytes());
    }
    let state = f.cli("connections").arg("status").output().unwrap();
    let state: serde_json::Value = serde_json::from_slice(&state.stdout).unwrap();
    assert_eq!(state["transport_ready"], true);
    assert!(http_get(port).ends_with("hello"));
    assert_eq!(
        fs::metadata(f.root.join("connections/profile/supervisor.log"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(f.shell(&["true"]).status.success());
    let duplicate = f.cli("connections").arg("start").output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already have"));
    assert!(f.shell(&["true"]).status.success());
    assert!(f
        .cli("connections")
        .arg("reload")
        .output()
        .unwrap()
        .status
        .success());
    let child = f
        .cli("session")
        .args(["--", "sleep", "30"])
        .spawn()
        .unwrap();
    f.children.push(child);
    wait_for(|| {
        let result = f.cli("sessions").arg("list").output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&result.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len()
            == 1
    });
    let before: serde_json::Value =
        serde_json::from_slice(&f.cli("connections").arg("status").output().unwrap().stdout)
            .unwrap();
    let restarted = f
        .cli("connections")
        .args(["restart", "--timeout-secs", "30"])
        .output()
        .unwrap();
    assert!(
        restarted.status.success(),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    let restarted: serde_json::Value = serde_json::from_slice(&restarted.stdout).unwrap();
    assert_ne!(before["supervisor_pid"], restarted["supervisor_pid"]);
    assert_eq!(restarted["transport_ready"], true);
    assert!(f.children.last_mut().unwrap().try_wait().unwrap().is_none());
    assert!(http_get(port).ends_with("hello"));
    // Bad edits must be rejected before stopping the working supervisor.
    fs::write(f.root.join("profile.toml"), "invalid = [").unwrap();
    assert!(!f
        .cli("connections")
        .arg("restart")
        .output()
        .unwrap()
        .status
        .success());
    let unchanged: serde_json::Value =
        serde_json::from_slice(&f.cli("connections").arg("status").output().unwrap().stdout)
            .unwrap();
    assert_eq!(unchanged["supervisor_pid"], restarted["supervisor_pid"]);
    fs::write(f.root.join("profile.toml"), &profile).unwrap();
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
    assert!(f.children.last_mut().unwrap().try_wait().unwrap().is_none());
    let mut failed = None;
    let occupied = TcpListener::bind(("127.0.0.1", port)).unwrap();
    wait_for(|| {
        let out = f.cli("connections").arg("start").output().unwrap();
        if String::from_utf8_lossy(&out.stderr).contains("already have") {
            return false;
        }
        failed = Some(out);
        true
    });
    let failed = failed.unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("failed to establish forward"));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("supervisor.log"));
    assert!(!f.ready());
    let blocked = f
        .cli("session")
        .args(["--", "touch"])
        .arg(f.root.join("must-not-execute"))
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    assert!(!f.root.join("must-not-execute").exists());
    drop(occupied);
    assert!(f
        .cli("connections")
        .arg("start")
        .output()
        .unwrap()
        .status
        .success());
    assert!(f.shell(&["true"]).status.success());
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
    assert!(f
        .cli("sessions")
        .args(["stop", "--all"])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
#[ignore = "binds a temporary unresponsive SSH endpoint"]
fn background_start_timeout_cleans_up() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        f.root.join("ssh_config"),
        format!(
            "Host fixture\n HostName 127.0.0.1\n Port {}\n",
            listener.local_addr().unwrap().port()
        ),
    )
    .unwrap();
    fs::write(
        f.root.join("profile.toml"),
        "[target]\nssh='fixture'\nconfig='ssh_config'\n",
    )
    .unwrap();
    let now = Instant::now();
    let result = f
        .cli("connections")
        .args(["start", "--timeout-secs", "1"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("timed out"));
    assert!(now.elapsed() < Duration::from_secs(15));
    assert!(!f.ready());
    let result = f.cli("connections").arg("status").output().unwrap();
    let status: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(status["supervisor_running"], false);
}

#[test]
#[ignore = "requires temporary sshd and local sockets"]
fn start_after_a_killed_supervisor_retires_its_orphaned_transport() {
    let mut f = Fixture::new();
    f.start_sshd();
    let http = f.start_http();
    let port = unused_port();
    // A leftover web journal for an unreachable Caddy must not block startup.
    let caddy = unused_port();
    let runtime = f.root.join("connections/profile");
    fs::write(
        f.root.join("profile.toml"),
        format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{port}:127.0.0.1:{http}'\n"),
    )
    .unwrap();
    struct Stop(Command);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.output();
        }
    }
    let mut stop = f.cli("connections");
    stop.arg("stop");
    let _stop = Stop(stop);
    let started = f.cli("connections").arg("start").output().unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let status: serde_json::Value =
        serde_json::from_slice(&f.cli("connections").arg("status").output().unwrap().stdout)
            .unwrap();
    let pid = status["supervisor_pid"].as_i64().unwrap() as i32;
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    wait_for(|| unsafe { libc::kill(pid, 0) } != 0);
    // The orphaned master still serves the forward.
    assert!(http_get(port).ends_with("hello"));
    fs::write(
        runtime.join("web-generation.json"),
        format!("{{\"config\":{{\"admin\":\"127.0.0.1:{caddy}\"}},\"master_pid\":1,\"master_inode\":0,\"master_device\":0}}"),
    )
    .unwrap();
    let restarted = f.cli("connections").arg("start").output().unwrap();
    assert!(
        restarted.status.success(),
        "{}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    assert!(!runtime.join("web-generation.json").exists());
    assert!(fs::read_dir(&runtime).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("web-pending-")));
    assert!(http_get(port).ends_with("hello"));
    assert!(f
        .cli("session")
        .args(["--", "true"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(f
        .cli("connections")
        .arg("stop")
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
#[ignore = "requires temporary sshd and local sockets"]
fn only_one_connection_can_claim_a_target() {
    let mut f = Fixture::new();
    f.start_sshd();
    let http = f.start_http();
    let other_runtime = f.root.join("other-runtime");
    fs::create_dir(&other_runtime).unwrap();
    fs::set_permissions(&other_runtime, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["a", "b"] {
        fs::write(
            f.root.join(format!("{name}.toml")),
            "[target]\nssh='fixture'\nconfig='ssh_config'\n[services.tunnel]\nenabled=true\n",
        )
        .unwrap();
    }
    let port = unused_port();
    // Connections that don't run the target client don't claim it.
    fs::write(
        f.root.join("c.toml"),
        format!("[target]\nssh='fixture'\nconfig='ssh_config'\n[[forwards]]\ndirection='local'\nspec='127.0.0.1:{port}:127.0.0.1:{http}'\n"),
    )
    .unwrap();
    let connections = |name: &str, action: &str, runtime: &std::path::Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file")
            .args(["connections", action, "--profile"])
            .arg(f.root.join(format!("{name}.toml")))
            .arg("--runtime-dir")
            .arg(runtime);
        cmd.output().unwrap()
    };
    struct Stop(Vec<Command>);
    impl Drop for Stop {
        fn drop(&mut self) {
            for cmd in &mut self.0 {
                let _ = cmd.output();
            }
        }
    }
    let mut stops = Vec::new();
    for (name, runtime) in [("a", &f.root), ("b", &other_runtime), ("c", &f.root)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file")
            .args(["connections", "stop", "--profile"])
            .arg(f.root.join(format!("{name}.toml")))
            .arg("--runtime-dir")
            .arg(runtime);
        stops.push(cmd);
    }
    let _stop = Stop(stops);
    let stderr =
        |output: &std::process::Output| String::from_utf8_lossy(&output.stderr).into_owned();

    let a = connections("a", "start", &f.root);
    assert!(a.status.success(), "{}", stderr(&a));
    let owner = f.root.join("remote-home/.local/state/enclo/owner.json");
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&owner).unwrap()).unwrap();
    assert_eq!(record["connection"], "a");

    // Another supervisor on this computer is refused before connecting.
    let local = connections("b", "start", &f.root);
    assert!(!local.status.success());
    assert!(
        stderr(&local).contains("in use by connection `a` from this computer"),
        "{}",
        stderr(&local)
    );
    // One this computer can't see is refused by the target's lock.
    let remote = connections("b", "start", &other_runtime);
    assert!(!remote.status.success());
    let message = stderr(&remote);
    assert!(
        message.contains("in use by connection `a` from "),
        "{message}"
    );
    assert!(!message.contains("this computer"), "{message}");
    assert!(message.contains(", started "), "{message}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&owner).unwrap()).unwrap()
            ["connection"],
        "a"
    );

    let c = connections("c", "start", &f.root);
    assert!(c.status.success(), "{}", stderr(&c));
    assert!(http_get(port).ends_with("hello"));

    // Stopping the owner releases the target.
    let stopped = connections("a", "stop", &f.root);
    assert!(stopped.status.success(), "{}", stderr(&stopped));
    wait_for(|| !owner.exists());
    let b = connections("b", "start", &other_runtime);
    assert!(b.status.success(), "{}", stderr(&b));
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&owner).unwrap()).unwrap();
    assert_eq!(record["connection"], "b");
    assert!(connections("b", "stop", &other_runtime).status.success());
    assert!(connections("c", "stop", &f.root).status.success());
}

#[test]
#[ignore = "requires temporary sshd and local sockets"]
fn replace_takes_a_target_over_without_closing_sessions() {
    let mut f = Fixture::new();
    f.start_sshd();
    let other_runtime = f.root.join("other-runtime");
    fs::create_dir(&other_runtime).unwrap();
    fs::set_permissions(&other_runtime, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["a", "b"] {
        fs::write(
            f.root.join(format!("{name}.toml")),
            "[target]\nssh='fixture'\nconfig='ssh_config'\n[services.tunnel]\nenabled=true\n",
        )
        .unwrap();
    }
    let enclo = |name: &str, args: &[&str], runtime: &std::path::Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_enclo"));
        cmd.env("ENCLO_LOG_TARGET", "file")
            .args(&args[..1])
            .args(if args[0] == "connections" {
                &args[1..2]
            } else {
                &[][..]
            })
            .arg("--profile")
            .arg(f.root.join(format!("{name}.toml")))
            .arg("--runtime-dir")
            .arg(runtime)
            .args(if args[0] == "connections" {
                &args[2..]
            } else {
                &args[1..]
            })
            .stdin(Stdio::null());
        cmd
    };
    struct Stop(Vec<Command>);
    impl Drop for Stop {
        fn drop(&mut self) {
            for cmd in &mut self.0 {
                let _ = cmd.output();
            }
        }
    }
    let _stop = Stop(vec![
        enclo("a", &["connections", "stop"], &f.root),
        enclo("b", &["connections", "stop"], &f.root),
        enclo("b", &["connections", "stop"], &other_runtime),
    ]);
    let run = |mut cmd: Command| cmd.output().unwrap();
    let stderr =
        |output: &std::process::Output| String::from_utf8_lossy(&output.stderr).into_owned();
    let status = |name: &str, runtime: &std::path::Path| -> serde_json::Value {
        serde_json::from_slice(&run(enclo(name, &["connections", "status"], runtime)).stdout)
            .unwrap()
    };
    let owner = f.root.join("remote-home/.local/state/enclo/owner.json");
    let owned_by = || -> String {
        serde_json::from_slice::<serde_json::Value>(&fs::read(&owner).unwrap()).unwrap()
            ["connection"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // The target's one set of published settings follows its owner.
    let active = f.root.join("remote-home/.local/state/enclo/active.json");
    let published_by = || -> String {
        let settings: serde_json::Value =
            serde_json::from_slice(&fs::read(&active).unwrap()).unwrap();
        assert!(
            std::path::Path::new(settings["generation"].as_str().unwrap()).is_dir(),
            "published generation is gone: {settings}"
        );
        settings["connection"].as_str().unwrap().to_owned()
    };

    let a = run(enclo("a", &["connections", "start"], &f.root));
    assert!(a.status.success(), "{}", stderr(&a));
    assert_eq!(published_by(), "a");
    // A session of the replaced connection outlives the takeover.
    let mut session = enclo("a", &["session", "--", "sleep", "30"], &f.root)
        .spawn()
        .unwrap();
    wait_for(|| {
        let mut list = Command::new(env!("CARGO_BIN_EXE_enclo"));
        list.env("ENCLO_LOG_TARGET", "file")
            .args(["sessions", "--profile"])
            .arg(f.root.join("a.toml"))
            .arg("--runtime-dir")
            .arg(&f.root)
            .arg("list");
        serde_json::from_slice::<Vec<serde_json::Value>>(&list.output().unwrap().stdout)
            .is_ok_and(|sessions| !sessions.is_empty())
    });

    // On this computer, the owner's supervisor is stopped the normal way.
    let refused = run(enclo("b", &["connections", "start"], &f.root));
    assert!(
        stderr(&refused).contains("or use --replace"),
        "{}",
        stderr(&refused)
    );
    let b = run(enclo("b", &["connections", "start", "--replace"], &f.root));
    assert!(b.status.success(), "{}", stderr(&b));
    assert_eq!(status("a", &f.root)["supervisor_running"], false);
    assert_eq!(owned_by(), "b");
    assert_eq!(published_by(), "b");
    assert!(session.try_wait().unwrap().is_none(), "session was closed");

    // From elsewhere, the owner is evicted and reports who replaced it.
    let b2 = run(enclo(
        "b",
        &["connections", "start", "--replace"],
        &other_runtime,
    ));
    assert!(b2.status.success(), "{}", stderr(&b2));
    assert_eq!(owned_by(), "b");
    wait_for(|| {
        status("b", &f.root)["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("replaced by connection `b` from "))
    });
    let evicted = status("b", &f.root);
    assert_eq!(evicted["supervisor_running"], true);
    assert_eq!(evicted["transport_ready"], false);
    // The evicted connection withdrew nothing of its replacement's.
    assert_eq!(published_by(), "b");
    assert_eq!(
        status("b", &other_runtime)["transport_ready"],
        true,
        "the replacement must stay connected"
    );

    // A session can take the target back.
    let back = run(enclo("a", &["session", "--replace", "--", "true"], &f.root));
    assert!(back.status.success(), "{}", stderr(&back));
    assert_eq!(owned_by(), "a");
    assert_eq!(published_by(), "a");
    wait_for(|| {
        status("b", &other_runtime)["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("replaced by connection `a` from "))
    });
    assert!(session.try_wait().unwrap().is_none(), "session was closed");
    let _ = session.kill();
    let _ = session.wait();
}

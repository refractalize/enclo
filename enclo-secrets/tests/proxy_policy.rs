#![cfg(target_os = "linux")]
//! Destination, Host and credential-injection policy of the HTTP proxy.
mod support;
use std::{
    fs,
    io::{ErrorKind, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Proxy {
    child: Child,
    addr: SocketAddr,
    dir: tempfile::TempDir,
}
impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Proxy {
    fn fetches(&self) -> String {
        fs::read_to_string(self.dir.path().join("fetches")).unwrap_or_default()
    }
    fn ca(&self) -> PathBuf {
        self.dir.path().join("ca.pem")
    }
    fn log(&self) -> String {
        fs::read_to_string(self.dir.path().join("proxy.log")).unwrap_or_default()
    }
}

/// Starts a proxy whose `TOKEN` secret is served by a fixture backend that
/// records every fetch. `proxy` is appended to the `[proxy]` table.
fn start(proxy: &str, rules: &str, upstream_ca: Option<&Path>) -> Proxy {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let backend = bin.join("enclo-secret-store-fixture");
    fs::write(
        &backend,
        r#"#!/usr/bin/python3
import sys,json,os
for line in sys.stdin:
 r=json.loads(line)
 with open(os.environ['FETCHES'],'a') as f:f.write(r['name']+'\n')
 print(json.dumps({'requestId':r['requestId'],'status':'ok','value':'fixture-secret'}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).unwrap();
    support::write_proxy_ca(dir.path());
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let config = dir.path().join("secrets.toml");
    fs::write(
        &config,
        format!(
            r#"
[[store.routes]]
patterns=["TOKEN"]
backend="fixture"
[[store.backends]]
name="fixture"
[secrets.socket]
enabled=false
[proxy]
enabled=true
listen="{addr}"
{proxy}
[proxy.tls]
ca_cert="ca.pem"
ca_key="ca.key"
{rules}
"#
        ),
    )
    .unwrap();
    let log = dir.path().join("proxy.log");
    let mut command = Command::new(env!("CARGO_BIN_EXE_enclo-secrets"));
    command
        .env("ENCLO_LOG_TARGET", "file")
        .env("RUST_LOG", "info")
        .env("PATH", &bin)
        .env("FETCHES", dir.path().join("fetches"))
        .args(["serve", "--config"])
        .arg(&config)
        .stdout(Stdio::from(fs::File::create(&log).unwrap()))
        .stderr(Stdio::from(fs::OpenOptions::new().append(true).open(&log).unwrap()));
    if let Some(ca) = upstream_ca {
        command.env("SSL_CERT_FILE", ca);
    }
    let mut proxy = Proxy { child: command.spawn().unwrap(), addr, dir };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !proxy.log().contains("HTTP listener on") {
        assert!(proxy.child.try_wait().unwrap().is_none(), "{}", proxy.log());
        assert!(Instant::now() < deadline, "{}", proxy.log());
        std::thread::sleep(Duration::from_millis(20));
    }
    proxy
}

fn send(proxy: &Proxy, request: &str) -> String {
    let mut client = TcpStream::connect(proxy.addr).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    support::exchange(&mut client, request)
}

/// A listener that records whether anything connected to it.
fn silent_upstream() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn assert_untouched(listener: &TcpListener) {
    assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

const LOCAL_RULE: &str = r#"
[[proxy.rules]]
domain="localhost"
auth={type="bearer",secret="TOKEN"}
[[proxy.rules]]
domain="127.0.0.1"
auth={type="header",name="x-api-key",secret="TOKEN"}
"#;

#[test]
fn non_public_destinations_are_refused_by_default() {
    let proxy = start("", LOCAL_RULE, None);
    let upstream = silent_upstream();
    let port = upstream.local_addr().unwrap().port();
    for host in ["127.0.0.1", "localhost", "LocalHost", "[::1]", "0.0.0.0", "169.254.169.254"] {
        let reply = send(
            &proxy,
            &format!("GET http://{host}:{port}/ HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"),
        );
        assert!(reply.starts_with("HTTP/1.1 403"), "{host}: {reply}");
        let (head, tunnel) = support::connect(proxy.addr, &proxy.ca(), &format!("{host}:{port}"), "localhost");
        assert!(head.starts_with("HTTP/1.1 403"), "{host}: {head}");
        assert!(tunnel.is_none());
    }
    assert_untouched(&upstream);
    assert_eq!(proxy.fetches(), "");
}

#[test]
fn plain_requests_need_an_absolute_uri_matching_the_host_header() {
    let proxy = start("allow_private_destinations=true", LOCAL_RULE, None);
    let upstream = silent_upstream();
    let port = upstream.local_addr().unwrap().port();
    for request in [
        // Rule matched on Host, request sent elsewhere.
        format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"),
        format!("GET http://localhost:{port}/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"),
        format!("GET https://localhost:{port}/ HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"),
    ] {
        let reply = send(&proxy, &request);
        assert!(reply.starts_with("HTTP/1.1 400"), "{request}: {reply}");
    }
    assert_untouched(&upstream);
}

#[test]
fn plaintext_requests_never_carry_credentials() {
    let proxy = start("private_destination_hosts=[\"localhost\", \"127.0.0.1\"]", LOCAL_RULE, None);
    for host in ["localhost", "127.0.0.1"] {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = upstream.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || {
            let (mut c, _) = upstream.accept().unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let head = support::read_head(&mut c);
            c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            head.to_ascii_lowercase()
        });
        let reply = send(
            &proxy,
            &format!("GET http://{host}:{port}/x?y HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"),
        );
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let head = worker.join().unwrap();
        assert!(head.starts_with("get /x?y http/1.1"), "{head}");
        assert!(head.contains(&format!("host: {host}:{port}")), "{head}");
        assert!(!head.contains("authorization"), "{head}");
        assert!(!head.contains("x-api-key"), "{head}");
    }
    assert_eq!(proxy.fetches(), "", "plaintext requests must not fetch secrets");
}

#[test]
fn tunnel_requests_must_target_the_connect_authority() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = support::Upstream::start(dir.path());
    let proxy = start("private_destination_hosts=[\"localhost\"]", LOCAL_RULE, Some(&upstream.ca_file));
    let target = format!("localhost:{}", upstream.addr.port());
    let (head, tls) = support::connect(proxy.addr, &proxy.ca(), &target, "localhost");
    let mut tls = tls.unwrap_or_else(|| panic!("{head}"));
    let reply = support::exchange(
        &mut tls,
        "GET / HTTP/1.1\r\nHost: attacker.example\r\nConnection: close\r\n\r\n",
    );
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
    assert_eq!(proxy.fetches(), "");
}

#[test]
fn injection_failures_do_not_reveal_details_to_clients() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = support::Upstream::start(dir.path());
    let rules = r#"
[[proxy.rules]]
domain="localhost"
auth={type="bearer",secret="UNROUTED_SECRET_NAME"}
"#;
    let proxy = start("allow_private_destinations=true", rules, Some(&upstream.ca_file));
    let target = format!("localhost:{}", upstream.addr.port());
    let (head, tls) = support::connect(proxy.addr, &proxy.ca(), &target, "localhost");
    let mut tls = tls.unwrap_or_else(|| panic!("{head}"));
    let reply = support::exchange(
        &mut tls,
        &format!("GET / HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"),
    );
    assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
    assert!(reply.ends_with("credential injection failed\n"), "{reply}");
    assert!(!reply.contains("UNROUTED_SECRET_NAME"), "{reply}");
}

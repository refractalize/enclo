#![cfg(target_os = "linux")]
//! Resource limits and input validation on the container-facing socket.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const MAX_REQUEST_LINE: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 64;

struct Service {
    child: Child,
    dir: tempfile::TempDir,
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Service {
    fn socket(&self) -> PathBuf {
        self.dir.path().join("secrets.sock")
    }
    fn fetches(&self) -> String {
        fs::read_to_string(self.dir.path().join("fetches")).unwrap_or_default()
    }
}

fn start() -> Service {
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
 print(json.dumps({'requestId':r['requestId'],'status':'ok','value':'v'}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).unwrap();
    let socket = dir.path().join("secrets.sock");
    let config = dir.path().join("secrets.toml");
    fs::write(
        &config,
        format!(
            r#"
[[store.routes]]
patterns=["*"]
backend="fixture"
[[store.backends]]
name="fixture"
[secrets.socket]
path={socket:?}
[secrets.access]
mode="allow-all"
"#
        ),
    )
    .unwrap();
    let log = dir.path().join("service.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_enclo-secrets"))
        .env("ENCLO_LOG_TARGET", "file")
        .env("PATH", &bin)
        .env("FETCHES", dir.path().join("fetches"))
        .args(["serve", "--config"])
        .arg(&config)
        .stdout(Stdio::from(fs::File::create(&log).unwrap()))
        .stderr(Stdio::from(fs::OpenOptions::new().append(true).open(&log).unwrap()))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(child.try_wait().unwrap().is_none(), "{}", fs::read_to_string(&log).unwrap_or_default());
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    Service { child, dir }
}

fn request(socket: &Path, name: &str) -> serde_json::Value {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    writeln!(stream, "{}", serde_json::json!({"requestId": 7, "name": name})).unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn oversized_request_lines_close_the_connection() {
    let service = start();
    let mut stream = UnixStream::connect(service.socket()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    // No newline: the service must stop reading at the cap and disconnect.
    let _ = stream.write_all(&vec![b'a'; MAX_REQUEST_LINE + 1024]);
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    assert!(reply.is_empty());
    assert_eq!(request(&service.socket(), "TOKEN")["status"], "ok");
}

#[test]
fn names_with_control_characters_are_rejected_before_any_backend_or_dialog() {
    let service = start();
    for name in ["TOKEN\nAllow: yes", "TOKEN?note=%0AAllow", "TOKEN\u{202e}", "TOKEN?x=%1b%5b2J"] {
        let reply = request(&service.socket(), name);
        assert_eq!(reply["status"], "notFound", "{name:?}");
        assert_eq!(reply["requestId"], 7);
    }
    assert_eq!(service.fetches(), "");
    assert_eq!(request(&service.socket(), "TOKEN?profile=a%20b")["status"], "ok");
}

#[test]
fn concurrent_connections_are_bounded() {
    let service = start();
    let idle: Vec<UnixStream> = (0..MAX_CONNECTIONS)
        .map(|_| UnixStream::connect(service.socket()).unwrap())
        .collect();
    // Let the service accept every idle connection.
    std::thread::sleep(Duration::from_millis(200));
    let mut waiting = UnixStream::connect(service.socket()).unwrap();
    writeln!(waiting, r#"{{"requestId":1,"name":"TOKEN"}}"#).unwrap();
    waiting.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut byte = [0];
    assert!(waiting.read(&mut byte).is_err(), "excess connection was served");
    drop(idle);
    waiting.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut line = String::new();
    BufReader::new(waiting).read_line(&mut line).unwrap();
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["status"], "ok");
}

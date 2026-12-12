//! Shared fixtures for proxy integration tests.
#![allow(dead_code)]
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    thread::JoinHandle,
    time::Duration,
};

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Writes the proxy's interception CA (`ca.pem`, `ca.key`) into `dir`.
pub fn write_proxy_ca(dir: &Path) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let cert = params.self_signed(&key).unwrap();
    fs::write(dir.join("ca.pem"), cert.pem()).unwrap();
    fs::write(dir.join("ca.key"), key.serialize_pem()).unwrap();
}

/// A one-shot HTTPS server for `localhost`, whose CA is written to
/// `ca_file` so the proxy can trust it through `SSL_CERT_FILE`.
pub struct Upstream {
    pub addr: SocketAddr,
    pub ca_file: PathBuf,
    worker: JoinHandle<String>,
}

impl Upstream {
    pub fn start(dir: &Path) -> Self {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let ca_file = dir.join("upstream-ca.pem");
        fs::write(&ca_file, ca.pem()).unwrap();
        let leaf_key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["localhost".into()])
            .unwrap()
            .signed_by(&leaf_key, &ca, &ca_key)
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let conn = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            let request = read_head(&mut tls);
            if request.is_empty() {
                return request;
            }
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            tls.conn.send_close_notify();
            let _ = tls.flush();
            request
        });
        Self { addr, ca_file, worker }
    }

    /// The request head the upstream received, lowercased.
    pub fn request(self) -> String {
        self.worker.join().unwrap().to_ascii_lowercase()
    }
}

/// Reads an HTTP message head (through the blank line).
pub fn read_head(stream: &mut impl Read) -> String {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        if stream.read(&mut byte).unwrap_or(0) == 0 {
            break;
        }
        head.push(byte[0]);
    }
    String::from_utf8_lossy(&head).into_owned()
}

/// Sends `CONNECT authority` through the proxy. Returns the CONNECT response
/// head and, when it was accepted, a TLS stream trusting the proxy CA.
pub fn connect(
    proxy: SocketAddr,
    proxy_ca: &Path,
    authority: &str,
    server_name: &str,
) -> (String, Option<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>) {
    let mut tcp = TcpStream::connect(proxy).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(tcp, "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").unwrap();
    let head = read_head(&mut tcp);
    if !head.starts_with("HTTP/1.1 200") {
        return (head, None);
    }
    let mut roots = rustls::RootCertStore::empty();
    let pem = fs::read(proxy_ca).unwrap();
    for cert in rustls_pemfile_certs(&pem) {
        roots.add(cert).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let conn = rustls::ClientConnection::new(
        Arc::new(config),
        rustls::pki_types::ServerName::try_from(server_name.to_string()).unwrap(),
    )
    .unwrap();
    (head, Some(rustls::StreamOwned::new(conn, tcp)))
}

/// Sends a raw request over `stream` and returns the full response text.
pub fn exchange(stream: &mut (impl Read + Write), request: &str) -> String {
    stream.write_all(request.as_bytes()).unwrap();
    stream.flush().unwrap();
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).into_owned()
}

fn rustls_pemfile_certs(pem: &[u8]) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    use base64::Engine;
    let text = std::str::from_utf8(pem).unwrap();
    let mut certs = Vec::new();
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        match line.trim() {
            "-----BEGIN CERTIFICATE-----" => {
                inside = true;
                body.clear();
            }
            "-----END CERTIFICATE-----" => {
                inside = false;
                let der = base64::engine::general_purpose::STANDARD.decode(&body).unwrap();
                certs.push(rustls::pki_types::CertificateDer::from(der));
            }
            other if inside => body.push_str(other),
            _ => {}
        }
    }
    certs
}

/// Reads one line from a buffered stream.
pub fn read_line(stream: impl Read) -> String {
    let mut line = String::new();
    let _ = BufReader::new(stream).read_line(&mut line);
    line
}

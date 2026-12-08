//! Verify Caddy's certificate at the actual preview listener, without touching the application.
use super::*;
use tokio::net::TcpStream;
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer, ServerName},
        ClientConfig, RootCertStore,
    },
    TlsConnector,
};

impl Endpoint<'_> {
    pub(super) async fn verify_preview(&self, hostname: &str) -> Result<()> {
        let mut roots = RootCertStore::empty();
        if let Some(path) = &self.config.ca_certificate {
            for cert in CertificateDer::pem_file_iter(path)
                .with_context(|| format!("read preview CA {}", path.display()))?
            {
                roots.add(cert?)?;
            }
        } else {
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs()?);
        }
        ensure!(
            !roots.is_empty(),
            "no trusted roots for HTTPS preview {hostname}"
        );
        let client =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(client));
        let name = ServerName::try_from(hostname.to_owned())?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for address in self.listeners().await? {
            // Caddy may provision the certificate asynchronously after installing the route.
            loop {
                let handshake = async {
                    let stream = TcpStream::connect(address).await?;
                    connector.connect(name.clone(), stream).await
                };
                let result = tokio::time::timeout_at(deadline, handshake)
                    .await
                    .with_context(|| {
                        format!("TLS handshake timed out for {hostname} at {address}")
                    })?;
                match result {
                    Ok(_) => break,
                    Err(error)
                        if tokio::time::Instant::now() + Duration::from_millis(250) >= deadline =>
                    {
                        return Err(error).with_context(|| {
                            format!("verify TLS certificate for {hostname} at {address}")
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        }
        Ok(())
    }
}

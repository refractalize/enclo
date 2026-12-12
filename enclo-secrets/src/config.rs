use serde::Deserialize;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};
use wildmatch::WildMatch;

use crate::access::AccessConfig;
use crate::store::config::StoreConfig;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub store: StoreConfig,

    #[serde(default)]
    pub secrets: SecretsConfig,

    #[serde(default)]
    pub proxy: ProxyConfig,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SecretsConfig {
    #[serde(default)]
    pub socket: SocketSecretsConfig,
    #[serde(default)]
    pub access: AccessConfig,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocketSecretsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub path: Option<PathBuf>,
}

impl Default for SocketSecretsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    #[serde(default)]
    pub enabled: bool,
    pub listen: Option<SocketAddr>,
    pub tls: Option<TlsConfig>,
    pub auth: Option<ProxyAuthConfig>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Permit connections to loopback, link-local, private, CGNAT and other
    /// non-public addresses. Off by default to prevent the proxy from being
    /// used to reach services on the host or its network.
    #[serde(default)]
    pub allow_private_destinations: bool,
    /// Host name patterns that may connect to non-public addresses even when
    /// `allow_private_destinations` is false. Matched case-insensitively
    /// against the requested host, like rule domains.
    #[serde(default)]
    pub private_destination_hosts: Vec<String>,
}

/// Case-insensitive wildcard host match. `*` matches any sequence, including
/// dots; `?` matches one character.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    WildMatch::new(&pattern.to_ascii_lowercase()).matches(&host.to_ascii_lowercase())
}

impl ProxyConfig {
    pub fn match_rule(&self, host: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| host_matches(&r.domain, host))
    }

    /// Whether `host` may resolve to a non-public address.
    pub fn private_destination_allowed(&self, host: &str) -> bool {
        self.allow_private_destinations
            || self
                .private_destination_hosts
                .iter()
                .any(|pattern| host_matches(pattern, host))
    }
}

/// A pattern such as `*github.com` also matches `evilgithub.com`.
fn has_unanchored_wildcard(pattern: &str) -> bool {
    pattern
        .match_indices('*')
        .any(|(index, _)| !matches!(pattern[index + 1..].chars().next(), None | Some('.') | Some('*')))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub ca_cert: PathBuf,
    pub ca_key: PathBuf,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ProxyAuthConfig {
    pub username: String,
    pub password_hash: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub domain: String,
    pub auth: AuthConfig,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum AuthConfig {
    /// Atomic Codex access token and account ID, restricted to its HTTPS API.
    Codex {
        secret: String,
    },
    Bearer {
        secret: String,
    },
    Basic {
        username: String,
        secret: String,
    },
    Header {
        name: String,
        secret: String,
    },
}

impl Config {
    /// Loads the config, replacing `proxy.listen` with `listen` (when given)
    /// before validation, so an overridden address need not be in the file.
    pub fn from_file_with_listen(path: &Path, listen: Option<SocketAddr>) -> anyhow::Result<Self> {
        Self::from_file_for_service(path, listen, false)
    }

    pub fn from_file_for_service(path: &Path, listen: Option<SocketAddr>, store_only: bool) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("failed to read config {}: {e}", path.display()))?;
        let mut config: Config = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("failed to parse config {}: {e}", path.display()))?;
        if listen.is_some() {
            config.proxy.listen = listen;
        }

        if store_only {
            config.proxy.enabled = false;
            config.secrets.socket.enabled = true;
        }

        let base = path.parent().unwrap_or(Path::new("."));
        config.resolve_paths(base);
        config.validate(path)?;

        Ok(config)
    }

    fn resolve_paths(&mut self, base: &Path) {
        if let Some(tls) = &mut self.proxy.tls {
            tls.ca_cert = resolve_path(base, &tls.ca_cert);
            tls.ca_key = resolve_path(base, &tls.ca_key);
        }
    }

    fn validate(&self, path: &Path) -> anyhow::Result<()> {
        if self.proxy.enabled {
            match self.proxy.listen {
                None => anyhow::bail!(
                    "proxy.listen is required when proxy.enabled is true in {}",
                    path.display()
                ),
                Some(addr) if addr.port() == 0 => anyhow::bail!(
                    "proxy.listen must use a fixed port, not 0, in {}",
                    path.display()
                ),
                Some(_) => {}
            }
            if self.proxy.tls.is_none() {
                anyhow::bail!(
                    "proxy.tls is required when proxy.enabled is true in {}",
                    path.display()
                );
            }
        }

        for pattern in self
            .proxy
            .rules
            .iter()
            .map(|rule| &rule.domain)
            .chain(&self.proxy.private_destination_hosts)
        {
            if pattern.trim().is_empty() {
                anyhow::bail!("proxy host patterns must not be empty in {}", path.display());
            }
            if has_unanchored_wildcard(pattern) {
                tracing::warn!(
                    pattern = pattern.as_str(),
                    "proxy host pattern has '*' not followed by '.'; it also matches unrelated \
                     domains (e.g. '*github.com' matches 'evilgithub.com'); prefer '*.github.com'"
                );
            }
        }

        crate::access::validate(&self.secrets.access)
            .map_err(|error| anyhow::anyhow!("{error} in {}", path.display()))?;

        if !self.secrets.socket.enabled && !self.proxy.enabled {
            anyhow::bail!(
                "at least one of secrets.socket or proxy must be enabled in {}",
                path.display()
            );
        }

        Ok(())
    }
}

fn resolve_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(domain: &str) -> Rule {
        Rule {
            domain: domain.into(),
            auth: AuthConfig::Bearer { secret: "S".into() },
        }
    }

    #[test]
    fn rule_matching_ignores_case() {
        let proxy = ProxyConfig {
            rules: vec![rule("API.GitHub.com"), rule("*.Example.org")],
            ..Default::default()
        };
        assert!(proxy.match_rule("api.github.com").is_some());
        assert!(proxy.match_rule("API.GITHUB.COM").is_some());
        assert!(proxy.match_rule("Foo.EXAMPLE.org").is_some());
        assert!(proxy.match_rule("github.com").is_none());
        assert!(proxy.match_rule("evilexample.org").is_none());
    }

    #[test]
    fn private_destination_allowlist_is_case_insensitive() {
        let proxy = ProxyConfig {
            private_destination_hosts: vec!["*.Corp.Internal".into()],
            ..Default::default()
        };
        assert!(proxy.private_destination_allowed("git.CORP.internal"));
        assert!(!proxy.private_destination_allowed("localhost"));
        let open = ProxyConfig { allow_private_destinations: true, ..Default::default() };
        assert!(open.private_destination_allowed("localhost"));
    }

    #[test]
    fn unanchored_wildcards_are_detected() {
        assert!(has_unanchored_wildcard("*github.com"));
        assert!(has_unanchored_wildcard("eu.*github.com"));
        assert!(!has_unanchored_wildcard("api*.github.com"));
        assert!(!has_unanchored_wildcard("*.github.com"));
        assert!(!has_unanchored_wildcard("github.com"));
        assert!(!has_unanchored_wildcard("*"));
    }
}

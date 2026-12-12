//! Upstream destination policy.
//!
//! The proxy resolves a destination once, checks every resolved address it
//! might use, and connects only to an address that passed the check, so a
//! name cannot be re-resolved to a different (private) address between the
//! check and the connection.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::TcpStream;

use crate::config::ProxyConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum DestinationError {
    /// The destination resolves only to addresses the policy refuses.
    Forbidden,
    /// Resolution or connection failed. Details are for local logs only.
    Unreachable(String),
}

/// Lowercases a URI host and removes IPv6 brackets.
pub fn normalize_host(host: &str) -> String {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .to_ascii_lowercase()
}

/// Whether an address is outside the public unicast internet: loopback,
/// unspecified, private (RFC 1918 / ULA), link-local, CGNAT, multicast,
/// broadcast, documentation, benchmarking or reserved ranges. IPv4 embedded
/// in IPv6 (mapped, compatible, NAT64, 6to4) is checked as IPv4.
pub fn is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => is_non_public_v6(v6),
    }
}

fn is_non_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || a == 0 // 0.0.0.0/8 "this network"
        || (a == 100 && (b & 0xc0) == 64) // 100.64.0.0/10 CGNAT
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
        || (a == 198 && (b & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || a >= 240 // 240.0.0.0/4 reserved
}

fn is_non_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_non_public_v4(v4);
    }
    let segments = ip.segments();
    // IPv4-compatible ::a.b.c.d (deprecated, but still routed by some stacks).
    if segments[..6] == [0; 6] {
        return ip.is_unspecified()
            || ip.is_loopback()
            || is_non_public_v4(Ipv4Addr::from(u128::from(ip) as u32));
    }
    // NAT64 64:ff9b::/96 and 64:ff9b:1::/48 embed an IPv4 destination.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] || segments[..3] == [0x64, 0xff9b, 1] {
        return is_non_public_v4(Ipv4Addr::from(u128::from(ip) as u32));
    }
    // 6to4 2002::/16 embeds an IPv4 address in segments 1-2.
    if segments[0] == 0x2002 {
        let v4 = Ipv4Addr::from(((segments[1] as u32) << 16) | segments[2] as u32);
        if is_non_public_v4(v4) {
            return true;
        }
    }
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
        || (segments[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (segments[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated)
        || (segments[0] == 0x2001 && segments[1] == 0x0db8) // documentation
        || (segments[0] == 0x0100 && segments[1..4] == [0, 0, 0]) // 100::/64 discard
}

/// Addresses from `resolved` that the policy permits for `host`.
pub fn permitted_addrs(
    host: &str,
    resolved: impl IntoIterator<Item = SocketAddr>,
    policy: &ProxyConfig,
) -> Vec<SocketAddr> {
    let allow_private = policy.private_destination_allowed(host);
    resolved
        .into_iter()
        .filter(|addr| allow_private || !is_non_public(addr.ip()))
        .collect()
}

/// Resolves `host`, applies the destination policy, and connects to the first
/// reachable permitted address.
pub async fn connect(
    host: &str,
    port: u16,
    policy: &ProxyConfig,
) -> Result<TcpStream, DestinationError> {
    let host = normalize_host(host);
    let resolved: Vec<SocketAddr> = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .map_err(|_| DestinationError::Unreachable(format!("resolving {host} timed out")))?
    .map_err(|e| DestinationError::Unreachable(format!("resolving {host}: {e}")))?
    .collect();
    if resolved.is_empty() {
        return Err(DestinationError::Unreachable(format!("{host} has no addresses")));
    }
    let permitted = permitted_addrs(&host, resolved.iter().copied(), policy);
    if permitted.is_empty() {
        tracing::warn!(
            host = host.as_str(),
            addresses = ?resolved,
            "refusing proxy destination with non-public addresses; \
             set proxy.allow_private_destinations or proxy.private_destination_hosts to permit it"
        );
        return Err(DestinationError::Forbidden);
    }

    let mut last_error = String::new();
    for addr in permitted {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last_error = format!("connecting to {host} ({addr}): {e}"),
            Err(_) => last_error = format!("connecting to {host} ({addr}) timed out"),
        }
    }
    Err(DestinationError::Unreachable(last_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_addresses_are_detected() {
        for ip in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
            "255.255.255.255",
            "224.0.0.1",
            "198.18.0.1",
            "192.0.0.8",
            "240.0.0.1",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
        ] {
            assert!(is_non_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn public_addresses_are_permitted() {
        for ip in [
            "1.1.1.1",
            "140.82.112.3",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
        ] {
            assert!(!is_non_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn policy_filters_only_non_public_addresses() {
        let addrs: Vec<SocketAddr> =
            vec!["127.0.0.1:80".parse().unwrap(), "1.1.1.1:80".parse().unwrap()];
        let strict = ProxyConfig::default();
        assert_eq!(
            permitted_addrs("mixed.example", addrs.clone(), &strict),
            vec!["1.1.1.1:80".parse::<SocketAddr>().unwrap()]
        );
        let listed = ProxyConfig {
            private_destination_hosts: vec!["mixed.example".into()],
            ..Default::default()
        };
        assert_eq!(permitted_addrs("MIXED.example", addrs.clone(), &listed).len(), 2);
        assert!(permitted_addrs("other.example", addrs[..1].to_vec(), &listed).is_empty());
    }

    #[tokio::test]
    async fn loopback_destinations_are_refused_by_default() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        for host in ["127.0.0.1", "localhost", "LOCALHOST", "[::1]"] {
            assert!(matches!(
                connect(host, port, &ProxyConfig::default()).await,
                Err(DestinationError::Forbidden)
            ), "{host}");
        }
        let open = ProxyConfig { allow_private_destinations: true, ..Default::default() };
        assert!(connect("127.0.0.1", port, &open).await.is_ok());
    }

    #[test]
    fn hosts_are_normalized() {
        assert_eq!(normalize_host("[::1]"), "::1");
        assert_eq!(normalize_host("API.GitHub.com"), "api.github.com");
    }
}

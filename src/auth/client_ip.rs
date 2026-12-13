// SPDX-License-Identifier: AGPL-3.0-only
//! Client IP resolution. `X-Forwarded-For` is honored only when the peer is a trusted proxy.

use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use ipnet::IpNet;

/// Looks like a reverse proxy we were not told about: a private peer forwarding requests.
fn untrusted_local_proxy(peer: IpAddr, headers: &HeaderMap) -> bool {
    let private = match peer {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    };
    private && headers.contains_key("x-forwarded-for")
}

pub fn resolve(peer: Option<SocketAddr>, headers: &HeaderMap, trusted: &[IpNet]) -> Option<IpAddr> {
    let peer_ip = peer.map(|p| p.ip())?;
    if !trusted.iter().any(|net| net.contains(&peer_ip)) {
        if trusted.is_empty() && untrusted_local_proxy(peer_ip, headers) {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    proxy = %peer_ip,
                    "requests arrive through a reverse proxy but TRUSTED_PROXIES is empty: every \
                     client shares the proxy's IP, so login rate limiting can lock everyone out \
                     and the audit log shows the proxy address. Set TRUSTED_PROXIES={peer_ip}"
                );
            }
        }
        return Some(peer_ip);
    }
    // Walk X-Forwarded-For from the right, skipping trusted hops.
    let xff = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect::<Vec<_>>();
    for hop in xff.iter().rev() {
        match hop.parse::<IpAddr>() {
            Ok(ip) if trusted.iter().any(|net| net.contains(&ip)) => continue,
            Ok(ip) => return Some(ip),
            Err(_) => break,
        }
    }
    Some(peer_ip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn ignores_xff_from_untrusted_peer() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        let peer: SocketAddr = "8.8.8.8:1000".parse().unwrap();
        assert_eq!(
            resolve(Some(peer), &h, &[]),
            Some("8.8.8.8".parse().unwrap())
        );
    }

    #[test]
    fn uses_xff_from_trusted_proxy() {
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_static("6.6.6.6, 1.2.3.4, 10.0.0.2"),
        );
        let peer: SocketAddr = "10.0.0.1:1000".parse().unwrap();
        let trusted = vec!["10.0.0.0/8".parse().unwrap()];
        assert_eq!(
            resolve(Some(peer), &h, &trusted),
            Some("1.2.3.4".parse().unwrap())
        );
    }
}

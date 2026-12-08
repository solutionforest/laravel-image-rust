//! Remote source fetching (`from_url`) with SSRF protection.
//!
//! HTTPS-only by default; every hop is checked against an optional host allowlist and against
//! blocked address ranges (loopback, private, link-local, metadata, multicast, unspecified).

use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;

use crate::Error;

const DEFAULT_MAX_BYTES: u64 = 32 << 20;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_REDIRECTS: usize = 3;

/// Configuration for [`crate::Image::from_url_with`].
///
/// With an empty allowlist any public host is allowed; the resolved IP is still checked on every
/// redirect. Entries may be exact (`images.example.com`) or subdomain wildcards
/// (`*.example.com`).
#[derive(Clone, Debug)]
pub struct RemoteSource {
    /// Host allowlist. Empty allows any public host.
    pub allowed_hosts: Vec<String>,
    /// Maximum response body size in bytes (`0` uses the 32 MiB default).
    pub max_bytes: u64,
    /// Timeout for the whole fetch, including redirects (`Duration::ZERO` uses the 10s default).
    pub timeout: Duration,
    /// Maximum redirect hops (`0` uses the default of 3).
    pub max_redirects: usize,
    /// Allow plaintext `http://` URLs (default `false`: HTTPS only).
    pub allow_http: bool,
}

impl Default for RemoteSource {
    fn default() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            max_bytes: DEFAULT_MAX_BYTES,
            timeout: DEFAULT_TIMEOUT,
            max_redirects: DEFAULT_MAX_REDIRECTS,
            allow_http: false,
        }
    }
}

impl RemoteSource {
    fn normalized(&self) -> Self {
        let mut cfg = self.clone();
        if cfg.max_bytes == 0 {
            cfg.max_bytes = DEFAULT_MAX_BYTES;
        }
        if cfg.timeout.is_zero() {
            cfg.timeout = DEFAULT_TIMEOUT;
        }
        if cfg.max_redirects == 0 {
            cfg.max_redirects = DEFAULT_MAX_REDIRECTS;
        }
        cfg
    }
}

pub(crate) async fn fetch(raw_url: &str, options: &RemoteSource) -> Result<Vec<u8>, Error> {
    install_crypto_provider();
    let cfg = options.normalized();
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(cfg.timeout)
        .build()
        .map_err(|e| Error::RemoteSource(e.to_string()))?;

    let mut current = validate_url(raw_url, &cfg).await?;
    for _hop in 0..=cfg.max_redirects {
        let response = client
            .get(current.clone())
            .send()
            .await
            .map_err(|e| Error::RemoteSource(e.to_string()))?;

        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::RemoteSource("redirect without Location".to_owned()))?;
            let next = current
                .join(location)
                .map_err(|e| Error::RemoteSource(e.to_string()))?;
            current = validate_url(next.as_str(), &cfg).await?;
            continue;
        }

        if !response.status().is_success() {
            return Err(Error::RemoteSource(format!(
                "remote source returned HTTP {}",
                response.status()
            )));
        }

        if let Some(content_type) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            let media = content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !media.starts_with("image/") && media != "application/octet-stream" {
                return Err(Error::RemoteSource(format!(
                    "remote source is not an image ({media})"
                )));
            }
        }

        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| Error::RemoteSource(e.to_string()))?
        {
            if body.len().saturating_add(chunk.len()) as u64 > cfg.max_bytes {
                return Err(Error::FileTooLarge {
                    max_size: cfg.max_bytes,
                });
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(body);
    }

    Err(Error::RemoteSource(
        "remote source redirected too many times".to_owned(),
    ))
}

async fn validate_url(raw_url: &str, cfg: &RemoteSource) -> Result<Url, Error> {
    let url =
        Url::parse(raw_url.trim()).map_err(|e| Error::RemoteSource(format!("invalid URL: {e}")))?;
    match url.scheme() {
        "https" => {}
        "http" if cfg.allow_http => {}
        other => {
            return Err(Error::RemoteSource(format!(
                "URL scheme `{other}` is not allowed"
            )));
        }
    }
    let host = url
        .host_str()
        .ok_or_else(|| Error::RemoteSource("URL has no host".to_owned()))?;
    if !host_allowed(host, &cfg.allowed_hosts) {
        return Err(Error::RemoteSource(format!(
            "host `{host}` is not allowlisted"
        )));
    }
    resolve_public_ips(host, url.port_or_known_default().unwrap_or(443)).await?;
    Ok(url)
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    for entry in allowed {
        let entry = entry.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if let Some(suffix) = entry.strip_prefix("*.") {
            if host == suffix || host.ends_with(&format!(".{suffix}")) {
                return true;
            }
            continue;
        }
        if host == entry {
            return true;
        }
    }
    false
}

async fn resolve_public_ips(host: &str, port: u16) -> Result<Vec<IpAddr>, Error> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(Error::RemoteSource(format!(
                "host `{host}` resolves to a blocked address"
            )));
        }
        return Ok(vec![ip]);
    }

    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| Error::RemoteSource(format!("could not resolve `{host}`: {e}")))?;
    let mut ips = Vec::new();
    for addr in addrs {
        let ip = addr.ip();
        if is_blocked_ip(ip) {
            return Err(Error::RemoteSource(format!(
                "host `{host}` resolves to a blocked address"
            )));
        }
        ips.push(ip);
    }
    if ips.is_empty() {
        return Err(Error::RemoteSource(format!(
            "host `{host}` has no addresses"
        )));
    }
    Ok(ips)
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
            {
                return true;
            }
            v6.to_ipv4_mapped().is_some_and(is_blocked_v4)
        }
    }
}

fn is_blocked_v4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || octets[0] >= 240
}

#[expect(
    deprecated,
    reason = "ring is the crypto provider enabled by this crate; the post-quantum aws-lc-rs provider is out of scope"
)]
fn install_crypto_provider() {
    // Idempotent: `rustls` returns `Err` when a process-wide provider is already installed, which
    // is harmless. Binding to `_installed` keeps the result from being reported as unused.
    let _installed = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::{RemoteSource, host_allowed, is_blocked_ip, validate_url};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn blocks_private_loopback_link_local_and_metadata() {
        let blocked = [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6("fd00::1".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
            IpAddr::V6("fe80::1".parse().unwrap_or(Ipv6Addr::LOCALHOST)),
        ];
        for ip in blocked {
            assert!(is_blocked_ip(ip), "{ip} should be blocked");
        }
    }

    #[test]
    fn allows_public_addresses() {
        for raw in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = raw.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
            assert!(!is_blocked_ip(ip), "{raw} should be allowed");
        }
    }

    #[test]
    fn allowlist_matches_exact_and_wildcard_only() {
        let allowed = vec![
            "images.example.com".to_owned(),
            "*.cdn.example.com".to_owned(),
        ];
        assert!(host_allowed("images.example.com", &allowed));
        assert!(host_allowed("a.cdn.example.com", &allowed));
        assert!(!host_allowed(
            "example.com.evil.net",
            &["*.example.com".to_owned()]
        ));
        assert!(!host_allowed("evil.example.net", &allowed));
    }

    #[tokio::test]
    async fn redirect_target_validation_rejects_private_ip() {
        let cfg = RemoteSource::default();
        for target in [
            "https://10.1.2.3/photo.jpg",
            "https://127.0.0.1/photo.jpg",
            "https://169.254.169.254/photo.jpg",
            "https://[::1]/photo.jpg",
        ] {
            assert!(
                validate_url(target, &cfg).await.is_err(),
                "redirect target {target} was not rejected"
            );
        }
    }
}

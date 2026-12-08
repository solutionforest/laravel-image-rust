//! Remote source fetching (`from_url`) with SSRF protection.
//!
//! HTTPS-only by default; every hop is checked against an optional host allowlist and against
//! blocked address ranges (loopback, private, link-local, metadata, multicast, unspecified, and
//! IPv6 transition prefixes). DNS resolution runs inside a custom [`reqwest::dns::Resolve`]
//! implementation so `reqwest` connects exclusively to the validated public IP addresses (no
//! DNS-rebinding TOCTOU window).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;

use crate::Error;

const DEFAULT_MAX_BYTES: u64 = 32 << 20;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_MAX_REDIRECTS: usize = 3;
const SNIFF_BYTES: usize = 12;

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

/// Custom DNS resolver for `reqwest` that rejects any hostname resolving to a blocked IP address
/// right before TCP connect, eliminating DNS-rebinding TOCTOU windows.
#[derive(Debug, Default)]
struct SafeDnsResolver;

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            let validated = filter_public_addrs(&host, addrs)
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            let iter: Addrs = Box::new(validated.into_iter());
            Ok(iter)
        })
    }
}

fn filter_public_addrs(
    host: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, io::Error> {
    let mut out = Vec::new();
    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("host `{host}` resolves to a blocked address"),
            ));
        }
        out.push(addr);
    }
    if out.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("host `{host}` has no addresses"),
        ));
    }
    Ok(out)
}

pub(crate) async fn fetch(raw_url: &str, options: &RemoteSource) -> Result<Vec<u8>, Error> {
    fetch_with_resolver(raw_url, options, Arc::new(SafeDnsResolver)).await
}

async fn fetch_with_resolver(
    raw_url: &str,
    options: &RemoteSource,
    resolver: Arc<dyn Resolve>,
) -> Result<Vec<u8>, Error> {
    install_crypto_provider();
    let cfg = options.normalized();
    tokio::time::timeout(cfg.timeout, fetch_inner(raw_url, &cfg, resolver))
        .await
        .map_err(|_| Error::RemoteSource("remote source timed out".to_owned()))?
}

async fn fetch_inner(
    raw_url: &str,
    cfg: &RemoteSource,
    resolver: Arc<dyn Resolve>,
) -> Result<Vec<u8>, Error> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .dns_resolver(resolver)
        .timeout(cfg.timeout)
        .build()
        .map_err(|e| Error::RemoteSource(e.to_string()))?;

    let mut current = validate_url(raw_url, cfg)?;
    for hop in 0..=cfg.max_redirects {
        let response = client
            .get(current.clone())
            .header(ACCEPT, "image/avif,image/webp,image/*,*/*;q=0.8")
            .send()
            .await
            .map_err(|e| Error::RemoteSource(e.to_string()))?;

        if response.status().is_redirection() {
            if hop == cfg.max_redirects {
                return Err(Error::RemoteSource(
                    "remote source redirected too many times".to_owned(),
                ));
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::RemoteSource("redirect without Location".to_owned()))?;
            let next = current
                .join(location)
                .map_err(|e| Error::RemoteSource(e.to_string()))?;
            current = validate_url(next.as_str(), cfg)?;
            continue;
        }

        if !response.status().is_success() {
            return Err(Error::RemoteSource(format!(
                "remote source returned HTTP {}",
                response.status()
            )));
        }

        if response
            .content_length()
            .is_some_and(|len| len > cfg.max_bytes)
        {
            return Err(Error::FileTooLarge {
                max_size: cfg.max_bytes,
            });
        }

        check_content_type(response.headers().get(CONTENT_TYPE))?;
        return read_image_body(response, cfg.max_bytes).await;
    }

    Err(Error::RemoteSource(
        "remote source redirected too many times".to_owned(),
    ))
}

fn check_content_type(header: Option<&reqwest::header::HeaderValue>) -> Result<(), Error> {
    let Some(value) = header else {
        return Ok(());
    };
    let raw = value
        .to_str()
        .map_err(|_| Error::RemoteSource("remote source has invalid Content-Type".to_owned()))?;
    let media = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media.is_empty() {
        return Ok(());
    }
    if media == "image/svg+xml" {
        return Err(Error::RemoteSource(format!(
            "remote source is not a supported raster image ({media})"
        )));
    }
    if media.starts_with("image/") || media == "application/octet-stream" {
        return Ok(());
    }
    Err(Error::RemoteSource(format!(
        "remote source is not an image ({media})"
    )))
}

async fn read_image_body(
    mut response: reqwest::Response,
    max_bytes: u64,
) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    let mut sniffed = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Error::RemoteSource(e.to_string()))?
    {
        if body.len().saturating_add(chunk.len()) as u64 > max_bytes {
            return Err(Error::FileTooLarge {
                max_size: max_bytes,
            });
        }
        body.extend_from_slice(&chunk);
        if !sniffed && body.len() >= SNIFF_BYTES {
            if !looks_like_image(&body) {
                return Err(Error::RemoteSource(
                    "remote source payload is not a supported image".to_owned(),
                ));
            }
            sniffed = true;
        }
    }
    if !sniffed && !looks_like_image(&body) {
        return Err(Error::RemoteSource(
            "remote source payload is not a supported image".to_owned(),
        ));
    }
    Ok(body)
}

/// Sniffs the leading magic bytes of the supported raster formats (JPEG, PNG, GIF, BMP, WebP,
/// and AVIF/ISO BMFF) so non-image payloads are rejected immediately instead of buffering up to
/// `max_bytes`.
fn looks_like_image(data: &[u8]) -> bool {
    if data.len() < 2 {
        return false;
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF])
        || data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || data.starts_with(b"BM")
    {
        return true;
    }
    if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        return true;
    }
    if data.len() >= 12
        && &data[4..8] == b"ftyp"
        && matches!(
            &data[8..12],
            b"avif" | b"avis" | b"mif1" | b"msf1" | b"miaf"
        )
    {
        return true;
    }
    false
}

fn validate_url(raw_url: &str, cfg: &RemoteSource) -> Result<Url, Error> {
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
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::RemoteSource(
            "remote source URLs must not contain credentials".to_owned(),
        ));
    }

    let raw_host = url
        .host_str()
        .ok_or_else(|| Error::RemoteSource("URL has no host".to_owned()))?;
    // `url::Url::host_str` wraps IPv6 literals in `[...]`; strip them before allowlist and IP checks.
    let host = raw_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw_host);
    if !host_allowed(host, &cfg.allowed_hosts) {
        return Err(Error::RemoteSource(format!(
            "host `{host}` is not allowlisted"
        )));
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_blocked_ip(ip)
    {
        return Err(Error::RemoteSource(format!(
            "host `{host}` resolves to a blocked address"
        )));
    }

    Ok(url)
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    for entry in allowed {
        let entry = entry.trim().trim_end_matches('.').to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if let Some(suffix) = entry.strip_prefix("*.") {
            if !suffix.is_empty() && host.ends_with(&format!(".{suffix}")) {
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

const fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

const fn is_blocked_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_blocked_v4(v4);
    }
    let seg = v6.segments();
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
        // Deprecated IPv4-compatible IPv6 (::/96)
        || (seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0)
        // NAT64 well-known prefix (64:ff9b::/96)
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0)
        // NAT64 local-use prefix (64:ff9b:1::/48)
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        // Discard-only (100::/64)
        || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
        // Teredo (2001::/32)
        || (seg[0] == 0x2001 && seg[1] == 0x0000)
        // Documentation (2001:db8::/32)
        || (seg[0] == 0x2001 && seg[1] == 0x0db8)
        // 6to4 (2002::/16)
        || seg[0] == 0x2002
        // Deprecated site-local (fec0::/10)
        || (seg[0] & 0xffc0) == 0xfec0
}

const fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || octets[0] == 0
        || (octets[0] == 100 && octets[1] >= 64 && octets[1] <= 127)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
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
    use super::{
        RemoteSource, fetch_with_resolver, filter_public_addrs, host_allowed, is_blocked_ip,
        validate_url,
    };
    use crate::{Color, Error, Image};
    use reqwest::dns::{Addrs, Name, Resolve, Resolving};
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn blocks_private_loopback_link_local_metadata_and_transition_ranges() {
        let blocked = [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "192.0.2.1",
            "198.18.0.1",
            "203.0.113.1",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "2002:7f00:0001::1",
            "2001:db8::1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
            assert!(is_blocked_ip(ip), "{raw} should be blocked");
        }
    }

    #[test]
    fn allows_public_addresses_and_public_ipv6_url() {
        for raw in [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = raw.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
            assert!(!is_blocked_ip(ip), "{raw} should be allowed");
        }

        let cfg = RemoteSource::default();
        assert!(validate_url("https://[2606:4700:4700::1111]/photo.jpg", &cfg).is_ok());

        // Blocked IPv6 literals must be rejected directly as blocked addresses (not DNS errors).
        for raw in [
            "https://[::1]/photo.jpg",
            "https://[fd00::1]/photo.jpg",
            "https://[::ffff:127.0.0.1]/photo.jpg",
            "https://[::127.0.0.1]/photo.jpg",
            "https://[64:ff9b::169.254.169.254]/photo.jpg",
        ] {
            let err = validate_url(raw, &cfg);
            assert!(
                matches!(err, Err(Error::RemoteSource(ref msg)) if msg.contains("blocked address")),
                "expected blocked-address error for {raw}, got {err:?}"
            );
        }
    }

    #[test]
    fn allowlist_matches_exact_and_wildcard_subdomains_only() {
        let allowed = vec![
            "images.example.com.".to_owned(),
            "*.cdn.example.com".to_owned(),
        ];
        assert!(host_allowed("images.example.com", &allowed));
        assert!(host_allowed("a.cdn.example.com", &allowed));
        assert!(!host_allowed("cdn.example.com", &allowed));
        assert!(!host_allowed(
            "example.com.evil.net",
            &["*.example.com".to_owned()]
        ));
        assert!(!host_allowed("anything.com", &["*.".to_owned()]));
        assert!(!host_allowed("evil.example.net", &allowed));
    }

    #[test]
    fn rejects_embedded_credentials_in_url() {
        let cfg = RemoteSource::default();
        assert!(validate_url("https://user:pass@images.example.com/photo.jpg", &cfg).is_err());
    }

    /// Test-only DNS resolver that runs the real `filter_public_addrs` SSRF check on simulated
    /// public/private DNS answers, then remaps the verified public IP to the local test listener.
    struct TestResolver {
        public_listener: SocketAddr,
    }

    impl Resolve for TestResolver {
        fn resolve(&self, name: Name) -> Resolving {
            let host = name.as_str().to_owned();
            let public_listener = self.public_listener;
            Box::pin(async move {
                let fake_public = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
                let raw_addrs = match host.as_str() {
                    "public.test" | "evil.example.net" => {
                        vec![SocketAddr::new(fake_public, 0)]
                    }
                    "private.test" => vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)],
                    "private6.test" => vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)],
                    _ => {
                        let err: Box<dyn std::error::Error + Send + Sync> =
                            Box::new(io::Error::new(
                                io::ErrorKind::NotFound,
                                format!("unknown test host {host}"),
                            ));
                        return Err(err);
                    }
                };

                // Run the EXACT production SSRF filter before any connect override.
                let validated = filter_public_addrs(&host, raw_addrs)
                    .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
                let iter: Addrs = Box::new(validated.into_iter().map(move |addr| {
                    if addr.ip() == fake_public {
                        public_listener
                    } else {
                        addr
                    }
                }));
                Ok(iter)
            })
        }
    }

    async fn spawn_http_server(
        handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static,
    ) -> Result<SocketAddr, io::Error> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = [0_u8; 2048];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let resp = handler(path);
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(addr)
    }

    fn http_response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn test_server_response(
        path: &str,
        png: &[u8],
        private_url: &str,
        private_host_url: &str,
    ) -> Vec<u8> {
        match path {
            "/ok.png" => http_response("200 OK", "Content-Type: image/png\r\n", png),
            "/redirect-private-ip" => {
                http_response("302 Found", &format!("Location: {private_url}\r\n"), &[])
            }
            "/redirect-private-dns" => http_response(
                "302 Found",
                &format!("Location: {private_host_url}\r\n"),
                &[],
            ),
            "/redirect-metadata" => http_response(
                "302 Found",
                "Location: http://169.254.169.254/latest/meta-data/\r\n",
                &[],
            ),
            "/redirect-disallowed" => http_response(
                "302 Found",
                "Location: http://evil.example.net/photo.png\r\n",
                &[],
            ),
            "/hop0" => http_response("302 Found", "Location: /hop1\r\n", &[]),
            "/hop1" => http_response("302 Found", "Location: /hop2\r\n", &[]),
            "/hop2" => http_response("302 Found", "Location: /hop3\r\n", &[]),
            "/hop3" => http_response("302 Found", "Location: /ok.png\r\n", &[]),
            "/html" => http_response(
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                b"<html>not an image</html>",
            ),
            "/svg" => http_response(
                "200 OK",
                "Content-Type: image/svg+xml\r\n",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
            ),
            "/spoofed" => http_response(
                "200 OK",
                "Content-Type: image/jpeg\r\n",
                b"<html>actually html</html>",
            ),
            "/huge" => {
                let mut payload = png.to_vec();
                payload.resize(2048, 0);
                http_response("200 OK", "Content-Type: image/png\r\n", &payload)
            }
            _ => http_response("404 Not Found", "", b"not found"),
        }
    }

    #[tokio::test]
    async fn fetch_end_to_end_enforces_redirects_ssrf_sniffing_and_caps() -> Result<(), String> {
        let png = Image::create_with_color(12, 8, Color::rgb(30, 120, 210))
            .to_png()
            .to_bytes()
            .map_err(|e| e.to_string())?;
        let png_for_srv = png.clone();

        let private_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&private_hits);
        let private_addr = spawn_http_server(move |_| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            http_response("200 OK", "Content-Type: image/png\r\n", &[])
        })
        .await
        .map_err(|e| e.to_string())?;

        let private_url = format!("http://{private_addr}/secret.png");
        let private_host_url = format!("http://private.test:{}/secret.png", private_addr.port());
        let public_addr = spawn_http_server(move |path| {
            test_server_response(path, &png_for_srv, &private_url, &private_host_url)
        })
        .await
        .map_err(|e| e.to_string())?;

        let base = format!("http://public.test:{}", public_addr.port());
        let cfg = RemoteSource {
            allowed_hosts: vec!["public.test".to_owned(), "private.test".to_owned()],
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
            max_redirects: 3,
            allow_http: true,
        };
        let resolver = || -> Arc<dyn Resolve> {
            Arc::new(TestResolver {
                public_listener: public_addr,
            })
        };

        // 1. Valid image fetch and decode works end-to-end.
        let bytes = fetch_with_resolver(&format!("{base}/ok.png"), &cfg, resolver())
            .await
            .map_err(|e| e.to_string())?;
        let img = Image::from_bytes(&bytes).map_err(|e| e.to_string())?;
        assert_eq!(img.dimensions(), (12, 8));

        // 2. Redirects to private IP literal, private DNS name, metadata, and non-allowlisted host fail.
        for path in [
            "/redirect-private-ip",
            "/redirect-private-dns",
            "/redirect-metadata",
            "/redirect-disallowed",
        ] {
            let res = fetch_with_resolver(&format!("{base}{path}"), &cfg, resolver()).await;
            assert!(
                matches!(res, Err(Error::RemoteSource(_))),
                "{path} should fail with RemoteSource, got {res:?}"
            );
        }
        assert_eq!(
            private_hits.load(Ordering::SeqCst),
            0,
            "private server must never be contacted"
        );

        // 3. Exactly 3 redirects succeed; 4 redirects fail.
        let ok3 = fetch_with_resolver(&format!("{base}/hop1"), &cfg, resolver()).await;
        assert!(ok3.is_ok(), "3 redirects should succeed, got {ok3:?}");
        let err4 = fetch_with_resolver(&format!("{base}/hop0"), &cfg, resolver()).await;
        assert!(matches!(err4, Err(Error::RemoteSource(_))));

        // 4. Content-Type and magic-byte sniffing reject HTML, SVG, and spoofed image headers.
        for path in ["/html", "/svg", "/spoofed"] {
            let res = fetch_with_resolver(&format!("{base}{path}"), &cfg, resolver()).await;
            assert!(
                matches!(res, Err(Error::RemoteSource(_))),
                "{path} should fail with RemoteSource, got {res:?}"
            );
        }

        // 5. Oversized payload returns Error::FileTooLarge.
        let huge = fetch_with_resolver(&format!("{base}/huge"), &cfg, resolver()).await;
        assert!(
            matches!(huge, Err(Error::FileTooLarge { max_size: 1024 })),
            "expected FileTooLarge, got {huge:?}"
        );

        Ok(())
    }
}

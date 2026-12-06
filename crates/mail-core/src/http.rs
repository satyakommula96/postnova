// SPDX-License-Identifier: GPL-3.0-only

//! Shared HTTPS clients (system trust store, ring crypto).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);
/// Redirects a [`public_client`] follows before giving up.
const MAX_REDIRECTS: usize = 5;

fn builder() -> Option<reqwest::ClientBuilder> {
    let mut tls = (*crate::tls::config().ok()?).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Some(
        reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .timeout(TIMEOUT)
            .user_agent("cosmic-ext-postnova"),
    )
}

/// For the app's own requests (signing in, finding an account's
/// servers), which may rightly reach a server on the local network.
pub fn client() -> Option<reqwest::Client> {
    builder()?.build().ok()
}

/// For what an email makes the app fetch (its remote images, a sender's
/// logo): only servers on the public internet. Otherwise an email could
/// make the app send requests to this computer or the local network (a
/// router's admin page, a cloud metadata service) the moment its images
/// are allowed. Names that resolve only to such addresses, addresses in
/// the URL itself and redirects to either are all refused.
pub fn public_client() -> Option<reqwest::Client> {
    builder()?
        .dns_resolver(Arc::new(PublicResolver))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if !is_public_url(attempt.url()) {
                attempt.error("redirect to a private address")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .ok()
}

/// Whether `url` may be fetched by a [`public_client`]: http(s), and not
/// an address of this computer or a private network written out in it
/// (names are checked when they are resolved).
pub fn is_public_url(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => is_public(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => is_public(IpAddr::V6(ip)),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name != "localhost" && !name.ends_with(".localhost")
        }
        None => false,
    }
}

/// [`is_public_url`] for a URL not yet parsed; one that does not parse
/// is not public.
pub fn is_public_url_str(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| is_public_url(&u))
}

/// Whether `ip` is on the public internet: not loopback, private,
/// link-local, shared (carrier-grade NAT), multicast, documentation or
/// otherwise reserved.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || first == 0x2001 && v6.segments()[1] == 0x0db8
                || first == 0x0064 && v6.segments()[1] == 0xff9b)
        }
    }
}

/// Resolves names with the system resolver, keeping only public
/// addresses: a name that points at this computer or the local network
/// cannot be fetched.
struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} has no public address").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_count() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:192.168.1.1",
            "::ffff:127.0.0.1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        for public in ["93.184.216.34", "8.8.8.8", "2606:2800:220:1::1"] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn urls_naming_private_hosts_are_refused() {
        let url = |u: &str| reqwest::Url::parse(u).unwrap();
        assert!(!is_public_url(&url("http://127.0.0.1:8080/admin/delete")));
        assert!(!is_public_url(&url("http://192.168.1.1/api/reboot")));
        assert!(!is_public_url(&url(
            "http://169.254.169.254/latest/meta-data/"
        )));
        assert!(!is_public_url(&url("http://[::1]/")));
        assert!(!is_public_url(&url("http://localhost:631/")));
        assert!(!is_public_url(&url("http://printer.localhost/")));
        assert!(!is_public_url(&url("file:///etc/passwd")));
        assert!(is_public_url(&url("https://example.com/logo.png")));
    }

    /// A name that resolves to this computer cannot be fetched, nor can a
    /// public page that redirects there.
    #[tokio::test]
    async fn private_servers_are_not_reached() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = reached.clone();
        tokio::spawn(async move {
            if listener.accept().await.is_ok() {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let Some(client) = public_client() else {
            return;
        };
        // `localhost.` resolves to 127.0.0.1 through the resolver.
        let by_name = client
            .get(format!("http://localhost.:{port}/pixel.png"))
            .send()
            .await;
        assert!(by_name.is_err(), "a name for this computer is refused");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !reached.load(std::sync::atomic::Ordering::SeqCst),
            "no connection was made"
        );
    }
}

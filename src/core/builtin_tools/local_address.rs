//! Keeps Fetch URL away from the user's computer and network, unless they allow it.
//!
//! What a model reads can tell it to open an address there, such as a router's settings or the
//! credentials that cloud servers offer at 169.254.169.254. A public site can also redirect
//! there, or have a name that resolves to a local address, so each of these is checked.
//!
//! If a proxy is in use, it resolves the names, so only addresses and `localhost` are refused.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Url};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalAddressRefused(String);

impl fmt::Display for LocalAddressRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is on this computer or its local network, which the user hasn't allowed. They can turn on \"Allow local addresses\" in /tools.",
            self.0
        )
    }
}

impl Error for LocalAddressRefused {}

impl LocalAddressRefused {
    /// Finds the refusal among the causes of a failed request.
    pub(super) fn cause_of<'a>(error: &'a (dyn Error + 'static)) -> Option<&'a Self> {
        std::iter::successors(Some(error), |&error| error.source())
            .find_map(|error| error.downcast_ref())
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        // Shared by a provider's customers, and used by VPNs such as Tailscale.
        || (a == 100 && (64..128).contains(&b))
        || (a, b, c) == (192, 0, 0)
}

/// The IPv4 address that an IPv6 address stands for, if any.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let v4 = |high: u16, low: u16| Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
    match ip.segments() {
        [0, 0, 0, 0, 0, 0 | 0xffff, high, low] => Some(v4(high, low)),
        // NAT64
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => Some(v4(high, low)),
        // 6to4
        [0x2002, high, low, ..] => Some(v4(high, low)),
        _ => None,
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_local_v4(ip),
        IpAddr::V6(ip) => {
            let [first, second, third, ..] = ip.segments();
            // `::` and `::1` count as IPv4 addresses that start with 0.
            embedded_v4(ip).is_some_and(is_local_v4)
                || ip.is_multicast()
                // Unique local, link-local, and the former site-local addresses
                || first & 0xfe00 == 0xfc00
                || first & 0xff80 == 0xfe80
                // NAT64 inside a network
                || (first, second, third) == (0x64, 0xff9b, 1)
        }
    }
}

fn check_url(url: &Url) -> Result<(), LocalAddressRefused> {
    let host = url.host_str().unwrap_or_default();
    let name = host.trim_end_matches('.');
    let is_local = match name.trim_matches(['[', ']']).parse() {
        Ok(ip) => is_local(ip),
        Err(_) => name == "localhost" || name.ends_with(".localhost"),
    };
    match is_local {
        true => Err(LocalAddressRefused(host.to_owned())),
        false => Ok(()),
    }
}

/// The names of the sites to open. The resolver is also asked for the name of a proxy, which
/// may well be local.
type Hosts = Arc<Mutex<HashSet<String>>>;

fn add_host(hosts: &Hosts, url: &Url) {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let mut hosts = hosts.lock().unwrap_or_else(|hosts| hosts.into_inner());
    hosts.insert(host);
}

struct PublicResolver(Hosts);

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let hosts = self.0.clone();
        Box::pin(async move {
            let name = name.as_str().to_ascii_lowercase();
            // The connection uses the port of the URL.
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let mut addresses: Vec<SocketAddr> = found.collect();
            let hosts = hosts.lock().unwrap_or_else(|hosts| hosts.into_inner());
            if hosts.contains(&name) && !addresses.is_empty() {
                addresses.retain(|address| !is_local(address.ip()));
                if addresses.is_empty() {
                    return Err(LocalAddressRefused(name).into());
                }
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn builder(url: &Url) -> ClientBuilder {
    let hosts = Hosts::default();
    add_host(&hosts, url);
    let redirect_hosts = hosts.clone();
    Client::builder()
        .dns_resolver(Arc::new(PublicResolver(hosts)))
        .redirect(Policy::custom(move |attempt| {
            if let Err(refused) = check_url(attempt.url()) {
                return attempt.error(refused);
            }
            add_host(&redirect_hosts, attempt.url());
            Policy::default().redirect(attempt)
        }))
}

/// A client that opens the URL only if it isn't local, and doesn't lead to a local one.
pub(super) fn client_for(url: &Url) -> Result<Client, String> {
    check_url(url).map_err(|refused| refused.to_string())?;
    let client = builder(url).build();
    client.map_err(|error| format!("Failed to prepare the request: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::{mock_http_ok, reply_to_mock_http_get};
    use tokio::net::TcpListener;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn local_addresses_are_recognized_however_they_are_written() {
        for host in [
            "localhost",
            "LOCALHOST.",
            "app.localhost",
            "127.0.0.1",
            "127.1",
            "2130706433",
            "0x7f.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.100",
            "[::]",
            "[::1]",
            "[fd00::1]",
            "[fe80::1]",
            "[::ffff:192.168.1.1]",
            "[64:ff9b::10.0.0.1]",
            "[2002:7f00:1::]",
        ] {
            assert!(
                check_url(&url(&format!("http://{host}:8080/x"))).is_err(),
                "{host}"
            );
        }
        for host in [
            "example.com",
            "localhost.example.com",
            "notlocalhost",
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "[2606:4700:4700::1111]",
            "[::ffff:1.1.1.1]",
        ] {
            assert_eq!(
                check_url(&url(&format!("https://{host}/"))),
                Ok(()),
                "{host}"
            );
        }
    }

    #[tokio::test]
    async fn redirects_only_lead_to_public_addresses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // These names stand for public sites.
        let start = url(&format!("http://first.test:{}/", address.port()));
        let client = builder(&start)
            .no_proxy()
            .resolve("first.test", address)
            .resolve("second.test", address)
            .build()
            .unwrap();
        let redirect = |host: &str| {
            let port = address.port();
            format!("HTTP/1.1 302 Found\r\nLocation: http://{host}:{port}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        };

        for host in ["127.0.0.1", "localhost", "[::1]"] {
            let reply = redirect(host);
            let (response, _) = tokio::join!(
                client.get(start.clone()).send(),
                reply_to_mock_http_get(&listener, &reply)
            );
            let error = response.unwrap_err();
            let refused = LocalAddressRefused::cause_of(&error);
            assert_eq!(refused, Some(&LocalAddressRefused(host.into())));
        }

        let (first, second) = (redirect("second.test"), mock_http_ok("text/plain", "hi"));
        let (response, _) = tokio::join!(client.get(start).send(), async {
            reply_to_mock_http_get(&listener, &first).await;
            reply_to_mock_http_get(&listener, &second).await
        });
        assert_eq!(response.unwrap().text().await.unwrap(), "hi");
    }

    #[tokio::test]
    async fn names_of_sites_must_not_resolve_to_local_addresses() {
        // The only name that resolves to a local address everywhere.
        let site = url("http://localhost:9/");
        let client = builder(&site).no_proxy().build().unwrap();
        let error = client.get(site).send().await.unwrap_err();
        let refused = LocalAddressRefused::cause_of(&error);
        assert_eq!(refused, Some(&LocalAddressRefused("localhost".into())));

        // A proxy can be local.
        let hosts = Hosts::default();
        add_host(&hosts, &url("http://example.com/"));
        let resolved = PublicResolver(hosts).resolve("localhost".parse().unwrap());
        assert!(resolved.await.is_ok_and(|mut found| found.next().is_some()));
    }
}

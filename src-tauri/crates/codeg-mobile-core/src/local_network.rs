//! Android's local network permission.
//!
//! Since Android 17 an app may connect to devices on the phone's own network
//! only with a permission the user grants (`ACCESS_LOCAL_NETWORK`, "Nearby
//! devices"). Unlike iOS, the system does not ask by itself, and it does not
//! say why a connection fails: the packets are dropped and the connection
//! times out. So the app asks before it connects to a computer that is
//! there ([`local_hosts`] tells which are), and notes the computers it was
//! kept from ([`set_refused`]) so that a failure to reach one is told from a
//! computer that is off ([`is_refused`]).
//!
//! Which addresses count is the system's to say (the subnets the phone is
//! on); asking for one that does not costs a question, not asking for one
//! that does makes the computer unreachable: in doubt, an address counts.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::sync::Mutex;
use std::time::Duration;

use url::{Host, Url};

/// A name that takes longer to resolve is not waited for: a name on the
/// phone's own network resolves at once.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);

/// The hosts on the local network the system keeps the app from.
static REFUSED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The hosts of `urls` that are on the phone's local network, or may be.
/// Names are resolved.
pub async fn local_hosts(urls: &[String]) -> Vec<String> {
    let checks = urls
        .iter()
        .filter_map(|url| Url::parse(url).ok())
        .map(|url| async move {
            let host = url.host()?;
            let local = match &host {
                Host::Ipv4(ip) => is_local_ip(IpAddr::V4(*ip)),
                Host::Ipv6(ip) => is_local_ip(IpAddr::V6(*ip)),
                // `.local` names take the permission to resolve at all.
                Host::Domain(name) => {
                    crate::direct::is_local_host(&host) || resolves_to_local(name).await
                }
            };
            local.then(|| host.to_string())
        });
    futures_util::future::join_all(checks)
        .await
        .into_iter()
        .flatten()
        .collect()
}

async fn resolves_to_local(name: &str) -> bool {
    match tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((name, 0))).await {
        Ok(Ok(mut found)) => found.any(|addr| is_local_ip(addr.ip())),
        _ => false,
    }
}

fn is_local_ip(ip: IpAddr) -> bool {
    if ip.is_loopback() {
        return false;
    }
    let private = match ip {
        // Carrier-grade NAT (100.64.0.0/10) too: some home networks use it.
        IpAddr::V4(v4) => {
            crate::direct::is_local_host(&Host::Ipv4(v4))
                || (v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64)
        }
        IpAddr::V6(v6) => crate::direct::is_local_host(&Host::Ipv6(v6)),
    };
    private || own_address_towards(ip).is_some_and(|own| shares_network(own, ip))
}

/// The phone's address on the network it would reach `ip` over. Connecting
/// a UDP socket only picks the route: nothing is sent.
fn own_address_towards(ip: IpAddr) -> Option<IpAddr> {
    let any: IpAddr = match ip {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect((ip, 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Whether two public addresses look like one network's: a campus's hosts,
/// or the IPv6 addresses of one home.
fn shares_network(own: IpAddr, other: IpAddr) -> bool {
    match (own, other) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a.octets()[..2] == b.octets()[..2],
        (IpAddr::V6(a), IpAddr::V6(b)) => a.segments()[..4] == b.segments()[..4],
        _ => false,
    }
}

/// The user did not allow the local network: `hosts` cannot be reached.
pub fn set_refused(hosts: Vec<String>) {
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    refused.get_or_insert_default().extend(hosts);
}

/// The app may reach the local network.
pub fn clear_refused() {
    *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Whether a failed request is one the system kept from the local network:
/// it got no connection to a host noted by [`set_refused`].
pub(crate) fn is_refused(err: &reqwest::Error) -> bool {
    if !(err.is_connect() || err.is_timeout()) {
        return false;
    }
    let Some(host) = err.url().and_then(Url::host_str) else {
        return false;
    };
    let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    refused.as_ref().is_some_and(|hosts| hosts.contains(host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::{api_client, probe, DirectError};

    #[tokio::test]
    async fn finds_the_hosts_on_the_local_network() {
        let urls = [
            "http://192.168.1.5:3080",
            "http://10.0.0.2:3080/codeg",
            "http://172.17.0.1:3080",
            "http://100.64.0.1:3080",
            "http://[fd00::1]:3080",
            "https://mac.local:3080",
            // Not the network: the phone itself, and the internet.
            "http://127.0.0.1:3080",
            "http://[::1]:3080",
            "http://localhost:3080",
            "https://1.1.1.1",
            "https://100.128.0.1",
            "not an address",
        ]
        .map(String::from);
        assert_eq!(
            local_hosts(&urls).await,
            [
                "192.168.1.5",
                "10.0.0.2",
                "172.17.0.1",
                "100.64.0.1",
                "[fd00::1]",
                "mac.local",
            ]
        );
    }

    #[test]
    fn tells_public_addresses_of_one_network() {
        let shares = |a: &str, b: &str| shares_network(a.parse().unwrap(), b.parse().unwrap());
        assert!(shares("130.60.4.7", "130.60.200.1"));
        assert!(!shares("130.60.4.7", "130.61.4.7"));
        assert!(shares("2001:db8:1:2::a", "2001:db8:1:2:ffff::b"));
        assert!(!shares("2001:db8:1:2::a", "2001:db8:1:3::a"));
        assert!(!shares("130.60.4.7", "2001:db8::1"));
    }

    /// The one test that notes hosts (the note is the process's): on a name
    /// no other test connects to.
    #[tokio::test]
    async fn a_refused_host_is_told_from_one_that_is_off() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let base = Url::parse(&format!("http://localhost:{port}")).unwrap();
        let reach = || async { probe(&api_client(), &base, "token").await.unwrap_err() };

        assert!(matches!(reach().await, DirectError::Unreachable(_)));
        set_refused(vec!["localhost".into()]);
        assert!(matches!(reach().await, DirectError::LocalNetworkDenied(_)));
        clear_refused();
        assert!(matches!(reach().await, DirectError::Unreachable(_)));
    }
}

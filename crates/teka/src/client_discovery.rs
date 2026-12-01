use anyhow::{bail, Context, Result};
use mdns_sd::{HostnameResolutionEvent, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent};
use reqwest::{dns, Url};
use scopeguard::guard;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

const SERVICE: &str = "_teka._tcp.local.";
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub name: String,
    pub url: String,
    pub hw: Option<String>,
    pub sn: Option<String>,
    pub pn: Option<String>,
    pub version: Option<String>,
    #[serde(skip)]
    pub addresses: BTreeSet<SocketAddr>,
}

pub fn discover(timeout: Duration) -> Result<Vec<DiscoveredDevice>> {
    // Dropping a daemon handle alone leaves its worker thread running.
    let daemon = guard(ServiceDaemon::new()?, |daemon| drop(daemon.shutdown()));
    let receiver = daemon.browse(SERVICE).context("browse Teka devices")?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("discovery timeout is too large")?;
    let mut devices = BTreeMap::new();
    while Instant::now() < deadline {
        match receiver.recv_deadline(deadline) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Ok(device) = discovered_device(&info) {
                    devices.insert(info.fullname.to_ascii_lowercase(), device);
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                devices.remove(&fullname.to_ascii_lowercase());
            }
            Ok(ServiceEvent::SearchStopped(_)) => bail!("mDNS discovery stopped unexpectedly"),
            Ok(_) => {}
            Err(mdns_sd::RecvTimeoutError::Timeout) => break,
            Err(error) => return Err(error).context("receive mDNS discovery result"),
        }
    }
    let mut devices: Vec<_> = devices.into_values().collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name).then(a.url.cmp(&b.url)));
    Ok(devices)
}

fn discovered_device(info: &ResolvedService) -> Result<DiscoveredDevice> {
    let mut url = Url::parse(&format!("{}://localhost/", super::DEFAULT_SCHEME))?;
    url.set_host(Some(info.host.trim_end_matches('.')))
        .context("invalid mDNS service hostname")?;
    url.set_port(Some(info.port)).unwrap();
    let property = |key| info.get_property_val_str(key).map(str::to_owned);
    Ok(DiscoveredDevice {
        name: mdns_sd::instance_name_unescaped(&info.fullname),
        url: url.into(),
        hw: property("hw"),
        sn: property("sn"),
        pn: property("pn"),
        version: property("v"),
        addresses: info
            .addresses
            .iter()
            .filter_map(scoped_socket_address)
            .collect(),
    })
}

/// Uses mDNS for .local names and the operating system resolver for other names.
pub struct MdnsResolver;

impl dns::Resolve for MdnsResolver {
    fn resolve(&self, name: dns::Name) -> dns::Resolving {
        Box::pin(async move {
            let addresses = resolve_addresses(name.as_str(), Duration::ZERO, |_| {}).await?;
            Ok(Box::new(addresses.into_iter()) as dns::Addrs)
        })
    }
}

pub(super) async fn resolve_addresses(
    host: &str,
    collection_window: Duration,
    mut on_address: impl FnMut(SocketAddr),
) -> Result<Vec<SocketAddr>> {
    let host = host.trim_matches(['[', ']']);
    let name = host.to_ascii_lowercase();
    if name.trim_end_matches('.').ends_with(".local") {
        resolve_local(&name, collection_window, on_address).await
    } else {
        Ok(tokio::net::lookup_host((host, 0))
            .await?
            .inspect(|&address| on_address(address))
            .collect())
    }
}

async fn resolve_local(
    host: &str,
    collection_window: Duration,
    on_address: impl FnMut(SocketAddr),
) -> Result<Vec<SocketAddr>> {
    let daemon = guard(ServiceDaemon::new()?, |daemon| drop(daemon.shutdown()));
    let hostname = format!("{}.", host.trim_end_matches('.'));
    let receiver = daemon
        .resolve_hostname(&hostname, Some(RESOLVE_TIMEOUT.as_millis() as u64))
        .context("resolve mDNS hostname")?;
    collect_local_addresses(
        host,
        collection_window,
        || receiver.recv_async(),
        on_address,
    )
    .await
}

async fn collect_local_addresses<F>(
    host: &str,
    collection_window: Duration,
    mut recv: impl FnMut() -> F,
    mut on_address: impl FnMut(SocketAddr),
) -> Result<Vec<SocketAddr>>
where
    F: Future<Output = Result<HostnameResolutionEvent, mdns_sd::RecvError>>,
{
    let mut deadline = tokio::time::Instant::now() + RESOLVE_TIMEOUT;
    let mut addresses = BTreeSet::new();
    while tokio::time::Instant::now() < deadline {
        let received = tokio::time::timeout_at(deadline, recv()).await;
        let now = tokio::time::Instant::now();
        // Tokio accepts a ready receive even when the timer has also expired.
        if now >= deadline {
            break;
        }
        let event = match received {
            Ok(Ok(event)) => event,
            Ok(Err(error)) if addresses.is_empty() => return Err(error.into()),
            _ => break,
        };
        match event {
            HostnameResolutionEvent::AddressesFound(_, found) => {
                for address in found.iter().filter_map(scoped_socket_address) {
                    if addresses.is_empty() {
                        deadline = deadline.min(now + collection_window);
                    }
                    if addresses.insert(address) {
                        // Status can reach its deadline while the other family is still pending.
                        on_address(address);
                    }
                }
                if !addresses.is_empty()
                    && (collection_window.is_zero()
                        || (addresses.iter().any(SocketAddr::is_ipv4)
                            && addresses.iter().any(SocketAddr::is_ipv6)))
                {
                    break;
                }
            }
            HostnameResolutionEvent::SearchTimeout(_)
            | HostnameResolutionEvent::SearchStopped(_) => break,
            _ => {}
        }
        tokio::task::yield_now().await;
    }
    if addresses.is_empty() {
        bail!("mDNS returned no usable addresses for {host}");
    }
    // SocketAddr's natural order gives the preference for these accepted ranges.
    Ok(addresses.into_iter().collect())
}

fn scoped_socket_address(address: &ScopedIp) -> Option<SocketAddr> {
    let scope = match address {
        ScopedIp::V6(ipv6) => ipv6.scope_id().index,
        _ => 0,
    };
    socket_address(address.to_ip_addr(), scope)
}

fn socket_address(address: IpAddr, scope: u32) -> Option<SocketAddr> {
    let mut socket = SocketAddr::new(address, 0);
    if let SocketAddr::V6(v6) = &mut socket {
        let ip = v6.ip();
        if ip.is_unicast_link_local() && scope != 0 {
            v6.set_scope_id(scope);
        } else if ip.segments()[0] & 0xe000 != 0x2000 && !ip.is_unique_local() {
            return None;
        }
    }
    Some(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdns_sd::ServiceInfo;

    #[test]
    fn discovery_preserves_instance_name_punctuation() {
        let name = r"Lab.1\Box";
        let info = ServiceInfo::new(SERVICE, name, "box.local.", "192.0.2.1", 80, None)
            .unwrap()
            .as_resolved_service();
        assert_eq!(discovered_device(&info).unwrap().name, name);
    }

    #[test]
    fn discovery_rejects_malformed_srv_hosts() {
        let mut info = ServiceInfo::new(SERVICE, "Box", "box.local.", "192.0.2.1", 80, None)
            .unwrap()
            .as_resolved_service();
        for host in ["user@box.local.", "box.local/path", "box.local?query"] {
            info.host = host.into();
            assert!(discovered_device(&info).is_err());
        }
    }

    #[test]
    fn status_collects_and_publishes_separate_mdns_replies() {
        let host = "box.local.";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let ipv4 = "192.0.2.1:0".parse::<SocketAddr>().unwrap();
        let ipv6 = "[fd00::1]:0".parse::<SocketAddr>().unwrap();
        for (window_ms, callback_ms, second_reply_ms, expected) in [
            (0, 0, 0, vec![ipv6]),
            (250, 0, 0, vec![ipv4, ipv6]),
            (25, 50, 0, vec![ipv6]),
            (25, 0, 50, vec![ipv6]),
        ] {
            let published = std::cell::Cell::new(None);
            let mut replies = [ipv6, ipv4].into_iter();
            let addresses = runtime
                .block_on(collect_local_addresses(
                    host,
                    Duration::from_millis(window_ms),
                    || {
                        let address = replies.next();
                        let published = &published;
                        async move {
                            let address = address.ok_or(mdns_sd::RecvError::Disconnected)?;
                            if address == ipv4 {
                                assert_eq!(published.get(), Some(ipv6));
                                std::thread::sleep(Duration::from_millis(second_reply_ms));
                            }
                            Ok(HostnameResolutionEvent::AddressesFound(
                                host.into(),
                                [address.ip().into()].into(),
                            ))
                        }
                    },
                    |address| {
                        published.set(Some(address));
                        std::thread::sleep(Duration::from_millis(callback_ms));
                    },
                ))
                .unwrap();
            assert_eq!(addresses, expected);
        }
    }

    #[test]
    fn address_ordering_preserves_only_link_local_scope() {
        let addresses: BTreeSet<_> = ["fe80::1", "fd00::1", "2001:db8::1", "192.0.2.1"]
            .map(|ip| socket_address(ip.parse().unwrap(), 7).unwrap())
            .into();
        let expected = [
            "192.0.2.1:0",
            "[2001:db8::1]:0",
            "[fd00::1]:0",
            "[fe80::1%7]:0",
        ]
        .map(|address| address.parse::<SocketAddr>().unwrap());
        assert!(addresses.into_iter().eq(expected));
        for ip in ["fe80::1", "::", "::1", "ff02::1"] {
            assert_eq!(socket_address(ip.parse().unwrap(), 0), None);
        }
    }
}

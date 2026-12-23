//! Keep WebRTC datagrams on this computer, including browsers that use their local
//! Ethernet/Wi-Fi IP rather than advertising a literal 127.0.0.1 candidate.

use anyhow::Result;
use async_trait::async_trait;
use std::{
    collections::HashSet,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio::net::UdpSocket;
use webrtc::{
    ice::{
        network_type::NetworkType,
        udp_mux::{UDPMuxDefault, UDPMuxParams},
        util::local_interfaces,
    },
    util::{vnet::net::Net, Conn, Result as NetResult},
};

pub(super) type LocalAddresses = Arc<HashSet<IpAddr>>;

/// Enumerate only addresses assigned to this computer. No DNS or route probes.
pub(super) async fn local_addresses() -> LocalAddresses {
    let net = Arc::new(Net::new(None));
    let mut addresses = local_interfaces(&net, &None, &None, &[NetworkType::Udp4], true).await;
    addresses.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
    Arc::new(addresses)
}

fn allowed(addresses: &HashSet<IpAddr>, ip: IpAddr) -> bool {
    ip.is_ipv4() && (ip.is_loopback() || addresses.contains(&ip))
}

/// Strip every candidate which could send traffic off this computer. Browsers often hide
/// their host candidates behind mDNS names; the ICE-lite server can instead receive their
/// inbound checks to the numeric local candidates in its answer. Never resolve a supplied
/// hostname. A guarded UDP mux also restricts peer-reflexive candidates at the socket.
pub(super) fn local_offer(sdp: &str, addresses: &HashSet<IpAddr>) -> String {
    let mut result = String::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(candidate) = line.strip_prefix("a=candidate:") {
            let fields: Vec<_> = candidate.split_ascii_whitespace().collect();
            if fields.len() < 8
                || fields[1] != "1"
                || !fields[2].eq_ignore_ascii_case("udp")
                || fields[6] != "typ"
                || fields[7] != "host"
                || fields[5].parse::<u16>().is_err()
                || !fields[4]
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| allowed(addresses, ip))
            {
                continue;
            }
        } else if line.starts_with("a=remote-candidates:") {
            continue;
        }
        result.push_str(line);
        result.push_str("\r\n");
    }
    result
}

struct LocalUdp {
    socket: UdpSocket,
    addresses: LocalAddresses,
}

impl LocalUdp {
    fn check(&self, address: SocketAddr) -> NetResult<()> {
        if allowed(&self.addresses, address.ip()) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "Nonlocal ICE address").into())
        }
    }
}

#[async_trait]
impl Conn for LocalUdp {
    async fn connect(&self, address: SocketAddr) -> NetResult<()> {
        self.check(address)?;
        Ok(self.socket.connect(address).await?)
    }
    async fn recv(&self, buffer: &mut [u8]) -> NetResult<usize> {
        let (size, _) = self.recv_from(buffer).await?;
        Ok(size)
    }
    async fn recv_from(&self, buffer: &mut [u8]) -> NetResult<(usize, SocketAddr)> {
        loop {
            let (size, source) = self.socket.recv_from(buffer).await?;
            if self.check(source).is_ok() {
                return Ok((size, source));
            }
        }
    }
    async fn send(&self, buffer: &[u8]) -> NetResult<usize> {
        self.check(self.socket.peer_addr()?)?;
        Ok(self.socket.send(buffer).await?)
    }
    async fn send_to(&self, buffer: &[u8], target: SocketAddr) -> NetResult<usize> {
        self.check(target)?;
        Ok(self.socket.send_to(buffer, target).await?)
    }
    fn local_addr(&self) -> NetResult<SocketAddr> {
        Ok(self.socket.local_addr()?)
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        self.socket.peer_addr().ok()
    }
    async fn close(&self) -> NetResult<()> {
        // The mux stops its receive worker. Dropping its last reference closes the socket.
        Ok(())
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

pub(super) async fn mux(addresses: LocalAddresses, address: IpAddr) -> Result<Arc<UDPMuxDefault>> {
    // Bind one concrete local interface so STUN replies have the advertised source IP.
    let socket = UdpSocket::bind((address, 0)).await?;
    Ok(UDPMuxDefault::new(UDPMuxParams::new(LocalUdp {
        socket,
        addresses,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_own_numeric_udp_host_candidates_survive() {
        let local: HashSet<_> = ["10.0.0.4".parse().unwrap(), "127.0.0.1".parse().unwrap()].into();
        let sdp = concat!(
            "v=0\r\n",
            "a=candidate:one 1 UDP 123 10.0.0.4 5000 typ host\r\n",
            "a=candidate:two 1 udp 123 127.0.0.1 5001 typ host\r\n",
            "a=candidate:foreign 1 udp 123 10.0.0.5 5002 typ host\r\n",
            "a=candidate:dns 1 udp 123 random.local 5003 typ host\r\n",
            "a=candidate:relay 1 udp 123 10.0.0.4 5004 typ relay\r\n",
            "a=candidate:tcp 1 TCP 123 10.0.0.4 5005 typ host\r\n",
            "a=remote-candidates:1 10.0.0.5 5002\r\n",
            "a=end-of-candidates\r\n",
        );
        let filtered = local_offer(sdp, &local);
        assert!(filtered.contains("candidate:one"));
        assert!(filtered.contains("candidate:two"));
        for forbidden in ["foreign", "dns", "relay", "tcp", "remote-candidates"] {
            assert!(!filtered.contains(forbidden));
        }
        assert!(filtered.contains("a=end-of-candidates"));
        assert!(!allowed(&local, "203.0.113.8".parse().unwrap()));
    }
}

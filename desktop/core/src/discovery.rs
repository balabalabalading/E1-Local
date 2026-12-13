//! Signed UDP discovery of paired E1 candidates.
//!
//! A signed reply is only a candidate, not permission to replace saved pairing
//! state. Call `DiscoveryCandidate::verify` before the caller persists an endpoint.
use crate::{Client, Error, HmacSha256, Result, decode_hex, hex};
use hmac::Mac;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

pub const DISCOVERY_PORT: u16 = 47438;
pub const DEVICE_PORT: u16 = 47437;
const MAX_INTERFACES: usize = 16;
const MAX_RESPONSES: usize = 32;
const MAX_DURATION: Duration = Duration::from_secs(2);

/// One eligible RFC1918 IPv4 interface and its computed directed broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveryInterface {
    pub name: String,
    address: Ipv4Addr,
    broadcast: Ipv4Addr,
}
impl DiscoveryInterface {
    pub fn from_netmask(name: &str, address: Ipv4Addr, netmask: Ipv4Addr) -> Option<Self> {
        let mask = u32::from(netmask);
        let prefix = mask.leading_ones();
        if prefix >= 31 || mask != u32::MAX.checked_shl(32 - prefix).unwrap_or(0) {
            return None;
        }
        let broadcast = Ipv4Addr::from(u32::from(address) | !mask);
        if !address.is_private() || !broadcast.is_private() {
            return None;
        }
        Some(Self {
            name: name.to_owned(),
            address,
            broadcast,
        })
    }
    pub fn address(&self) -> Ipv4Addr {
        self.address
    }
    pub fn broadcast(&self) -> Ipv4Addr {
        self.broadcast
    }
}

/// Query native interface APIs on Unix and Windows; no platform shell commands.
/// Only operational, non-loopback private IPv4 networks with broadcast space
/// participate. Binding each query to its address covers simultaneous NICs.
pub fn local_interfaces() -> Result<Vec<DiscoveryInterface>> {
    let mut result = Vec::new();
    for native in if_addrs::get_if_addrs()? {
        if !native.is_oper_up() || native.is_loopback() {
            continue;
        }
        let if_addrs::IfAddr::V4(ipv4) = native.addr else {
            continue;
        };
        if let Some(interface) =
            DiscoveryInterface::from_netmask(&native.name, ipv4.ip, ipv4.netmask)
        {
            if !result.iter().any(|item: &DiscoveryInterface| {
                item.address == interface.address && item.broadcast == interface.broadcast
            }) {
                result.push(interface);
            }
        }
    }
    Ok(result)
}

/// A fresh signed UDP reply. It has not yet passed TCP identity verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiscoveryCandidate {
    address: SocketAddrV4,
}
impl DiscoveryCandidate {
    pub fn address(&self) -> SocketAddrV4 {
        self.address
    }
    /// Independently verify current TCP server identity and PING. Only after
    /// this succeeds should the caller persist this endpoint for this pairing.
    pub fn verify(&self, token: &str, timeout: Duration) -> Result<Client> {
        let client = Client::new(self.address.into(), token, timeout)?;
        client.ping()?;
        Ok(client)
    }
}

/// Discover on native active interfaces with one fresh nonce. The network round
/// has one total deadline (timeout capped at two seconds), 16 NICs and 32 replies.
/// There is no configuration read/write, TCP connection, retry, or key broadcast.
pub fn discover(token: &str, timeout: Duration) -> Result<Vec<DiscoveryCandidate>> {
    // Validate before invoking native enumeration.
    validate_settings(token, timeout)?;
    let interfaces = local_interfaces()?;
    discover_on_interfaces(token, timeout, &interfaces)
}

/// Same round with a caller-provided native-interface snapshot. Useful when an
/// application already subscribes to interface changes. No network is modified.
pub fn discover_on_interfaces(
    token: &str,
    timeout: Duration,
    interfaces: &[DiscoveryInterface],
) -> Result<Vec<DiscoveryCandidate>> {
    discover_with(token, timeout, interfaces, |interface, query| {
        let socket = UdpSocket::bind((interface.address, 0))?;
        socket.set_broadcast(true)?;
        socket.set_nonblocking(true)?;
        socket.send_to(query, (interface.broadcast, DISCOVERY_PORT))?;
        Ok(Box::new(socket))
    })
}
fn validate_settings(token: &str, timeout: Duration) -> Result<[u8; 32]> {
    if timeout.is_zero() {
        return Err(Error::InvalidInput("discovery timeout must be positive"));
    }
    decode_hex(token).ok_or(Error::InvalidInput("invalid discovery pairing key"))
}
trait DiscoverySocket {
    fn receive(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)>;
}
impl DiscoverySocket for UdpSocket {
    fn receive(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        self.recv_from(buffer)
    }
}
fn discover_with<F>(
    token: &str,
    timeout: Duration,
    interfaces: &[DiscoveryInterface],
    mut open: F,
) -> Result<Vec<DiscoveryCandidate>>
where
    F: FnMut(&DiscoveryInterface, &[u8]) -> io::Result<Box<dyn DiscoverySocket>>,
{
    let key = validate_settings(token, timeout)?;
    let deadline = Instant::now() + timeout.min(MAX_DURATION);
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| Error::Random)?;
    let nonce = hex(&random);
    let query = format!("E1DISCOVER/1 {nonce}\n");
    let mut sockets = Vec::new();
    for interface in interfaces.iter().take(MAX_INTERFACES) {
        if Instant::now() >= deadline {
            break;
        }
        if let Ok(socket) = open(interface, query.as_bytes()) {
            sockets.push(socket);
        }
    }
    let mut found = Vec::new();
    let mut received = 0;
    let mut buffer = [0; 257];
    while !sockets.is_empty() && Instant::now() < deadline && received < MAX_RESPONSES {
        let mut had_data = false;
        for socket in &sockets {
            if received == MAX_RESPONSES || Instant::now() >= deadline {
                break;
            }
            match socket.receive(&mut buffer) {
                Ok((size, source)) => {
                    received += 1;
                    had_data = true;
                    if let Some(candidate) =
                        validate_response(&buffer[..size], source, &key, &nonce)
                    {
                        if !found.contains(&candidate) {
                            found.push(candidate);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }
        if !had_data {
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(2)),
            );
        }
    }
    Ok(found)
}
fn validate_response(
    data: &[u8],
    source: SocketAddr,
    key: &[u8; 32],
    nonce: &str,
) -> Option<DiscoveryCandidate> {
    if data.len() > 256 {
        return None;
    }
    let SocketAddr::V4(source) = source else {
        return None;
    };
    if !source.ip().is_private() {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?.strip_suffix('\n')?;
    let fields: Vec<_> = text.split(' ').collect();
    if fields.len() != 4 || fields[0] != "E1HERE/1" || fields[1] != nonce || fields[2] != "47437" {
        return None;
    }
    let signature = decode_hex(fields[3])?;
    let mut mac = HmacSha256::new_from_slice(key).expect("fixed-size HMAC key");
    mac.update(format!("discovery\n{nonce}\n47437\n").as_bytes());
    mac.verify_slice(&signature).ok()?;
    Some(DiscoveryCandidate {
        address: SocketAddrV4::new(*source.ip(), DEVICE_PORT),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    const TOKEN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    fn interface(ip: [u8; 4], mask: [u8; 4]) -> DiscoveryInterface {
        DiscoveryInterface::from_netmask("fixture", ip.into(), mask.into()).unwrap()
    }
    fn reply(nonce: &str, key: &[u8; 32]) -> Vec<u8> {
        use hmac::Mac;
        let mut mac = HmacSha256::new_from_slice(key).unwrap();
        mac.update(format!("discovery\n{nonce}\n47437\n").as_bytes());
        format!(
            "E1HERE/1 {nonce} 47437 {}\n",
            hex(&mac.finalize().into_bytes())
        )
        .into_bytes()
    }
    #[test]
    fn reply_requires_current_nonce_correct_key_private_source_and_exact_port() {
        let nonce = "01".repeat(32);
        let source = "172.22.44.61:47438".parse().unwrap();
        assert_eq!(
            validate_response(&reply(&nonce, &[0x11; 32]), source, &[0x11; 32], &nonce)
                .unwrap()
                .address()
                .to_string(),
            "172.22.44.61:47437"
        );
        assert!(
            validate_response(
                &reply(&"02".repeat(32), &[0x11; 32]),
                source,
                &[0x11; 32],
                &nonce
            )
            .is_none()
        );
        assert!(
            validate_response(&reply(&nonce, &[0x22; 32]), source, &[0x11; 32], &nonce).is_none()
        );
        assert!(
            validate_response(
                &reply(&nonce, &[0x11; 32]),
                "8.8.8.8:47438".parse().unwrap(),
                &[0x11; 32],
                &nonce
            )
            .is_none()
        );
        let wire = String::from_utf8(reply(&nonce, &[0x11; 32])).unwrap();
        for bad in [
            wire.replace("47437", "47439"),
            wire.clone() + "extra",
            wire.replace('\n', "\r\n"),
        ] {
            assert!(validate_response(bad.as_bytes(), source, &[0x11; 32], &nonce).is_none());
        }
    }
    #[test]
    fn interface_adapter_accepts_multiple_private_networks_and_rejects_bad_masks() {
        let first = interface([192, 168, 8, 70], [255, 255, 255, 0]);
        assert_eq!(first.broadcast.to_string(), "192.168.8.255");
        let second = interface([10, 3, 4, 5], [255, 255, 0, 0]);
        assert_eq!(second.broadcast.to_string(), "10.3.255.255");
        assert!(
            DiscoveryInterface::from_netmask(
                "loopback",
                [127, 0, 0, 1].into(),
                [255, 0, 0, 0].into()
            )
            .is_none()
        );
        assert!(
            DiscoveryInterface::from_netmask(
                "public",
                [8, 8, 8, 8].into(),
                [255, 255, 255, 0].into()
            )
            .is_none()
        );
        assert!(
            DiscoveryInterface::from_netmask(
                "point",
                [10, 0, 0, 1].into(),
                [255, 255, 255, 254].into()
            )
            .is_none()
        );
        assert!(
            DiscoveryInterface::from_netmask("bad", [10, 0, 0, 1].into(), [255, 0, 255, 0].into())
                .is_none()
        );
    }
    struct QueueSocket {
        packets: Mutex<VecDeque<(Vec<u8>, SocketAddr)>>,
    }
    impl DiscoverySocket for QueueSocket {
        fn receive(&self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
            let Some((data, source)) = self.packets.lock().unwrap().pop_front() else {
                return Err(io::ErrorKind::WouldBlock.into());
            };
            let n = data.len().min(buffer.len());
            buffer[..n].copy_from_slice(&data[..n]);
            Ok((n, source))
        }
    }
    #[test]
    fn one_round_queries_all_interfaces_with_nonce_only_and_deduplicates_candidates() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let copy = seen.clone();
        let adapters = vec![
            interface([192, 168, 8, 70], [255, 255, 255, 0]),
            interface([10, 0, 0, 2], [255, 255, 255, 0]),
        ];
        let candidates = discover_with(
            TOKEN,
            Duration::from_millis(5),
            &adapters,
            move |adapter, query| {
                copy.lock().unwrap().push((adapter.address, query.to_vec()));
                let nonce = std::str::from_utf8(query)
                    .unwrap()
                    .strip_prefix("E1DISCOVER/1 ")
                    .unwrap()
                    .strip_suffix('\n')
                    .unwrap();
                assert_eq!(nonce.len(), 64);
                assert!(!query.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
                Ok(Box::new(QueueSocket {
                    packets: Mutex::new(VecDeque::from([(
                        reply(nonce, &[0x11; 32]),
                        "172.22.44.61:47438".parse().unwrap(),
                    )])),
                }))
            },
        )
        .unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(candidates.len(), 1);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].1, seen[1].1);
    }
    #[test]
    fn empty_round_has_one_total_deadline_and_fresh_nonce_per_call() {
        let adapters: Vec<_> = (1..=16)
            .map(|last| interface([10, 0, last, 2], [255, 255, 255, 0]))
            .collect();
        let mut queries = Vec::new();
        for _ in 0..2 {
            let start = Instant::now();
            let found = discover_with(TOKEN, Duration::from_millis(50), &adapters, |_, query| {
                queries.push(query.to_vec());
                Ok(Box::new(QueueSocket {
                    packets: Mutex::new(VecDeque::new()),
                }))
            })
            .unwrap();
            assert!(found.is_empty());
            assert!(start.elapsed() < Duration::from_millis(300));
        }
        assert_eq!(queries.len(), 32);
        assert_ne!(queries[0], queries[16]);
    }
    #[test]
    fn candidate_requires_independent_tcp_verification() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        // Construct a candidate fixture; discovery itself rejects loopback sources.
        let candidate = DiscoveryCandidate { address };
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut line = Vec::new();
            let mut byte = [0];
            loop {
                socket.read_exact(&mut byte).unwrap();
                if byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
            }
            assert!(line.starts_with(b"HELLO2 "));
            writeln!(socket, "CHALLENGE2 {} {}", "22".repeat(32), "00".repeat(32)).unwrap();
            assert_eq!(socket.read(&mut byte).unwrap(), 0);
        });
        assert!(matches!(
            candidate.verify(TOKEN, Duration::from_millis(300)),
            Err(Error::Authentication)
        ));
        server.join().unwrap();
    }
}

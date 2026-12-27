//! Operation-local address resolution. Only signed discovery and authenticated
//! PING run in the bounded probe; no business command may be started late.
use super::Pairing;
use e1_desktop_core::{Client, Error};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
const TOTAL: Duration = Duration::from_secs(4);
const IO: Duration = Duration::from_millis(1100);
const DISCOVERY: Duration = Duration::from_millis(1500);
const MAX_CANDIDATES: usize = 4;

trait Discovery: Send + Sync {
    fn candidates(
        &self,
        token: &str,
        timeout: Duration,
    ) -> e1_desktop_core::Result<Vec<SocketAddr>>;
}
struct SignedDiscovery;
impl Discovery for SignedDiscovery {
    fn candidates(
        &self,
        token: &str,
        timeout: Duration,
    ) -> e1_desktop_core::Result<Vec<SocketAddr>> {
        e1_desktop_core::discovery::discover(token, timeout).map(|candidates| {
            candidates
                .into_iter()
                .map(|candidate| candidate.address().into())
                .collect()
        })
    }
}

struct Slot;
impl Slot {
    fn acquire() -> e1_desktop_core::Result<Self> {
        IN_FLIGHT
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < 2).then_some(count + 1)
            })
            .map(|_| Self)
            .map_err(|_| io_error(std::io::ErrorKind::ResourceBusy))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}
fn io_error(kind: std::io::ErrorKind) -> Error {
    Error::Io(std::io::Error::from(kind))
}

// Deliberately not Debug/Serialize: this holds the operation's one loaded key.
#[derive(Clone)]
pub(crate) struct EndpointResolver {
    cached: SocketAddr,
    pairing: Arc<Pairing>,
    discovery: Arc<dyn Discovery>,
    business_timeout: Duration,
    total: Duration,
}
impl EndpointResolver {
    pub(super) fn new(pairing: Pairing, business_timeout: Duration) -> Self {
        Self::with_discovery(pairing, business_timeout, Arc::new(SignedDiscovery), TOTAL)
    }
    fn with_discovery(
        pairing: Pairing,
        business_timeout: Duration,
        discovery: Arc<dyn Discovery>,
        total: Duration,
    ) -> Self {
        Self {
            cached: pairing.address,
            pairing: Arc::new(pairing),
            discovery,
            business_timeout,
            total,
        }
    }
    pub(crate) fn cached(&self) -> SocketAddr {
        self.cached
    }

    pub(super) fn invalidate_file_transport(&self) {
        #[cfg(target_os = "macos")]
        super::direct::invalidate_file_transport(&self.pairing);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn record_success(&self, client: &Client, address: Option<&str>) {
        super::direct::mark(&self.pairing, client);
        let host = match client.address().ip() {
            std::net::IpAddr::V4(ip) if !client.is_direct() => Some(ip),
            _ => None,
        };
        super::direct::remember(&self.pairing, address, host, false);
    }

    pub(crate) fn resolve(
        &self,
        cached: SocketAddr,
        cancelled: &dyn Fn() -> bool,
    ) -> e1_desktop_core::Result<Client> {
        self.resolve_for(cached, cancelled, false)
    }

    pub(super) fn resolve_input(
        &self,
        cancelled: &dyn Fn() -> bool,
    ) -> e1_desktop_core::Result<Client> {
        self.resolve_for(self.cached, cancelled, true)
    }

    fn resolve_for(
        &self,
        cached: SocketAddr,
        cancelled: &dyn Fn() -> bool,
        for_input: bool,
    ) -> e1_desktop_core::Result<Client> {
        #[cfg(target_os = "macos")]
        return super::direct::route(
            &self.pairing,
            self.business_timeout,
            for_input,
            cached,
            cancelled,
            |candidate| self.resolve_wifi(candidate, cached, cancelled),
        );
        #[cfg(windows)]
        {
            let _ = for_input;
            let first = super::windows::HINTS
                .lock()
                .unwrap()
                .preferred(&self.pairing, cached);
            let client = self.resolve_wifi(first, cached, cancelled)?;
            if let (Some(id), std::net::IpAddr::V4(host)) =
                (self.pairing.fingerprint.as_deref(), client.address().ip())
            {
                super::windows::HINTS
                    .lock()
                    .unwrap()
                    .remember_usb(&self.pairing, id, host);
            }
            Ok(client)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = for_input;
            self.resolve_wifi(cached, cached, cancelled)
        }
    }
    fn resolve_wifi(
        &self,
        cached: SocketAddr,
        alternate: SocketAddr,
        cancelled: &dyn Fn() -> bool,
    ) -> e1_desktop_core::Result<Client> {
        if cancelled() {
            return Err(io_error(std::io::ErrorKind::Interrupted));
        }
        let slot = Slot::acquire()?;
        let end = Instant::now() + self.total;
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let resolver = self.clone();
        let (send, receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("e1-address-probe".into())
            .spawn(move || {
                let _slot = slot;
                let result = resolver.probe(cached, alternate, end, &worker_stop);
                let _ = send.send(result);
            })
            .map_err(Error::Io)?;
        loop {
            if cancelled() {
                stop.store(true, Ordering::Release);
                return Err(io_error(std::io::ErrorKind::Interrupted));
            }
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                stop.store(true, Ordering::Release);
                return Err(io_error(std::io::ErrorKind::TimedOut));
            }
            match receive.recv_timeout(remaining.min(Duration::from_millis(10))) {
                Ok(result) => {
                    if cancelled() {
                        stop.store(true, Ordering::Release);
                        return Err(io_error(std::io::ErrorKind::Interrupted));
                    }
                    if Instant::now() >= end {
                        stop.store(true, Ordering::Release);
                        return Err(io_error(std::io::ErrorKind::TimedOut));
                    }
                    return result
                        .and_then(|address| self.client_at(address, self.business_timeout));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io_error(std::io::ErrorKind::ConnectionAborted))
                }
            }
        }
    }

    fn remaining(end: Instant, stop: &AtomicBool) -> e1_desktop_core::Result<Duration> {
        if stop.load(Ordering::Acquire) {
            return Err(io_error(std::io::ErrorKind::Interrupted));
        }
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io_error(std::io::ErrorKind::TimedOut))
        } else {
            Ok(remaining)
        }
    }
    fn client_at(&self, address: SocketAddr, timeout: Duration) -> e1_desktop_core::Result<Client> {
        // Transport policy is fixed by this operation's one loaded pairing.
        // Rebinding candidates never constructs a legacy client for TLS peers.
        self.pairing
            .client(timeout)
            .map(|client| client.with_address(address))
    }
    fn ping(
        &self,
        address: SocketAddr,
        end: Instant,
        stop: &AtomicBool,
    ) -> e1_desktop_core::Result<()> {
        let timeout = Self::remaining(end, stop)?.min(IO);
        self.client_at(address, timeout)?.ping()?;
        Self::remaining(end, stop)?;
        Ok(())
    }
    fn probe(
        &self,
        cached: SocketAddr,
        alternate: SocketAddr,
        end: Instant,
        stop: &AtomicBool,
    ) -> e1_desktop_core::Result<SocketAddr> {
        let mut last = io_error(std::io::ErrorKind::NotConnected);
        // A USB address is only a hint. An older or separate address from the
        // same pairing remains useful when the hint has expired.
        let alternate = (alternate != cached).then_some(alternate);
        for address in std::iter::once(cached).chain(alternate) {
            if address.ip().is_unspecified() {
                continue;
            }
            match self.ping(address, end, stop) {
                Ok(()) => return Ok(address),
                Err(
                    error @ (Error::Io(_)
                    | Error::Authentication
                    | Error::Protocol(_)
                    | Error::Remote(_)),
                ) => {
                    if matches!(last, Error::Io(_)) {
                        last = error;
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let timeout = Self::remaining(end, stop)?.min(DISCOVERY);
        let candidates = match self.discovery.candidates(&self.pairing.token, timeout) {
            Ok(candidates) => candidates,
            Err(error) => {
                return Err(if matches!(last, Error::Io(_)) {
                    error
                } else {
                    last
                })
            }
        };
        Self::remaining(end, stop)?;
        // The recorder may take longer than the initial probe to wake.
        // Some access points also suppress discovery broadcasts. Use the
        // remaining deadline for one authenticated PING on the known host,
        // never for an identity failure or a repeat of a business command.
        if candidates.is_empty()
            && !cached.ip().is_unspecified()
            && self.pairing.tls.is_some()
            && matches!(&last, Error::Io(e) if matches!(e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionRefused))
        {
            self.ping(cached, end, stop)?;
            return Ok(cached);
        }
        let mut seen = Vec::new();
        for address in candidates {
            if seen.contains(&address) {
                continue;
            }
            if seen.len() == MAX_CANDIDATES {
                break;
            }
            seen.push(address);
            match self.ping(address, end, stop) {
                Ok(()) => return Ok(address),
                Err(
                    error @ (Error::Io(_)
                    | Error::Authentication
                    | Error::Protocol(_)
                    | Error::Remote(_)),
                ) => {
                    // Keep an identity/protocol error over a later unreachable IP.
                    if matches!(last, Error::Io(_)) {
                        last = error;
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Err(last)
    }
}

#[cfg(test)]
pub(crate) mod tests;

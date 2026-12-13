//! A paired address is a routing hint. TLS and the device challenge still
//! authenticate each channel. Only the native macOS host supplies a connector.
use super::{Client, Error, Pairing};
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, CString};
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::IntoRawFd;
use std::os::unix::{fs::OpenOptionsExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) type Connector = extern "C" fn(i32, *const c_char);
pub(crate) static CONNECT: OnceLock<Connector> = OnceLock::new();
pub(crate) static CONNECT_KEYS: OnceLock<Connector> = OnceLock::new();
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Preference {
    #[default]
    Auto,
    Wifi,
    Bluetooth,
}

type VerifiedLink = (String, Option<SocketAddr>, Instant);

#[derive(Default)]
struct Routes {
    preference: Preference,
    verified: Option<VerifiedLink>,
    input: Option<VerifiedLink>,
}
static ROUTES: Mutex<Routes> = Mutex::new(Routes {
    preference: Preference::Auto,
    verified: None,
    input: None,
});

#[derive(Serialize, Deserialize)]
struct Peer {
    key: String,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    host: Option<Ipv4Addr>,
}
fn normalize(address: &str) -> Option<String> {
    (address.len() == 17
        && address != "00:00:00:00:00:00"
        && !address.eq_ignore_ascii_case("ff:ff:ff:ff:ff:ff")
        && address
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|c| c.is_ascii_hexdigit())))
    .then(|| address.to_ascii_uppercase())
}
fn read_peer(path: &Path, key: &str) -> Option<Peer> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 1024 {
        return None;
    }
    // A status refresh must not perform a separate file read for each
    // character of the paired radio address.
    let peer: Peer = serde_json::from_reader(io::BufReader::with_capacity(1024, file)).ok()?;
    (peer.key == key).then_some(peer)
}
fn load_peer(path: &Path, key: &str) -> Option<String> {
    normalize(read_peer(path, key)?.address.as_deref()?)
}
#[cfg(test)]
fn load_hint(path: &Path, key: &str) -> Option<Ipv4Addr> {
    read_peer(path, key)?.host.filter(Ipv4Addr::is_private)
}
fn store_peer(
    path: &Path,
    key: &str,
    address: Option<&str>,
    host: Option<Ipv4Addr>,
) -> io::Result<()> {
    let address = address.and_then(|address| normalize(address.trim()));
    let host = host.filter(Ipv4Addr::is_private);
    if address.is_none() && host.is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let old = read_peer(path, key);
    let old_address = old
        .as_ref()
        .and_then(|peer| normalize(peer.address.as_deref()?));
    let old_host = old.and_then(|peer| peer.host.filter(Ipv4Addr::is_private));
    let address = address.or_else(|| old_address.clone());
    let host = host.or(old_host);
    if host == old_host && address == old_address {
        return Ok(());
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(&Peer {
            key: key.into(),
            address,
            host,
        })?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
fn peer_file() -> Option<PathBuf> {
    super::default_pairing_path().map(|p| p.with_file_name("direct-peer.json"))
}
static PEER_WRITE: Mutex<()> = Mutex::new(());

pub(super) fn remember(
    pairing: &Pairing,
    address: Option<&str>,
    host: Option<Ipv4Addr>,
    from_usb: bool,
) {
    if pairing.tls.is_none() || (!from_usb && CONNECT.get().is_none()) {
        return;
    }
    if let Some(path) = peer_file() {
        let _write = PEER_WRITE.lock().unwrap();
        let key = pairing.setup_id();
        if store_peer(&path, &key, address, host).is_ok() && from_usb {
            if let Some(host) = host.filter(Ipv4Addr::is_private) {
                ROUTES.lock().unwrap().updated_usb_host(&key, host);
            }
        }
    }
}
pub(crate) fn available(key: &str) -> bool {
    CONNECT.get().is_some() && peer_file().and_then(|p| load_peer(&p, key)).is_some()
}
pub(crate) fn configure(preference: Preference) {
    let mut state = ROUTES.lock().unwrap();
    if state.preference != preference {
        state.verified = None;
        state.input = None;
    }
    state.preference = preference;
}
pub(crate) fn preference() -> Preference {
    ROUTES.lock().unwrap().preference
}
pub(crate) use e1_desktop_core::link_unreachable as may_fallback;
pub(crate) fn stream_for(address: &str) -> Option<e1_desktop_core::DirectLink> {
    channel(address, CONNECT.get().copied()?)
}

// The key lease must survive every start/stop of the audio channel. The
// native host isolates just this pipe. TLS and authentication stay here.
pub(crate) fn key_client(client: &Client) -> e1_desktop_core::Result<Client> {
    let Some(connect) = CONNECT_KEYS.get().copied().filter(|_| client.is_direct()) else {
        return Ok(client.clone());
    };
    let peer = super::default_pairing_status()
        .setup_id
        .and_then(|key| load_peer(&peer_file()?, &key))
        .and_then(|address| channel(&address, connect))
        .ok_or(Error::InvalidInput("Bluetooth pairing unavailable"))?;
    client.clone().with_direct_link(peer)
}

fn channel(address: &str, connect: Connector) -> Option<e1_desktop_core::DirectLink> {
    let name = CString::new(normalize(address.trim())?).ok()?;
    Some(Arc::new(move || {
        let (local, remote) = UnixStream::pair()?;
        // The host owns the second FD and copies the name before returning.
        connect(remote.into_raw_fd(), name.as_ptr());
        Ok(local)
    }))
}

pub(super) fn invalidate_file_transport(pairing: &Pairing) {
    ROUTES.lock().unwrap().invalidated_file(&pairing.setup_id());
}

pub(super) fn mark(pairing: &Pairing, client: &Client) {
    if CONNECT.get().is_some() {
        ROUTES.lock().unwrap().verified = Some((
            pairing.setup_id(),
            (!client.is_direct()).then(|| client.address()),
            Instant::now(),
        ));
    }
}
fn scoped(link: &Option<VerifiedLink>, key: &str) -> RecentLink {
    link.as_ref()
        .filter(|(id, _, _)| id == key)
        .map(|(_, addr, at)| (*addr, at.elapsed()))
}

impl Routes {
    fn invalidated_file(&mut self, key: &str) {
        if self.verified.as_ref().is_some_and(|(id, _, _)| id == key) {
            self.verified = None;
        }
    }

    fn updated_usb_host(&mut self, key: &str, host: Ipv4Addr) {
        for link in [&mut self.verified, &mut self.input] {
            if link.as_ref().is_some_and(|(id, addr, _)| {
                id == key && addr.is_some_and(|addr| addr.ip() != host)
            }) {
                *link = None;
            }
        }
    }

    fn next_input(&mut self, key: &str, has_direct: bool) -> InputPath {
        // Only expire hints between sessions. A long-running stream must keep
        // reporting its actual transport, even after the probe cache ages out.
        if self
            .input
            .as_ref()
            .is_some_and(|(id, _, at)| id != key || at.elapsed() >= Duration::from_secs(30))
        {
            self.input = None;
        }
        input_path(
            self.preference,
            has_direct,
            scoped(&self.input, key),
            scoped(&self.verified, key),
        )
    }

    fn current(&self, key: &str, input_active: bool) -> Option<&'static str> {
        let for_pair = |(id, _, _): &&VerifiedLink| id == key;
        let input = self
            .input
            .as_ref()
            .filter(for_pair)
            .filter(|_| input_active);
        input
            .or_else(|| self.verified.as_ref().filter(for_pair))
            .map(|(_, host, _)| if host.is_some() { "wifi" } else { "bluetooth" })
    }
}

pub(crate) fn verified_file_transport(key: &str) -> Option<&'static str> {
    ROUTES.lock().unwrap().current(key, false)
}
pub(crate) fn current(key: &str, input_active: bool) -> Option<&'static str> {
    ROUTES.lock().unwrap().current(key, input_active)
}

#[derive(Debug, PartialEq)]
enum InputPath {
    Bluetooth,
    Wifi(SocketAddr),
    ProbeBluetooth,
    ProbeWifi,
}

type RecentLink = Option<(Option<SocketAddr>, Duration)>;

fn input_path(
    preference: Preference,
    has_direct: bool,
    input: RecentLink,
    library: RecentLink,
) -> InputPath {
    let recent = |link: RecentLink| link.filter(|(_, age)| *age < Duration::from_secs(30));
    if preference == Preference::Bluetooth {
        return InputPath::Bluetooth;
    }
    let direct = preference == Preference::Auto && has_direct;
    if let Some((host, _)) = recent(input) {
        match host {
            Some(address) => return InputPath::Wifi(address),
            None if direct => return InputPath::Bluetooth,
            None => {}
        }
    }
    match (direct, recent(library)) {
        (true, Some((None, _))) => InputPath::Bluetooth,
        (true, _) => InputPath::ProbeBluetooth,
        (false, Some((Some(address), _))) => InputPath::Wifi(address),
        (false, _) => InputPath::ProbeWifi,
    }
}

fn prefer_direct(preference: Preference, verified: Option<(Option<SocketAddr>, Duration)>) -> bool {
    preference == Preference::Auto
        && matches!(verified, Some((None, elapsed)) if elapsed < Duration::from_secs(30))
}

pub(super) fn route(
    pairing: &Pairing,
    timeout: Duration,
    for_input: bool,
    cached: SocketAddr,
    cancelled: &dyn Fn() -> bool,
    wifi: impl FnOnce(SocketAddr) -> e1_desktop_core::Result<Client>,
) -> e1_desktop_core::Result<Client> {
    if cancelled() {
        return Err(Error::Io(io::ErrorKind::Interrupted.into()));
    }
    let key = pairing.setup_id();
    let stored = peer_file().and_then(|path| read_peer(&path, &key));
    let peer = stored
        .as_ref()
        .filter(|_| CONNECT.get().is_some())
        .and_then(|peer| normalize(peer.address.as_deref()?));
    let (preference, verified, input) = {
        let mut s = ROUTES.lock().unwrap();
        let input = for_input.then(|| s.next_input(&key, peer.is_some() && pairing.tls.is_some()));
        (s.preference, scoped(&s.verified, &key), input)
    };
    let address = verified
        .and_then(|v| v.0)
        .or_else(|| {
            stored
                .and_then(|peer| peer.host.filter(Ipv4Addr::is_private))
                .map(|ip| SocketAddr::new(ip.into(), cached.port()))
        })
        .unwrap_or(cached);
    let direct = || {
        let address = peer
            .as_ref()
            .ok_or(Error::InvalidInput("Bluetooth pairing unavailable"))?;
        let link = stream_for(address).ok_or(Error::InvalidInput("invalid peer"))?;
        // Native RFCOMM allows a retry while opening a channel (2.05 s +
        // 2.35 s, plus teardown). The authenticated probe must cover it.
        pairing
            .client(timeout.max(Duration::from_secs(5)))?
            .with_direct_link(link)
    };
    if preference == Preference::Bluetooth {
        return direct();
    }
    // Input and library routes are independent. Prefer the direct channel
    // for voice even when a fast LAN was just used to read the library.
    // Only an authenticated reachability probe may fall back. No MIC, KEYS
    // or file operation has been sent at this point.
    if let Some(input) = input {
        let result = match input {
            InputPath::Bluetooth => return direct(),
            // A READY microphone reservation does not come here. Before
            // reserving a new socket or starting cold, verify the cached IP
            // and allow signed discovery to recover from DHCP changes.
            InputPath::Wifi(addr) => match wifi(addr) {
                Ok(client) => client,
                Err(error)
                    if preference == Preference::Auto
                        && peer.is_some()
                        && !cancelled()
                        && may_fallback(&error) =>
                {
                    let probe = direct()?;
                    probe.ping()?;
                    probe
                }
                Err(error) => return Err(error),
            },
            InputPath::ProbeWifi => wifi(address)?,
            InputPath::ProbeBluetooth => {
                let probe = direct()?;
                match probe.ping() {
                    Ok(_) => probe,
                    Err(error) if !cancelled() && may_fallback(&error) => wifi(address)?,
                    Err(error) => return Err(error),
                }
            }
        };
        if cancelled() {
            return Err(Error::Io(io::ErrorKind::Interrupted.into()));
        }
        let mut routes = ROUTES.lock().unwrap();
        if routes.preference == preference {
            routes.input = Some((
                key,
                (!result.is_direct()).then(|| result.address()),
                Instant::now(),
            ));
        }
        return Ok(result);
    }
    // A user often syncs immediately after reading a list offline. Avoid
    // repeating LAN discovery for each of these operations. Only a PING is
    // allowed to fall back; LIST, MIC, KEYS and transfers are never replayed.
    if (prefer_direct(preference, verified)
        || (preference == Preference::Auto && address.ip().is_unspecified()))
        && peer.is_some()
        && pairing.tls.is_some()
    {
        let client = direct()?;
        let result = match client.ping() {
            Ok(_) => client,
            Err(error) if !cancelled() && may_fallback(&error) => wifi(address)?,
            Err(error) => return Err(error),
        };
        if cancelled() {
            return Err(Error::Io(io::ErrorKind::Interrupted.into()));
        }
        mark(pairing, &result);
        return Ok(result);
    }
    let result = match wifi(address) {
        Err(error)
            if preference == Preference::Auto
                && peer.is_some()
                && pairing.tls.is_some()
                && !cancelled()
                && may_fallback(&error) =>
        {
            let client = direct()?;
            client.ping()?;
            Ok(client)
        }
        other => other,
    }?;
    if cancelled() {
        return Err(Error::Io(io::ErrorKind::Interrupted.into()));
    }
    mark(pairing, &result);
    Ok(result)
}

#[cfg(test)]
mod tests;
